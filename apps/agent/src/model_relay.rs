//! Bounded model streams carried by the owner's authenticated OpenShell forward.
//! This guest queue grants no authority: the host and model broker authorize requests.
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot};
use uuid::Uuid;

pub(crate) const INPUT_LIMIT: usize = 2 * 1024 * 1024;
pub(crate) const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub id: Uuid,
    pub path: String,
    pub permit: String,
    pub body: String,
}

struct Queue {
    send: mpsc::Sender<Request>,
    receive: Mutex<mpsc::Receiver<Request>>,
    pending: Mutex<HashMap<Uuid, oneshot::Sender<Response>>>,
    capacity: Arc<Semaphore>,
}

/// The header by which the model client tells the broker that a Responses call is for a
/// server that only speaks OpenAI's API. Studio still authorizes the endpoint.
pub(crate) const ENDPOINT_CAPABLE: &str = "x-model-endpoint-capable";
/// How a relayed call carries [`ENDPOINT_CAPABLE`] to the owner. It is a route of its own,
/// not a field of [`Request`]: an older owner refuses an unknown route at once, but cannot
/// read an unknown field, and the caller would wait for an answer that never comes.
pub(crate) const ENDPOINT_RESPONSES: &str = "/openai/v1/responses?endpoint=compatible";

/// Accept only the broker's fixed inference routes, never a caller-selected upstream.
pub(crate) fn allowed_path(path: &str) -> bool {
    matches!(
        path,
        "/openai/v1/responses"
            | ENDPOINT_RESPONSES
            | "/openai/v1/chat/completions"
            | "/anthropic/v1/messages"
            | "/openrouter/v1/chat/completions"
            | "/tuara/v1/chat/completions"
            | "/google/v1/models/gemini-4-hydrogen:streamGenerateContent?alt=sse"
            | "/google/v1/models/gemini-4-carbon:streamGenerateContent?alt=sse"
            | "/google/v1/models/gemini-4-argon:streamGenerateContent?alt=sse"
    )
}

pub(crate) fn router() -> Router {
    let (send, receive) = mpsc::channel(4);
    let queue = Arc::new(Queue {
        send,
        receive: Mutex::new(receive),
        pending: Mutex::new(HashMap::new()),
        capacity: Arc::new(Semaphore::new(4)),
    });
    Router::new()
        .route("/_model/next", get(next))
        .route("/_model/pending/{id}", get(pending))
        .route("/_model/reply/{id}", post(reply))
        .route("/openai/v1/responses", post(request))
        .route("/openai/v1/chat/completions", post(request))
        .route("/openrouter/v1/chat/completions", post(request))
        .route("/tuara/v1/chat/completions", post(request))
        .route("/anthropic/v1/messages", post(request))
        .route("/google/v1/models/{operation}", post(request))
        .layer(axum::extract::DefaultBodyLimit::max(INPUT_LIMIT))
        .with_state(queue)
}

async fn request(
    State(queue): State<Arc<Queue>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("");
    if method != Method::POST
        || !allowed_path(path)
        || headers.contains_key("cookie")
        || headers.contains_key("origin")
        || headers.contains_key("x-model-service-authorization")
        || headers.get_all("authorization").iter().count() != 1
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let endpoint = headers.get(ENDPOINT_CAPABLE).is_some_and(|v| v == "1");
    let path = if endpoint && path == "/openai/v1/responses" {
        ENDPOINT_RESPONSES
    } else {
        path
    };
    let Some(permit) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| (32..=256).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_graphic()))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(body) = String::from_utf8(body.to_vec()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if serde_json::from_str::<serde_json::Value>(&body).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(capacity) = queue.capacity.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let (send, receive) = oneshot::channel();
    let id = Uuid::new_v4();
    {
        let mut pending = queue.pending.lock().await;
        pending.retain(|_, sender| !sender.is_closed());
        pending.insert(id, send);
    }
    if queue
        .send
        .try_send(Request {
            id,
            path: path.into(),
            permit: permit.into(),
            body,
        })
        .is_err()
    {
        queue.pending.lock().await.remove(&id);
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let response = tokio::time::timeout(Duration::from_secs(30 * 60), receive).await;
    queue.pending.lock().await.remove(&id);
    match response {
        Ok(Ok(response)) => {
            let (parts, body) = response.into_parts();
            let stream = futures::stream::unfold(
                (body.into_data_stream(), capacity),
                |(mut stream, capacity)| async move {
                    stream.next().await.map(|chunk| (chunk, (stream, capacity)))
                },
            );
            Response::from_parts(parts, Body::from_stream(stream))
        }
        _ => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}

async fn next(State(queue): State<Arc<Queue>>) -> Response {
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        let mut receive = queue.receive.lock().await;
        while let Some(request) = receive.recv().await {
            if queue
                .pending
                .lock()
                .await
                .get(&request.id)
                .is_some_and(|sender| !sender.is_closed())
            {
                return Some(request);
            }
        }
        None
    })
    .await;
    match result {
        Ok(Some(request)) => Json(request).into_response(),
        _ => StatusCode::NO_CONTENT.into_response(),
    }
}

