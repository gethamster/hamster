use super::{
    config::{Mode, identifier, origin},
    identity, routes,
};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, header},
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use subtle::ConstantTimeEq;
use uuid::Uuid;

fn dashboard(state: &AppState) -> AppResult<()> {
    if state.config.federation.mode != Mode::Dashboard {
        return Err(AppError::NotFound);
    }
    Ok(())
}
fn bearer(headers: &HeaderMap) -> AppResult<&str> {
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1 {
        return Err(AppError::Unauthorized);
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .filter(|v| v.len() >= 32 && v.len() <= 512)
        .ok_or(AppError::Unauthorized)
}
fn digest(value: &str) -> String {
    super::super::hash(value)
}

pub(super) fn platform(state: &AppState, headers: &HeaderMap) -> AppResult<()> {
    dashboard(state)?;
    let expected = state
        .config
        .federation
        .platform_token
        .as_deref()
        .ok_or(AppError::Unauthorized)?;
    if digest(bearer(headers)?)
        .as_bytes()
        .ct_eq(digest(expected).as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(AppError::Unauthorized);
    }
    Ok(())
}

pub async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> AppResult<axum::http::StatusCode> {
    platform(&state, &headers)?;
    if !identifier(&id) {
        return Err(AppError::Invalid(
            "Studio cannot confirm this sign-in. Start sign-in again.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE federation_tenants SET active=false WHERE tenant_id=$1")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM federation_handoffs WHERE tenant_id=$1")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    tenant_id: String,
    organization_id: Uuid,
    origin: String,
    service_token: String,
    bootstrap_subject: Option<String>,
    bootstrap_provider: Option<String>,
    bootstrap_issuer: Option<String>,
}
// Conditional adoption is deliberately insert-only; an absent row cannot be locked.
fn create_only(headers: &HeaderMap) -> AppResult<bool> {
    let mut conditions = headers.get_all(header::IF_NONE_MATCH).iter();
    match (conditions.next(), conditions.next()) {
        (None, None) => Ok(false),
        (Some(value), None) if value == "*" => Ok(true),
        _ => Err(AppError::Invalid(
            "Invalid registration precondition.".into(),
        )),
    }
}
pub async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Registration>,
) -> AppResult<Json<Value>> {
    platform(&state, &headers)?;
    let create_only = create_only(&headers)?;
    if !identifier(&input.tenant_id)
        || input.organization_id.is_nil()
        || input.service_token.len() < 32
        || input.service_token.len() > 512
    {
        return Err(AppError::Invalid(
            "Studio cannot confirm this sign-in. Start sign-in again.".into(),
        ));
    }
    origin(&input.origin, state.config.federation.allow_loopback).map_err(|_| {
        AppError::Invalid("Studio cannot confirm this sign-in. Start sign-in again.".into())
    })?;
    let mut tx = state.pool.begin().await?;
    // Serialize registration of this tenant even when no row exists yet. The unique
    // insert below remains the authoritative protection against other writers.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&input.tenant_id)
        .execute(&mut *tx)
        .await?;
    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM federation_tenants WHERE tenant_id=$1 FOR UPDATE")
            .bind(&input.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
    if create_only && existing.is_some() {
        return Err(AppError::Conflict(
            "Tenant registration already exists.".into(),
        ));
    }
    if existing.is_some_and(|id| id != input.organization_id) {
        return Err(AppError::Conflict(
            "Registered tenant organization cannot change.".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO organizations(id,name,slug) VALUES($1,$2,$3) ON CONFLICT(id) DO NOTHING",
    )
    .bind(input.organization_id)
    .bind(&input.tenant_id)
    .bind(format!("tenant-{}", input.tenant_id))
    .execute(&mut *tx)
    .await?;
    let statement = if create_only {
        "INSERT INTO federation_tenants(tenant_id,org_id,origin,token_hash) VALUES($1,$2,$3,$4) ON CONFLICT(tenant_id) DO NOTHING"
    } else {
        "INSERT INTO federation_tenants(tenant_id,org_id,origin,token_hash) VALUES($1,$2,$3,$4) ON CONFLICT(tenant_id) DO UPDATE SET origin=excluded.origin,token_hash=excluded.token_hash,active=true"
    };
    let inserted = sqlx::query(statement)
        .bind(&input.tenant_id)
        .bind(input.organization_id)
        .bind(&input.origin)
        .bind(digest(&input.service_token))
        .execute(&mut *tx)
        .await?;
    if create_only && inserted.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "Tenant registration already exists.".into(),
        ));
    }
    if let Some(subject) = input.bootstrap_subject {
        let provider = input.bootstrap_provider.unwrap_or_else(|| "google".into());
        let issuer = input
            .bootstrap_issuer
            .unwrap_or_else(|| "https://accounts.google.com".into());
        if subject.is_empty()
            || subject.len() > 255
            || !routes::providers(&state)
                .iter()
                .any(|p| p.id == provider && p.issuer == issuer)
        {
            return Err(AppError::Invalid(
                "Studio cannot confirm this sign-in. Start sign-in again.".into(),
            ));
        }
        sqlx::query("INSERT INTO federation_invitations(provider,issuer,subject,org_id,administrator) VALUES($1,$2,$3,$4,true) ON CONFLICT DO NOTHING")
            .bind(provider).bind(issuer).bind(subject).bind(input.organization_id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(
        json!({"tenant_id":input.tenant_id,"organization_id":input.organization_id}),
    ))
}

async fn tenant(state: &AppState, headers: &HeaderMap) -> AppResult<(String, Uuid, String)> {
    dashboard(state)?;
    let row = sqlx::query(
        "SELECT tenant_id,org_id,origin FROM federation_tenants WHERE token_hash=$1 AND active",
    )
    .bind(digest(bearer(headers)?))
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    Ok((row.get("tenant_id"), row.get("org_id"), row.get("origin")))
}
pub async fn valid_request(state: &AppState, id: Uuid) -> AppResult<()> {
    dashboard(state)?;
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM federation_handoffs h JOIN federation_tenants t ON t.tenant_id=h.tenant_id WHERE h.id=$1 AND h.expires_at>now() AND t.active)")
        .bind(id).fetch_one(&state.pool).await?;
    if !valid {
        return Err(AppError::Unauthorized);
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    binding_hash: String,
}
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Start>,
) -> AppResult<Json<Value>> {
    let (id, _, _) = tenant(&state, &headers).await?;
    if input.binding_hash.len() != 64 || !input.binding_hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(AppError::Invalid(
            "Studio cannot confirm this sign-in. Start sign-in again.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT tenant_id FROM federation_tenants WHERE tenant_id=$1 FOR UPDATE")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM federation_handoffs WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM federation_handoffs WHERE tenant_id=$1")
            .bind(&id)
            .fetch_one(&mut *tx)
            .await?;
    if count >= 1000 {
        return Err(AppError::Unavailable(
            "Sign-in is busy. Try again shortly.".into(),
        ));
    }
    let request = Uuid::new_v4();
    sqlx::query("INSERT INTO federation_handoffs(id,tenant_id,binding_hash) VALUES($1,$2,$3)")
        .bind(request)
        .bind(id)
        .bind(input.binding_hash)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"request":request})))
}

