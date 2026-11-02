//! Public resolver → installed native wrapper → signed broker → loopback model HTTP.
//! One integration-test process owns the wrapper/environment; no real provider or state is used.
use adam::context::{ContextContainer, ContextReaderExt, SharedContext, keys::SESSION_KEY};
use adam::model::{
    DefaultModelResolver, EnvCredentials, ModelRequest, ModelResolver, ModelResult,
    ModelStreamPart, SharedModel, reference_for_id,
};
use adam::runtime::{self, BUNDLE_KEY, CompiledRuntimeAgentBundle};
use adam_protocol::{
    AuthAttributeValue, ModelMessage, SessionAuth, SessionAuthContext, SessionParent,
};
use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const ORGANIZATION: &str = "11111111-1111-4111-8111-111111111111";
const CONVERSATION: &str = "22222222-2222-4222-8222-222222222222";
const ACTOR: &str = "33333333-3333-4333-8333-333333333333";
const SECRET: &str = "synthetic-native-budget-boundary-secret-not-a-credential";
/// The agent's own principal, which signs its broker callbacks.
const AGENT_ISSUER: &str = "https://identity.native-budget.invalid";
const AGENT_SUBJECT: &str = "native-budget-agent";

fn agent_principal() -> system_identity::Principal {
    system_identity::Principal::new(AGENT_ISSUER, AGENT_SUBJECT).unwrap()
}

/// Studio's principal, which the agent requires on every verified session.
fn studio_principal() -> system_identity::Principal {
    system_identity::Principal::new(AGENT_ISSUER, "native-budget-studio").unwrap()
}

/// Directional proof keys, derived as the installation derives them.
fn proof_key(direction: &str) -> system_identity::proof::SigningKey {
    system_identity::proof::SigningKey::derive(SECRET, direction).unwrap()
}
#[path = "native_budget_boundary/completion.rs"]
mod completion;

