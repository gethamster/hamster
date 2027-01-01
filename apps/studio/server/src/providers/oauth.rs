//! Browser authorization for provider connections; credentials go directly to OpenShell.
use super::*;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::header,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

const LIFETIME: Duration = Duration::from_secs(600);
const MAX_ATTEMPTS: usize = 64;
static ATTEMPTS: OnceLock<Mutex<HashMap<Uuid, Arc<Attempt>>>> = OnceLock::new();

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Start {
    pub(super) library_id: String,
    pub(super) method: String,
    pub(super) scope: String,
    pub(super) name: String,
    pub(super) operation_id: Uuid,
    pub(super) connection_id: Option<Uuid>,
    pub(super) revision: Option<i64>,
}
struct Attempt {
    user: CurrentUser,
    request: Start,
    state_hash: [u8; 32],
    verifier: String,
    expires: Instant,
    phase: Mutex<Phase>,
    task: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
    code_entry: OnceLock<super::oauth_native::CodeEntry>,
}
impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(task) = self.task.lock().expect("OAuth task lock poisoned").take() {
            task.abort();
        }
    }
}
enum Phase {
    Pending,
    /// Sign-in finished; the credentials are being saved to the sandbox gateway.
    /// The phase lock is released meanwhile so status polls can report it.
    Saving,
    Connected,
    Error(String),
    Cancelled,
}

fn attempts() -> &'static Mutex<HashMap<Uuid, Arc<Attempt>>> {
    ATTEMPTS.get_or_init(|| Mutex::new(HashMap::new()))
}
/// How many sign-in attempts `user` has started, for tests that count starts.
#[cfg(test)]
pub(crate) async fn attempts_for(user: Uuid) -> usize {
    let registry = attempts().lock().await;
    registry
        .values()
        .filter(|item| item.user.user_id == user)
        .count()
}
/// Seconds a rollout should wait for a pending provider sign-in, for the health response.
/// `None` when nothing is pending, or when the registry is busy: health never waits on it.
pub(crate) fn rollout_hold_seconds() -> Option<u64> {
    let registry = attempts().try_lock().ok()?;
    hold_seconds(&registry, Instant::now())
}

/// Whole seconds until the latest pending attempt expires, clamped to 1..=600.
/// Finished attempts stay in the registry until they expire, so the phase decides.
fn hold_seconds(registry: &HashMap<Uuid, Arc<Attempt>>, now: Instant) -> Option<u64> {
    let latest = registry
        .values()
        .filter(|item| {
            item.expires > now
                && match item.phase.try_lock() {
                    Ok(phase) => matches!(*phase, Phase::Pending | Phase::Saving),
                    Err(_) => true,
                }
        })
        .map(|item| item.expires)
        .max()?;
    Some(
        latest
            .duration_since(now)
            .as_secs()
            .clamp(1, LIFETIME.as_secs()),
    )
}

/// The member's newest sign-in started by an agent that still waits for a pasted code.
fn waiting_for_code(
    registry: &HashMap<Uuid, Arc<Attempt>>,
    actor: Uuid,
    now: Instant,
) -> Option<Uuid> {
    registry
        .iter()
        .filter(|(_, item)| {
            item.user.user_id == actor
                && item.user.session_id.is_nil()
                && item.expires > now
                && item.code_entry.get().is_some()
                && item
                    .phase
                    .try_lock()
                    .is_ok_and(|phase| matches!(*phase, Phase::Pending))
        })
        .max_by_key(|(_, item)| item.expires)
        .map(|(id, _)| *id)
}

