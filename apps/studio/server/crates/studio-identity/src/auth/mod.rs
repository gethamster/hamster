//! Studio-owned authentication, adapted from Adam's browser_auth.rs/auth.rs.
//! Google credentials and opaque browser sessions never reach the harness.
pub mod agents;
mod desktop;
pub mod email_verification;
pub mod federation;
mod git;
pub use git::bump_refs as bump_our_git_refs;
pub use git::check_delivery_credential as check_our_git_delivery_credential;
pub use git::git_token_reader as our_git_token_reader;
pub use git::member_token as our_git_member_token;
mod google;
pub mod identity;
pub mod identity_admin;
mod identity_connections;
mod identity_sessions;
mod invitation_mail;
pub(crate) mod limits;
pub use limits::registration as registration_limit;
pub mod local;
mod local_link;
pub(crate) mod tenant_roles;

pub use tenant_roles::role_sync;

use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Query, State},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
pub struct CurrentUser {
    pub user_id: Uuid,
    pub session_id: Uuid,
}
/// The person an agent connection acts as, set on a request the agent settings door sends
/// in-process to a Settings page's own route. Only `Caller::person` makes one, after it
/// re-reads the connection, and no client can put a request extension on the wire.
#[derive(Clone, Copy)]
pub struct AgentPerson(Uuid);

impl AgentPerson {
    pub(crate) fn of(user_id: Uuid) -> Self {
        Self(user_id)
    }
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> AppResult<Self> {
        if let Some(AgentPerson(user_id)) = parts.extensions.get::<AgentPerson>().copied() {
            let active: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND active)")
                    .bind(user_id)
                    .fetch_one(&state.pool)
                    .await?;
            if !active {
                return Err(AppError::Unauthorized);
            }
            return Ok(CurrentUser {
                user_id,
                session_id: Uuid::nil(),
            });
        }
        let user = authenticated(state, &parts.headers, &parts.method).await?;
        studio_core::onboarding::record_actor(Some(user.user_id), None);
        Ok(user)
    }
}

/// Identifies the signed-in user from the browser session cookie without requiring
/// a CSRF header (for read-only telemetry sinks like `navigator.sendBeacon`).
pub async fn identify_session(state: &AppState, headers: &HeaderMap) -> Option<Uuid> {
    authenticated(state, headers, &Method::GET)
        .await
        .ok()
        .map(|u| {
            studio_core::onboarding::record_actor(Some(u.user_id), None);
            u.user_id
        })
}
fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
fn random() -> AppResult<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| {
        AppError::Unavailable("Sign-in is unavailable. Try again in a few minutes.".into())
    })?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
