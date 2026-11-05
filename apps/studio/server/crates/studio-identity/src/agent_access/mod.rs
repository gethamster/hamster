//! Studio-owned delegation of existing human permissions to external agents.
mod connections;
mod consent;
mod oauth;
mod registration;
pub use registration::{
    CHATGPT_REDIRECT_URI, CLAUDE_REDIRECT_URI, CURSOR_WEB_REDIRECT_URI, Host, host,
};

use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, header},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClient {
    pub client_id: String,
    pub name: String,
    pub provider: String,
    pub redirect_uris: Vec<String>,
}

pub fn validate_config(config: &crate::config::Config) -> anyhow::Result<()> {
    registration::validate_setting()?;
    if let Some(secret) = &config.harness_service_secret {
        anyhow::ensure!(
            secret.len() >= 32,
            "Harness service secret must have at least 32 characters"
        );
    }
    let mut ids = std::collections::HashSet::new();
    for client in &config.agent_oauth_clients {
        anyhow::ensure!(
            !client.client_id.is_empty()
                && client.client_id.len() <= 200
                && ids.insert(&client.client_id),
            "OAuth client IDs must be nonempty and unique"
        );
        anyhow::ensure!(
            !client.client_id.starts_with(registration::PREFIX),
            "OAuth client IDs starting with `{}` are reserved for registered clients",
            registration::PREFIX
        );
        anyhow::ensure!(
            !client.name.trim().is_empty() && client.name.len() <= 200,
            "OAuth client name required"
        );
        anyhow::ensure!(
            ["claude", "openai", "grok", "other"].contains(&client.provider.as_str()),
            "Unknown agent provider"
        );
        anyhow::ensure!(
            !client.redirect_uris.is_empty() && client.redirect_uris.len() <= 20,
            "OAuth client needs 1 to 20 exact redirect URLs"
        );
        for uri in &client.redirect_uris {
            let url = url::Url::parse(uri)?;
            anyhow::ensure!(
                safe_url(&url) && url.as_str() == uri,
                "OAuth redirect must be exact canonical HTTPS or loopback HTTP URL"
            );
        }
    }
    Ok(())
}
/// The only page a sign-in may return to: an agent's pending consent on this origin.
pub(crate) fn consent_return(path: &str) -> Option<&str> {
    let printable = path.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    (path.starts_with("/oauth/authorize?") && path.len() <= 4096 && printable).then_some(path)
}
fn safe_url(url: &url::Url) -> bool {
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https" || url.scheme() == "http" && loopback)
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Grant {
    pub id: Uuid,
    pub actor_id: Uuid,
    pub org_id: Uuid,
    pub project_id: Uuid,
    pub client_id: String,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/agent-connections",
            get(connections::list).post(connections::create),
        )
        .route(
            "/api/v1/agent-connections/{id}",
            delete(connections::revoke).patch(connections::rename),
        )
        .route(
            "/api/v1/agent-connections/{id}/reconnect",
            post(connections::reconnect),
        )
        .route("/internal/agent-access/authenticate", post(authenticate))
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::metadata).options(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route(
            "/oauth/authorize",
            get(consent::page).post(oauth::authorize),
        )
        .route(
            "/oauth/token",
            post(oauth::token).options(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route(
            "/oauth/register",
            post(registration::register)
                .layer(axum::extract::DefaultBodyLimit::max(
                    registration::BODY_MAX_BYTES,
                ))
                .layer(axum::middleware::from_fn(crate::auth::limits::registration))
                .options(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .layer(axum::middleware::from_fn(no_store))
}
async fn no_store(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let metadata_endpoint = request.uri().path() == "/.well-known/oauth-authorization-server";
    // Browser-based MCP clients call these cross-origin, without credentials.
    let token_endpoint = ["/oauth/token", "/oauth/register"].contains(&request.uri().path());
    let mut response = next.run(request).await;
    if token_endpoint || metadata_endpoint {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            if token_endpoint {
                "POST, OPTIONS"
            } else {
                "GET, HEAD, OPTIONS"
            }
            .parse()
            .unwrap(),
        );
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            "content-type".parse().unwrap(),
        );
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert(header::PRAGMA, "no-cache".parse().unwrap());
    response
        .headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    response
}

pub async fn service_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<system_identity::Principal> {
    service_role(state, headers, "SYSTEM_AGENT_SERVICE_SUBJECT").await
}

/// The canonical principal of this System service, from its private identity configuration.
pub fn local_principal() -> AppResult<system_identity::Principal> {
    let path = studio_core::env::var("SYSTEM_SERVICE_IDENTITY_FILE")
        .map_err(|_| AppError::Unauthorized)?;
    Ok(service_identity(&path)?.principal().clone())
}

/// Host lifecycle authority is separate from the agent runtime's service identity.
pub async fn owner_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<system_identity::Principal> {
    service_role(state, headers, "SYSTEM_OWNER_SUBJECT").await
}

async fn service_role(
    state: &AppState,
    headers: &HeaderMap,
    variable: &str,
) -> AppResult<system_identity::Principal> {
    let principal = principal_auth(state, headers).await?;
    let expected = studio_core::env::var(variable).map_err(|_| AppError::Unauthorized)?;
    if principal.subject() != expected {
        return Err(AppError::Forbidden);
    }
    Ok(principal)
}

/// Authenticate identity only; callers must apply their resource and execution grants.
pub async fn principal_auth(
    _state: &AppState,
    headers: &HeaderMap,
) -> AppResult<system_identity::Principal> {
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1 {
        return Err(AppError::Unauthorized);
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let path = studio_core::env::var("SYSTEM_SERVICE_IDENTITY_FILE")
        .map_err(|_| AppError::Unauthorized)?;
    let identity = service_identity(&path)?;
    if studio_core::env::var("STUDIO_OIDC_ISSUER")
        .is_ok_and(|issuer| identity.principal().issuer() != issuer)
    {
        return Err(AppError::Unauthorized);
    }
    let verified = identity
        .verify_peer(token)
        .await
        .map_err(|_| AppError::Unauthorized)?;
    Ok(verified.principal)
}

fn service_identity(path: &str) -> AppResult<system_identity::ServiceClient> {
    // Trust configuration is fixed for a running installation. The client still
    // rereads its private credential and rechecks live authorization each time.
    static IDENTITY: std::sync::Mutex<Option<(String, system_identity::ServiceClient)>> =
        std::sync::Mutex::new(None);
    let mut cached = IDENTITY.lock().map_err(|_| AppError::Unauthorized)?;
    if let Some((configured, identity)) = cached.as_ref()
        && configured == path
    {
        return Ok(identity.clone());
    }
    let identity = system_identity::ServiceClient::load(std::path::Path::new(path))
        .map_err(|_| AppError::Unauthorized)?;
    *cached = Some((path.to_owned(), identity.clone()));
    Ok(identity)
}

/// A dedicated bounded connection keeps grant locks out of the workspace pool.
pub struct OperationGuard {
    connection: sqlx::PgConnection,
    _permit: tokio::sync::OwnedSemaphorePermit,
}
impl OperationGuard {
    pub async fn commit(self) -> AppResult<()> {
        use sqlx::Connection;
        let Self {
            connection,
            _permit,
        } = self;
        connection.close().await?;
        Ok(())
    }
}
/// Hold through one admitted capability call, not through a background Run.
/// Revocation commits first, so no new call is admitted, then waits up to
/// `REVOKE_DRAIN` for admitted calls to finish.
pub async fn operation_guard(state: &AppState, id: Uuid) -> AppResult<OperationGuard> {
    connection_guard(state, id, true).await
}
/// Under the load balancer's 30s backend timeout, so a slow drain never fails the revoke.
const REVOKE_DRAIN: &str = "10s";
/// Wait for calls admitted before a committed revocation. A long-running call must not
/// block the revocation itself: it is already in effect for every new call.
async fn drain_revoked(state: &AppState, id: Uuid) {
    let drained = async {
        let guard = connection_guard_within(state, id, false, REVOKE_DRAIN).await?;
        guard.commit().await
    };
    if let Err(error) = drained.await {
        tracing::warn!(connection = %id, %error, "revoked agent connection still has calls in flight");
    }
}
async fn connection_guard(state: &AppState, id: Uuid, shared: bool) -> AppResult<OperationGuard> {
    connection_guard_within(state, id, shared, "30s").await
}
async fn connection_guard_within(
    state: &AppState,
    id: Uuid,
    shared: bool,
    timeout: &str,
) -> AppResult<OperationGuard> {
    use sqlx::Connection;
    static READERS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    static WRITERS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    let slots = if shared { &READERS } else { &WRITERS };
    let permit = slots
        .get_or_init(|| {
            std::sync::Arc::new(tokio::sync::Semaphore::new(if shared { 8 } else { 4 }))
        })
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            AppError::Unavailable("Agent operations are busy. Try again shortly.".into())
        })?;
    let mut connection = sqlx::PgConnection::connect_with(&state.pool.connect_options()).await?;
    sqlx::query("SELECT set_config('statement_timeout',$1,false)")
        .bind(timeout)
        .execute(&mut connection)
        .await?;
    let query = if shared {
        "SELECT pg_advisory_lock_shared($1)"
    } else {
        "SELECT pg_advisory_lock($1)"
    };
    sqlx::query(query)
        .bind(grant_key(id))
        .execute(&mut connection)
        .await?;
    Ok(OperationGuard {
        connection,
        _permit: permit,
    })
}
fn grant_key(id: Uuid) -> i64 {
    i64::from_be_bytes(id.as_bytes()[..8].try_into().expect("UUID prefix")) ^ 0x4167656e74477261
}
/// Re-read both the grant and live Studio policy; a cached token is never authority.
pub async fn active_grant(state: &AppState, id: Uuid) -> AppResult<Grant> {
    let grant = sqlx::query_as::<_, Grant>("SELECT c.id,c.actor_id,c.org_id,c.project_id,c.client_id FROM agent_connections c JOIN users u ON u.id=c.actor_id WHERE c.id=$1 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND u.active AND (u.google_subject IS NULL OR u.google_subject NOT LIKE 'smoke:%' OR $2)")
        .bind(id).bind(state.config.smoke_token.is_some()).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.project_id, "read")
        .await?;
    Ok(grant)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    token: String,
}
async fn authenticate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Credential>,
) -> AppResult<Json<Grant>> {
    service_auth(&state, &headers).await?;
    let (grant, guard) = authenticate_token(&state, &input.token).await?;
    guard.commit().await?;
    Ok(Json(grant))
}

