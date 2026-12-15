//! Receive: the public route each provider posts events to. It is a path on the existing public
//! host and needs no Studio session: the provider's own proof (`Provider::verify`) authenticates
//! every request, and the route does one thing, turn a verified event into a queued
//! `chat_events` row, or, for an unaddressed message in a channel an admin opted into ambient
//! engagement, a `chat_ambient_messages` row (`ambient`). It reads no Studio resource and
//! returns no Studio data.
use super::{Inbound, Provider};
use crate::{AppState, error::AppResult};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Chat event envelopes are small; this leaves room for long messages and rich blocks.
const BODY_LIMIT: usize = 256 * 1024;
/// How long a verification secret read from the secret store is reused, so an acknowledgement
/// does not wait on the secret store for every event.
const SECRET_TTL: Duration = Duration::from_secs(300);

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/chat/{provider}/events/{org}",
            post(receive).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/api/v1/chat/{provider}/commands/{org}",
            post(receive_command).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/api/v1/chat/{provider}/actions/{org}",
            post(receive_action).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
}

/// The URL a provider posts button clicks to for this organization.
pub(crate) fn actions_url(origin: &str, provider: Provider, org: Uuid) -> String {
    format!(
        "{}/api/v1/chat/{}/actions/{org}",
        origin.trim_end_matches('/'),
        provider.as_str()
    )
}