async fn pending(State(queue): State<Arc<Queue>>, Path(id): Path<Uuid>) -> StatusCode {
    if queue
        .pending
        .lock()
        .await
        .get(&id)
        .is_some_and(|sender| !sender.is_closed())
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn reply(
    State(queue): State<Arc<Queue>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Body,
) -> StatusCode {
    let Some(status) = headers
        .get("x-model-status")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|v| (200..=599).contains(v))
        .and_then(|v| StatusCode::from_u16(v).ok())
    else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(content_type) = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .filter(|v| matches!(*v, "text/event-stream" | "application/json"))
    else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(sender) = queue.pending.lock().await.remove(&id) else {
        return StatusCode::NOT_FOUND;
    };
    let (send, receive) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    let stream = futures::stream::unfold(receive, |mut receive| async move {
        receive.recv().await.map(|chunk| (chunk, receive))
    });
    let response = (
        status,
        [("content-type", content_type)],
        Body::from_stream(stream),
    )
        .into_response();
    if sender.send(response).is_err() {
        return StatusCode::GONE;
    }
    let mut input = body.into_data_stream();
    let started = std::time::Instant::now();
    let mut total = 0usize;
    let transfer = async {
        while let Some(chunk) = input.next().await {
            let chunk = chunk.map_err(std::io::Error::other)?;
            if chunk.len() > OUTPUT_LIMIT.saturating_sub(total) {
                return Err(std::io::Error::other("model response exceeds limit"));
            }
            total += chunk.len();
            send.send(Ok(chunk))
                .await
                .map_err(|_| std::io::Error::other("model consumer disconnected"))?;
        }
        Ok::<_, std::io::Error>(())
    };
    let transferred = tokio::time::timeout(Duration::from_secs(30 * 60), transfer).await;
    match transferred {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        result => {
            let error = match result {
                Ok(Err(error)) => error,
                _ => std::io::Error::other("model response deadline"),
            };
            // The model client only reads a body that broke off. This names the reason:
            // an error reading the owner's upload is the tunnel, the others are local.
            tracing::warn!(
                %error,
                bytes = total,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "relayed model response ended before it was complete"
            );
            let _ = send.try_send(Err(error));
            StatusCode::BAD_GATEWAY
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;
    #[tokio::test]
    async fn streams_matching_reply_and_cancels_disconnected_consumers() {
        use axum::body::to_bytes;
        let router = router();
        let pending = tokio::spawn(
            router.clone().oneshot(
                axum::http::Request::post("/openai/v1/responses")
                    .header("authorization", format!("Bearer {}", "x".repeat(64)))
                    .body(Body::from("{}"))
                    .unwrap(),
            ),
        );
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::get("/_model/next")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let request: Request =
            serde_json::from_slice(&to_bytes(response.into_body(), INPUT_LIMIT).await.unwrap())
                .unwrap();
        let (send, receive) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
        let input = futures::stream::unfold(receive, |mut receive| async move {
            receive.recv().await.map(|chunk| (chunk, receive))
        });
        let upload = tokio::spawn(
            router.clone().oneshot(
                axum::http::Request::post(format!("/_model/reply/{}", request.id))
                    .header("x-model-status", "200")
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(input))
                    .unwrap(),
            ),
        );
        let response = pending.await.unwrap().unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let mut stream = response.into_body().into_data_stream();
        send.send(Ok(Bytes::from_static(b"data: first\n\n")))
            .await
            .unwrap();
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            b"data: first\n\n"[..]
        );
        assert!(
            !upload.is_finished(),
            "reply must stream before upstream completes"
        );
        drop(stream);
        send.send(Ok(Bytes::from_static(b"data: second\n\n")))
            .await
            .unwrap();
        drop(send);
        assert_eq!(
            upload.await.unwrap().unwrap().status(),
            StatusCode::BAD_GATEWAY
        );
        let duplicate = router
            .oneshot(
                axum::http::Request::post(format!("/_model/reply/{}", request.id))
                    .header("x-model-status", "200")
                    .header("content-type", "text/event-stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(duplicate.status(), StatusCode::NOT_FOUND);
    }

    /// The relay passes on only the route, permit and body. Without the endpoint mark the
    /// broker told Studio that it could not serve one, and Studio refused every Responses
    /// call on a compatible connection.
    #[tokio::test]
    async fn a_compatible_endpoint_responses_call_keeps_its_mark() {
        for (mark, path) in [(true, ENDPOINT_RESPONSES), (false, "/openai/v1/responses")] {
            let router = router();
            let mut call = axum::http::Request::post("/openai/v1/responses")
                .header("authorization", format!("Bearer {}", "x".repeat(64)));
            if mark {
                call = call.header(ENDPOINT_CAPABLE, "1");
            }
            let pending =
                tokio::spawn(router.clone().oneshot(call.body(Body::from("{}")).unwrap()));
            let next = axum::http::Request::get("/_model/next");
            let next = router
                .oneshot(next.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let bytes = axum::body::to_bytes(next.into_body(), INPUT_LIMIT)
                .await
                .unwrap();
            let request: Request = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request.path, path);
            assert!(allowed_path(&request.path));
            pending.abort();
        }
    }

    /// Foundry, 15 December 2026: a Delivery model on an OpenAI-compatible endpoint calls
    /// the broker's `openai.chat` route. The sandbox's relay did not list it, so the
    /// system relay's fallback answered 403 inside the sandbox, the harness read that as
    /// "the model refused this request", and every such delivery failed on its first call.
    #[tokio::test]
    async fn a_compatible_endpoint_chat_call_reaches_the_owner() {
        let router = crate::system_relay::router();
        let pending = tokio::spawn(
            router.clone().oneshot(
                axum::http::Request::post("/openai/v1/chat/completions")
                    .header("authorization", format!("Bearer {}", "x".repeat(64)))
                    .body(Body::from("{}"))
                    .unwrap(),
            ),
        );
        let next = router
            .oneshot(
                axum::http::Request::get("/_model/next")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        if next.status() != StatusCode::OK {
            let refused = pending.await.unwrap().unwrap();
            panic!(
                "the chat call was not queued for the owner: the relay answered {}",
                refused.status()
            );
        }
        let request: Request = serde_json::from_slice(
            &axum::body::to_bytes(next.into_body(), INPUT_LIMIT)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(request.path, "/openai/v1/chat/completions");
        pending.abort();
    }

    #[tokio::test]
    async fn rejects_destinations_and_guest_service_credentials() {
        assert!(!allowed_path("https://evil.example/openai/v1/responses"));
        assert!(!allowed_path(
            "/openai/v1/responses?url=https://evil.example"
        ));
        assert!(!allowed_path(
            "/google/v1/models/other:streamGenerateContent?alt=sse"
        ));
        for header in ["origin", "cookie", "x-model-service-authorization"] {
            let response = router()
                .oneshot(
                    axum::http::Request::post("/openai/v1/responses")
                        .header("authorization", format!("Bearer {}", "x".repeat(64)))
                        .header(header, "untrusted")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }
}