struct Environment(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl Environment {
    fn set(values: &[(&'static str, String)]) -> Self {
        Self(
            values
                .iter()
                .map(|(key, value)| {
                    let old = std::env::var_os(key);
                    // This binary contains one current-thread test; mutation precedes spawning fixtures.
                    unsafe { std::env::set_var(key, value) };
                    (*key, old)
                })
                .collect(),
        )
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        adam::model::install_model_wrapper(None);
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}
fn policy(kind: &str) -> Value {
    json!({"kind":kind,"invocationId":"boundary-invocation","maxInputBytes":8192,
        "maxOutputBytes":8192,"maxTokens":100,"deadlineUnixMs":now_ms()+60_000})
}
fn auth() -> SessionAuthContext {
    SessionAuthContext {
        authenticator: "studio-service".into(),
        issuer: Some(studio_principal().issuer().into()),
        principal_type: "service".into(),
        principal_id: studio_principal().gateway_subject(),
        subject: Some(studio_principal().subject().into()),
        attributes: [
            ("studio_organization_id", ORGANIZATION),
            ("studio_conversation_id", CONVERSATION),
            ("studio_actor_id", ACTOR),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), AuthAttributeValue::One(v.into())))
        .collect(),
    }
}

// Typed public runtime data, rather than a private budget helper or a replacement model.
// The budget boundary consumes the runtime-selected node and native session lineage.
fn bundle(node_id: Option<&str>) -> Arc<CompiledRuntimeAgentBundle> {
    let sandbox = runtime::ResolvedSandboxDefinition {
        backend: None,
        bootstrap: None,
        on_session: None,
        description: None,
        inherits_parent: false,
        revalidation_key: None,
        source_hash: None,
        source: adam::source_ref::ModuleSourceRef::new("fixture:sandbox", "sandbox.rs"),
    };
    let workspace = || runtime::WorkspaceRuntimeSpec {
        root_entries: vec![],
    };
    let node = Arc::new(runtime::ResolvedRuntimeAgentNode {
        agent: runtime::ResolvedAgent {
            channels: vec![],
            config: None,
            connections: vec![],
            dynamic_connection_resolvers: vec![],
            dynamic_instructions_resolvers: vec![],
            dynamic_skill_resolvers: vec![],
            dynamic_tool_resolvers: vec![],
            metadata: runtime::ResolvedAgentMetadata {
                agent_root: "/synthetic-native-budget-fixture".into(),
                app_root: "/synthetic-native-budget-fixture".into(),
                diagnostics_summary: serde_json::from_value(json!({"errors":0,"warnings":0}))
                    .unwrap(),
            },
            instructions: vec![],
            sandbox: sandbox.clone(),
            workspace_resource_root: Default::default(),
            hooks: vec![],
            memories: vec![],
            skills: vec![],
            tools: vec![],
            workspace_spec: workspace(),
        },
        channels: vec![],
        hook_registry: Default::default(),
        node_id: node_id.unwrap_or("__root__").into(),
        sandbox_registry: runtime::RuntimeSandboxRegistry {
            sandbox: runtime::RuntimeRegisteredSandbox {
                definition: sandbox,
                workspace_resource_root: Default::default(),
                inheritance: None,
            },
        }
        .into(),
        source_id: None,
        subagent_registry: Default::default(),
        tool_registry: Default::default(),
        turn_agent: runtime::RuntimeTurnAgent {
            available_skills: vec![],
            id: "native-budget-fixture".into(),
            instructions: vec![],
            initial_messages: vec![],
            compaction_model: None,
            node_id: node_id.map(str::to_owned),
            output_schema: None,
            reasoning: None,
            tools: vec![],
            workspace_spec: workspace(),
            model: runtime::RuntimeTurnAgentModel::Static(
                reference_for_id("openai/native-budget-fixture").model,
            ),
        }
        .into(),
    });
    Arc::new(CompiledRuntimeAgentBundle {
        adapter_registry: Default::default(),
        compiled_artifacts_source: runtime::RuntimeCompiledArtifactsSource::bundled(),
        graph: runtime::ResolvedAgentGraphBundle {
            nodes_by_node_id: HashMap::from([(node.node_id.clone(), node.clone())]),
            root: node.clone(),
        },
        module_map: Default::default(),
        node_id: node_id.map(str::to_owned),
        node,
    })
}
fn context(
    node: Option<&str>,
    identity: Option<SessionAuthContext>,
    parent: Option<SessionParent>,
) -> SharedContext {
    let id = if parent.is_some() { "child" } else { "root" };
    let mut ctx = ContextContainer::new();
    ctx.set(&adam::context::SESSION_ID_KEY, id.to_string());
    ctx.set(&adam::context::AUTH_KEY, identity.clone());
    ctx.set(
        &SESSION_KEY,
        adam::context::keys::Session {
            session_id: id.into(),
            auth: SessionAuth {
                current: identity,
                ..Default::default()
            },
            parent,
            turn: adam_protocol::SessionTurn {
                id: "turn-1".into(),
                sequence: 1,
            },
        },
    );
    ctx.set(&BUNDLE_KEY, bundle(node));
    adam::context::share(ctx)
}
fn parent() -> SessionParent {
    SessionParent {
        call_id: "native-parent-call".into(),
        root_session_id: "root".into(),
        session_id: "root".into(),
        turn: adam_protocol::SessionTurn {
            id: "parent-turn".into(),
            sequence: 1,
        },
    }
}

struct Peer {
    policy: Value,
    calls: Vec<Value>,
    sends: Vec<Value>,
    reservations: usize,
    cap: usize,
    reservation: &'static str,
    settlement: &'static str,
}
impl Peer {
    fn reset(&mut self, policy: Value) {
        *self = Self {
            policy,
            calls: vec![],
            sends: vec![],
            reservations: 0,
            cap: usize::MAX,
            reservation: "valid",
            settlement: "valid",
        };
    }
}
type SharedPeer = Arc<Mutex<Peer>>;
fn calls(peer: &SharedPeer, capability: &str) -> Vec<Value> {
    peer.lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["capability"] == capability)
        .cloned()
        .collect()
}
async fn broker(
    peer: SharedPeer,
    headers: axum::http::HeaderMap,
    body: Value,
) -> impl IntoResponse {
    // Broker callbacks are Ed25519 proofs from the agent's callback key.
    let claims: Value = system_identity::proof::verify(
        headers["x-system-broker-assertion"].to_str().unwrap(),
        &proof_key("agent-to-system").public_key(),
        &agent_principal(),
        "studio-broker",
        now_ms() / 1000,
    )
    .unwrap();
    assert_eq!(claims["capability"], body["capability"]);
    assert_eq!(claims["application_revision"], "native-budget-boundary");
    assert_eq!(claims["application_id"], "system-agent");
    assert_eq!(claims["runtime_url"], "http://localhost:17521/");
    let mut peer = peer.lock().unwrap();
    peer.calls.push(body.clone());
    let args = &body["arguments"];
    let (status, result) = match body["capability"].as_str().unwrap() {
        "budget.policy" => (StatusCode::OK, peer.policy.clone()),
        "budget.reserve" => {
            assert!(matches!(
                (args["provider"].as_str(), args["modelId"].as_str()),
                (Some("gateway"), Some("openai/native-budget-fixture"))
                    | (Some("openai.chat"), Some("native-budget-fixture"))
            ));
            assert!(args["inputBytes"].as_u64().unwrap() > 0);
            assert_eq!(args["requestHash"].as_str().unwrap().len(), 64);
            if peer.reservations >= peer.cap || peer.reservation == "unknown" {
                (
                    StatusCode::FORBIDDEN,
                    json!({"error":"synthetic reservation unavailable"}),
                )
            } else {
                peer.reservations += 1;
                let mut reply = json!({"callId":args["callId"],"outputTokens":8,"outputBytes":4096,"policy":peer.policy});
                match peer.reservation {
                    "call" => reply["callId"] = json!("foreign-call"),
                    "invocation" => reply["policy"]["invocationId"] = json!("foreign-invocation"),
                    "kind" => reply["policy"]["kind"] = json!("unmetered"),
                    "deadline" => reply["policy"]["deadlineUnixMs"] = json!(1),
                    "zero" => reply["outputBytes"] = json!(0),
                    "oversize" => reply["outputBytes"] = json!(99999),
                    _ => {}
                }
                (StatusCode::OK, reply)
            }
        }
        "budget.settle" => {
            let mut reply = json!({"callId":args["callId"],"bytesSettled":true,"settled":args.get("inputTokens").is_some(),"providerBudgetViolation":false});
            match peer.settlement {
                "lost" => {
                    peer.settlement = "valid";
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error":"synthetic lost reply"})),
                    );
                }
                "call" => reply["callId"] = json!("foreign-call"),
                "bytes" => reply["bytesSettled"] = json!(false),
                "violation" => reply["providerBudgetViolation"] = json!(true),
                _ => {}
            }
            (StatusCode::OK, reply)
        }
        other => panic!("unexpected broker capability {other}"),
    };
    (status, Json(result))
}
async fn provider(
    peer: SharedPeer,
    headers: axum::http::HeaderMap,
    body: Value,
) -> impl IntoResponse {
    assert_eq!(headers["authorization"], "Bearer synthetic-loopback-key");
    peer.lock().unwrap().sends.push(body);
    (
        [("content-type", "text/event-stream")],
        concat!(
            "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"bounded output\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n",
            "data: [DONE]\n\n"
        ),
    )
}
async fn run(
    model: &SharedModel,
    ctx: SharedContext,
) -> anyhow::Result<Vec<ModelResult<ModelStreamPart>>> {
    run_request(
        model,
        ctx,
        ModelRequest::new(vec![ModelMessage::user_text("bounded public request")]),
    )
    .await
}
async fn run_request(
    model: &SharedModel,
    ctx: SharedContext,
    request: ModelRequest,
) -> anyhow::Result<Vec<ModelResult<ModelStreamPart>>> {
    adam::context::scoped(ctx, async {
        Ok(model.stream(request).await?.collect().await)
    })
    .await
}