#[derive(Serialize, Deserialize)]
pub struct SessionInfo {
    pub user_id: Uuid,
    pub organization_id: Uuid,
    pub tenant_id: String,
    pub upstream_session_id: Uuid,
    pub name: String,
    pub email: Option<String>,
    pub expires: i64,
    pub administrator: bool,
}
async fn session_info(
    state: &AppState,
    tenant_id: &str,
    org: Uuid,
    session: Uuid,
    user: Uuid,
) -> AppResult<SessionInfo> {
    if !super::super::session_active(state, session, user).await? {
        return Err(AppError::Unauthorized);
    }
    state.authz.check(user, org, org, "read").await?;
    let row=sqlx::query("SELECT u.name,u.email,floor(extract(epoch FROM s.expires_at))::bigint AS expires FROM browser_sessions s JOIN users u ON u.id=s.user_id WHERE s.id=$1 AND s.user_id=$2 AND s.expires_at>now() AND u.active")
        .bind(session).bind(user).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    Ok(SessionInfo {
        user_id: user,
        organization_id: org,
        tenant_id: tenant_id.into(),
        upstream_session_id: session,
        name: row.get("name"),
        email: row.get("email"),
        expires: row.get("expires"),
        administrator: state
            .authz
            .check(user, org, org, "manage_org")
            .await
            .is_ok(),
    })
}