fn random() -> AppResult<String> {
    let mut value = [0_u8; 32];
    getrandom::fill(&mut value).map_err(|_| invalid("Could not start sign-in. Try again."))?;
    Ok(URL_SAFE_NO_PAD.encode(value))
}
fn state_hash(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}
fn bound(attempt: &Attempt, user: &CurrentUser) -> AppResult<()> {
    if attempt.user.user_id != user.user_id || attempt.user.session_id != user.session_id {
        return Err(AppError::NotFound);
    }
    if Instant::now() >= attempt.expires {
        return Err(AppError::LoginExpired);
    }
    Ok(())
}
async fn find(id: Uuid, user: &CurrentUser) -> AppResult<Arc<Attempt>> {
    let attempt = attempts()
        .lock()
        .await
        .get(&id)
        .cloned()
        .ok_or(AppError::NotFound)?;
    bound(&attempt, user)?;
    Ok(attempt)
}
async fn active_session(state: &AppState, user: &CurrentUser) -> AppResult<()> {
    let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM browser_sessions s JOIN users u ON u.id=s.user_id WHERE s.id=$1 AND s.user_id=$2 AND s.expires_at>now() AND u.active)")
        .bind(user.session_id).bind(user.user_id).fetch_one(&state.pool).await?;
    if !valid {
        return Err(AppError::Unauthorized);
    }
    Ok(())
}
async fn authorize(state: &AppState, user: &CurrentUser, request: &Start) -> AppResult<()> {
    // A nil session is the member's agent, already authenticated by its grant.
    // A browser session is checked against the cookie that started it.
    if !user.session_id.is_nil() {
        active_session(state, user).await?;
    }
    mutations::authorize_scope(state, user, &request.scope).await?;
    if !used_for_coding(&request.library_id) {
        return Err(AppError::Invalid(format!(
            "{CURSOR_UNUSED} Connect Claude or Codex instead."
        )));
    }
    let entry = system_provider_library::entry(&request.library_id).ok_or(AppError::NotFound)?;
    let method = entry
        .methods
        .iter()
        .find(|item| item.id == request.method)
        .ok_or(AppError::Forbidden)?;
    if method.flow != "oauth" {
        return Err(invalid("This connection does not use browser sign-in."));
    }
    mutations::valid_name(&request.name)?;
    if let Some(id) = request.connection_id {
        let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2")
            .bind(id)
            .bind(tenant()?)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
        if !repository::can_manage(state, user, &row).await? {
            return Err(AppError::Forbidden);
        }
        if request.revision != Some(row.get("revision"))
            || row.get::<String, _>("library_id") != request.library_id
            || matches!(
                row.get::<String, _>("state").as_str(),
                "revoked" | "revoking"
            )
        {
            return Err(AppError::Conflict(
                "This provider changed. Reload the page and try again.".into(),
            ));
        }
        if row.get::<Option<String>, _>("legacy_kind").is_none()
            && row.get::<String, _>("scope") != request.scope
        {
            return Err(invalid("Create a new provider to change who can use it."));
        }
    } else if request.revision.is_some() {
        return Err(invalid("Invalid provider revision."));
    }
    Ok(())
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/providers/oauth/start", post(start))
        .route("/api/v1/providers/oauth/{id}", get(status))
        .route("/api/v1/providers/oauth/{id}/cancel", post(cancel))
        .route("/api/v1/providers/oauth/{id}/code", post(code))
        .route("/api/v1/providers/oauth/callback", get(callback))
}
async fn start(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(request): Json<Start>,
) -> AppResult<Response> {
    Ok(routes::response(open(state, user, request).await?))
}

/// Why Cursor is not offered for coding while delivery does not use it.
pub(crate) const CURSOR_UNUSED: &str = concat!(
    studio_core::product_name!(),
    " does not use Cursor for coding now."
);

/// Whether delivery uses the coding subscription of this library, so it is offered. A
/// connection a member already has stays either way.
pub(crate) fn used_for_coding(library: &str) -> bool {
    library != "cursor" || system_identity::CURSOR_CODING
}

/// The coding subscriptions a member can connect now.
pub(crate) fn offered() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    SUBSCRIPTIONS
        .into_iter()
        .filter(|(_, library, _)| used_for_coding(library))
}

/// Each coding subscription: its name in `update providers/subscription`, its library and what
/// people call it.
const SUBSCRIPTIONS: [(&str, &str, &str); 3] = [
    ("claude", "claude-code", "Claude"),
    ("codex", "codex", "Codex"),
    ("cursor", "cursor", "Cursor"),
];

/// The coding subscription named by its name or its library, as (name, library, what people call it).
pub(crate) fn subscription(which: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let which = which.trim();
    SUBSCRIPTIONS
        .into_iter()
        .find(|(name, library, _)| which == *name || which == *library)
}

