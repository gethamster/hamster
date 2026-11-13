use super::config::Config;
use super::*;
use serde_json::json;

#[test]
fn provider_requests_reject_external_state_tools_and_uncapped_generation() {
    let valid =
        json!({"model":"gpt-test","input":"hi","stream":true,"max_output_tokens":12,"store":false});
    assert!(policy::inspect("openai.responses", &serde_json::to_vec(&valid).unwrap()).is_ok());
    for patch in [
        json!({"previous_response_id":"other-tenant"}),
        json!({"background":true}),
        json!({"tools":[{"type":"web_search"}]}),
        json!({"max_output_tokens":0}),
        json!({"store":true}),
        json!({"input":[{"type":"input_image","image_url":"https://private"}]}),
    ] {
        let mut input = valid.clone();
        input
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            policy::inspect("openai.responses", &serde_json::to_vec(&input).unwrap()).is_err(),
            "{input}"
        );
    }
}

#[test]
fn service_headers_reject_duplicate_and_malformed_credentials() {
    let mut headers = axum::http::HeaderMap::new();
    assert!(proxy::bearer(&headers, "authorization").is_err());
    headers.insert("authorization", "Bearer abc".parse().unwrap());
    assert_eq!(proxy::bearer(&headers, "authorization").unwrap(), "abc");
    headers.append("authorization", "Bearer def".parse().unwrap());
    assert!(proxy::bearer(&headers, "authorization").is_err());
}

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

struct Fixture {
    broker: Broker,
    studio: MockServer,
    upstream: MockServer,
    call: Uuid,
    connection: Uuid,
}
impl Fixture {
    async fn new() -> Self {
        let studio = MockServer::start().await;
        let upstream = MockServer::start().await;
        let connection = Uuid::new_v4();
        let call = Uuid::new_v4();
        let tenant = super::config::Tenant {
            billing: None,
            completions: None,
            id: "one".to_owned(),
            ingress_hash: hex::encode(sha2::Sha256::digest("a".repeat(64).as_bytes())),
            authority: super::authority::Authority {
                client: reqwest::Client::new(),
                base: studio.uri(),
                token: zeroize::Zeroizing::new("authority-only".to_owned()),
            },
            connections: vec![super::config::Connection {
                platform_funded: false,
                id: connection,
                revision: 1,
                route: "openai.responses",
                models: vec!["gpt-test".to_owned()],
                source: Arc::new(super::config::CredentialSource::Fixed),
                endpoint: format!("{}/v1/responses", upstream.uri()),
            }],
            capacity: Arc::new(tokio::sync::Semaphore::new(4)),
            rate: Default::default(),
        };
        Self {
            broker: Broker {
                telemetry: Default::default(),
                candidate: Default::default(),
                table: Arc::new(std::sync::RwLock::new(Arc::new(super::config::Table {
                    sha256: String::new(),
                    tenants: vec![Arc::new(tenant)],
                }))),
                client: reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap(),
            },
            studio,
            upstream,
            call,
            connection,
        }
    }
    fn lease(&self) -> serde_json::Value {
        json!({"tenant_id":"one","call_id":self.call,"lease_id":Uuid::new_v4(),"organization_id":Uuid::new_v4(),"actor_id":Uuid::new_v4(),"conversation_id":Uuid::new_v4(),"session_id":"session","invocation_id":null,"provider":"openai.responses","model_id":"gpt-test","connection_id":self.connection,"connection_revision":1,"budget_kind":"bounded_calls","deadline_unix_ms":super::proxy::now_ms()+60_000,"max_input_bytes":1024,"max_output_bytes":4096,"max_output_tokens":12})
    }
    async fn claim(&self, lease: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path("/internal/models/claim"))
            .and(header("authorization", "Bearer authority-only"))
            .respond_with(ResponseTemplate::new(200).set_body_json(lease))
            .expect(1)
            .mount(&self.studio)
            .await;
    }
    async fn completion(&self) {
        Mock::given(path("/internal/models/complete"))
            .and(header("authorization", "Bearer authority-only"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"settled":true})))
            .mount(&self.studio)
            .await;
    }
    async fn upstream(&self, body: &str) {
        Mock::given(path("/v1/responses"))
            .and(header("authorization", "Bearer test-provider-token"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&self.upstream)
            .await;
    }
    fn request(&self) -> Request<Body> {
        request_as("one")
    }
    /// The settlement the broker posted for this fixture's call. A relayed body settles in
    /// the relay's own task after the body ends, so this waits for that request. A test
    /// must not end before it: wiremock pools its servers, so a settlement still in
    /// flight would land on a later test's server and show up as a stray request there.
    async fn receipt(&self) -> serde_json::Value {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(request) = self
                    .studio
                    .received_requests()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|r| r.url.path() == "/internal/models/complete")
                {
                    break serde_json::from_slice(&request.body).unwrap();
                }
                // Polls without spinning a core beside the settlement it waits for.
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the broker settled the call")
    }
}

/// The only tenant of a fixture's broker, to change before the broker serves a request.
fn only_tenant(broker: &mut Broker) -> &mut super::config::Tenant {
    let table = Arc::get_mut(&mut broker.table).unwrap().get_mut().unwrap();
    Arc::get_mut(&mut Arc::get_mut(table).unwrap().tenants[0]).unwrap()
}

/// A local address nothing listens on, so a connection to it is refused. It is fixed and
/// below the ephemeral range, which no test server bound to port 0 is ever given. Binding
/// and dropping a listener instead frees an ephemeral port that a server another test
/// starts meanwhile can take, and the request meant to be refused reaches that test.
const REFUSED: &str = "127.0.0.1:1";
use sha2::Digest;
const TERMINAL: &str = "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":3}}}\n\n";

#[tokio::test]
async fn real_http_flow_claims_once_strips_credentials_and_settles_verified_usage() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    f.upstream(TERMINAL).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        TERMINAL
    );
    let receipt = f.receipt().await;
    let requests = f.studio.received_requests().await.unwrap();
    let claim: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(claim["tenant_id"], "one");
    assert_eq!(claim["permit"], "opaque-permit");
    assert_eq!(claim["wire_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(receipt["outcome"], "completed");
    assert_eq!(receipt["input_tokens"], 2);
    assert_eq!(receipt["output_tokens"], 3);
    let requests = f.upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .headers
            .get("x-model-service-authorization")
            .is_none()
    );
    assert!(!String::from_utf8_lossy(&requests[0].body).contains("opaque-permit"));
}

#[tokio::test]
async fn mismatched_connection_revision_denies_before_credential_or_upstream_access_and_settles() {
    let f = Fixture::new().await;
    let mut lease = f.lease();
    lease["connection_revision"] = 2.into();
    f.claim(lease).await;
    f.completion().await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(f.upstream.received_requests().await.unwrap().is_empty());
    let requests = f.studio.received_requests().await.unwrap();
    let complete = requests
        .iter()
        .find(|r| r.url.path() == "/internal/models/complete")
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_slice(&complete.body).unwrap();
    assert_eq!(receipt["outcome"], "failed");
}

