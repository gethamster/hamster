//! An outside agent reaches no model until Studio said yes for its session. A failed check ends
//! only that turn: the session stays open and the next message asks Studio again. Chief's own
//! definition and its `session.started` hook run in a real session against a loopback Studio.
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adam_channel::adapter::ChannelAdapter;
use adam_channel::runtime::{RunInput, RunInputMessage, Runtime};
use adam_compiler::source_graph::ProgrammaticAgentModule;
use adam_model::mock_authored::MockAuthoredModel;
use adam_model::{LanguageModel, ModelRequest, ModelResult, ModelStream};
use adam_protocol::{
    DeliverPayload, RunMode, SendCommand, SessionAuthContext, SessionCommand, UserContent,
};
use adam_test_runtime::{TestApp, TestRuntime, TestSession};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, http::StatusCode, routing::post};
use serde_json::{Value, json};
use system_agent::external_native::NotAdmitted;

#[path = "../agent/hooks/external_native.rs"]
mod hook;

const SECRET: &str = "synthetic-outside-agent-proof-not-a-credential";
const ISSUER: &str = "https://identity.outside-agent.invalid";
const ORG: &str = "00000000-0000-4000-8000-000000000001";
const ACTOR: &str = "00000000-0000-4000-8000-000000000002";
const CONVERSATION: &str = "00000000-0000-4000-8000-000000000003";
const GRANT: &str = "00000000-0000-4000-8000-000000000004";
/// A turn that takes longer hangs.
const TURN_LIMIT: Duration = Duration::from_secs(20);
const PROJECT: &str = "00000000-0000-4000-8000-000000000005";

fn studio() -> system_identity::Principal {
    system_identity::Principal::new(ISSUER, "outside-agent-studio").unwrap()
}

/// The status Studio answers the check with, and what it was asked.
#[derive(Default)]
struct Studio {
    answer: AtomicU16,
    checks: AtomicUsize,
    capabilities: Mutex<Vec<String>>,
}

impl Studio {
    fn admit(&self, body: &Value) -> Response {
        self.checks.fetch_add(1, Ordering::SeqCst);
        let status = StatusCode::from_u16(self.answer.load(Ordering::SeqCst)).unwrap();
        if status != StatusCode::OK {
            return (status, Json(json!({"error": "database at 10.0.0.7"}))).into_response();
        }
        Json(json!({
            "conversationId": CONVERSATION, "rootSessionId": body["sessionId"],
            "organizationId": ORG, "actorId": ACTOR, "projectId": PROJECT,
            "externalGrantId": GRANT, "principalId": studio().gateway_subject(),
            "attributes": {
                "studio_actor_id": ACTOR, "studio_organization_id": ORG,
                "studio_conversation_id": CONVERSATION, "studio_external_grant_id": GRANT,
                "browser_tenant_id": ORG, "browser_project_id": PROJECT,
            },
        }))
        .into_response()
    }

    fn operation(&self, body: &Value) -> Value {
        let capability = body["capability"].as_str().unwrap_or_default().to_owned();
        self.capabilities.lock().unwrap().push(capability.clone());
        match capability.as_str() {
            "context" => json!({
                "organizationId": ORG, "actorId": ACTOR, "initiatingActorId": ACTOR,
                "conversationId": CONVERSATION, "audience": [ACTOR], "projectId": PROJECT,
                "resourceId": null, "policyRevision": 1, "projectFiles": 0,
                "externalGrantId": GRANT, "capabilities": ["workspace.orient"],
            }),
            "model.selection" => json!({"selection": null}),
            _ => json!({"ok": true}),
        }
    }
}

/// The authored mock model, counting its calls.
struct CountingModel(Arc<AtomicUsize>);

impl LanguageModel for CountingModel {
    fn provider(&self) -> &str {
        "counting"
    }
    fn model_id(&self) -> &str {
        "counting"
    }
    fn is_mock(&self) -> bool {
        true
    }
    fn stream(
        &self,
        request: ModelRequest,
    ) -> futures::future::BoxFuture<'_, ModelResult<ModelStream>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { MockAuthoredModel::new("counting").stream(request).await })
    }
}

struct Case {
    studio: Arc<Studio>,
    calls: Arc<AtomicUsize>,
    runtime: TestRuntime,
    session: Option<TestSession>,
}

fn outside_agent() -> SessionAuthContext {
    serde_json::from_value(json!({
        "authenticator": "external-agent", "principalType": "user", "principalId": ACTOR,
        "subject": ACTOR,
        "attributes": {
            "agent_connection_id": GRANT, "browser_tenant_id": ORG,
            "browser_project_id": PROJECT, "agent_client_id": "outside-agent-test",
        },
    }))
    .unwrap()
}