/// Starts a coding subscription sign-in for the member an agent grant already authenticated.
pub(crate) async fn start_for_member(
    state: &AppState,
    actor: Uuid,
    which: &str,
) -> AppResult<Value> {
    let Some((_, library_id, name)) = subscription(which) else {
        return Err(AppError::Invalid("Choose Claude or Codex.".into()));
    };
    open(
        state.clone(),
        CurrentUser {
            user_id: actor,
            session_id: Uuid::nil(),
        },
        Start {
            library_id: library_id.into(),
            method: "subscription".into(),
            scope: "personal".into(),
            name: name.into(),
            operation_id: Uuid::new_v4(),
            connection_id: None,
            revision: None,
        },
    )
    .await
}

/// The sign-in attempt's `pending`, `saving`, `connected`, `error` or `cancelled` state.
pub(crate) async fn status_for_member(actor: Uuid, attempt: Uuid) -> AppResult<Value> {
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::nil(),
    };
    let attempt = find(attempt, &user).await?;
    let phase = attempt.phase.lock().await;
    Ok(match &*phase {
        Phase::Pending => json!({"status":"pending"}),
        Phase::Saving => json!({"status":"saving"}),
        Phase::Connected => json!({"status":"connected"}),
        Phase::Error(message) => json!({"status":"error","message":message}),
        Phase::Cancelled => json!({"status":"cancelled"}),
    })
}

/// Hands a code the member pasted from the provider's page, via their agent, to the attempt's
/// sign-in client, or without one to their newest sign-in waiting for a code. Only an attempt
/// with code entry takes one.
pub(crate) async fn submit_for_member(
    actor: Uuid,
    attempt: Option<Uuid>,
    code: &str,
) -> AppResult<Value> {
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::nil(),
    };
    let attempt = match attempt {
        Some(attempt) => attempt,
        None => {
            let registry = attempts().lock().await;
            waiting_for_code(&registry, actor, Instant::now()).ok_or_else(|| {
                AppError::Conflict("No sign-in is waiting for a code. Start again.".into())
            })?
        }
    };
    let attempt = find(attempt, &user).await?;
    if !matches!(*attempt.phase.lock().await, Phase::Pending) {
        return Err(AppError::Conflict(
            "This sign-in has finished. Start again.".into(),
        ));
    }
    let entry = attempt
        .code_entry
        .get()
        .ok_or_else(|| invalid("This sign-in does not take a code."))?;
    Ok(match entry.submit(code.to_owned()).await? {
        super::oauth_native::CodeOutcome::Submitted => json!({"status":"pending"}),
        super::oauth_native::CodeOutcome::Retry {
            authorization_url,
            message,
        } => json!({
            "status":"retry",
            "authorizationUrl":authorization_url,
            "message":message,
        }),
    })
}

