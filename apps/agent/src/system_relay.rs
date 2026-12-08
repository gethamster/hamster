//! Loopback System requests carried by the owner's authenticated OpenShell forward.
//!
//! This queue runs inside the untrusted sandbox. The host independently checks
//! each destination and supplies the trusted binding and issuer credential.
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc, oneshot};
use uuid::Uuid;

pub(crate) const LIMIT: usize = 2 * 1024 * 1024;
/// How long the relay holds a callback for a host worker to answer before it gives up: a bare
/// 504 when a worker took it, or "not received" when none did.
pub(crate) const CALLBACK_WAIT: Duration = Duration::from_secs(40);
/// A reply carries Studio's body of up to `LIMIT` bytes as a JSON string. Escaping its
/// quotes and backslashes can double it, so the envelope may be twice as large.
const REPLY_LIMIT: usize = 2 * LIMIT + 4096;
const SOURCE_AUTHORIZE: &str = "/_source/authorize";
/// About two minutes: longer than the identity outages seen in production.
const UNANSWERED_RETRIES: u32 = 40;
const UNANSWERED_PAUSE: Duration = Duration::from_secs(3);

/// Where the in-sandbox agent reaches Studio's tools: this relay on guest loopback.
pub(crate) fn url() -> String {
    format!("http://127.0.0.1:{}/", system_identity::SYSTEM_RELAY_PORT)
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase", deny_unknown_fields)]
pub(crate) enum SourceRemote {
    Github {
        path: String,
    },
    OurGit {
        our_git_remote: String,
        credential_id: String,
    },
}

impl SourceRemote {
    fn valid(&self) -> bool {
        use crate::source_checkout::{
            valid_github_path, valid_our_git_credential_id, valid_our_git_remote,
        };
        match self {
            Self::Github { path } => valid_github_path(path),
            Self::OurGit {
                our_git_remote,
                credential_id,
            } => valid_our_git_remote(our_git_remote) && valid_our_git_credential_id(credential_id),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SourceAccess {
    pub can_write: bool,
}

/// Git runs without Studio's signing environment. Ask the relay process to use
/// the current generation's existing, read-only runtime authority.
pub(crate) async fn authorize_source(input: &SourceRemote) -> anyhow::Result<SourceAccess> {
    let client = crate::client_transport::scoped()?;
    let endpoint = format!("{}{}", url().trim_end_matches('/'), SOURCE_AUTHORIZE);
    let (mut retries, mut unanswered) = (0, 0);
    let response = loop {
        match client
            .post(&endpoint)
            .timeout(Duration::from_secs(15))
            .json(input)
            .send()
            .await
        {
            // Recovery can start just before the local relay binds its port.
            Err(error) if error.is_connect() && retries < 20 => {
                retries += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // The relay answers 503 while Studio or its identity service gives no answer.
            // A push must wait that out; a refusal (403) still ends at once.
            Ok(response)
                if response.status() == StatusCode::SERVICE_UNAVAILABLE
                    && unanswered < UNANSWERED_RETRIES =>
            {
                unanswered += 1;
                tokio::time::sleep(UNANSWERED_PAUSE).await;
            }
            result => break result?.error_for_status()?,
        }
    };
    Ok(serde_json::from_slice(&read_body(response, 1024).await?)?)
}

/// Bound a peer's response while reading, including chunked bodies.
pub(crate) async fn read_body(
    mut response: reqwest::Response,
    limit: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            chunk.len() <= limit.saturating_sub(bytes.len()),
            "response too large"
        );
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
    pending: Mutex<HashMap<Uuid, Waiting>>,
}

/// A queued callback whose caller is still waiting for its reply.
struct Waiting {
    reply: oneshot::Sender<Reply>,
    /// A host worker has taken it, so System may have received it.
    taken: bool,
}

/// The reply for a callback that was not handed to System: no host worker took it (the
/// lifecycle owner is restarting), or the owner could not reach System. Nothing ran, so
/// the caller may send any callback again (`client::StudioClient::execute`).
pub(crate) fn unreached_reply() -> Reply {
    Reply {
        status: 503,
        body: serde_json::json!({
            "error": "System did not receive this call.",
            "code": system_service_lifecycle::wait::UNREACHED_CODE,
        })
        .to_string(),
    }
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
        .route(
            "/_relay/reply/{id}",
            post(reply).layer(axum::extract::DefaultBodyLimit::max(REPLY_LIMIT)),
        )
        .route(
            SOURCE_AUTHORIZE,
            post(source_access).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        // The sandbox's `knowledge` command (`knowledge_fetch`).
        .route(
            crate::knowledge_fetch::READ_PATH,
            post(|uri, headers, body| {
                crate::knowledge_fetch::relay("team.knowledge.read", uri, headers, body)
            })
            .layer(axum::extract::DefaultBodyLimit::max(
                crate::knowledge_fetch::REQUEST_LIMIT,
            )),
        )
        .route(
            crate::knowledge_fetch::SEARCH_PATH,
            post(|uri, headers, body| {
                crate::knowledge_fetch::relay("team.knowledge.search", uri, headers, body)
            })
            .layer(axum::extract::DefaultBodyLimit::max(
                crate::knowledge_fetch::REQUEST_LIMIT,
            )),
        )
        .route(
            "/_web/search",
            post(|uri, headers, body| crate::web_research::relay("web.search", uri, headers, body))
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/_web/fetch",
            post(|uri, headers, body| crate::web_research::relay("web.fetch", uri, headers, body))
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .fallback(request)
        .layer(axum::extract::DefaultBodyLimit::max(LIMIT))
        .with_state(queue)
        .merge(crate::model_relay::router())
}

async fn source_access(
    uri: Uri,
    headers: HeaderMap,
    Json(input): Json<SourceRemote>,
) -> Result<Json<SourceAccess>, StatusCode> {
    if uri.query().is_some()
        || headers.contains_key("cookie")
        || headers.contains_key("origin")
        || !input.valid()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let scope = crate::minion::session()
        .map_err(|_| StatusCode::FORBIDDEN)?
        .ok_or(StatusCode::FORBIDDEN)?;
    let client = crate::client::StudioClient::from_minion_session(&scope)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let result = client
        .execute(
            "team.source.authorize_remote",
            serde_json::to_value(input).map_err(|_| StatusCode::BAD_REQUEST)?,
        )
        .await
        .map_err(|error| source_refusal(&error))?;
    serde_json::from_value(result)
        .map(Json)
        .map_err(|_| StatusCode::BAD_GATEWAY)
}

/// Studio decided nothing when it gave no answer, so Git may ask again. Every other
/// failure is a refusal.
fn source_refusal(error: &anyhow::Error) -> StatusCode {
    if crate::source_checkout::transient(error) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::FORBIDDEN
    }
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
        pending.insert(
            id,
            Waiting {
                reply: send,
                taken: false,
            },
        );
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
    let response = tokio::time::timeout(CALLBACK_WAIT, receive).await;
    // Removing the entry also withdraws a callback no worker has taken: `next` skips it,
    // so a caller that sends it again cannot have it run twice.
    let abandoned = queue.pending.lock().await.remove(&id);
    let reply = match response {
        Ok(Ok(reply)) => reply,
        _ if abandoned.is_some_and(|waiting| !waiting.taken) => unreached_reply(),
        // A worker took it and did not answer in time: System may have acted.
        _ => return StatusCode::GATEWAY_TIMEOUT.into_response(),
    };
    (
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY),
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        reply.body,
    )
        .into_response()
}

async fn next(State(queue): State<Arc<Queue>>) -> axum::response::Response {
    // Several host workers poll at once. The wait for the queue counts toward the 20
    // seconds, so an idle poll ends before the host's 30 second request timeout.
    let next = async {
        let mut receive = queue.receive.lock().await;
        loop {
            let request = receive.recv().await?;
            // A callback whose caller stopped waiting was answered as not received.
            if let Some(waiting) = queue.pending.lock().await.get_mut(&request.id) {
                waiting.taken = true;
                return Some(request);
            }
        }
    };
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
        Some(waiting) => {
            if waiting.reply.send(reply).is_ok() {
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
    #[test]
    fn only_an_unanswered_source_check_may_be_asked_again() {
        let error = |status: u16| -> anyhow::Error {
            crate::client::CapabilityError {
                capability: "team.source.authorize_remote".into(),
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                message: String::new(),
                code: None,
                retryable: None,
            }
            .into()
        };
        for status in [502, 503, 504] {
            assert_eq!(super::source_refusal(&error(status)), 503, "{status}");
        }
        for status in [401, 403, 404, 500] {
            assert_eq!(super::source_refusal(&error(status)), 403, "{status}");
        }
        assert_eq!(super::source_refusal(&anyhow::anyhow!("no session")), 403);
    }

    use super::*;
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;

    #[test]
    fn source_authorization_requires_one_repository_identity() {
        let both = serde_json::json!({
            "path":"org/repo.git",
            "ourGitRemote":"https://git.example.test/org/repo.git",
            "credentialId":"0123456789abcdef0123456789abcdef"
        });
        assert!(serde_json::from_value::<SourceRemote>(both).is_err());
    }

    #[tokio::test]
    async fn source_access_refuses_browser_and_unbounded_repository_requests() {
        for (path, origin) in [
            ("org/repo.git", Some("https://preview.test")),
            ("org/../repo.git", None),
        ] {
            let mut request = axum::http::Request::post(SOURCE_AUTHORIZE)
                .header("content-type", "application/json");
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            let response = router()
                .oneshot(
                    request
                        .body(Body::from(serde_json::json!({"path":path}).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    /// While the lifecycle owner restarts, no worker polls. A callback nobody took is
    /// answered as not received, and it is withdrawn: the caller sends it again, so a
    /// worker that polls later must not also run the first copy.
    #[tokio::test(start_paused = true)]
    async fn a_callback_no_worker_took_is_not_received_and_never_runs_later() {
        let router = router();
        let callback = format!(
            "/internal/agent/conversations/{}/operations",
            Uuid::new_v4()
        );
        let post = || {
            axum::http::Request::post(&callback)
                .header("content-type", "application/json")
                .body(Body::from("{\"capability\":\"team.get\"}"))
                .unwrap()
        };
        let poll = || {
            axum::http::Request::get("/_relay/next")
                .body(Body::empty())
                .unwrap()
        };
        let response = router.clone().oneshot(post()).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), LIMIT).await.unwrap()).unwrap();
        assert!(system_service_lifecycle::wait::unreached_reply(
            503,
            Some(&body)
        ));
        let idle = router.clone().oneshot(poll()).await.unwrap();
        assert_eq!(idle.status(), StatusCode::NO_CONTENT);

        // A callback a worker took and never answered may have run: a bare 504.
        let pending = tokio::spawn(router.clone().oneshot(post()));
        let taken = router.clone().oneshot(poll()).await.unwrap();
        assert_eq!(taken.status(), StatusCode::OK);
        let response = pending.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    }

    /// Studio's body of up to `LIMIT` bytes is escaped again inside the reply envelope. On
    /// Foundry a 2.09 MB knowledge read became a 2.14 MB envelope; the guest refused it and
    /// its caller waited 40 seconds for a bare 504.
    #[tokio::test]
    async fn a_reply_whose_envelope_exceeds_the_body_limit_still_reaches_its_caller() {
        let router = router();
        let callback = format!(
            "/internal/agent/conversations/{}/operations",
            Uuid::new_v4()
        );
        let pending = tokio::spawn(
            router.clone().oneshot(
                axum::http::Request::post(&callback)
                    .header("content-type", "application/json")
                    .body(Body::from("{\"capability\":\"knowledge.read\"}"))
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
        let content = "\"quoted\"\n".repeat((LIMIT - 64) / 12);
        let body = serde_json::json!({ "content": content }).to_string();
        assert!(body.len() <= LIMIT);
        let envelope = serde_json::json!({ "status": 200, "body": body }).to_string();
        assert!(envelope.len() > LIMIT);
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::post(format!("/_relay/reply/{}", request.id))
                    .header("content-type", "application/json")
                    .body(Body::from(envelope))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let answered = pending.await.unwrap().unwrap();
        assert_eq!(answered.status(), StatusCode::OK);
        let received = to_bytes(answered.into_body(), LIMIT).await.unwrap();
        assert_eq!(received.len(), body.len());
    }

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
