//! Studio-owned delegation of existing human permissions to external agents.
mod client_metadata;
mod connections;
mod consent;
mod git_connections;
mod git_device;
mod git_oauth;
mod guard;
mod oauth;
mod registration;
mod thread_git;
pub use connections::{
    WEB_CLIENT, WEB_CLIENT_LABEL, WEBHOOK_CLIENT, cover, cover_created, create_internal,
    end_internal, renew_internal,
};
#[cfg(test)]
pub(crate) use git_connections::new_token as new_git_token;
pub use git_connections::{
    Ceiling, GitMember, TOKEN_PREFIX as GIT_TOKEN_PREFIX, authenticate_git_token, is_git_token,
};
use guard::drain_revoked;
pub use guard::{OperationGuard, operation_guard};
pub use registration::{
    CHATGPT_REDIRECT_URI, CLAUDE_REDIRECT_URI, CURSOR_WEB_REDIRECT_URI, Host, client_name, host,
};
pub use thread_git::{
    THREAD_GIT_TOKEN_PREFIX, ThreadGit, authenticate_thread_git_token, new_thread_git_token,
    thread_is_working,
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
            "/api/v1/agent-connections/browser-only",
            axum::routing::put(connections::set_browser_only),
        )
        .route(
            "/api/v1/agent-connections/{id}",
            delete(connections::revoke).patch(connections::rename),
        )
        .route(
            "/api/v1/agent-connections/{id}/reconnect",
            post(connections::reconnect),
        )
        .route(
            "/api/v1/agent-connections/{id}/projects",
            axum::routing::put(connections::set_projects),
        )
        .route(
            "/api/v1/git-connections",
            get(git_connections::list)
                .post(git_connections::create)
                .delete(git_connections::revoke_member),
        )
        .route(
            "/api/v1/git-connections/{id}",
            delete(git_connections::revoke),
        )
        .route(
            "/oauth/device_authorization",
            post(git_device::authorization)
                .layer(axum::middleware::from_fn(crate::auth::limits::device))
                .options(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route("/device", get(git_device::page))
        .route(
            "/api/v1/git-device",
            get(git_device::show).post(git_device::decide),
        )
        .route(
            "/oauth/revoke",
            post(oauth::revoke).options(|| async { axum::http::StatusCode::NO_CONTENT }),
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
    let token_endpoint = [
        "/oauth/token",
        "/oauth/register",
        "/oauth/revoke",
        "/oauth/device_authorization",
    ]
    .contains(&request.uri().path());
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
    let path = studio_core::env::var("SYSTEM_SERVICE_IDENTITY_FILE").map_err(|_| {
        configuration_identity_refusal(ConfigurationRefusal::IdentityFileUnavailable)
    })?;
    let identity = service_identity(&path)?;
    if studio_core::env::var("STUDIO_OIDC_ISSUER")
        .is_ok_and(|issuer| identity.principal().issuer() != issuer)
    {
        return Err(configuration_identity_refusal(
            ConfigurationRefusal::IssuerMismatch,
        ));
    }
    let verified = identity
        .verify_peer(token)
        .await
        .map_err(peer_identity_refusal)?;
    Ok(verified.principal)
}

fn peer_identity_refusal_reason(error: &system_identity::Error) -> &'static str {
    match error {
        system_identity::Error::InvalidPrincipal => "invalid_principal",
        system_identity::Error::InvalidTrust => "invalid_trust",
        system_identity::Error::InvalidToken => "invalid_token",
        system_identity::Error::Unavailable => "identity_unavailable",
        system_identity::Error::Rejected => "identity_rejected",
        system_identity::Error::NotServed => "identity_not_served",
        system_identity::Error::Failed => "identity_failed",
    }
}

fn peer_identity_refusal(error: system_identity::Error) -> AppError {
    let refusal = peer_identity_refusal_with_reason(peer_identity_refusal_reason(&error));
    match error {
        // The identity service decided nothing about this caller. The thread owner ends
        // a sandbox binding for good on a 4xx and waits out a 503, so an outage must
        // not read as a refusal.
        system_identity::Error::Unavailable | system_identity::Error::Failed => {
            AppError::IdentityUnanswered
        }
        _ => refusal,
    }
}

fn peer_identity_refusal_with_reason(reason: &'static str) -> AppError {
    tracing::warn!(
        name: "sandbox_identity_refused",
        site = "studio_principal_auth",
        reason,
        "sandbox_identity_refused"
    );
    AppError::Unauthorized
}

enum ConfigurationRefusal {
    IdentityFileUnavailable,
    IssuerMismatch,
    IdentityLoadFailed,
    IdentityCachePoisoned,
}

fn configuration_identity_refusal_reason(refusal: &ConfigurationRefusal) -> &'static str {
    match refusal {
        ConfigurationRefusal::IdentityFileUnavailable => "service_identity_file_unavailable",
        ConfigurationRefusal::IssuerMismatch => "issuer_mismatch",
        ConfigurationRefusal::IdentityLoadFailed => "service_identity_load_failed",
        ConfigurationRefusal::IdentityCachePoisoned => "service_identity_cache_unavailable",
    }
}