async fn open(state: AppState, user: CurrentUser, request: Start) -> AppResult<Value> {
    authorize(&state, &user, &request).await?;
    let mut callback = url::Url::parse(&state.config.public_origin)
        .map_err(|error| AppError::Internal(error.into()))?;
    let local = callback.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if callback.scheme() != "https" && !(callback.scheme() == "http" && local) {
        return Err(invalid(
            "Provider sign-in requires HTTPS or a local installation.",
        ));
    }
    callback.set_path("/api/v1/providers/oauth/callback");
    callback.set_query(None);
    callback.set_fragment(None);
    let nonce = random()?;
    let verifier = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut authorization =
        url::Url::parse("https://openrouter.ai/auth").expect("fixed OAuth origin");
    authorization.query_pairs_mut().extend_pairs([
        ("callback_url", callback.as_str()),
        ("state", nonce.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("key_label", "System"),
    ]);
    let id = Uuid::new_v4();
    let attempt = Arc::new(Attempt {
        user,
        request,
        state_hash: state_hash(&nonce),
        verifier,
        expires: Instant::now() + LIFETIME,
        phase: Mutex::new(Phase::Pending),
        task: std::sync::Mutex::new(None),
        code_entry: OnceLock::new(),
    });
    let mut registry = attempts().lock().await;
    registry.retain(|_, item| {
        if item.expires > Instant::now() {
            return true;
        }
        if let Some(task) = item.task.lock().expect("OAuth task lock poisoned").take() {
            task.abort();
        }
        false
    });
    if registry.len() >= MAX_ATTEMPTS
        || registry
            .values()
            .filter(|item| {
                item.user.user_id == user.user_id
                    && match item.phase.try_lock() {
                        Ok(phase) => matches!(*phase, Phase::Pending | Phase::Saving),
                        Err(_) => true,
                    }
            })
            .count()
            >= 4
    {
        return Err(AppError::Unavailable(
            "Too many sign-in attempts. Wait a few minutes and try again.".into(),
        ));
    }
    registry.insert(id, attempt.clone());
    drop(registry);
    let (authorization_url, user_code, code_entry) = if attempt.request.library_id == "openrouter" {
        (authorization.to_string(), None, false)
    } else {
        let login = match attempt.request.library_id.as_str() {
            "codex" | "claude-code" => {
                super::oauth_native::start(&attempt.request.library_id).await
            }
            "cursor" => super::oauth_cursor::start().await,
            _ => Err(AppError::NotFound),
        };
        let login = match login {
            Ok(login) => login,
            Err(error) => {
                attempts().lock().await.remove(&id);
                return Err(error);
            }
        };
        let url = login.authorization_url;
        let user_code = login.user_code;
        let code_entry = login
            .code_entry
            .is_some_and(|entry| attempt.code_entry.set(entry).is_ok());
        let completion_state = state.clone();
        let completion_attempt = attempt.clone();
        let task = tokio::spawn(async move {
            let result = match tokio::time::timeout(LIFETIME, login.completion).await {
                Ok(result) => result,
                Err(_) => Err(AppError::LoginExpired),
            };
            finish_native(completion_state, completion_attempt, result).await;
        });
        *attempt.task.lock().expect("OAuth task lock poisoned") = Some(task.abort_handle());
        (url, user_code, code_entry)
    };
    Ok(
        json!({"attemptId":id,"authorizationUrl":authorization_url,"userCode":user_code,"codeEntry":code_entry}),
    )
}
async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    active_session(&state, &user).await?;
    let attempt = find(id, &user).await?;
    let phase = attempt.phase.lock().await;
    Ok(routes::response(match &*phase {
        Phase::Pending => json!({"status":"pending"}),
        Phase::Saving => json!({"status":"saving"}),
        Phase::Connected => json!({"status":"connected"}),
        Phase::Error(message) => json!({"status":"error","message":message}),
        Phase::Cancelled => json!({"status":"cancelled"}),
    }))
}
async fn cancel(user: CurrentUser, Path(id): Path<Uuid>) -> AppResult<Response> {
    let attempt = find(id, &user).await?;
    let mut phase = attempt.phase.lock().await;
    if matches!(*phase, Phase::Pending) {
        *phase = Phase::Cancelled;
        if let Some(task) = attempt
            .task
            .lock()
            .expect("OAuth task lock poisoned")
            .take()
        {
            task.abort();
        }
    }
    Ok(routes::response(
        json!({"status":match *phase { Phase::Connected => "connected", Phase::Saving => "saving", _ => "cancelled" }}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PastedCode {
    code: String,
}
/// Hands a code the member pasted from the provider's page to the attempt's sign-in client.
async fn code(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(request): Json<PastedCode>,
) -> AppResult<Response> {
    active_session(&state, &user).await?;
    let attempt = find(id, &user).await?;
    if !matches!(*attempt.phase.lock().await, Phase::Pending) {
        return Err(AppError::Conflict(
            "This sign-in has finished. Start again.".into(),
        ));
    }
    let entry = attempt
        .code_entry
        .get()
        .ok_or_else(|| invalid("This sign-in does not take a code."))?;
    Ok(routes::response(match entry.submit(request.code).await? {
        super::oauth_native::CodeOutcome::Submitted => json!({"status":"pending"}),
        super::oauth_native::CodeOutcome::Retry {
            authorization_url,
            message,
        } => json!({
            "status":"retry",
            "authorizationUrl":authorization_url,
            "message":message,
        }),
    }))
}
#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}
async fn callback(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<Callback>,
) -> AppResult<Response> {
    let nonce = query
        .state
        .filter(|value| value.len() <= 128)
        .ok_or(AppError::LoginExpired)?;
    let digest = state_hash(&nonce);
    let attempt = attempts()
        .lock()
        .await
        .values()
        .find(|item| item.state_hash.ct_eq(&digest).into())
        .cloned()
        .ok_or(AppError::LoginExpired)?;
    bound(&attempt, &user)?;
    let mut phase = attempt.phase.lock().await;
    if !matches!(*phase, Phase::Pending) {
        return Err(AppError::LoginExpired);
    }
    let result = if query.error.is_some() {
        Err(invalid("Sign-in was cancelled. You can close this tab."))
    } else {
        *phase = Phase::Saving;
        drop(phase);
        let result = exchange_and_save(&state, &attempt, query.code.as_deref()).await;
        phase = attempt.phase.lock().await;
        result
    };
    let success = result.is_ok();
    *phase = match result {
        Ok(()) => Phase::Connected,
        Err(error) => Phase::Error(safe_error(&error)),
    };
    let message = if success {
        concat!(
            "Connected. You can close this tab and return to ",
            studio_core::product_name!(),
            "."
        )
    } else {
        concat!(
            "Sign-in could not be completed. Return to ",
            studio_core::product_name!(),
            " and try again."
        )
    };
    let mut response = Html(format!("<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Provider sign-in</title><p>{message}</p><script>{POPUP_DONE}</script></html>")).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        "no-referrer".parse().expect("static header"),
    );
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        format!(
            "default-src 'none'; script-src 'sha256-{}'; frame-ancestors 'none'; base-uri 'none'",
            STANDARD.encode(Sha256::digest(POPUP_DONE))
        )
        .parse()
        .expect("static header"),
    );
    Ok(response)
}
/// Inside the Studio authorization popup (`web/src/authorization-window.mjs`), tells the page that
/// opened it that sign-in ended and closes; opened as a full tab, it does nothing.
const POPUP_DONE: &str = "const k='studio.authorizationPopup';if(sessionStorage.getItem(k)){sessionStorage.removeItem(k);new BroadcastChannel('studio-authorization').postMessage('done');close();}";
fn safe_error(error: &AppError) -> String {
    match error {
        AppError::Invalid(message)
        | AppError::Conflict(message)
        | AppError::Unavailable(message) => message.clone(),
        AppError::Unauthorized | AppError::LoginExpired | AppError::Forbidden => {
            "Sign in again to connect this provider.".into()
        }
        _ => "Could not finish connecting this provider. Try again.".into(),
    }
}
async fn exchange_and_save(
    state: &AppState,
    attempt: &Attempt,
    code: Option<&str>,
) -> AppResult<()> {
    authorize(state, &attempt.user, &attempt.request).await?;
    let code = code
        .filter(|code| !code.is_empty() && code.len() <= 4096)
        .ok_or_else(|| invalid("The provider did not return an authorization code."))?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| AppError::Internal(error.into()))?;
    let mut response = client
        .post("https://openrouter.ai/api/v1/auth/keys")
        .json(&json!({"code":code,"code_verifier":attempt.verifier,"code_challenge_method":"S256"}))
        .send()
        .await
        .map_err(|_| {
            AppError::Unavailable("Could not reach OpenRouter. Start sign-in again.".into())
        })?;
    if !response.status().is_success() {
        return Err(invalid("OpenRouter rejected the sign-in. Start again."));
    }
    if response.content_length().is_some_and(|size| size > 65536) {
        return Err(invalid("Invalid provider response."));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| invalid("Invalid provider response."))?
    {
        if bytes.len() + chunk.len() > 65536 {
            return Err(invalid("Invalid provider response."));
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("Invalid provider response."))?;
    let key = value["key"]
        .as_str()
        .filter(|key| !key.is_empty() && key.len() <= 65536)
        .ok_or_else(|| invalid("OpenRouter did not return a credential."))?;
    save(
        state,
        attempt,
        BTreeMap::from([("apiKey".into(), key.into())]),
    )
    .await
}
async fn save(
    state: &AppState,
    attempt: &Attempt,
    values: BTreeMap<String, String>,
) -> AppResult<()> {
    bound(attempt, &attempt.user)?;
    authorize(state, &attempt.user, &attempt.request).await?;
    let request = &attempt.request;
    if let Some(id) = request.connection_id {
        mutations::replace_oauth_connection(
            state,
            &attempt.user,
            id,
            mutations::Replace {
                revision: request
                    .revision
                    .ok_or_else(|| invalid("Missing provider revision."))?,
                values,
                scope: Some(request.scope.clone()),
            },
        )
        .await?;
    } else {
        mutations::create_oauth_connection(
            state,
            &attempt.user,
            mutations::Create {
                operation_id: request.operation_id,
                library_id: request.library_id.clone(),
                method: request.method.clone(),
                scope: request.scope.clone(),
                name: request.name.clone(),
                values,
            },
        )
        .await?;
    }
    // A legacy reconnect can return while its old attachment is still draining.
    // Report that state honestly instead of treating an incomplete replacement as connected.
    let connection = request.connection_id.unwrap_or(request.operation_id);
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM provider_connections WHERE id=$1 AND tenant_id=$2 AND state='active')",
    )
    .bind(connection)
    .bind(tenant()?)
    .fetch_one(&state.pool)
    .await?;
    if !active {
        return Err(AppError::Unavailable(
            "The previous provider connection is still detaching. Wait a moment, then reconnect."
                .into(),
        ));
    }
    Ok(())
}