async fn oversized_standard_options_are_fenced_before_reservation(
    model: &SharedModel,
    peer: &SharedPeer,
) {
    for header in [false, true] {
        peer.lock().unwrap().reset(policy("bounded_calls"));
        let mut request = ModelRequest::new(vec![ModelMessage::user_text("small prompt")]);
        if header {
            request
                .headers
                .insert("x-large-fixture".into(), "x".repeat(8192));
        } else {
            request.stop_sequences = Some(vec!["é\n".repeat(4096)]);
        }
        let result = run_request(model, context(None, Some(auth()), None), request).await;
        assert!(result.is_err(), "oversized option reached the provider");
        assert!(calls(peer, "budget.reserve").is_empty());
        assert!(calls(peer, "budget.settle").is_empty());
        assert!(peer.lock().unwrap().sends.is_empty());
    }
}
async fn denied(model: &SharedModel, ctx: SharedContext, peer: &SharedPeer) {
    match run(model, ctx).await {
        Err(_) => {}
        Ok(parts) => assert!(
            parts.iter().any(Result::is_err),
            "untrusted model call unexpectedly succeeded"
        ),
    }
    assert!(
        peer.lock().unwrap().sends.is_empty(),
        "preflight rejection sent provider HTTP"
    );
}

fn invalid_contexts() -> Vec<SharedContext> {
    let missing_bundle = context(None, Some(auth()), None);
    missing_bundle.lock().delete(&BUNDLE_KEY);
    let initiator_only = context(None, None, None);
    let mut session = initiator_only.lock().require(&SESSION_KEY).unwrap().clone();
    session.auth.initiator = Some(auth());
    initiator_only.lock().set(&SESSION_KEY, session);
    let bad_parent = SessionParent {
        root_session_id: "different-root".into(),
        ..parent()
    };
    vec![
        adam::context::share(ContextContainer::new()),
        missing_bundle,
        initiator_only,
        context(None, None, None),
        context(Some("subagents/undeclared"), Some(auth()), Some(parent())),
        context(Some("subagents/researcher"), Some(auth()), None),
        context(Some("subagents/researcher"), Some(auth()), Some(bad_parent)),
        context(None, Some(auth()), Some(parent())),
        context(
            None,
            Some(SessionAuthContext {
                authenticator: "model-input".into(),
                ..auth()
            }),
            None,
        ),
        context(
            None,
            Some(SessionAuthContext {
                principal_id: "forged-conversation".into(),
                ..auth()
            }),
            None,
        ),
    ]
}