#[tokio::test]
async fn tenant_mismatch_strict_tokens_expiry_and_model_forgery_fail_closed() {
    for patch in [
        json!({"tenant_id":"two"}),
        json!({"budget_kind":"strict_tokens"}),
        json!({"deadline_unix_ms":1}),
        json!({"model_id":"gpt-other"}),
        json!({"max_output_tokens":1}),
        json!({"max_input_bytes":1}),
    ] {
        let f = Fixture::new().await;
        let mut lease = f.lease();
        lease
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        f.claim(lease).await;
        assert_eq!(
            f.broker
                .clone()
                .router()
                .oneshot(f.request())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN,
            "{patch}"
        );
        assert!(f.upstream.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn missing_or_cross_tenant_service_auth_never_reaches_studio() {
    for token in [None, Some("b".repeat(64)), Some("short".to_owned())] {
        let f = Fixture::new().await;
        let mut request = f.request();
        request
            .headers_mut()
            .remove("x-model-service-authorization");
        if let Some(token) = token {
            request.headers_mut().insert(
                "x-model-service-authorization",
                format!("Bearer {token}").parse().unwrap(),
            );
        }
        assert_eq!(
            f.broker
                .clone()
                .router()
                .oneshot(request)
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(f.studio.received_requests().await.unwrap().is_empty());
    }
}

/// Studio rolls its single replica with `Recreate`: while it restarts, a claim gets no
/// connection or the proxy's 502-504. That is unavailability the caller can wait out, not
/// a denial. Studio's own refusal stays 403, and so do Studio's own 500 and a claim with no
/// reply in time: Studio may have committed that lease (a 500 can come from a failed
/// commit), so a retry would strand its reservation. No branch reaches the provider.
#[tokio::test]
async fn studio_down_during_claim_is_unavailable_and_a_refusal_or_late_reply_is_denied() {
    enum Studio {
        Answers(u16),
        AnswersLate,
        RefusesConnection,
    }
    for (studio, expected) in [
        (Studio::Answers(503), StatusCode::SERVICE_UNAVAILABLE),
        (Studio::Answers(502), StatusCode::SERVICE_UNAVAILABLE),
        (Studio::RefusesConnection, StatusCode::SERVICE_UNAVAILABLE),
        (Studio::Answers(403), StatusCode::FORBIDDEN),
        (Studio::Answers(409), StatusCode::FORBIDDEN),
        (Studio::Answers(500), StatusCode::FORBIDDEN),
        (Studio::AnswersLate, StatusCode::FORBIDDEN),
    ] {
        let mut f = Fixture::new().await;
        let case = match studio {
            Studio::Answers(status) => {
                Mock::given(path("/internal/models/claim"))
                    .respond_with(ResponseTemplate::new(status))
                    .expect(1)
                    .mount(&f.studio)
                    .await;
                format!("Studio answers {status}")
            }
            // Studio takes the claim but its reply outlasts the 5-second claim deadline.
            Studio::AnswersLate => {
                Mock::given(path("/internal/models/claim"))
                    .respond_with(
                        ResponseTemplate::new(200)
                            .set_delay(std::time::Duration::from_secs(6))
                            .set_body_json(f.lease()),
                    )
                    .expect(1)
                    .mount(&f.studio)
                    .await;
                "Studio answers late".to_owned()
            }
            // A port nothing listens on refuses the connection, as Studio's proxy did
            // mid-restart.
            Studio::RefusesConnection => {
                only_tenant(&mut f.broker).authority.base = format!("http://{REFUSED}");
                "Studio refuses the connection".to_owned()
            }
        };
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{case}");
        assert!(f.upstream.received_requests().await.unwrap().is_empty());
    }
}

/// A platform-funded call reserves payment after its claim. A billing authority that is
/// down at that moment (a restart landing between the two hops) is a 503 like Studio
/// down during the claim, not a terminal 402. A refusal still denies payment. The claimed
/// lease settles as failed and nothing reaches the provider.
#[tokio::test]
async fn billing_down_after_the_claim_is_unavailable_and_a_refusal_is_payment_required() {
    enum Billing {
        Answers(u16),
        RefusesConnection,
    }
    for (billing, expected) in [
        (Billing::Answers(503), StatusCode::SERVICE_UNAVAILABLE),
        (Billing::RefusesConnection, StatusCode::SERVICE_UNAVAILABLE),
        (Billing::Answers(402), StatusCode::PAYMENT_REQUIRED),
        (Billing::Answers(500), StatusCode::PAYMENT_REQUIRED),
    ] {
        let mut f = Fixture::new().await;
        let authority = MockServer::start().await;
        let (base, case) = match billing {
            Billing::Answers(status) => {
                Mock::given(path("/api/internal/billing/reservations"))
                    .respond_with(ResponseTemplate::new(status))
                    .expect(1)
                    .mount(&authority)
                    .await;
                (authority.uri(), format!("billing answers {status}"))
            }
            Billing::RefusesConnection => (
                format!("http://{REFUSED}"),
                "billing refuses the connection".to_owned(),
            ),
        };
        let outbox = tempfile::tempdir().unwrap();
        let tenant = only_tenant(&mut f.broker);
        tenant.connections[0].platform_funded = true;
        tenant.billing = Some(Arc::new(super::billing::Billing {
            authority: super::authority::Authority {
                client: reqwest::Client::new(),
                base,
                token: zeroize::Zeroizing::new("billing-only".to_owned()),
            },
            outbox: Arc::new(super::outbox::Outbox::at(
                outbox.path().to_path_buf(),
                super::outbox::Settled::Archive,
            )),
        }));
        f.claim(f.lease()).await;
        Mock::given(path("/internal/models/complete"))
            .and(wiremock::matchers::body_partial_json(
                json!({"outcome":"failed"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"settled":true})))
            .expect(1)
            .mount(&f.studio)
            .await;
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{case}");
        assert!(f.upstream.received_requests().await.unwrap().is_empty());
        f.studio.verify().await;
    }
}

#[tokio::test]
async fn provider_failures_are_sanitized_and_unknown_usage_is_not_fabricated() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    Mock::given(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(500).set_body_string("secret-provider-diagnostic"))
        .mount(&f.upstream)
        .await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(
        !String::from_utf8_lossy(&to_bytes(response.into_body(), 8192).await.unwrap())
            .contains("secret-provider")
    );
    let requests = f.studio.received_requests().await.unwrap();
    let receipt: serde_json::Value = serde_json::from_slice(
        &requests
            .iter()
            .find(|r| r.url.path() == "/internal/models/complete")
            .unwrap()
            .body,
    )
    .unwrap();
    assert!(receipt["input_tokens"].is_null());
    assert_eq!(receipt["outcome"], "failed");
}

/// A provider that answers with an error status, even a 429 or an overload, did not complete
/// the call: a plain 502 a client may retry, settled as failed. A request the provider may
/// have received without answering, or answered with a success this broker cannot relay (no
/// event stream), is marked `OUTCOME_UNKNOWN` and settles unknown, so no client replays a
/// possibly paid call. A connection never made reached nobody: plain, and failed.
#[tokio::test]
async fn only_a_send_the_provider_may_have_received_is_marked_outcome_unknown() {
    use tokio::io::AsyncReadExt;
    enum Provider {
        Answers(u16),
        AnswersSuccessWithoutStream,
        DropsTheRequest,
        RefusesConnection,
    }
    // Reads each request, then closes the connection without a response.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let dropper = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0u8; 8192]).await;
        }
    });
    for (provider, error_type, outcome) in [
        (Provider::Answers(429), "model_broker_error", "failed"),
        (Provider::Answers(529), "model_broker_error", "failed"),
        (Provider::Answers(503), "model_broker_error", "failed"),
        (
            Provider::AnswersSuccessWithoutStream,
            super::contract::OUTCOME_UNKNOWN,
            "unknown",
        ),
        (
            Provider::DropsTheRequest,
            super::contract::OUTCOME_UNKNOWN,
            "unknown",
        ),
        (Provider::RefusesConnection, "model_broker_error", "failed"),
    ] {
        let mut f = Fixture::new().await;
        f.claim(f.lease()).await;
        f.completion().await;
        let case = match provider {
            Provider::Answers(status) => {
                Mock::given(path("/v1/responses"))
                    .respond_with(ResponseTemplate::new(status))
                    .mount(&f.upstream)
                    .await;
                format!("provider answers {status}")
            }
            Provider::AnswersSuccessWithoutStream => {
                Mock::given(path("/v1/responses"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output":[]})))
                    .mount(&f.upstream)
                    .await;
                "provider answers 200 without an event stream".to_owned()
            }
            Provider::DropsTheRequest => {
                only_tenant(&mut f.broker).connections[0].endpoint = silent.clone();
                "provider drops the request".to_owned()
            }
            Provider::RefusesConnection => {
                only_tenant(&mut f.broker).connections[0].endpoint =
                    format!("http://{REFUSED}/v1/responses");
                "provider refuses the connection".to_owned()
            }
        };
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{case}");
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["error"]["type"], error_type, "{case}");
        let requests = f.studio.received_requests().await.unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(
            &requests
                .iter()
                .find(|r| r.url.path() == "/internal/models/complete")
                .unwrap()
                .body,
        )
        .unwrap();
        assert_eq!(receipt["outcome"], outcome, "{case}");
    }
    dropper.abort();
}

#[tokio::test]
async fn output_limits_interrupt_stream_and_retain_failure_accounting() {
    let f = Fixture::new().await;
    let mut lease = f.lease();
    lease["max_output_bytes"] = 10.into();
    f.claim(lease).await;
    f.completion().await;
    f.upstream(TERMINAL).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert!(to_bytes(response.into_body(), 8192).await.is_err());
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "failed");
    assert!(receipt["output_tokens"].is_null());
}