fn cookie_name(state: &AppState, kind: &str) -> String {
    let prefix = if state.config.public_origin.starts_with("https://") {
        "__Host-"
    } else {
        ""
    };
    format!(
        "{prefix}studio-{kind}-{}",
        &hash(&state.config.public_origin)[..12]
    )
}
fn cookie(headers: &HeaderMap, name: &str) -> AppResult<String> {
    let mut found = None;
    for raw in headers.get_all(header::COOKIE) {
        for part in raw.to_str().map_err(|_| AppError::Unauthorized)?.split(';') {
            if let Some((key, value)) = part.trim().split_once('=')
                && key == name
            {
                if found.is_some() || value.len() != 43 {
                    return Err(AppError::Unauthorized);
                }
                found = Some(value.to_owned());
            }
        }
    }
    found.ok_or(AppError::Unauthorized)
}
fn set_cookie(
    state: &AppState,
    response: &mut Response,
    kind: &str,
    value: &str,
    age: i64,
) -> AppResult<()> {
    let secure = if state.config.public_origin.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let value = format!(
        "{}={value}; Path=/{secure}; HttpOnly; SameSite=Lax; Max-Age={age}",
        cookie_name(state, kind)
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        value
            .parse()
            .map_err(|_| AppError::Internal(anyhow::anyhow!("invalid session cookie")))?,
    );
    Ok(())
}
fn response(status: StatusCode, value: Value) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}
fn origin_check(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    csrf: &str,
) -> AppResult<()> {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if origin.is_some_and(|v| v != state.config.public_origin) {
        return Err(AppError::Forbidden);
    }
    if !safe {
        let supplied = headers
            .get("x-studio-csrf")
            .and_then(|v| v.to_str().ok())
            .ok_or(AppError::Forbidden)?;
        if origin != Some(&state.config.public_origin)
            || hash(supplied)
                .as_bytes()
                .ct_eq(hash(csrf).as_bytes())
                .unwrap_u8()
                != 1
        {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}
fn session_kind_allowed(kind: &str) -> AppResult<bool> {
    Ok(identity::IdentityConfig::from_env()?.is_none() || matches!(kind, "oidc" | "recovery"))
}
fn reject_legacy_login() -> AppResult<()> {
    if identity::IdentityConfig::from_env()?.is_some() {
        return Err(AppError::Conflict(
            "Sign in through this installation's dedicated identity service.".into(),
        ));
    }
    Ok(())
}
pub(super) async fn profile<'db>(
    db: impl sqlx::PgExecutor<'db>,
    user: Uuid,
    lock: bool,
) -> AppResult<(String, Option<String>)> {
    let mut query = sqlx::QueryBuilder::new("SELECT name, email FROM users WHERE active AND id = ");
    query.push_bind(user);
    if lock {
        query.push(" FOR UPDATE");
    }
    query
        .build_query_as()
        .fetch_optional(db)
        .await?
        .ok_or(AppError::Unauthorized)
}

pub(super) struct AuthenticatedSession {
    pub user: CurrentUser,
    pub csrf_token: String,
    pub login_kind: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub provider_session_id: Option<String>,
    pub identity_subject: Option<String>,
    pub identity_issuer: Option<String>,
    pub has_active_membership: bool,
    pub is_installation_admin: bool,
}

pub(super) async fn authenticated_session(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> AppResult<AuthenticatedSession> {
    let token = cookie(headers, &cookie_name(state, "session"))?;
    let configured_issuer = identity::IdentityConfig::from_env()?.map(|c| c.issuer);
    let row = sqlx::query(
        "SELECT s.id, s.user_id, s.csrf_token, s.login_kind, s.expires_at, \
                u.google_subject, s.provider_session_id, s.provider_verified_at, \
                e.subject AS identity_subject, e.issuer AS identity_issuer, \
                CASE WHEN s.login_kind IN ('oidc','recovery') \
                     THEN EXISTS(SELECT 1 FROM memberships WHERE user_id=u.id AND active) \
                     ELSE false END AS has_active_membership, \
                CASE WHEN $2::text IS NOT NULL AND s.login_kind IN ('oidc','recovery') AND e.issuer = $2 \
                     THEN EXISTS(SELECT 1 FROM identity_administrators a WHERE a.identity_id = e.id) \
                     ELSE false END AS is_installation_admin \
         FROM browser_sessions s \
         JOIN users u ON u.id = s.user_id \
         LEFT JOIN external_identities e ON e.id = s.identity_id AND e.user_id = u.id \
         WHERE s.session_hash = $1 AND s.expires_at > now() AND u.active",
    )
    .bind(hash(&token))
    .bind(configured_issuer.as_deref())
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let kind: String = row.get("login_kind");
    if !session_kind_allowed(&kind)? {
        return Err(AppError::Unauthorized);
    }
    let session_id: Uuid = row.get("id");
    let user_id: Uuid = row.get("user_id");
    let provider_session_id: Option<String> = row.get("provider_session_id");
    let identity_subject: Option<String> = row.get("identity_subject");
    let identity_issuer: Option<String> = row.get("identity_issuer");
    let has_active_membership: bool = row.get("has_active_membership");
    if matches!(kind.as_str(), "oidc" | "recovery")
        && !identity::active_with_session(
            state,
            identity::ActiveSessionRow {
                id: session_id,
                user_id,
                provider_session_id: provider_session_id.clone(),
                provider_verified_at: row.get("provider_verified_at"),
                subject: identity_subject.clone(),
                issuer: identity_issuer.clone(),
                has_active_membership,
            },
        )
        .await?
    {
        return Err(AppError::Unauthorized);
    }
    if kind == "smoke" && state.config.smoke_token.is_none() {
        return Err(AppError::Unauthorized);
    }
    if kind == "federation"
        && !federation::identity_session_active(state, session_id, user_id).await?
    {
        return Err(AppError::Unauthorized);
    }
    if kind == "tenant" && !federation::tenant_session_active(state, session_id, user_id).await? {
        return Err(AppError::Unauthorized);
    }
    if kind == "local" && !local::session_active(state, user_id).await? {
        return Err(AppError::Unauthorized);
    }
    if kind == "google" {
        let subject: String = row.get("google_subject");
        if state.config.bootstrap_subject.as_deref() != Some(subject.as_str()) {
            let invited: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM browser_invitations i JOIN memberships m ON m.org_id=i.org_id WHERE i.google_subject=$1 AND m.user_id=$2 AND m.active AND i.revoked_at IS NULL AND (i.expires_at IS NULL OR i.expires_at>now()))")
                .bind(&subject).bind(user_id).fetch_one(&state.pool).await?;
            if !invited {
                return Err(AppError::Unauthorized);
            }
        }
    }
    let csrf_token: String = row.get("csrf_token");
    origin_check(state, headers, method, &csrf_token)?;
    Ok(AuthenticatedSession {
        user: CurrentUser {
            user_id,
            session_id,
        },
        csrf_token,
        login_kind: kind,
        expires_at: row.get("expires_at"),
        provider_session_id,
        identity_subject,
        identity_issuer,
        has_active_membership,
        is_installation_admin: row.get("is_installation_admin"),
    })
}

async fn authenticated(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> AppResult<CurrentUser> {
    Ok(authenticated_session(state, headers, method).await?.user)
}
pub fn router() -> Router<AppState> {
    Router::new()
        .merge(federation::router())
        .merge(local::router())
        .merge(identity::router())
        .merge(identity_admin::router())
        .merge(identity_connections::router())
        .merge(desktop::router())
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/session", get(identity_sessions::session))
        .route("/auth/logout", post(logout))
        .route("/auth/smoke", post(smoke))
        .route("/auth/local", get(local_link::redeem))
        .layer(axum::middleware::from_fn(limits::middleware))
        .merge(git::router().layer(axum::middleware::from_fn(limits::git)))
        .layer(axum::middleware::from_fn(no_store))
}
async fn no_store(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}
/// The only pages a sign-in started at `/auth/login` may return to on this origin, checked
/// when it starts; completion checks the stored page with `signin::return_path` only.
pub fn sign_in_return(path: &str) -> Option<&str> {
    if let Some(request) = path.strip_prefix("/build-runner?request=") {
        return Uuid::try_parse(request)
            .is_ok_and(|id| id.to_string() == request)
            .then_some(path);
    }
    consent_return(path)
        .or_else(|| preview_return(path))
        .or_else(|| device_return(path))
        .or_else(|| canonical_studio_return(path))
        .or_else(|| media_return(path))
}
/// Canonical path-based Studio deep links (`/threads/<uuid>`, `/projects/<uuid>/changes/<id>`,
/// `/projects/<uuid>/knowledge/<uuid>`, `/projects/<uuid>/incidents/<uuid>`) with optional query.
fn canonical_studio_return(path: &str) -> Option<&str> {
    let printable = path.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    if path.len() > 4096
        || !path.starts_with('/')
        || path.starts_with("//")
        || !printable
        || path.contains('#')
    {
        return None;
    }
    let pathname = path
        .split_once('?')
        .map_or(path, |(p, _)| p)
        .trim_end_matches('/');
    let segments: Vec<&str> = pathname.split('/').filter(|s| !s.is_empty()).collect();
    let valid = match segments.as_slice() {
        ["threads", id] => Uuid::try_parse(id).is_ok(),
        ["projects", project, "changes", change] => {
            if Uuid::try_parse(project).is_err() {
                false
            } else {
                let decoded = change.replace("%3A", ":").replace("%3a", ":");
                if let Some((kind, rest)) = decoded.split_once(':') {
                    match kind {
                        "submission" => Uuid::try_parse(rest).is_ok(),
                        "thread" => match rest.split_once(':') {
                            Some((t, r)) => {
                                Uuid::try_parse(t).is_ok() && Uuid::try_parse(r).is_ok()
                            }
                            None => Uuid::try_parse(rest).is_ok(),
                        },
                        "github" => rest.split_once(':').is_some_and(|(repo, num)| {
                            repo.parse::<i64>().is_ok_and(|id| id > 0)
                                && num.parse::<u64>().is_ok_and(|n| n > 0)
                        }),
                        _ => false,
                    }
                } else {
                    Uuid::try_parse(&decoded).is_ok()
                }
            }
        }
        ["projects", project, "knowledge", doc] => {
            Uuid::try_parse(project).is_ok() && Uuid::try_parse(doc).is_ok()
        }
        ["projects", project, "incidents", id] => {
            Uuid::try_parse(project).is_ok() && Uuid::try_parse(id).is_ok()
        }
        _ => false,
    };
    valid.then_some(path)
}
/// A canonical media item page, `/api/v1/media/<uuid>` with optional `?theme=light|dark`.
fn media_return(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api/v1/media/")?;
    let (id, query) = match rest.split_once('?') {
        Some((id, query)) => (id, Some(query)),
        None => (rest, None),
    };
    let valid_id = Uuid::try_parse(id).is_ok_and(|u| u.to_string() == id);
    let valid_query = matches!(query, None | Some("theme=light") | Some("theme=dark"));
    (valid_id && valid_query).then_some(path)
}
/// The Git device sign-in page, with or without the code the machine printed.
fn device_return(path: &str) -> Option<&str> {
    let code = |c: &str| c.len() == 9 && c.bytes().all(|b| b.is_ascii_uppercase() || b == b'-');
    (path == "/device" || path.strip_prefix("/device?user_code=").is_some_and(code)).then_some(path)
}
/// An agent's pending consent on this origin.
pub(crate) fn consent_return(path: &str) -> Option<&str> {
    let printable = path.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    (path.starts_with("/oauth/authorize?") && path.len() <= 4096 && printable).then_some(path)
}
/// Marks a sign-in that asks the provider to show its account chooser. It is a page hint and grants nothing.
const ANOTHER_ACCOUNT_HINT: &str = "another-account-hint";
/// A thread preview's open page, `/sandbox-previews/open/<thread>/<port>`, in canonical form.
fn preview_return(path: &str) -> Option<&str> {
    let (thread, port) = path
        .strip_prefix("/sandbox-previews/open/")?
        .split_once('/')?;
    (Uuid::try_parse(thread).is_ok_and(|id| id.to_string() == thread)
        && port
            .parse::<std::num::NonZeroU16>()
            .is_ok_and(|p| p.to_string() == port))
    .then_some(path)
}
async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<federation::routes::LoginQuery>,
) -> AppResult<Response> {
    if identity::IdentityConfig::from_env()?.is_some() {
        if query.provider.is_some() {
            return Err(AppError::Conflict(
                "Choose an upstream provider through the dedicated identity service.".into(),
            ));
        }
        if let Some(request) = query.request {
            federation::valid_request(&state, request).await?;
        }
        let next = match query.next.as_deref() {
            Some(path) => Some(
                sign_in_return(path)
                    .ok_or_else(|| AppError::Invalid("Studio cannot return you to that page after sign-in. Start sign-in again from Studio.".into()))?,
            ),
            None => None,
        };
        let mut response = identity::oidc_login(&state, &headers, query.request, next).await?;
        let another = query.another_account.unwrap_or(false);
        let value = if another { random()? } else { String::new() };
        let age = if another { 600 } else { 0 };
        set_cookie(&state, &mut response, ANOTHER_ACCOUNT_HINT, &value, age)?;
        return Ok(response);
    }
    if state.config.federation.mode != federation::config::Mode::Off
        || !state.config.federation.providers.is_empty()
    {
        return federation::login(state, headers, query).await;
    }
    let client_id = state.config.google_client_id.as_deref().ok_or_else(|| {
        AppError::Unavailable("Google sign-in is not configured for this installation.".into())
    })?;
    if !state.config.google_oauth_allowed() {
        return Err(AppError::Unavailable(
            "Google sign-in requires HTTPS or a localhost origin with a loopback listener.".into(),
        ));
    }
    if headers
        .get(header::ORIGIN)
        .is_some_and(|value| value.to_str().ok() != Some(&state.config.public_origin))
    {
        return Err(AppError::Forbidden);
    }
    let login_state = random()?;
    let binding = random()?;
    let nonce = random()?;
    let verifier = random()?;
    let mut tx = state.pool.begin().await?;
    // Serialize the short anonymous-write admission window across backend instances.
    sqlx::query("SELECT pg_advisory_xact_lock(170329411)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM browser_logins WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM browser_logins WHERE created_at>now()-interval '1 minute'",
    )
    .fetch_one(&mut *tx)
    .await?;
    if attempts >= 60 {
        return Ok(response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error":"Too many sign-in attempts. Try again shortly."}),
        ));
    }
    sqlx::query("INSERT INTO browser_logins(state_hash,binding_hash,nonce,verifier,expires_at) VALUES($1,$2,$3,$4,now()+interval '10 minutes')")
        .bind(hash(&login_state)).bind(hash(&binding)).bind(&nonce).bind(&verifier).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut url = url::Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap();
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id),
        (
            "redirect_uri",
            &format!("{}/auth/callback", state.config.public_origin),
        ),
        ("response_type", "code"),
        ("scope", "openid email profile"),
        ("state", &login_state),
        ("nonce", &nonce),
        (
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        ),
        ("code_challenge_method", "S256"),
    ]);
    let mut result = response(StatusCode::SEE_OTHER, json!({}));
    result
        .headers_mut()
        .insert(header::LOCATION, url.as_str().parse().unwrap());
    set_cookie(&state, &mut result, "login", &binding, 600)?;
    Ok(result)
}
#[derive(Deserialize)]
struct Callback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}
#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
}
async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Callback>,
) -> AppResult<Response> {
    if identity::IdentityConfig::from_env()?.is_some() {
        return identity::oidc_callback(
            &state,
            &headers,
            input.code.as_deref(),
            input.state.as_deref(),
            input.error.as_deref(),
        )
        .await;
    }
    if state.config.federation.mode != federation::config::Mode::Off
        || !state.config.federation.providers.is_empty()
    {
        return federation::callback(state, headers, input.code, input.state, input.error).await;
    }

    if input.error.is_some() {
        return Err(AppError::Unauthorized);
    }
    let code = input
        .code
        .filter(|v| !v.is_empty() && v.len() <= 4096)
        .ok_or(AppError::Unauthorized)?;
    let login_state = input
        .state
        .filter(|v| v.len() == 43)
        .ok_or(AppError::Unauthorized)?;
    let binding = cookie(&headers, &cookie_name(&state, "login"))?;
    let row=sqlx::query("DELETE FROM browser_logins WHERE state_hash=$1 AND binding_hash=$2 AND expires_at>now() RETURNING nonce,verifier")
        .bind(hash(&login_state)).bind(hash(&binding)).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    let client_id = state
        .config
        .google_client_id
        .as_deref()
        .ok_or_else(|| AppError::Unavailable("Google sign-in is not configured.".into()))?;
    let secret = state
        .config
        .google_client_secret
        .as_deref()
        .ok_or_else(|| AppError::Unavailable("Google sign-in is not configured.".into()))?;
    let token = google::client()?
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id),
            ("client_secret", secret),
            ("code", &code),
            ("code_verifier", &row.get::<String, _>("verifier")),
            ("grant_type", "authorization_code"),
            (
                "redirect_uri",
                &format!("{}/auth/callback", state.config.public_origin),
            ),
        ])
        .send()
        .await
        .map_err(|_| AppError::Unavailable("Google sign-in is unavailable. Try again.".into()))?;
    if !token.status().is_success() {
        return Err(AppError::Unauthorized);
    }
    let bytes = google::bounded_body(token, 65536).await?;
    let token: TokenResponse =
        serde_json::from_slice(&bytes).map_err(|_| AppError::Unauthorized)?;
    let claims = google::verify(&token.id_token, &row.get::<String, _>("nonce"), client_id).await?;
    let bootstrap = state.config.bootstrap_subject.as_deref() == Some(claims.sub.as_str());
    let invitations=sqlx::query("SELECT org_id,name,email FROM browser_invitations WHERE google_subject=$1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())")
        .bind(&claims.sub).fetch_all(&state.pool).await?;
    if !bootstrap && invitations.is_empty() {
        return Err(AppError::Forbidden);
    }
    let name = claims
        .name
        .as_deref()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(concat!(studio_core::product_name!(), " member"));
    let email = claims
        .email
        .as_deref()
        .filter(|_| claims.email_verified == Some(true));
    let user_id = ensure_user(&state, &claims.sub, name, email).await?;
    if bootstrap {
        bootstrap_once(&state, user_id).await?;
    } else {
        // Re-read under row locks so invitation acceptance and revocation cannot
        // race into resurrecting access. Existing suspended memberships stay so.
        let mut tx = state.pool.begin().await?;
        let current = sqlx::query("SELECT org_id FROM browser_invitations WHERE google_subject=$1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now()) FOR SHARE")
            .bind(&claims.sub).fetch_all(&mut *tx).await?;
        if current.is_empty() {
            return Err(AppError::Forbidden);
        }
        for invitation in current {
            let org_id: Uuid = invitation.get("org_id");
            let inserted = sqlx::query(
                "INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING",
            )
            .bind(org_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() > 0 {
                crate::authz::Authorization::bump_in_tx(
                    &mut tx,
                    org_id,
                    user_id,
                    org_id,
                    "membership.invitation_accept",
                    json!({}),
                )
                .await?;
            }
        }
        tx.commit().await?;
    }
    let expires = claims.exp.min(chrono::Utc::now().timestamp() + 3600);
    if expires <= chrono::Utc::now().timestamp() {
        return Err(AppError::Unauthorized);
    }
    issue_session(&state, user_id, "google", expires, true).await
}
async fn ensure_user(
    state: &AppState,
    subject: &str,
    name: &str,
    email: Option<&str>,
) -> AppResult<Uuid> {
    let row=sqlx::query("INSERT INTO users(id,google_subject,name,email) VALUES($1,$2,$3,$4) ON CONFLICT(google_subject) DO UPDATE SET name=excluded.name,email=excluded.email RETURNING id,active")
        .bind(Uuid::new_v4()).bind(subject).bind(name.chars().take(200).collect::<String>()).bind(email).fetch_one(&state.pool).await?;
    if !row.get::<bool, _>("active") {
        return Err(AppError::Forbidden);
    }
    Ok(row.get("id"))
}
async fn issue_session(
    state: &AppState,
    user_id: Uuid,
    kind: &str,
    expires: i64,
    redirect: bool,
) -> AppResult<Response> {
    let mut tx = state.pool.begin().await?;
    let response = issue_session_in_tx(state, &mut tx, user_id, kind, expires, redirect).await?;
    tx.commit().await?;
    Ok(response)
}
async fn issue_session_in_tx(
    state: &AppState,
    connection: &mut sqlx::PgConnection,
    user_id: Uuid,
    kind: &str,
    expires: i64,
    redirect: bool,
) -> AppResult<Response> {
    if !session_kind_allowed(kind)? {
        return Err(AppError::Unauthorized);
    }
    let token = random()?;
    let csrf = random()?;
    sqlx::query("DELETE FROM browser_sessions WHERE expires_at<=now()")
        .execute(&mut *connection)
        .await?;
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,$4,$5,to_timestamp($6))")
        .bind(Uuid::new_v4()).bind(user_id).bind(hash(&token)).bind(&csrf).bind(kind).bind(expires as f64).execute(&mut *connection).await?;
    let mut result = response(
        if redirect {
            StatusCode::SEE_OTHER
        } else {
            StatusCode::OK
        },
        json!({"userId":user_id}),
    );
    if redirect {
        result
            .headers_mut()
            .insert(header::LOCATION, "/".parse().unwrap());
    }
    set_cookie(state, &mut result, "login", "", 0)?;
    set_cookie(
        state,
        &mut result,
        "session",
        &token,
        expires - chrono::Utc::now().timestamp(),
    )?;
    Ok(result)
}
/// Validates a configured account site origin (HTTPS or loopback HTTP, no path/query/fragment)
/// and returns its canonical ASCII origin serialization.
fn safe_account_site_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || identity::validate_origin(trimmed, false).is_err() {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.path() != "/" {
        return None;
    }
    Some(parsed.origin().ascii_serialization())
}

