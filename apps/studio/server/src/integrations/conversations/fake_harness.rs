//! A mock Adam session server for database smokes. Sessions live in memory, like a sandbox's
//! SQLite journal, and are lost when the sandbox is "replaced". Stream reads behave like Adam's:
//! a bounded read (`includeTailIndex`) closes at the tail, and a live read follows the session
//! under a lease with heartbeats, ending with the lease-ended control line.
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Lease and heartbeat of live reads, shortened from Adam's 60 s and 10 s.
pub(crate) const LEASE: Duration = Duration::from_millis(300);
pub(crate) const HEARTBEAT: Duration = Duration::from_millis(100);

#[derive(Clone, Default)]
pub(crate) struct Harness {
    pub sessions: Arc<Mutex<HashMap<String, Vec<Value>>>>,
    pub created: Arc<Mutex<Vec<Value>>>,
    pub messages: Arc<Mutex<Vec<Value>>>,
    /// The signed context of each message in `messages`, in order: whose session it is
    /// (`actor_id`) and who spoke (`speaker_id`).
    pub signed: Arc<Mutex<Vec<Value>>>,
    /// Give a session only to the member who opened it, as Adam does: anyone else's read or
    /// message is refused.
    pub owned: Arc<AtomicBool>,
    /// Who opened each session (`actor_id` of the request that created it).
    pub openers: Arc<Mutex<HashMap<String, Value>>>,
    /// Answer `/version` as an agent from before agent-harness level 8, which reports no
    /// interface levels and ignores a turn's speaker.
    pub older_agent: Arc<AtomicBool>,
    /// Sessions that refuse messages as no longer active.
    pub ended: Arc<Mutex<HashSet<String>>>,
    /// Sessions the harness ended and its retention purged: history reads answer 410
    /// `session_expired` and messages are refused as no longer active, as Adam does.
    pub expired: Arc<Mutex<HashSet<String>>>,
    /// When set, a message only records `message.received`; the test emits the rest of the
    /// turn with `emit`. Otherwise every message is answered at once with an echo.
    pub scripted: Arc<AtomicBool>,
    /// Run a task that keeps taking steps until the real cancel request aborts it.
    pub run_until_cancelled: Arc<AtomicBool>,
    pub running_turns: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
    /// Lose one accepted message response while retaining its delivery receipt.
    pub lose_next_response: Arc<AtomicBool>,
    /// Refuse one message as an agent that is not available, without taking it.
    pub refuse_next: Arc<AtomicBool>,
    /// Answer one message with a plain conflict, without taking it, as an agent may that is
    /// being replaced.
    pub conflict_next: Arc<AtomicBool>,
    /// Accept one message and never run it, as a session does whose run no worker claims.
    pub swallow_next: Arc<AtomicBool>,
    /// The active workspace accepts only its configured execution revision.
    pub required_revision: Arc<Mutex<Option<String>>>,
    /// A temporary response while a retained session is unavailable.
    pub stream_status: Arc<Mutex<Option<StatusCode>>>,
    /// Live (unbounded) reads opened, to observe reconnects across lease ends.
    pub live_reads: Arc<AtomicUsize>,
    /// Live reads bring nothing more after their first line, not even a heartbeat or an end, as
    /// those of a workspace that stopped.
    pub silent: Arc<AtomicBool>,
    /// Live reads bring events only: no heartbeat, and no end of the lease.
    pub events_only: Arc<AtomicBool>,
    /// Bounded (catch-up) reads served.
    pub bounded_reads: Arc<AtomicUsize>,
    /// Hold the next message request open, like an agent still starting, until `release`.
    pub hold_next: Arc<AtomicBool>,
    /// Signalled when a held message request arrives.
    pub held: Arc<tokio::sync::Notify>,
    /// Lets a held message request continue.
    pub release: Arc<tokio::sync::Notify>,
    /// Hold the answer to the next stream read back, as it was when the read arrived, until
    /// `release_read`.
    pub hold_next_read: Arc<AtomicBool>,
    /// Signalled when the answer to a read is held.
    pub read_held: Arc<tokio::sync::Notify>,
    /// Lets a held answer go.
    pub release_read: Arc<tokio::sync::Notify>,
}