async fn policy_and_reservation_rejections(model: &SharedModel, peer: &SharedPeer) {
    for kind in ["unknown-policy", "strict_tokens", "bounded_calls"] {
        let mut p = policy(kind);
        if kind == "bounded_calls" {
            p["deadlineUnixMs"] = json!(1)
        }
        peer.lock().unwrap().reset(p);
        denied(model, context(None, Some(auth()), None), peer).await;
        assert!(calls(peer, "budget.reserve").is_empty());
    }
    for mode in [
        "unknown",
        "call",
        "invocation",
        "kind",
        "deadline",
        "zero",
        "oversize",
    ] {
        peer.lock().unwrap().reset(policy("bounded_calls"));
        peer.lock().unwrap().reservation = mode;
        denied(model, context(None, Some(auth()), None), peer).await;
        assert_eq!(calls(peer, "budget.reserve").len(), 1, "{mode}");
        assert!(calls(peer, "budget.settle").is_empty());
    }
}

async fn root_and_specialist_receipts(
    model: &SharedModel,
    peer: &SharedPeer,
) -> anyhow::Result<()> {
    for node in [
        None,
        Some("__root__"),
        Some("subagents/researcher"),
        Some("subagents/product-author"),
        Some("subagents/architect"),
        Some("subagents/planner"),
        Some("subagents/delivery-steward"),
        Some("subagents/knowledge-curator"),
    ] {
        peer.lock().unwrap().reset(policy("bounded_calls"));
        let child = node.is_some_and(|n| n.starts_with("subagents/"));
        let parts = run(model, context(node, Some(auth()), child.then(parent))).await?;
        assert!(parts.iter().all(Result::is_ok));
        assert_eq!(peer.lock().unwrap().sends.len(), 1);
        let receipts = calls(peer, "budget.settle");
        assert_eq!(receipts.len(), 1);
        let expected_bytes: usize = parts
            .iter()
            .map(|p| serde_json::to_vec(p.as_ref().unwrap()).unwrap().len())
            .sum();
        assert_eq!(receipts[0]["arguments"]["outputBytes"], expected_bytes);
        let finish = parts
            .iter()
            .find_map(|p| match p {
                Ok(part @ ModelStreamPart::Finish { .. }) => Some(part),
                _ => None,
            })
            .unwrap();
        let usage = model
            .verified_terminal_usage(finish)
            .expect("real parser terminal usage must survive wrapper delegation");
        assert_eq!((usage.input_tokens, usage.output_tokens), (2, 1));
        assert_eq!(receipts[0]["arguments"]["inputTokens"], 2);
        assert_eq!(receipts[0]["arguments"]["outputTokens"], 1);
        let scope = &receipts[0]["arguments"]["scope"];
        assert_eq!(scope["organizationId"], ORGANIZATION);
        assert_eq!(scope["conversationId"], CONVERSATION);
        assert_eq!(scope["actorId"], ACTOR);
        if child {
            assert_eq!(scope["sessionId"], "child");
            assert_eq!(scope["rootSessionId"], "root");
            assert_eq!(scope["parentCallId"], "native-parent-call");
            assert_eq!(
                scope["specialist"],
                node.unwrap().trim_start_matches("subagents/")
            );
        } else {
            assert_eq!(scope["sessionId"], "root");
            assert!(scope.get("specialist").is_none());
        }
    }
    Ok(())
}