/// Whether the current session signs in through a hosted account site (rather than a local
/// installation or local recovery account) and, when configured with a safe origin, the
/// account site's profile settings URL (`<origin>/settings/profile`).
pub(crate) fn hosted_account_profile_url(
    federation: &federation::config::FederationConfig,
    hosted_identity: bool,
    login_kind: &str,
    env_dashboard_origin: Option<&str>,
) -> (bool, Option<String>) {
    let hosted_instance = hosted_identity || federation.mode == federation::config::Mode::Tenant;
    if !hosted_instance || login_kind == "recovery" {
        return (false, None);
    }
    let origin = federation
        .dashboard_origin
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or(env_dashboard_origin)
        .and_then(safe_account_site_origin);
    (
        true,
        origin.map(|origin| format!("{origin}/settings/profile")),
    )
}

pub(super) async fn session_with_auth(
    state: &AppState,
    auth: &AuthenticatedSession,
    headers: &HeaderMap,
) -> AppResult<Response> {
    let (organizations, mut projects, (name, email)) = tokio::try_join!(
        state.authz.accessible_organizations(auth.user.user_id),
        state.authz.accessible_projects(auth.user.user_id),
        profile(&state.pool, auth.user.user_id, false),
    )?;
    if let Some(maintenance) = crate::config::feedback_maintenance_project() {
        let id = maintenance.to_string();
        if let Some(project) = projects.iter_mut().find(|project| {
            project["id"].as_str() == Some(id.as_str()) && project["archived"] == false
        }) {
            project["maintenanceFeedback"] = json!(true);
        }
    }
    let hosted_identity = identity::IdentityConfig::from_env()
        .ok()
        .flatten()
        .is_some_and(|config| config.hosted);
    let env_dashboard_origin = studio_core::env::var("STUDIO_FEDERATION_DASHBOARD_ORIGIN").ok();
    let (hosted_account, account_site_profile_url) = hosted_account_profile_url(
        &state.config.federation,
        hosted_identity,
        &auth.login_kind,
        env_dashboard_origin.as_deref(),
    );
    let mut value = json!({"user":{"id":auth.user.user_id,"name":name,"email":email},"csrfToken":auth.csrf_token,"organizations":organizations,"projects":projects,"canManageInstance":auth.is_installation_admin,"federationMode":state.config.federation.mode});
    if hosted_account {
        value["hostedAccount"] = json!(true);
        if let Some(url) = account_site_profile_url {
            value["accountSiteProfileUrl"] = json!(url);
        }
    }
    if let Some(binding) = desktop::pending(state, headers).await? {
        value["desktopAuthorization"] = json!(binding);
    }
    Ok(response(StatusCode::OK, value))
}
async fn logout(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    sqlx::query("DELETE FROM browser_sessions WHERE id=$1 AND user_id=$2")
        .bind(user.session_id)
        .bind(user.user_id)
        .execute(&state.pool)
        .await?;
    let mut result = response(StatusCode::OK, json!({}));
    set_cookie(&state, &mut result, "session", "", 0)?;
    Ok(result)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SmokeIdentity {
    identity: String,
    name: Option<String>,
}
async fn smoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<SmokeIdentity>,
) -> AppResult<Response> {
    reject_legacy_login()?;
    let secret = state
        .config
        .smoke_token
        .as_deref()
        .filter(|v| state.config.bind.ip().is_loopback() && v.len() >= 32)
        .ok_or(AppError::NotFound)?;
    let supplied = headers
        .get("x-studio-smoke-token")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::Unauthorized)?;
    if hash(supplied)
        .as_bytes()
        .ct_eq(hash(secret).as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(AppError::Unauthorized);
    }
    if headers
        .get(header::ORIGIN)
        .is_some_and(|v| v.to_str().ok() != Some(&state.config.public_origin))
    {
        return Err(AppError::Forbidden);
    }
    if input.identity.is_empty()
        || input.identity.len() > 128
        || !input
            .identity
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || v == b'-' || v == b'_')
    {
        return Err(AppError::Invalid(
            "Smoke identity must be a bounded identifier.".into(),
        ));
    }
    let name = input.name.as_deref().unwrap_or(&input.identity);
    let user_id = ensure_user(&state, &format!("smoke:{}", input.identity), name, None).await?;
    bootstrap_once(&state, user_id).await?;
    issue_session(
        &state,
        user_id,
        "smoke",
        chrono::Utc::now().timestamp() + 3600,
        false,
    )
    .await
}