/// A failure the provider reports in its own event is a known outcome: the client
/// receives that event and a cleanly finished body, so it classifies the failure as the
/// provider reported it, and the call settles failed. Only a body this broker had to cut
/// off is interrupted, because its outcome is unknown and the client must not replay it.
#[tokio::test]
async fn a_provider_failure_event_reaches_the_client_and_settles_failed() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let failed = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\n";
    f.upstream(failed).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(to_bytes(response.into_body(), 8192).await.unwrap(), failed);
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "failed");
    assert!(receipt["output_tokens"].is_null());
}

/// An OpenAI response that stops at the output-token limit is a finished, billed call:
/// the client reads `response.incomplete` as a length finish, so the body ends cleanly
/// and the call settles completed with the usage the provider reported.
#[tokio::test]
async fn an_incomplete_response_settles_its_usage_receipt() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let incomplete = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\ndata: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":2,\"output_tokens\":12}}}\n\n";
    f.upstream(incomplete).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        incomplete
    );
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "completed");
    assert_eq!(receipt["input_tokens"], 2);
    assert_eq!(receipt["output_tokens"], 12);
}

/// The native client ignores a Google chunk whose `error` is null. Were it a failure
/// here, the broker would end the body cleanly and the client would accept the partial
/// output as a finished call; as a plain chunk, a body with no terminal receipt is
/// interrupted instead.
#[test]
fn a_null_google_error_is_not_a_provider_failure() {
    let mut usage = super::stream::Usage::default();
    usage
        .push(
            b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"x\"}]}}],\"error\":null}\n\n",
            google::ROUTE,
        )
        .unwrap();
    assert!(!usage.failed);
    assert_eq!(usage.receipt(), None);
    usage
        .push(
            b"data: {\"error\":{\"code\":503,\"status\":\"UNAVAILABLE\"}}\n\n",
            google::ROUTE,
        )
        .unwrap();
    assert!(usage.failed);
}

#[test]
fn event_parser_handles_split_receipts_and_anthropic_cached_input() {
    let mut usage = super::stream::Usage::default();
    for byte in TERMINAL.as_bytes() {
        usage.push(&[*byte], "openai.responses").unwrap();
    }
    assert_eq!(usage.receipt(), Some((2, 3)));
    assert!(usage.push(TERMINAL.as_bytes(), "openai.responses").is_err());
    let mut usage = super::stream::Usage::default();
    usage.push(b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2,\"cache_read_input_tokens\":4,\"cache_creation_input_tokens\":3}}}\r\n\r\n","anthropic.messages").unwrap();
    assert_eq!(usage.receipt(), None);
    usage.push(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":9}}\n\ndata: {\"type\":\"message_stop\"}\n\n","anthropic.messages").unwrap();
    assert_eq!(usage.receipt(), Some((9, 9)));
}

#[test]
fn openai_storage_must_be_explicitly_disabled() {
    for store in [None, Some(serde_json::Value::Null), Some(json!(true))] {
        let mut body =
            json!({"model":"gpt-test","input":"hi","stream":true,"max_output_tokens":12});
        if let Some(store) = store {
            body["store"] = store;
        }
        assert!(policy::inspect("openai.responses", &serde_json::to_vec(&body).unwrap()).is_err());
    }
}

#[tokio::test]
async fn terminal_without_valid_usage_keeps_the_reservation_unknown() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    f.upstream(
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":2}}}\n\n",
    )
    .await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert!(to_bytes(response.into_body(), 8192).await.is_err());
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "unknown");
    assert!(receipt["input_tokens"].is_null());
    assert!(receipt["output_tokens"].is_null());
}

const TEST_CA: &str = r#"-----BEGIN CERTIFICATE-----
MIICtDCCAZwCCQDq6fVF6hkE7DANBgkqhkiG9w0BAQsFADAcMRowGAYDVQQDDBFN
b2RlbEJyb2tlclRlc3RDQTAeFw0yNjEwMjgxNDU0MDBaFw0zNjEwMjUxNDU0MDBa
MBwxGjAYBgNVBAMMEU1vZGVsQnJva2VyVGVzdENBMIIBIjANBgkqhkiG9w0BAQEF
AAOCAQ8AMIIBCgKCAQEAtrOtEO8fMFLi44XmWUDx9240Uyod0UKoyVejtF2LPdfs
O+M/bzvbtxlH3eFVJ73kgkX4OvgL7raybJrQsVg0VUPwe/r1JPY9ni3NHrJIKUXE
TtuZVWWc/Fd6qxByB38Kbj6qSja16FJDsIPykAn51sDsAe8jSt8NU5ihyiftWCKT
vBj98A/MQa77BFTcWOXQVAfOpwgMHPp2fwvyOJ2gxXx29rvptSTueDbCxHzBR0v+
1tpygJxNp+DZ8ksEahU7S1/JDPa4HdW9vW/AXiQGHsfeOfHFhYM6AuMpYI/6ynhx
Ds7nqlqgrRgAZqF0CBuXxDRwAlDAmwuLJZFFdFvTrQIDAQABMA0GCSqGSIb3DQEB
CwUAA4IBAQA2ULMQ21U7ubAJpUNegZmlKPaw9i9gH3PeDai+APnzMKjNwh9DWQCK
LyeZnUeaQ3dlU0JL/NIROLRMDz8PlEYNHnrsqEFcnXbbYBLiQhvjDT497kG+w75F
Ze/vkyeQKYDG0iA0e+WtNntss6wnvU/Aiuw8G4f82xnxDefU30haGb0t2vGOgeBx
8wwSdqcWkfJck8QrKM/W0tbPLHoc3aDDewvKd3dfFllWVbjL2kJfjbYn+1wkBwsv
xWi6JbJ11yn/Wm/NCWw7n1t5R6K2rpiEtozVXsudKSMmTih5vMiJkDseJBK635pN
6Hl8VVfK+X4V3dERkGSD0CGx3PdPUW/T
-----END CERTIFICATE-----
"#;