/// A button click on a prompt: proved like an event, saved once under its own id before the
/// provider gets its answer (Slack allows three seconds), and acted on by the worker. It reads
/// and returns no Studio data.
async fn receive_action(
    State(state): State<AppState>,
    Path((provider, org)): Path<(String, Uuid)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(provider) = Provider::parse(&provider) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match save_action(&state, provider, org, &headers, &body).await {
        Ok(status) => status.into_response(),
        Err(error) => {
            tracing::warn!(%org, provider = provider.as_str(), %error, "chat action not accepted");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

async fn save_action(
    state: &AppState,
    provider: Provider,
    org: Uuid,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<Response> {
    let active = sqlx::query_as::<_, (Uuid, Option<String>, String)>(
        "SELECT id,verification_reference,workspace_id FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    let Some((install, reference, workspace)) = active else {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };
    let secret = match reference {
        Some(reference) => Some(verification_secret(install, &reference).await?),
        None => None,
    };
    let (event_id, envelope, other_team) =
        match click(provider, secret.as_deref(), &workspace, headers, body) {
            Err(status) => return Ok(status.into_response()),
            Ok(None) => return Ok(StatusCode::OK.into_response()),
            Ok(Some(click)) => click,
        };
    if envelope["kind"] == super::slack::views::INTERACTION {
        return super::slack::views::receive(state, install, &workspace, envelope).await;
    }
    // A person from another organization clicks from their own workspace. That is taken only in
    // a conversation shared with other organizations (Slack Connect), as for their messages.
    if other_team && !from_shared_conversation(state, install, &envelope).await? {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let queued = sqlx::query(
        "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(install)
    .bind(&event_id)
    .bind(&envelope)
    .execute(&state.pool)
    .await?;
    if queued.rows_affected() > 0 {
        super::worker::wake_actions();
    }
    tracing::info!(%install, provider = provider.as_str(), %event_id, replay = queued.rows_affected() == 0, "chat action queued");
    Ok(StatusCode::OK.into_response())
}

/// The click a request carries, once the provider's proof checks with `secret`, and whether the
/// person clicked from another workspace than the app's own (`true`: the caller takes it only
/// in a conversation shared with other organizations). Unproven: refused. Proven but not a
/// click: `None`, acknowledged and not saved.
pub(super) fn click(
    provider: Provider,
    secret: Option<&str>,
    workspace: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<(String, serde_json::Value, bool)>, StatusCode> {
    if !provider.verify(secret, headers, body) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let Some((id, envelope)) = provider.action(body) else {
        return Ok(None);
    };
    let other_team = envelope["team"]
        .as_str()
        .is_some_and(|team| team != workspace);
    Ok(Some((id, envelope, other_team)))
}

/// Whether the click's conversation is shared with other organizations. Anything that cannot be
/// checked answers `false`, so the click is refused.
async fn from_shared_conversation(
    state: &AppState,
    install: Uuid,
    envelope: &serde_json::Value,
) -> AppResult<bool> {
    let (Some(install), Some(conversation)) = (
        super::install(state, install).await?,
        envelope["conversation"].as_str(),
    ) else {
        return Ok(false);
    };
    Ok(super::slack::shared_with_others(&install.token, conversation).await == Some(true))
}

/// The URL a provider posts the app's commands to for this organization.
pub(crate) fn command_url(origin: &str, provider: Provider, org: Uuid) -> String {
    format!(
        "{}/api/v1/chat/{}/commands/{org}",
        origin.trim_end_matches('/'),
        provider.as_str()
    )
}

/// A command (`/hamster …`): proved like an event, run at once, and answered to the person who
/// ran it alone (the provider allows three seconds). It reads and returns no Studio data.
async fn receive_command(
    State(state): State<AppState>,
    Path((provider, org)): Path<(String, Uuid)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(provider) = Provider::parse(&provider) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match run_command(&state, provider, org, &headers, &body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%org, provider = provider.as_str(), %error, "chat command not run");
            // Shown to the person: a failure still answers, so the provider shows no error page.
            Json(provider.private_reply("I could not run that command. Try again in a moment."))
                .into_response()
        }
    }
}

async fn run_command(
    state: &AppState,
    provider: Provider,
    org: Uuid,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<Response> {
    let active = sqlx::query_as::<_, (Uuid, Option<String>, String)>(
        "SELECT id,verification_reference,workspace_id FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    let Some((install, reference, workspace)) = active else {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };
    if !proven(provider, install, reference.as_deref(), headers, body).await? {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let Some(call) = provider.command(body) else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    if call.workspace.as_deref().is_some_and(|w| w != workspace) {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let run = {
        let state = state.clone();
        let conversation = call.conversation;
        let user = call.user.clone();
        let text = call.text;
        tokio::spawn(async move {
            super::command::run(&state, provider, install, org, &conversation, &user, &text).await
        })
    };
    let reply = match in_time(COMMAND_WAIT, run).await {
        Ok(done) => done.map_err(|error| {
            tracing::error!(%org, %error, "chat command task stopped");
            crate::error::AppError::Unavailable(
                "The command could not finish. Try again in a moment.".into(),
            )
        })??,
        // The provider shows an error after about three seconds. A command that reads as the
        // member (`pending`) can take longer: it answers now, and its answer replaces this.
        Err(running) => {
            let Some(later) = call.later else {
                return Ok(Json(provider.private_reply(&running.await.map_err(|error| {
                    tracing::error!(%org, %error, "chat command task stopped");
                    crate::error::AppError::Unavailable(
                        "The command could not finish. Try again in a moment.".into(),
                    )
                })??))
                .into_response());
            };
            let state = state.clone();
            let user = call.user;
            tokio::spawn(async move {
                finish_late_command(provider, install, org, &later, &user, running, || {
                    super::install(&state, install)
                })
                .await;
            });
            "One moment. The answer will show here.".to_owned()
        }
    };
    Ok(Json(provider.private_reply(&reply)).into_response())
}

/// Waits for a slow slash command to finish and delivers its reply via `response_url`,
/// falling back to a direct message when `response_url` permanently fails.
async fn finish_late_command<F, Fut>(
    provider: Provider,
    install_id: Uuid,
    org: Uuid,
    later: &str,
    user: &str,
    running: tokio::task::JoinHandle<AppResult<String>>,
    load_install: F,
) where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AppResult<Option<super::Install>>>,
{
    let text = match running.await {
        Ok(Ok(text)) => text,
        Ok(Err(error)) => {
            tracing::warn!(%org, %error, "chat command not run");
            "I could not run that command. Try again in a moment.".into()
        }
        Err(error) => {
            tracing::error!(%org, %error, "chat command stopped");
            "I could not run that command. Try again in a moment.".into()
        }
    };
    if let Err(error) = provider.late_reply(later, &text).await {
        tracing::warn!(
            %org,
            install = %install_id,
            provider = provider.as_str(),
            %error,
            "chat command response_url delivery failed; falling back to direct message"
        );
        match load_install().await {
            Ok(Some(active)) => {
                if let Err(dm_error) = provider.late_reply_dm(&active, user, &text).await {
                    tracing::warn!(
                        %org,
                        install = %install_id,
                        provider = provider.as_str(),
                        error = %dm_error,
                        "chat command direct message fallback failed"
                    );
                } else {
                    tracing::info!(
                        %org,
                        install = %install_id,
                        provider = provider.as_str(),
                        "chat command answer delivered via direct message fallback"
                    );
                }
            }
            Ok(None) => {
                tracing::warn!(
                    %org,
                    install = %install_id,
                    provider = provider.as_str(),
                    "chat command direct message fallback skipped: install not active"
                );
            }
            Err(lookup_error) => {
                tracing::warn!(
                    %org,
                    install = %install_id,
                    provider = provider.as_str(),
                    error = %lookup_error,
                    "chat command direct message fallback failed: could not load install"
                );
            }
        }
    }
}

/// How long a command may take before the person gets a first reply instead of its answer.
const COMMAND_WAIT: Duration = Duration::from_millis(2000);

/// The task's result when it ends within `limit`; otherwise the task, still running.
async fn in_time<T>(
    limit: Duration,
    mut task: tokio::task::JoinHandle<T>,
) -> Result<Result<T, tokio::task::JoinError>, tokio::task::JoinHandle<T>> {
    match tokio::time::timeout(limit, &mut task).await {
        Ok(done) => Ok(done),
        Err(_) => Err(task),
    }
}

/// The URL a provider posts events to for this organization. It stays the same when an admin
/// replaces the app's credentials.
pub(crate) fn request_url(origin: &str, provider: Provider, org: Uuid) -> String {
    format!(
        "{}/api/v1/chat/{}/events/{org}",
        origin.trim_end_matches('/'),
        provider.as_str()
    )
}

async fn receive(
    State(state): State<AppState>,
    Path((provider, org)): Path<(String, Uuid)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(provider) = Provider::parse(&provider) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match handle(&state, provider, org, &headers, &body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%org, provider = provider.as_str(), %error, "chat event not accepted");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

async fn handle(
    state: &AppState,
    provider: Provider,
    org: Uuid,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<Response> {
    // No active install looks the same as a failed proof to the caller.
    let active = sqlx::query_as::<_, (Uuid, Option<String>, String)>(
        "SELECT id,verification_reference,app_user_id FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    let (install, app_user) = match active {
        Some((install, reference, app_user))
            if proven(provider, install, reference.as_deref(), headers, body).await? =>
        {
            (install, app_user)
        }
        // An app Studio made that waits to be allowed may already check its request URL. It
        // gets the handshake answer only; it has no install for events yet.
        _ => return handshake_for_waiting_app(state, provider, org, headers, body).await,
    };
    // Any proven request shows the provider reaches the request URL.
    sqlx::query("UPDATE chat_installs SET verified_at=now(), updated_at=now() WHERE id=$1 AND verified_at IS NULL")
        .bind(install)
        .execute(&state.pool)
        .await?;
    match provider.inbound(body) {
        None => Ok(StatusCode::BAD_REQUEST.into_response()),
        Some(Inbound::Handshake(answer)) => Ok(Json(answer).into_response()),
        Some(Inbound::Event { event_id, envelope }) => {
            let event = &envelope["event"];
            if matches!(
                event["type"].as_str(),
                Some("app_home_opened" | "assistant_thread_started")
            ) {
                if let Some(user) = event["user"]
                    .as_str()
                    .or_else(|| event["assistant_thread"]["user_id"].as_str())
                {
                    super::worker::prewarm(state, install, user);
                }
                if event["type"] == "app_home_opened" {
                    // Publish without queuing a copy of the previous private view.
                    super::slack::views::opened(state, install, &envelope);
                }
                return Ok(StatusCode::OK.into_response());
            }
            if !acted_on(state, provider, install, &app_user, &envelope).await? {
                super::ambient::buffer(state, provider, install, &app_user, &event_id, &envelope)
                    .await?;
                return Ok(StatusCode::OK.into_response());
            }
            // Saved before the provider gets its answer; its retry of the same event changes nothing.
            let queued = sqlx::query(
                "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            )
            .bind(install)
            .bind(&event_id)
            .bind(&envelope)
            .execute(&state.pool)
            .await?;
            if queued.rows_affected() > 0 {
                if super::worker::is_fast_event(&envelope) {
                    super::worker::wake_actions();
                } else {
                    super::worker::wake_messages();
                }
            }
            tracing::info!(%install, provider = provider.as_str(), %event_id, replay = queued.rows_affected() == 0, "chat event queued");
            Ok(StatusCode::OK.into_response())
        }
        Some(Inbound::Other) => Ok(StatusCode::OK.into_response()),
    }
}

/// Whether the app acts on the event, so only those are stored: a channel message is kept only
/// when it asks the app, replies in a thread that holds an ask, or replies under a thread-list
/// parent; a negative Slack reaction (`thumbsdown` / `mute`) is kept for offer calibration.
async fn acted_on(
    state: &AppState,
    provider: Provider,
    install: Uuid,
    app_user: &str,
    envelope: &serde_json::Value,
) -> AppResult<bool> {
    if envelope["event"]["type"] == "agent_session_stopped"
        || is_calibration_reaction(envelope)
        || super::slack::link_shared(envelope).is_some()
        || super::slack::entity_details_requested(envelope).is_some()
        || super::slack::assistant::parse_event(envelope).is_some()
    {
        return Ok(true);
    }
    let Some(message) = provider.message(envelope, app_user).or_else(|| {
        provider
            .ambient_message(envelope, app_user)
            .map(|(message, _)| message)
    }) else {
        return Ok(false);
    };
    // A message that calls the app by name is answered, or asked about, like a mention.
    let label = super::app_label(state.config.origin());
    if message.direct || message.mention || super::named(&message.text, &label) != super::Named::No
    {
        return Ok(true);
    }
    follows_up(&state.pool, install, &message).await
}

/// Whether `envelope` is a negative Slack reaction event that should be queued for offer-card
/// calibration feedback.
fn is_calibration_reaction(envelope: &serde_json::Value) -> bool {
    super::slack::reaction_added(envelope)
        .is_some_and(|(_, _, reaction)| super::ambient::offer::is_negative_reaction(&reaction))
}

/// Whether an unaddressed channel message continues something the app is in: a reply under a
/// thread-list parent (it becomes a comment), or a reply in a thread that holds an ask.
pub(crate) async fn follows_up(
    pool: &sqlx::PgPool,
    install: Uuid,
    message: &super::Message,
) -> AppResult<bool> {
    if message.in_thread
        && super::thread_list::resource_for_parent(
            pool,
            install,
            &message.conversation,
            &message.thread,
        )
        .await?
        .is_some()
    {
        return Ok(true);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_asks WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3)",
    )
    .bind(install)
    .bind(&message.conversation)
    .bind(&message.thread)
    .fetch_one(pool)
    .await?)
}

async fn proven(
    provider: Provider,
    owner: Uuid,
    reference: Option<&str>,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<bool> {
    let secret = match reference {
        Some(reference) => Some(verification_secret(owner, reference).await?),
        None => None,
    };
    Ok(provider.verify(secret.as_deref(), headers, body))
}

async fn handshake_for_waiting_app(
    state: &AppState,
    provider: Provider,
    org: Uuid,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<Response> {
    let waiting = sqlx::query_as::<_, (Uuid, Option<String>)>(
        "SELECT install_id,verification_reference FROM chat_setups WHERE org_id=$1 AND provider=$2 AND expires_at>now()",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    let Some((owner, reference)) = waiting else {
        tracing::warn!(%org, provider = provider.as_str(), "chat request refused");
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };
    if !proven(provider, owner, reference.as_deref(), headers, body).await? {
        tracing::warn!(%org, provider = provider.as_str(), "chat request refused");
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    match provider.inbound(body) {
        Some(Inbound::Handshake(answer)) => {
            sqlx::query("UPDATE chat_setups SET verified_at=now() WHERE install_id=$1")
                .bind(owner)
                .execute(&state.pool)
                .await?;
            Ok(Json(answer).into_response())
        }
        _ => Ok(StatusCode::OK.into_response()),
    }
}

/// The install's verification secret, reused for [`SECRET_TTL`].
// ponytail: process-local cache; one Studio process per instance today. A replaced secret is a
// new reference, so it is read fresh at once.
async fn verification_secret(install: Uuid, reference: &str) -> AppResult<String> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((at, secret)) = cache.lock().expect("cache lock").get(reference)
        && at.elapsed() < SECRET_TTL
    {
        return Ok(secret.clone());
    }
    let secret = crate::variables::secret_store::read(install, reference).await?;
    cache
        .lock()
        .expect("cache lock")
        .insert(reference.to_owned(), (Instant::now(), secret.clone()));
    Ok(secret)
}

#[cfg(test)]
pub(in crate::chat) async fn slack_thread_list_ingress_exercise(
    pool: &sqlx::PgPool,
) -> anyhow::Result<()> {
    let (_, install) = super::worker::tests::install(pool).await?;
    super::thread_list::upsert_row(pool, install, uuid::Uuid::new_v4(), "G9", "1.1", "h").await?;
    let reply = |thread: &str| {
        super::slack::message(
            &serde_json::json!({"event": {"type": "message", "channel_type": "group", "user": "U1", "channel": "G9", "ts": "2.2", "thread_ts": thread, "text": "looks good"}}),
            "UBOT",
        )
        .expect("a thread reply reads as a message")
    };
    assert!(follows_up(pool, install, &reply("1.1")).await?);
    assert!(!follows_up(pool, install, &reply("3.3")).await?);
    Ok(())
}

#[cfg(test)]
mod tests {
    /// A command that ends in time answers itself; a slower one is handed back still running,
    /// so the person gets a first reply and its answer follows.
    #[tokio::test]
    async fn a_slow_command_is_handed_back_running() {
        use std::time::Duration;
        let quick = tokio::spawn(async { "done" });
        let done = super::in_time(Duration::from_secs(5), quick).await;
        assert_eq!(done.ok().unwrap().unwrap(), "done");
        let slow = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            "late"
        });
        let Err(running) = super::in_time(Duration::from_millis(5), slow).await else {
            panic!("a slow command must not block the first reply");
        };
        assert_eq!(running.await.unwrap(), "late");
    }

    #[test]
    fn request_url_names_provider_and_organization() {
        assert_eq!(
            super::request_url(
                "https://team.example.dev/",
                super::Provider::Slack,
                uuid::Uuid::nil()
            ),
            "https://team.example.dev/api/v1/chat/slack/events/00000000-0000-0000-0000-000000000000"
        );
    }

    #[test]
    fn calibration_reactions_queue_negative_message_reactions_only() {
        let neg = serde_json::json!({
            "event": {
                "type": "reaction_added",
                "reaction": "thumbsdown",
                "item": {"type": "message", "channel": "C1", "ts": "1.1"}
            }
        });
        assert!(super::is_calibration_reaction(&neg));
        let pos = serde_json::json!({
            "event": {
                "type": "reaction_added",
                "reaction": "+1",
                "item": {"type": "message", "channel": "C1", "ts": "1.1"}
            }
        });
        assert!(!super::is_calibration_reaction(&pos));
    }

    #[tokio::test]
    async fn slow_command_falls_back_to_slack_dm_when_response_url_expires() {
        use axum::{
            Router,
            body::Bytes,
            http::{StatusCode, Uri},
            response::IntoResponse,
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };
        use std::time::Duration;

        let _env_guard = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
        let response_url_hits = Arc::new(AtomicUsize::new(0));
        let dm_calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let r_hits = response_url_hits.clone();
        let d_calls = dm_calls.clone();

        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let r_hits = r_hits.clone();
            let d_calls = d_calls.clone();
            async move {
                let raw = String::from_utf8_lossy(&body).to_string();
                match uri.path() {
                    "/response_url_expired" => {
                        r_hits.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::GONE, "expired_url").into_response()
                    }
                    "/conversations.open" => {
                        d_calls
                            .lock()
                            .unwrap()
                            .push(("conversations.open".into(), raw));
                        (
                            StatusCode::OK,
                            r#"{"ok":true,"channel":{"id":"D_FALLBACK"}}"#,
                        )
                            .into_response()
                    }
                    "/chat.postMessage" => {
                        d_calls
                            .lock()
                            .unwrap()
                            .push(("chat.postMessage".into(), raw));
                        (
                            StatusCode::OK,
                            r#"{"ok":true,"channel":"D_FALLBACK","ts":"1700.42"}"#,
                        )
                            .into_response()
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK across chat tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let slow = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok("Pending items: 2 waiting.".to_owned())
        });
        let Err(running) = super::in_time(Duration::from_millis(5), slow).await else {
            panic!("slow command should exceed wait limit");
        };

        let install_id = uuid::Uuid::new_v4();
        let org_id = uuid::Uuid::new_v4();
        super::finish_late_command(
            super::Provider::Slack,
            install_id,
            org_id,
            &format!("{base_url}/response_url_expired"),
            "U_SLOW",
            running,
            || async move {
                Ok(Some(crate::chat::Install {
                    id: install_id,
                    provider: super::Provider::Slack,
                    app_user_id: "U_BOT".into(),
                    token: "xoxb-test-token".into(),
                    project_id: None,
                    app_version: 13,
                }))
            },
        )
        .await;

        // SAFETY: serialized by SLACK_API_URL_LOCK across chat tests.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        // 410 fails fast on 1 attempt and falls back to conversations.open + chat.postMessage.
        assert_eq!(response_url_hits.load(Ordering::SeqCst), 1);
        let calls = dm_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            2,
            "expected conversations.open + chat.postMessage: {calls:?}"
        );
        assert_eq!(calls[0].0, "conversations.open");
        assert!(calls[0].1.contains("U_SLOW"), "{}", calls[0].1);
        assert_eq!(calls[1].0, "chat.postMessage");
        assert!(calls[1].1.contains("D_FALLBACK"), "{}", calls[1].1);
        assert!(
            calls[1].1.contains("Pending") && calls[1].1.contains("waiting"),
            "{}",
            calls[1].1
        );
    }

    #[tokio::test]
    async fn slow_command_skips_dm_fallback_when_response_url_recovers_on_retry() {
        use axum::{
            Router,
            http::{StatusCode, Uri},
            response::IntoResponse,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            let h = h.clone();
            async move {
                assert_eq!(uri.path(), "/response_url_flaky");
                if h.fetch_add(1, Ordering::SeqCst) == 0 {
                    (StatusCode::INTERNAL_SERVER_ERROR, "transient").into_response()
                } else {
                    (StatusCode::OK, "ok").into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let running = tokio::spawn(async { Ok("Recovered via retry.".to_owned()) });
        let install_loads = Arc::new(AtomicUsize::new(0));
        let loads = install_loads.clone();
        super::finish_late_command(
            super::Provider::Slack,
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            &format!("{base_url}/response_url_flaky"),
            "U_OK",
            running,
            || async move {
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            },
        )
        .await;

        server.abort();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            install_loads.load(Ordering::SeqCst),
            0,
            "install should not be loaded when response_url succeeds"
        );
    }
}