async fn shared_invocation_cap(model: &SharedModel, peer: &SharedPeer) -> anyhow::Result<()> {
    peer.lock().unwrap().reset(policy("bounded_calls"));
    peer.lock().unwrap().cap = 1;
    assert!(
        run(model, context(None, Some(auth()), None))
            .await?
            .iter()
            .all(Result::is_ok)
    );
    assert!(
        run(
            model,
            context(Some("subagents/researcher"), Some(auth()), Some(parent()))
        )
        .await
        .is_err()
    );
    assert_eq!(
        peer.lock().unwrap().sends.len(),
        1,
        "same invocation cap must cover root and specialist"
    );
    Ok(())
}

async fn terminal_reconciliation(model: &SharedModel, peer: &SharedPeer) -> anyhow::Result<()> {
    for mode in ["lost", "call", "bytes", "violation"] {
        peer.lock().unwrap().reset(policy("bounded_calls"));
        peer.lock().unwrap().settlement = mode;
        let parts = run(model, context(None, Some(auth()), None)).await?;
        assert_eq!(
            peer.lock().unwrap().sends.len(),
            1,
            "settlement must never resend provider HTTP"
        );
        let receipts = calls(peer, "budget.settle");
        if mode == "lost" {
            assert!(parts.iter().all(Result::is_ok));
            assert_eq!(receipts.len(), 2);
            assert_eq!(receipts[0], receipts[1]);
        } else {
            assert!(parts.last().unwrap().is_err());
            assert_eq!(receipts.len(), 1);
        }
    }
    peer.lock().unwrap().reset(policy("unmetered"));
    assert!(
        run(model, context(None, Some(auth()), None))
            .await?
            .iter()
            .all(Result::is_ok)
    );
    assert_eq!(peer.lock().unwrap().sends.len(), 1);
    assert!(calls(peer, "budget.reserve").is_empty());
    assert!(calls(peer, "budget.settle").is_empty());
    Ok(())
}