fn configuration_identity_refusal(refusal: ConfigurationRefusal) -> AppError {
    peer_identity_refusal_with_reason(configuration_identity_refusal_reason(&refusal))
}

/// Where Studio reaches its identity service when that is not the public issuer
/// address: a plain-HTTP listener on a loopback address in Studio's own pod or host
/// (the HTTPS in-cluster form of `system_identity` is also accepted, with the file's
/// `issuer_ca_file`, but Studio has no use for it).
/// A deployment sets it instead of the configuration file's `issuer_transport_origin`
/// when an earlier Studio, which refuses a key it does not know, reads the same file.
pub const ISSUER_TRANSPORT_ORIGIN: &str = "STUDIO_ISSUER_TRANSPORT_ORIGIN";

/// Load Studio's service identity, reaching the issuer through
/// [`ISSUER_TRANSPORT_ORIGIN`] when it is set. Studio's calls to the identity service
/// then do not depend on the public route to its own address.
pub(crate) fn load_service_identity(
    path: &std::path::Path,
) -> Result<system_identity::ServiceClient, system_identity::Error> {
    let origin = studio_core::env::var(ISSUER_TRANSPORT_ORIGIN)
        .ok()
        .filter(|origin| !origin.is_empty());
    system_identity::ServiceClient::load_with_transport_origin(path, origin.as_deref())
}

fn service_identity(path: &str) -> AppResult<system_identity::ServiceClient> {
    // Trust configuration is fixed for a running installation. The client still
    // rereads its private credential and rechecks live authorization each time.
    static IDENTITY: std::sync::Mutex<Option<(String, system_identity::ServiceClient)>> =
        std::sync::Mutex::new(None);
    let mut cached = IDENTITY
        .lock()
        .map_err(|_| configuration_identity_refusal(ConfigurationRefusal::IdentityCachePoisoned))?;
    if let Some((configured, identity)) = cached.as_ref()
        && configured == path
    {
        return Ok(identity.clone());
    }
    let identity = load_service_identity(std::path::Path::new(path))
        .map_err(|_| configuration_identity_refusal(ConfigurationRefusal::IdentityLoadFailed))?;
    *cached = Some((path.to_owned(), identity.clone()));
    Ok(identity)
}

/// Most projects one connection covers beside its home project.
pub const COVERED_PROJECTS_MAX: usize = 50;

/// The live connection row, acting in its home project. No policy is checked here. A
/// connection whose home project is archived is not live: its client signs in again and the
/// consent page offers only active projects.
async fn connection(state: &AppState, id: Uuid) -> AppResult<Grant> {
    connection_on(
        state,
        &state.pool,
        id,
        crate::auth::identity::AdministratorCheck::Read,
    )
    .await
}

async fn connection_on<'e>(
    state: &AppState,
    db: impl sqlx::PgExecutor<'e>,
    id: Uuid,
    check: crate::auth::identity::AdministratorCheck,
) -> AppResult<Grant> {
    const SQL: &str = "SELECT c.id,c.actor_id,c.org_id,c.project_id,c.client_id FROM agent_connections c JOIN users u ON u.id=c.actor_id JOIN projects p ON p.id=c.project_id AND p.archived_at IS NULL WHERE c.id=$1 AND c.revoked_at IS NULL AND c.expires_at>statement_timestamp() AND c.token_hash IS NOT NULL AND u.active AND (u.google_subject IS NULL OR u.google_subject NOT LIKE 'smoke:%' OR $2)";
    let sql = match check {
        crate::auth::identity::AdministratorCheck::Read => std::borrow::Cow::Borrowed(SQL),
        crate::auth::identity::AdministratorCheck::Write => {
            format!("{SQL} FOR SHARE OF c,u,p").into()
        }
    };
    sqlx::query_as::<_, Grant>(&sql)
        .bind(id)
        .bind(state.config.smoke_token.is_some())
        .fetch_optional(db)
        .await?
        .ok_or(AppError::Unauthorized)
}