impl Harness {
    pub(crate) fn replace_sandbox(&self) {
        self.sessions.lock().unwrap().clear();
    }

    /// Every current session ends; later messages to them are refused.
    pub(crate) fn end_sessions(&self) {
        self.ended
            .lock()
            .unwrap()
            .extend(self.sessions.lock().unwrap().keys().cloned());
    }

    /// Every current session idles past its timeout, ends, and has its history purged.
    pub(crate) fn expire_sessions(&self) {
        let sessions: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        self.ended.lock().unwrap().extend(sessions.iter().cloned());
        self.expired.lock().unwrap().extend(sessions);
    }
    /// The agent emits an event mid-turn.
    pub(crate) fn emit(&self, session: &str, event: Value) {
        if let Some(events) = self.sessions.lock().unwrap().get_mut(session) {
            events.push(event);
        }
    }

    /// The turn of the session's latest message fails, for `reason`.
    pub(crate) fn fail_turn(&self, session: &str, reason: &str) {
        let events = self.events(session);
        let taken_in = |event: &&Value| event["type"] == "message.received";
        let turn = events
            .iter()
            .rfind(taken_in)
            .expect("a message was taken in")["data"]["turnId"]
            .clone();
        self.fail(session, &turn, reason);
    }

    /// `turn` of the session fails, for `reason`.
    pub(crate) fn fail(&self, session: &str, turn: &Value, reason: &str) {
        self.emit(session, json!({"type":"turn.failed","data":{"turnId":turn,"code":"MODEL_CALL_FAILED",
            "message":"The model did not answer.","details":{"personFacingReason":reason,"retryable":false}}}));
    }

    /// The agent emits events that reach a live read in one piece.
    pub(crate) fn emit_together(&self, session: &str, together: impl IntoIterator<Item = Value>) {
        if let Some(events) = self.sessions.lock().unwrap().get_mut(session) {
            events.extend(together);
        }
    }

    /// The events a session has emitted so far.
    pub(crate) fn events(&self, session: &str) -> Vec<Value> {
        self.sessions
            .lock()
            .unwrap()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    /// Serves the harness on a loopback port; returns its base URL.
    pub(crate) async fn serve(&self) -> anyhow::Result<(String, tokio::task::JoinHandle<()>)> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let routes = Router::new()
            .route("/version", get(version))
            .route("/eve/v1/session", post(prewarm))
            .route("/eve/v1/session/{id}", post(message))
            .route("/eve/v1/session/{id}/cancel", post(cancel))
            .route("/eve/v1/session/{id}/stream", get(stream))
            .with_state(self.clone());
        let router = Router::new()
            .merge(routes.clone())
            .nest("/sandboxes/test", routes);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok((url, server))
    }
}

/// The agent's `/version`: the current agent reports the agent-harness levels it serves.
async fn version(State(harness): State<Harness>) -> Json<Value> {
    let interfaces = if harness.older_agent.load(Ordering::SeqCst) {
        json!({})
    } else {
        json!({"agent-harness":{"serves":{"min":4,"max":8}}})
    };
    Json(json!({"component":"agent","interfaces":interfaces}))
}

