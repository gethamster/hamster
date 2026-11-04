//! Chief's tool definitions are the first bytes of every cached prompt. They come from
//! the actor's role, not live grants, so a grant change mid-conversation leaves them
//! byte-identical; the change is enforced when a tool is called instead.
use adam::{
    BoxError, ConnectionAuthError, RuntimeSandboxSession, SessionAuth, SessionContext, SessionInfo,
    SkillHandle, TokenResult, ToolAuthOptions, ToolAuthProvider, ToolContext, ToolError,
};
use adam_protocol::{SessionAuthContext, SessionTurn};
use axum::{Json, Router, routing::post};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use system_agent::capabilities::{Capabilities, ToolGroup};

const SECRET: &str = "synthetic-stable-tool-list-proof-not-a-credential";
const ORG: &str = "00000000-0000-4000-8000-000000000001";
const ACTOR: &str = "00000000-0000-4000-8000-000000000002";
const CONVERSATION: &str = "00000000-0000-4000-8000-000000000003";
const SESSION: &str = "stable-tool-list-root";
const ISSUER: &str = "https://identity.stable-tool-list.invalid";

/// Studio's principal, which the agent requires on every verified session.
fn studio() -> system_identity::Principal {
    system_identity::Principal::new(ISSUER, "stable-tool-list-studio").unwrap()
}

#[derive(Default)]
struct Peer {
    capabilities: Vec<String>,
    contexts: usize,
    executed: Vec<String>,
}
type SharedPeer = Arc<Mutex<Peer>>;

async fn operation(peer: SharedPeer, Json(body): Json<Value>) -> Json<Value> {
    let mut peer = peer.lock().unwrap();
    let capability = body["capability"].as_str().unwrap().to_owned();
    if capability != "context" {
        peer.executed.push(capability);
        return Json(json!({"ok":true}));
    }
    peer.contexts += 1;
    Json(json!({
        "organizationId":ORG, "actorId":ACTOR, "initiatingActorId":ACTOR,
        "conversationId":CONVERSATION, "audience":[ACTOR], "projectId":null,
        "resourceId":null, "policyRevision":1, "automationGrantId":null,
        "externalGrantId":null, "capabilities":peer.capabilities,
    }))
}

fn member() -> SessionAuthContext {
    serde_json::from_value(json!({"authenticator":"studio-service",
        "issuer":studio().issuer(), "subject":studio().subject(),
        "principalType":"service","principalId":studio().gateway_subject(),
        "attributes":{"studio_organization_id":ORG,"studio_conversation_id":CONVERSATION,
            "studio_actor_id":ACTOR}}))
    .unwrap()
}

fn chief_groups() -> Capabilities {
    Capabilities::new([
        ToolGroup::Orientation,
        ToolGroup::Organization,
        ToolGroup::Goals,
        ToolGroup::Artifacts,
        ToolGroup::Research,
        ToolGroup::Collaboration,
        ToolGroup::Delivery,
        ToolGroup::Releases,
        ToolGroup::Signals,
        ToolGroup::Routines,
        ToolGroup::Skills,
        ToolGroup::Connections,
    ])
}

/// The exact bytes a provider sees for the tools block, in resolver order.
async fn definitions(
    auth: &SessionAuthContext,
) -> (
    Vec<(String, String, Value)>,
    BTreeMap<String, Arc<adam::ToolDefinition>>,
) {
    let adam::DynamicToolResult::Map(tools) =
        system_agent::capabilities::native_tools(auth, SESSION, chief_groups(), None)
            .await
            .expect("Chief tool resolution")
    else {
        panic!("Chief resolves a named tool map");
    };
    let bytes = tools
        .iter()
        .map(|(name, tool)| {
            (
                name.clone(),
                tool.description.clone(),
                Value::Object(tool.input_schema.clone()),
            )
        })
        .collect();
    (bytes, tools)
}