fn config_value(authority: &std::path::Path) -> serde_json::Value {
    json!({"google_subject":"103490330938874148670","google_email":"platform-models@project.iam.gserviceaccount.com","tenants":[{"tenant_id":"one","ingress_token_sha256":hex::encode(sha2::Sha256::digest("a".repeat(64).as_bytes())),"studio_url":"https://studio.test/","studio_ca_pem":TEST_CA,"studio_authority_file":authority,"connections":[{"id":Uuid::new_v4(),"revision":1,"verified":true,"models":["gpt-test"],"federation":{"tenant":"one","owner":{"kind":"platform"},"google_subject":"103490330938874148670","google_email":"platform-models@project.iam.gserviceaccount.com","provider":{"kind":"openai","identity_provider_id":"idp_test","service_account_id":"sa_test"}}}]}]})
}
#[test]
fn enrollment_is_operator_bound_and_authority_credentials_are_separate() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "b".repeat(64)).unwrap();
    let valid = config_value(file.path());
    let config: Config = serde_json::from_value(valid.clone()).unwrap();
    assert_eq!(config.build(&[]).unwrap().len(), 1);
    std::fs::write(file.path(), "a".repeat(64)).unwrap();
    let config: Config = serde_json::from_value(valid.clone()).unwrap();
    assert!(config.build(&[]).is_err());
    std::fs::write(file.path(), "b".repeat(64)).unwrap();
    for patch in [
        json!({"revision":0}),
        json!({"models":[]}),
        json!({"federation":{"tenant":"other","owner":{"kind":"platform"},"google_subject":"103490330938874148670","google_email":"platform-models@project.iam.gserviceaccount.com","provider":{"kind":"openai","identity_provider_id":"idp_test","service_account_id":"sa_test"}}}),
    ] {
        let mut value = valid.clone();
        value["tenants"][0]["connections"][0]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            serde_json::from_value::<Config>(value)
                .unwrap()
                .build(&[])
                .is_err()
        );
    }
    let file2 = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file2.path(), "c".repeat(64)).unwrap();
    let mut value = valid.clone();
    let mut two = value["tenants"][0].clone();
    two["tenant_id"] = "two".into();
    two["ingress_token_sha256"] =
        hex::encode(sha2::Sha256::digest("c".repeat(64).as_bytes())).into();
    two["connections"][0]["federation"]["tenant"] = "two".into();
    value["tenants"].as_array_mut().unwrap().push(two);
    // The first Studio authority equals the second tenant's ingress credential.
    std::fs::write(file.path(), "c".repeat(64)).unwrap();
    assert!(
        serde_json::from_value::<Config>(value)
            .unwrap()
            .build(&[])
            .is_err()
    );
}

/// Readiness says the process loaded a configuration and serves, not that any tenant is
/// enrolled: an empty broker is ready and refuses every call.
#[tokio::test]
async fn a_broker_with_no_tenants_is_ready_and_refuses_every_call() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(directory.path(), &tenants_config(directory.path(), &[]));
    let broker = Broker::load(&path).unwrap();
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::UNAUTHORIZED
    );
    let response = broker
        .router()
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn private_configuration_rejects_symlinks_shared_files_and_oversize_reads() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("config.json");
    std::fs::write(&file, "{}").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(super::config::read(&file).is_err());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(super::config::private_file(&file, 1).is_err());
    let link = directory.path().join("symlink");
    symlink(&file, &link).unwrap();
    assert!(super::config::private_file(&link, 16).is_err());
    assert!(super::config::private_file(std::path::Path::new("relative"), 16).is_err());
}