async fn prewarm(
    State(harness): State<Harness>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !revision_matches(&harness, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut created = harness.created.lock().unwrap();
    let session = format!("session-{}", created.len() + 1);
    created.push(body);
    harness
        .openers
        .lock()
        .unwrap()
        .insert(session.clone(), signed_actor(&headers));
    harness
        .sessions
        .lock()
        .unwrap()
        .insert(session.clone(), vec![]);
    Json(json!({"sessionId":session})).into_response()
}

async fn message(
    State(harness): State<Harness>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !revision_matches(&harness, &headers) || !opened_by(&harness, &session, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if harness.hold_next.swap(false, Ordering::SeqCst) {
        harness.held.notify_one();
        harness.release.notified().await;
    }
    if harness.refuse_next.swap(false, Ordering::SeqCst) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    if harness.conflict_next.swap(false, Ordering::SeqCst) {
        return StatusCode::CONFLICT.into_response();
    }
    if harness.ended.lock().unwrap().contains(&session) {
        return (
            StatusCode::CONFLICT,
            Json(json!({"code":"session_not_active"})),
        )
            .into_response();
    }
    let mut sessions = harness.sessions.lock().unwrap();
    let Some(events) = sessions.get_mut(&session) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Session not found."})),
        )
            .into_response();
    };
    if harness.swallow_next.swap(false, Ordering::SeqCst) {
        return Json(json!({"sessionId":session,"accepted":true})).into_response();
    }
    let mut messages = harness.messages.lock().unwrap();
    if body["deliveryId"].is_string()
        && messages
            .iter()
            .any(|prior| prior["deliveryId"] == body["deliveryId"])
    {
        return Json(json!({"sessionId":session,"accepted":true})).into_response();
    }
    let text = summary(&body["message"]);
    let turn = events.len();
    let delivery = event_delivery(&headers, &body).unwrap_or_else(|| body["deliveryId"].clone());
    events.push(json!({"type":"message.received","meta":{"deliveryIds":[delivery]},"data":{"message":text,"turnId":turn}}));
    if !harness.scripted.load(Ordering::SeqCst) {
        events.push(json!({"type":"message.completed","data":{"message":format!("Echo: {text}"),"turnId":turn}}));
    }
    messages.push(body);
    harness
        .signed
        .lock()
        .unwrap()
        .push(claims(&headers).map_or(Value::Null, |claims| claims["context"].clone()));
    if harness.run_until_cancelled.load(Ordering::SeqCst) {
        let agent = harness.clone();
        let id = session.clone();
        let running = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                agent.emit(&id, json!({"type":"step.completed","data":{"turnId":turn}}));
            }
        });
        harness
            .running_turns
            .lock()
            .unwrap()
            .insert(session.clone(), running);
    }
    if harness.lose_next_response.swap(false, Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"Receipt lost"})),
        )
            .into_response();
    }
    Json(json!({"sessionId":session,"accepted":true})).into_response()
}

async fn cancel(
    State(harness): State<Harness>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !revision_matches(&harness, &headers) || body["tasks"] != true {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let turn = harness.running_turns.lock().unwrap().remove(&session);
    let Some(turn) = turn else {
        return StatusCode::NOT_FOUND.into_response();
    };
    turn.abort();
    assert!(
        turn.await.unwrap_err().is_cancelled(),
        "the running turn was aborted"
    );
    harness.emit(&session, json!({"type":"turn.cancelled"}));
    Json(json!({"cancelled":true})).into_response()
}

fn claims(headers: &HeaderMap) -> Option<Value> {
    let token = headers.get("x-studio-assertion")?.to_str().ok()?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?).ok()
}

fn signed_actor(headers: &HeaderMap) -> Value {
    claims(headers).map_or(Value::Null, |claims| claims["context"]["actor_id"].clone())
}

/// Adam's session owner check, when `owned` asks for it.
fn opened_by(harness: &Harness, session: &str, headers: &HeaderMap) -> bool {
    !harness.owned.load(Ordering::SeqCst)
        || harness
            .openers
            .lock()
            .unwrap()
            .get(session)
            .is_none_or(|opener| *opener == signed_actor(headers))
}

fn revision_matches(harness: &Harness, headers: &HeaderMap) -> bool {
    let expected = harness.required_revision.lock().unwrap();
    expected.as_ref().is_none_or(|revision| {
        claims(headers).is_some_and(|claims| claims["context"]["application_revision"] == *revision)
    })
}

// The real Eve route namespaces the retry key by the signed service context.
// This mock reads that context only to reproduce its event identity.
fn event_delivery(headers: &HeaderMap, body: &Value) -> Option<Value> {
    let claims = claims(headers)?;
    let context = &claims["context"];
    let principal = crate::agent_access::local_principal().ok()?;
    let delivery = crate::intelligence::presentation::eve_delivery(
        &principal,
        context["organization_id"].as_str()?.parse().ok()?,
        context["conversation_id"].as_str()?.parse().ok()?,
        context["actor_id"].as_str()?.parse().ok()?,
        body["deliveryId"].as_str()?,
    );
    Some(json!(delivery))
}

