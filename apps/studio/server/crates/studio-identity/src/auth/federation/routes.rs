#[path = "read.rs"]
mod read;
use super::{
    config::{Mode, Provider},
    handoff, identity, oidc,
};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

#[derive(Default, Deserialize)]
pub struct LoginQuery {
    pub provider: Option<String>,
    pub request: Option<Uuid>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/tenants", get(tenants))
        .route("/auth/continue", get(continue_handoff))
        .route("/auth/consume", get(handoff::consume))
        .route("/internal/federation/tenants", post(handoff::register))
        .route(
            "/internal/federation/tenants/{id}",
            get(read::registration).delete(handoff::revoke),
        )
        .route("/internal/federation/handoffs", post(handoff::create))
        .route("/internal/federation/exchange", post(handoff::exchange))
        .route("/internal/federation/session/check", post(handoff::check))
}

pub fn providers(state: &AppState) -> Vec<Provider> {
    let configured = state.config.federation.providers.clone();
    if !configured.is_empty() {
        return configured;
    }
    match &state.config.google_client_id {
        Some(id) => vec![Provider {
            id: "google".into(),
            name: "Google".into(),
            issuer: "https://accounts.google.com".into(),
            client_id: id.clone(),
            client_secret_env: Some("STUDIO_GOOGLE_CLIENT_SECRET".into()),
        }],
        None => vec![],
    }
}

pub async fn login(state: AppState, headers: HeaderMap, input: LoginQuery) -> AppResult<Response> {
    if super::super::identity::IdentityConfig::from_env()?.is_some()
        && state.config.federation.mode != Mode::Tenant
        && std::env::var("STUDIO_IDENTITY_LEGACY_FEDERATION")
            .ok()
            .as_deref()
            != Some("true")
    {
        return Err(AppError::Unavailable(
            "Configure upstream sign-in through the dedicated identity service.".into(),
        ));
    }
    if state.config.federation.mode == Mode::Tenant {
        return handoff::start(&state, &headers).await;
    }
    if headers
        .get(header::ORIGIN)
        .is_some_and(|v| v.to_str().ok() != Some(&state.config.public_origin))
    {
        return Err(AppError::Forbidden);
    }
    let ps = providers(&state);
    let provider = ps
        .iter()
        .find(|p| input.provider.as_deref().is_none_or(|id| id == p.id))
        .ok_or_else(oidc::unavailable)?;
    if let Some(request) = input.request {
        handoff::valid_request(&state, request).await?;
    }
    let d = oidc::discover(provider, state.config.federation.allow_loopback).await?;
    let nonce = super::super::random()?;
    let verifier = super::super::random()?;
    let token = super::super::random()?;
    let binding = super::super::random()?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(170329411)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM federation_logins WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM federation_logins WHERE created_at>now()-interval '1 minute'",
    )
    .fetch_one(&mut *tx)
    .await?;
    if count >= 60 {
        return Ok(super::super::response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error":"Too many sign-in attempts. Try again shortly."}),
        ));
    }
    sqlx::query("INSERT INTO federation_logins(state_hash,binding_hash,provider,issuer,nonce,verifier,continuation) VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(super::super::hash(&token)).bind(super::super::hash(&binding)).bind(&provider.id).bind(&provider.issuer).bind(&nonce).bind(&verifier).bind(input.request).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut url = url::Url::parse(&d.authorization_endpoint).map_err(|_| oidc::unavailable())?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", provider.client_id.as_str()),
        (
            "redirect_uri",
            &format!("{}/auth/callback", state.config.public_origin),
        ),
        ("response_type", "code"),
        ("scope", "openid email profile"),
        ("state", &token),
        ("nonce", &nonce),
        (
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        ),
        ("code_challenge_method", "S256"),
    ]);
    let mut result = redirect(url.as_str())?;
    super::super::set_cookie(&state, &mut result, "login", &binding, 600)?;
    Ok(result)
}

pub async fn callback(
    state: AppState,
    headers: HeaderMap,
    code: Option<String>,
    token: Option<String>,
    error: Option<String>,
) -> AppResult<Response> {
    if state.config.federation.mode == Mode::Tenant || error.is_some() {
        return Err(AppError::Unauthorized);
    }
    let code = code
        .filter(|v| !v.is_empty() && v.len() <= 4096)
        .ok_or(AppError::Unauthorized)?;
    let token = token
        .filter(|v| v.len() == 43)
        .ok_or(AppError::Unauthorized)?;
    let binding = super::super::cookie(&headers, &super::super::cookie_name(&state, "login"))?;
    let row=sqlx::query("DELETE FROM federation_logins WHERE state_hash=$1 AND binding_hash=$2 AND expires_at>now() RETURNING provider,issuer,nonce,verifier,continuation")
        .bind(super::super::hash(&token)).bind(super::super::hash(&binding)).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    let ps = providers(&state);
    let provider = ps
        .iter()
        .find(|p| {
            p.id == row.get::<String, _>("provider") && p.issuer == row.get::<String, _>("issuer")
        })
        .ok_or(AppError::Unauthorized)?;
    let claims = oidc::exchange(
        provider,
        &code,
        &row.get::<String, _>("verifier"),
        &row.get::<String, _>("nonce"),
        &format!("{}/auth/callback", state.config.public_origin),
        state.config.federation.allow_loopback,
    )
    .await?;
    let (identity, user) = identity::admit(&state, provider, &claims).await?;
    let expires = claims.exp.min(chrono::Utc::now().timestamp() + 3600);
    let destination = row
        .get::<Option<Uuid>, _>("continuation")
        .map(|id| format!("/auth/continue?request={id}"))
        .unwrap_or_else(|| "/".into());
    identity::session_response(&state, identity, user, expires, &destination).await
}

pub fn redirect(destination: &str) -> AppResult<Response> {
    let mut result = super::super::response(StatusCode::SEE_OTHER, json!({}));
    result.headers_mut().insert(
        header::LOCATION,
        destination.parse().map_err(|_| AppError::Forbidden)?,
    );
    result.headers_mut().insert(
        header::REFERRER_POLICY,
        "no-referrer".parse().expect("fixed header"),
    );
    Ok(result)
}

#[derive(Deserialize)]
struct Continue {
    request: Uuid,
}
async fn continue_handoff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Continue>,
) -> AppResult<Response> {
    handoff::valid_request(&state, input.request).await?;
    match super::super::authenticated(&state, &headers, &axum::http::Method::GET).await {
        Ok(user) => handoff::authorize(&state, user, input.request).await,
        Err(AppError::Unauthorized) => redirect(&format!("/auth/login?request={}", input.request)),
        Err(error) => Err(error),
    }
}

async fn tenants(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    if state.config.federation.mode != Mode::Dashboard {
        return Err(AppError::NotFound);
    }
    let rows=sqlx::query("SELECT t.tenant_id,t.origin,o.name FROM federation_tenants t JOIN organizations o ON o.id=t.org_id JOIN memberships m ON m.org_id=t.org_id WHERE t.active AND m.user_id=$1 AND authz_member_valid(t.org_id,$1) ORDER BY o.name LIMIT 200")
        .bind(user.user_id).fetch_all(&state.pool).await?;
    Ok(Json(
        json!({"tenants":rows.iter().map(|r|json!({"id":r.get::<String,_>("tenant_id"),"name":r.get::<String,_>("name"),"url":format!("{}/auth/login",r.get::<String,_>("origin"))})).collect::<Vec<_>>()}),
    ))
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod read_tests;
