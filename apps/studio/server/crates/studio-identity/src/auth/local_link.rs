//! One-click local sign-in for `cargo dev`. The link carries a short-lived code
//! that the developer tool signs with the smoke token, so the token itself never
//! reaches the browser. Like `/auth/smoke`, it exists only on a loopback bind
//! with a configured smoke token; hosted installations return 404.
use super::{bootstrap_once, ensure_user, issue_session};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    extract::{Query, State},
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;

/// Domain separation for the signed link; `cargo dev` uses the same context.
const CONTEXT: &[u8] = b"system-local-sign-in:v1:";
/// A link is accepted for this many seconds after it was minted.
const LIFETIME: i64 = 120;
/// Local developer sessions last a working day instead of the smoke hour.
const SESSION: i64 = 12 * 3600;

#[derive(Deserialize)]
pub(super) struct Link {
    code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    identity: String,
    name: String,
    expires: i64,
}

pub(super) async fn redeem(
    State(state): State<AppState>,
    Query(link): Query<Link>,
) -> AppResult<Response> {
    super::reject_legacy_login()?;
    let secret = state
        .config
        .smoke_token
        .as_deref()
        .filter(|v| state.config.bind.ip().is_loopback() && v.len() >= 32)
        .ok_or(AppError::NotFound)?;
    let claims = verify(secret, &link.code, chrono::Utc::now().timestamp())?;
    let user_id = ensure_user(
        &state,
        &format!("smoke:{}", claims.identity),
        &claims.name,
        None,
    )
    .await?;
    bootstrap_once(&state, user_id).await?;
    issue_session(
        &state,
        user_id,
        "smoke",
        chrono::Utc::now().timestamp() + SESSION,
        true,
    )
    .await
}

fn verify(secret: &str, code: &str, now: i64) -> AppResult<Claims> {
    let (payload, signature) = code.split_once('.').ok_or(AppError::Unauthorized)?;
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| AppError::Unauthorized)?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| AppError::Unauthorized)?;
    mac.update(CONTEXT);
    mac.update(payload.as_bytes());
    mac.verify_slice(&signature)
        .map_err(|_| AppError::Unauthorized)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| AppError::Unauthorized)?;
    let claims: Claims = serde_json::from_slice(&bytes).map_err(|_| AppError::Unauthorized)?;
    if claims.expires < now || claims.expires > now + LIFETIME {
        return Err(AppError::Unauthorized);
    }
    let bounded = !claims.identity.is_empty()
        && claims.identity.len() <= 128
        && claims
            .identity
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || v == b'-' || v == b'_')
        && !claims.name.is_empty()
        && claims.name.len() <= 128;
    if !bounded {
        return Err(AppError::Invalid(
            "Local sign-in identity must be a bounded identifier.".into(),
        ));
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn mint(secret: &str, identity: &str, expires: i64) -> String {
        let payload = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(
                &serde_json::json!({"identity":identity,"name":"Local founder","expires":expires}),
            )
            .unwrap(),
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(CONTEXT);
        mac.update(payload.as_bytes());
        format!(
            "{payload}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }

    #[test]
    fn accepts_a_fresh_link_signed_with_the_smoke_token() {
        let claims = verify(SECRET, &mint(SECRET, "team-founder", 1_060), 1_000).unwrap();
        assert_eq!(claims.identity, "team-founder");
    }

    #[test]
    fn rejects_expired_far_future_foreign_and_malformed_links() {
        assert!(verify(SECRET, &mint(SECRET, "team-founder", 999), 1_000).is_err());
        assert!(
            verify(
                SECRET,
                &mint(SECRET, "team-founder", 1_000 + LIFETIME + 1),
                1_000
            )
            .is_err()
        );
        let foreign = mint("fedcba9876543210fedcba9876543210", "team-founder", 1_060);
        assert!(verify(SECRET, &foreign, 1_000).is_err());
        assert!(verify(SECRET, &mint(SECRET, "../admin", 1_060), 1_000).is_err());
        assert!(verify(SECRET, "not-a-link", 1_000).is_err());
    }
}