async fn finish_native(
    state: AppState,
    attempt: Arc<Attempt>,
    result: AppResult<BTreeMap<String, String>>,
) {
    let mut phase = attempt.phase.lock().await;
    if !matches!(*phase, Phase::Pending) {
        return;
    }
    let result = match result {
        Ok(values) => {
            *phase = Phase::Saving;
            drop(phase);
            let saved = save(&state, &attempt, values).await;
            phase = attempt.phase.lock().await;
            saved
        }
        Err(error) => Err(error),
    };
    let (ok, detail, next) = match result {
        Ok(()) => (true, "connected".to_owned(), Phase::Connected),
        Err(error) => {
            let message = safe_error(&error);
            (false, message.clone(), Phase::Error(message))
        }
    };
    *phase = next;
    drop(phase);
    let provider = match attempt.request.library_id.as_str() {
        "claude-code" => Some("Claude Code"),
        "codex" => Some("Codex"),
        "cursor" => Some("Cursor"),
        _ => None,
    };
    if let Some(provider) = provider {
        crate::system_mcp::setup::notify(
            &state,
            attempt.user.user_id,
            "codingSubscription",
            ok,
            &detail,
        )
        .await;
        if ok {
            crate::team_work::resume::after_subscription(
                &state,
                &crate::team_work::resume::SignIn {
                    member: attempt.user.user_id,
                    library: &attempt.request.library_id,
                    provider,
                    operation: attempt.request.operation_id,
                },
            )
            .await;
        }
    }
}