struct Call {
    session: SessionInfo,
    abort: adam::CancelToken,
}
impl SessionContext for Call {
    fn session(&self) -> &SessionInfo {
        &self.session
    }
    fn get_sandbox(&self) -> BoxFuture<'_, Result<Arc<dyn RuntimeSandboxSession>, BoxError>> {
        Box::pin(async { Err("no sandbox in this proof".into()) })
    }
    fn get_skill(&self, _identifier: &str) -> Result<Box<dyn SkillHandle>, BoxError> {
        Err("no skills in this proof".into())
    }
}
impl ToolContext for Call {
    fn abort(&self) -> &adam::CancelToken {
        &self.abort
    }
    fn call_id(&self) -> &str {
        "stable-tool-list-call"
    }
    fn tool_name(&self) -> &str {
        "goals_list"
    }
    fn get_token(
        &self,
        _provider: ToolAuthProvider,
        _options: Option<ToolAuthOptions>,
    ) -> BoxFuture<'_, Result<TokenResult, ConnectionAuthError>> {
        unreachable!("Studio tools never request provider tokens")
    }
    fn require_auth(
        &self,
        _provider: ToolAuthProvider,
        _options: Option<ToolAuthOptions>,
    ) -> ToolError {
        unreachable!("Studio tools never request provider tokens")
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_grant_change_keeps_definitions_and_refuses_the_denied_call() {
    let peer: SharedPeer = Arc::new(Mutex::new(Peer {
        capabilities: [
            "workspace.orient",
            "workspace.context",
            "goals.list",
            "goals.get",
        ]
        .map(str::to_owned)
        .to_vec(),
        contexts: 0,
        executed: vec![],
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    // One current-thread test owns this binary's process environment.
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let key = |direction| system_identity::proof::SigningKey::derive(SECRET, direction).unwrap();
    let agent = system_identity::Principal::new(ISSUER, "stable-tool-list-agent").unwrap();
    for (name, value) in [
        (
            "SYSTEM_SERVICE_IDENTITY_FILE",
            identity.path.to_string_lossy().into_owned(),
        ),
        ("ADAM_STUDIO_TOOLS_URL", origin.clone()),
        ("ADAM_STUDIO_SERVICE_SECRET", SECRET.into()),
        ("ADAM_PUBLIC_URL", "http://localhost:17521/".into()),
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
            serde_json::to_string(&studio()).unwrap(),
        ),
    ] {
        // One current-thread test owns this binary's process environment.
        unsafe { std::env::set_var(name, value) };
    }
    let route = peer.clone();
    let router = Router::new().route(
        "/internal/agent/conversations/{id}/operations",
        post(move |body| operation(route.clone(), body)),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let auth = member();

    let (first, _) = definitions(&auth).await;
    assert!(first.iter().any(|(name, ..)| name == "goals_list"));
    // A member's grant for goals is withdrawn between two turns.
    peer.lock()
        .unwrap()
        .capabilities
        .retain(|cap| cap != "goals.list");
    let (second, tools) = definitions(&auth).await;
    assert_eq!(
        first, second,
        "a grant change must not change the cached tools block"
    );
    assert_eq!(
        peer.lock().unwrap().contexts,
        0,
        "session-start resolution needs no Studio call, so a transient failure cannot empty it"
    );

    let call = Arc::new(Call {
        session: SessionInfo {
            id: SESSION.into(),
            auth: SessionAuth {
                current: Some(auth.clone()),
                initiator: None,
            },
            turn: SessionTurn {
                id: "turn-2".into(),
                sequence: 2,
            },
            parent: None,
        },
        abort: Default::default(),
    });
    let adam::ToolExecution::Inline(execute) = &tools["goals_list"].execution else {
        panic!("Studio tools run inline");
    };
    let Err(error) = execute(json!({}), call).await else {
        panic!("a denied tool must not succeed");
    };
    let message = error.to_string();
    assert!(
        message.contains("goals_list") && message.contains("goals.list"),
        "the model learns which tool and permission are missing: {message}"
    );
    assert!(
        message.contains("Nothing was executed"),
        "the model learns the call had no effect: {message}"
    );
    assert!(
        peer.lock().unwrap().executed.is_empty(),
        "a denied call never reaches Studio's owning operation"
    );
    server.abort();
}