async fn foreign_or_malformed_safety_options_are_fenced(model: &SharedModel, peer: &SharedPeer) {
    for options in [
        json!({"openai":{"safetyIdentifier": "a".repeat(64)}}),
        json!({"openai":{"safetyIdentifier": "raw-personal-identity"}}),
        json!({"openai":{"safetyIdentifier": null}}),
        json!({"openai":{"safetyIdentifier": 123}}),
        json!({"openai":{"safetyIdentifier": {"url":"https://foreign.invalid/state"}}}),
        json!({"foreign":{"safetyIdentifier": adam_harness::provider_safety::invocation_owner_key(Some(&auth()))}}),
        json!({"openai":{"safetyIdentifier": adam_harness::provider_safety::invocation_owner_key(Some(&auth())), "previousResponseId":"foreign-state"}}),
    ] {
        peer.lock().unwrap().reset(policy("bounded_calls"));
        let mut request = ModelRequest::new(vec![ModelMessage::user_text("authorized request")]);
        request.provider_options = Some(serde_json::from_value(options).unwrap());
        assert!(
            run_request(model, context(None, Some(auth()), None), request)
                .await
                .is_err()
        );
        assert!(calls(peer, "budget.reserve").is_empty());
        assert!(peer.lock().unwrap().sends.is_empty());
    }
}

