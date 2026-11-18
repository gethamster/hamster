//! Keep members' email addresses verified on the installation's identity service.
//!
//! Services that trust the identity service's `email_verified` claim (Our Git admits
//! by verified email domain) refuse a member whose address is unverified. Studio
//! verifies an address only where it already holds the trust to do so: a reset code
//! delivered to the address or handed out by an identity administrator, or an
//! identity administrator's invitation that the member accepted. Addresses asserted by
//! an external provider keep that provider's verdict.
use super::identity::{IdentityConfig, ZitadelClient, segment};
use super::*;
use reqwest::Method as HttpMethod;
use std::time::Duration;

mod mail_footers;

const STARTUP_ATTEMPTS: usize = 8;
const STARTUP_RETRY_INITIAL: Duration = Duration::from_secs(5);
const STARTUP_RETRY_MAX: Duration = Duration::from_secs(300);

/// Verify `id`'s email with a code issued for it now. Returns false when it was already verified.
pub(super) async fn verify_with_issued_code(z: &ZitadelClient, id: &str) -> AppResult<bool> {
    let id = segment(id)?;
    let user = z
        .request(HttpMethod::GET, &format!("/v2/users/{id}"), None)
        .await?;
    if user.pointer("/user/human/email/isVerified") == Some(&Value::Bool(true)) {
        return Ok(false);
    }
    let issued = z
        .request(
            HttpMethod::POST,
            &format!("/v2/users/{id}/email/resend"),
            Some(json!({"returnCode":{}})),
        )
        .await?;
    let code = issued["verificationCode"]
        .as_str()
        .ok_or_else(|| AppError::Unavailable("Identity service issued no email code.".into()))?;
    verify_code(z, &id, code).await?;
    Ok(true)
}

pub(super) async fn verify_code(z: &ZitadelClient, id: &str, code: &str) -> AppResult<()> {
    z.request(
        HttpMethod::POST,
        &format!("/v2/users/{}/email/verify", segment(id)?),
        Some(json!({"verificationCode":code})),
    )
    .await?;
    Ok(())
}

/// Members who accepted an identity administrator's email invitation. The administrator
/// asserted the address, as `create_user` does when it creates a verified account, and
/// the member accepted by signing in to the account created for it.
const INVITED_MEMBERS: &str = "SELECT DISTINCT e.subject, a.data->>'email' AS email \
    FROM audit_events a \
    JOIN external_identities e ON e.issuer=$1 AND e.subject=a.data->>'subject' \
    JOIN users u ON u.id=e.user_id AND u.active \
    JOIN memberships m ON m.user_id=u.id AND m.org_id=a.org_id AND m.active \
    WHERE a.action='identity.invitation.create' AND a.data->>'email' IS NOT NULL \
    AND EXISTS(SELECT 1 FROM identity_administrators ia \
        JOIN external_identities ae ON ae.id=ia.identity_id \
        WHERE ae.user_id=a.actor_id AND ae.issuer=$1)";

/// Whether an invited member's identity-service account may be verified: an active local
/// account of this installation's organization, still holding the invited address, with
/// no external provider whose own verdict on the address would be overridden.
fn healable(user: &Value, org: &str, invited_email: &str, links: &Value) -> bool {
    let user = &user["user"];
    let email = &user["human"]["email"];
    user["state"] == "USER_STATE_ACTIVE"
        && user["details"]["resourceOwner"] == org
        && email["isVerified"] != true
        && email["email"]
            .as_str()
            .is_some_and(|value| value.eq_ignore_ascii_case(invited_email))
        && links["result"].as_array().is_none_or(Vec::is_empty)
}

/// Verify the unverified addresses of members who accepted an email invitation. Returns
/// how many were verified. Each member is checked against the identity service first.
pub async fn heal_invited_members(state: &AppState, z: &ZitadelClient) -> AppResult<usize> {
    let rows = sqlx::query(INVITED_MEMBERS)
        .bind(&z.config.issuer)
        .fetch_all(&state.pool)
        .await?;
    let mut healed = 0;
    for row in rows {
        let subject: String = row.get("subject");
        let email: String = row.get("email");
        let id = segment(&subject)?;
        let user = z
            .request(HttpMethod::GET, &format!("/v2/users/{id}"), None)
            .await?;
        if user["user"]["human"]["email"]["isVerified"] == true {
            continue;
        }
        let links = z
            .request(
                HttpMethod::POST,
                &format!("/v2/users/{id}/links/_search"),
                Some(json!({})),
            )
            .await?;
        if !healable(&user, &z.config.org_id, &email, &links) {
            continue;
        }
        if verify_with_issued_code(z, &id).await? {
            tracing::info!(subject = %id, "Verified an invited member's email");
            healed += 1;
        }
    }
    Ok(healed)
}

/// Heal invited members once at startup, retrying while the identity service comes up.
pub async fn heal_at_startup(state: AppState) {
    let config = match IdentityConfig::from_env() {
        Ok(Some(config)) => config,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, "Member email verification skipped: identity configuration");
            return;
        }
    };
    let Ok(z) = ZitadelClient::new(config) else {
        tracing::warn!("Member email verification skipped: identity transport unavailable");
        return;
    };
    tokio::join!(mail_footers::fill_missing(&z), heal_with_retry(&state, &z));
}

async fn heal_with_retry(state: &AppState, z: &ZitadelClient) {
    let mut delay = STARTUP_RETRY_INITIAL;
    for attempt in 1..=STARTUP_ATTEMPTS {
        match heal_invited_members(state, z).await {
            Ok(healed) => {
                tracing::info!(healed, "Member email verification reconciled");
                return;
            }
            Err(error) => {
                tracing::warn!(%error, attempt, "Member email verification failed; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(STARTUP_RETRY_MAX);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(state: &str, owner: &str, email: &str, verified: bool) -> Value {
        json!({"user":{"state":state,"details":{"resourceOwner":owner},
            "human":{"email":{"email":email,"isVerified":verified}}}})
    }

    #[test]
    fn only_an_unverified_local_account_holding_the_invited_address_heals() {
        let none = json!({"result":[]});
        let active = "USER_STATE_ACTIVE";
        assert!(healable(
            &user(active, "org", "Eyal@Example.test", false),
            "org",
            "eyal@example.test",
            &none
        ));
        assert!(healable(
            &user(active, "org", "a@example.test", false),
            "org",
            "a@example.test",
            &json!({})
        ));
        assert!(!healable(
            &user(active, "org", "a@example.test", true),
            "org",
            "a@example.test",
            &none
        ));
        assert!(!healable(
            &user(active, "other", "a@example.test", false),
            "org",
            "a@example.test",
            &none
        ));
        assert!(!healable(
            &user("USER_STATE_INACTIVE", "org", "a@example.test", false),
            "org",
            "a@example.test",
            &none
        ));
        assert!(!healable(
            &user(active, "org", "changed@example.test", false),
            "org",
            "a@example.test",
            &none
        ));
        let federated = json!({"result":[{"idpId":"google","userId":"g-1"}]});
        assert!(!healable(
            &user(active, "org", "a@example.test", false),
            "org",
            "a@example.test",
            &federated
        ));
    }
}