/// Whether an active member's unrevoked, unexpired connection has an archived home project: it can't act now, but
/// can again once the project is restored.
pub async fn home_archived(pool: &sqlx::PgPool, id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_connections c JOIN projects p ON p.id=c.project_id WHERE c.id=$1 AND c.revoked_at IS NULL AND c.expires_at>now() AND p.archived_at IS NOT NULL AND authz_member_valid(c.org_id,c.actor_id))",
    )
    .bind(id)
    .fetch_one(pool)
    .await?)
}

/// Checks the captured member connection without synchronizing its hosted role.
pub async fn connection_matches(
    state: &AppState,
    id: Uuid,
    actor: Uuid,
    org: Uuid,
) -> AppResult<bool> {
    match connection(state, id).await {
        Ok(grant) => Ok(grant.actor_id == actor && grant.org_id == org),
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// When the connection's sign-in ends. A connection lasts 30 days and does not renew, so its
/// client reconnects after this time. `None` when the connection is no longer live.
pub async fn expires_at(
    state: &AppState,
    id: Uuid,
) -> AppResult<Option<chrono::DateTime<chrono::Utc>>> {
    Ok(sqlx::query_scalar(
        "SELECT expires_at FROM agent_connections WHERE id=$1 AND revoked_at IS NULL AND expires_at>now()",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?)
}

/// Whether this connection has opted out of the automatic agent-kit check on `read /`.
pub async fn agent_kit_declined(state: &AppState, id: Uuid) -> AppResult<bool> {
    let declined: Option<bool> = sqlx::query_scalar(
        "SELECT agent_kit_declined_at IS NOT NULL FROM agent_connections WHERE id=$1 AND revoked_at IS NULL AND expires_at>now()",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    Ok(declined.unwrap_or(false))
}

/// Record that this connection opted out of the automatic agent-kit check on `read /`.
/// Preserves the original timestamp if already declined. Returns `true` when an active
/// connection row was updated, or `false` if the connection was revoked, expired, or missing.
pub async fn decline_agent_kit(state: &AppState, id: Uuid) -> AppResult<bool> {
    let result = sqlx::query(
        "UPDATE agent_connections SET agent_kit_declined_at = COALESCE(agent_kit_declined_at, now()) WHERE id=$1 AND revoked_at IS NULL AND expires_at>now()",
    )
    .bind(id)
    .execute(&state.pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Re-read the grant and live Studio policy for its home project: the project a path without
/// a `projects/<project>` prefix means. A cached token is never authority.
///
/// Re-reads the tenant role, which may lock the bootstrap organization row on another
/// connection. Never call while this request holds an organization row: use
/// `recheck_member` before the transaction and `rechecked_grant` inside it.
pub async fn home_grant(state: &AppState, id: Uuid) -> AppResult<Grant> {
    let grant = connection(state, id).await?;
    crate::auth::tenant_roles::recheck_agent(state, grant.actor_id).await?;
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.project_id, "read")
        .await?;
    Ok(grant)
}

/// Re-read the grant and live Studio policy for one project. The grant returned acts in
/// `project`, which the connection must cover: its home project, or one the member added.
/// A project it does not cover is `Forbidden`, whatever the member's own access to it.
///
/// Re-reads the tenant role, which may lock the bootstrap organization row on another
/// connection. Never call while this request holds an organization row: use
/// `recheck_member` before the transaction and `rechecked_grant` inside it.
pub async fn active_grant(state: &AppState, id: Uuid, project: Uuid) -> AppResult<Grant> {
    let grant = covered(state, id, project).await?;
    crate::auth::tenant_roles::recheck_agent(state, grant.actor_id).await?;
    state
        .authz
        .check(grant.actor_id, grant.org_id, project, "read")
        .await?;
    Ok(grant)
}

/// Whether `grant` is an active, verified chat-link connection for `conversation` and `actor`
/// in `org`: the live link that started an ask of `conversation`, or, for an ask from a
/// channel thread (a recorded origin it has not left), a teammate's own live link in the same
/// chat workspace (whether they may steer it is `conversations::readers`). A direct message
/// records no origin, so it stays its starter's. Read-only: never mutates
/// `agent_connection_projects`.
pub async fn is_verified_chat_link<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    conversation: Uuid,
    grant: Uuid,
    actor: Uuid,
    org: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS( \
            SELECT 1 FROM chat_asks a \
            JOIN chat_links started ON started.id = a.link_id \
            JOIN chat_links l ON l.install_id = started.install_id \
            JOIN chat_installs i ON i.id = l.install_id \
            JOIN agent_connections c ON c.id = l.connection_id \
            WHERE a.invocation_id = $1 AND l.connection_id = $2 AND l.actor_id = $3 \
              AND i.org_id = $4 AND c.org_id = $4 AND c.actor_id = $3 \
              AND l.revoked_at IS NULL AND i.revoked_at IS NULL \
              AND c.revoked_at IS NULL AND c.expires_at > now() \
              AND (l.id = started.id OR EXISTS( \
                SELECT 1 FROM chat_ask_origins o \
                WHERE o.agent_conversation_id = a.invocation_id \
                  AND o.install_id = l.install_id AND o.continued_elsewhere_at IS NULL)) \
        )",
    )
    .bind(conversation)
    .bind(grant)
    .bind(actor)
    .bind(org)
    .fetch_one(executor)
    .await?)
}

/// Read-only variant of [`active_grant`] for verified chat links: skips `covers()` when the
/// connection is a live verified chat link for `conversation`, while still running
/// `recheck_agent` and live `authz.check(..., "read")`. Ordinary MCP connections still require
/// project coverage.
pub async fn active_grant_for_chat_link(
    state: &AppState,
    id: Uuid,
    project: Uuid,
    conversation: Uuid,
) -> AppResult<Grant> {
    let home = connection(state, id).await?;
    if home.project_id != project
        && !covers(&state.pool, id, project).await?
        && !is_verified_chat_link(&state.pool, conversation, id, home.actor_id, home.org_id).await?
    {
        return Err(AppError::Forbidden);
    }
    let grant = Grant {
        project_id: project,
        ..home
    };
    crate::auth::tenant_roles::recheck_agent(state, grant.actor_id).await?;
    state
        .authz
        .check(grant.actor_id, grant.org_id, project, "read")
        .await?;
    Ok(grant)
}

/// The live connection acting in `project`, which it must cover. No policy or role is read.
async fn covered(state: &AppState, id: Uuid, project: Uuid) -> AppResult<Grant> {
    let home = connection(state, id).await?;
    if home.project_id != project && !covers(&state.pool, id, project).await? {
        return Err(AppError::Forbidden);
    }
    Ok(Grant {
        project_id: project,
        ..home
    })
}

/// The member behind a connection, whose tenant role was confirmed before this request
/// opened a transaction: re-read, or taken from a read under half of `AGENT_RECHECK` old
/// (`tenant_roles::reusable`). Only `recheck_member` makes one.
pub struct RoleRechecked {
    grant: Uuid,
    actor: Uuid,
    /// When the role was confirmed; `None` when role sync is off and there is none.
    at: Option<std::time::Instant>,
}

/// Confirms the tenant role of the member behind connection `id` and commits any change,
/// so a decision read afterwards sees it. Call it before the request opens a transaction:
/// the role sync may lock the bootstrap organization row on another connection.
pub async fn recheck_member(state: &AppState, id: Uuid) -> AppResult<RoleRechecked> {
    let actor = connection(state, id).await?.actor_id;
    let at = crate::auth::tenant_roles::recheck_agent(state, actor).await?;
    Ok(RoleRechecked {
        grant: id,
        actor,
        at,
    })
}

/// `active_grant` for a member whose role `recheck_member` re-read: it reads the connection
/// and live Studio policy only, never the tenant role, so it is safe inside a transaction
/// that holds an organization row. A role confirmed `AGENT_RECHECK` or more ago is refused.
pub async fn rechecked_grant(
    state: &AppState,
    rechecked: &RoleRechecked,
    project: Uuid,
) -> AppResult<Grant> {
    rechecked_grant_on(state, rechecked, project, None).await
}

pub async fn rechecked_grant_on(
    state: &AppState,
    rechecked: &RoleRechecked,
    project: Uuid,
    mut db: Option<&mut sqlx::PgConnection>,
) -> AppResult<Grant> {
    if rechecked
        .at
        .is_some_and(|at| at.elapsed() >= crate::auth::tenant_roles::AGENT_RECHECK)
    {
        return Err(AppError::Unavailable(
            "Tenant role check is unavailable.".into(),
        ));
    }
    let grant = match db.as_deref_mut() {
        None => covered(state, rechecked.grant, project).await?,
        Some(db) => {
            let grant = connection_on(
                state,
                &mut *db,
                rechecked.grant,
                crate::auth::identity::AdministratorCheck::Write,
            )
            .await?;
            if grant.project_id != project && !covers(&mut *db, grant.id, project).await? {
                return Err(AppError::Forbidden);
            }
            Grant {
                project_id: project,
                ..grant
            }
        }
    };
    if grant.actor_id != rechecked.actor {
        return Err(AppError::Forbidden);
    }
    if let Some(db) = db {
        state
            .authz
            .check_in_tx(db, grant.actor_id, grant.org_id, project, "read")
            .await?;
    } else {
        state
            .authz
            .check(grant.actor_id, grant.org_id, project, "read")
            .await?;
    }
    Ok(grant)
}

/// The grant acting in a conversation's own project. A session keeps the project it started
/// in as its scope, whichever project its connection treats as home; a conversation without
/// a project acts in the home project.
///
/// Re-reads the tenant role, which may lock the bootstrap organization row on another
/// connection. Never call while this request holds an organization row: use
/// `recheck_member` before the transaction and `rechecked_grant` inside it.
pub async fn conversation_grant(
    state: &AppState,
    id: Uuid,
    org: Uuid,
    conversation: Uuid,
) -> AppResult<Grant> {
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM agent_conversations WHERE id=$1 AND org_id=$2")
            .bind(conversation)
            .bind(org)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::Forbidden)?;
    match project {
        Some(project) => active_grant(state, id, project).await,
        None => home_grant(state, id).await,
    }
}

/// Whether the connection covers the project. Coverage is not permission.
pub async fn covers<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    connection: Uuid,
    project: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT agent_connection_covers($1,$2)")
        .bind(connection)
        .bind(project)
        .fetch_one(executor)
        .await?)
}