#[tokio::test]
async fn per_tenant_burst_limit_precedes_any_authority_or_provider_work() {
    let f = Fixture::new().await;
    for _ in 0..60 {
        let mut request = f.request();
        request.headers_mut().remove("authorization");
        assert_eq!(
            f.broker
                .clone()
                .router()
                .oneshot(request)
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        f.broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(f.studio.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn customer_identity_token_is_generated_only_for_enrolled_target_and_audience() {
    use system_model_federation::IdentitySource;
    let server = MockServer::start().await;
    Mock::given(path("/token"))
        .and(header("metadata-flavor", "Google"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("metadata-flavor", "Google")
                .set_body_json(json!({"access_token":"cloud-access-token"})),
        )
        .mount(&server)
        .await;
    Mock::given(path(
        "/iam/customer@project.iam.gserviceaccount.com:generateIdToken",
    ))
    .and(header("authorization", "Bearer cloud-access-token"))
    .respond_with(
        ResponseTemplate::new(200).set_body_json(json!({"token":"signed-customer-identity"})),
    )
    .mount(&server)
    .await;
    let mut source = super::identity::GoogleIdentity::new(Some(
        "customer@project.iam.gserviceaccount.com".into(),
    ))
    .unwrap();
    source.metadata_url = format!("{}/token", server.uri());
    source.iam_base = format!("{}/iam", server.uri());
    let token = source
        .token(
            "https://api.anthropic.com",
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(token, "signed-customer-identity");
    let requests = server.received_requests().await.unwrap();
    let iam = &requests[1];
    let body: serde_json::Value = serde_json::from_slice(&iam.body).unwrap();
    assert_eq!(
        body,
        json!({"audience":"https://api.anthropic.com","includeEmail":true})
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    assert!(
        source
            .token("https://api.anthropic.com", &cancel)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn missing_metadata_proof_fails_before_customer_impersonation() {
    use system_model_federation::IdentitySource;
    let server = MockServer::start().await;
    Mock::given(path("/token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"access_token":"must-not-use"})),
        )
        .mount(&server)
        .await;
    let mut source = super::identity::GoogleIdentity::new(Some(
        "customer@project.iam.gserviceaccount.com".into(),
    ))
    .unwrap();
    source.metadata_url = format!("{}/token", server.uri());
    source.iam_base = format!("{}/iam", server.uri());
    assert!(
        source
            .token(
                "https://api.openai.com/v1",
                &tokio_util::sync::CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn revocation_interrupts_stalled_provider_headers_within_thirty_seconds() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    Mock::given(path("/internal/models/authorize"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&f.studio)
        .await;
    Mock::given(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_secs(60))
                .set_body_raw(TERMINAL, "text/event-stream"),
        )
        .mount(&f.upstream)
        .await;
    let started = std::time::Instant::now();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(29),
        f.broker.clone().router().oneshot(f.request()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}

#[tokio::test]
async fn revocation_closes_a_stalled_established_stream() {
    let mut f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    Mock::given(path("/internal/models/authorize"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&f.studio)
        .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app=axum::Router::new().route("/v1/responses",axum::routing::post(||async {
        let stream=async_stream::stream! {yield Ok::<_,std::io::Error>(bytes::Bytes::from_static(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n"));std::future::pending::<()>().await;};
        ([("content-type","text/event-stream")],Body::from_stream(stream))
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    only_tenant(&mut f.broker).connections[0].endpoint = format!("http://{address}/v1/responses");
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(29),
            to_bytes(response.into_body(), 8192)
        )
        .await
        .unwrap()
        .is_err()
    );
    assert_eq!(f.receipt().await["outcome"], "cancelled");
    task.abort();
}

#[tokio::test]
async fn dropping_an_unread_backpressured_body_cancels_and_settles() {
    let mut f = Fixture::new().await;
    let mut lease = f.lease();
    lease["max_output_bytes"] = (16 * 1024 * 1024).into();
    f.claim(lease).await;
    f.completion().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app=axum::Router::new().route("/v1/responses",axum::routing::post(||async {
        let stream=async_stream::stream! {for _ in 0..64 {yield Ok::<_,std::io::Error>(bytes::Bytes::from(format!("data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{}\"}}\n\n","a".repeat(1000))));}std::future::pending::<()>().await;};
        ([("content-type","text/event-stream")],Body::from_stream(stream))
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    only_tenant(&mut f.broker).connections[0].endpoint = format!("http://{address}/v1/responses");
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        !f.studio
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|r| r.url.path() == "/internal/models/complete")
    );
    drop(response);
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "cancelled");
    assert!(receipt["input_tokens"].is_null());
    task.abort();
}

/// The native client reads every Google finish reason as a finished response, a safety
/// or recitation filter included, and the provider bills it. Each settles completed
/// with its usage and reaches the client as written, never as an interrupted body.
#[tokio::test]
async fn google_stream_uses_tenant_permit_and_settles_every_finish_with_its_usage() {
    for reason in [
        "STOP",
        "SAFETY",
        "RECITATION",
        "BLOCKLIST",
        "MALFORMED_FUNCTION_CALL",
        // The first part of a long decode; the request for the rest is refused (below).
        "CONTINUATION",
    ] {
        let mut f = Fixture::new().await;
        let tenant = only_tenant(&mut f.broker);
        tenant.connections[0].route = "google.vertex.chat";
        tenant.connections[0].models = vec!["gemini-4-argon".into()];
        tenant.connections[0].endpoint = f.upstream.uri();
        let mut lease = f.lease();
        lease["provider"] = json!("google.vertex.chat");
        lease["model_id"] = json!("gemini-4-argon");
        f.claim(lease).await;
        f.completion().await;
        let terminal = format!(
            "data: {{\"candidates\":[{{\"finishReason\":\"{reason}\"}}],\"usageMetadata\":{{\"promptTokenCount\":2,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":4}}}}\n\n"
        );
        Mock::given(path("/models/gemini-4-argon:streamGenerateContent"))
            .and(header("authorization", "Bearer test-provider-token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(terminal.clone(), "text/event-stream"),
            )
            .expect(1)
            .mount(&f.upstream)
            .await;
        let request = Request::post("/google/v1/models/gemini-4-argon:streamGenerateContent?alt=sse")
            .header("authorization", "Bearer opaque-permit")
            .header("x-model-service-authorization", format!("Bearer {}", "a".repeat(64)))
            .header("content-type", "application/json")
            .body(Body::from(json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"maxOutputTokens":12}}).to_string())).unwrap();
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 8192).await.unwrap(),
            terminal,
            "{reason}"
        );
        let receipt = f.receipt().await;
        assert_eq!(receipt["input_tokens"], 2, "{reason}");
        assert_eq!(receipt["output_tokens"], 7, "{reason}");
        assert_eq!(receipt["outcome"], "completed", "{reason}");
        let requests = f.upstream.received_requests().await.unwrap();
        assert!(
            requests[0]
                .headers
                .get("x-model-service-authorization")
                .is_none()
        );
        assert!(requests[0].url.query().unwrap().contains("alt=sse"));
    }
}

/// A prompt Google blocked before any candidate is finished too, as the native client
/// reads it (a safety finish); an unspecified block reason is not. Google sends no
/// `candidatesTokenCount` for it (a recorded live payload: vercel/ai#19758); its total
/// proves nothing was generated, so the receipt is the billed prompt with no output.
#[test]
fn a_blocked_google_prompt_is_a_terminal_receipt() {
    let blocked = |reason: &str, total: u64| {
        let mut usage = super::stream::Usage::default();
        usage
            .push(
                format!("data: {{\"promptFeedback\":{{\"blockReason\":\"{reason}\"}},\"usageMetadata\":{{\"promptTokenCount\":13,\"totalTokenCount\":{total}}}}}\n\n").as_bytes(),
                google::ROUTE,
            )
            .unwrap();
        usage.receipt()
    };
    assert_eq!(blocked("PROHIBITED_CONTENT", 13), Some((13, 0)));
    assert_eq!(blocked("BLOCK_REASON_UNSPECIFIED", 13), None);
    // A total the counts do not add up to proves nothing: no receipt.
    assert_eq!(blocked("PROHIBITED_CONTENT", 20), None);
}

/// After a `CONTINUATION` finish Adam's Google client sends the same request again with
/// `continuationToken`, on the permit the first part already spent. The Google policy
/// admits no `continuationToken`, so it is refused with 400 before the claim: Studio and
/// the provider never see it.
#[tokio::test]
async fn a_google_continuation_request_is_refused_before_its_claim() {
    let f = Fixture::new().await;
    let request = Request::post("/google/v1/models/gemini-4-argon:streamGenerateContent?alt=sse")
        .header("authorization", "Bearer opaque-permit")
        .header("x-model-service-authorization", format!("Bearer {}", "a".repeat(64)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"maxOutputTokens":12},"continuationToken":"next"}).to_string())).unwrap();
    let response = f.broker.clone().router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(f.studio.received_requests().await.unwrap().is_empty());
    assert!(f.upstream.received_requests().await.unwrap().is_empty());
}

/// Exercises the actual broker and a disposable Dashboard over authenticated TLS.
/// Provider/Studio fixtures supply deterministic terminal evidence, never credentials.
#[tokio::test]
#[ignore = "requires local BILLING_QUALIFICATION_CONFIG and BILLING_QUALIFICATION_RESOURCE"]
async fn local_dashboard_records_only_verified_platform_usage() {
    let config_file = std::env::var("BILLING_QUALIFICATION_CONFIG").unwrap();
    let resource = std::env::var("BILLING_QUALIFICATION_RESOURCE").unwrap();
    assert!(resource.starts_with("billing-local-"));
    for (label, platform_funded, terminal, settles) in [
        ("verified", true, TERMINAL, true),
        (
            "unknown",
            true,
            "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
            false,
        ),
        ("customer-funded", false, TERMINAL, false),
    ] {
        let mut f = Fixture::new().await;
        let config: crate::billing::Config =
            serde_json::from_slice(&std::fs::read(&config_file).unwrap()).unwrap();
        let url = url::Url::parse(&config.url).unwrap();
        assert!(matches!(url.host_str(), Some("localhost" | "127.0.0.1")));
        let outbox = config.outbox_dir.clone();
        let tenant = only_tenant(&mut f.broker);
        tenant.id = resource.clone();
        tenant.connections[0].platform_funded = platform_funded;
        tenant.billing = Some(config.build(None).unwrap());
        let mut lease = f.lease();
        lease["tenant_id"] = json!(resource);
        f.claim(lease).await;
        f.completion().await;
        f.upstream(terminal).await;
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 8192).await;
        if label == "unknown" {
            assert!(
                body.is_err(),
                "unverified terminal usage interrupts the stream"
            );
        } else {
            assert_eq!(body.unwrap(), terminal);
        }
        // The relay bills, then settles with Studio, in its own task: wait for both before
        // this iteration's servers go back to wiremock's pool.
        f.receipt().await;
        let settled = outbox.join(format!("{}.settled", f.call));
        if settles {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !settled.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("Dashboard acknowledged the verified receipt");
            let receipt: serde_json::Value =
                serde_json::from_slice(&std::fs::read(settled).unwrap()).unwrap();
            assert_eq!(receipt["units"], 5);
            assert_eq!(receipt["resourceId"], resource);
        } else {
            assert!(!settled.exists());
            assert!(!outbox.join(format!("{}.json", f.call)).exists());
        }
        eprintln!("billing qualification {label}: {}", f.call);
    }
}

#[test]
fn selected_provider_uses_only_fixed_endpoints_and_one_usable_key() {
    let value = json!({"tenant_id":"one","call_id":Uuid::new_v4(),"lease_id":Uuid::new_v4(),
        "organization_id":Uuid::new_v4(),"actor_id":Uuid::new_v4(),"conversation_id":Uuid::new_v4(),
        "session_id":"session","invocation_id":null,"provider":"openrouter.chat","model_id":"particle-ai/particle-1",
        "connection_id":Uuid::new_v4(),"connection_revision":1,"budget_kind":"bounded_calls",
        "deadline_unix_ms":proxy::now_ms()+60_000,"max_input_bytes":1024,"max_output_bytes":4096,"max_output_tokens":12,
        "provider_credential":"private-fixture-key"});
    let lease: contract::Lease = serde_json::from_value(value).unwrap();
    let credential = lease.provider_credential.as_ref().unwrap();
    let connection = proxy::selected_connection(&lease, "openrouter.chat", credential).unwrap();
    assert_eq!(
        connection.endpoint,
        "https://openrouter.ai/api/v1/chat/completions"
    );
    assert_eq!(connection.id, lease.connection_id);
    assert!(!connection.platform_funded);
    assert!(proxy::selected_connection(&lease, "google.vertex.chat", credential).is_err());
}

#[test]
fn chat_requests_are_stateless_capped_and_meter_terminal_usage() {
    let body = json!({"model":"particle-ai/particle-1","messages":[{"role":"user","content":"hello"}],
        "stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12,
        "tools":[{"type":"function","function":{"name":"test","parameters":{"type":"object"}}}]});
    assert!(policy::inspect("openrouter.chat", &serde_json::to_vec(&body).unwrap()).is_ok());
    let mut suffix = body.clone();
    suffix["model"] = json!("openai/test-model:free");
    assert!(policy::inspect("openrouter.chat", &serde_json::to_vec(&suffix).unwrap()).is_ok());
    for patch in [
        json!({"max_completion_tokens":0}),
        json!({"stream_options":{}}),
        json!({"tools":[{"type":"web_search"}]}),
        json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":"https://private"}]}]}),
        json!({"provider":{"order":["other-account"]}}),
    ] {
        let mut request = body.clone();
        request
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            policy::inspect("openrouter.chat", &serde_json::to_vec(&request).unwrap()).is_err()
        );
    }
    let mut usage = stream::Usage::default();
    usage
        .push(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
            "openrouter.chat",
        )
        .unwrap();
    usage
        .push(
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\n",
            "openrouter.chat",
        )
        .unwrap();
    assert!(usage.receipt().is_none());
    usage.push(b"data: [DONE]\n\n", "openrouter.chat").unwrap();
    assert_eq!(usage.receipt(), Some((4, 2)));
}

#[tokio::test]
async fn chat_route_forwards_the_host_credential_and_settles_usage() {
    let mut fixture = Fixture::new().await;
    let tenant = only_tenant(&mut fixture.broker);
    let connection = &mut tenant.connections[0];
    connection.route = "openrouter.chat";
    connection.models = vec!["particle-ai/particle-1".into()];
    connection.source = Arc::new(config::CredentialSource::Selected(
        contract::ProviderCredential("test-provider-token".into()),
    ));
    let mut lease = fixture.lease();
    lease["provider"] = json!("openrouter.chat");
    lease["model_id"] = json!("particle-ai/particle-1");
    fixture.claim(lease).await;
    fixture.completion().await;
    fixture.upstream("data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n").await;
    let request = Request::post("/openrouter/v1/chat/completions")
        .header("authorization","Bearer opaque-permit")
        .header("x-model-service-authorization",format!("Bearer {}","a".repeat(64)))
        .header("content-type","application/json")
        .body(Body::from(json!({"model":"particle-ai/particle-1","messages":[{"role":"user","content":"hello"}],"stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12}).to_string())).unwrap();
    let response = fixture
        .broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("test-provider-token"));
    let receipt = fixture.receipt().await;
    assert_eq!(receipt["outcome"], "completed");
    assert_eq!(receipt["input_tokens"], 4);
    assert_eq!(receipt["output_tokens"], 2);
}

#[tokio::test]
async fn selected_credential_owner_does_not_bill_colliding_platform_uuid() {
    let mut fixture = Fixture::new().await;
    only_tenant(&mut fixture.broker).connections[0].platform_funded = true;
    let tenant = fixture.broker.table().tenants[0].clone();
    let mut lease: contract::Lease = serde_json::from_value(fixture.lease()).unwrap();
    assert!(stream::platform_funded(&tenant, &lease));
    lease.selected_provider = true;
    assert!(!stream::platform_funded(&tenant, &lease));
}

#[tokio::test]
async fn selected_anthropic_key_uses_api_key_header() {
    let mut fixture = Fixture::new().await;
    let tenant = only_tenant(&mut fixture.broker);
    let connection = &mut tenant.connections[0];
    connection.route = "anthropic.messages";
    connection.models = vec!["claude-test".into()];
    connection.source = Arc::new(config::CredentialSource::Selected(
        contract::ProviderCredential("selected-key".into()),
    ));
    let mut lease = fixture.lease();
    lease["provider"] = json!("anthropic.messages");
    lease["model_id"] = json!("claude-test");
    fixture.claim(lease).await;
    fixture.completion().await;
    Mock::given(path("/v1/responses"))
        .and(header("x-api-key", "selected-key"))
        .and(|request: &wiremock::Request| request.headers.get("authorization").is_none())
        .respond_with(ResponseTemplate::new(200).set_body_raw("data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":1}}\n\ndata: {\"type\":\"message_stop\"}\n\n", "text/event-stream"))
        .expect(1).mount(&fixture.upstream).await;
    let request = Request::post("/anthropic/v1/messages")
        .header("authorization", "Bearer opaque-permit")
        .header("x-model-service-authorization", format!("Bearer {}", "a".repeat(64)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"model":"claude-test","messages":[{"role":"user","content":"hello"}],"stream":true,"max_tokens":12}).to_string())).unwrap();
    let response = fixture
        .broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(fixture.receipt().await["outcome"], "completed");
}

/// The tenant model ingress credential of tenant `id` in these configurations.
fn ingress(id: &str) -> String {
    match id {
        "one" => "a",
        "two" => "c",
        _ => "d",
    }
    .repeat(64)
}

/// Writes `bytes` as the private file `path`, replacing it whole.
fn write_private(path: &std::path::Path, bytes: &[u8]) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let temporary = path.with_extension("tmp");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .unwrap()
        .write_all(bytes)
        .unwrap();
    std::fs::rename(temporary, path).unwrap();
}

/// A configuration of `tenants`, each with its own authority file in `directory`. Each
/// tenant's Studio is a closed local port: a request its binding admits gets 503, and
/// nothing leaves this host.
fn tenants_config(directory: &std::path::Path, tenants: &[&str]) -> serde_json::Value {
    let mut config = config_value(std::path::Path::new("/unused"));
    let template = config["tenants"][0].take();
    config["tenants"] = tenants
        .iter()
        .map(|id| {
            let authority = directory.join(format!("{id}.authority"));
            write_private(
                &authority,
                format!("{id}-studio-authority-{}", "x".repeat(32)).as_bytes(),
            );
            let mut tenant = template.clone();
            tenant["tenant_id"] = json!(id);
            tenant["ingress_token_sha256"] =
                json!(hex::encode(sha2::Sha256::digest(ingress(id).as_bytes())));
            tenant["studio_url"] = json!(format!("https://{REFUSED}/"));
            tenant["studio_authority_file"] = json!(authority);
            tenant["connections"][0]["federation"]["tenant"] = json!(id);
            tenant
        })
        .collect();
    config
}

/// Writes `config` as the broker's configuration file in `directory`.
fn write_config(directory: &std::path::Path, config: &serde_json::Value) -> std::path::PathBuf {
    let path = directory.join("config.json");
    write_private(&path, &serde_json::to_vec(config).unwrap());
    path
}

/// The SHA-256 of the file at `path`, in lowercase hex.
fn digest(path: &std::path::Path) -> String {
    hex::encode(sha2::Sha256::digest(std::fs::read(path).unwrap()))
}

/// A model call from tenant `id`, with a call permit.
fn request_as(id: &str) -> Request<Body> {
    Request::post("/openai/v1/responses")
        .header("authorization", "Bearer opaque-permit")
        .header("x-model-service-authorization", format!("Bearer {}", ingress(id)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"model":"gpt-test","input":"hello","stream":true,"max_output_tokens":12,"store":false}).to_string()))
        .unwrap()
}

async fn status(broker: &Broker, request: Request<Body>) -> StatusCode {
    broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

async fn readiness(broker: &Broker) -> (StatusCode, serde_json::Value) {
    let response = broker
        .clone()
        .router()
        .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

/// The readiness answer of a broker that loaded the file with digest `loaded`.
fn ready(
    loaded: &str,
    candidate: Option<&str>,
    accepted: Option<bool>,
) -> (StatusCode, serde_json::Value) {
    (
        StatusCode::OK,
        json!({"configuration_sha256": loaded, "candidate_sha256": candidate, "candidate_accepted": accepted}),
    )
}

/// Gives every tenant of `config` billing, so the tenant has a billing and a completion
/// outbox in `directory`, each with a receipt worker once the tenant is loaded.
fn with_billing(directory: &std::path::Path, config: &mut serde_json::Value) {
    for tenant in config["tenants"].as_array_mut().unwrap() {
        let id = tenant["tenant_id"].as_str().unwrap().to_owned();
        let authority = directory.join(format!("{id}.billing"));
        write_private(
            &authority,
            format!("{id}-billing-authority-{}", "y".repeat(32)).as_bytes(),
        );
        tenant["billing"] = json!({"url":format!("https://{REFUSED}/"),"ca_pem":TEST_CA,"authority_file":authority,"outbox_dir":directory.join(format!("{id}-billing"))});
    }
}

fn alive_tasks() -> usize {
    tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks()
}

const DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";

/// Admits a call from the fixture's tenant "one", loads a file of `tenants` while the
/// call's response streams, then lets the provider finish. The call streams to its end
/// and settles with the binding it was admitted with: the fixture's Studio, which the
/// file does not name.
async fn reload_during_a_call(tenants: &[&str]) -> (Fixture, tempfile::TempDir) {
    let mut f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let release = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let held = release.clone();
    let app = axum::Router::new().route(
        "/v1/responses",
        axum::routing::post(move || {
            let held = held.clone();
            async move {
                let stream = async_stream::stream! {
                    yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(DELTA.as_bytes()));
                    held.notified().await;
                    yield Ok(bytes::Bytes::from_static(TERMINAL.as_bytes()));
                };
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream),
                )
            }
        }),
    );
    let provider = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    only_tenant(&mut f.broker).connections[0].endpoint = format!("http://{address}/v1/responses");
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(directory.path(), &tenants_config(directory.path(), tenants));
    f.broker.reload(&path, &mut String::new());
    release.notify_one();
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        format!("{DELTA}{TERMINAL}")
    );
    assert_eq!(f.receipt().await["outcome"], "completed");
    provider.abort();
    (f, directory)
}

