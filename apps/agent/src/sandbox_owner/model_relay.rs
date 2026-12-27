//! Owner-side model transport; all provider credentials remain in the trusted broker.
use super::{drain::Drain, placement::Placement};
use crate::{
    model_broker::Config,
    model_relay::{INPUT_LIMIT, OUTPUT_LIMIT, Request},
};
use anyhow::{Result, ensure};
use std::{sync::Arc, time::Duration};

/// A hosted model call in progress at sandbox access. Dropping it ends the hold.
pub(super) type ModelCallHold = Box<dyn Send>;

/// Sandbox access as the model relay uses it: the service every response passes through.
#[async_trait::async_trait]
pub(super) trait ModelCalls: Send + Sync {
    /// Tells sandbox access that one hosted model call is in progress, so a stop of
    /// sandbox access waits for the call. See [`Placement::hold_model_call`].
    async fn hold(&self) -> Result<Option<ModelCallHold>>;
}

#[async_trait::async_trait]
impl ModelCalls for Arc<dyn Placement> {
    async fn hold(&self) -> Result<Option<ModelCallHold>> {
        self.hold_model_call().await
    }
}

/// Where one sandbox's model relay sends its requests, and what a stop waits for.
pub(super) struct Relay<'a> {
    /// The owner-local tunnel to the sandbox's guest relay.
    pub base: &'a str,
    pub broker: Arc<Config>,
    pub system_url: &'a str,
    pub identity: &'a system_identity::ServiceClient,
    pub binding: uuid::Uuid,
    pub generation: i64,
    /// Sandbox access, which carries every response and is told of each call in progress.
    pub access: &'a dyn ModelCalls,
    pub drain: &'a Drain,
    /// When the agent last called through the owner (`super::agent_activity`).
    pub activity: &'a std::sync::Arc<super::agent_activity::Activity>,
}

pub(super) async fn run(relay: Relay<'_>) {
    let (Ok(http), Ok(uploads)) = (client(1), client(0)) else {
        return;
    };
    // These connections share the sandbox's bounded OpenShell relay slots
    // with callbacks, transcript streams, and ordinary agent requests.
    let workers = (0..2).map(|_| worker(&relay, &http, &uploads));
    futures::future::join_all(workers).await;
}

/// A client for the guest relay that keeps at most `idle` connections for reuse.
///
/// Each connection is one tunnel stream. A stream stays open while the owner keeps its
/// token current (`openshell::stream_renewal`), but a sandbox access older than that
/// ends a stream when the token that opened it expires, up to 300 seconds later. A poll
/// that loses its connection polls again, so polls reuse one. A response upload that
/// loses its connection loses a model call that cannot be sent again, so uploads reuse
/// none (`idle` 0): each opens a new stream, with a token that has most of its lifetime
/// left (`ServiceClient::stream_token`).
fn client(idle: usize) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(idle)
        .build()
}

async fn worker(relay: &Relay<'_>, http: &reqwest::Client, uploads: &reqwest::Client) {
    // A stop of the owner waits for this worker while it has a call in hand (`drain`).
    let Some(_running) = relay.drain.worker() else {
        return;
    };
    let base = relay.base;
    let mut retry_seconds = 1u64;
    loop {
        let poll = async {
            let response = http
                .get(format!("{base}/_model/next"))
                .timeout(Duration::from_secs(25))
                .send()
                .await?;
            if response.status() == reqwest::StatusCode::NO_CONTENT {
                return Ok(None);
            }
            ensure!(response.status().is_success(), "model relay poll rejected");
            let body = crate::system_relay::read_body(response, 2 * INPUT_LIMIT + 4096).await?;
            Ok::<Option<Request>, anyhow::Error>(Some(serde_json::from_slice(&body)?))
        };
        // A request the poll already has is served: the sandbox handed it over.
        let request = tokio::select! {
            biased;
            request = poll => request,
            () = relay.drain.stopping() => return,
        };
        let request = match request {
            Ok(Some(request)) => request,
            Ok(None) => {
                retry_seconds = 1;
                continue;
            }
            Err(error) => {
                // One failed poll is expected every few minutes: sandbox access ends the
                // poll's tunnel stream when the stream's token expires.
                if retry_seconds == 1 {
                    tracing::debug!(%error, "model relay poll ended; polling again");
                } else {
                    tracing::warn!(%error, retry_seconds, "model relay poll unavailable");
                }
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(retry_seconds)) => {}
                    () = relay.drain.stopping() => return,
                }
                retry_seconds = (retry_seconds * 2).min(30);
                continue;
            }
        };
        retry_seconds = 1;
        let id = request.id;
        let call = relay.activity.call();
        let (held, result) = match authorize(
            http,
            relay.system_url,
            relay.identity,
            relay.binding,
            relay.generation,
            &request.permit,
        )
        .await
        {
            Ok(()) => forward_held(relay.access, http, uploads, base, &relay.broker, request).await,
            Err(error) => (None, Err(Failure::before_send(error))),
        };
        if let Err(failure) = result {
            fail(http, base, id, failure).await;
        }
        // The sandbox has the response or the failure: the call is no longer in progress.
        drop(held);
        drop(call);
    }
}

