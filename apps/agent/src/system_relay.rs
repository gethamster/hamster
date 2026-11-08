//! Loopback System requests carried by the owner's authenticated OpenShell forward.
//!
//! This queue runs inside the untrusted sandbox. The host independently checks
//! each destination and supplies the trusted binding and issuer credential.
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc, oneshot};
use uuid::Uuid;

const LIMIT: usize = 2 * 1024 * 1024;

/// Where the in-sandbox agent reaches Studio's tools: this relay on guest loopback.
pub(crate) fn url() -> String {
    format!("http://127.0.0.1:{}/", system_identity::SYSTEM_RELAY_PORT)
}

/// A peer's response ran past the reader's limit: it answered, unlike a broken read.
#[derive(Debug)]
pub(crate) struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("response too large")
    }
}

impl std::error::Error for TooLarge {}

/// Bound a peer's response while reading, including chunked bodies.
pub(crate) async fn read_body(
    mut response: reqwest::Response,
    limit: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(TooLarge.into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// One untrusted request for the host to validate and authorize.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub id: Uuid,
    pub path: String,
    pub assertion: Option<String>,
    pub body: String,
}

/// A response to exactly one queued request.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reply {
    pub status: u16,
    pub body: String,
}

struct Queue {
    send: mpsc::Sender<Request>,
    receive: Mutex<mpsc::Receiver<Request>>,
    pending: Mutex<HashMap<Uuid, oneshot::Sender<Reply>>>,
}

/// True only for the existing System callback surface; never for arbitrary URLs.
pub(crate) fn allowed_path(path: &str) -> bool {
    if let Some(id) = path
        .strip_prefix("/internal/agent/conversations/")
        .and_then(|rest| rest.strip_suffix("/operations"))
    {
        return Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id);
    }
    matches!(
        path,
        "/internal/agent/external-native/admit"
            | "/internal/agent/external-native/owner"
            | "/internal/agent/external-native/lifecycle"
            | "/internal/agent/oauth/vault"
    )
}

pub(crate) fn router() -> Router {
    let (send, receive) = mpsc::channel(32);
    let queue = Arc::new(Queue {
        send,
        receive: Mutex::new(receive),
        pending: Mutex::new(HashMap::new()),
    });
    Router::new()
        .route("/_relay/next", get(next))
        .route("/_relay/reply/{id}", post(reply))
        .fallback(request)
        .layer(axum::extract::DefaultBodyLimit::max(LIMIT))
        .with_state(queue)
        .merge(crate::model_relay::router())
}

async fn request(
    State(queue): State<Arc<Queue>>,
    uri: axum::http::Uri,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if method != axum::http::Method::POST
        || uri.query().is_some()
        || !allowed_path(uri.path())
        || headers.contains_key("cookie")
        || headers.contains_key("origin")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(body) = String::from_utf8(body.to_vec()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if serde_json::from_str::<serde_json::Value>(&body).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let assertion = headers
        .get("x-adam-tool-assertion")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if assertion.as_ref().is_some_and(|v| v.len() > 16384) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let id = Uuid::new_v4();
    let (send, receive) = oneshot::channel();
    {
        let mut pending = queue.pending.lock().await;
        if pending.len() >= 32 {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        pending.insert(id, send);
    }
    if queue
        .send
        .try_send(Request {
            id,
            path: uri.path().into(),
            assertion,
            body,
        })
        .is_err()
    {
        queue.pending.lock().await.remove(&id);
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let response = tokio::time::timeout(Duration::from_secs(40), receive).await;
    queue.pending.lock().await.remove(&id);
    match response {
        Ok(Ok(reply)) => (
            StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY),
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            reply.body,
        )
            .into_response(),
        _ => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}

async fn next(State(queue): State<Arc<Queue>>) -> axum::response::Response {
    // Several host workers poll at once. The wait for the queue counts toward the 20
    // seconds, so an idle poll ends before the host's 30 second request timeout.
    let next = async { queue.receive.lock().await.recv().await };
    match tokio::time::timeout(Duration::from_secs(20), next).await {
        Ok(Some(request)) => Json(request).into_response(),
        _ => StatusCode::NO_CONTENT.into_response(),
    }
}

async fn reply(
    State(queue): State<Arc<Queue>>,
    Path(id): Path<Uuid>,
    Json(reply): Json<Reply>,
) -> StatusCode {
    if !(200..=599).contains(&reply.status) || reply.body.len() > LIMIT {
        return StatusCode::BAD_REQUEST;
    }
    match queue.pending.lock().await.remove(&id) {
        Some(sender) => {
            if sender.send(reply).is_ok() {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::NOT_FOUND
            }
        }
        None => StatusCode::NOT_FOUND,
    }
}

/// Run the guest loopback relay under the sandbox's existing lifecycle owner.
pub fn main() -> i32 {
    let result = tokio::runtime::Runtime::new().and_then(|runtime| {
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind((
                std::net::Ipv4Addr::LOCALHOST,
                system_identity::SYSTEM_RELAY_PORT,
            ))
            .await?;
            axum::serve(listener, router()).await
        })
    });
    if result.is_ok() {
        0
    } else {
        eprintln!("System relay unavailable");
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;

    #[tokio::test]
    async fn relay_returns_only_the_matching_response_and_refuses_admin_routes() {
        let router = router();
        let callback = format!(
            "/internal/agent/conversations/{}/operations",
            Uuid::new_v4()
        );
        let pending = tokio::spawn(
            router.clone().oneshot(
                axum::http::Request::post(&callback)
                    .header("content-type", "application/json")
                    .body(Body::from("{\"capability\":\"team.get\"}"))
                    .unwrap(),
            ),
        );
        let request = router
            .clone()
            .oneshot(
                axum::http::Request::get("/_relay/next")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let request: Request =
            serde_json::from_slice(&to_bytes(request.into_body(), LIMIT).await.unwrap()).unwrap();
        assert_eq!(request.path, callback);
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::post(format!("/_relay/reply/{}", request.id))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"status":200,"body":"{\"ok\":true}"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::OK);
        for path in [
            "/internal/team/minions/lifecycle",
            "/internal/agent-principals/token",
            "https://another.example/internal/agent/oauth/vault",
        ] {
            assert!(!allowed_path(path));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_poll_ends_in_time_while_another_worker_holds_the_queue() {
        // The host polls with several callback workers and gives each poll 30 seconds.
        let router = router();
        let poll = || {
            let router = router.clone();
            async move {
                let started = tokio::time::Instant::now();
                let response = router
                    .oneshot(
                        axum::http::Request::get("/_relay/next")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                (response.status(), started.elapsed())
            }
        };
        let (first, second) = tokio::join!(poll(), poll());
        for (status, elapsed) in [first, second] {
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert!(
                elapsed <= Duration::from_secs(20),
                "an idle poll took {elapsed:?}"
            );
        }
    }
}