/// For upgraded connections: revocation and user suspension still apply after handshake.
pub async fn session_active(state: &AppState, session_id: Uuid, user_id: Uuid) -> AppResult<bool> {
    let row = sqlx::query(
        "SELECT s.login_kind, u.google_subject, \
                s.provider_session_id, s.provider_verified_at, \
                e.subject AS identity_subject, e.issuer AS identity_issuer, \
                CASE WHEN s.login_kind IN ('oidc','recovery') \
                     THEN EXISTS(SELECT 1 FROM memberships WHERE user_id=u.id AND active) \
                     ELSE false END AS has_active_membership \
         FROM browser_sessions s \
         JOIN users u ON u.id = s.user_id \
         LEFT JOIN external_identities e ON e.id = s.identity_id AND e.user_id = u.id \
         WHERE s.id = $1 AND s.user_id = $2 AND s.expires_at > now() AND u.active",
    )
    .bind(session_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else { return Ok(false) };
    let kind: String = row.get("login_kind");
    if !session_kind_allowed(&kind)? {
        return Ok(false);
    }
    if kind == "smoke" {
        return Ok(state.config.smoke_token.is_some());
    }
    if kind == "local" {
        return local::session_active(state, user_id).await;
    }
    if matches!(kind.as_str(), "oidc" | "recovery") {
        return identity::active_with_session(
            state,
            identity::ActiveSessionRow {
                id: session_id,
                user_id,
                provider_session_id: row.get("provider_session_id"),
                provider_verified_at: row.get("provider_verified_at"),
                subject: row.get("identity_subject"),
                issuer: row.get("identity_issuer"),
                has_active_membership: row.get("has_active_membership"),
            },
        )
        .await;
    }
    if kind == "federation" {
        return federation::identity_session_active(state, session_id, user_id).await;
    }
    if kind == "tenant" {
        return federation::tenant_session_active(state, session_id, user_id).await;
    }
    let subject: String = row.get("google_subject");
    if state.config.bootstrap_subject.as_deref() == Some(subject.as_str()) {
        return Ok(true);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM browser_invitations i JOIN memberships m ON m.org_id=i.org_id WHERE i.google_subject=$1 AND m.user_id=$2 AND m.active AND i.revoked_at IS NULL AND (i.expires_at IS NULL OR i.expires_at>now()))")
        .bind(subject).bind(user_id).fetch_one(&state.pool).await?)
}
/// CurrentUser enforces this for ordinary writes; connection grants may call explicitly.
pub async fn require_csrf(
    state: &AppState,
    user: &CurrentUser,
    headers: &HeaderMap,
) -> AppResult<()> {
    let csrf: Option<String> = sqlx::query_scalar(
        "SELECT csrf_token FROM browser_sessions WHERE id=$1 AND user_id=$2 AND expires_at>now()",
    )
    .bind(user.session_id)
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?;
    origin_check(
        state,
        headers,
        &Method::POST,
        &csrf.ok_or(AppError::Unauthorized)?,
    )
}