pub async fn authorize(state: &AppState, user: CurrentUser, request: Uuid) -> AppResult<Response> {
    let row=sqlx::query("SELECT t.tenant_id,t.org_id,t.origin FROM federation_handoffs h JOIN federation_tenants t ON t.tenant_id=h.tenant_id WHERE h.id=$1 AND h.code_hash IS NULL AND h.expires_at>now() AND t.active")
        .bind(request).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    session_info(
        state,
        &row.get::<String, _>("tenant_id"),
        row.get("org_id"),
        user.session_id,
        user.user_id,
    )
    .await?;
    let code = super::super::random()?;
    let updated=sqlx::query("UPDATE federation_handoffs SET code_hash=$2,session_id=$3,user_id=$4,code_expires_at=now()+interval '60 seconds' WHERE id=$1 AND code_hash IS NULL AND expires_at>now()")
        .bind(request).bind(digest(&code)).bind(user.session_id).bind(user.user_id).execute(&state.pool).await?;
    if updated.rows_affected() != 1 {
        return Err(AppError::Unauthorized);
    }
    routes::redirect(&format!(
        "{}/auth/consume?request={request}&code={code}",
        row.get::<String, _>("origin")
    ))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    pub request: Uuid,
    pub code: String,
    pub binding_hash: String,
}
pub async fn exchange(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Exchange>,
) -> AppResult<Json<SessionInfo>> {
    let (id, org, _) = tenant(&state, &headers).await?;
    if input.code.len() != 43 || input.binding_hash.len() != 64 {
        return Err(AppError::Unauthorized);
    }
    let mut tx = state.pool.begin().await?;
    let row=sqlx::query("DELETE FROM federation_handoffs WHERE id=$1 AND tenant_id=$2 AND code_hash=$3 AND binding_hash=$4 AND expires_at>now() AND code_expires_at>now() RETURNING session_id,user_id")
        .bind(input.request).bind(&id).bind(digest(&input.code)).bind(input.binding_hash).fetch_optional(&mut *tx).await?.ok_or(AppError::Unauthorized)?;
    let result = session_info(&state, &id, org, row.get("session_id"), row.get("user_id")).await?;
    tx.commit().await?;
    Ok(Json(result))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub user_id: Uuid,
    pub session_id: Uuid,
}
pub async fn check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Check>,
) -> AppResult<Json<SessionInfo>> {
    let (id, org, _) = tenant(&state, &headers).await?;
    Ok(Json(
        session_info(&state, &id, org, input.session_id, input.user_id).await?,
    ))
}

async fn remote<T: serde::de::DeserializeOwned>(
    state: &AppState,
    path: &str,
    payload: &impl Serialize,
) -> AppResult<T> {
    let config = &state.config.federation;
    if config.mode != Mode::Tenant {
        return Err(AppError::NotFound);
    }
    let mut client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none());
    if let Some(ca) = &config.root_certificate {
        client = client.add_root_certificate(ca.clone());
    }
    let response = client
        .build()
        .map_err(|_| super::oidc::unavailable())?
        .post(format!(
            "{}{path}",
            config
                .dashboard_api_origin
                .as_ref()
                .or(config.dashboard_origin.as_ref())
                .ok_or(AppError::Unauthorized)?
        ))
        .bearer_auth(
            config
                .tenant_token
                .as_deref()
                .ok_or(AppError::Unauthorized)?,
        )
        .json(payload)
        .send()
        .await
        .map_err(|_| super::oidc::unavailable())?;
    if response.status() == axum::http::StatusCode::UNAUTHORIZED
        || response.status() == axum::http::StatusCode::FORBIDDEN
    {
        return Err(AppError::Unauthorized);
    }
    if !response.status().is_success() {
        return Err(super::oidc::unavailable());
    }
    let bytes = super::super::google::bounded_body(response, 65536).await?;
    serde_json::from_slice(&bytes).map_err(|_| super::oidc::unavailable())
}