async fn claims(f: &Fixture) -> usize {
    f.studio
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/internal/models/claim")
        .count()
}

#[tokio::test]
async fn a_changed_valid_file_is_loaded_without_a_restart_and_spares_the_call_in_progress() {
    let (f, _directory) = reload_during_a_call(&["one", "two"]).await;
    // The new table admits both tenants, each with its new binding: a Studio that refuses
    // the connection.
    assert_eq!(
        status(&f.broker, request_as("one")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(&f.broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(claims(&f).await, 1);
}

#[tokio::test]
async fn a_removed_tenant_finishes_its_call_in_progress_and_is_unknown_after() {
    let (f, _directory) = reload_during_a_call(&["two"]).await;
    assert_eq!(
        status(&f.broker, request_as("one")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(&f.broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(claims(&f).await, 1);
}

/// Collects what the broker logs on this thread while it lives.
struct Logs {
    written: Arc<std::sync::Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}
struct LogWriter(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    fn capture() -> Self {
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || LogWriter(writer.clone()))
            .finish();
        Self {
            written,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }
    fn lines(&self, message: &str) -> Vec<String> {
        String::from_utf8(self.written.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains(message))
            .map(str::to_owned)
            .collect()
    }
}

#[tokio::test]
async fn a_rejected_file_keeps_the_running_table_and_is_logged_once_per_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut seen = loaded.clone();
    let logs = Logs::capture();
    // The file adds tenant "two" but names tenant "one" twice: the whole file is refused.
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    let one = config["tenants"][0].clone();
    config["tenants"].as_array_mut().unwrap().push(one);
    write_config(directory.path(), &config);
    let duplicate = digest(&path);
    for _ in 0..3 {
        broker.reload(&path, &mut seen);
    }
    assert_eq!(readiness(&broker).await, ready(&loaded, None, None));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    // Another rejected file is logged once more.
    write_private(&path, b"{\"tenants\":");
    let truncated = digest(&path);
    for _ in 0..3 {
        broker.reload(&path, &mut seen);
    }
    let rejected = logs.lines("configuration_rejected");
    assert_eq!(rejected.len(), 2, "{rejected:#?}");
    assert!(rejected[0].contains(&duplicate) && rejected[0].contains("duplicate tenant"));
    assert!(rejected[1].contains(&truncated) && rejected[1].contains("line 1 column 11"));
    // A valid file is loaded and logged with its digest and its tenant count.
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    broker.reload(&path, &mut seen);
    let installed = logs.lines("configuration_loaded");
    assert_eq!(installed.len(), 1, "{installed:#?}");
    assert!(installed[0].contains(&digest(&path)) && installed[0].contains("tenants=2"));
    let all = logs.lines("");
    assert!(
        all.iter()
            .all(|line| !line.contains("studio-authority") && !line.contains(&ingress("one"))),
        "{all:#?}"
    );
}

#[tokio::test]
async fn a_tenant_kept_by_a_reload_keeps_its_rate_window() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let broker = Broker::load(&path).unwrap();
    let mut seen = digest(&path);
    // A request without a call permit uses the rate window and is refused before Studio.
    for _ in 0..60 {
        let mut request = request_as("one");
        request.headers_mut().remove("authorization");
        assert_eq!(status(&broker, request).await, StatusCode::UNAUTHORIZED);
    }
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    broker.reload(&path, &mut seen);
    assert_eq!(broker.table().sha256, digest(&path));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test(start_paused = true)]
async fn readiness_reports_the_file_loaded_at_start_and_by_a_reload() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let broker = Broker::load(&path).unwrap();
    broker.watch(path.clone());
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
    // A file with no tenants is valid: it is loaded and the broker stays ready.
    write_config(directory.path(), &tenants_config(directory.path(), &[]));
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
    // The same tick judges a candidate beside the configuration file.
    let candidate = directory.path().join("candidate.json");
    write_private(
        &candidate,
        &serde_json::to_vec(&tenants_config(directory.path(), &["two"])).unwrap(),
    );
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert_eq!(
        readiness(&broker).await,
        ready(&digest(&path), Some(&digest(&candidate)), Some(true))
    );
}

/// Receipt workers deliver the outboxes of the table that holds their tenant. A reload
/// ends them: a removed tenant's for good, a kept tenant's in favour of the new table's.
#[tokio::test(start_paused = true)]
async fn a_reload_ends_the_receipt_workers_of_the_table_it_replaces() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    with_billing(directory.path(), &mut config);
    let idle = alive_tasks();
    let path = write_config(directory.path(), &config);
    let broker = Broker::load(&path).unwrap();
    // A completion and a billing worker for each tenant.
    assert_eq!(alive_tasks(), idle + 4);
    config["tenants"].as_array_mut().unwrap().remove(0);
    write_config(directory.path(), &config);
    broker.reload(&path, &mut String::new());
    assert_eq!(broker.table().sha256, digest(&path));
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert_eq!(alive_tasks(), idle + 2);
}

#[tokio::test]
async fn a_file_rewritten_while_it_is_read_loads_whole_or_not_at_all() {
    use std::io::Write;
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let old = std::fs::read(&path).unwrap();
    let new = serde_json::to_vec(&tenants_config(directory.path(), &["one", "two"])).unwrap();
    let broker = Broker::load(&path).unwrap();
    let mut seen = digest(&path);
    let tables = [
        (hex::encode(sha2::Sha256::digest(&old)), vec!["one"]),
        (hex::encode(sha2::Sha256::digest(&new)), vec!["one", "two"]),
    ];
    let loaded = |broker: &Broker| {
        let table = broker.table();
        let ids: Vec<_> = table.tenants.iter().map(|t| t.id.as_str()).collect();
        tables
            .iter()
            .position(|(sha256, tenants)| *sha256 == table.sha256 && *tenants == ids)
            .expect("the loaded table is one whole file")
    };
    // A file cut off halfway is refused.
    write_private(&path, &new[..new.len() / 2]);
    broker.reload(&path, &mut seen);
    assert_eq!(loaded(&broker), 0);
    // A writer rewrites the file in place, in two parts, while the broker reads it.
    let writer = std::thread::spawn({
        let path = path.clone();
        let (old, new) = (old.clone(), new.clone());
        move || {
            for _ in 0..200 {
                for bytes in [&old, &new] {
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&path)
                        .unwrap();
                    let (head, tail) = bytes.split_at(bytes.len() / 2);
                    file.write_all(head).unwrap();
                    std::thread::yield_now();
                    file.write_all(tail).unwrap();
                }
            }
        }
    });
    while !writer.is_finished() {
        broker.reload(&path, &mut seen);
        loaded(&broker);
    }
    writer.join().unwrap();
    broker.reload(&path, &mut seen);
    assert_eq!(loaded(&broker), 1);
}

#[tokio::test]
async fn a_candidate_is_judged_without_being_served_and_loads_once_promoted() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut seen = loaded.clone();
    let candidate = directory.path().join("candidate.json");
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    with_billing(directory.path(), &mut config);
    let bytes = serde_json::to_vec(&config).unwrap();
    write_private(&candidate, &bytes);
    let idle = alive_tasks();
    broker.judge(&candidate);
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&digest(&candidate)), Some(true))
    );
    // Accepted is not served: no receipt worker started, and its new tenant is unknown.
    assert_eq!(alive_tasks(), idle);
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    // Promotion writes the same bytes as the configuration file, which a reload loads.
    write_private(&path, &bytes);
    broker.reload(&path, &mut seen);
    broker.judge(&candidate);
    assert_eq!(
        readiness(&broker).await,
        ready(&digest(&candidate), Some(&digest(&candidate)), Some(true))
    );
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    std::fs::remove_file(&candidate).unwrap();
    broker.judge(&candidate);
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
}