#[cfg(test)]
pub(super) mod saving_tests {
    use super::*;

    pub(in crate::providers) async fn member_attempts(actor: Uuid) -> BTreeMap<Uuid, Value> {
        attempts()
            .lock()
            .await
            .iter()
            .filter(|(_, attempt)| attempt.user.user_id == actor)
            .map(|(id, attempt)| {
                (
                    *id,
                    json!({
                        "userId": attempt.user.user_id,
                        "sessionId": attempt.user.session_id,
                        "scope": attempt.request.scope,
                        "connectionId": attempt.request.connection_id,
                    }),
                )
            })
            .collect()
    }

    fn attempt(user: Uuid, phase: Phase) -> Arc<Attempt> {
        attempt_as(user, Uuid::nil(), phase, Instant::now() + LIFETIME, false)
    }

    fn attempt_as(
        user: Uuid,
        session: Uuid,
        phase: Phase,
        expires: Instant,
        takes_code: bool,
    ) -> Arc<Attempt> {
        let attempt = Arc::new(Attempt {
            user: CurrentUser {
                user_id: user,
                session_id: session,
            },
            request: Start {
                library_id: "codex".into(),
                method: "subscription".into(),
                scope: "personal".into(),
                name: "Codex".into(),
                operation_id: Uuid::new_v4(),
                connection_id: None,
                revision: None,
            },
            state_hash: [0; 32],
            verifier: String::new(),
            expires,
            phase: Mutex::new(phase),
            task: std::sync::Mutex::new(None),
            code_entry: OnceLock::new(),
        });
        if takes_code {
            let (codes, _) = tokio::sync::mpsc::channel(1);
            let entry = super::super::oauth_native::CodeEntry {
                codes,
                wait: Duration::ZERO,
            };
            assert!(attempt.code_entry.set(entry).is_ok());
        }
        attempt
    }