/// Forwards one authorized request while sandbox access is told the call is in
/// progress, so a stop of sandbox access waits for the response to reach the sandbox.
/// Returns the hold with the outcome: the caller keeps it until the sandbox has its
/// answer. When sandbox access is stopping or does not answer, the response could not
/// reach the sandbox, so nothing is sent to the broker.
async fn forward_held(
    access: &dyn ModelCalls,
    http: &reqwest::Client,
    uploads: &reqwest::Client,
    base: &str,
    broker: &Config,
    request: Request,
) -> (Option<ModelCallHold>, Result<(), Failure>) {
    match access.hold().await {
        Ok(held) => {
            let result = forward(http, uploads, base, broker, request).await;
            (held, result)
        }
        Err(error) => (None, Err(Failure::NotSent(error))),
    }
}

/// How a relayed model request failed. Only the owner knows whether the request reached
/// the broker, so it says so in the status the guest's model client reads.
#[derive(Debug)]
enum Failure {
    /// Nothing reached the broker, and Studio or the identity service did not answer the
    /// token or authorize step, or no connection to the broker was made. 503, the broker's
    /// own "Studio could not admit", so the caller may reserve a fresh call.
    NotSent(anyhow::Error),
    /// Studio refused the binding or permit, the binding is stale, the identity service
    /// rejected the client (a 4xx, such as a 401 for misconfigured client credentials),
    /// the TLS handshake with Studio or the identity service failed (an untrusted
    /// certificate), or the request is invalid. Nothing reached the broker and waiting
    /// will not change that: 403.
    Refused(anyhow::Error),
    /// The broker may have received the request, so its outcome is unknown: 502, the
    /// broker's own status for an unknown outcome. Never replayed.
    Uncertain(anyhow::Error),
}

impl Failure {
    /// Before forwarding, nothing reached the broker: a token or authorize step Studio or
    /// the identity service did not answer is not sent, and only a refusal is refused
    /// (see [`super::relay::authority_unanswered`]).
    fn before_send(error: anyhow::Error) -> Self {
        if super::relay::authority_unanswered(&error) {
            Self::NotSent(error)
        } else {
            Self::Refused(error)
        }
    }
}

/// A revoked or retired binding cannot open another model call. The broker independently
/// consumes the single-use permit and checks live budgets.
async fn authorize(
    http: &reqwest::Client,
    system_url: &str,
    identity: &system_identity::ServiceClient,
    binding: uuid::Uuid,
    generation: i64,
    permit: &str,
) -> Result<()> {
    let credential =
        super::relay::credential(http, system_url, identity, binding, generation).await?;
    let authorization = http
        .post(format!(
            "{}/internal/agent/model/authorize",
            system_url.trim_end_matches('/')
        ))
        .bearer_auth(&credential.access_token)
        .header("x-system-minion-binding", binding.to_string())
        .json(&serde_json::json!({ "permit": permit }))
        .timeout(Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?;
    let body = crate::system_relay::read_body(authorization, 4096).await?;
    ensure!(
        serde_json::from_slice::<serde_json::Value>(&body)?["authorized"] == true,
        "sandbox model authorization denied"
    );
    Ok(())
}

/// Answers the guest only if it still has this exact pending request.
async fn fail(http: &reqwest::Client, base: &str, id: uuid::Uuid, failure: Failure) {
    let (status, message, kind, error) = match failure {
        Failure::NotSent(error) => (
            503,
            "Model request not sent; service unavailable",
            None,
            error,
        ),
        Failure::Refused(error) => (403, "Model request refused for this sandbox", None, error),
        Failure::Uncertain(error) => (
            502,
            "Model request outcome unknown",
            Some(crate::model_broker::OUTCOME_UNKNOWN),
            error,
        ),
    };
    tracing::warn!(error = %format!("{error:#}"), status, "model relay request failed");
    let _ = http
        .post(format!("{base}/_model/reply/{id}"))
        .header("x-model-status", status.to_string())
        .header("content-type", "application/json")
        .body(serde_json::json!({ "error": { "message": message, "type": kind } }).to_string())
        .timeout(Duration::from_secs(5))
        .send()
        .await;
}

/// Probes in a row that may go unanswered before the owner stops waiting for the broker.
/// Each takes up to 3 seconds, one second apart.
const UNANSWERED_PROBES: u32 = 5;

/// Resolves when the guest no longer waits for request `id`: with the guest's own answer,
/// or after [`UNANSWERED_PROBES`] probes in a row got none. One unanswered probe says
/// nothing about the consumer: sandbox access ends the probe's tunnel stream when the
/// stream's token expires, and the next probe opens a new one.
async fn consumer_gone(http: &reqwest::Client, base: &str, id: uuid::Uuid) -> &'static str {
    let mut timer = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(1),
        Duration::from_secs(1),
    );
    let mut unanswered = 0;
    loop {
        timer.tick().await;
        let probe = http
            .get(format!("{base}/_model/pending/{id}"))
            .timeout(Duration::from_secs(3))
            .send()
            .await;
        match probe {
            Ok(response) if response.status() == reqwest::StatusCode::NO_CONTENT => unanswered = 0,
            Ok(_) => return "model consumer disconnected before headers",
            Err(_) => {
                unanswered += 1;
                if unanswered >= UNANSWERED_PROBES {
                    return "sandbox did not answer while the model broker was called";
                }
            }
        }
    }
}