#[tokio::test]
async fn a_refused_candidate_changes_nothing_and_is_logged_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let logs = Logs::capture();
    // The candidate adds tenant "two" but names tenant "one" twice.
    let candidate = directory.path().join("candidate.json");
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    let one = config["tenants"][0].clone();
    config["tenants"].as_array_mut().unwrap().push(one);
    write_private(&candidate, &serde_json::to_vec(&config).unwrap());
    let refused = digest(&candidate);
    for _ in 0..3 {
        broker.judge(&candidate);
    }
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&refused), Some(false))
    );
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    let rejected = logs.lines("candidate_rejected");
    assert_eq!(rejected.len(), 1, "{rejected:#?}");
    assert!(rejected[0].contains(&refused) && rejected[0].contains("duplicate tenant"));
    // A candidate that replaces it is judged again.
    write_private(
        &candidate,
        &serde_json::to_vec(&tenants_config(directory.path(), &["one", "two"])).unwrap(),
    );
    broker.judge(&candidate);
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&digest(&candidate)), Some(true))
    );
    assert_eq!(logs.lines("candidate_rejected").len(), 1);
    let all = logs.lines("");
    assert!(
        all.iter()
            .all(|line| !line.contains("studio-authority") && !line.contains(&ingress("one"))),
        "{all:#?}"
    );
}

#[tokio::test]
async fn a_candidate_is_read_with_the_private_bounded_rules() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let candidate = directory.path().join("candidate.json");
    let bytes = serde_json::to_vec(&tenants_config(directory.path(), &["one", "two"])).unwrap();
    write_private(&candidate, &bytes);
    std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o644)).unwrap();
    broker.judge(&candidate);
    assert_eq!(readiness(&broker).await, ready(&loaded, None, Some(false)));
    write_private(&candidate, &vec![b' '; 1024 * 1024 + 1]);
    broker.judge(&candidate);
    assert_eq!(readiness(&broker).await, ready(&loaded, None, Some(false)));
    write_private(&candidate, &bytes);
    broker.judge(&candidate);
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&digest(&candidate)), Some(true))
    );
}
