//! Renew the browser and identity-provider session together while Studio is in use.
use super::{CurrentUser, cookie, cookie_name, identity::ZitadelClient, set_cookie};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{extract::State, http::HeaderMap, response::Response};
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

pub(super) const LIFETIME_SECONDS: i64 = 18 * 60 * 60;
pub(super) const LIFETIME: &str = "64800s";
const RENEW_AFTER_SECONDS: i64 = 60 * 60;

pub(super) async fn session(
    State(state): State<AppState>,
    headers: HeaderMap,
    user: CurrentUser,
) -> AppResult<Response> {
    let mut response = super::session(State(state.clone()), user, &headers).await?;
    let kind: String = sqlx::query_scalar(
        "SELECT login_kind FROM browser_sessions WHERE id=$1 AND user_id=$2 AND expires_at>now()",
    )
    .bind(user.session_id)
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    if matches!(kind.as_str(), "oidc" | "recovery") {
        let expires = renew(&state.pool, &ZitadelClient::for_state(&state)?, user).await?;
        let token = cookie(&headers, &cookie_name(&state, "session"))?;
        set_cookie(
            &state,
            &mut response,
            "session",
            &token,
            expires.timestamp() - Utc::now().timestamp(),
        )?;
    }
    Ok(response)
}

async fn renew(
    pool: &PgPool,
    identity: &ZitadelClient,
    user: CurrentUser,
) -> AppResult<DateTime<Utc>> {
    let row = sqlx::query("SELECT b.expires_at,b.provider_session_id,e.subject FROM browser_sessions b JOIN external_identities e ON e.id=b.identity_id JOIN users u ON u.id=b.user_id WHERE b.id=$1 AND b.user_id=$2 AND e.user_id=b.user_id AND e.issuer=$3 AND b.expires_at>now() AND u.active AND EXISTS(SELECT 1 FROM memberships WHERE user_id=u.id AND active)")
        .bind(user.session_id).bind(user.user_id).bind(&identity.config.issuer)
        .fetch_optional(pool).await?.ok_or(AppError::Unauthorized)?;
    let expires: DateTime<Utc> = row.get("expires_at");
    if expires.timestamp() - Utc::now().timestamp() > LIFETIME_SECONDS - RENEW_AFTER_SECONDS {
        return Ok(expires);
    }
    let provider_session: Option<String> = row.get("provider_session_id");
    let provider_session = provider_session.ok_or(AppError::Unauthorized)?;
    let subject: String = row.get("subject");
    provider_expiration(identity, &provider_session, &subject).await?;
    identity
        .request(
            Method::PATCH,
            &format!(
                "/v2/sessions/{}",
                super::identity::segment(&provider_session)?
            ),
            Some(json!({"lifetime": LIFETIME})),
        )
        .await
        .map_err(provider_error)?;
    // Read the provider's committed expiration, including after an uncertain prior refresh.
    let expires = provider_expiration(identity, &provider_session, &subject)
        .await?
        .min(Utc::now() + chrono::Duration::seconds(LIFETIME_SECONDS));
    sqlx::query_scalar("UPDATE browser_sessions SET expires_at=greatest(expires_at,$3) WHERE id=$1 AND user_id=$2 AND expires_at>now() RETURNING expires_at")
        .bind(user.session_id).bind(user.user_id).bind(expires)
        .fetch_optional(pool).await?.ok_or(AppError::Unauthorized)
}

async fn provider_expiration(
    identity: &ZitadelClient,
    session: &str,
    subject: &str,
) -> AppResult<DateTime<Utc>> {
    let provider = identity
        .get_session(session)
        .await
        .map_err(|error| match error {
            AppError::NotFound => AppError::Unauthorized,
            error => error,
        })?;
    provider_expiry(&provider, subject)
}

fn provider_expiry(provider: &Value, subject: &str) -> AppResult<DateTime<Utc>> {
    if provider
        .pointer("/session/factors/user/id")
        .and_then(Value::as_str)
        != Some(subject)
    {
        return Err(AppError::Unauthorized);
    }
    provider
        .pointer("/session/expirationDate")
        .and_then(Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
        .filter(|expires| *expires > Utc::now())
        .ok_or(AppError::Unauthorized)
}

pub(super) fn provider_error(error: AppError) -> AppError {
    match error {
        AppError::Unauthorized | AppError::Forbidden => AppError::Unavailable(
            "Studio cannot verify sign-in right now. Try again in a few minutes.".into(),
        ),
        error => error,
    }
}

#[cfg(test)]
#[path = "identity_sessions_tests.rs"]
mod tests;
