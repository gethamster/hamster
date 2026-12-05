//! Renew the browser and identity-provider session together while Studio is in use.
use super::{
    AuthenticatedSession, cookie, cookie_name, identity::ZitadelClient, set_cookie,
};
#[cfg(test)]
use super::CurrentUser;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{extract::State, http::{HeaderMap, Method as AxumMethod}, response::Response};
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;
#[cfg(test)]
use sqlx::Row;

pub(super) const LIFETIME_SECONDS: i64 = 18 * 60 * 60;
pub(super) const LIFETIME: &str = "64800s";
const RENEW_AFTER_SECONDS: i64 = 60 * 60;

pub(super) async fn session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let auth = super::authenticated_session(&state, &headers, &AxumMethod::GET).await?;
    studio_core::onboarding::record_actor(Some(auth.user.user_id), None);
    let mut response = super::session_with_auth(&state, &auth, &headers).await?;
    if matches!(auth.login_kind.as_str(), "oidc" | "recovery") {
        let expires =
            renew_with_session(&state.pool, &ZitadelClient::for_state(&state)?, &auth).await?;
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

async fn renew_with_session(
    pool: &PgPool,
    identity: &ZitadelClient,
    auth: &AuthenticatedSession,
) -> AppResult<DateTime<Utc>> {
    if !auth.has_active_membership
        || auth.identity_issuer.as_deref() != Some(identity.config.issuer.as_str())
    {
        return Err(AppError::Unauthorized);
    }
    let Some(subject) = auth.identity_subject.as_deref() else {
        return Err(AppError::Unauthorized);
    };
    renew_loaded(
        pool,
        identity,
        auth.user.session_id,
        auth.user.user_id,
        auth.expires_at,
        auth.provider_session_id.as_deref(),
        subject,
    )
    .await
}

#[cfg(test)]
async fn renew(
    pool: &PgPool,
    identity: &ZitadelClient,
    user: CurrentUser,
) -> AppResult<DateTime<Utc>> {
    let row = sqlx::query("SELECT b.expires_at,b.provider_session_id,e.subject FROM browser_sessions b JOIN external_identities e ON e.id=b.identity_id JOIN users u ON u.id=b.user_id WHERE b.id=$1 AND b.user_id=$2 AND e.user_id=b.user_id AND e.issuer=$3 AND b.expires_at>now() AND u.active AND EXISTS(SELECT 1 FROM memberships WHERE user_id=u.id AND active)")
        .bind(user.session_id).bind(user.user_id).bind(&identity.config.issuer)
        .fetch_optional(pool).await?.ok_or(AppError::Unauthorized)?;
    let expires: DateTime<Utc> = row.get("expires_at");
    let provider_session: Option<String> = row.get("provider_session_id");
    let subject: String = row.get("subject");
    renew_loaded(
        pool,
        identity,
        user.session_id,
        user.user_id,
        expires,
        provider_session.as_deref(),
        &subject,
    )
    .await
}

async fn renew_loaded(
    pool: &PgPool,
    identity: &ZitadelClient,
    session_id: uuid::Uuid,
    user_id: uuid::Uuid,
    expires: DateTime<Utc>,
    provider_session: Option<&str>,
    subject: &str,
) -> AppResult<DateTime<Utc>> {
    if expires.timestamp() - Utc::now().timestamp() > LIFETIME_SECONDS - RENEW_AFTER_SECONDS {
        return Ok(expires);
    }
    let provider_session = provider_session.ok_or(AppError::Unauthorized)?;
    provider_expiration(identity, provider_session, subject).await?;
    identity
        .request(
            Method::PATCH,
            &format!(
                "/v2/sessions/{}",
                super::identity::segment(provider_session)?
            ),
            Some(json!({"lifetime": LIFETIME})),
        )
        .await
        .map_err(provider_error)?;
    // Read the provider's committed expiration, including after an uncertain prior refresh.
    let expires = provider_expiration(identity, provider_session, subject)
        .await?
        .min(Utc::now() + chrono::Duration::seconds(LIFETIME_SECONDS));
    sqlx::query_scalar("UPDATE browser_sessions SET expires_at=greatest(expires_at,$3) WHERE id=$1 AND user_id=$2 AND expires_at>now() RETURNING expires_at")
        .bind(session_id).bind(user_id).bind(expires)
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
