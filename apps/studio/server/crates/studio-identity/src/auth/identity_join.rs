//! Joining by a mailed code. An emailed invitation to an address whose identity can already
//! sign in is `proof_required`: holding an address proves nothing (open sign-up never checks
//! the mailbox), so the invitation admits its identity only when a sign-in as that identity
//! carries the code the identity service mailed to the address. The code proves the mailbox;
//! the sign-in proves the account. Either alone admits nobody.
use super::*;

/// Wrong codes one invitation takes before it ends. The invited account is the only one that
/// can present a code, and the code is six characters, so attempts are capped here.
pub(super) const JOIN_ATTEMPTS: i64 = 5;

/// A live invitation that only a mailed code admits.
const PROOF_PENDING: &str = "issuer=$1 AND subject=$2 AND proof_required \
    AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct JoinInput {
    subject: String,
    code: String,
    login_token: String,
}

/// A code as the identity service mails it: short, printable and without spaces. Anything
/// else is no code it issued.
fn mailed_code(code: &str) -> AppResult<&str> {
    let printable = code.bytes().all(|byte| byte.is_ascii_graphic());
    if code.is_empty() || code.len() > 64 || !printable {
        return Err(AppError::InvitationLinkDead);
    }
    Ok(code)
}

/// `POST /auth/join`: hold a mailed join code for the next sign-in from this browser, bound to
/// its login cookie and kept no longer than that cookie lives. Nothing is spent or admitted
/// here: the sign-in that completes with this binding takes the code and checks it for the
/// account that signed in.
pub(super) async fn hold(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<JoinInput>,
) -> AppResult<Json<Value>> {
    preauth(&s, &h, &i.login_token)?;
    let subject = segment(&i.subject)?;
    let code = mailed_code(&i.code)?;
    let config = IdentityConfig::from_env()?.ok_or(AppError::InvitationLinkDead)?;
    let pending =
        format!("SELECT EXISTS(SELECT 1 FROM identity_invitations WHERE {PROOF_PENDING})");
    let pending: bool = sqlx::query_scalar(&pending)
        .bind(&config.issuer)
        .bind(&subject)
        .fetch_one(&s.pool)
        .await?;
    if !pending {
        return Err(AppError::InvitationLinkDead);
    }
    sqlx::query("DELETE FROM identity_join_requests WHERE expires_at<=now()")
        .execute(&s.pool)
        .await?;
    let held = "INSERT INTO identity_join_requests(binding_hash,issuer,subject,code) \
        VALUES($1,$2,$3,$4) ON CONFLICT(binding_hash) DO UPDATE SET issuer=excluded.issuer, \
        subject=excluded.subject,code=excluded.code,expires_at=excluded.expires_at";
    sqlx::query(held)
        .bind(hash(&i.login_token))
        .bind(&config.issuer)
        .bind(&subject)
        .bind(code)
        .execute(&s.pool)
        .await?;
    Ok(Json(json!({"held": true})))
}

/// Whether `email` is the address an invitation went to.
fn same_address(invited: Option<&str>, email: Option<&str>) -> bool {
    matches!((invited, email), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b))
}

/// The proof-required invitations of `sub` that this sign-in proves. It takes the join code
/// held for `binding`, if any, and spends it with the identity service only when the sign-in
/// is the invited account and that account still holds the invited address. `email` is the
/// account's address as this sign-in read it. Without a held code nothing is proven.
pub(super) async fn proven_invitations(
    s: &AppState,
    z: &ZitadelClient,
    binding: &str,
    sub: &str,
    email: Option<&str>,
) -> AppResult<Vec<Uuid>> {
    let take = "DELETE FROM identity_join_requests WHERE binding_hash=$1 AND issuer=$2 \
        AND expires_at>now() RETURNING subject,code";
    let held: Option<(String, String)> = sqlx::query_as(take)
        .bind(hash(binding))
        .bind(&z.config.issuer)
        .fetch_optional(&s.pool)
        .await?;
    let Some((subject, code)) = held else {
        return Ok(Vec::new());
    };
    // A mismatched sign-in neither spends the code nor counts against the invitation.
    if subject != sub {
        return Err(AppError::InvitationOtherAccount);
    }
    let rows = format!("SELECT id,email FROM identity_invitations WHERE {PROOF_PENDING}");
    let rows: Vec<(Uuid, Option<String>)> = sqlx::query_as(&rows)
        .bind(&z.config.issuer)
        .bind(sub)
        .fetch_all(&s.pool)
        .await?;
    // A code is issued for the address the account holds and is cleared when the address
    // changes, so an account that no longer holds the invited address has no code for it.
    let held_address: Vec<Uuid> = rows
        .iter()
        .filter(|(_, invited)| same_address(invited.as_deref(), email))
        .map(|(id, _)| *id)
        .collect();
    if held_address.is_empty() {
        return Err(AppError::InvitationLinkDead);
    }
    match z.verify_join_code(sub, &code).await {
        Ok(()) => {}
        Err(AppError::InvitationLinkDead) => {
            count_failure(s, &held_address).await?;
            return Err(AppError::InvitationLinkDead);
        }
        Err(error) => return Err(error),
    }
    // The address could change between the read above and the spend; the code then belonged
    // to the new address. Admit only while the account still holds the invited one.
    let after = z
        .request(
            HttpMethod::GET,
            &format!("/v2/users/{}", segment(sub)?),
            None,
        )
        .await?;
    let now = after
        .pointer("/user/human/email/email")
        .and_then(Value::as_str);
    let proven: Vec<Uuid> = rows
        .iter()
        .filter(|(id, invited)| held_address.contains(id) && same_address(invited.as_deref(), now))
        .map(|(id, _)| *id)
        .collect();
    if proven.is_empty() {
        return Err(AppError::InvitationLinkDead);
    }
    Ok(proven)
}

/// Count a wrong code against each invitation; the last allowed attempt ends it.
async fn count_failure(s: &AppState, invitations: &[Uuid]) -> AppResult<()> {
    let counted = "UPDATE identity_invitations SET proof_failures=proof_failures+1, \
        revoked_at=CASE WHEN proof_failures+1>=$2 THEN now() ELSE revoked_at END \
        WHERE id=ANY($1)";
    sqlx::query(counted)
        .bind(invitations)
        .bind(JOIN_ATTEMPTS)
        .execute(&s.pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_printable_code_is_held() {
        assert!(mailed_code("K3J9QZ").is_ok());
        for code in ["", "has space", "line\nbreak", &"x".repeat(65)] {
            assert!(matches!(
                mailed_code(code),
                Err(AppError::InvitationLinkDead)
            ));
        }
    }

    #[test]
    fn the_address_matches_without_case() {
        assert!(same_address(
            Some("Ada@Example.test"),
            Some("ada@example.test")
        ));
        assert!(!same_address(
            Some("ada@example.test"),
            Some("eve@example.test")
        ));
        assert!(!same_address(None, Some("ada@example.test")));
        assert!(!same_address(Some("ada@example.test"), None));
    }
}