// The SDK injects this option from authenticated principal metadata during a real step.
// Direct model-boundary calls above intentionally do not synthesize harness behavior.
async fn authenticated_harness_preserves_owning_safety_identifier(
    origin: &str,
    peer: &SharedPeer,
) -> anyhow::Result<()> {
    use adam_harness::{
        CompactionConfig, HarnessSession, SessionAgent, ToolLoopHarness, ToolLoopHarnessConfig,
    };
    let identity = auth();
    let reference = reference_for_id("openai/native-budget-fixture");
    let ctx = context(None, Some(identity.clone()), None);
    ctx.lock().set(
        &adam::context::keys::STATIC_MODEL_REFERENCE_KEY,
        Some(reference.clone()),
    );
    let instance = adam::ModelInstance {
        provider: "openai".into(),
        model_id: "native-budget-fixture".into(),
        base_url: Some(format!("{origin}/v1")),
        api_key_env: Some("NATIVE_BOUNDARY_PROVIDER_KEY".into()),
        api: Some(adam::ModelApi::ChatCompletions),
        provider_options: None,
    };
    let resolver = Arc::new(DefaultModelResolver::new(EnvCredentials {
        extra: [(
            "NATIVE_BOUNDARY_PROVIDER_KEY".into(),
            "synthetic-loopback-key".into(),
        )]
        .into(),
        ..Default::default()
    }));
    let resolve = Arc::new(move |reference, _| {
        let resolver = resolver.clone();
        let instance = instance.clone();
        Box::pin(async move {
            resolver
                .resolve(&reference, Some(&instance))
                .await
                .map_err(|e| adam_harness::HarnessError::message(e.to_string()))
        }) as adam::BoxFuture<'static, adam_harness::HarnessResult<SharedModel>>
    });
    let config = ToolLoopHarnessConfig::new(
        adam_protocol::RunMode::Conversation,
        Default::default(),
        resolve,
    );
    let session = HarnessSession {
        session_id: "root".into(),
        continuation_token: "native-budget-boundary".into(),
        agent: SessionAgent {
            model_reference: Some(reference),
            ..Default::default()
        },
        compaction: CompactionConfig {
            threshold: 100_000,
            recent_window_size: 10,
            ..Default::default()
        },
        ..Default::default()
    };
    peer.lock().unwrap().reset(policy("bounded_calls"));
    let result = adam::context::scoped(ctx, async {
        ToolLoopHarness::new(config)
            .run_step(
                session,
                Some(adam_protocol::StepInput {
                    message: Some(adam_protocol::UserContent::Text(
                        "Run the authorized nightly step".into(),
                    )),
                    ..Default::default()
                }),
            )
            .await
    })
    .await?;
    assert_eq!(
        peer.lock().unwrap().sends.len(),
        1,
        "authenticated native harness must reach the provider after budget reservation; {:?}",
        result.next
    );
    assert_eq!(calls(peer, "budget.reserve").len(), 1);
    assert_eq!(calls(peer, "budget.settle").len(), 1);
    let sent = peer.lock().unwrap().sends[0].clone();
    let expected = adam_harness::provider_safety::invocation_owner_key(Some(&identity));
    assert_eq!(sent["safetyIdentifier"], expected);
    let serialized = serde_json::to_string(&sent)?;
    assert!(!serialized.contains(&identity.principal_id));
    assert!(!serialized.contains(ACTOR));
    for receipt in calls(peer, "budget.reserve") {
        assert!(receipt["arguments"].get("providerOptions").is_none());
        assert_eq!(
            receipt["arguments"]["requestHash"].as_str().unwrap().len(),
            64
        );
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn installed_native_budget_boundary_fences_real_resolver_http_and_receipts()
-> anyhow::Result<()> {
    let peer = Arc::new(Mutex::new(Peer {
        policy: policy("bounded_calls"),
        calls: vec![],
        sends: vec![],
        reservations: 0,
        cap: usize::MAX,
        reservation: "valid",
        settlement: "valid",
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    // The broker client authenticates with the installation's service identity.
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let _environment=Environment::set(&[
        ("SYSTEM_SERVICE_IDENTITY_FILE",identity.path.to_string_lossy().into_owned()),
        ("ADAM_STUDIO_TOOLS_URL",origin.clone()),("ADAM_STUDIO_SERVICE_SECRET",SECRET.into()),
        ("ADAM_PUBLIC_URL","http://localhost:17521/".into()),
        ("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",json!({ORGANIZATION:{"applicationId":"system-agent","revision":"native-budget-boundary"}}).to_string()),
        // System and agent keys are separate since root keys left agent runtimes.
        ("SYSTEM_SESSION_VERIFY_KEY",proof_key("system-to-agent").public_key()),
        ("SYSTEM_CALLBACK_SIGNING_KEY",proof_key("agent-to-system").encoded_seed()),
        ("SYSTEM_AGENT_PRINCIPAL",serde_json::to_string(&agent_principal()).unwrap()),
        ("SYSTEM_SESSION_PRINCIPAL",serde_json::to_string(&studio_principal()).unwrap()),
    ]);
    let broker_peer = peer.clone();
    let provider_peer = peer.clone();
    let router = Router::new()
        .route(
            "/internal/agent/broker",
            post(move |headers, Json(body)| broker(broker_peer.clone(), headers, body)),
        )
        .route(
            &format!("/internal/agent/conversations/{CONVERSATION}/operations"),
            post(completion::operation),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers, Json(body)| provider(provider_peer.clone(), headers, body)),
        );
    let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    system_agent::budgets::install();
    let resolver = DefaultModelResolver::new(EnvCredentials {
        gateway_api_key: Some("synthetic-loopback-key".into()),
        gateway_base_url: Some(origin.clone() + "/v1"),
        ..Default::default()
    });
    let model = resolver
        .resolve(&reference_for_id("openai/native-budget-fixture"), None)
        .await?;
    assert_eq!(model.provider(), "gateway");
    assert_eq!(model.model_id(), "openai/native-budget-fixture");
    assert!(!model.is_mock());
    let unscoped = model.stream(ModelRequest::new(vec![])).await;
    assert!(
        peer.lock().unwrap().sends.is_empty(),
        "unscoped public resolver call sent provider HTTP"
    );
    assert!(unscoped.is_err());
    assert!(peer.lock().unwrap().calls.is_empty());
    assert!(peer.lock().unwrap().sends.is_empty());
    let mock = DefaultModelResolver::new(EnvCredentials {
        mock_authored_models: true,
        ..Default::default()
    })
    .resolve(&reference_for_id("openai/public-mock-identity"), None)
    .await?;
    assert!(
        mock.is_mock(),
        "wrapper must preserve true SDK mock identity"
    );
    for invalid in invalid_contexts() {
        denied(&model, invalid, &peer).await;
        assert!(peer.lock().unwrap().calls.is_empty());
    }
    policy_and_reservation_rejections(&model, &peer).await;
    oversized_standard_options_are_fenced_before_reservation(&model, &peer).await;
    root_and_specialist_receipts(&model, &peer).await?;
    shared_invocation_cap(&model, &peer).await?;
    terminal_reconciliation(&model, &peer).await?;
    authenticated_harness_preserves_owning_safety_identifier(&origin, &peer).await?;
    foreign_or_malformed_safety_options_are_fenced(&model, &peer).await;
    completion::accepted_finish_closes_without_another_reservation(&model, &peer).await?;
    serving.abort();
    Ok(())
}