async fn forward(
    http: &reqwest::Client,
    uploads: &reqwest::Client,
    base: &str,
    broker: &Config,
    request: Request,
) -> Result<(), Failure> {
    let invalid = if !crate::model_relay::allowed_path(&request.path) {
        Some("unsupported model route")
    } else if request.body.len() > INPUT_LIMIT {
        Some("model request too large")
    } else if !(32..=256).contains(&request.permit.len())
        || !request.permit.bytes().all(|b| b.is_ascii_graphic())
    {
        Some("invalid model permit")
    } else {
        None
    };
    if let Some(reason) = invalid {
        return Err(Failure::Refused(anyhow::anyhow!(reason)));
    }
    let id = request.id;
    let endpoint = request.path == crate::model_relay::ENDPOINT_RESPONSES;
    let path = if endpoint {
        "/openai/v1/responses"
    } else {
        &request.path
    };
    let mut upstream = broker
        .client
        .post(format!("{}{path}", broker.url))
        .bearer_auth(request.permit)
        .header(
            "x-model-service-authorization",
            format!("Bearer {}", broker.service),
        )
        .header("content-type", "application/json")
        .body(request.body)
        .timeout(Duration::from_secs(30 * 60));
    if endpoint {
        upstream = upstream.header(crate::model_relay::ENDPOINT_CAPABLE, "1");
    }
    let upstream = upstream.send();
    // Only a connection never made proves the broker did not receive the request.
    let response = tokio::select! {
        response = upstream => response.map_err(|error| if error.is_connect() {
            Failure::NotSent(error.into())
        } else {
            Failure::Uncertain(error.into())
        })?,
        reason = consumer_gone(http, base, id) => return Err(Failure::Uncertain(anyhow::anyhow!(reason))),
    };
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .filter(|v| matches!(*v, "text/event-stream" | "application/json"))
        .map(str::to_owned)
        .ok_or_else(|| Failure::Uncertain(anyhow::anyhow!("unsupported model response")))?;
    // The broker's side of the relayed body: the bytes it gave and the error that ended
    // it, if any. An upload that fails with no error here was ended on the sandbox side.
    let started = std::time::Instant::now();
    let relayed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let broker_error = Arc::new(std::sync::Mutex::new(None::<String>));
    let ended = {
        let slot = broker_error.clone();
        move |error: String| {
            slot.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get_or_insert(error);
        }
    };
    use futures::TryStreamExt;
    let stream = response
        .bytes_stream()
        .map_err({
            let ended = ended.clone();
            move |error| {
                ended(format!("the model broker ended the response body: {error}"));
                std::io::Error::other(error)
            }
        })
        .and_then({
            let relayed = relayed.clone();
            move |bytes| {
                let total = relayed.load(std::sync::atomic::Ordering::Relaxed);
                let valid = bytes.len() <= OUTPUT_LIMIT.saturating_sub(total);
                relayed.store(
                    total.saturating_add(bytes.len()),
                    std::sync::atomic::Ordering::Relaxed,
                );
                if !valid {
                    ended("the model response is larger than the relay limit".to_owned());
                }
                futures::future::ready(if valid {
                    Ok(bytes)
                } else {
                    Err(std::io::Error::other("model response too large"))
                })
            }
        });
    let upload = uploads
        .post(format!("{base}/_model/reply/{id}"))
        .header("x-model-status", status.to_string())
        .header("content-type", content_type)
        .body(reqwest::Body::wrap_stream(stream))
        .timeout(Duration::from_secs(30 * 60))
        .send()
        .await;
    let broker_error = broker_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    // Which hop ended a response that was under way, after how long and how many bytes.
    // The guest's model client only sees a body that broke off.
    let cause = match (upload, broker_error) {
        (Ok(response), None) if response.status().is_success() => return Ok(()),
        (_, Some(broker)) => broker,
        (Ok(response), None) => format!(
            "the guest relay answered {}: its model consumer stopped reading",
            response.status().as_u16()
        ),
        (Err(error), None) => format!(
            "the connection to the guest relay through the sandbox tunnel ended: {:#}",
            anyhow::Error::from(error)
        ),
    };
    Err(Failure::Uncertain(anyhow::anyhow!(
        "model response interrupted after {} ms and {} bytes: {cause}",
        started.elapsed().as_millis(),
        relayed.load(std::sync::atomic::Ordering::Relaxed),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    #[tokio::test]
    async fn owner_supplies_service_credential_and_preserves_stream_without_replay() {
        let upstream = MockServer::start().await;
        let guest = MockServer::start().await;
        let id = uuid::Uuid::new_v4();
        let service = "a".repeat(64);
        let permit = "p".repeat(64);
        Mock::given(method("POST"))
            .and(path("/openai/v1/responses"))
            .and(header("authorization", format!("Bearer {permit}")))
            .and(header(
                "x-model-service-authorization",
                format!("Bearer {service}"),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "data: first\n\ndata: [DONE]\n\n",
                "text/event-stream; charset=utf-8",
            ))
            .expect(1)
            .mount(&upstream)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/_model/reply/{id}")))
            .and(header("x-model-status", "200"))
            .and(header("content-type", "text/event-stream"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&guest)
            .await;
        let config = Config::plain(upstream.uri(), service);
        let request = Request {
            id,
            path: "/openai/v1/responses".into(),
            permit,
            body: "{}".into(),
        };
        forward(
            &reqwest::Client::new(),
            &reqwest::Client::new(),
            &guest.uri(),
            &config,
            request,
        )
        .await
        .unwrap();
        let replies = guest.received_requests().await.unwrap();
        assert_eq!(replies[0].body, b"data: first\n\ndata: [DONE]\n\n");
        assert!(!replies[0].headers.contains_key("authorization"));
        assert!(
            !replies[0]
                .headers
                .contains_key("x-model-service-authorization")
        );
        let hostile = Request {
            id,
            path: "https://elsewhere.example/openai/v1/responses".into(),
            permit: "p".repeat(64),
            body: "{}".into(),
        };
        assert!(
            forward(
                &reqwest::Client::new(),
                &reqwest::Client::new(),
                &guest.uri(),
                &config,
                hostile
            )
            .await
            .is_err()
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    }
    /// The broker learns that a relayed Responses call is for a compatible endpoint, and no
    /// other call claims it.
    #[tokio::test]
    async fn the_owner_marks_only_a_compatible_endpoints_responses_call() {
        let upstream = MockServer::start().await;
        let guest = MockServer::start().await;
        for server in [&upstream, &guest] {
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_raw("data: x\n\n", "text/event-stream"),
                )
                .mount(server)
                .await;
        }
        let config = Config::plain(upstream.uri(), "a".repeat(64));
        let client = reqwest::Client::new();
        for path in [
            crate::model_relay::ENDPOINT_RESPONSES,
            "/openai/v1/responses",
        ] {
            let request = Request {
                id: uuid::Uuid::new_v4(),
                path: path.into(),
                permit: "p".repeat(64),
                body: "{}".into(),
            };
            forward(&client, &client, &guest.uri(), &config, request)
                .await
                .unwrap();
        }
        let sent = upstream.received_requests().await.unwrap();
        let marks = sent.iter().map(|call| {
            assert_eq!(call.url.path(), "/openai/v1/responses");
            assert_eq!(call.url.query(), None);
            call.headers
                .contains_key(crate::model_relay::ENDPOINT_CAPABLE)
        });
        assert_eq!(marks.collect::<Vec<_>>(), [true, false]);
    }

    #[tokio::test]
    async fn disconnect_before_headers_cancels_the_upstream_request() {
        let upstream = MockServer::start().await;
        let guest = MockServer::start().await;
        let id = uuid::Uuid::new_v4();
        Mock::given(method("POST"))
            .and(path("/openai/v1/responses"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
            .mount(&upstream)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/_model/pending/{id}")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&guest)
            .await;
        let config = Config::plain(upstream.uri(), "a".repeat(64));
        let request = Request {
            id,
            path: "/openai/v1/responses".into(),
            permit: "p".repeat(64),
            body: "{}".into(),
        };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            forward(
                &reqwest::Client::new(),
                &reqwest::Client::new(),
                &guest.uri(),
                &config,
                request,
            ),
        )
        .await;
        assert!(
            result
                .expect("upstream must not retain a disconnected call")
                .is_err()
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    }

    /// Live proof, run by hand: a Delivery model on an OpenAI-compatible endpoint, the
    /// `openai.chat` route, sent as a sandbox sends it. The model client posts to the guest's
    /// system relay (the router the sandbox serves), the owner's [`forward`] carries the
    /// relayed call to a running model broker, and the broker's lease names the endpoint.
    /// Needs `RELAY_PROOF_BROKER` (the broker's URL) and `RELAY_PROOF_SERVICE` (its ingress
    /// token); prints what the model client received.
    #[tokio::test]
    #[ignore = "live: needs a running model broker and a real model endpoint"]
    async fn live_compatible_endpoint_chat_call_through_the_sandbox_relay() {
        use adam::model::model_auth::transport::ModelAuth;
        use adam::model::{
            LanguageModel, ModelRequest, ModelStreamPart, providers::OpenAiChatModel,
        };
        use adam_protocol::ModelMessage;
        use futures::StreamExt;
        let broker = std::env::var("RELAY_PROOF_BROKER").expect("RELAY_PROOF_BROKER");
        let service = std::env::var("RELAY_PROOF_SERVICE").expect("RELAY_PROOF_SERVICE");
        let model_id =
            std::env::var("RELAY_PROOF_MODEL").unwrap_or_else(|_| "particle-ai/particle-1".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let guest = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, crate::system_relay::router())
                .await
                .unwrap()
        });
        // As the hosted transport builds an `openai.chat` call (`reserve_and_send_with`).
        let model = OpenAiChatModel::new(&model_id, ModelAuth::ApiKey("p".repeat(64)))
            .with_provider("openai.chat", "openai")
            .with_base_url(format!("{guest}/openai/v1"));
        let consumer = tokio::spawn(async move {
            let request = ModelRequest {
                messages: vec![ModelMessage::user_text(
                    "Reply with exactly these three words: relay carries chat",
                )],
                max_output_tokens: Some(512),
                ..ModelRequest::default()
            };
            let mut text = String::new();
            match model.stream(request).await {
                Ok(mut stream) => {
                    while let Some(part) = stream.next().await {
                        match part {
                            Ok(ModelStreamPart::TextDelta { delta, .. }) => text.push_str(&delta),
                            Ok(_) => {}
                            Err(error) => return Err(format!("stream failed: {error}")),
                        }
                    }
                    Ok(text)
                }
                Err(error) => Err(format!(
                    "call failed with status {:?}: {error}",
                    error.status_code()
                )),
            }
        });
        // The owner's side: take the relayed call from the guest and forward it.
        let owner = reqwest::Client::new();
        let next = owner
            .get(format!("{guest}/_model/next"))
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .unwrap();
        let relayed = if next.status() == reqwest::StatusCode::OK {
            let request: Request = next.json().await.unwrap();
            println!("relay-proof: guest relayed {} to the owner", request.path);
            forward(
                &owner,
                &reqwest::Client::new(),
                &guest,
                &Config::plain(broker, service),
                request,
            )
            .await
            .map_err(|_| "the owner could not forward the call")
            .unwrap();
            true
        } else {
            println!("relay-proof: nothing reached the owner ({})", next.status());
            false
        };
        let received = consumer.await.unwrap();
        println!("relay-proof: model client received {received:?}");
        assert!(
            relayed,
            "the guest relay did not pass the call to the owner"
        );
        let text = received.expect("the model answered through the relay");
        assert!(
            text.to_lowercase().contains("relay carries chat"),
            "unexpected answer {text:?}"
        );
    }

    /// A real guest model relay with one consumer request pending on it. The consumer
    /// task resolves to the status and error type the guest's model client receives.
    struct Guest {
        url: String,
        serve: tokio::task::JoinHandle<()>,
        consumer: tokio::task::JoinHandle<(u16, serde_json::Value)>,
    }
    async fn guest_with_pending_request() -> Guest {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let serve = tokio::spawn(async move {
            axum::serve(listener, crate::model_relay::router())
                .await
                .unwrap()
        });
        let consumer = tokio::spawn({
            let url = url.clone();
            async move {
                let response = reqwest::Client::new()
                    .post(format!("{url}/openai/v1/responses"))
                    .bearer_auth("p".repeat(64))
                    .json(&serde_json::json!({}))
                    .send()
                    .await
                    .unwrap();
                let status = response.status().as_u16();
                let body: serde_json::Value = response.json().await.unwrap();
                (status, body["error"]["type"].clone())
            }
        });
        Guest {
            url,
            serve,
            consumer,
        }
    }
    fn closed_port() -> String {
        format!("http://{}", crate::model_broker::stream_fixture::REFUSED)
    }

    /// Before forwarding, Studio or the identity service not answering (no connection, a
    /// proxy's 502-504, Studio's or the identity service's own 500) is a 503 the guest may
    /// wait out. A revoked or stale binding, or an identity service that rejects the
    /// client with a 4xx, is a 403 that fails at once. None of these reach the broker.
    #[tokio::test]
    async fn studio_down_before_forwarding_is_not_sent_and_a_refused_binding_is_final() {
        let binding = uuid::Uuid::new_v4();
        let restarting = MockServer::start().await;
        let failing = MockServer::start().await;
        let revoked = MockServer::start().await;
        let stale = MockServer::start().await;
        const TOKEN: &str = "/internal/agent-principals/token";
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(ResponseTemplate::new(503))
            .mount(&restarting)
            .await;
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(ResponseTemplate::new(500))
            .mount(&failing)
            .await;
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(ResponseTemplate::new(403))
            .mount(&revoked)
            .await;
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "accessToken": "synthetic-binding-token",
                "expiresAt": 4_000_000_000u64,
                "principal": system_identity::Principal::new("synthetic-issuer", "synthetic").unwrap(),
                "bindingId": binding,
                "generation": 2,
            })))
            .mount(&stale)
            .await;
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let issuers = tempfile::tempdir().unwrap();
        let identity_down =
            system_identity::test_util::configuration(issuers.path(), &closed_port(), "down");
        let identity_answering = |status: u16, subject: &str| {
            let issuers = issuers.path().to_owned();
            let subject = subject.to_owned();
            async move {
                let server = MockServer::start().await;
                Mock::given(wiremock::matchers::any())
                    .respond_with(ResponseTemplate::new(status))
                    .mount(&server)
                    .await;
                let path =
                    system_identity::test_util::configuration(&issuers, &server.uri(), &subject);
                (server, path)
            }
        };
        let (_rejecting, identity_rejecting) = identity_answering(401, "rejected").await;
        let (_failing_identity, identity_failing) = identity_answering(500, "failing").await;
        // The identity rows use a Studio that refuses connections, so only the identity
        // service's answer can turn them into a 403.
        for (studio, identity, expected, case) in [
            (
                closed_port(),
                &identity.path,
                503,
                "Studio refuses the connection",
            ),
            (
                restarting.uri(),
                &identity.path,
                503,
                "Studio's proxy answers 503",
            ),
            (failing.uri(), &identity.path, 503, "Studio answers 500"),
            (revoked.uri(), &identity.path, 403, "the binding is revoked"),
            (stale.uri(), &identity.path, 403, "the binding is stale"),
            (
                closed_port(),
                &identity_down,
                503,
                "the identity service is down",
            ),
            (
                closed_port(),
                &identity_failing,
                503,
                "the identity service answers 500",
            ),
            (
                closed_port(),
                &identity_rejecting,
                403,
                "the identity service answers 401",
            ),
        ] {
            let broker = MockServer::start().await;
            let config = Config::plain(broker.uri(), "a".repeat(64));
            let identity = system_identity::ServiceClient::load(identity).unwrap();
            let guest = guest_with_pending_request().await;
            let owner = tokio::spawn({
                let url = guest.url.clone();
                async move {
                    let http = reqwest::Client::new();
                    let relay = Relay {
                        base: &url,
                        broker: Arc::new(config),
                        system_url: &studio,
                        identity: &identity,
                        binding,
                        generation: 1,
                        access: &Access::default(),
                        drain: &Drain::default(),
                        activity: &super::super::agent_activity::Activity::new(),
                    };
                    worker(&relay, &http, &http).await;
                }
            });
            let (status, _) = tokio::time::timeout(Duration::from_secs(10), guest.consumer)
                .await
                .expect("the guest was answered at once")
                .unwrap();
            owner.abort();
            guest.serve.abort();
            assert_eq!(status, expected, "{case}");
            assert!(broker.received_requests().await.unwrap().is_empty());
        }
    }

    /// The authorize step's own faults, as `authorize` sees them: a reply Studio never
    /// gave (a 500, its 10-second timeout) is not sent, so the guest waits it out; a
    /// refusal or a denied permit is final.
    #[tokio::test]
    async fn an_unanswered_authorize_is_not_sent_and_a_denied_one_is_refused() {
        let studio = MockServer::start().await;
        for (status, route) in [(500, "/failing"), (403, "/refusing")] {
            Mock::given(path(route))
                .respond_with(ResponseTemplate::new(status))
                .mount(&studio)
                .await;
        }
        Mock::given(path("/late"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&studio)
            .await;
        let http = reqwest::Client::new();
        let call = |route: &'static str| {
            // Only the late reply times out; the others answer at once, however loaded.
            let timeout = if route == "/late" {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(10)
            };
            let request = http
                .post(format!("{}{route}", studio.uri()))
                .timeout(timeout);
            async move {
                anyhow::Result::<()>::Err(match request.send().await {
                    Ok(response) => response.error_for_status().unwrap_err().into(),
                    Err(error) => error.into(),
                })
            }
        };
        for (route, not_sent) in [("/failing", true), ("/late", true), ("/refusing", false)] {
            let failure = Failure::before_send(call(route).await.unwrap_err());
            assert_eq!(
                matches!(failure, Failure::NotSent(_)),
                not_sent,
                "{route}: {failure:?}"
            );
        }
        let denied = Failure::before_send(anyhow::anyhow!("sandbox model authorization denied"));
        assert!(matches!(denied, Failure::Refused(_)), "{denied:?}");
        // A complete reply the owner cannot read was answered: waiting will not change it.
        let unreadable = Failure::before_send(
            serde_json::from_slice::<serde_json::Value>(b"<html>maintenance</html>")
                .unwrap_err()
                .into(),
        );
        assert!(matches!(unreadable, Failure::Refused(_)), "{unreadable:?}");
    }

    /// A request the broker received but never answered has an unknown outcome: 502, and
    /// it is not sent again. A broker connection never made sent nothing: 503.
    #[tokio::test]
    async fn a_request_the_broker_received_is_uncertain_and_one_never_connected_is_not_sent() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent = format!("http://{}", listener.local_addr().unwrap());
        let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // Reads the request, then drops the connection without a response.
        let broker = tokio::spawn({
            let received = received.clone();
            async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    received.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = socket.read(&mut [0u8; 4096]).await;
                }
            }
        });
        for (url, expected) in [
            (
                silent,
                (502, serde_json::json!(crate::model_broker::OUTCOME_UNKNOWN)),
            ),
            (closed_port(), (503, serde_json::Value::Null)),
        ] {
            let guest = guest_with_pending_request().await;
            let http = reqwest::Client::new();
            let request: Request = http
                .get(format!("{}/_model/next", guest.url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let id = request.id;
            let config = Config::plain(url, "a".repeat(64));
            let failure = forward(&http, &http, &guest.url, &config, request)
                .await
                .unwrap_err();
            fail(&http, &guest.url, id, failure).await;
            assert_eq!(guest.consumer.await.unwrap(), expected);
            guest.serve.abort();
        }
        assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 1);
        broker.abort();
    }

    /// A guest relay that counts its connections. It answers every request 204 on a
    /// kept-alive connection, except that the first `silent` probes of a pending request
    /// get their connection closed with no answer, as when sandbox access ends the
    /// probe's tunnel stream, and an upload is cut off after its first bytes while
    /// `cuts_uploads` is set.
    struct CountingGuest {
        url: String,
        connections: Arc<std::sync::atomic::AtomicUsize>,
        serve: tokio::task::JoinHandle<()>,
    }
    async fn counting_guest(silent: usize, cuts_uploads: bool) -> CountingGuest {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let probes = Arc::new(AtomicUsize::new(0));
        let serve = tokio::spawn({
            let connections = connections.clone();
            async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    connections.fetch_add(1, Ordering::SeqCst);
                    let probes = probes.clone();
                    tokio::spawn(async move {
                        let mut seen = Vec::new();
                        let mut buffer = [0u8; 4096];
                        loop {
                            let Ok(read @ 1..) = socket.read(&mut buffer).await else {
                                return;
                            };
                            seen.extend_from_slice(&buffer[..read]);
                            let text = String::from_utf8_lossy(&seen).into_owned();
                            let Some(head) = text.find("\r\n\r\n") else {
                                continue;
                            };
                            let upload = text.starts_with("POST");
                            if upload && cuts_uploads && text.len() > head + 4 {
                                return;
                            }
                            if upload && !text.ends_with("0\r\n\r\n") {
                                continue;
                            }
                            if text.starts_with("GET /_model/pending")
                                && probes.fetch_add(1, Ordering::SeqCst) < silent
                            {
                                return;
                            }
                            let answer = "HTTP/1.1 204 No Content\r\n\r\n";
                            if socket.write_all(answer.as_bytes()).await.is_err() {
                                return;
                            }
                            seen.clear();
                        }
                    });
                }
            }
        });
        CountingGuest {
            url,
            connections,
            serve,
        }
    }
    /// Sandbox access as the relay sees it: it gives a hold for each call, or refuses
    /// as a stopping service does. `open` counts the holds not yet dropped.
    #[derive(Default)]
    struct Access {
        stopping: bool,
        taken: Arc<std::sync::atomic::AtomicUsize>,
        open: Arc<std::sync::atomic::AtomicUsize>,
    }
    struct Open(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for Open {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    #[async_trait::async_trait]
    impl ModelCalls for Access {
        async fn hold(&self) -> Result<Option<ModelCallHold>> {
            use std::sync::atomic::Ordering;
            ensure!(!self.stopping, "OpenShell access is stopping");
            self.taken.fetch_add(1, Ordering::SeqCst);
            self.open.fetch_add(1, Ordering::SeqCst);
            Ok(Some(Box::new(Open(self.open.clone()))))
        }
    }

    /// A stop of sandbox access waits for the calls it was told of. The owner tells it
    /// before the broker has the request, and keeps telling it until the caller lets go.
    #[tokio::test]
    async fn sandbox_access_is_told_of_a_call_from_before_the_broker_has_it() {
        use std::sync::atomic::Ordering;
        let broker = answering_broker(Duration::from_millis(400)).await;
        let guest = counting_guest(0, false).await;
        let config = Config::plain(broker.uri(), "a".repeat(64));
        let (http, uploads) = (client(1).unwrap(), client(0).unwrap());
        let access = Access::default();
        let open = access.open.clone();
        // While the broker is working on the call, the hold is open.
        let observed = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            open.load(Ordering::SeqCst)
        });
        let (held, result) = forward_held(
            &access,
            &http,
            &uploads,
            &guest.url,
            &config,
            relayed(uuid::Uuid::new_v4()),
        )
        .await;
        result.expect("the response was relayed");
        assert_eq!(observed.await.unwrap(), 1, "held while the broker worked");
        assert_eq!(access.taken.load(Ordering::SeqCst), 1);
        assert_eq!(access.open.load(Ordering::SeqCst), 1, "held until dropped");
        drop(held);
        assert_eq!(access.open.load(Ordering::SeqCst), 0);
        guest.serve.abort();
    }

    /// A stopping sandbox access could not carry the response, and the call could not
    /// be sent again. So the broker gets nothing, and the sandbox reads "not sent"
    /// (503), which its agent waits out.
    #[tokio::test]
    async fn a_call_is_not_sent_while_sandbox_access_is_stopping() {
        let broker = answering_broker(Duration::ZERO).await;
        let guest = guest_with_pending_request().await;
        let config = Config::plain(broker.uri(), "a".repeat(64));
        let http = reqwest::Client::new();
        let polled = http
            .get(format!("{}/_model/next", guest.url))
            .send()
            .await
            .unwrap();
        let request: Request = polled.json().await.unwrap();
        let id = request.id;
        let access = Access {
            stopping: true,
            ..Access::default()
        };
        let (held, result) =
            forward_held(&access, &http, &http, &guest.url, &config, request).await;
        assert!(held.is_none());
        let failure = result.expect_err("a stopping sandbox access gives no hold");
        assert!(matches!(failure, Failure::NotSent(_)), "{failure:?}");
        fail(&http, &guest.url, id, failure).await;
        let (status, _) = guest.consumer.await.unwrap();
        assert_eq!(status, 503);
        assert!(broker.received_requests().await.unwrap().is_empty());
        guest.serve.abort();
    }

    /// A stop of the owner: a worker waiting for a request leaves at once, and a worker
    /// that has a request carries it to its answer first. No new request is taken.
    #[tokio::test]
    async fn a_stop_waits_for_the_request_in_hand_and_takes_no_new_one() {
        let binding = uuid::Uuid::new_v4();
        // Studio takes two seconds to refuse the binding: the worker has the request
        // in hand all that time.
        let studio = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/internal/agent-principals/token"))
            .respond_with(ResponseTemplate::new(403).set_delay(Duration::from_secs(2)))
            .mount(&studio)
            .await;
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let client = system_identity::ServiceClient::load(&identity.path).unwrap();
        let broker = MockServer::start().await;
        let guest = guest_with_pending_request().await;
        let drain = Drain::default();
        let workers = tokio::spawn({
            let (url, studio, drain) = (guest.url.clone(), studio.uri(), drain.clone());
            let config = Arc::new(Config::plain(broker.uri(), "a".repeat(64)));
            async move {
                run(Relay {
                    base: &url,
                    broker: config,
                    system_url: &studio,
                    identity: &client,
                    binding,
                    generation: 1,
                    access: &Access::default(),
                    drain: &drain,
                    activity: &super::super::agent_activity::Activity::new(),
                })
                .await;
            }
        });
        // One worker takes the pending request; the other keeps polling.
        tokio::time::timeout(Duration::from_secs(5), async {
            while studio.received_requests().await.unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a worker took the request");
        let started = std::time::Instant::now();
        let unfinished = drain.finish(Duration::from_secs(20)).await;
        assert_eq!(
            unfinished.model_calls, 0,
            "the request in hand was carried to its answer"
        );
        assert!(
            started.elapsed() > Duration::from_secs(1),
            "the stop did not wait for the request in hand"
        );
        let (status, _) = tokio::time::timeout(Duration::from_millis(500), guest.consumer)
            .await
            .expect("the sandbox had its answer when the stop ended")
            .unwrap();
        assert_eq!(status, 403);
        tokio::time::timeout(Duration::from_secs(1), workers)
            .await
            .expect("both workers ended")
            .unwrap();
        // A request the sandbox queues now stays there for the next owner process.
        let late = reqwest::Client::new()
            .post(format!("{}/openai/v1/responses", guest.url))
            .bearer_auth("p".repeat(64))
            .json(&serde_json::json!({}))
            .timeout(Duration::from_millis(500))
            .send()
            .await;
        assert!(late.is_err_and(|error| error.is_timeout()));
        guest.serve.abort();
    }

    fn relayed(id: uuid::Uuid) -> Request {
        Request {
            id,
            path: "/openai/v1/responses".into(),
            permit: "p".repeat(64),
            body: "{}".into(),
        }
    }
    async fn answering_broker(delay: Duration) -> MockServer {
        let broker = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/openai/v1/responses"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(delay)
                    .set_body_raw("data: [DONE]\n\n", "text/event-stream"),
            )
            .mount(&broker)
            .await;
        broker
    }

    /// An older sandbox access ends a tunnel stream when the token that opened it
    /// expires. A response upload must not ride a connection the polls opened minutes
    /// ago: each upload opens its own, while polls keep reusing one.
    #[tokio::test]
    async fn each_response_upload_opens_its_own_connection() {
        use std::sync::atomic::Ordering;
        let broker = answering_broker(Duration::ZERO).await;
        let guest = counting_guest(0, false).await;
        let config = Config::plain(broker.uri(), "a".repeat(64));
        let (http, uploads) = (client(1).unwrap(), client(0).unwrap());
        for _ in 0..2 {
            let polled = http
                .get(format!("{}/_model/next", guest.url))
                .send()
                .await
                .unwrap();
            assert_eq!(polled.status(), 204);
        }
        assert_eq!(guest.connections.load(Ordering::SeqCst), 1, "polls share");
        for uploaded in 1..=2 {
            forward(
                &http,
                &uploads,
                &guest.url,
                &config,
                relayed(uuid::Uuid::new_v4()),
            )
            .await
            .unwrap();
            assert_eq!(guest.connections.load(Ordering::SeqCst), 1 + uploaded);
        }
        guest.serve.abort();
    }

    /// A probe that gets no answer says nothing about the consumer, so the call the
    /// broker is working on is kept. Only the guest's own answer, or no answer at all
    /// for several probes in a row, stops it.
    #[tokio::test]
    async fn an_unanswered_probe_does_not_stop_the_call() {
        let broker = answering_broker(Duration::from_millis(2500)).await;
        let guest = counting_guest(2, false).await;
        let config = Config::plain(broker.uri(), "a".repeat(64));
        let (http, uploads) = (client(1).unwrap(), client(0).unwrap());
        forward(
            &http,
            &uploads,
            &guest.url,
            &config,
            relayed(uuid::Uuid::new_v4()),
        )
        .await
        .expect("the response was relayed after two unanswered probes");
        assert_eq!(broker.received_requests().await.unwrap().len(), 1);
        guest.serve.abort();
    }

    /// The failure of a response that was under way names the hop that ended it.
    #[tokio::test]
    async fn an_interrupted_response_names_the_hop_that_ended_it() {
        use crate::model_broker::stream_fixture::{Ending, broker};
        let (http, uploads) = (client(1).unwrap(), client(0).unwrap());
        let (dropping, _) = broker(Ending::Drops).await;
        let whole = answering_broker(Duration::ZERO).await;
        for (broker, cuts_uploads, hop) in [
            (dropping, false, "the model broker ended the response body"),
            (whole.uri(), true, "through the sandbox tunnel ended"),
        ] {
            let guest = counting_guest(0, cuts_uploads).await;
            let config = Config::plain(broker, "a".repeat(64));
            let failure = forward(
                &http,
                &uploads,
                &guest.url,
                &config,
                relayed(uuid::Uuid::new_v4()),
            )
            .await
            .unwrap_err();
            let Failure::Uncertain(error) = failure else {
                panic!("an interrupted response has an unknown outcome: {failure:?}");
            };
            let message = format!("{error:#}");
            assert!(
                message.starts_with("model response interrupted after ") && message.contains(hop),
                "{message}"
            );
            guest.serve.abort();
        }
    }

    /// After the broker's response headers the relayed call is under way. A body that
    /// breaks off between the broker and the owner reaches the guest's model client as an
    /// interrupted stream, which is final, so the call is sent exactly once. A failure the
    /// provider reported itself crosses the relay unchanged and keeps its classification.
    #[tokio::test]
    async fn a_relayed_call_interrupted_after_headers_is_not_sent_again() {
        use crate::model_broker::stream_fixture::{Ending, assert_sent, broker};
        for ending in [Ending::Drops, Ending::ProviderError] {
            let (url, received) = broker(ending).await;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let guest = format!("http://{}", listener.local_addr().unwrap());
            let serve = tokio::spawn(async move {
                axum::serve(listener, crate::model_relay::router())
                    .await
                    .unwrap()
            });
            // The owner's worker after authorization: forward each request, answer failures.
            let owner = tokio::spawn({
                let guest = guest.clone();
                async move {
                    let http = reqwest::Client::new();
                    let config = Config::plain(url, "a".repeat(64));
                    loop {
                        let next = http
                            .get(format!("{guest}/_model/next"))
                            .send()
                            .await
                            .unwrap();
                        if next.status() == reqwest::StatusCode::NO_CONTENT {
                            continue;
                        }
                        let request: Request = next.json().await.unwrap();
                        let id = request.id;
                        if let Err(failure) = forward(&http, &http, &guest, &config, request).await
                        {
                            fail(&http, &guest, id, failure).await;
                        }
                    }
                }
            });
            assert_sent(&guest, &received, ending).await;
            owner.abort();
            serve.abort();
        }
    }
}