impl Case {
    async fn start(name: &str, studio: Arc<Studio>) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = ProgrammaticAgentModule::default_export("hooks/external_native.rs", || {
            Ok(hook::__adam_default())
        });
        let chief = system_agent::execution::chief_definition("Outside agent proof.");
        let app = TestApp::named(name)
            .with_agent(chief)
            .with_model(Arc::new(CountingModel(calls.clone())))
            .with_module(gate);
        studio.checks.store(0, Ordering::SeqCst);
        Self {
            studio,
            calls,
            runtime: TestRuntime::start(app).await,
            session: None,
        }
    }

    /// Sends one message while Studio answers the check with `status`, and returns its turn.
    async fn message(&mut self, status: u16) -> Vec<Value> {
        self.studio.answer.store(status, Ordering::SeqCst);
        let before = self.studio.checks.load(Ordering::SeqCst);
        let text = UserContent::text("Hello.");
        if let Some(session) = &self.session {
            let send = SendCommand {
                auth: Some(Some(outside_agent())),
                payload: DeliverPayload {
                    message: Some(text),
                    ..Default::default()
                },
                ..Default::default()
            };
            self.runtime
                .runtime
                .dispatch_session(&session.session_id, SessionCommand::Send(send))
                .await
                .expect("the session takes the message");
        } else {
            let input = RunInput::new(
                ChannelAdapter::bare("http"),
                Some(outside_agent()),
                RunInputMessage {
                    message: Some(text),
                    ..Default::default()
                },
                RunMode::Conversation,
            );
            self.session = Some(self.runtime.create_session(input).await);
        }
        let session = self.session.as_mut().unwrap();
        let id = session.session_id.clone();
        let Ok(events) = tokio::time::timeout(TURN_LIMIT, session.next_turn()).await else {
            let log = self.runtime.event_log(&id).await;
            panic!("the turn did not end: {log:#?}");
        };
        assert!(
            self.studio.checks.load(Ordering::SeqCst) > before,
            "each message asks Studio until it said yes"
        );
        events
    }

    /// Only one test runtime may be alive in a process.
    async fn end(self) {
        self.runtime.shutdown().await;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// The turn failed with this plain text, no model was called, and the session waits.
    fn assert_not_admitted(&self, events: &[Value], reason: NotAdmitted) {
        let last = events.last().unwrap();
        assert_eq!(last["type"], "session.waiting", "{events:#?}");
        let failed = events.iter().find(|e| e["type"] == "turn.failed").unwrap();
        assert_eq!(failed["data"]["code"], "MODEL_SELECTION_FAILED");
        assert_eq!(failed["data"]["message"], reason.to_string());
        let text = Value::from(events.to_vec()).to_string();
        for word in ["administrator", "interrupted", "10.0.0.7"] {
            assert!(!text.contains(word), "{word}: {text}");
        }
        assert_eq!(self.calls(), 0);
    }

    fn assert_answered(&self, events: &[Value]) {
        assert!(
            events.iter().any(|e| e["type"] == "message.completed"),
            "{events:#?}"
        );
        assert_eq!(events.last().unwrap()["type"], "session.waiting");
        assert_eq!(self.calls(), 1);
    }
}

async fn serve() -> (Arc<Studio>, system_identity::test_util::IdentityFixture) {
    let studio = Arc::new(Studio::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let key = |way| system_identity::proof::SigningKey::derive_p384(SECRET, way).unwrap();
    let agent = system_identity::Principal::new(ISSUER, "outside-agent-agent").unwrap();
    let execution = json!({ORG: {"applicationId": "system-agent", "revision": "test"}});
    for (name, value) in [
        (
            "SYSTEM_SERVICE_IDENTITY_FILE",
            identity.path.to_string_lossy().into_owned(),
        ),
        ("ADAM_STUDIO_TOOLS_URL", origin),
        ("ADAM_STUDIO_SERVICE_SECRET", SECRET.into()),
        ("ADAM_PUBLIC_URL", "http://localhost:17521/".into()),
        (
            "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
            execution.to_string(),
        ),
        (
            "SYSTEM_SESSION_VERIFY_KEY",
            key("system-to-agent").public_key(),
        ),
        (
            "SYSTEM_CALLBACK_SIGNING_KEY",
            key("agent-to-system").encoded_seed(),
        ),
        (
            "SYSTEM_AGENT_PRINCIPAL",
            serde_json::to_string(&agent).unwrap(),
        ),
        (
            "SYSTEM_SESSION_PRINCIPAL",
            serde_json::to_string(&self::studio()).unwrap(),
        ),
    ] {
        // This binary has one test, and nothing else reads the environment yet.
        unsafe { std::env::set_var(name, value) };
    }
    let (check, broker, operations) = (studio.clone(), studio.clone(), studio.clone());
    let router = Router::new()
        .route(
            "/internal/agent/external-native/admit",
            post(move |Json(body): Json<Value>| async move { check.admit(&body) }),
        )
        .route(
            "/internal/agent/broker",
            post(move |Json(body): Json<Value>| async move { Json(broker.operation(&body)) }),
        )
        .route(
            "/internal/agent/conversations/{id}/operations",
            post(move |Json(body): Json<Value>| async move { Json(operations.operation(&body)) }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (studio, identity)
}

/// An unoptimized session step needs more stack than a test thread has.
const STACK: usize = 16 << 20;

#[test]
fn no_model_runs_until_studio_says_yes_and_the_session_stays_open() {
    let proof = std::thread::Builder::new().stack_size(STACK).spawn(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(STACK)
            .enable_all()
            .build()
            .unwrap()
            .block_on(all_cases());
    });
    proof.unwrap().join().unwrap();
}

async fn all_cases() {
    let (studio, _identity) = serve().await;

    let mut refused = Case::start("outside-refused", studio.clone()).await;
    let events = refused.message(403).await;
    refused.assert_not_admitted(&events, NotAdmitted::Refused);
    refused.end().await;

    let mut unanswered = Case::start("outside-server-error", studio.clone()).await;
    let events = unanswered.message(503).await;
    unanswered.assert_not_admitted(&events, NotAdmitted::CheckFailed);
    unanswered.end().await;

    let mut then_yes = Case::start("outside-error-then-yes", studio.clone()).await;
    let events = then_yes.message(503).await;
    then_yes.assert_not_admitted(&events, NotAdmitted::CheckFailed);
    let events = then_yes.message(200).await;
    then_yes.assert_answered(&events);
    then_yes.end().await;

    let mut then_no = Case::start("outside-error-then-refusal", studio).await;
    let events = then_no.message(503).await;
    then_no.assert_not_admitted(&events, NotAdmitted::CheckFailed);
    let events = then_no.message(403).await;
    then_no.assert_not_admitted(&events, NotAdmitted::Refused);
    then_no.end().await;
}
