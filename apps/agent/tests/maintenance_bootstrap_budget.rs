//! Model-free native catalog -> installed byte wrapper -> loopback accounting.
//! Requires unshortened Studio/PostgreSQL owning responses; never calls a provider.
//! This is a scripted native-boundary proof, not a live runtime occurrence.
use adam::context::{ContextContainer, SharedContext, keys::SESSION_KEY};
use adam::model::{
    DefaultModelResolver, EnvCredentials, ModelRequest, ModelResolver, ModelStreamPart,
    SharedModel, SystemMessage, ToolSpec, reference_for_id,
};
use adam::runtime::{self, BUNDLE_KEY, CompiledRuntimeAgentBundle};
use adam_protocol::{ModelMessage, SessionAuthContext};
use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};
// Exercise the unchanged crate-visible adapter without widening its production API.
#[path = "../src/delivery_tools.rs"]
mod delivery_tools;
use system_agent::{capabilities, workflows};
use system_agent::{
    capabilities::{Capabilities, ToolGroup},
    contracts::ExecutionContext,
};
const SECRET: &str = "synthetic-maintenance-budget-proof-not-a-credential";
const INPUT_CAP: u64 = 262_144;
const INSTRUCTIONS: &str = include_str!("../agent/instructions.md");
const SKILL: &str = include_str!("../agent/skills/upstream-maintenance/SKILL.md");
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    schema_version: u32,
    projected_context: Value,
    ordinary_context: Value,
    claim_context: Value,
    prompt: String,
    policy: Value,
    guidance_package: Value,
    journeys: Vec<Journey>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Journey {
    kind: String,
    rounds: Vec<Round>,
    final_text: String,
    claim_context: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Round {
    tool_calls: Vec<Call>,
}
#[derive(Deserialize)]
struct Call {
    name: String,
    input: Value,
    result: Value,
}
struct Environment(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl Environment {
    fn set(values: &[(&'static str, String)]) -> Self {
        Self(
            values
                .iter()
                .map(|(key, value)| {
                    let old = std::env::var_os(key);
                    // One current-thread test owns this process; set before spawning the peer.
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
fn identity(context: &ExecutionContext) -> SessionAuthContext {
    serde_json::from_value(json!({"authenticator":"foundry-service","issuer":"foundry",
        "principalType":"service","principalId":format!("foundry:{}:{}",context.organization_id,context.conversation_id.as_deref().unwrap()),
        "attributes":{"foundry_organization_id":context.organization_id,
            "foundry_conversation_id":context.conversation_id,"foundry_actor_id":context.actor_id}})).unwrap()
}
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
            workspace_spec: Default::default(),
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
            workspace_spec: Default::default(),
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
fn scoped_context(auth: &SessionAuthContext) -> SharedContext {
    let mut context = ContextContainer::new();
    context.set(
        &adam::context::SESSION_ID_KEY,
        "maintenance-proof-root".into(),
    );
    context.set(&adam::context::AUTH_KEY, Some(auth.clone()));
    context.set(
        &SESSION_KEY,
        serde_json::from_value(json!({"sessionId":"maintenance-proof-root",
        "auth":{"current":auth,"initiator":null},"turn":{"id":"proof-turn","sequence":1}}))
        .unwrap(),
    );
    context.set(
        &adam::tools::skills::AUTHORED_SKILLS_KEY,
        Arc::new(vec![adam::tools::skills::AuthoredSkill {
            name: "upstream-maintenance".into(),
            description: SKILL
                .lines()
                .find_map(|l| l.strip_prefix("description: "))
                .unwrap()
                .into(),
            markdown: SKILL.into(),
        }]),
    );
    context.set(&BUNDLE_KEY, bundle(None));
    adam::context::share(context)
}
struct Peer {
    context: Value,
    policy: Value,
    calls: Vec<Value>,
    input_used: u64,
    output_used: u64,
    reserve_count: u64,
}
type SharedPeer = Arc<Mutex<Peer>>;
async fn operation(peer: SharedPeer, Json(body): Json<Value>) -> impl IntoResponse {
    assert_eq!(
        body["capability"], "context",
        "fixture must not execute business effects"
    );
    Json(peer.lock().unwrap().context.clone())
}
async fn broker(
    peer: SharedPeer,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_issuer(&["system-agent"]);
    validation.set_audience(&["foundry-broker"]);
    let claims = jsonwebtoken::decode::<Value>(
        headers["x-system-broker-assertion"].to_str().unwrap(),
        &jsonwebtoken::DecodingKey::from_secret(SECRET.as_bytes()),
        &validation,
    )
    .unwrap()
    .claims;
    assert_eq!(claims["capability"], body["capability"]);
    let mut peer = peer.lock().unwrap();
    peer.calls.push(body.clone());
    let args = &body["arguments"];
    let result = match body["capability"].as_str().unwrap() {
        "budget.policy" => peer.policy.clone(),
        "budget.reserve" => {
            assert_eq!(
                args["provider"], "eve-mock",
                "a real provider reached the fixture"
            );
            let bytes = args["inputBytes"].as_u64().unwrap();
            assert!(bytes > 0);
            let hash = args["requestHash"].as_str().unwrap();
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
            eprintln!(
                "{}",
                json!({"actualRequestInputBytes":bytes,"previousInputBytes":peer.input_used,"previousCalls":peer.reserve_count,"approvedInputBytes":INPUT_CAP})
            );
            if peer.input_used + bytes > INPUT_CAP || peer.reserve_count >= 20 {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error":"approved budget exhausted"})),
                );
            }
            peer.input_used += bytes;
            peer.reserve_count += 1;
            json!({"callId":args["callId"], "outputTokens":64,
                "outputBytes":4096, "policy":peer.policy})
        }
        "budget.settle" => {
            peer.output_used += args["outputBytes"].as_u64().unwrap();
            assert!(peer.output_used <= 65_536);
            json!({"callId":args["callId"], "bytesSettled":true,
                "settled":args.get("inputTokens").is_some(), "providerBudgetViolation":false})
        }
        other => panic!("unexpected lifecycle operation: {other}"),
    };
    (StatusCode::OK, Json(result))
}
fn groups() -> Capabilities {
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
async fn catalog(
    auth: &SessionAuthContext,
) -> anyhow::Result<BTreeMap<String, Arc<adam::ToolDefinition>>> {
    match system_agent::capabilities::native_tools(auth, "maintenance-proof-root", groups(), None)
        .await?
    {
        adam::DynamicToolResult::Map(tools) => Ok(tools),
        _ => anyhow::bail!("expected real full native catalog"),
    }
}
fn specifications(tools: &BTreeMap<String, Arc<adam::ToolDefinition>>) -> Vec<ToolSpec> {
    tools
        .iter()
        .map(|(name, tool)| ToolSpec::Function {
            name: name.clone(),
            description: Some(tool.description.clone()),
            input_schema: tool.input_schema.clone(),
            strict: None,
            provider_options: None,
        })
        .collect()
}
fn framework_specifications() -> anyhow::Result<Vec<ToolSpec>> {
    let mut result = specifications(&BTreeMap::from([
        (
            "ask_question".into(),
            Arc::new(adam::tools::tools::ask_question::ask_question()),
        ),
        (
            "task_cancel".into(),
            Arc::new(adam::tools::tools::task_cancel::task_cancel()),
        ),
        (
            "load_skill".into(),
            Arc::new(adam::tools::tools::load_skill::load_skill()),
        ),
    ]));
    for name in "researcher product-author architect planner delivery-steward knowledge-curator"
        .split_whitespace()
    {
        let logical = format!("subagents/{name}/agent.rs");
        let authored = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("agent")
                .join(&logical),
        )?;
        let description = authored
            .lines()
            .find_map(|line| line.trim().strip_prefix('"'))
            .and_then(|line| line.strip_suffix("\","))
            .ok_or_else(|| anyhow::anyhow!("missing authored specialist description: {name}"))?;
        let node = runtime::ResolvedRuntimeDelegationNode::Subagent(
            runtime::ResolvedRuntimeSubagentNode {
                name: name.into(),
                node_id: format!("subagents/{name}"),
                description: Some(description.into()),
                dynamic: None,
                tool: Some(true),
                source: adam::source_ref::ModuleSourceRef::new("fixture:system", logical),
            },
        );
        let tool = runtime::subagent_registry::create_prepared_runtime_subagent_tool(&node, None)?;
        result.push(ToolSpec::Function {
            name: tool.name,
            description: Some(tool.description),
            input_schema: tool.input_schema.expect("actual specialist schema"),
            strict: None,
            provider_options: None,
        });
    }
    assert_eq!(result.len(), 9);
    Ok(result)
}
fn full_skill_catalog(fixture: &Fixture) -> anyhow::Result<String> {
    use runtime::skills::{AvailableSkillDescription, format_available_skills_section};
    let mut skills = vec![];
    for entry in
        std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("agent/skills"))?
    {
        let path = entry?.path().join("SKILL.md");
        if !path.is_file() {
            continue;
        }
        let markdown = std::fs::read_to_string(path)?;
        let field = |prefix| {
            markdown
                .lines()
                .find_map(|line| line.strip_prefix(prefix))
                .map(str::to_owned)
        };
        skills.push(AvailableSkillDescription {
            name: field("name: ").expect("authored name"),
            description: field("description: ").expect("authored description"),
            has_files: None,
        });
    }
    assert_eq!(
        skills.len(),
        13,
        "bind every actual authored Markdown skill"
    );
    assert_eq!(fixture.guidance_package["instructionsOnly"], true);
    for item in fixture.guidance_package["items"]
        .as_array()
        .expect("actual PG guidance package")
    {
        skills.push(AvailableSkillDescription {
            name: format!("org_{}", item["name"].as_str().unwrap()),
            description: format!(
                "{} (Organization skill; revision {}.)",
                item["description"].as_str().unwrap(),
                item["revision"].as_i64().unwrap()
            ),
            has_files: None,
        });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(format_available_skills_section(&skills, None).expect("actual nonempty skill catalog"))
}
fn validate_input(call: &Call) -> anyhow::Result<()> {
    use system_agent::{
        delivery_tools::{WorkInspect, WorkStart},
        workflows::{
            ContextQuery, CreateThread, DocumentEdit, DocumentRead, InvocationFinish,
            WorkspaceCommand,
        },
    };
    match call.name.as_str() {
        "system_create_thread" => {
            serde_json::from_value::<CreateThread>(call.input.clone())?;
        }
        "system_work_start" => {
            serde_json::from_value::<WorkStart>(call.input.clone())?;
        }
        "system_work_inspect" => {
            serde_json::from_value::<WorkInspect>(call.input.clone())?;
        }
        "system_context" => {
            serde_json::from_value::<ContextQuery>(call.input.clone())?;
        }
        "system_workspace_command" => {
            serde_json::from_value::<WorkspaceCommand>(call.input.clone())?;
        }
        "system_read_document" => {
            serde_json::from_value::<DocumentRead>(call.input.clone())?;
        }
        "system_edit_document" => {
            serde_json::from_value::<DocumentEdit>(call.input.clone())?;
        }
        "system_invocation_finish" => {
            serde_json::from_value::<InvocationFinish>(call.input.clone())?;
        }
        _ => {}
    }
    delivery_tools::arguments(&call.name, call.input.clone())?;
    anyhow::ensure!(
        (call.result.is_object() || (call.name == "system_context" && call.result.is_array()))
            && call.result.get("error").is_none()
            && call.result["success"] != false,
        "owning response failed or was shortened to a scalar"
    );
    if [
        "system_create_thread",
        "system_work_start",
        "system_work_inspect",
    ]
    .contains(&call.name.as_str())
    {
        anyhow::ensure!(
            call.result["id"].is_string() && call.result["version"].is_number(),
            "owning work response must retain its identity and version"
        );
    }
    Ok(())
}
fn initial_request(
    fixture: &Fixture,
    journey: &Journey,
    tools: Vec<ToolSpec>,
    auth: &SessionAuthContext,
) -> ModelRequest {
    let mut request = ModelRequest::new(vec![ModelMessage::user_text(&fixture.prompt)]);
    let invocation = fixture.policy["invocationId"].as_str().unwrap();
    let instruction = format!(
        "Authorized durable invocation ID: {invocation}. Use invocation.finish with this exact ID and actual versioned source evidence when the requested abstract work is complete. Do not claim acceptance, release, or asynchronous delivery completion from an assistant reply. Human questions must use the existing native ask_question continuation."
    );
    request.system = [
        format!("Instructions (instructions)\n{}", INSTRUCTIONS.trim()),
        journey
            .claim_context
            .as_ref()
            .unwrap_or(&fixture.claim_context)
            .to_string(),
        instruction,
    ]
    .into_iter()
    .map(SystemMessage::new)
    .collect();
    request.system.extend(
        runtime::prompt::compose_runtime_base_prompt(
            runtime::prompt::ComposeRuntimeBasePromptInput {
                tools_available: true,
                subagents_available: true,
                ..Default::default()
            },
        )
        .into_iter()
        .map(SystemMessage::new),
    );
    request.system.push(SystemMessage::new(
        full_skill_catalog(fixture).expect("full authored and organization catalog"),
    ));
    request.tools = tools;
    request.max_output_tokens = fixture.policy["maxTokens"].as_u64();
    request.provider_options = Some(
        json!({"openai":{"safetyIdentifier":
        adam_harness::provider_safety::invocation_owner_key(Some(auth))}})
        .as_object()
        .unwrap()
        .clone(),
    );
    request
}
async fn append_round(
    request: &mut ModelRequest,
    round: &Round,
    index: usize,
    auth: &SessionAuthContext,
) -> anyhow::Result<()> {
    let mut assistant = vec![];
    let mut results = vec![];
    if index == 0 {
        let input = adam::tools::tools::load_skill::LoadSkillInput {
            skill: "upstream-maintenance".into(),
        };
        let markdown = adam::context::scoped(
            scoped_context(auth),
            adam::tools::tools::load_skill::execute_load_skill_tool(&input),
        )
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        assert_eq!(
            markdown, SKILL,
            "public skill loader must return the exact authored instructions"
        );
        assistant.push(json!({"type":"tool-call","toolCallId":"scripted-load-skill","toolName":"load_skill","input":input}));
        results.push(json!({"type":"tool-result","toolCallId":"scripted-load-skill","toolName":"load_skill","output":{"type":"text","value":markdown}}));
    }
    for (position, call) in round.tool_calls.iter().enumerate() {
        validate_input(call)?;
        let id = format!("scripted-{index}-{position}");
        assistant.push(json!({"type":"tool-call", "toolCallId":id,
            "toolName":call.name, "input":call.input}));
        let projected = delivery_tools::tool_result(&call.name, call.result.clone())?;
        results.push(json!({"type":"tool-result", "toolCallId":id,
            "toolName":call.name, "output":{"type":"json", "value":projected}}));
    }
    request.messages.push(serde_json::from_value(
        json!({"role":"assistant", "content":assistant}),
    )?);
    request.messages.push(serde_json::from_value(
        json!({"role":"tool", "content":results}),
    )?);
    Ok(())
}
async fn charged(
    model: &SharedModel,
    context: SharedContext,
    request: ModelRequest,
) -> anyhow::Result<()> {
    adam::context::scoped(context, async {
        let parts: Vec<_> = model.stream(request).await?.collect().await;
        anyhow::ensure!(
            parts.iter().all(Result::is_ok),
            "scripted accounting boundary failed"
        );
        anyhow::ensure!(
            parts
                .iter()
                .any(|p| matches!(p, Ok(ModelStreamPart::Finish { .. })))
        );
        Ok(())
    })
    .await
}
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires signed Studio PG export"]
async fn pg_bootstrap_full_native_catalog_fits_original_aggregate_input_budget()
-> anyhow::Result<()> {
    let path = std::env::var("SYSTEM_MAINTENANCE_BOOTSTRAP_FIXTURE").expect(
        "provide the actual Studio/PostgreSQL bootstrap fixture; absence is not behavioral RED",
    );
    let fixture: Fixture = serde_json::from_slice(&std::fs::read(path)?)?;
    assert_eq!(fixture.schema_version, 1);
    assert_eq!(
        fixture.prompt.len(),
        2044,
        "charge the entire original stored prompt"
    );
    let projected: ExecutionContext = serde_json::from_value(fixture.projected_context.clone())?;
    let ordinary: ExecutionContext = serde_json::from_value(fixture.ordinary_context.clone())?;
    let mut same = fixture.projected_context.clone();
    same["capabilities"] = fixture.ordinary_context["capabilities"].clone();
    assert_eq!(
        same, fixture.ordinary_context,
        "projection changed strict identity/authority fields"
    );
    let original_caps = &ordinary.capabilities;
    assert!(
        projected
            .capabilities
            .iter()
            .all(|cap| original_caps.contains(cap))
    );
    assert!(
        fixture.claim_context["maintenance"].is_object(),
        "actual claim has no maintenance bootstrap"
    );
    assert_eq!(fixture.policy["kind"], "bounded_calls");
    assert_eq!(fixture.policy["maxInputBytes"], INPUT_CAP);
    assert_eq!(fixture.policy["maxOutputBytes"], 65_536);
    assert!(!fixture.journeys.is_empty());
    let auth = identity(&projected);
    let peer = Arc::new(Mutex::new(Peer {
        context: fixture.projected_context.clone(),
        policy: fixture.policy.clone(),
        calls: vec![],
        input_used: 0,
        output_used: 0,
        reserve_count: 0,
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let _environment = Environment::set(&[
        ("ADAM_FOUNDRY_TOOLS_URL", origin.clone()),
        ("ADAM_FOUNDRY_SERVICE_SECRET", SECRET.into()),
        ("ADAM_PUBLIC_URL", "http://localhost:17521/".into()),
        (
            "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
            json!({projected.organization_id.clone():
            {"applicationId":"system-agent", "revision":"maintenance-budget-proof"}})
            .to_string(),
        ),
    ]);
    let broker_peer = peer.clone();
    let context_peer = peer.clone();
    let router = Router::new()
        .route(
            "/internal/agent/broker",
            post(move |h, b| broker(broker_peer.clone(), h, b)),
        )
        .route(
            "/internal/agent/conversations/{id}/operations",
            post(move |b| operation(context_peer.clone(), b)),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let projected_tools = catalog(&auth).await?;
    assert!(
        projected_tools.contains_key("system_workspace_command"),
        "full generic command must remain"
    );
    for name in "system_orient knowledge_search system_organization_work system_people_list goals_list system_research_sources".split_whitespace() {
        assert!(
            !projected_tools.contains_key(name),
            "broad discovery survived: {name}"
        );
    }
    peer.lock().unwrap().context = fixture.ordinary_context.clone();
    let broad_tools = catalog(&auth).await?;
    assert!(broad_tools.contains_key("system_orient"));
    assert!(broad_tools.contains_key("knowledge_search"));
    assert!(broad_tools.len() > projected_tools.len());
    peer.lock().unwrap().context = fixture.projected_context.clone();
    system_agent::budgets::install();
    adam::model::resolve::register_mock_model(
        "maintenance-budget-proof",
        adam::model::mock::MockModel::text("scripted boundary response"),
    );
    let resolver = DefaultModelResolver::new(EnvCredentials::default());
    let instance = adam::ModelInstance {
        provider: "eve-mock".into(),
        model_id: "maintenance-budget-proof".into(),
        base_url: None,
        api_key_env: None,
        api: None,
        provider_options: None,
    };
    let model = resolver
        .resolve(
            &reference_for_id("eve-mock/maintenance-budget-proof"),
            Some(&instance),
        )
        .await?;
    assert!(
        model.is_mock(),
        "budget proof must never call a real provider"
    );
    let mut tools = specifications(&projected_tools);
    tools.extend(framework_specifications()?);
    let mut kinds = vec![];
    for journey in &fixture.journeys {
        assert!(["create", "reconcile", "unknown"].contains(&journey.kind.as_str()));
        kinds.push(journey.kind.as_str());
        let calls: Vec<_> = journey.rounds.iter().flat_map(|r| &r.tool_calls).collect();
        if journey.kind == "create" {
            let bootstrap = &journey
                .claim_context
                .as_ref()
                .unwrap_or(&fixture.claim_context)["maintenance"];
            assert_eq!(
                bootstrap["work"],
                json!([]),
                "create requires actual authoritative empty inventory"
            );
            assert_eq!(bootstrap["target"]["kind"], "project");
            assert_eq!(
                bootstrap["target"]["id"],
                bootstrap["projectBinding"]["projectId"]
            );
        } else {
            assert!(
                calls
                    .iter()
                    .any(|c| ["system_context", "system_work_inspect"].contains(&c.name.as_str())),
                "reconcile must inspect the existing owning state"
            );
        }
        if journey.kind == "create" {
            assert_eq!(
                calls
                    .iter()
                    .filter(|c| c.name == "system_create_thread")
                    .count(),
                1
            );
            assert!(calls.iter().any(|c| c.name == "system_work_start"
                || (c.name == "system_workspace_command"
                    && c.input["command"]["action"] == "build")));
        } else {
            assert!(
                !calls.iter().any(|c| c.name == "system_create_thread"),
                "reconcile/unknown must preserve existing work identity"
            );
        }
        if journey.kind != "unknown" {
            assert!(
                calls
                    .iter()
                    .any(|c| ["system_edit_document", "system_invocation_finish"]
                        .contains(&c.name.as_str())
                        || (c.name == "system_workspace_command"
                            && c.input["command"]["action"] == "create_artifact")),
                "journey must include its actual owning report operation"
            );
        }
        {
            let mut peer_state = peer.lock().unwrap();
            peer_state.calls.clear();
            peer_state.input_used = 0;
            peer_state.output_used = 0;
            peer_state.reserve_count = 0;
        }
        let mut request = initial_request(&fixture, journey, tools.clone(), &auth);
        for (index, round) in journey.rounds.iter().enumerate() {
            assert!(!round.tool_calls.is_empty());
            for call in &round.tool_calls {
                assert!(
                    projected_tools.contains_key(&call.name),
                    "scripted tool unavailable: {}",
                    call.name
                );
                if journey.kind == "unknown" {
                    assert!(
                        ![
                            "system_create_thread",
                            "system_work_start",
                            "system_workspace_command"
                        ]
                        .contains(&call.name.as_str()),
                        "uncertain state cannot create or build"
                    );
                }
            }
            charged(&model, scoped_context(&auth), request.clone()).await?;
            append_round(&mut request, round, index, &auth).await?;
        }
        assert!(!journey.final_text.is_empty());
        charged(&model, scoped_context(&auth), request).await?;
        let peer_state = peer.lock().unwrap();
        assert!(peer_state.input_used <= INPUT_CAP);
        assert_eq!(peer_state.reserve_count as usize, journey.rounds.len() + 1);
        let settlements = peer_state
            .calls
            .iter()
            .filter(|v| v["capability"] == "budget.settle")
            .count();
        assert_eq!(settlements, journey.rounds.len() + 1);
        let reserves: Vec<_> = peer_state.calls.iter().filter(|v| v["capability"]=="budget.reserve")
            .map(|v| json!({"inputBytes":v["arguments"]["inputBytes"], "requestHash":v["arguments"]["requestHash"]})).collect();
        println!(
            "{}",
            json!({"journey":journey.kind,"inputBytes":peer_state.input_used,
            "outputBytes":peer_state.output_used,"calls":peer_state.reserve_count,
            "nativeTools":projected_tools.len(),"frameworkTools":9,"ordinaryTools":broad_tools.len(),"reservations":reserves})
        );
    }
    assert!(kinds.contains(&"create") && kinds.contains(&"reconcile"));
    server.abort();
    Ok(())
}