/// One project a connection covers, as `read projects` lists it.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct CoveredProject {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    /// The project a path without a `projects/<project>` prefix means.
    pub home: bool,
}

/// Every project the connection covers, home first, then by name. Coverage is not permission:
/// a caller checks the member's live policy on a project before it acts or reads there.
pub async fn covering<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    connection: Uuid,
) -> AppResult<Vec<CoveredProject>> {
    Ok(sqlx::query_as("SELECT p.id,p.slug,p.name,p.id=c.project_id AS home FROM agent_connections c JOIN projects p ON p.org_id=c.org_id AND p.archived_at IS NULL AND agent_connection_covers(c.id,p.id) WHERE c.id=$1 ORDER BY p.id<>c.project_id,p.name,p.id")
        .bind(connection).fetch_all(executor).await?)
}

/// The projects this connection covers that its member can read now, home first, then by name.
pub async fn covered_projects(state: &AppState, grant: &Grant) -> AppResult<Vec<CoveredProject>> {
    let rows = covering(&state.pool, grant.id).await?;
    let mut readable = Vec::with_capacity(rows.len());
    for project in rows {
        match state
            .authz
            .check(grant.actor_id, grant.org_id, project.id, "read")
            .await
        {
            Ok(()) => readable.push(project),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(readable)
}

/// The grant acting in the project a path names by slug or ID, with that project. A project
/// the connection does not cover, or the member can no longer read, is `NotFound`: it names
/// nothing here.
pub async fn grant_in(
    state: &AppState,
    grant: &Grant,
    reference: &str,
) -> AppResult<(Grant, CoveredProject)> {
    let project: Option<CoveredProject> = sqlx::query_as("SELECT p.id,p.slug,p.name,p.id=c.project_id AS home FROM agent_connections c JOIN projects p ON p.org_id=c.org_id AND p.archived_at IS NULL AND agent_connection_covers(c.id,p.id) WHERE c.id=$1 AND (p.id::text=lower($2) OR p.slug=$2) ORDER BY p.id::text<>lower($2) LIMIT 1")
        .bind(grant.id).bind(reference).fetch_optional(&state.pool).await?;
    let project = project.ok_or(AppError::NotFound)?;
    match state
        .authz
        .check(grant.actor_id, grant.org_id, project.id, "read")
        .await
    {
        Ok(()) => Ok((
            Grant {
                project_id: project.id,
                ..grant.clone()
            },
            project,
        )),
        Err(AppError::Forbidden) => Err(AppError::NotFound),
        Err(error) => Err(error),
    }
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

/// Resolve the existing opaque agent token and hold revocation ordering through the call. The
/// grant acts in the connection's home project until a call names another (`grant_in`).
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
    let grant = home_grant(state, id).await?;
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
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1 AND archived_at IS NULL")
            .bind(id)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state.authz.check(actor, org, id, "read").await?;
    Ok(org)
}
async fn audit(conn: &mut sqlx::PgConnection, grant: &Grant, action: &str) -> AppResult<()> {
    // Settings can revoke a Slack connection without going through chat_links.
    if matches!(
        action,
        "agent_connection.revoke" | "agent_connection.projects"
    ) {
        return crate::authz::Authorization::bump_in_tx(
            conn,
            grant.org_id,
            grant.actor_id,
            grant.project_id,
            action,
            serde_json::json!({"connectionId":grant.id,"clientId":grant.client_id}),
        )
        .await;
    }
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
    audit_operation_on(
        state,
        grant,
        operation,
        arguments,
        serde_json::Map::new(),
        succeeded,
    )
    .await
}

/// `audit_operation` for an operation on a record another table owns: `subject` is the
/// identifiers that tie this connection to that record (a Source change's id, head and
/// operation id), stored beside the provenance. Identifiers only, never contents.
pub async fn audit_operation_on(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    arguments: &serde_json::Value,
    subject: serde_json::Map<String, serde_json::Value>,
    succeeded: bool,
) -> AppResult<()> {
    audit_operation_in(&state.pool, grant, operation, arguments, subject, succeeded).await
}

pub async fn audit_operation_in<'e>(
    db: impl sqlx::PgExecutor<'e>,
    grant: &Grant,
    operation: &str,
    arguments: &serde_json::Value,
    mut subject: serde_json::Map<String, serde_json::Value>,
    succeeded: bool,
) -> AppResult<()> {
    let key = ["operationId", "idempotencyKey"]
        .into_iter()
        .find_map(|name| arguments[name].as_str())
        .filter(|id| studio_core::operation_ids::validate_operation(id).is_ok());
    // The provenance fields win over a subject that names one of them.
    subject.extend(serde_json::Map::from_iter([
        ("grantId".to_owned(), serde_json::json!(grant.id)),
        ("clientId".to_owned(), serde_json::json!(grant.client_id)),
        ("operation".to_owned(), serde_json::json!(operation)),
        ("operationId".to_owned(), serde_json::json!(key)),
        ("succeeded".to_owned(), serde_json::json!(succeeded)),
    ]));
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'agent.operation',$4)")
        .bind(grant.org_id).bind(grant.actor_id).bind(grant.project_id)
        .bind(serde_json::Value::Object(subject))
        .execute(db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        AppError, ConfigurationRefusal, configuration_identity_refusal,
        configuration_identity_refusal_reason, peer_identity_refusal, peer_identity_refusal_reason,
    };
    use axum::{body::to_bytes, http::StatusCode, response::IntoResponse};
    use system_identity::Error;

    /// A role recheck a minute old no longer vouches for the member inside a transaction:
    /// the refusal is the existing unavailable one, before any read.
    #[tokio::test]
    async fn a_role_recheck_a_minute_old_is_refused() -> anyhow::Result<()> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")?;
        let state = crate::auth::identity_tests::state(pool).await?;
        let stale = |at| super::RoleRechecked {
            grant: uuid::Uuid::new_v4(),
            actor: uuid::Uuid::new_v4(),
            at,
        };
        let minute_ago = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(61))
            .expect("a clock past one minute");
        assert!(matches!(
            super::rechecked_grant(&state, &stale(Some(minute_ago)), uuid::Uuid::new_v4()).await,
            Err(AppError::Unavailable(message)) if message == "Tenant role check is unavailable."
        ));
        // With role sync off there is no role to age: the request goes on to the connection.
        assert!(matches!(
            super::rechecked_grant(&state, &stale(None), uuid::Uuid::new_v4()).await,
            Err(AppError::Database(_))
        ));
        Ok(())
    }

    #[test]
    fn peer_identity_refusal_reasons_match_typed_errors() {
        for (error, reason) in [
            (Error::InvalidPrincipal, "invalid_principal"),
            (Error::InvalidTrust, "invalid_trust"),
            (Error::InvalidToken, "invalid_token"),
            (Error::Unavailable, "identity_unavailable"),
            (Error::Rejected, "identity_rejected"),
            (Error::NotServed, "identity_not_served"),
            (Error::Failed, "identity_failed"),
        ] {
            assert_eq!(peer_identity_refusal_reason(&error), reason, "{error:?}");
        }
    }

    #[tokio::test]
    async fn peer_identity_refusals_preserve_unauthorized_response() {
        let baseline = AppError::Unauthorized.into_response();
        let expected_status = baseline.status();
        let expected_headers = baseline.headers().clone();
        let expected_body = to_bytes(baseline.into_body(), usize::MAX).await.unwrap();
        assert_eq!(expected_status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            expected_body.as_ref(),
            br#"{"error":"Sign in to continue."}"#
        );

        for error in [
            Error::InvalidPrincipal,
            Error::InvalidTrust,
            Error::InvalidToken,
            Error::Rejected,
            Error::NotServed,
        ] {
            let response = peer_identity_refusal(error).into_response();
            assert_eq!(response.status(), expected_status);
            assert_eq!(response.headers(), &expected_headers);
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(body, expected_body);
        }
    }

    /// An identity service that gave no usable answer decided nothing about the caller.
    /// A 401 would make the thread owner end the sandbox binding for good; a 503 is
    /// waited out.
    #[tokio::test]
    async fn an_unanswered_identity_check_is_unavailable_not_unauthorized() {
        for error in [Error::Unavailable, Error::Failed] {
            let response = peer_identity_refusal(error).into_response();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                body["error"],
                "The identity service did not answer. Try again."
            );
            // The agent's client sends a call again only when the 503 says so.
            assert!(system_service_lifecycle::wait::unreached_reply(
                503,
                Some(&body)
            ));
        }
    }

    async fn assert_configuration_refusal(refusal: ConfigurationRefusal, expected_reason: &str) {
        assert_eq!(
            configuration_identity_refusal_reason(&refusal),
            expected_reason
        );
        let baseline = AppError::Unauthorized.into_response();
        let response = configuration_identity_refusal(refusal).into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.status(), baseline.status());
        assert_eq!(response.headers(), baseline.headers());
        let expected_body = to_bytes(baseline.into_body(), usize::MAX).await.unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body.as_ref(), br#"{"error":"Sign in to continue."}"#);
        assert_eq!(body, expected_body);
    }

    #[tokio::test]
    async fn unavailable_identity_file_preserves_unauthorized_response() {
        assert_configuration_refusal(
            ConfigurationRefusal::IdentityFileUnavailable,
            "service_identity_file_unavailable",
        )
        .await;
    }

    #[tokio::test]
    async fn issuer_mismatch_preserves_unauthorized_response() {
        assert_configuration_refusal(ConfigurationRefusal::IssuerMismatch, "issuer_mismatch").await;
    }

    #[tokio::test]
    async fn identity_load_failure_preserves_unauthorized_response() {
        assert_configuration_refusal(
            ConfigurationRefusal::IdentityLoadFailed,
            "service_identity_load_failed",
        )
        .await;
    }

    #[tokio::test]
    async fn identity_cache_poisoning_preserves_unauthorized_response() {
        assert_configuration_refusal(
            ConfigurationRefusal::IdentityCachePoisoned,
            "service_identity_cache_unavailable",
        )
        .await;
    }
}
