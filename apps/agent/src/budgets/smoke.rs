//! The real signed native broker transport with a deterministic, local-only model.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

struct FixtureModel {
    sends: Arc<AtomicUsize>,
    finish: bool,
    fail: bool,
    verified: bool,
}
impl LanguageModel for FixtureModel {
    fn provider(&self) -> &str {
        "openai.responses"
    }
    fn model_id(&self) -> &str {
        "no-network-budget-fixture"
    }
    fn supports_strict_token_budget(&self) -> bool {
        true
    }
    fn count_input_tokens(&self, _: ModelRequest) -> BoxFuture<'_, ModelResult<u64>> {
        Box::pin(async { Ok(2) })
    }
    fn verified_terminal_usage(&self, _: &ModelStreamPart) -> Option<adam::model::ModelUsage> {
        self.verified.then_some(adam::model::ModelUsage {
            input_tokens: 2,
            cache_read_tokens: 30,
            cache_write_tokens: 4,
            output_tokens: 1,
            ..Default::default()
        })
    }
    fn stream_with_output_token_ceiling(
        &self,
        request: ModelRequest,
        _: u64,
    ) -> BoxFuture<'_, ModelResult<ModelStream>> {
        self.stream(request)
    }
    fn stream(&self, _: ModelRequest) -> BoxFuture<'_, ModelResult<ModelStream>> {
        self.sends.fetch_add(1, Ordering::SeqCst);
        let mut parts = vec![Ok(ModelStreamPart::TextDelta {
            id: "part".into(),
            delta: "local output".into(),
        })];
        if self.finish {
            parts.push(Ok(ModelStreamPart::Finish {
                finish_reason: adam::model::FinishReason::Stop,
                usage: Default::default(),
                provider_metadata: None,
            }));
        }
        if self.fail {
            parts.push(Err(error("synthetic provider disconnect")));
        }
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(parts)) as ModelStream) })
    }
}
/// Sets process environment for one test and restores the previous values when dropped.
struct Env(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl Env {
    fn set(values: &[(&'static str, String)]) -> Self {
        let previous = values
            .iter()
            .map(|(key, value)| {
                let old = std::env::var_os(key);
                unsafe {
                    std::env::set_var(key, value);
                }
                (*key, old)
            })
            .collect();
        Self(previous)
    }
}
impl Drop for Env {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}
/// Serializes all tests that mutate process-wide Studio env vars through `StudioEnvironment`.
static STUDIO_ENV_LOCK: std::sync::OnceLock<Arc<tokio::sync::Mutex<()>>> =
    std::sync::OnceLock::new();

/// The signing and service identity an agent test calls the Studio at `origin` with, restored
/// when dropped. The signing keys are derived from the service identity, so it is set first.
pub(crate) struct StudioEnvironment {
    /// The callback signing secret, for decoding what the agent sent.
    pub(crate) key: String,
    _signing: Env,
    _service: Env,
    _identity: crate::openshell::identity_fixture::IdentityFixture,
    /// Held last so Drop restores `_signing` and `_service` env vars before releasing the lock.
    _lock: tokio::sync::OwnedMutexGuard<()>,
}
impl StudioEnvironment {
    pub(crate) async fn start(origin: &str) -> Self {
        let lock = STUDIO_ENV_LOCK
            .get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
            .lock_owned()
            .await;
        let identity = crate::openshell::identity_fixture::IdentityFixture::start().await;
        let service = Env::set(&[(
            "SYSTEM_SERVICE_IDENTITY_FILE",
            identity.path.to_string_lossy().into_owned(),
        )]);
        let key = uuid::Uuid::new_v4().to_string().repeat(2);
        let mut environment = vec![
            ("ADAM_STUDIO_SERVICE_SECRET", key.clone()),
            ("ADAM_STUDIO_TOOLS_URL", origin.to_owned()),
            ("ADAM_PUBLIC_URL", "http://localhost:17521/".into()),
            (
                "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
                json!({"fixture":{"applicationId":"system-agent","revision":"budget-fixture"}})
                    .to_string(),
            ),
        ];
        environment.extend(crate::session_proof::test_environment(&key));
        Self {
            key,
            _signing: Env::set(&environment),
            _service: service,
            _identity: identity,
            _lock: lock,
        }
    }
}
#[derive(Default)]
struct Peer {
    calls: Mutex<Vec<Value>>,
    policy: Mutex<Value>,
    ceiling: AtomicU64,
    lose_settlement_reply: AtomicBool,
    revoked: AtomicBool,
}
fn settlements(peer: &Peer) -> Vec<Value> {
    peer.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c["capability"] == "budget.settle")
        .cloned()
        .collect()
}
fn auth() -> adam_protocol::SessionAuthContext {
    adam_protocol::SessionAuthContext {
        authenticator: "studio-service".into(),
        issuer: Some("studio".into()),
        principal_type: "service".into(),
        principal_id: "fixture".into(),
        subject: None,
        attributes: Default::default(),
    }
}
fn policy_value(kind: &str) -> Value {
    json!({"kind":kind,"budgetId":"8c1e02b1-0b0a-41f1-b134-e13a0e888bc8","connectionId":"c3b34820-e3b8-4c5a-8719-51e7da90a013","connectionRevision":1,"maxInputBytes":4096,"maxOutputBytes":4096,"maxTokens":100,"deadlineUnixMs":now_ms()+60_000})
}
fn client() -> StudioClient {
    let (_, principal) = crate::session_proof::receiver().unwrap();
    let auth = adam_protocol::SessionAuthContext {
        authenticator: "studio-service".into(),
        principal_type: "service".into(),
        principal_id: principal.gateway_subject(),
        issuer: Some(principal.issuer().into()),
        subject: Some(principal.subject().into()),
        attributes: [
            (
                "studio_organization_id".into(),
                adam_protocol::AuthAttributeValue::One(uuid::Uuid::nil().to_string()),
            ),
            (
                "studio_conversation_id".into(),
                adam_protocol::AuthAttributeValue::One(uuid::Uuid::nil().to_string()),
            ),
            (
                "studio_actor_id".into(),
                adam_protocol::AuthAttributeValue::One(uuid::Uuid::nil().to_string()),
            ),
        ]
        .into(),
    };
    StudioClient::from_session(&auth, "root").unwrap()
}
async fn run_model(
    peer: &Peer,
    policy: Value,
    finish: bool,
    fail: bool,
    verified: bool,
) -> (Vec<ModelResult<ModelStreamPart>>, usize) {
    peer.calls.lock().unwrap().clear();
    *peer.policy.lock().unwrap() = policy.clone();
    let sends = Arc::new(AtomicUsize::new(0));
    let model: SharedModel = Arc::new(FixtureModel {
        sends: sends.clone(),
        finish,
        fail,
        verified,
    });
    let timing = timing::Call::start(model.provider(), model.model_id(), None);
    let stream = metered_stream(
        client(),
        model,
        ModelRequest::new(vec![ModelMessage::user_text("all-context input")]),
        json!({"sessionId":"root","rootSessionId":"root","conversationId":"fixture"}),
        auth(),
        serde_json::from_value(policy).unwrap(),
        timing,
        crate::telemetry::inference::Observation::new("fixture", "fixture", &json!({})),
    )
    .await
    .unwrap();
    (stream.collect().await, sends.load(Ordering::SeqCst))
}
#[tokio::test(flavor = "current_thread")]
#[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
async fn native_byte_receipts_bound_streams_and_reconcile_lost_replies() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let environment = StudioEnvironment::start(&format!("http://{}", listener.local_addr()?)).await;
    let key = environment.key.clone();
    let peer = Arc::new(Peer::default());
    peer.ceiling.store(512, Ordering::SeqCst);
    let checked = peer.clone();
    let router=axum::Router::new().route("/internal/agent/broker",axum::routing::post(move |headers:axum::http::HeaderMap,axum::Json(body):axum::Json<Value>| {
        let peer=checked.clone(); let key=key.clone();
        async move {
            let claims = crate::session_proof::decode_callback(headers.get("x-system-broker-assertion").unwrap().to_str().unwrap(), std::str::from_utf8(key.as_bytes()).unwrap());
            assert_eq!(claims["capability"],body["capability"]);
            assert_eq!(claims["application_revision"],"budget-fixture");
            let capability=body["capability"].as_str().unwrap(); let args=&body["arguments"];
            let mut calls=peer.calls.lock().unwrap();
            let response=match capability {
                "budget.policy"=>peer.policy.lock().unwrap().clone(),
                "budget.reserve"=> { assert!(args["inputBytes"].as_u64().unwrap()>20); let p=peer.policy.lock().unwrap().clone(); json!({"callId":args["callId"],"outputTokens":10,"outputBytes":peer.ceiling.load(Ordering::SeqCst),"policy":p}) },
                "budget.settle"=>json!({"callId":args["callId"],"settled":args.get("inputTokens").is_some(),"bytesSettled":args.get("outputBytes").is_some(),"providerBudgetViolation":false}),
                _=>panic!("unexpected native capability"),
            };
            calls.push(body.clone());
            let lost=capability=="budget.settle" && peer.lose_settlement_reply.swap(false,Ordering::SeqCst);
            (if capability=="budget.policy" && peer.revoked.load(Ordering::SeqCst) { axum::http::StatusCode::FORBIDDEN } else if lost { axum::http::StatusCode::SERVICE_UNAVAILABLE } else { axum::http::StatusCode::OK },axum::Json(response))
        }
    }));
    let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (parts, sends) = run_model(&peer, policy_value("bounded_calls"), true, false, false).await;
    assert!(parts.iter().all(Result::is_ok));
    assert_eq!(sends, 1);
    let receipts = settlements(&peer);
    assert_eq!(
        receipts.len(),
        1,
        "bounded Finish must settle bytes without inventing token usage"
    );
    assert!(receipts[0]["arguments"].get("inputTokens").is_none());
    let bytes: usize = parts
        .iter()
        .map(|p| serde_json::to_vec(p.as_ref().unwrap()).unwrap().len())
        .sum();
    assert_eq!(receipts[0]["arguments"]["outputBytes"], bytes);
    peer.lose_settlement_reply.store(true, Ordering::SeqCst);
    let (parts, sends) = run_model(&peer, policy_value("bounded_calls"), true, false, false).await;
    assert!(parts.iter().all(Result::is_ok));
    assert_eq!(sends, 1);
    let receipts = settlements(&peer);
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[0], receipts[1]);
    let (parts, sends) = run_model(&peer, policy_value("strict_tokens"), true, false, false).await;
    assert_eq!(sends, 1);
    assert!(parts.last().unwrap().is_err());
    assert!(settlements(&peer).is_empty());
    let (parts, sends) = run_model(&peer, policy_value("strict_tokens"), true, false, true).await;
    assert_eq!(sends, 1);
    assert!(parts.iter().all(Result::is_ok));
    let receipts = settlements(&peer);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["arguments"]["inputTokens"], 36);
    assert_eq!(receipts[0]["arguments"]["cacheReadTokens"], 30);
    assert_eq!(receipts[0]["arguments"]["cacheWriteTokens"], 4);
    assert_eq!(receipts[0]["arguments"]["outputTokens"], 1);
    for (finish, fail) in [(false, false), (false, true)] {
        let (_, sends) = run_model(&peer, policy_value("bounded_calls"), finish, fail, false).await;
        assert_eq!(sends, 1);
        assert!(
            !peer
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c["capability"] == "budget.settle")
        );
    }
    peer.ceiling.store(1, Ordering::SeqCst);
    let (parts, sends) = run_model(&peer, policy_value("bounded_calls"), true, false, false).await;
    assert_eq!(sends, 1);
    assert!(parts[0].is_err());
    assert!(
        !peer
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c["capability"] == "budget.settle")
    );
    peer.ceiling.store(512, Ordering::SeqCst);
    peer.calls.lock().unwrap().clear();
    let original = policy_value("bounded_calls");
    *peer.policy.lock().unwrap() = original.clone();
    let model: SharedModel = Arc::new(FixtureModel {
        sends: Arc::new(AtomicUsize::new(0)),
        finish: true,
        fail: false,
        verified: false,
    });
    let timing = timing::Call::start(model.provider(), model.model_id(), None);
    let mut stream = metered_stream(
        client(),
        model,
        ModelRequest::new(vec![ModelMessage::user_text("drop before Finish")]),
        json!({"sessionId":"root"}),
        auth(),
        serde_json::from_value(original.clone())?,
        timing,
        crate::telemetry::inference::Observation::new("fixture", "fixture", &json!({})),
    )
    .await?;
    assert!(stream.next().await.unwrap().is_ok());
    drop(stream);
    assert!(settlements(&peer).is_empty());
    // The actual signed policy transport denies a revoked grant; the watchdog
    // fences the stream without issuing a byte refund or needing model tokens.
    peer.revoked.store(true, Ordering::SeqCst);
    let abort = adam::CancelToken::new();
    let _watch = watch(
        client(),
        "openai.responses".into(),
        "no-network-budget-fixture".into(),
        json!({"sessionId":"root"}),
        serde_json::from_value(original)?,
        abort.clone(),
    );
    tokio::time::timeout(Duration::from_secs(2), abort.cancelled()).await?;
    assert!(settlements(&peer).is_empty());
    serving.abort();
    Ok(())
}
