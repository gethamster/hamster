//! Joining by a mailed link. An emailed invitation to an address whose identity can already
//! sign in is `proof_required`: holding an address proves nothing (open sign-up never checks
//! the mailbox), so the invitation admits its identity only when a sign-in as that identity
//! carries the join token mailed to the address. The token proves the mailbox; the sign-in
//! proves the account. Either alone admits nobody.
//!
//! Studio mints the token (256 random bits) for one invitation and keeps only its SHA-256.
//! A renewal replaces it, a revocation or expiry ends the invitation, and the admitting
//! sign-in deletes the invitation, so a token admits at most once.
use super::*;

/// A live invitation that only its mailed join token admits.
/// A project invitation keeps its proof apart (as `ADMITTING` reads it).
const PROOF_PENDING: &str = "issuer=$1 AND subject=$2 AND (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash IS NOT NULL ELSE proof_required END) \
    AND (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash ELSE join_token_hash END)=$3 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct JoinInput {
    subject: String,
    /// The join token from the mailed link.
    code: String,
    login_token: String,
}

/// A token as Studio mints it: short, printable and without spaces. Anything else is no
/// token Studio issued.
fn mailed_token(token: &str) -> AppResult<&str> {
    let printable = token.bytes().all(|byte| byte.is_ascii_graphic());
    if token.is_empty() || token.len() > 64 || !printable {
        return Err(AppError::InvitationLinkDead);
    }
    Ok(token)
}

/// `POST /auth/join`: hold a mailed join token for the next sign-in from this browser, bound
/// to its login cookie and kept no longer than that cookie lives. Nothing is admitted here: a
/// token that matches no live invitation is refused, and the sign-in that completes with this
/// binding admits only as the invited account.
pub(super) async fn hold(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<JoinInput>,
) -> AppResult<Json<Value>> {
    let result: AppResult<Json<Value>> = async {
        preauth(&s, &h, &i.login_token)?;
        let subject = segment(&i.subject)?;
        let token_hash = hash(mailed_token(&i.code)?);
        let config = IdentityConfig::from_env()?.ok_or(AppError::InvitationLinkDead)?;
        if !pending(&s, &config.issuer, &subject, &token_hash).await? {
            return Err(AppError::InvitationLinkDead);
        }
        sqlx::query("DELETE FROM identity_join_requests WHERE expires_at<=now()")
            .execute(&s.pool)
            .await?;
        let held = "INSERT INTO identity_join_requests(binding_hash,issuer,subject,token_hash) \
            VALUES($1,$2,$3,$4) ON CONFLICT(binding_hash) DO UPDATE SET issuer=excluded.issuer, \
            subject=excluded.subject,token_hash=excluded.token_hash,expires_at=excluded.expires_at";
        sqlx::query(held)
            .bind(hash(&i.login_token))
            .bind(&config.issuer)
            .bind(&subject)
            .bind(&token_hash)
            .execute(&s.pool)
            .await?;
        Ok(Json(json!({"held": true})))
    }
    .await;
    log_auth_event("join", &result);
    if let Err(error) = &result {
        let (outcome, error_code) = studio_core::onboarding::classify_error(error);
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.invite",
            channel = "browser",
            action = "rejected",
            outcome,
            error_code,
            "invite join hold rejected"
        );
    }
    result
}

/// Whether a live invitation of `subject` was minted with this token.
async fn pending(s: &AppState, issuer: &str, subject: &str, token_hash: &str) -> AppResult<bool> {
    let pending =
        format!("SELECT EXISTS(SELECT 1 FROM identity_invitations WHERE {PROOF_PENDING})");
    Ok(sqlx::query_scalar(&pending)
        .bind(issuer)
        .bind(subject)
        .bind(token_hash)
        .fetch_one(&s.pool)
        .await?)
}

/// The join token hash this sign-in carries for `sub`, taken from what was held for
/// `binding`. Without a held token there is none. A token held for another account refuses
/// the sign-in, and so does one whose invitation ended since it was held. The admission
/// transaction matches the hash again, so only the invitation the token was minted for
/// admits.
pub(super) async fn carried_token(
    s: &AppState,
    z: &ZitadelClient,
    binding: &str,
    sub: &str,
) -> AppResult<Option<String>> {
    let take = "DELETE FROM identity_join_requests WHERE binding_hash=$1 AND issuer=$2 \
        AND expires_at>now() RETURNING subject,token_hash";
    let held: Option<(String, String)> = sqlx::query_as(take)
        .bind(hash(binding))
        .bind(&z.config.issuer)
        .fetch_optional(&s.pool)
        .await?;
    let Some((subject, token_hash)) = held else {
        return Ok(None);
    };
    if subject != sub {
        return Err(AppError::InvitationOtherAccount);
    }
    if !pending(s, &z.config.issuer, sub, &token_hash).await? {
        return Err(AppError::InvitationLinkDead);
    }
    Ok(Some(token_hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_printable_token_is_held() {
        assert!(mailed_token("K3J9QZ").is_ok());
        for token in ["", "has space", "line\nbreak", &"x".repeat(65)] {
            assert!(matches!(
                mailed_token(token),
                Err(AppError::InvitationLinkDead)
            ));
        }
    }

    #[test]
    fn a_minted_token_fits_the_link() {
        let token = random().unwrap();
        assert_eq!(token.len(), 43, "256 bits, unpadded base64url");
        assert!(mailed_token(&token).is_ok());
        assert!(
            !token.contains(':'),
            "the link splits user and token at ':'"
        );
    }
}