pub async fn start(state: &AppState, headers: &HeaderMap) -> AppResult<Response> {
    if headers
        .get(header::ORIGIN)
        .is_some_and(|v| v.to_str().ok() != Some(&state.config.public_origin))
    {
        return Err(AppError::Forbidden);
    }
    let binding = super::super::random()?;
    #[derive(Deserialize)]
    struct Created {
        request: Uuid,
    }
    let created: Created = remote(
        state,
        "/internal/federation/handoffs",
        &json!({"binding_hash":digest(&binding)}),
    )
    .await?;
    let mut result = routes::redirect(&format!(
        "{}/auth/continue?request={}",
        state
            .config
            .federation
            .dashboard_origin
            .as_deref()
            .ok_or(AppError::Unauthorized)?,
        created.request
    ))?;
    super::super::set_cookie(state, &mut result, "handoff", &binding, 300)?;
    Ok(result)
}
#[derive(Deserialize)]
pub struct Consume {
    request: Uuid,
    code: String,
}
pub async fn consume(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Consume>,
) -> AppResult<Response> {
    super::super::reject_legacy_login()?;
    let binding = super::super::cookie(&headers, &super::super::cookie_name(&state, "handoff"))?;
    let info: SessionInfo = remote(
        &state,
        "/internal/federation/exchange",
        &Exchange {
            request: input.request,
            code: input.code,
            binding_hash: digest(&binding),
        },
    )
    .await?;
    if Some(&info.tenant_id) != state.config.federation.tenant_id.as_ref()
        || Some(info.organization_id) != state.config.federation.organization_id
    {
        return Err(AppError::Unauthorized);
    }
    let expires = info.expires.min(chrono::Utc::now().timestamp() + 3600);
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3) ON CONFLICT(id) DO NOTHING")
        .bind(info.user_id)
        .bind(&info.name)
        .bind(&info.email)
        .execute(&mut *tx)
        .await?;
    let active: bool = sqlx::query_scalar("SELECT active FROM users WHERE id=$1")
        .bind(info.user_id)
        .fetch_one(&mut *tx)
        .await?;
    if !active {
        return Err(AppError::Forbidden);
    }
    sqlx::query(
        "INSERT INTO organizations(id,name,slug) VALUES($1,$2,$3) ON CONFLICT(id) DO NOTHING",
    )
    .bind(info.organization_id)
    .bind(&info.tenant_id)
    .bind(format!("tenant-{}", info.tenant_id))
    .execute(&mut *tx)
    .await?;
    identity::install_membership(
        &mut tx,
        info.organization_id,
        info.user_id,
        info.administrator,
    )
    .await?;
    let session = Uuid::new_v4();
    let token = super::super::random()?;
    let csrf = super::super::random()?;
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,$4,'tenant',to_timestamp($5))")
        .bind(session).bind(info.user_id).bind(digest(&token)).bind(csrf).bind(expires as f64).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO federation_tenant_sessions(session_id,upstream_session_id,tenant_id) VALUES($1,$2,$3)").bind(session).bind(info.upstream_session_id).bind(info.tenant_id).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut result = routes::redirect("/")?;
    super::super::set_cookie(&state, &mut result, "handoff", "", 0)?;
    super::super::set_cookie(
        &state,
        &mut result,
        "session",
        &token,
        expires - chrono::Utc::now().timestamp(),
    )?;
    Ok(result)
}
pub async fn tenant_session_active(state: &AppState, session: Uuid, user: Uuid) -> AppResult<bool> {
    let Some(upstream)=sqlx::query_scalar::<_,Uuid>("SELECT upstream_session_id FROM federation_tenant_sessions WHERE session_id=$1 AND tenant_id=$2")
        .bind(session).bind(&state.config.federation.tenant_id).fetch_optional(&state.pool).await? else{return Ok(false);};
    let info: SessionInfo = match remote(
        state,
        "/internal/federation/session/check",
        &Check {
            user_id: user,
            session_id: upstream,
        },
    )
    .await
    {
        Ok(info) => info,
        Err(AppError::Unauthorized) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(info.user_id == user
        && Some(info.organization_id) == state.config.federation.organization_id
        && Some(&info.tenant_id) == state.config.federation.tenant_id.as_ref())
}
