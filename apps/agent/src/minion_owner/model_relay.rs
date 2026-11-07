//! Owner-side model transport; all provider credentials remain in the trusted broker.
use crate::{
    model_broker::Config,
    model_relay::{INPUT_LIMIT, OUTPUT_LIMIT, Request},
};
use anyhow::{Context, Result, ensure};
use std::{sync::Arc, time::Duration};

pub(super) async fn run(
    base: &str,
    broker: Arc<Config>,
    system_url: &str,
    identity: &system_identity::ServiceClient,
    binding: uuid::Uuid,
    generation: i64,
) {
    let Ok(http) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(1)
        .build()
    else {
        return;
    };
    // These connections share the sandbox's bounded OpenShell relay slots
    // with callbacks, transcript streams, and ordinary agent requests.
    let workers = (0..2).map(|_| {
        worker(
            base, &broker, system_url, identity, binding, generation, &http,
        )
    });
    futures::future::join_all(workers).await;
}

async fn worker(
    base: &str,
    broker: &Config,
    system_url: &str,
    identity: &system_identity::ServiceClient,
    binding: uuid::Uuid,
    generation: i64,
    http: &reqwest::Client,
) {
    let mut retry_seconds = 1u64;
    loop {
        let request = async {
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
        }
        .await;
        let request = match request {
            Ok(Some(request)) => request,
            Ok(None) => {
                retry_seconds = 1;
                continue;
            }
            Err(error) => {
                tracing::warn!(%error, retry_seconds, "model relay poll unavailable");
                tokio::time::sleep(Duration::from_secs(retry_seconds)).await;
                retry_seconds = (retry_seconds * 2).min(30);
                continue;
            }
        };
        retry_seconds = 1;
        let id = request.id;
        let result = match authorize(
            http,
            system_url,
            identity,
            binding,
            generation,
            &request.permit,
        )
        .await
        {
            Ok(()) => forward(http, base, broker, request).await,
            Err(error) => Err(Failure::before_send(error)),
        };
        if let Err(failure) = result {
            fail(http, base, id, failure).await;
        }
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

async fn forward(
    http: &reqwest::Client,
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
    let upstream = broker
        .client
        .post(format!("{}{}", broker.url, request.path))
        .bearer_auth(request.permit)
        .header(
            "x-model-service-authorization",
            format!("Bearer {}", broker.service),
        )
        .header("content-type", "application/json")
        .body(request.body)
        .timeout(Duration::from_secs(30 * 60))
        .send();
    let cancelled = async {
        let mut timer = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_secs(1),
        );
        loop {
            timer.tick().await;
            let active = http
                .get(format!("{base}/_model/pending/{id}"))
                .timeout(Duration::from_secs(3))
                .send()
                .await;
            if !active.is_ok_and(|response| response.status() == reqwest::StatusCode::NO_CONTENT) {
                break;
            }
        }
    };
    // Only a connection never made proves the broker did not receive the request.
    let response = tokio::select! {
        response = upstream => response.map_err(|error| if error.is_connect() {
            Failure::NotSent(error.into())
        } else {
            Failure::Uncertain(error.into())
        })?,
        () = cancelled => return Err(Failure::Uncertain(anyhow::anyhow!(
            "model consumer disconnected before headers"
        ))),
    };
    async {
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .context("model response content type")?;
        ensure!(
            matches!(content_type, "text/event-stream" | "application/json"),
            "unsupported model response"
        );
        let content_type = content_type.to_owned();
        use futures::TryStreamExt;
        let mut total = 0usize;
        let stream = response
            .bytes_stream()
            .map_err(std::io::Error::other)
            .and_then(move |bytes| {
                let valid = bytes.len() <= OUTPUT_LIMIT.saturating_sub(total);
                total = total.saturating_add(bytes.len());
                futures::future::ready(if valid {
                    Ok(bytes)
                } else {
                    Err(std::io::Error::other("model response too large"))
                })
            });
        let response = http
            .post(format!("{base}/_model/reply/{id}"))
            .header("x-model-status", status.to_string())
            .header("content-type", content_type)
            .body(reqwest::Body::wrap_stream(stream))
            .timeout(Duration::from_secs(30 * 60))
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "guest model consumer disconnected"
        );
        Ok(())
    }
    .await
    .map_err(Failure::Uncertain)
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
        forward(&reqwest::Client::new(), &guest.uri(), &config, request)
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
            forward(&reqwest::Client::new(), &guest.uri(), &config, hostile)
                .await
                .is_err()
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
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
            forward(&reqwest::Client::new(), &guest.uri(), &config, request),
        )
        .await;
        assert!(
            result
                .expect("upstream must not retain a disconnected call")
                .is_err()
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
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
                    worker(&url, &config, &studio, &identity, binding, 1, &http).await;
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
            let failure = forward(&http, &guest.url, &config, request)
                .await
                .unwrap_err();
            fail(&http, &guest.url, id, failure).await;
            assert_eq!(guest.consumer.await.unwrap(), expected);
            guest.serve.abort();
        }
        assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 1);
        broker.abort();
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
                        if let Err(failure) = forward(&http, &guest, &config, request).await {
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
