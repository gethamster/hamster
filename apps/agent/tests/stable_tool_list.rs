//! Chief's tool definitions are the first bytes of every cached prompt. They come from
//! the actor's role, not live grants, so a grant change mid-conversation leaves them
//! byte-identical; the change is enforced when a tool is called instead. The same
//! Studio callback fixture checks knowledge search against a sandbox working copy.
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
    policy: i64,
    executed: Vec<String>,
    knowledge: Vec<Value>,
    /// Knowledge pages name the access rules they were read under, as Studio's do.
    names_policy: bool,
    /// The access rules move again before each of this many further pages is answered.
    moves: usize,
    /// Whether this person lost the project: Studio refuses every call.
    refused: bool,
    /// Pages that sent the whole index again.
    full_reads: usize,
}
type SharedPeer = Arc<Mutex<Peer>>;

async fn operation(peer: SharedPeer, Json(body): Json<Value>) -> axum::response::Response {
    use axum::response::IntoResponse;
    if peer.lock().unwrap().refused {
        let refusal = json!({"error":"You do not have access to this action."});
        return (axum::http::StatusCode::FORBIDDEN, Json(refusal)).into_response();
    }
    answer(peer, &body).into_response()
}

fn answer(peer: SharedPeer, body: &Value) -> Json<Value> {
    let mut peer = peer.lock().unwrap();
    let capability = body["capability"].as_str().unwrap().to_owned();
    if capability == "knowledge.read" {
        use base64::Engine;
        let args = &body["arguments"];
        if let Some(ids) = args.get("visible") {
            let ids = ids.as_array().unwrap().iter();
            let readable = ids.filter(|id| peer.knowledge.iter().any(|file| file["id"] == **id));
            return Json(json!({"visible":readable.collect::<Vec<_>>()}));
        }
        if peer.moves > 0 {
            peer.moves -= 1;
            peer.policy += 1;
        }
        let mut files = Vec::new();
        if args["changes"]["version"].is_null() {
            peer.full_reads += 1;
            for file in &peer.knowledge {
                files.push(json!({"id":file["id"],"path":file["path"],"offset":0,"complete":true,"data":base64::engine::general_purpose::STANDARD.encode(file["content"].as_str().unwrap())}));
            }
        }
        let mut page =
            json!({"version":1,"revision":"prefix-proof", "files":files,"gone":[], "next":null});
        if peer.names_policy {
            page["policyRevision"] = json!(peer.policy);
        }
        return Json(page);
    }
    if capability != "context" {
        peer.executed.push(capability);
        return Json(json!({"ok":true}));
    }
    peer.contexts += 1;
    Json(json!({
        "organizationId":ORG, "actorId":ACTOR, "initiatingActorId":ACTOR,
        "conversationId":CONVERSATION, "audience":[ACTOR], "projectId":ORG,
        "resourceId":null, "policyRevision":peer.policy,"projectFiles":1,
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
        ToolGroup::Signals,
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
        system_agent::capabilities::native_tools(auth, SESSION, chief_groups())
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
    sandbox: Option<Arc<dyn RuntimeSandboxSession>>,
}
impl SessionContext for Call {
    fn session(&self) -> &SessionInfo {
        &self.session
    }
    fn get_sandbox(&self) -> BoxFuture<'_, Result<Arc<dyn RuntimeSandboxSession>, BoxError>> {
        Box::pin(async {
            self.sandbox
                .clone()
                .ok_or_else(|| "no sandbox in this proof".into())
        })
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
        "people_list"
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
async fn chief_tools_keep_definitions_enforce_grants_and_filter_knowledge_search() {
    let state = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("SYSTEM_AGENT_STATE_DIR", state.path()) };
    let peer: SharedPeer = Arc::new(Mutex::new(Peer {
        capabilities: [
            "workspace.orient",
            "workspace.context",
            "people.list",
            "goals.get",
        ]
        .map(str::to_owned)
        .to_vec(),
        policy: 1,
        ..Default::default()
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    // One current-thread test owns this binary's process environment.
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let key =
        |direction| system_identity::proof::SigningKey::derive_p384(SECRET, direction).unwrap();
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
    assert!(first.iter().any(|(name, ..)| name == "people_list"));
    // A member's grant for the people directory is withdrawn between two turns.
    peer.lock()
        .unwrap()
        .capabilities
        .retain(|cap| cap != "people.list");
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
        sandbox: None,
    });
    let adam::ToolExecution::Inline(execute) = &tools["people_list"].execution else {
        panic!("Studio tools run inline");
    };
    let Err(error) = execute(json!({}), call).await else {
        panic!("a denied tool must not succeed");
    };
    let message = error.to_string();
    assert!(
        message.contains("people_list") && message.contains("people.list"),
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
    knowledge_search_filters_prefix_in_execute(&peer, &auth).await;
    a_lookup_reads_the_access_again_when_the_rules_move_mid_turn(&peer, &auth).await;
    server.abort();
}

// Exercise the real knowledge_files entrypoint against a Studio HTTP fixture and a
// sandbox working copy, so accepting prefix in the schema alone cannot pass this proof.
async fn knowledge_search_filters_prefix_in_execute(peer: &SharedPeer, auth: &SessionAuthContext) {
    let file = |path: &str, content: &str| {
        json!({
            "id":uuid::Uuid::new_v4(), "path":path, "content":content,
        })
    };
    {
        let mut peer = peer.lock().unwrap();
        peer.capabilities = vec![
            "knowledge.read".into(),
            "knowledge.publish".into(),
            "knowledge.draft".into(),
        ];
        peer.knowledge = vec![
            file("decisions/routing.md", "Match this route"),
            file("notes/routing.md", "Match this route too"),
            file("decisions/unrelated.md", "Other content"),
        ];
    }
    let sandbox = Arc::new(KnowledgeSandbox::default());
    let call = Call {
        session: SessionInfo {
            id: SESSION.into(),
            auth: SessionAuth {
                current: Some(auth.clone()),
                initiator: None,
            },
            turn: SessionTurn {
                id: "search".into(),
                sequence: 3,
            },
            parent: None,
        },
        abort: Default::default(),
        sandbox: Some(sandbox.clone()),
    };
    let client = system_agent::client::StudioClient::from_session(auth, SESSION).unwrap();
    for (prefix, expected) in [
        (Some("decisions/"), vec!["decisions/routing.md"]),
        (None, vec!["decisions/routing.md", "notes/routing.md"]),
        (Some("missing/"), vec![]),
    ] {
        let input = serde_json::from_value(json!({
            "action":"search", "query":"ROUTE", "prefix":prefix,
        }))
        .unwrap();
        let result = system_agent::knowledge_files::execute(client.clone(), &call, input)
            .await
            .unwrap();
        let actual: Vec<_> = result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(actual, expected, "prefix={prefix:?}");
    }
    assert!(
        sandbox
            .0
            .lock()
            .unwrap()
            .keys()
            .all(|p| !p.starts_with("/workspace/knowledge/"))
    );
    let id = peer.lock().unwrap().knowledge[0]["id"].clone();
    // A document this reader cannot see reads like one that does not exist, and none of its
    // text comes with the answer.
    let absent = |read: &Value, texts: &[&str]| {
        assert_eq!(read["files"], json!([]), "{read}");
        assert_eq!(read["missing"]["paths"], json!([id]), "{read}");
        for text in texts {
            assert!(!read.to_string().contains(text), "{read}");
        }
    };
    let execute = |args| {
        system_agent::knowledge_files::execute(
            client.clone(),
            &call,
            serde_json::from_value(args).unwrap(),
        )
    };
    let glob = execute(json!({"action":"glob","query":"**/routing.md"}))
        .await
        .unwrap();
    assert_eq!(glob["matches"].as_array().unwrap().len(), 2);
    let grep = execute(json!({"action":"grep","query":"^Match.*too$"}))
        .await
        .unwrap();
    assert_eq!(grep["matches"][0]["path"], "notes/routing.md");
    // Same published revision. Only the access policy changed. Neither an old
    // path nor a search result can reveal the hidden document. Restoring access
    // must make it searchable again without anyone editing the file.
    let hidden = {
        let mut p = peer.lock().unwrap();
        p.policy += 1;
        p.knowledge.remove(0)
    };
    let gone = execute(json!({"action":"read","paths":[id]}))
        .await
        .unwrap();
    absent(&gone, &["Match this route"]);
    let find = json!({"action":"search","query":"route","prefix":"decisions/"});
    assert_eq!(execute(find.clone()).await.unwrap()["matches"], json!([]));
    {
        let mut p = peer.lock().unwrap();
        p.policy += 1;
        p.knowledge.push(hidden);
    }
    assert_eq!(execute(find).await.unwrap()["matches"][0]["id"], id);
    assert_eq!(
        execute(json!({"action":"read","paths":[id]}))
            .await
            .unwrap()["files"][0]["content"],
        "Match this route"
    );
    execute(
        json!({"action":"edit","path":"decisions/routing.md","id":id,"content":"Private revision"}),
    )
    .await
    .unwrap();
    let read = execute(json!({"action":"read","paths":[id]}))
        .await
        .unwrap();
    assert_eq!(read["files"][0]["content"], "Private revision");
    let matches = execute(json!({"action":"search","query":"route"}))
        .await
        .unwrap();
    assert_eq!(matches["matches"].as_array().unwrap().len(), 1);
    execute(json!({"action":"delete","id":id})).await.unwrap();
    let gone = execute(json!({"action":"read","paths":[id]}))
        .await
        .unwrap();
    absent(&gone, &["Match this route", "Private revision"]);
    let page = execute(json!({"action":"list","limit":1})).await.unwrap();
    assert_eq!(page["next"], "decisions/unrelated.md");
    let next = execute(json!({"action":"list","after":page["next"]}))
        .await
        .unwrap();
    assert_eq!(next["files"][0]["path"], "notes/routing.md");
}

/// Studio's access rules move while a turn runs: a teammate raises a change, or someone's
/// grants are edited. The turn read its access before that, so each lookup reads it again
/// and answers under the access that holds now. Only Studio refuses.
async fn a_lookup_reads_the_access_again_when_the_rules_move_mid_turn(
    peer: &SharedPeer,
    auth: &SessionAuthContext,
) {
    let file = |path: &str| json!({"id":uuid::Uuid::new_v4(),"path":path,"content":"Harbor plan"});
    let (kept, lost) = (file("notes/kept.md"), file("notes/lost.md"));
    {
        let mut peer = peer.lock().unwrap();
        peer.names_policy = true;
        peer.policy += 1;
        peer.knowledge = vec![kept.clone(), lost.clone()];
    }
    let turn = "rules-move";
    let call = Call {
        session: SessionInfo {
            id: SESSION.into(),
            auth: SessionAuth {
                current: Some(auth.clone()),
                initiator: None,
            },
            turn: SessionTurn {
                id: turn.into(),
                sequence: 4,
            },
            parent: None,
        },
        abort: Default::default(),
        sandbox: Some(Arc::new(KnowledgeSandbox::default())),
    };
    // The turn's client, which keeps the access it read for the turn as every tool call does.
    let client = system_agent::client::StudioClient::from_session(auth, SESSION)
        .unwrap()
        .with_turn(Some(turn.into()));
    let search = || async {
        let input = json!({"action":"search","query":"harbor"});
        let input = serde_json::from_value(input).unwrap();
        system_agent::knowledge_files::execute(client.clone(), &call, input)
            .await
            .map(|found| {
                let matches = found["matches"].as_array().unwrap().iter();
                matches
                    .map(|file| file["path"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
    };
    let both = vec!["notes/kept.md".to_owned(), "notes/lost.md".to_owned()];
    assert_eq!(search().await.unwrap(), both);

    // A teammate raises a change. Nobody's access changed.
    let contexts = peer.lock().unwrap().contexts;
    peer.lock().unwrap().policy += 1;
    assert_eq!(search().await.unwrap(), both, "nothing changed for anyone");
    assert_eq!(peer.lock().unwrap().contexts, contexts + 1);
    // The turn keeps what it read, so the next lookup asks and loads nothing again.
    let full = peer.lock().unwrap().full_reads;
    assert_eq!(search().await.unwrap(), both);
    assert_eq!(peer.lock().unwrap().contexts, contexts + 1);
    assert_eq!(peer.lock().unwrap().full_reads, full);

    // This person loses one document in the same turn: it is gone from the next answer.
    {
        let mut peer = peer.lock().unwrap();
        peer.policy += 1;
        peer.knowledge.pop();
    }
    assert_eq!(search().await.unwrap(), ["notes/kept.md"]);
    let read = system_agent::knowledge_files::execute(
        client.clone(),
        &call,
        serde_json::from_value(json!({"action":"read","paths":[lost["id"]]})).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(read["files"], json!([]), "{read}");
    assert!(!read.to_string().contains("Harbor plan"), "{read}");

    // And gains it back.
    {
        let mut peer = peer.lock().unwrap();
        peer.policy += 1;
        peer.knowledge.push(lost);
    }
    assert_eq!(search().await.unwrap(), both);

    // The rules move during the second try too: say so, and let the next call answer.
    peer.lock().unwrap().moves = 2;
    let moving = search().await.unwrap_err().to_string();
    assert!(moving.contains("Try it again"), "{moving}");
    assert_eq!(search().await.unwrap(), both);

    // This person loses the project in the same turn: Studio refuses, and nothing is shown.
    peer.lock().unwrap().refused = true;
    let refused = format!("{:#}", search().await.unwrap_err());
    assert!(refused.contains("You do not have access"), "{refused}");
    assert!(!refused.contains("notes/"), "{refused}");
}

#[derive(Default)]
struct KnowledgeSandbox(Mutex<BTreeMap<String, bytes::Bytes>>);
struct Lease;
impl adam::sandbox::SandboxOperationLease for Lease {
    fn generation(&self) -> u64 {
        1
    }
}
impl adam::SandboxSession for KnowledgeSandbox {
    fn id(&self) -> &str {
        "knowledge-prefix-proof"
    }
    fn resolve_path(&self, path: &str) -> String {
        path.into()
    }
    fn acquire_operation_lease(
        &self,
    ) -> BoxFuture<'_, Result<Option<Box<dyn adam::sandbox::SandboxOperationLease>>, BoxError>>
    {
        Box::pin(async {
            Ok(Some(
                Box::new(Lease) as Box<dyn adam::sandbox::SandboxOperationLease>
            ))
        })
    }
    fn run(
        &self,
        options: adam::SandboxRunOptions,
    ) -> BoxFuture<'_, Result<adam::SandboxCommandResult, BoxError>> {
        Box::pin(async move {
            let files = self.0.lock().unwrap();
            let paths: Vec<_> = files
                .keys()
                .filter_map(|path| path.strip_prefix("/workspace/knowledge/drafts/"))
                .collect();
            let stdout = if options.shell_command().unwrap().contains("wc -l") {
                paths.len().to_string()
            } else {
                format!(
                    "{}\n__end_of_page__\n",
                    paths
                        .iter()
                        .map(|p| format!("knowledge/drafts/{p}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            };
            Ok(adam::SandboxCommandResult {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            })
        })
    }
    fn read_binary_file(
        &self,
        path: &str,
    ) -> BoxFuture<'_, Result<Option<bytes::Bytes>, BoxError>> {
        let result = self.0.lock().unwrap().get(path).cloned();
        Box::pin(async move { Ok(result) })
    }
    fn write_text_file(&self, path: &str, text: String) -> BoxFuture<'_, Result<(), BoxError>> {
        self.0.lock().unwrap().insert(path.into(), text.into());
        Box::pin(async { Ok(()) })
    }
    fn remove_path(
        &self,
        options: adam::sandbox::SandboxRemovePathOptions,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        self.0
            .lock()
            .unwrap()
            .retain(|path, _| !path.starts_with(&options.path));
        Box::pin(async { Ok(()) })
    }
    fn spawn(
        &self,
        _: adam::SandboxRunOptions,
    ) -> BoxFuture<'_, Result<Box<dyn adam::SandboxProcess>, BoxError>> {
        unimplemented!()
    }
    fn read_file(
        &self,
        _: &str,
    ) -> BoxFuture<
        '_,
        Result<
            Option<futures::stream::BoxStream<'static, Result<bytes::Bytes, BoxError>>>,
            BoxError,
        >,
    > {
        unimplemented!()
    }
    fn read_text_file(
        &self,
        _: adam::sandbox::SandboxReadTextFileOptions,
    ) -> BoxFuture<'_, Result<Option<String>, BoxError>> {
        unimplemented!()
    }
    fn write_file(
        &self,
        _: &str,
        _: futures::stream::BoxStream<'static, Result<bytes::Bytes, BoxError>>,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        unimplemented!()
    }
    fn write_binary_file(&self, _: &str, _: bytes::Bytes) -> BoxFuture<'_, Result<(), BoxError>> {
        unimplemented!()
    }
    fn set_network_policy(
        &self,
        _: adam::SandboxNetworkPolicy,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        unimplemented!()
    }
}
impl RuntimeSandboxSession for KnowledgeSandbox {
    fn delete(
        &self,
        _: adam::sandbox::SandboxDeleteOptions,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        unimplemented!()
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        unimplemented!()
    }
}