    #[test]
    fn a_code_without_an_attempt_goes_to_the_newest_sign_in_waiting_for_one() {
        let (user, nil) = (Uuid::new_v4(), Uuid::nil());
        let now = Instant::now();
        let at = |seconds| now + Duration::from_secs(seconds);
        let mut registry = HashMap::new();
        let older = Uuid::new_v4();
        registry.insert(older, attempt_as(user, nil, Phase::Pending, at(100), true));
        assert_eq!(waiting_for_code(&registry, user, now), Some(older));
        let newer = Uuid::new_v4();
        registry.insert(newer, attempt_as(user, nil, Phase::Pending, at(200), true));
        for ignored in [
            attempt_as(Uuid::new_v4(), nil, Phase::Pending, at(300), true),
            attempt_as(user, Uuid::new_v4(), Phase::Pending, at(300), true),
            attempt_as(user, nil, Phase::Connected, at(300), true),
            attempt_as(user, nil, Phase::Pending, at(300), false),
        ] {
            registry.insert(Uuid::new_v4(), ignored);
        }
        assert_eq!(waiting_for_code(&registry, user, now), Some(newer));
        assert_eq!(waiting_for_code(&registry, user, at(250)), None);
    }

    #[test]
    fn rollout_hold_counts_only_pending_sign_ins() {
        let user = Uuid::new_v4();
        let mut registry = HashMap::new();
        assert_eq!(hold_seconds(&registry, Instant::now()), None);
        registry.insert(Uuid::new_v4(), attempt(user, Phase::Connected));
        registry.insert(Uuid::new_v4(), attempt(user, Phase::Cancelled));
        registry.insert(Uuid::new_v4(), attempt(user, Phase::Error("x".into())));
        assert_eq!(hold_seconds(&registry, Instant::now()), None);
        registry.insert(Uuid::new_v4(), attempt(user, Phase::Pending));
        let hold = hold_seconds(&registry, Instant::now()).expect("pending attempt");
        assert!((1..=600).contains(&hold));
        assert_eq!(hold_seconds(&registry, Instant::now() + LIFETIME * 2), None);
    }

    #[tokio::test]
    async fn a_save_in_progress_reports_saving_and_cannot_be_cancelled() {
        let user = Uuid::new_v4();
        let id = Uuid::new_v4();
        let saving = attempt(user, Phase::Saving);
        attempts().lock().await.insert(id, saving.clone());

        let status = status_for_member(user, id).await.expect("status");
        assert_eq!(status["status"], "saving");

        let reply = cancel(
            CurrentUser {
                user_id: user,
                session_id: Uuid::nil(),
            },
            Path(id),
        )
        .await
        .expect("cancel");
        let body = axum::body::to_bytes(reply.into_body(), 1024)
            .await
            .expect("body");
        let body: Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            body["status"], "saving",
            "cancel must not claim a save stopped"
        );
        assert!(matches!(*saving.phase.lock().await, Phase::Saving));

        // The finished save still decides the outcome.
        *saving.phase.lock().await = Phase::Connected;
        let status = status_for_member(user, id).await.expect("status");
        assert_eq!(status["status"], "connected");
        attempts().lock().await.remove(&id);
    }
}