/// Adam's `message.received` text: a string as is; parts joined, files as `[file: …]`.
fn summary(message: &Value) -> String {
    match message {
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part["type"].as_str() {
                Some("file") => format!(
                    "[file: {} ({})]",
                    part["filename"].as_str().unwrap_or_default(),
                    part["mediaType"].as_str().unwrap_or_default()
                ),
                _ => part["text"].as_str().unwrap_or_default().to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.as_str().unwrap_or_default().to_owned(),
    }
}

async fn stream(
    State(harness): State<Harness>,
    Path(session): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let given = stream_answer(&harness, session, &query, &headers);
    if harness.hold_next_read.swap(false, Ordering::SeqCst) {
        harness.read_held.notify_one();
        harness.release_read.notified().await;
    }
    given
}

fn stream_answer(
    harness: &Harness,
    session: String,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
) -> Response {
    if !revision_matches(harness, headers) || !opened_by(harness, &session, headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(status) = *harness.stream_status.lock().unwrap() {
        return status.into_response();
    }
    if harness.expired.lock().unwrap().contains(&session) {
        return (
            StatusCode::GONE,
            Json(json!({"ok":false,"code":"session_expired","error":"Session history is no longer available."})),
        )
            .into_response();
    }
    let sessions = harness.sessions.lock().unwrap();
    let Some(events) = sessions.get(&session) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Session not found."})),
        )
            .into_response();
    };
    let start: usize = query
        .get("startIndex")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if !query.contains_key("includeTailIndex") {
        harness.live_reads.fetch_add(1, Ordering::SeqCst);
        return live_body(harness.clone(), session, start).into_response();
    }
    harness.bounded_reads.fetch_add(1, Ordering::SeqCst);
    let mut body = String::from("\n");
    for event in events.iter().skip(start) {
        body.push_str(&event.to_string());
        body.push('\n');
    }
    let tail = events.len() as i64 - 1;
    ([("x-eve-stream-tail-index", tail.to_string())], body).into_response()
}

/// Adam's leased live read: events from `start` as they are emitted, those ready together in one
/// piece, a blank heartbeat while quiet, and the lease-ended control line when the lease runs out.
fn live_body(harness: Harness, session: String, start: usize) -> Body {
    let opened = tokio::time::Instant::now();
    let events = futures::stream::unfold(
        (start, opened, false),
        move |(mut cursor, mut beat, done)| {
            let (harness, session) = (harness.clone(), session.clone());
            async move {
                if done {
                    return None;
                }
                loop {
                    if harness.silent.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        continue;
                    }
                    let ready = harness.events(&session);
                    if let Some(next) = ready.get(cursor..).filter(|next| !next.is_empty()) {
                        cursor = ready.len();
                        let lines = next.iter().map(|event| format!("{event}\n")).collect();
                        return Some((Ok::<String, std::io::Error>(lines), (cursor, beat, false)));
                    }
                    if harness.events_only.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        continue;
                    }
                    if opened.elapsed() >= LEASE {
                        let control = "{\"$eve\":\"stream.lease-ended\",\"version\":1}\n";
                        return Some((Ok(control.to_owned()), (cursor, beat, true)));
                    }
                    if beat.elapsed() >= HEARTBEAT {
                        beat = tokio::time::Instant::now();
                        return Some((Ok("\n".to_owned()), (cursor, beat, false)));
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        },
    );
    Body::from_stream(futures::stream::once(async { Ok("\n".to_owned()) }).chain(events))
}

/// Restores the process-wide harness configuration a smoke changed.
pub(crate) struct Environment(Vec<(&'static str, Option<String>)>);
impl Environment {
    pub(crate) fn capture() -> Self {
        Self::keys(&[
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            "STUDIO_HARNESS_SERVICE_SECRET",
            "STUDIO_HARNESS_URL",
            "STUDIO_BACKEND_CREDENTIALS_JSON",
        ])
    }
    /// Restores exactly `keys` when dropped.
    pub(crate) fn keys(keys: &[&'static str]) -> Self {
        Self(
            keys.iter()
                .map(|&key| (key, std::env::var(key).ok()))
                .collect(),
        )
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            // SAFETY: database smokes run one at a time.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}