async fn bootstrap_once(state: &AppState, user_id: Uuid) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(170329412)")
        .execute(&mut *tx)
        .await?;
    let initialized: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM browser_bootstraps WHERE user_id=$1)")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
    if !initialized {
        let org_id = state.authz.bootstrap_org_in_tx(&mut tx, user_id).await?;
        sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)")
            .bind(user_id)
            .bind(org_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod identity_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn device_sign_in_returns_only_to_the_device_page() {
        let ok = |path: &str| super::sign_in_return(path).is_some();
        assert!(ok("/device"));
        assert!(ok("/device?user_code=BCDF-GHJK"));
        assert!(!ok("/device?user_code=BCDF-GHJK&next=//evil.example"));
        assert!(!ok("/device?next=/"));
        assert!(!ok("/devices"));
        assert!(!ok("//evil.example/device"));
    }

    #[test]
    fn sign_in_return_accepts_canonical_studio_paths_and_rejects_arbitrary_paths() {
        let ok = |path: &str| super::sign_in_return(path).is_some();
        let proj = "6347876f-a50f-4660-8610-786d3694b582";
        let id = "63e03a8d-3ed2-4079-8e34-f91df3b53f2b";
        assert!(ok(&format!("/threads/{id}")));
        assert!(ok(&format!("/threads/{id}?doc={proj}")));
        assert!(ok(&format!("/projects/{proj}/changes/submission:{id}")));
        assert!(ok(&format!(
            "/projects/{proj}/changes/submission%3A{id}?file=src/lib.rs"
        )));
        assert!(ok(&format!("/projects/{proj}/changes/github:9:42")));
        assert!(ok(&format!("/projects/{proj}/knowledge/{id}")));
        assert!(ok(&format!("/projects/{proj}/incidents/{id}")));
        assert!(!ok("/threads/not-a-uuid"));
        assert!(!ok(&format!("/projects/{proj}/changes/not-a-uuid")));
        assert!(!ok(&format!("//evil.example/threads/{id}")));
        assert!(!ok("/api/v1/threads"));
        assert!(!ok("/"));
    }

    #[test]
    fn consent_returns_only_to_authorize_on_this_origin() {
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
        let thread = "0193c1a2-7b4e-7c3d-9f00-1234567890ab";
        assert!(!ok(&format!("/sandbox-previews/open/{thread}/5173")));
    }

    #[test]
    fn preview_returns_only_to_a_canonical_open_page_on_this_origin() {
        let ok = |path: &str| super::preview_return(path).is_some();
        let thread = "0193c1a2-7b4e-7c3d-9f00-1234567890ab";
        let open = format!("/sandbox-previews/open/{thread}");
        for port in ["1", "5173", "65535"] {
            assert!(ok(&format!("{open}/{port}")), "{port}");
        }
        for rejected in [
            "/sandbox-previews/".to_owned(),
            format!("/sandbox-previews/open?thread={thread}"),
            format!("/sandbox-previews/open?thread={thread}&port=5173"),
            format!("{open}/5173/"),
            format!("{open}/5173/extra"),
            format!("{open}/5173?"),
            format!("{open}/5173?x=1"),
            format!("{open}/5173#x"),
            format!("{open}/"),
            open.clone(),
            format!("{open}/0"),
            format!("{open}/05173"),
            format!("{open}/65536"),
            format!("{open}/99999999999999999999"),
            format!("{open}/+5173"),
            format!("{open}/-1"),
            format!("{open}/web"),
            format!("{open}/5173a"),
            format!("/sandbox-previews/open/{}/5173", thread.to_uppercase()),
            format!("/sandbox-previews/open/{}/5173", thread.replace('-', "")),
            format!("/sandbox-previews/open/{{{thread}}}/5173"),
            format!("/sandbox-previews/open/urn:uuid:{thread}/5173"),
            "/sandbox-previews/open/x/5173".to_owned(),
            format!("/sandbox-previews/open//{thread}/5173"),
            format!("/sandbox-previews/open/{thread}\\/5173"),
            format!("/sandbox-previews/{thread}/5173"),
            format!("//evil.example/sandbox-previews/open/{thread}/5173"),
            format!("https://evil.example/sandbox-previews/open/{thread}/5173"),
            "/oauth/authorize?client_id=dcr_x".to_owned(),
        ] {
            assert!(!ok(&rejected), "{rejected}");
        }
    }

    #[test]
    fn media_sign_in_return_accepts_only_canonical_media_paths() {
        let ok = |path: &str| super::sign_in_return(path).is_some();
        let id = "63e03a8d-3ed2-4079-8e34-f91df3b53f2b";
        assert!(ok(&format!("/api/v1/media/{id}")));
        assert!(ok(&format!("/api/v1/media/{id}?theme=light")));
        assert!(ok(&format!("/api/v1/media/{id}?theme=dark")));
        for rejected in [
            format!("/api/v1/media/{id}/preview"),
            format!("/api/v1/media/{id}/"),
            format!("/api/v1/media/{}", id.to_uppercase()),
            format!("/api/v1/media/{}", id.replace('-', "")),
            "/api/v1/media/not-a-uuid".to_owned(),
            format!("/api/v1/media/{id}?"),
            format!("/api/v1/media/{id}?theme=blue"),
            format!("/api/v1/media/{id}?theme=dark&extra=1"),
            format!("/api/v1/media/{id}?identityError=accessDenied"),
            format!("/api/v1/media/{id}#frag"),
            format!("/api/v1/media/{id}?theme=dark#frag"),
            format!("//evil.example/api/v1/media/{id}"),
            format!("https://evil.example/api/v1/media/{id}"),
        ] {
            assert!(!ok(&rejected), "{rejected}");
        }
    }
}
