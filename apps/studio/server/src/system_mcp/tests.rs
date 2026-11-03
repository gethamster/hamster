use super::*;
use axum::body::Body;
use serde_json::Value;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:18420";
const MODERN_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"claude-code","version":"2"}}"#;

async fn state() -> anyhow::Result<AppState> {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    Ok(AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool,
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:18420".parse()?,
            database_url: "unused".into(),
            public_origin: ORIGIN.into(),
            web_dir: "/nonexistent".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "system-mcp".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    })
}

async fn app() -> anyhow::Result<Router> {
    let state = state().await?;
    Ok(router(state.clone()).with_state(state))
}

fn post(body: &str, headers: &[(&str, &str)]) -> Request {
    let mut request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost:18420")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Body::from(body.to_owned())).unwrap()
}

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"claude-code","version":"2"}}}"#;

/// The SDK service without authentication, to check protocol handling without a database.
async fn exchange(body: &str, headers: &[(&str, &str)]) -> anyhow::Result<(StatusCode, Value)> {
    let response = Router::new()
        .route_service("/mcp", service(state().await?))
        .oneshot(post(body, headers))
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn www_authenticate(response: &Response) -> &str {
    response.headers()[header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap()
}

#[test]
fn challenge_points_clients_at_the_origin_metadata() {
    assert_eq!(
        challenge("https://acme.tryhamster.dev/", false),
        "Bearer resource_metadata=\"https://acme.tryhamster.dev/.well-known/oauth-protected-resource/mcp\", scope=\"system:access\""
    );
    assert!(challenge("https://acme.tryhamster.dev", true).ends_with("error=\"invalid_token\""));
}

#[tokio::test]
async fn requests_without_a_valid_token_are_challenged() -> anyhow::Result<()> {
    let app = app().await?;
    let missing = app.clone().oneshot(post(INITIALIZE, &[])).await?;
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(www_authenticate(&missing), challenge(ORIGIN, false));
    // A malformed token is refused before any lookup.
    let invalid = app
        .oneshot(post(INITIALIZE, &[("authorization", "Bearer not-a-token")]))
        .await?;
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(www_authenticate(&invalid), challenge(ORIGIN, true));
    Ok(())
}

#[tokio::test]
async fn foreign_browser_origins_and_streams_are_refused() -> anyhow::Result<()> {
    let app = app().await?;
    let foreign = app
        .clone()
        .oneshot(post(INITIALIZE, &[("origin", "http://evil.example")]))
        .await?;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    // Studio's own origin passes to authentication.
    let own = app
        .clone()
        .oneshot(post(INITIALIZE, &[("origin", ORIGIN)]))
        .await?;
    assert_eq!(own.status(), StatusCode::UNAUTHORIZED);
    for method in ["GET", "DELETE"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/mcp")
                    .header("host", "localhost:18420")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn metadata_names_the_resource_and_issuer() -> anyhow::Result<()> {
    for path in [METADATA_PATH, ROOT_METADATA_PATH] {
        let response = app()
            .await?
            .oneshot(Request::builder().uri(path).body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = axum::body::to_bytes(response.into_body(), 4096).await?;
        let metadata: Value = serde_json::from_slice(&body)?;
        assert_eq!(metadata["resource"], format!("{ORIGIN}/mcp"));
        assert_eq!(metadata["authorization_servers"], json!([ORIGIN]));
    }
    Ok(())
}

#[tokio::test]
async fn connection_era_handshake_names_system_and_its_tools() -> anyhow::Result<()> {
    let (status, body) = exchange(INITIALIZE, &[]).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = &body["result"];
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["serverInfo"]["name"], "System");
    assert_eq!(result["instructions"], server::INSTRUCTIONS);
    assert!(result["capabilities"]["tools"].is_object());
    assert!(result["capabilities"]["resources"].is_object());

    let headers = [("mcp-protocol-version", "2025-06-18")];
    let (status, _) = exchange(
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        &headers,
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (_, list) = exchange(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        &headers,
    )
    .await?;
    let listed = list["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = listed.iter().map(|tool| tool["name"].clone()).collect();
    assert_eq!(
        names,
        ["create", "read", "update", "delete", "search", "message"]
    );
    for (listed, expected) in listed.iter().zip(tools::definitions()) {
        // The SDK passes every field through: name, title, description, schema and hints.
        for field in [
            "name",
            "title",
            "description",
            "inputSchema",
            "annotations",
            "_meta",
        ] {
            assert_eq!(listed[field], expected[field], "{field}");
        }
        let name = listed["name"].as_str().unwrap();
        let hints = &listed["annotations"];
        let reads = matches!(name, "search" | "read");
        assert_eq!(hints["readOnlyHint"], reads, "{name}");
        assert_eq!(hints["destructiveHint"], !reads, "{name}");
        assert_eq!(hints["openWorldHint"], !reads && name != "delete", "{name}");
        assert_eq!(hints["idempotentHint"], true, "{name}");
        assert_eq!(listed["_meta"]["anthropic/alwaysLoad"], true, "{name}");
        assert!(
            listed["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("path")),
            "{name}"
        );
        assert!(listed.get("outputSchema").is_none(), "{name}");
    }
    let (_, ping) = exchange(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#, &headers).await?;
    assert_eq!(ping["result"], json!({}));
    let (_, unknown) = exchange(
        r#"{"jsonrpc":"2.0","id":4,"method":"nothing/here"}"#,
        &headers,
    )
    .await?;
    assert_eq!(unknown["error"]["code"], -32601);
    // Former and unknown tool names are protocol errors that point at the new verb and path.
    for (name, names) in [
        ("agent_start", "read"),
        ("system_workflow", "read"),
        ("thread_status", "read with path threads/<threadId>"),
        ("thread_read", "read with path threads"),
        ("discovery_write", "create with path discovery?key=<key>"),
    ] {
        let (_, tool) = exchange(
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"{name}","arguments":{{"action":"get"}}}}}}"#
            ),
            &headers,
        )
        .await?;
        assert_eq!(tool["error"]["code"], -32602, "{name}");
        let message = tool["error"]["message"].as_str().unwrap();
        assert!(message.contains(names), "{name}: {message}");
    }
    Ok(())
}

#[tokio::test]
async fn the_ontology_is_a_resource() -> anyhow::Result<()> {
    let headers = [("mcp-protocol-version", "2025-06-18")];
    let (_, listed) = exchange(
        r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#,
        &headers,
    )
    .await?;
    let resources = listed["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 1, "{listed}");
    assert_eq!(resources[0]["uri"], tools::ONTOLOGY_URI);
    assert_eq!(resources[0]["mimeType"], "text/markdown");
    let (_, read) = exchange(
        r#"{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"system://ontology"}}"#,
        &headers,
    )
    .await?;
    let contents = &read["result"]["contents"][0];
    assert_eq!(contents["text"], tools::ONTOLOGY, "{read}");
    assert_eq!(contents["mimeType"], "text/markdown");
    let (_, missing) = exchange(
        r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"system://threads"}}"#,
        &headers,
    )
    .await?;
    assert_eq!(missing["error"]["code"], -32002, "{missing}");
    Ok(())
}

#[tokio::test]
async fn modern_discovery_is_accepted() -> anyhow::Result<()> {
    let (status, body) = exchange(
        &format!(
            r#"{{"jsonrpc":"2.0","id":"d","method":"server/discover","params":{{{MODERN_META}}}}}"#
        ),
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "server/discover"),
        ],
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = &body["result"];
    assert!(
        result["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28")),
        "{body}"
    );
    assert_eq!(result["instructions"], server::INSTRUCTIONS);
    Ok(())
}