/// Resolve the existing opaque agent token and hold revocation ordering through the call.
pub async fn authenticate_token(
    state: &AppState,
    token: &str,
) -> AppResult<(Grant, OperationGuard)> {
    if token.len() != 43 {
        return Err(AppError::Unauthorized);
    }
    let id: Uuid = sqlx::query_scalar("SELECT id FROM agent_connections WHERE token_hash=$1")
        .bind(hash(token))
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let guard = operation_guard(state, id).await?;
    let grant = active_grant(state, id).await?;
    let used = sqlx::query("UPDATE agent_connections SET last_used_at=now() WHERE id=$1 AND token_hash=$2 AND revoked_at IS NULL AND expires_at>now()")
        .bind(id).bind(hash(token)).execute(&state.pool).await?;
    if used.rows_affected() != 1 {
        return Err(AppError::Unauthorized);
    }
    Ok((grant, guard))
}

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
fn random() -> AppResult<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| AppError::Unavailable("Agent connection is unavailable.".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
async fn project(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Uuid> {
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    state.authz.check(actor, org, id, "read").await?;
    Ok(org)
}
async fn audit(conn: &mut sqlx::PgConnection, grant: &Grant, action: &str) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(action)
    .bind(serde_json::json!({"connectionId":grant.id,"clientId":grant.client_id}))
    .execute(conn)
    .await?;
    Ok(())
}

/// Record only operation provenance; never document contents or opaque credentials. The
/// change's key is `operationId`, or `idempotencyKey` for a Discovery ask.
pub async fn audit_operation(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    arguments: &serde_json::Value,
    succeeded: bool,
) -> AppResult<()> {
    let key = ["operationId", "idempotencyKey"]
        .into_iter()
        .find_map(|name| arguments[name].as_str())
        .filter(|id| studio_core::operation_ids::validate_operation(id).is_ok());
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'agent.operation',$4)")
        .bind(grant.org_id).bind(grant.actor_id).bind(grant.project_id)
        .bind(serde_json::json!({"grantId":grant.id,"clientId":grant.client_id,"operation":operation,"operationId":key,"succeeded":succeeded}))
        .execute(&state.pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn sign_in_returns_only_to_consent_on_this_origin() {
        let ok = |path: &str| super::consent_return(path).is_some();
        assert!(ok("/oauth/authorize?client_id=dcr_x&state=a%20b"));
        assert!(!ok("/"));
        assert!(!ok("//evil.example/oauth/authorize?x"));
        assert!(!ok("https://evil.example/oauth/authorize?x"));
        assert!(!ok("/oauth/authorize"));
        assert!(!ok("/oauth/authorize?x\r\nSet-Cookie: a=b"));
        assert!(!ok("/oauth/authorize?a b"));
        assert!(!ok("/oauth/authorize?\\evil"));
        assert!(!ok(&format!("/oauth/authorize?{}", "a".repeat(5000))));
    }
}