/// A `tools/call` through the SDK service as an authenticated request arrives. Without a
/// revocation guard only what is answered before Studio runs can succeed.
async fn call_as(
    state: AppState,
    grant: Grant,
    guard: Option<OperationGuard>,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let body = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    let mut request = post(&body.to_string(), &[("mcp-protocol-version", "2025-06-18")]);
    request.extensions_mut().insert(Access {
        grant,
        guard: Arc::new(tokio::sync::Mutex::new(guard)),
    });
    let response = Router::new()
        .route_service("/mcp", service(state))
        .oneshot(request)
        .await?;
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn call_tool(name: &str, arguments: Value) -> anyhow::Result<Value> {
    let grant = Grant {
        id: uuid::Uuid::new_v4(),
        actor_id: uuid::Uuid::new_v4(),
        org_id: uuid::Uuid::new_v4(),
        project_id: uuid::Uuid::new_v4(),
        client_id: "claude-code".into(),
    };
    call_as(state().await?, grant, None, name, arguments).await
}

#[tokio::test]
async fn tools_call_teaches_the_ontology_without_studio() -> anyhow::Result<()> {
    let root = call_tool("read", json!({"path":"/"})).await?;
    assert_eq!(root["result"]["isError"], false, "{root}");
    let text = root["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with(tools::ONTOLOGY), "{root}");
    assert!(
        text.contains("couldn't be read just now"),
        "without Studio the types are missing, the contract is not: {root}"
    );

    let old = call_tool("thread_status", json!({"threadId": uuid::Uuid::new_v4()})).await?;
    assert_eq!(old["error"]["code"], -32602, "{old}");

    let cancel = call_tool(
        "update",
        json!({"path":"discovery/11111111-1111-4111-8111-111111111111?state=cancelled"}),
    )
    .await?;
    let error = &cancel["result"]["structuredContent"]["error"];
    assert_eq!(error["allow"], json!(["delete"]), "{cancel}");

    let update = call_tool("update", json!({"path":"threads/x","body":"stop"})).await?;
    assert_eq!(update["result"]["isError"], true, "{update}");
    let error = &update["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "method_not_allowed");
    assert_eq!(error["allow"], json!(["read", "message"]));
    assert!(
        error["ontology"]
            .as_str()
            .unwrap()
            .starts_with("## threads\n"),
        "{error}"
    );

    let moved = call_tool("read", json!({"path":"knowledge?q=checkout"})).await?;
    let error = &moved["result"]["structuredContent"]["error"];
    assert_eq!(error["allow"], json!(["search"]), "{moved}");

    let standard = call_tool("search", json!({"query":"checkout"})).await?;
    let error = &standard["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "invalid_input", "{standard}");
    assert!(
        error["recovery"]
            .as_str()
            .unwrap()
            .contains("knowledge?q=<words>"),
        "{error}"
    );

    let keyless = call_tool(
        "message",
        json!({"path":"threads/11111111-1111-4111-8111-111111111111","body":"Go"}),
    )
    .await?;
    let error = &keyless["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "invalid_input", "{keyless}");
    assert!(
        error["message"].as_str().unwrap().contains("?key="),
        "{error}"
    );

    let keyless = call_tool(
        "create",
        json!({"path":"discovery","body":"What is blocking?"}),
    )
    .await?;
    let error = &keyless["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "invalid_input", "{keyless}");
    assert!(
        error["message"].as_str().unwrap().contains("?key="),
        "{error}"
    );
    assert!(error["recovery"].as_str().unwrap().starts_with("Add ?key="));
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_paths_run_their_studio_operations_under_the_grant() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_crud_tools", crud_paths).await
}

async fn crud_paths(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for, work};
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let outsider = member(&state, "Outsider").await?;
    let (thread, invocation) = work(&pool, &owner).await?;
    let call = |grant: &Grant, name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let structured = |result: &Value| result["structuredContent"].clone();

    let listed = call(&owner, "read", json!({"path":"threads"})).await?;
    assert_eq!(listed["isError"], false, "{listed}");
    let threads = structured(&listed);
    let threads = threads["result"]
        .as_array()
        .or(threads.as_array())
        .unwrap()
        .clone();
    assert!(
        threads
            .iter()
            .any(|t| t["id"] == json!(thread) && t["studioUrl"].is_string()),
        "{threads:?}"
    );
    let read = call(&owner, "read", json!({"path":format!("threads/{thread}")})).await?;
    assert_eq!(structured(&read)["threadId"], json!(thread), "{read}");
    assert!(structured(&read)["studioUrl"].is_string());
    assert!(
        structured(&read)["untrusted"].is_array(),
        "agent-written fields are named: {read}"
    );
    let questions = call(
        &owner,
        "read",
        json!({"path":format!("threads/{thread}/questions")}),
    )
    .await?;
    assert_eq!(questions["isError"], false, "{questions}");

    let steer = json!({"path":format!("threads/{thread}?key=steer-1"),"body":"Add a test for the empty cart."});
    let first = call(&owner, "message", steer.clone()).await?;
    assert_eq!(first["isError"], false, "{first}");
    let replay = call(&owner, "message", steer).await?;
    assert_eq!(
        replay["isError"], false,
        "the same key and body replay: {replay}"
    );
    let sent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND operation_id='steer-1'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(sent, 1, "a replayed key applies once");
    let audited: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT data->>'operationId' FROM audit_events WHERE action='agent.operation' AND data->>'grantId'=$1 AND data->>'operation'='team.message'",
    )
    .bind(owner.id.to_string())
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        audited,
        vec![Some("steer-1".to_owned()); 2],
        "each call is audited with its key"
    );
    // A Discovery ask is keyed by idempotencyKey; its audit row keeps that key.
    agent_access::audit_operation(
        &state,
        &owner,
        "chief.start",
        &json!({"message":"Hi","idempotencyKey":"ask-1"}),
        true,
    )
    .await?;
    let ask: Option<String> = sqlx::query_scalar(
        "SELECT data->>'operationId' FROM audit_events WHERE action='agent.operation' AND data->>'operation'='chief.start' AND data->>'grantId'=$1",
    )
    .bind(owner.id.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(ask.as_deref(), Some("ask-1"));
    let changed = call(
        &owner,
        "message",
        json!({"path":format!("threads/{thread}?key=steer-1"),"body":"Something else."}),
    )
    .await?;
    let error = &changed["structuredContent"]["error"];
    assert_eq!(error["code"], "conflict", "{changed}");
    assert!(
        error["recovery"]
            .as_str()
            .unwrap()
            .contains("read threads/<threadId>")
    );

    // Paths name resources; the grant decides whether they are visible.
    let foreign = call(
        &outsider,
        "read",
        json!({"path":format!("threads/{thread}")}),
    )
    .await?;
    assert_eq!(foreign["isError"], true, "{foreign}");
    let code = foreign["structuredContent"]["error"]["code"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(matches!(code.as_str(), "not_found" | "forbidden"), "{code}");
    let unsent = call(
        &outsider,
        "message",
        json!({"path":format!("threads/{thread}?key=steer-2"),"body":"Hi"}),
    )
    .await?;
    assert_eq!(unsent["isError"], true, "{unsent}");

    let update = call(
        &owner,
        "update",
        json!({"path":format!("threads/{thread}"),"body":"done"}),
    )
    .await?;
    assert_eq!(
        update["structuredContent"]["error"]["code"], "method_not_allowed",
        "{update}"
    );
    let knowledge = call(&owner, "read", json!({"path":"knowledge"})).await?;
    assert_eq!(knowledge["isError"], false, "{knowledge}");
    assert_eq!(
        structured(&knowledge),
        json!({"revision":null,"documents":[],"untrusted":["documents"]})
    );
    // read / lists the team's own knowledge types under the grant; none are published yet.
    let root = call(&owner, "read", json!({"path":"/"})).await?;
    assert_eq!(
        structured(&root)["knowledgeTypes"],
        json!({"revision":null,"types":[]}),
        "{root}"
    );
    let found = call(&owner, "search", json!({"path":"knowledge?q=checkout"})).await?;
    assert_eq!(found["isError"], false, "{found}");
    assert_eq!(
        structured(&found),
        json!({"revision":null,"results":[],"untrusted":["results"]})
    );
    let context = call(
        &owner,
        "search",
        json!({"path":"knowledge/context","body":"Add saved carts."}),
    )
    .await?;
    assert_eq!(context["isError"], false, "{context}");
    assert!(
        structured(&context)["applicableDecisions"].is_array(),
        "{context}"
    );
    // Cancelling an ask is a delete; it runs chief.cancel under the grant.
    let cancel = call(
        &owner,
        "delete",
        json!({"path":format!("discovery/{invocation}")}),
    )
    .await?;
    let code = cancel["structuredContent"]["error"]["code"].as_str();
    assert!(
        !matches!(code, Some("invalid_input" | "method_not_allowed")),
        "routed to Studio: {cancel}"
    );
    let cancels: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'operation'='chief.cancel' AND data->>'grantId'=$1",
    )
    .bind(owner.id.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(cancels, 1, "the cancel reached chief.cancel once");
    Ok(())
}

#[test]
fn instructions_carry_every_path_within_the_clients_budget() {
    let instructions = server::INSTRUCTIONS;
    // Claude Code keeps the first 4,096 characters; ChatGPT and Codex weight the first 512.
    assert!(
        instructions.chars().count() <= 4096,
        "{} characters",
        instructions.chars().count()
    );
    let head: String = instructions.chars().take(512).collect();
    for essential in [
        "search",
        "create",
        "read",
        "update",
        "delete",
        "message",
        r#"read with path "/""#,
        "?key=",
    ] {
        assert!(
            head.contains(essential),
            "the first 512 characters name {essential}"
        );
    }
    for path in tools::route_paths() {
        assert!(instructions.contains(&path), "instructions list {path}");
    }
}
