use super::*;
use axum::body::Body;
use serde_json::Value;
use studio_db::test_util::access_rules;
use tower::ServiceExt;

pub(in crate::system_mcp) const ORIGIN: &str = "http://localhost:18420";
pub(in crate::system_mcp) const MODERN_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"claude-code","version":"2"}}"#;

async fn state() -> anyhow::Result<AppState> {
    state_with("/nonexistent".as_ref(), vec![]).await
}

pub(in crate::system_mcp) async fn state_with(
    web_dir: &std::path::Path,
    agent_oauth_clients: Vec<agent_access::OAuthClient>,
) -> anyhow::Result<AppState> {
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
            web_dir: web_dir.into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "system-mcp".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients,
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

pub(in crate::system_mcp) const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"claude-code","version":"2"}}}"#;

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
    let invalid = challenge("https://acme.tryhamster.dev", true);
    assert!(invalid.contains(", error=\"invalid_token\", "));
    // A client that shows the challenge tells the person why and what to do.
    assert!(invalid.ends_with(
        "error_description=\"The sign-in is not valid or has expired. A connection lasts 30 days and does not renew. Sign in to this server again.\""
    ));
}

#[tokio::test]
async fn requests_without_a_valid_token_are_challenged() -> anyhow::Result<()> {
    let app = app().await?;
    let root = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read","arguments":{"path":"/"}}}"#;
    let subscription = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"update","arguments":{"path":"providers/subscription","body":"claude"}}}"#;
    // Without a connection, a report from a person who cannot sign in is challenged like any call.
    let report = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"create","arguments":{"path":"feedback/hamster?kind=broken","body":"Help, it won't let me sign in."}}}"#;
    for body in [INITIALIZE, root, subscription, report] {
        let missing = app.clone().oneshot(post(body, &[])).await?;
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(www_authenticate(&missing), challenge(ORIGIN, false));
        // A malformed token is refused before any lookup, including read /.
        let invalid = app
            .clone()
            .oneshot(post(body, &[("authorization", "Bearer not-a-token")]))
            .await?;
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(www_authenticate(&invalid), challenge(ORIGIN, true));
    }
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
    assert!(result["capabilities"]["prompts"].is_object());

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
    assert_eq!(names, ["create", "read", "update", "search", "message"]);
    assert_eq!(
        listed.len(),
        5,
        "submit_feedback is create feedback/hamster now, unlisted"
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
        (
            "thread_steer",
            "message with path threads/<threadId>?key=<key>",
        ),
        ("discovery_ask", "create with path discovery?key=<key>"),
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
    assert_eq!(contents["text"], tools::whole(false), "{read}");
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

/// Only an installation the account site manages has an organization that owns its instances
/// and billing, so only it reads the two sentences that tell that organization from this
/// instance: in the handshake, discovery, the root and the whole ontology. Elsewhere neither
/// is served, and the instructions start with `read "/"`.
#[tokio::test]
async fn organization_sentences_need_a_managed_installation() -> anyhow::Result<()> {
    const OWNER: &str = "owns your instances and billing";
    let discover = json!({"jsonrpc":"2.0","id":"d","method":"server/discover","params":
        serde_json::from_str::<Value>(&format!("{{{MODERN_META}}}"))?});
    let modern = [
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "server/discover"),
    ];
    let ontology = json!({"jsonrpc":"2.0","id":3,"method":"resources/read",
        "params":{"uri":"system://ontology"}});
    let era = [("mcp-protocol-version", "2025-06-18")];
    for managed in [false, true] {
        let mut state = state().await?;
        if managed {
            Arc::make_mut(&mut state.config).federation.mode =
                crate::auth::federation::config::Mode::Tenant;
        }
        let grant = grant_for("claude-code");
        let handshake = serde_json::from_str::<Value>(INITIALIZE)?;
        let served = [
            request_as(state.clone(), grant.clone(), None, handshake, &[]).await?["result"]
                ["instructions"]
                .clone(),
            request_as(state.clone(), grant.clone(), None, discover.clone(), &modern).await?
                ["result"]["instructions"]
                .clone(),
            request_as(state.clone(), grant.clone(), None, ontology.clone(), &era).await?
                ["result"]["contents"][0]["text"]
                .clone(),
            call_as(state.clone(), grant, None, "read", json!({"path":"ontology"})).await?
                ["result"]["structuredContent"]["ontology"]
                .clone(),
            tools::ontology(None, managed)["content"][0]["text"].clone(),
        ];
        let instructions = served[0].as_str().unwrap_or_default();
        let first = r#"At the start of each new conversation, first call read with path "/""#;
        assert_eq!(instructions.starts_with(first), !managed, "{instructions}");
        for text in served {
            let text = text.as_str().unwrap_or_default();
            assert!(!text.is_empty(), "managed {managed}");
            assert_eq!(text.contains(OWNER), managed, "managed {managed}: {text}");
        }
    }
    Ok(())
}

/// A JSON-RPC request through the SDK service as an authenticated request arrives.
pub(in crate::system_mcp) async fn request_as(
    state: AppState,
    grant: Grant,
    guard: Option<OperationGuard>,
    body: Value,
    headers: &[(&str, &str)],
) -> anyhow::Result<Value> {
    let mut request = post(&body.to_string(), headers);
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

/// A `tools/call` through the SDK service as an authenticated request arrives. Without a
/// revocation guard only what is answered before Studio runs can succeed.
pub(in crate::system_mcp) async fn call_as(
    state: AppState,
    grant: Grant,
    guard: Option<OperationGuard>,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let body = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    request_as(
        state,
        grant,
        guard,
        body,
        &[("mcp-protocol-version", "2025-06-18")],
    )
    .await
}

/// Keep the setup eval's root result on the production SDK path, including protocol errors.
pub(in crate::system_mcp) async fn root_for_eval(
    state: &AppState,
    grant: &Grant,
) -> anyhow::Result<Value> {
    let guard = agent_access::operation_guard(state, grant.id).await?;
    let response = call_as(
        state.clone(),
        grant.clone(),
        Some(guard),
        "read",
        json!({"path": "/"}),
    )
    .await?;
    if let Some(error) = response.get("error") {
        return Ok(tools::result(json!({"error": error}), true));
    }
    let mut result = response
        .get("result")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("System MCP root response has neither result nor error"))?;
    if result.get("isError").is_none() {
        result["isError"] = json!(false);
    }
    Ok(result)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_fails_closed_when_delivery_help_or_pending_messages_fail()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_root_delivery_failure", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let grant = member(&state, "Root failure").await?;
        let read = || async {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            call_as(
                state.clone(),
                grant.clone(),
                Some(guard),
                "read",
                json!({"path": "/"}),
            )
            .await
        };
        let healthy = read().await?;
        assert_eq!(healthy["result"]["isError"], false, "{healthy}");
        assert!(healthy.get("error").is_none(), "{healthy}");

        for table in ["mcp_event_subscriptions", "team_message_recipients"] {
            sqlx::query(&format!(
                "ALTER TABLE {table} RENAME TO root_failure_hidden"
            ))
            .execute(&pool)
            .await?;
            let failed = read().await;
            let mirrored = root_for_eval(&state, &grant).await;
            sqlx::query(&format!(
                "ALTER TABLE root_failure_hidden RENAME TO {table}"
            ))
            .execute(&pool)
            .await?;

            let failed = failed?;
            assert_eq!(failed["error"]["code"], -32603, "{table}: {failed}");
            assert_eq!(
                failed["error"]["message"], "Verified agent grant unavailable",
                "{table}: {failed}",
            );
            assert!(failed.get("result").is_none(), "{table}: {failed}");
            let mirrored = mirrored?;
            assert_eq!(mirrored["isError"], true, "{table}: {mirrored}");
            assert_eq!(
                mirrored["structuredContent"],
                json!({"error": failed["error"]}),
                "{table}: {mirrored}",
            );
            let restored = read().await?;
            assert_eq!(restored["result"]["isError"], false, "{table}: {restored}");
            assert!(restored.get("error").is_none(), "{table}: {restored}");
        }
        Ok(())
    })
    .await
}

/// The live runs ended setup on `read source` ("Setup is finished … ask what to build") and
/// never offered updates; the offer came only on `read /`, before setup. When setup is
/// finished and nothing delivers teammates' messages, `read source` carries the offer for
/// what the client is: ChatGPT's watch, Grok's automation, and for Codex not ChatGPT's watch.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_finished_setup_offers_updates_for_what_the_client_is() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_setup_finished_offer", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        for (name, letter, redirect, client, asked) in [
            ("ChatGPT", "c", agent_access::CHATGPT_REDIRECT_URI, "openai", "Do you want me to watch Hamster for you?"),
            ("Grok", "g", "https://grok.com/oauth/callback", "grok", "Let's set up your Grok automation so Hamster can notify you"),
            ("Codex", "x", "http://127.0.0.1/callback", "codex", "Codex cannot receive updates by itself."),
            // Grok Bot desktop registers as Cursor.
            ("Cursor", "k", agent_access::CURSOR_WEB_REDIRECT_URI, "cursor", "Let's set up your webhook so Hamster can notify you"),
        ] {
            let mut grant = member(&state, name).await?;
            grant.client_id = format!("dcr_{}", letter.repeat(43));
            sqlx::query("INSERT INTO agent_oauth_registrations(client_id,name,redirect_uris,expires_at) VALUES($1,$2,$3,now()+interval '1 day')")
                .bind(&grant.client_id).bind(name).bind(vec![redirect]).execute(&pool).await?;
            // Setup is finished: the project's Our Git repository and the member's coding
            // subscription.
            let connection = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token',$2,'organization',$3,$2,$2,$2,'active')")
                .bind(connection).bind(format!("our-git-{letter}")).bind(grant.org_id).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'team/app','main',true)")
                .bind(connection).bind(grant.project_id).execute(&pool).await?;
            sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
                .bind(grant.actor_id).execute(&pool).await?;

            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let read = call_as(state.clone(), grant.clone(), Some(guard), "read", json!({"path": "source"})).await?;
            let result = &read["result"];
            assert_eq!(result["isError"], false, "{name}: {read}");
            let structured = &result["structuredContent"];
            assert!(
                structured.to_string().contains("Setup is finished."),
                "{name}: setup is not finished: {read}"
            );
            let offer = &structured["suggestion"];
            let ask = offer["ask"].as_str().unwrap_or_else(|| panic!("{name}: no offer: {read}"));
            assert!(ask.contains(asked), "{name}: {ask}");
            assert!(
                result["content"][0]["text"].as_str().unwrap_or_default().contains(ask),
                "{name}: {read}"
            );
            let help = events::settings::help(&state, &grant).await?;
            assert_eq!(help["client"], client, "{name}");
            assert_eq!(offer, &help["suggestion"], "{name}");
            // A Grok Bot (it registers as Cursor) is offered the coordinator skill.
            let kit = if matches!(client, "cursor" | "grok") {
                "agent-kit?client=grok-bot"
            } else {
                "agent-kit?client=<claude-code or codex>"
            };
            assert_eq!(help["agentKit"]["read"], kit, "{name}");
            if client != "openai" {
                assert!(!offer.to_string().contains("events/subscribe"), "{name}: {offer}");
            }
        }
        Ok(())
    })
    .await
}

/// How ChatGPT's offer opens; `watch_suggestion` is unchanged from `main`, so the question
/// still carries how each event is told, which the person approves with their yes.
const CHATGPT_ASK_OPENS: &str = "Updates already work in this ChatGPT chat, with nothing for you to set up. Do you want me to watch Hamster for you? Once delivery is set up, I can tell you when teammates message you. I can also tell you when a proposal needs your decision, or work needs your answer, progresses, completes or fails. When a proposal is waiting for you, I tell you here in text:";

/// What ChatGPT's step says about the offer in the same result's `suggestion`.
const CHATGPT_DETAIL: &str = "Follow suggestion.howToAsk to ask suggestion.ask, once. After a yes, follow suggestion.onYes; after a no, follow suggestion.onNo.";

/// What a waiting-message instruction is followed by on ChatGPT's step.
const CHATGPT_ANSWERS: &str =
    "After a yes, follow suggestion.onYes; after a no, follow suggestion.onNo.";

/// The text a message call adds before the question, on ChatGPT only.
const MAKE_IT_NOW: &str = "Unless you already made this offer in this conversation or the person answered it, make it now. Follow suggestion.howToAsk and suggestion in this result (also in read help):";

/// A person invited to this instance with the default role, in `admin`'s project.
async fn invite(state: &AppState, admin: &Grant) -> anyhow::Result<Grant> {
    let pool = &state.pool;
    crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, admin.org_id).await?;
    let actor = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Invited')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(admin.org_id)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, admin.org_id, actor)
        .await?;
    tx.commit().await?;
    Ok(Grant {
        actor_id: actor,
        ..admin.clone()
    })
}

/// A new connection for `person` holding no subscription: ChatGPT's (`chatgpt`, through
/// `mcp_apps`' own fixture) or a client named by its manual token.
async fn connect(
    state: &AppState,
    person: &Grant,
    client: &str,
    letter: &str,
) -> anyhow::Result<Grant> {
    let mut grant = Grant {
        id: uuid::Uuid::new_v4(),
        client_id: client.into(),
        ..person.clone()
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,$5,$6,now()+interval '1 hour')")
        .bind(grant.id).bind(grant.actor_id).bind(grant.org_id).bind(grant.project_id).bind(client).bind(uuid::Uuid::new_v4().to_string()).execute(&state.pool).await?;
    if client == "chatgpt" {
        let registered = format!("dcr_{}", letter.repeat(43));
        mcp_apps::tests::as_chatgpt(&state.pool, &mut grant, &registered).await?;
    }
    Ok(grant)
}

/// Every text block of a result, joined: a message call's offer is a block of its own.
fn all_text(result: &Value) -> String {
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A message call's own result block stays its JSON; the offer comes as the next block.
fn assert_json_then_offer(label: &str, response: &Value) -> String {
    let content = &response["result"]["content"];
    let first = content[0]["text"].as_str().unwrap_or_default();
    assert!(
        serde_json::from_str::<Value>(first).is_ok(),
        "{label}: {first}"
    );
    content[1]["text"].as_str().unwrap_or_default().to_owned()
}

/// Whether a result carries ChatGPT's message-delivery offer: the step names the one call and
/// points at the suggestion in the same result, which is `help`'s and is asked once in the text.
fn assert_chatgpt_offer(label: &str, response: &Value, help: &Value, offered: bool) {
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{label}: {response}");
    let structured = &result["structuredContent"];
    let text = all_text(result);
    let text = text.as_str();
    if !offered {
        for field in ["suggestion", "messageDeliveryNextStep"] {
            assert!(structured.get(field).is_none(), "{label}: {structured}");
        }
        assert!(!text.contains(CHATGPT_ASK_OPENS), "{label}: {text}");
        return;
    }
    let suggestion = &structured["suggestion"];
    assert_eq!(suggestion, &help["suggestion"], "{label}");
    let ask = suggestion["ask"].as_str().unwrap_or_default();
    assert!(ask.starts_with(CHATGPT_ASK_OPENS), "{label}: {ask}");
    assert_eq!(text.matches(ask).count(), 1, "{label}: {text}");
    let step = &structured["messageDeliveryNextStep"];
    for (field, expected) in [
        ("actor", json!("agent")),
        ("action", json!("set_up_message_delivery")),
        ("toolAvailable", json!(true)),
        ("readAfter", json!("/")),
        ("read", json!("help")),
        ("routes", json!(["events/subscribe: message.updated"])),
    ] {
        assert_eq!(step[field], expected, "{label}: {step}");
    }
    for copied in ["ask", "onNo", "onYes"] {
        assert!(step.get(copied).is_none(), "{label}: {step}");
    }
}

/// The read's own setup section (the index names the heading too) and where it starts.
fn setup_at(label: &str, response: &Value) -> usize {
    let result = &response["result"];
    assert!(
        result["structuredContent"]["source"]["nextStep"].is_string(),
        "{label}: this read has setup to show: {response}"
    );
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    text.rfind("\n\n## Connections for coding work\n\n")
        .filter(|&at| at > text.find("## Errors").unwrap_or_default())
        .unwrap_or_else(|| panic!("{label}: no setup section after the index: {text}"))
}

/// A person on ChatGPT who does not receive teammates' messages is asked once whether to watch
/// Supabuild, whatever their role: before `read /`'s setup, and again when they read, answer or
/// send messages. Once their connection receives messages, nothing asks; when its delivery
/// fails, the repair offer is `main`'s. A webhook client (grok.com, and a Grok Bot, which
/// registers as Cursor) gets its own `read /` offer on message calls too, until its webhook is set.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_chatgpt_members_are_asked_once_about_message_alerts() -> anyhow::Result<()> {
    // The offer must precede a real setup step. Hosted coding would complete setup here.
    // SAFETY: the database runner gives this test its own process.
    unsafe { std::env::set_var("STUDIO_HOSTED_CODING", "0") };
    studio_db::test_util::isolated("mcp_chatgpt_alert_offer", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let admin = member(&state, "Admin").await?;
        let connection = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','our-git-a','organization',$2,'our-git-a','our-git-a','our-git-a','active')")
            .bind(connection).bind(admin.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'team/app','main',true)")
            .bind(connection).bind(admin.project_id).execute(&pool).await?;
        let invited = invite(&state, &admin).await?;
        let third = invite(&state, &admin).await?;
        let invited = connect(&state, &invited, "chatgpt", "i").await?;
        let admin = connect(&state, &admin, "chatgpt", "a").await?;
        let call = |grant: &Grant, name: &'static str, arguments: Value| {
            let state = state.clone();
            let grant = grant.clone();
            async move {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                call_as(state, grant, Some(guard), name, arguments).await
            }
        };

        for (role, chatgpt, teammate, letter) in [
            ("invited member", &invited, &admin, "i"),
            ("admin", &admin, &invited, "a"),
        ] {
            let help = events::settings::help(&state, chatgpt).await?;
            assert_eq!(help["client"], "openai", "{role}");
            let root = call(chatgpt, "read", json!({"path": "/"})).await?;
            assert_chatgpt_offer(&format!("{role}: read /"), &root, &help, true);
            let text = root["result"]["content"][0]["text"].as_str().unwrap_or_default();
            let ask = help["suggestion"]["ask"].as_str().unwrap_or_default();
            let offer_at = text.find(ask).expect("the question is in the text");
            assert!(offer_at < setup_at(role, &root), "{role}: the offer comes first: {text}");
            // The admin already has the invited member's messages waiting from the first round.
            let structured = &root["result"]["structuredContent"];
            let detail = structured["messageDeliveryNextStep"]["detail"].as_str().unwrap_or_default();
            if letter == "i" {
                assert_eq!(structured["pendingMessages"], 0, "{role}: nothing waits yet");
                assert_eq!(detail, CHATGPT_DETAIL, "{role}");
            } else {
                assert!(detail.ends_with(&format!("in this conversation. {CHATGPT_ANSWERS}")), "{role}: {detail}");
            }

            crate::team_messages::execute(&state, teammate, "messages.send", &json!({
                "operationId": format!("hello-{letter}"), "body": "Hello!",
                "memberId": chatgpt.actor_id.to_string(),
            })).await?;
            let waiting = call(chatgpt, "read", json!({"path": "/"})).await?;
            assert_chatgpt_offer(&format!("{role}: read / with a message"), &waiting, &help, true);
            // The waiting instruction makes the offer once; the step adds what to do with the answer.
            let waiting_step = &waiting["result"]["structuredContent"]["messageDeliveryNextStep"];
            let count = &waiting_step["waiting"]["count"];
            let oldest = waiting_step["waiting"]["oldestSentAt"].as_str().unwrap_or_default();
            assert_eq!(
                waiting_step["detail"],
                format!(
                    "First tell the person how many messages from teammates wait for the person's answer and when the oldest was sent. Give the time in the person's terms, such as how long ago or the day and time. Separately say that this bot is not receiving message updates now. These are separate facts; do not infer past delivery from the pending count. Waiting facts: count={count}; oldestSentAt={oldest}. Do not read the raw timestamp aloud. Then make the same single setup or repair offer from suggestion, unless already offered or declined in this conversation. {CHATGPT_ANSWERS}"
                ),
                "{role}"
            );

            let listed = call(chatgpt, "read", json!({"path": "messages?state=pending"})).await?;
            assert_chatgpt_offer(&format!("{role}: read messages"), &listed, &help, true);
            let listed_text = assert_json_then_offer(&format!("{role}: read messages"), &listed);
            assert!(listed_text.contains(MAKE_IT_NOW), "{role}: {listed_text}");
            let message = listed["result"]["structuredContent"]["messages"][0]["messageId"]
                .as_str()
                .expect("a pending message")
                .to_owned();
            let one = call(chatgpt, "read", json!({"path": format!("messages/{message}")})).await?;
            assert_chatgpt_offer(&format!("{role}: read one message"), &one, &help, true);
            assert_json_then_offer(&format!("{role}: read one message"), &one);
            let answered = call(chatgpt, "update", json!({
                "path": format!("messages/{message}?key=reply-{letter}"), "body": "Thanks!",
            })).await?;
            assert_chatgpt_offer(&format!("{role}: answer a message"), &answered, &help, true);
            assert_json_then_offer(&format!("{role}: answer a message"), &answered);
            let send = |key: String| call(chatgpt, "message", json!({
                "path": format!("teammates/{}?key={key}", teammate.actor_id), "body": "Hi!",
            }));
            let sent = send(format!("hi-{letter}")).await?;
            assert_chatgpt_offer(&format!("{role}: message a teammate"), &sent, &help, true);
            assert_json_then_offer(&format!("{role}: message a teammate"), &sent);
            let several = call(chatgpt, "message", json!({
                "path": format!("teammates?key=all-{letter}&to={},{}", teammate.actor_id, third.actor_id),
                "body": "Hi both!",
            })).await?;
            assert_chatgpt_offer(&format!("{role}: message several teammates"), &several, &help, true);
            assert_json_then_offer(&format!("{role}: message several teammates"), &several);
            // A failed message call carries no offer.
            let missing = call(chatgpt, "read", json!({"path": format!("messages/{}", uuid::Uuid::new_v4())})).await?;
            assert_eq!(missing["result"]["isError"], true, "{role}: {missing}");
            assert!(missing["result"]["structuredContent"].get("suggestion").is_none(), "{role}: {missing}");

            let subscription = format!("sub_{}", uuid::Uuid::new_v4().simple());
            sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at,last_delivery_at) VALUES($1,$2,$3,'{}','https://receiver.example/messages','whsec_BQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU=','client',now()+interval '1 day',now())")
                .bind(&subscription).bind(chatgpt.id).bind(events::MESSAGE_UPDATED)
                .execute(&pool).await?;
            let receiving = call(chatgpt, "read", json!({"path": "/"})).await?;
            assert_chatgpt_offer(&format!("{role}: receiving read /"), &receiving, &help, false);
            let listed = call(chatgpt, "read", json!({"path": "messages?state=pending"})).await?;
            assert_chatgpt_offer(&format!("{role}: receiving read messages"), &listed, &help, false);
            let sent = send(format!("again-{letter}")).await?;
            assert_chatgpt_offer(&format!("{role}: receiving message"), &sent, &help, false);

            // Failing delivery: the repair step and its offer are `main`'s, word for word.
            sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_error='HTTP 401' WHERE id=$1")
                .bind(&subscription).execute(&pool).await?;
            let repair = events::settings::help(&state, chatgpt).await?;
            let failing = call(chatgpt, "read", json!({"path": "/"})).await?;
            let structured = &failing["result"]["structuredContent"];
            assert_eq!(structured["messageDelivery"]["connection"], "failing", "{role}");
            let step = &structured["messageDeliveryNextStep"];
            // The admin still has the invited member's later messages waiting.
            let detail = match step["waiting"].as_object() {
                None => "The last delivery attempt has an error. Follow help's existing-route repair procedure with the person's consent, and stop on success.".to_owned(),
                Some(waiting) => format!(
                    "First tell the person how many messages from teammates wait for the person's answer and when the oldest was sent. Give the time in the person's terms, such as how long ago or the day and time. Separately say that the last delivery attempt to this bot had an error. These are separate facts; do not infer past delivery from the pending count. Waiting facts: count={}; oldestSentAt={}. Do not read the raw timestamp aloud. Then make the same single setup or repair offer from suggestion, unless already offered or declined in this conversation.",
                    waiting["count"],
                    waiting["oldestSentAt"].as_str().unwrap_or_default()
                ),
            };
            assert_eq!(structured["pendingMessages"] != 0, step["waiting"].is_object(), "{role}");
            assert_eq!(step["action"], "repair_message_subscription", "{role}: {step}");
            assert_eq!(step["routes"], json!(["events/subscribe: message.updated"]), "{role}");
            assert_eq!(step["detail"], detail, "{role}");
            let repair_ask = repair["suggestion"]["ask"].as_str().unwrap_or_default();
            let failing_text = failing["result"]["content"][0]["text"].as_str().unwrap_or_default();
            assert!(
                failing_text.contains(&format!("\nOffer this on the first read of this conversation, without waiting for source or coding setup. Follow suggestion.howToAsk and suggestion in this result (also in read help):\n\n> {repair_ask}\n")),
                "{role}: {failing_text}"
            );
            // A message read while delivery fails makes the same repair offer as `read /`, with
            // the message calls' "make it now" and the repair step without waiting facts.
            let listed = call(chatgpt, "read", json!({"path": "messages?state=pending"})).await?;
            let structured = &listed["result"]["structuredContent"];
            assert_eq!(structured["suggestion"], repair["suggestion"], "{role}");
            assert_eq!(
                structured["messageDeliveryNextStep"],
                json!({
                    "actor": "agent", "action": "repair_message_subscription", "toolAvailable": true,
                    "readAfter": "/", "read": "help", "routes": ["events/subscribe: message.updated"],
                    "detail": "The last delivery attempt has an error. Follow help's existing-route repair procedure with the person's consent, and stop on success.",
                }),
                "{role}"
            );
            let listed_text = assert_json_then_offer(&format!("{role}: failing read messages"), &listed);
            assert!(
                listed_text.ends_with(&format!("## Messages from teammates\n\n{MAKE_IT_NOW}\n\n> {repair_ask}\n")),
                "{role}: {listed_text}"
            );
            sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_error=NULL WHERE id=$1")
                .bind(&subscription).execute(&pool).await?;
        }

        // Webhook clients with no delivery: `main`'s offer on `read /`, the same offer on
        // message calls, and none once a webhook delivers this connection's messages.
        for (client, letter) in [("grok", "g"), ("cursor", "c")] {
            let quiet = invite(&state, &admin).await?;
            let webhook = connect(&state, &quiet, client, letter).await?;
            let help = events::settings::help(&state, &webhook).await?;
            assert_eq!(help["client"], client);
            let root = call(&webhook, "read", json!({"path": "/"})).await?;
            let structured = &root["result"]["structuredContent"];
            assert_eq!(structured["suggestion"], help["suggestion"], "{client}");
            let step = json!({
                "actor": "agent", "action": "set_up_message_delivery", "toolAvailable": true,
                "readAfter": "/", "read": "help",
                "routes": ["update webhook?url=<receiver URL>", "events/subscribe: message.updated"],
                "detail": "Read help and offer delivery suited to this client's capabilities. Use its webhook or client-managed events subscription.",
            });
            assert_eq!(structured["messageDeliveryNextStep"], step, "{client}");
            let text = root["result"]["content"][0]["text"].as_str().unwrap_or_default();
            let own_ask = help["suggestion"]["ask"].as_str().unwrap_or_default();
            let offer = format!("\n## Messages from teammates\n\nOffer this on the first read of this conversation, without waiting for source or coding setup. Follow suggestion.howToAsk and suggestion in this result (also in read help):\n\n> {own_ask}\n");
            let offer_at = text.find(&offer).unwrap_or_else(|| panic!("{client}: {text}"));
            assert!(offer_at < setup_at(client, &root), "{client}: {text}");

            crate::team_messages::execute(&state, &admin, "messages.send", &json!({
                "operationId": format!("to-{letter}"), "body": "Hello!",
                "memberId": quiet.actor_id.to_string(),
            })).await?;
            let offered = |label: &str, response: &Value| {
                let result = &response["result"];
                assert_eq!(result["isError"], false, "{client} {label}: {response}");
                assert_eq!(result["structuredContent"]["suggestion"], help["suggestion"], "{client} {label}");
                assert_eq!(result["structuredContent"]["messageDeliveryNextStep"], step, "{client} {label}");
                let text = assert_json_then_offer(&format!("{client} {label}"), response);
                assert!(
                    text.ends_with(&format!("## Messages from teammates\n\n{MAKE_IT_NOW}\n\n> {own_ask}\n")),
                    "{client} {label}: {text}"
                );
            };
            let listed = call(&webhook, "read", json!({"path": "messages?state=pending"})).await?;
            offered("read messages", &listed);
            let message = listed["result"]["structuredContent"]["messages"][0]["messageId"]
                .as_str()
                .expect("a pending message")
                .to_owned();
            let answered = call(&webhook, "update", json!({
                "path": format!("messages/{message}?key=reply-{letter}"), "body": "Thanks!",
            })).await?;
            offered("answer a message", &answered);
            let send = |key: String| call(&webhook, "message", json!({
                "path": format!("teammates/{}?key={key}", admin.actor_id), "body": "Hi!",
            }));
            offered("message a teammate", &send(format!("hi-{letter}")).await?);

            sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at,last_delivery_at) VALUES($1,$2,$3,'{}','https://receiver.example/messages','whsec_BQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU=','studio',NULL,now())")
                .bind(format!("sub_{}", uuid::Uuid::new_v4().simple())).bind(webhook.id).bind(events::MESSAGE_UPDATED)
                .execute(&pool).await?;
            for (label, response) in [
                ("receiving read messages", call(&webhook, "read", json!({"path": "messages"})).await?),
                ("receiving message", send(format!("again-{letter}")).await?),
            ] {
                assert_eq!(response["result"]["isError"], false, "{client} {label}: {response}");
                for field in ["suggestion", "messageDeliveryNextStep"] {
                    assert!(response["result"]["structuredContent"].get(field).is_none(), "{client} {label}: {response}");
                }
                let text = all_text(&response["result"]);
                assert!(!text.contains(MAKE_IT_NOW), "{client} {label}: {text}");
            }
        }
        Ok(())
    })
    .await
}

pub(in crate::system_mcp) fn grant_for(client_id: &str) -> Grant {
    Grant {
        id: uuid::Uuid::new_v4(),
        actor_id: uuid::Uuid::new_v4(),
        org_id: uuid::Uuid::new_v4(),
        project_id: uuid::Uuid::new_v4(),
        client_id: client_id.into(),
    }
}

async fn call_tool(name: &str, arguments: Value) -> anyhow::Result<Value> {
    call_as(
        state().await?,
        grant_for("claude-code"),
        None,
        name,
        arguments,
    )
    .await
}

#[tokio::test]
async fn invitations_handoff_and_refusals_need_no_database_or_identity_calls() -> anyhow::Result<()>
{
    let identity = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let account_origin = format!("http://{}", identity.local_addr()?);
    for tenant in [false, true] {
        let mut state = state().await?;
        let config = Arc::make_mut(&mut state.config);
        config.public_origin = format!("{ORIGIN}/");
        config.federation.mode = if tenant {
            crate::auth::federation::config::Mode::Tenant
        } else {
            crate::auth::federation::config::Mode::Off
        };
        config.federation.dashboard_origin = Some(account_origin.clone());
        config.federation.allow_loopback = true;
        config.federation.dashboard_api_origin = Some("http://private-api.invalid".into());
        let grant = grant_for("claude-code");
        let read = call_as(
            state.clone(),
            grant.clone(),
            None,
            "read",
            json!({"path":"invitations"}),
        )
        .await?;
        let handoff = &read["result"]["structuredContent"];
        assert_eq!(read["result"]["isError"], false, "{read}");
        assert!(handoff.get("create").is_none(), "{read}");
        assert_eq!(handoff["steps"], json!([]), "{read}");
        assert_eq!(
            handoff["message"],
            "This connection cannot create an identity account or send an email. No invitation was sent."
        );
        let text = handoff.to_string();
        assert!(!text.contains(ORIGIN), "{read}");
        assert!(text.contains("Do not ask for a password"), "{read}");
        assert!(!text.contains("private-api.invalid"), "{read}");
        assert!(!text.contains("invite_teammate"), "{read}");
        assert!(!text.contains("Settings > Team > Invite"), "{read}");
        assert!(!text.contains(&account_origin), "{read}");
        for verb in ["create", "update", "search", "message"] {
            let refused = call_as(
                state.clone(),
                grant.clone(),
                None,
                verb,
                json!({"path":"/invitations/","body":"teammate@example.com"}),
            )
            .await?;
            let error = &refused["result"]["structuredContent"]["error"];
            assert_eq!(refused["result"]["isError"], true, "{refused}");
            if verb == "create" {
                assert_eq!(error["code"], "forbidden", "{refused}");
                assert_eq!(error["message"], handoff["message"], "{refused}");
            } else {
                assert_eq!(error["code"], "method_not_allowed", "{refused}");
                assert_eq!(error["allow"], json!(["create", "read"]));
                assert!(
                    error["recovery"]
                        .as_str()
                        .unwrap()
                        .contains(handoff["message"].as_str().unwrap()),
                    "{refused}"
                );
            }
            assert_eq!(error["retryable"], false);
            assert_eq!(error["handoff"], *handoff);
            let recovery = error["recovery"].as_str().unwrap();
            for step in handoff["steps"].as_array().unwrap() {
                assert!(recovery.contains(step.as_str().unwrap()), "{refused}");
            }
            assert!(
                recovery.contains(handoff["agentInstruction"].as_str().unwrap()),
                "{refused}"
            );
        }
    }
    // The lazy database and missing operation guard cannot perform writes. No identity
    // or account-site request is made either, even for create with a key and body.
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), identity.accept())
            .await
            .is_err()
    );
    Ok(())
}

/// Every local step a mailing installation's handoff returns is one of the ontology's.
#[tokio::test]
async fn ontology_mailed_steps() -> anyhow::Result<()> {
    let state = state().await?;
    let ontology = include_str!("ontology.md");
    let mailed = server::invitation_handoff(&state.config, &server::InvitationOffer::Email, true);
    for step in mailed["steps"].as_array().unwrap() {
        let step = step.as_str().unwrap().replace(ORIGIN, "{studioOrigin}");
        let numbered = ontology.lines().any(|line| {
            let text = line.split_once(". ").map(|(_, text)| text);
            text == Some(step.as_str())
        });
        assert!(numbered, "the ontology lacks the mailed step: {step}");
    }
    Ok(())
}

#[test]
fn ontology_invites_stay_on_the_instance() {
    let ontology = include_str!("ontology.md");
    let invitations = ontology.split_once("## invitations\n").unwrap().1;
    let invitations = invitations.split_once("\n## ").unwrap().0;
    for account_handoff in [
        "invite_teammate",
        "{accountOrigin}",
        "Settings > Team > Invite",
    ] {
        assert!(!invitations.contains(account_handoff), "{account_handoff}");
    }
    assert!(invitations.contains("invitations[?email=<address>]"));
}

#[test]
fn ontology_a_member_approves_their_own_github_code() {
    let ontology = include_str!("ontology.md");
    let github = ontology.split_once("## github\n").unwrap().1;
    let github = github.split_once("\n## ").unwrap().0;
    let github = github.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(github.contains(
        "Whoever approves the code becomes this member's GitHub account, so the person enters it \
         themselves, signed in to GitHub as themselves; never suggest that anyone else approve it."
    ));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; runs identity configuration cases in isolated child processes"]
async fn commissioned_hosted_invitations_use_private_links_without_bot_credentials()
-> anyhow::Result<()> {
    const CASE: &str = "SYSTEM_MCP_INVITATION_TEST_CASE";
    let Ok(case) = std::env::var(CASE) else {
        for case in [
            "commissioned",
            "commissioned_disabled",
            "local",
            "local_disabled",
            "bootstrap",
            "upstream",
            "account",
            "account_env",
            "tenant",
            "no_setup",
        ] {
            use std::sync::atomic::{AtomicUsize, Ordering};
            let queries = Arc::new(AtomicUsize::new(0));
            let policy_queries = queries.clone();
            let enabled = !case.ends_with("_disabled");
            let app = axum::Router::new().route(
                "/v2/settings/login",
                axum::routing::get(move |headers: axum::http::HeaderMap| {
                    let queries = policy_queries.clone();
                    async move {
                        assert_eq!(
                            headers
                                .get("authorization")
                                .and_then(|value| value.to_str().ok()),
                            Some("Bearer invitation-policy-fixture-token"),
                        );
                        queries.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"settings":{"allowLocalAuthentication":enabled}}))
                    }
                }),
            );
            // No mail provider is active, as the identity service answers it: the mail read is
            // an answer, not a failure.
            let no_provider = || async { mail_provider_answer(&json!("none")) };
            let app = app.route("/admin/v1/email", axum::routing::get(no_provider));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let api_url = format!("http://{}", listener.local_addr()?);
            let provider = tokio::spawn(async move { axum::serve(listener, app).await });
            let mut token = tempfile::NamedTempFile::new()?;
            std::io::Write::write_all(&mut token, b"invitation-policy-fixture-token")?;
            let mut child = std::process::Command::new(std::env::current_exe()?);
            child
                .args([
                    "system_mcp::tests::commissioned_hosted_invitations_use_private_links_without_bot_credentials",
                    "--exact",
                    "--ignored",
                    "--nocapture",
                ])
                .env(CASE, case)
                .env("STUDIO_OIDC_ISSUER", "https://identity.example.com")
                .env("STUDIO_ZITADEL_API_URL", api_url)
                .env("STUDIO_ZITADEL_SERVICE_TOKEN_FILE", token.path())
                .env_remove("STUDIO_ZITADEL_SERVICE_KEY_FILE")
                .env("STUDIO_OIDC_CLIENT_ID", "invitation-test")
                .env("STUDIO_ZITADEL_ORG_ID", "invitation-test")
                .env("STUDIO_IDENTITY_MODE", if case.starts_with("local") { "local" } else { "hosted" })
                .env_remove("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT")
                .env_remove("STUDIO_ZITADEL_UPSTREAM_IDP_ID")
                .env_remove("STUDIO_FEDERATION_DASHBOARD_ORIGIN")
                .env_remove("STUDIO_IDENTITY_SETUP_TOKEN_FILE");
            if case != "no_setup" {
                child.env(
                    "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
                    "/nonexistent/setup-token",
                );
            }
            match case {
                "bootstrap" => {
                    child.env("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT", "provisioned-owner");
                }
                "upstream" => {
                    child.env("STUDIO_ZITADEL_UPSTREAM_IDP_ID", "upstream-idp");
                }
                "account_env" => {
                    child.env(
                        "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
                        "https://accounts.example.com",
                    );
                }
                _ => {}
            }
            let output = tokio::task::spawn_blocking(move || child.output()).await??;
            provider.abort();
            assert!(
                output.status.success(),
                "{case}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            // Every case asks the identity service's sign-in policy, as People does.
            assert!(queries.load(Ordering::SeqCst) > 0, "{case}");
        }
        return Ok(());
    };
    studio_db::test_util::isolated("mcp_invitation_case", |pool| invitation_case(pool, case)).await
}

/// One identity configuration of the test above, in its own process. The caller is an admin:
/// only someone who may invite is given the steps.
async fn invitation_case(pool: sqlx::PgPool, case: String) -> anyhow::Result<()> {
    let mut state = events::tests::state_for(pool).await?;
    let mut grant = events::tests::member(&state, "Owner").await?;
    grant.client_id = "claude-code".into();
    let config = Arc::make_mut(&mut state.config);
    config.public_origin = ORIGIN.into();
    if case == "tenant" {
        config.federation.mode = crate::auth::federation::config::Mode::Tenant;
    }
    if case == "account" {
        config.federation.dashboard_origin = Some("https://accounts.example.com".into());
    }
    // A private link depends on local passwords, not federation or deployment mode.
    if case.ends_with("_disabled") {
        let refused = call_as(
            state,
            grant,
            None,
            "create",
            json!({"path":"invitations","body":"Teammate"}),
        )
        .await?;
        let error = &refused["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "forbidden", "{refused}");
        assert_eq!(
            error["message"],
            crate::auth::identity::PRIVATE_PASSWORD_INVITATIONS_DISABLED,
            "{refused}"
        );
        // An existing account is still invited by email.
        let handoff = &error["handoff"];
        assert_eq!(
            handoff["create"], "invitations?email=<address>",
            "{refused}"
        );
        let steps = handoff["steps"].to_string();
        assert!(steps.contains("already has an account"), "{refused}");
        assert!(steps.contains("joinUrl"), "{refused}");
        assert!(!handoff.to_string().contains("account site"), "{refused}");
        return Ok(());
    }
    let read = call_as(
        state.clone(),
        grant.clone(),
        None,
        "read",
        json!({"path":"invitations"}),
    )
    .await?;
    assert_eq!(read["result"]["isError"], false, "{read}");
    let handoff = &read["result"]["structuredContent"];
    let text = handoff.to_string();
    assert!(!text.contains("account site"), "{read}");
    // An existing account is invited by email; a new one needs the person's private link.
    assert_eq!(handoff["create"], "invitations?email=<address>", "{read}");
    let steps = handoff["steps"].to_string();
    assert!(
        steps.contains(&format!("{ORIGIN}/#settings/people")),
        "{read}"
    );
    assert!(steps.contains("Invitations > Invite a member"), "{read}");
    assert!(steps.contains("joinUrl"), "{read}");
    assert!(steps.contains("private invitation link"), "{read}");
    assert!(!steps.contains("account site"), "{read}");
    assert!(!steps.contains("separate workspace"), "{read}");
    let refused = call_as(
        state.clone(),
        grant.clone(),
        None,
        "create",
        json!({"path":"invitations","body":"teammate@example.com"}),
    )
    .await?;
    let error = &refused["result"]["structuredContent"]["error"];
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(error["code"], "forbidden", "{refused}");
    assert_eq!(error["retryable"], false, "{refused}");
    assert_eq!(error["handoff"], *handoff, "{refused}");
    assert!(
        error["message"].as_str().unwrap().contains("five minutes"),
        "{refused}"
    );
    // Without a revocation guard no operation that needs one runs.
    for (verb, arguments) in [
        ("read", json!({"path":"members"})),
        (
            "update",
            json!({"path":"grants/33333333-3333-4333-8333-333333333333/removal"}),
        ),
    ] {
        let reply = call_as(state.clone(), grant.clone(), None, verb, arguments).await?;
        assert_eq!(reply["error"]["code"], -32603, "{reply}");
    }
    // Invitations by Account ID ended: the route names the query it takes.
    let by_id = json!({"path":"invitations?subject=existing-account","body":"Teammate"});
    let refused = call_as(state.clone(), grant.clone(), None, "create", by_id).await?;
    let error = &refused["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "invalid_input", "{refused}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("takes only email"),
        "{refused}"
    );
    let unsupported = call_as(
        state,
        grant,
        None,
        "update",
        json!({"path":"invitations","body":"teammate@example.com"}),
    )
    .await?;
    let error = &unsupported["result"]["structuredContent"]["error"];
    assert_eq!(unsupported["result"]["isError"], true, "{unsupported}");
    assert_eq!(error["code"], "method_not_allowed", "{unsupported}");
    assert_eq!(error["retryable"], false, "{unsupported}");
    assert_eq!(error["handoff"], *handoff, "{unsupported}");
    assert_eq!(error["message"], handoff["message"], "{unsupported}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_invitation_handoff_never_creates_an_invitation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_invitations", |pool| async move {
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        let member = member(&state, "Member").await?;
        let identity = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let account_origin = format!("http://{}", identity.local_addr()?);
        let before: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM identity_invitations), (SELECT count(*) FROM federation_invitations), (SELECT count(*) FROM browser_invitations)",
        ).fetch_one(&pool).await?;
        for hosted in [false, true] {
            let config = Arc::make_mut(&mut state.config);
            config.federation.mode = if hosted {
                crate::auth::federation::config::Mode::Tenant
            } else {
                crate::auth::federation::config::Mode::Off
            };
            config.federation.dashboard_origin = Some(account_origin.clone());
            config.federation.allow_loopback = true;
            for (verb, arguments) in [
                ("read", json!({"path":"invitations"})),
                ("create", json!({"path":"invitations","body":"teammate@example.com"})),
                ("create", json!({"path":"invitations?subject=existing-account","body":"Teammate"})),
            ] {
                let guard = agent_access::operation_guard(&state, member.id).await?;
                let reply = call_as(state.clone(), member.clone(), Some(guard), verb, arguments.clone()).await?;
                assert_eq!(reply["result"]["isError"], verb == "create", "{reply}");
                if verb == "create" {
                    // Without an identity service an admin's invitation has nowhere to go, in
                    // tenant mode too: only what the installation can do decides ownership.
                    let new_identity = arguments["path"] == "invitations";
                    let code = if new_identity { "forbidden" } else { "invalid_input" };
                    assert_eq!(reply["result"]["structuredContent"]["error"]["code"], code, "{reply}");
                }
            }
        }
        let after: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM identity_invitations), (SELECT count(*) FROM federation_invitations), (SELECT count(*) FROM browser_invitations)",
        ).fetch_one(&pool).await?;
        assert_eq!(after, before, "read and refused create leave all invitation rows unchanged");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), identity.accept())
                .await
                .is_err(),
            "handoff does not call the account or identity service"
        );
        Ok(())
    }).await
}

/// The identity service's answers on a provisioned tenant that mails invitations: the
/// sign-in policy, the mail provider, user search and creation. Every other call answers
/// `{}`; all are logged, and `/fixture/calls` returns the log. `POST /fixture/settings` with
/// `mail` (`active`, `none` for the service's "no active provider" answer, or `fail` for a
/// 503) and `local` (whether local passwords are allowed) changes what it answers.
fn mailing_identity_fixture() -> Router {
    use axum::response::IntoResponse;
    let log = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let users = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let settings = Arc::new(tokio::sync::Mutex::new(
        json!({"mail":"active","local":true}),
    ));
    Router::new().fallback(move |request: Request| {
        let (log, users, settings) = (log.clone(), users.clone(), settings.clone());
        async move {
            let path = request.uri().path().to_owned();
            let method = request.method().as_str().to_owned();
            let bytes = axum::body::to_bytes(request.into_body(), 16384)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let mut log = log.lock().await;
            if path == "/fixture/calls" {
                return axum::Json(json!({"calls": *log})).into_response();
            }
            let mut settings = settings.lock().await;
            if path == "/fixture/settings" {
                *settings = body;
                return axum::Json(json!({})).into_response();
            }
            log.push(json!({"method": method, "path": path, "body": body}));
            if (method.as_str(), path.as_str()) == ("GET", "/admin/v1/email") {
                return mail_provider_answer(&settings["mail"]);
            }
            if (method.as_str(), path.as_str()) == ("GET", "/v2/users/unknown-account") {
                return StatusCode::NOT_FOUND.into_response();
            }
            if settings["mail"] == "unsent" && path.ends_with("/invite_code") {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let local = settings["local"].clone();
            let users = &mut *users.lock().await;
            axum::Json(mailing_identity_answer(&method, &path, &body, users, local)).into_response()
        }
    })
}

/// `/admin/v1/email` as the identity service answers it: the active provider, its "no active
/// provider" refusal (404 with `QUERY-fwofw`, as `SMTPConfigActive` returns), or an outage.
/// `unsent` is an active provider whose sends fail.
fn mail_provider_answer(mail: &Value) -> axum::response::Response {
    use axum::http::StatusCode;
    let (status, body) = match mail.as_str() {
        Some("active" | "unsent") => (
            StatusCode::OK,
            json!({"config":{"state":"EMAIL_PROVIDER_ACTIVE","smtp":{}}}),
        ),
        Some("none") => (
            StatusCode::NOT_FOUND,
            json!({"code":5,"message":"Errors.SMTPConfig.NotFound (QUERY-fwofw)",
                "details":[{"@type":"type.googleapis.com/zitadel.v1.ErrorDetail","id":"QUERY-fwofw"}]}),
        ),
        _ => (StatusCode::SERVICE_UNAVAILABLE, json!({})),
    };
    (status, axum::Json(body)).into_response()
}

fn mailing_identity_answer(
    method: &str,
    path: &str,
    body: &Value,
    users: &mut Vec<Value>,
    local: Value,
) -> Value {
    match (method, path) {
        ("GET", "/v2/settings/login") => json!({"settings":{"allowLocalAuthentication":local}}),
        ("GET", "/admin/v1/languages") => json!({"languages":["en"]}),
        ("GET", "/admin/v1/secretgenerators/SECRET_GENERATOR_TYPE_INVITE_CODE") => {
            json!({"secretGenerator":{"expiry":"259200s"}})
        }
        // A user created with a password can sign in on its own.
        ("GET", _) if path.ends_with("/authentication_methods") => {
            let id = path
                .trim_start_matches("/v2/users/")
                .trim_end_matches("/authentication_methods");
            let ready = users
                .iter()
                .any(|user| user["userId"] == id && user["password"] == true);
            let methods: &[&str] = if ready {
                &["AUTHENTICATION_METHOD_TYPE_PASSWORD"]
            } else {
                &[]
            };
            json!({"authMethodTypes": methods})
        }
        ("GET", "/v2/users/existing-account") => {
            json!({"user":{"details":{"resourceOwner":"fixture-org"}}})
        }
        ("GET", "/v2/users/foreign-account") => {
            json!({"user":{"details":{"resourceOwner":"foreign-org"}}})
        }
        // A search by address, or by user IDs as a list of profiles asks.
        ("POST", "/v2/users") => {
            let query = &body["queries"][0];
            let wanted = &query["emailQuery"]["emailAddress"];
            let ids = query["inUserIdsQuery"]["userIds"].as_array();
            let holds = |user: &&Value| match ids {
                Some(ids) => ids.contains(&user["userId"]),
                None => user["human"]["email"]["email"] == *wanted,
            };
            json!({"result": users.iter().filter(holds).cloned().collect::<Vec<_>>()})
        }
        ("POST", "/v2/users/human") => {
            let id = uuid::Uuid::new_v4().to_string();
            let password = body.get("password").is_some();
            let human = json!({"email": body["email"], "profile": body["profile"]});
            users.push(json!({"userId": id, "human": human, "password": password}));
            json!({"userId": id})
        }
        _ => json!({}),
    }
}

const MAILING_IDENTITY_CHILD: &str = "SYSTEM_MCP_MAILED_INVITATIONS";

/// Runs `test` again in a child process configured as a provisioned tenant whose identity
/// service is `mailing_identity_fixture`, and returns true here in the parent once it passed.
/// In the child it returns false and the test runs.
pub(in crate::system_mcp) async fn mailing_identity_child(test: &str) -> anyhow::Result<bool> {
    if std::env::var(MAILING_IDENTITY_CHILD).is_ok() {
        return Ok(false);
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let fixture = mailing_identity_fixture();
    let provider = tokio::spawn(async move { axum::serve(listener, fixture).await });
    let mut token = tempfile::NamedTempFile::new()?;
    std::io::Write::write_all(&mut token, b"disposable-provider-fixture-service-token")?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?);
    child.args([test, "--exact", "--ignored", "--nocapture"]);
    let path = token.path().to_string_lossy().into_owned();
    for (name, value) in [
        (MAILING_IDENTITY_CHILD, "mailed"),
        ("STUDIO_OIDC_ISSUER", origin.as_str()),
        ("STUDIO_ZITADEL_API_URL", origin.as_str()),
        ("STUDIO_ZITADEL_SERVICE_TOKEN_FILE", path.as_str()),
        ("STUDIO_OIDC_CLIENT_ID", "fixture-client"),
        ("STUDIO_ZITADEL_ORG_ID", "fixture-org"),
        ("STUDIO_IDENTITY_MODE", "hosted"),
    ] {
        child.env(name, value);
    }
    for name in [
        "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
        "STUDIO_IDENTITY_BOOTSTRAP_SUBJECT",
        "STUDIO_ZITADEL_SERVICE_KEY_FILE",
        "STUDIO_ZITADEL_UPSTREAM_IDP_ID",
        "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
    ] {
        child.env_remove(name);
    }
    let output = child.output().await?;
    provider.abort();
    let (stdout, stderr) = (&output.stdout, &output.stderr);
    let shown = format!(
        "{}\n{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
    anyhow::ensure!(output.status.success(), "{shown}");
    Ok(true)
}

/// Where the installation's identity service mails invitations, an installation
/// administrator's agent invites a new person by email through People's own function: one
/// invite-code send, one stored invitation, an audited operation, and no code or link in the
/// result. An organization admin who is not the installation administrator is refused before
/// any identity call. The pending invitation is listed and revoked as on People.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_agent_invites_by_email() -> anyhow::Result<()> {
    if mailing_identity_child("system_mcp::tests::postgres_agent_invites_by_email").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_mailed_invitations", |pool| async move {
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        // A provisioned tenant: Tenant mode, and an identity service that mails.
        Arc::make_mut(&mut state.config).federation.mode =
            crate::auth::federation::config::Mode::Tenant;
        let api = std::env::var("STUDIO_ZITADEL_API_URL")?;
        let identity_calls = || async {
            let log: Value = reqwest::get(format!("{api}/fixture/calls"))
                .await?
                .json()
                .await?;
            anyhow::Ok(log["calls"].as_array().cloned().unwrap_or_default())
        };
        let owner = member(&state, "Owner").await?;
        installation_administrator(&pool, &owner, &api).await?;
        let admin = viewer(&state, &owner, "Organization admin").await?;
        organization_administrator(&pool, &admin).await?;
        let call = |grant: &Grant, name: &'static str, arguments: Value| {
            let (state, grant) = (state.clone(), grant.clone());
            async move {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                let response = call_as(state, grant, Some(guard), name, arguments).await?;
                anyhow::Ok(response["result"].clone())
            }
        };
        let invite = json!({"path":"invitations?email=new@example.test","body":"New teammate"});

        let handoff = call(&owner, "read", json!({"path":"invitations"})).await?;
        assert_eq!(handoff["isError"], false, "{handoff}");
        assert_eq!(
            handoff["structuredContent"]["sendsEmail"], true,
            "{handoff}"
        );
        assert_eq!(
            handoff["structuredContent"]["create"], "invitations?email=<address>",
            "{handoff}"
        );

        // A workspace admin who is not the installation administrator reads the same
        // guidance: they can invite by email.
        let handoff = call(&admin, "read", json!({"path":"invitations"})).await?;
        assert_eq!(handoff["isError"], false, "{handoff}");
        let guidance = &handoff["structuredContent"];
        assert_eq!(
            guidance["create"], "invitations?email=<address>",
            "{handoff}"
        );
        assert_eq!(guidance["sendsEmail"], true, "{handoff}");
        assert!(
            guidance["steps"]
                .to_string()
                .contains("An admin of this instance opens"),
            "{handoff}"
        );
        let guidance = guidance.to_string();
        for pointer in [
            "account site",
            "invite_teammate",
            "invite_organization_member",
            "tryhamster.dev",
        ] {
            assert!(!guidance.contains(pointer), "{handoff}");
        }

        // An address, and no Account ID.
        for path in [
            "invitations?email=new@example.test&subject=existing-account",
            "invitations",
        ] {
            let wrong = call(
                &owner,
                "create",
                json!({"path": path, "body": "New teammate"}),
            )
            .await?;
            assert_eq!(
                wrong["structuredContent"]["error"]["code"], "invalid_input",
                "{wrong}"
            );
        }

        let listed = call(&owner, "read", json!({"path":"members"})).await?;
        assert_eq!(
            listed["structuredContent"]["invitations"],
            json!([]),
            "{listed}"
        );

        // The installation administrator's agent invites by email.
        let before = identity_calls().await?.len();
        let invited = call(&owner, "create", invite).await?;
        let result = &invited["structuredContent"];
        assert_eq!(invited["isError"], false, "{invited}");
        assert_eq!(result["sent"], true, "{invited}");
        assert_eq!(result["email"], "new@example.test", "{invited}");
        let invitation = result["invitationId"].as_str().unwrap().to_owned();
        let text = invited.to_string();
        for secret in ["#invite=", "signInUrl", "verificationCode", "inviteCode"] {
            assert!(
                !text.contains(secret),
                "no code or link in the result: {invited}"
            );
        }
        let calls = identity_calls().await?;
        let sends = |call: &&Value| {
            call["path"]
                .as_str()
                .is_some_and(|p| p.ends_with("/invite_code"))
        };
        assert_eq!(calls[before..].iter().filter(sends).count(), 1, "{calls:?}");
        let stored: Vec<uuid::Uuid> =
            sqlx::query_scalar("SELECT id FROM identity_invitations WHERE org_id=$1")
                .bind(owner.org_id)
                .fetch_all(&pool)
                .await?;
        assert_eq!(stored, vec![invitation.parse::<uuid::Uuid>()?]);
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events WHERE action='agent.operation' \
             AND data->>'grantId'=$1 AND data->>'operation'='invitations.create'",
        )
        .bind(owner.id.to_string())
        .fetch_one(&pool)
        .await?;
        assert_eq!(audited, 1);

        // Listed pending, then revoked as on People.
        let listed = call(&owner, "read", json!({"path":"members"})).await?;
        let pending = &listed["structuredContent"]["invitations"];
        assert_eq!(pending.as_array().map(Vec::len), Some(1), "{listed}");
        assert_eq!(pending[0]["invitationId"], invitation, "{listed}");
        // The invite code's lifetime (72 hours here), not a fixed seven days.
        let expires: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(pending[0]["expiresAt"].clone())?;
        let hours = (expires - chrono::Utc::now()).num_minutes() as f64 / 60.0;
        assert!((71.9..=72.0).contains(&hours), "{hours} hours: {listed}");
        let revoke = json!({"path": format!("invitations/{invitation}/revocation")});
        let revoked = call(&owner, "update", revoke).await?;
        assert_eq!(revoked["structuredContent"]["revoked"], true, "{revoked}");
        let listed = call(&owner, "read", json!({"path":"members"})).await?;
        assert_eq!(
            listed["structuredContent"]["invitations"],
            json!([]),
            "{listed}"
        );

        // A workspace admin who is not the installation administrator invites by email too;
        // a member without administration is refused.
        let by_admin = call(
            &admin,
            "create",
            json!({"path":"invitations?email=admin-sent@example.test","body":"Sent by admin"}),
        )
        .await?;
        assert_eq!(by_admin["isError"], false, "{by_admin}");
        assert_eq!(by_admin["structuredContent"]["sent"], true, "{by_admin}");
        let member = viewer(&state, &owner, "Viewer").await?;
        let attempt =
            json!({"path":"invitations?email=viewer-sent@example.test","body":"By viewer"});
        let refused = call(&member, "create", attempt).await?;
        assert_eq!(refused["isError"], true, "{refused}");
        assert_eq!(
            refused["structuredContent"]["error"]["code"], "forbidden",
            "{refused}"
        );
        Ok(())
    })
    .await
}

/// A provisioned tenant (Tenant mode) whose owner is the installation administrator, with a
/// call helper for the owner's agent and the fixture's settings switch.
struct MailingTenant {
    state: AppState,
    owner: Grant,
    api: String,
}

impl MailingTenant {
    async fn new(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let mut state = events::tests::state_for(pool.clone()).await?;
        Arc::make_mut(&mut state.config).federation.mode =
            crate::auth::federation::config::Mode::Tenant;
        let api = std::env::var("STUDIO_ZITADEL_API_URL")?;
        let owner = events::tests::member(&state, "Owner").await?;
        installation_administrator(&pool, &owner, &api).await?;
        Ok(Self { state, owner, api })
    }

    async fn call(&self, name: &'static str, arguments: Value) -> anyhow::Result<Value> {
        let (state, grant) = (self.state.clone(), self.owner.clone());
        let guard = agent_access::operation_guard(&state, grant.id).await?;
        let response = call_as(state, grant, Some(guard), name, arguments).await?;
        Ok(response["result"].clone())
    }

    fn people_url(&self) -> String {
        format!(
            "{}/#settings/people",
            self.state.config.origin().trim_end_matches('/')
        )
    }

    async fn identity(&self, mail: &str, local: bool) -> anyhow::Result<()> {
        let settings = json!({"mail": mail, "local": local});
        let url = format!("{}/fixture/settings", self.api);
        reqwest::Client::new()
            .post(url)
            .json(&settings)
            .send()
            .await?;
        Ok(())
    }
}

/// An address whose account can already sign in is invited by email too: the identity
/// service mails a join link to the address, the result says `sent` and `existingAccount`
/// and carries no code or link, and no invite code or new identity is made.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_agent_invites_an_existing_account_by_email() -> anyhow::Result<()> {
    const TEST: &str = "system_mcp::tests::postgres_agent_invites_an_existing_account_by_email";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_existing_account_invitation", |pool| async move {
        let tenant = MailingTenant::new(pool.clone()).await?;
        let api = std::env::var("STUDIO_ZITADEL_API_URL")?;
        let http = reqwest::Client::new();
        let account = json!({"email": {"email": "ready@example.test"},
            "password": {"password": "fixture-password"}});
        let created: Value = http
            .post(format!("{api}/v2/users/human"))
            .json(&account)
            .send()
            .await?
            .json()
            .await?;
        let subject = created["userId"].as_str().unwrap().to_owned();
        let calls = || async {
            let log: Value = reqwest::get(format!("{api}/fixture/calls"))
                .await?
                .json()
                .await?;
            anyhow::Ok(log["calls"].as_array().cloned().unwrap_or_default())
        };
        let before = calls().await?.len();

        let invite = json!({"path":"invitations?email=ready@example.test","body":"Ready"});
        let invited = tenant.call("create", invite).await?;
        let result = &invited["structuredContent"];
        assert_eq!(invited["isError"], false, "{invited}");
        assert_eq!(result["sent"], true, "{invited}");
        assert_eq!(result["existingAccount"], true, "{invited}");
        assert_eq!(result["email"], "ready@example.test", "{invited}");
        let text = invited.to_string();
        for secret in ["#join=", "#invite=", "signInUrl", "verificationCode"] {
            assert!(!text.contains(secret), "no code or link: {invited}");
        }
        let logged = calls().await?;
        let after = &logged[before..];
        let sent: Vec<&Value> = after
            .iter()
            .filter(|call| {
                call["path"] == format!("/v2/users/{subject}/passkeys/registration_link")
            })
            .collect();
        assert_eq!(sent.len(), 1, "{after:?}");
        let template = sent[0]["body"]["sendLink"]["urlTemplate"].as_str().unwrap();
        let token = template
            .rsplit_once("/#join={{.UserID}}:")
            .map(|(_, token)| token)
            .unwrap_or_default();
        assert_eq!(
            token.len(),
            43,
            "a Studio join token, not the code: {template}"
        );
        assert!(
            !text.contains(token),
            "the token only goes to the mailbox: {invited}"
        );
        assert!(sent[0]["body"].get("returnCode").is_none(), "{after:?}");
        for made in ["/invite_code", "/v2/users/human"] {
            let found = after
                .iter()
                .any(|call| call["path"].as_str().is_some_and(|p| p.ends_with(made)));
            assert!(!found, "{made}: {after:?}");
        }

        let listed = tenant.call("read", json!({"path":"members"})).await?;
        let pending = &listed["structuredContent"]["invitations"];
        assert_eq!(pending[0]["subject"], subject, "{listed}");
        assert_eq!(pending[0]["existingAccount"], true, "{listed}");

        // Without mail, the result carries the join link once, for the person to share, and
        // the identity service is asked to mail nothing. The invitation is renewed.
        tenant.identity("none", true).await?;
        let before = calls().await?.len();
        let invite = json!({"path":"invitations?email=ready@example.test","body":"Ready"});
        let linked = tenant.call("create", invite).await?;
        let result = &linked["structuredContent"];
        assert_eq!(linked["isError"], false, "{linked}");
        assert_eq!(result["sent"], false, "{linked}");
        assert_eq!(result["existingAccount"], true, "{linked}");
        assert_eq!(result["invitationId"], invited["structuredContent"]["invitationId"]);
        let prefix = format!("{}/#join={subject}:", tenant.state.config.public_origin);
        let link_token = result["joinUrl"]
            .as_str()
            .and_then(|url| url.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("a join link for the account: {linked}"));
        assert_eq!(link_token.len(), 43, "{linked}");
        assert_ne!(link_token, token, "a new link");
        let guidance = result["guidance"].as_str().unwrap_or_default();
        assert!(guidance.starts_with("Hamster sent no email."), "{linked}");
        assert!(guidance.contains("Give the person joinUrl."), "{linked}");
        let logged = calls().await?;
        let mailed = logged[before..]
            .iter()
            .any(|call| call["path"].as_str().is_some_and(|p| p.ends_with("/registration_link")));
        assert!(!mailed, "{logged:?}");
        let audited: Vec<Value> = sqlx::query_scalar(
            "SELECT data FROM audit_events WHERE action IN ('agent.operation','identity.invitation.create')",
        )
        .fetch_all(&pool)
        .await?;
        assert!(!audited.is_empty());
        assert!(
            !Value::Array(audited).to_string().contains(link_token),
            "the link is never recorded"
        );
        Ok(())
    })
    .await
}

/// An agent invites to chosen projects in one call: the invitation records the projects and
/// role, the result and `read members` show them, and an Admin invitation names no projects.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_agent_invites_to_chosen_projects_in_one_call() -> anyhow::Result<()> {
    const TEST: &str = "system_mcp::tests::postgres_agent_invites_to_chosen_projects_in_one_call";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_project_invitation", |pool| async move {
        let tenant = MailingTenant::new(pool.clone()).await?;
        let (actor, org) = (tenant.owner.actor_id, tenant.owner.org_id);
        let mut tx = pool.begin().await?;
        let input = crate::authz::ProjectInput {
            name: "Descubre".into(),
            unit_id: None,
            repository_id: None,
            slug: None,
            backend_tenant_id: None,
            backend_project_id: None,
        };
        let created =
            crate::authz::create_project_in_tx(&tenant.state, &mut tx, actor, org, input).await?;
        tx.commit().await?;
        let descubre = created["id"].clone();

        let admin = json!({"path":"invitations?email=new@example.test&projects=Descubre&role=Admin"});
        let refused = tenant.call("create", admin).await?;
        assert_eq!(refused["isError"], true, "{refused}");
        assert_eq!(refused["structuredContent"]["error"]["code"], "invalid_input", "{refused}");

        let invite = json!({"path":"invitations?email=new@example.test&projects=Descubre&role=Read%20only&note=Hola","body":"New"});
        let invited = tenant.call("create", invite).await?;
        assert_eq!(invited["isError"], false, "{invited}");
        assert_eq!(
            invited["structuredContent"]["access"],
            json!({"scope":"projects","role":"Read only","projects":[{"projectId":descubre,"name":"Descubre"}]}),
            "{invited}"
        );
        let stored: (Option<Vec<uuid::Uuid>>, Option<i16>, Option<String>) = sqlx::query_as(
            "SELECT projects,tier,note FROM identity_invitations WHERE org_id=$1",
        )
        .bind(org)
        .fetch_one(&pool)
        .await?;
        let descubre: uuid::Uuid = serde_json::from_value(descubre)?;
        assert_eq!(stored, (Some(vec![descubre]), Some(1), Some("Hola".into())));

        let listed = tenant.call("read", json!({"path":"members"})).await?;
        let pending = &listed["structuredContent"]["invitations"][0];
        assert_eq!(pending["access"]["scope"], "projects", "{listed}");
        assert_eq!(pending["note"], "Hola", "{listed}");

        // Several addresses in one call, each with the same access.
        let bulk = json!({"path":"invitations?email=a@example.test,%20b@example.test;a@example.test&projects=Descubre"});
        let bulk = tenant.call("create", bulk).await?;
        assert_eq!(bulk["isError"], false, "{bulk}");
        let result = &bulk["structuredContent"];
        assert_eq!(result["invited"], 2, "each address once: {bulk}");
        assert_eq!(result["invitations"].as_array().map(Vec::len), Some(2), "{bulk}");
        assert_eq!(result["access"]["scope"], "projects", "{bulk}");

        // A pending invitation is widened to the workspace before acceptance.
        let id = invited["structuredContent"]["invitationId"].as_str().unwrap().to_owned();
        let edited = tenant
            .call("update", json!({"path": format!("invitations/{id}?role=Contributor")}))
            .await?;
        assert_eq!(edited["isError"], false, "{edited}");
        assert_eq!(edited["structuredContent"]["access"]["scope"], "workspace", "{edited}");
        let stored: (Option<Vec<uuid::Uuid>>, Option<i16>) = sqlx::query_as(
            "SELECT projects,tier FROM identity_invitations WHERE id=$1::uuid",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(stored, (None, None), "a workspace Contributor is stored as the default");
        Ok(())
    })
    .await
}

/// Several addresses in one call: one the database refuses says to check it in
/// Settings > People, without the internal cause, and the next one is still invited.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_a_failed_address_in_a_list_does_not_stop_the_next() -> anyhow::Result<()> {
    const TEST: &str =
        "system_mcp::tests::postgres_a_failed_address_in_a_list_does_not_stop_the_next";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_failed_invitation_in_a_list", |pool| async move {
        let tenant = MailingTenant::new(pool.clone()).await?;
        for refuse in [
            "CREATE FUNCTION refuse_first() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'fixture internal cause'; END $$",
            "CREATE TRIGGER refuse_first BEFORE INSERT ON identity_invitations FOR EACH ROW \
             WHEN (NEW.email='first@example.test') EXECUTE FUNCTION refuse_first()",
        ] {
            sqlx::query(refuse).execute(&pool).await?;
        }
        let bulk = json!({"path":"invitations?email=first@example.test,second@example.test"});
        let reply = tenant.call("create", bulk).await?;
        println!("{}", reply["structuredContent"]);
        assert_eq!(reply["isError"], false, "{reply}");
        let listed = &reply["structuredContent"]["invitations"];
        assert_eq!(listed[1]["email"], "second@example.test", "{reply}");
        assert_eq!(listed[1]["sent"], true, "{reply}");
        assert_eq!(reply["structuredContent"]["invited"], 1, "{reply}");
        let stored: Vec<String> = sqlx::query_scalar("SELECT email FROM identity_invitations")
            .fetch_all(&pool)
            .await?;
        assert_eq!(stored, ["second@example.test"]);
        assert_eq!(
            listed[0],
            json!({
                "email": "first@example.test",
                "sent": false,
                "error": "We couldn't confirm the invitation. Check this address in Settings > People. If it isn't listed, invite it again.",
                "peopleUrl": tenant.people_url(),
            }),
            "{reply}"
        );
        assert!(!reply.to_string().contains("fixture internal cause"), "{reply}");

        // With no mail, the entry that sends an admin to People links to it too.
        tenant.identity("none", true).await?;
        let bulk = json!({"path":"invitations?email=third@example.test,fourth@example.test"});
        let reply = tenant.call("create", bulk).await?;
        let entry = &reply["structuredContent"]["invitations"][0];
        assert!(entry["error"].as_str().unwrap().contains("with a private link"), "{reply}");
        assert_eq!(entry["peopleUrl"], tenant.people_url(), "{reply}");
        Ok(())
    })
    .await
}

/// Several addresses in one call whose invitations are saved but whose emails fail: each says
/// to check it in Settings > People, where it is listed.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_a_saved_invitation_whose_email_failed_is_listed() -> anyhow::Result<()> {
    const TEST: &str =
        "system_mcp::tests::postgres_a_saved_invitation_whose_email_failed_is_listed";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_unsent_invitation_in_a_list", |pool| async move {
        let tenant = MailingTenant::new(pool.clone()).await?;
        tenant.identity("unsent", true).await?;
        let bulk = json!({"path":"invitations?email=first@example.test,second@example.test"});
        let reply = tenant.call("create", bulk).await?;
        println!("{}", reply["structuredContent"]);
        assert_eq!(reply["isError"], false, "{reply}");
        assert_eq!(reply["structuredContent"]["invited"], 0, "{reply}");
        let people = tenant.call("read", json!({"path":"members"})).await?;
        let pending = people["structuredContent"]["invitations"].to_string();
        for (at, email) in ["first@example.test", "second@example.test"].iter().enumerate() {
            assert_eq!(
                reply["structuredContent"]["invitations"][at],
                json!({
                    "email": email,
                    "sent": false,
                    "error": "We couldn't confirm the invitation. Check this address in Settings > People. If it isn't listed, invite it again.",
                    "peopleUrl": tenant.people_url(),
                }),
                "{reply}"
            );
            assert!(pending.contains(email), "{people}");
        }
        Ok(())
    })
    .await
}

/// Studio's own stored invitations never depend on the mail check: with the mail-provider
/// read failing, or answering that no provider is active, `read members` still lists the
/// pending invitation and revocation still works. A failed read is the identity request's
/// failure where mail matters (a new invitation by email, the guidance), never another
/// installation's refusal or steps.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_invitations_outlive_mail() -> anyhow::Result<()> {
    const TEST: &str = "system_mcp::tests::postgres_invitations_outlive_mail";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_stored_invitations", |pool| async move {
        let tenant = MailingTenant::new(pool).await?;
        let mut pending = Vec::new();
        for address in ["first@example.test", "second@example.test"] {
            let path = format!("invitations?email={address}");
            let invited = tenant
                .call("create", json!({"path": path, "body": "Teammate"}))
                .await?;
            assert_eq!(invited["structuredContent"]["sent"], true, "{invited}");
            pending.push(invited["structuredContent"]["invitationId"].clone());
        }

        for (mail, revoked) in [("fail", &pending[0]), ("none", &pending[1])] {
            tenant.identity(mail, true).await?;
            let listed = tenant.call("read", json!({"path":"members"})).await?;
            let invitations = &listed["structuredContent"]["invitations"];
            let listed_ids: Vec<&Value> = invitations
                .as_array()
                .map(|rows| rows.iter().map(|row| &row["invitationId"]).collect())
                .unwrap_or_default();
            assert!(listed_ids.contains(&revoked), "{mail}: {listed}");
            let path = format!("invitations/{}/revocation", revoked.as_str().unwrap());
            let done = tenant.call("update", json!({"path": path})).await?;
            assert_eq!(done["structuredContent"]["revoked"], true, "{mail}: {done}");
        }

        // Mail failures only affect operations that need mail, not revocation.
        tenant.identity("fail", true).await?;
        let unknown = "invitations/33333333-3333-4333-8333-333333333333/revocation";
        let invite = json!({"path":"invitations?email=third@example.test","body":"Teammate"});
        let read = json!({"path":"invitations"});
        for (verb, arguments) in [("create", invite), ("read", read)] {
            let failed = tenant.call(verb, arguments).await?;
            let error = &failed["structuredContent"]["error"];
            assert_eq!(failed["isError"], true, "{verb}: {failed}");
            assert_eq!(error["code"], "unavailable", "{verb}: {failed}");
            assert!(error.get("handoff").is_none(), "{verb}: {failed}");
        }
        let wrong = tenant.call("update", json!({"path":"invitations"})).await?;
        let refusal = &wrong["structuredContent"]["error"];
        assert_eq!(refusal["code"], "method_not_allowed", "{wrong}");
        assert_eq!(refusal["allow"], json!(["create", "read"]), "{wrong}");
        for (mail, local) in [("fail", true), ("none", false)] {
            tenant.identity(mail, local).await?;
            let refused = tenant.call("update", json!({"path": unknown})).await?;
            let error = &refused["structuredContent"]["error"];
            assert_eq!(error["code"], "not_found", "{refused}");
            assert!(error.get("handoff").is_none(), "{refused}");
        }
        Ok(())
    })
    .await
}

/// `read members` lists the instance's pending invitations independently of mail or policy,
/// each with the person's name and email as People shows them.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_instance_invitation_list() -> anyhow::Result<()> {
    if mailing_identity_child("system_mcp::tests::postgres_instance_invitation_list").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_members_invitations", |pool| async move {
        let tenant = MailingTenant::new(pool).await?;
        let invite = json!({"path":"invitations?email=noted@example.test","body":"Teammate"});
        let invited = tenant.call("create", invite).await?;
        let id = invited["structuredContent"]["invitationId"].clone();
        for (mail, local) in [
            ("active", true),
            ("none", true),
            ("none", false),
            ("fail", true),
        ] {
            tenant.identity(mail, local).await?;
            let listed = tenant.call("read", json!({"path":"members"})).await?;
            let members = &listed["structuredContent"];
            assert_eq!(listed["isError"], false, "{mail}: {listed}");
            assert_eq!(
                members["invitations"][0]["invitationId"], id,
                "{mail}: {listed}"
            );
            let invitation = &members["invitations"][0];
            assert_eq!(
                invitation["email"], "noted@example.test",
                "{mail}: {listed}"
            );
            assert_eq!(invitation["name"], "Teammate", "{mail}: {listed}");
            assert!(members.get("invitationsNote").is_none(), "{mail}: {listed}");
        }
        Ok(())
    })
    .await
}

/// `create invitations` needs only the address: with no name, an empty one or only spaces,
/// the pending list names the teammate by the part of the address before the `@`. A given
/// name over 200 characters is still refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_instance_invitation_without_a_name() -> anyhow::Result<()> {
    const TEST: &str = "system_mcp::tests::postgres_instance_invitation_without_a_name";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_unnamed_invitations", |pool| async move {
        let tenant = MailingTenant::new(pool).await?;
        let path = |local: &str| format!("invitations?email={local}@example.test");

        for (local, body) in [
            ("absent", None),
            ("empty", Some("")),
            ("spaces", Some("   ")),
        ] {
            let mut invite = json!({"path": path(local)});
            if let Some(body) = body {
                invite["body"] = json!(body);
            }
            let invited = tenant.call("create", invite).await?;
            assert_eq!(invited["isError"], false, "{local}: {invited}");
        }
        let long = json!({"path": path("long"), "body": "n".repeat(201)});
        let refused = tenant.call("create", long).await?;
        assert_eq!(refused["isError"], true, "{refused}");
        assert_eq!(
            refused["structuredContent"]["error"]["message"],
            "The teammate's name is at most 200 characters. Give a shorter one as body, or no body.",
            "{refused}"
        );

        let listed = tenant.call("read", json!({"path":"members"})).await?;
        let pending = listed["structuredContent"]["invitations"]
            .as_array()
            .unwrap();
        let mut named: Vec<(&str, &str)> = pending
            .iter()
            .map(|row| {
                let email = row["email"].as_str().unwrap();
                (email, row["name"].as_str().unwrap())
            })
            .collect();
        named.sort();
        assert_eq!(
            named,
            [
                ("absent@example.test", "absent"),
                ("empty@example.test", "empty"),
                ("spaces@example.test", "spaces"),
            ],
            "{listed}"
        );
        Ok(())
    })
    .await
}

/// A given name is limited to 200 characters, as People's field and the identity service
/// count them: 150 two-byte letters are accepted, 201 are refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_instance_invitation_name_limit_counts_characters() -> anyhow::Result<()> {
    const TEST: &str =
        "system_mcp::tests::postgres_instance_invitation_name_limit_counts_characters";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_invitation_name_limit", |pool| async move {
        let tenant = MailingTenant::new(pool).await?;
        let accented = "é".repeat(150);
        let fits = json!({"path":"invitations?email=fits@example.test","body":accented});
        let invited = tenant.call("create", fits).await?;
        assert_eq!(invited["isError"], false, "{invited}");

        let long = "é".repeat(201);
        let over = json!({"path":"invitations?email=over@example.test","body":long});
        let refused = tenant.call("create", over).await?;
        assert_eq!(refused["isError"], true, "{refused}");
        assert_eq!(
            refused["structuredContent"]["error"]["message"],
            "The teammate's name is at most 200 characters. Give a shorter one as body, or no body.",
            "{refused}"
        );
        Ok(())
    })
    .await
}

/// The mail path needs local passwords; disabling them still allows an existing identity.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_emailed_guidance() -> anyhow::Result<()> {
    const TEST: &str = "system_mcp::tests::postgres_emailed_guidance";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_emailed_guidance", |pool| async move {
        let mut tenant = MailingTenant::new(pool).await?;
        let account_origin = "https://accounts.example.com";
        Arc::make_mut(&mut tenant.state.config)
            .federation
            .dashboard_origin = Some(account_origin.into());
        let disabled = crate::auth::identity::PRIVATE_PASSWORD_INVITATIONS_DISABLED;
        let read = json!({"path":"invitations"});

        let guidance = tenant.call("read", read.clone()).await?;
        let handoff = &guidance["structuredContent"];
        assert_eq!(handoff["sendsEmail"], true, "{guidance}");
        assert!(handoff.get("message").is_none(), "{guidance}");
        assert!(!guidance.to_string().contains(disabled), "{guidance}");
        // A mailed invitation lasts as long as its code; `expiresAt` says when.
        let seven_days = "The invitation expires after seven days.";
        assert!(!guidance.to_string().contains(seven_days), "{guidance}");
        let people_url = format!("{}/#settings/people", tenant.state.config.origin());
        assert!(handoff["steps"].to_string().contains(&people_url), "{guidance}");
        let create_path = handoff["create"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("no advertised create path: {guidance}"))?;
        assert!(create_path.contains("<address>"), "{guidance}");

        let invite = |address| {
            json!({"path": create_path.replace("<address>", address), "body": "Teammate"})
        };

        let invited = tenant.call("create", invite("on@example.test")).await?;
        assert_eq!(invited["structuredContent"]["sent"], true, "{invited}");

        let pending = "SELECT to_jsonb(i) FROM identity_invitations i WHERE org_id=$1 \
            AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now()) ORDER BY id";
        let pending_before: Vec<Value> = sqlx::query_scalar(pending)
            .bind(tenant.owner.org_id)
            .fetch_all(&tenant.state.pool)
            .await?;
        assert_eq!(pending_before.len(), 1, "{pending_before:?}");
        assert_eq!(
            pending_before[0]["id"], invited["structuredContent"]["invitationId"],
            "{invited}"
        );

        tenant.identity("active", false).await?;
        let guidance = tenant.call("read", read).await?;
        let handoff = &guidance["structuredContent"];
        assert_eq!(guidance["isError"], false, "{guidance}");
        assert_eq!(handoff["message"], disabled, "{guidance}");
        assert_eq!(handoff["create"], "invitations?email=<address>", "{guidance}");
        assert!(handoff.get("sendsEmail").is_none(), "{guidance}");
        let steps = handoff["steps"].to_string();
        assert!(steps.contains("already has an account"), "{guidance}");
        assert!(steps.contains("joinUrl"), "{guidance}");
        assert!(!steps.contains("Account ID"), "{guidance}");
        assert!(!steps.contains("private invitation link"), "{guidance}");

        let admin = viewer(&tenant.state, &tenant.owner, "Organization admin").await?;
        organization_administrator(&tenant.state.pool, &admin).await?;
        let allowed = call_as(
            tenant.state.clone(),
            admin.clone(),
            None,
            "read",
            json!({"path":"invitations"}),
        )
        .await?;
        // A workspace admin who is not the installation administrator reads the same guidance.
        let asked = &allowed["result"]["structuredContent"];
        assert!(asked.get("create").is_some(), "{allowed}");
        let refused = tenant.call("create", invite("off@example.test")).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(refused["isError"], true, "{refused}");
        assert_eq!(error["code"], "forbidden", "{refused}");
        assert_eq!(error["message"], disabled, "{refused}");
        assert!(error["recovery"].as_str().unwrap().contains("Read invitations."));
        for response in [&guidance, &refused] {
            let text = response.to_string();
            assert!(!text.contains("account site"), "{response}");
            assert!(!text.contains(account_origin), "{response}");
            assert!(!text.contains("invite_teammate"), "{response}");
        }

        let viewer = viewer(&tenant.state, &tenant.owner, "Viewer").await?;
        let denied = call_as(
            tenant.state.clone(),
            viewer,
            None,
            "read",
            json!({"path":"invitations"}),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], false, "{denied}");
        let denied = &denied["result"]["structuredContent"];
        assert!(denied.get("create").is_none(), "{denied}");
        assert_eq!(
            denied["message"],
            "Only an admin of this instance can invite people. Ask one to invite your teammate.",
            "{denied}"
        );
        assert!(
            denied["steps"].to_string().contains("An admin of this instance opens"),
            "{denied}"
        );
        assert!(!denied.to_string().contains(account_origin), "{denied}");
        let pending_after: Vec<Value> = sqlx::query_scalar(pending)
            .bind(tenant.owner.org_id)
            .fetch_all(&tenant.state.pool)
            .await?;
        assert_eq!(pending_after, pending_before);

        // An existing account is still invited by email: mailed where mail is active, else
        // with a one-time link in the result. An organization admin is refused first.
        let account = json!({"email": {"email": "ready@example.test"},
            "password": {"password": "fixture-password"}});
        let api = std::env::var("STUDIO_ZITADEL_API_URL")?;
        reqwest::Client::new()
            .post(format!("{api}/v2/users/human"))
            .json(&account)
            .send()
            .await?;
        let guard = agent_access::operation_guard(&tenant.state, admin.id).await?;
        let by_admin = call_as(
            tenant.state.clone(),
            admin.clone(),
            Some(guard),
            "create",
            invite("ready@example.test"),
        )
        .await?;
        // An organization admin who is not the installation administrator invites it too.
        let by_admin = &by_admin["result"]["structuredContent"];
        assert_eq!(by_admin["sent"], true, "{by_admin}");
        assert_eq!(by_admin["existingAccount"], true, "{by_admin}");
        let mailed = tenant.call("create", invite("ready@example.test")).await?;
        assert_eq!(mailed["structuredContent"]["sent"], true, "{mailed}");
        assert_eq!(mailed["structuredContent"]["existingAccount"], true, "{mailed}");
        assert!(!mailed.to_string().contains("#join="), "{mailed}");
        tenant.identity("none", false).await?;
        let linked = tenant.call("create", invite("ready@example.test")).await?;
        assert_eq!(linked["isError"], false, "{linked}");
        assert_eq!(linked["structuredContent"]["sent"], false, "{linked}");
        assert!(
            linked["structuredContent"]["joinUrl"]
                .as_str()
                .is_some_and(|url| url.contains("/#join=")),
            "{linked}"
        );
        // With no mail, the admin who is not the installation administrator gets the join link.
        let guard = agent_access::operation_guard(&tenant.state, admin.id).await?;
        let by_admin = call_as(
            tenant.state.clone(),
            admin.clone(),
            Some(guard),
            "create",
            invite("ready@example.test"),
        )
        .await?;
        let by_admin = &by_admin["result"]["structuredContent"];
        assert!(by_admin["joinUrl"].is_string(), "{by_admin}");
        Ok(())
    })
    .await
}

/// With no active mail provider, the private link stays with the person.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_assistant_follows_the_page() -> anyhow::Result<()> {
    const TEST: &str = "system_mcp::tests::postgres_assistant_follows_the_page";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_follows_page", |pool| async move {
        let tenant = MailingTenant::new(pool).await?;
        let disabled = crate::auth::identity::PRIVATE_PASSWORD_INVITATIONS_DISABLED;
        let private_link = "Hamster returns a private invitation link.";
        let read = json!({"path":"invitations"});

        tenant.identity("none", true).await?;
        let guidance = tenant.call("read", read.clone()).await?;
        assert_eq!(
            guidance["structuredContent"]["create"], "invitations?email=<address>",
            "{guidance}"
        );
        assert!(guidance.to_string().contains(private_link), "{guidance}");
        assert!(!guidance.to_string().contains(disabled), "{guidance}");
        assert!(!guidance.to_string().contains("account site"), "{guidance}");
        let refused = tenant
            .call(
                "create",
                json!({"path":"invitations?email=private@example.test","body":"Teammate"}),
            )
            .await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "forbidden", "{refused}");
        assert_eq!(error["handoff"], guidance["structuredContent"], "{refused}");
        assert!(
            error["message"].as_str().unwrap().contains("five minutes"),
            "{refused}"
        );
        Ok(())
    })
    .await
}

/// The invitation guide offers `create invitations?email=` only to a caller the write accepts:
/// an admin of this instance, on every installation. A Read only member and a role with Manage
/// access but not Manage organization get the steps an admin of this instance takes on this
/// installation instead, and their write is refused: a teammate who sets a password where mail
/// is sent, an installation administrator for a new account where none is, and only an
/// existing account where local passwords are off.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema and a fixture identity service"]
async fn postgres_guide_offers_only_invitations_the_caller_can_send() -> anyhow::Result<()> {
    const TEST: &str =
        "system_mcp::tests::postgres_guide_offers_only_invitations_the_caller_can_send";
    if mailing_identity_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_guide_offers", |pool| async move {
        let tenant = MailingTenant::new(pool.clone()).await?;
        let (state, owner) = (&tenant.state, &tenant.owner);
        let admin = viewer(state, owner, "Admin").await?;
        organization_administrator(&pool, &admin).await?;
        let reader = viewer(state, owner, "Reader").await?;
        hold_only(&pool, &reader, "Read only").await?;
        let access_manager = viewer(state, owner, "Access manager").await?;
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Access manager',ARRAY['manage_access'])")
            .bind(uuid::Uuid::new_v4())
            .bind(owner.org_id)
            .execute(&pool)
            .await?;
        hold_only(&pool, &access_manager, "Access manager").await?;
        let call = |grant: &Grant, name: &'static str, arguments: Value| {
            let (state, grant) = (state.clone(), grant.clone());
            async move {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                let response = call_as(state, grant, Some(guard), name, arguments).await?;
                anyhow::Ok(response["result"].clone())
            }
        };
        let read = json!({"path":"invitations"});
        let invite = json!({"path":"invitations?email=new@example.test","body":"Teammate"});
        let sets_password = "The teammate opens the link and sets a password.";
        let new_account = crate::auth::identity_admin::NEW_ACCOUNT_NEEDS_INSTALLATION_ADMIN;
        let no_passwords = crate::auth::identity::PRIVATE_PASSWORD_INVITATIONS_DISABLED;
        for (mail, local, says, never) in [
            ("active", true, sets_password, new_account),
            ("none", true, new_account, sets_password),
            ("none", false, no_passwords, sets_password),
        ] {
            tenant.identity(mail, local).await?;
            let mail = format!("mail {mail}, local passwords {local}");
            let offered = call(&admin, "read", read.clone()).await?;
            let offered = &offered["structuredContent"];
            assert_eq!(offered["create"], "invitations?email=<address>", "{mail}: {offered}");
            for grant in [&reader, &access_manager] {
                let guide = call(grant, "read", read.clone()).await?;
                assert_eq!(guide["isError"], false, "{mail}: {guide}");
                let guide = &guide["structuredContent"];
                assert!(guide.get("create").is_none(), "{mail}: {guide}");
                assert!(guide.get("sendsEmail").is_none(), "{mail}: {guide}");
                assert_eq!(
                    guide["message"],
                    "Only an admin of this instance can invite people. Ask one to invite your teammate.",
                    "{mail}: {guide}"
                );
                let steps = guide["steps"].to_string();
                assert!(steps.contains("An admin of this instance opens"), "{mail}: {guide}");
                assert!(!steps.contains("Call create"), "{mail}: {guide}");
                assert!(steps.contains(says), "{mail}: {guide}");
                assert!(!steps.contains(never), "{mail}: {guide}");
                assert!(!guide.to_string().contains("send an email"), "{mail}: {guide}");

                let refused = call(grant, "create", invite.clone()).await?;
                let error = &refused["structuredContent"]["error"];
                assert_eq!(error["code"], "forbidden", "{mail}: {refused}");
                assert_eq!(
                    error["recovery"],
                    "Only an admin of this instance can do this, as in Settings > People. Tell the person an admin has to do it; nothing changed.",
                    "{mail}: {refused}"
                );
            }
        }
        Ok(())
    })
    .await
}

/// Makes `member` the installation's identity administrator under `issuer`.
async fn installation_administrator(
    pool: &sqlx::PgPool,
    member: &Grant,
    issuer: &str,
) -> anyhow::Result<()> {
    let identity = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,'owner')",
    )
    .bind(identity)
    .bind(member.actor_id)
    .bind(issuer)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)")
        .bind(identity)
        .execute(pool)
        .await?;
    Ok(())
}

/// Replaces `member`'s organization roles with Admin.
async fn organization_administrator(pool: &sqlx::PgPool, member: &Grant) -> anyhow::Result<()> {
    hold_only(pool, member, "Admin").await
}

/// Replaces `member`'s organization roles with the role named `role`.
async fn hold_only(pool: &sqlx::PgPool, member: &Grant, role: &str) -> anyhow::Result<()> {
    let (org, user) = (member.org_id, member.actor_id);
    sqlx::query(
        "DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2",
    )
    .bind(org)
    .bind(user)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
         SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles \
         WHERE org_id=$2 AND name=$4",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(org)
    .bind(user)
    .bind(role)
    .execute(pool)
    .await?;
    Ok(())
}

/// One `update` call through `grant`'s agent connection.
async fn update_as(state: &AppState, grant: &Grant, path: String) -> anyhow::Result<Value> {
    let guard = agent_access::operation_guard(state, grant.id).await?;
    let arguments = json!({"path": path});
    let response = call_as(
        state.clone(),
        grant.clone(),
        Some(guard),
        "update",
        arguments,
    )
    .await?;
    Ok(response["result"].clone())
}

/// Whether `member`'s membership row in their organization is active.
async fn membership_active(pool: &sqlx::PgPool, member: &Grant) -> anyhow::Result<bool> {
    let sql = "SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2";
    let row: bool = sqlx::query_scalar(sql)
        .bind(member.org_id)
        .bind(member.actor_id)
        .fetch_one(pool)
        .await?;
    Ok(row)
}

/// An organization admin's agent suspends and restores a member through People's own
/// function. A suspended member's own connection stops at its next call and works again
/// once restored. Suspending one's own membership, or someone who is not a member, is
/// refused and changes nothing.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_member_suspension() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_member_suspension", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let member_id = teammate.actor_id;

        let suspended =
            update_as(&state, &owner, format!("members/{member_id}/suspension")).await?;
        assert_eq!(
            suspended["structuredContent"]["active"], false,
            "{suspended}"
        );
        assert!(!membership_active(&pool, &teammate).await?);
        // Every agent request re-reads the connection's grant (`authenticate_token`).
        let refused = agent_access::home_grant(&state, teammate.id).await;
        assert!(
            refused.is_err(),
            "a suspended member's connection still works"
        );

        let own = owner.actor_id;
        let refused = update_as(&state, &owner, format!("members/{own}/suspension")).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_input", "{refused}");
        let sentence = "Use another administrator to suspend your membership in this instance.";
        assert_eq!(error["message"], sentence, "{refused}");
        assert!(membership_active(&pool, &owner).await?);

        let stranger = uuid::Uuid::new_v4();
        let refused = update_as(&state, &owner, format!("members/{stranger}/suspension")).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "not_found", "{refused}");

        let restored =
            update_as(&state, &owner, format!("members/{member_id}/restoration")).await?;
        assert_eq!(restored["structuredContent"]["active"], true, "{restored}");
        assert!(membership_active(&pool, &teammate).await?);
        agent_access::home_grant(&state, teammate.id).await?;

        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events WHERE action='agent.operation' \
             AND data->>'operation' IN ('members.suspend','members.restore')",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(audited, 4, "every call, refused or not, is audited");
        Ok(())
    })
    .await
}

/// A member without organization administration is refused, and a later administrator, who
/// may not hand out organization administration, is refused restoring another one, as on
/// People.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_suspension_rules() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_suspension_rules", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let reader = viewer(&state, &owner, "Reader").await?;
        let target = teammate.actor_id;
        let path = format!("members/{target}/suspension");

        let refused = update_as(&state, &reader, path.clone()).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "forbidden", "{refused}");
        assert_eq!(
            error["message"], "You do not have access to this action.",
            "{refused}"
        );
        assert!(membership_active(&pool, &teammate).await?);

        // A later administrator holds manage_org without delegating it, as the Access page
        // grants it; restoring another administrator would hand it back.
        let manager = viewer(&state, &owner, "Later administrator").await?;
        let make_admin = "INSERT INTO authz_grants\
                          (id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                          SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles \
                          WHERE org_id=$2 AND name='Organization manager'";
        for admin in [manager.actor_id, target] {
            sqlx::query(make_admin)
                .bind(uuid::Uuid::new_v4())
                .bind(owner.org_id)
                .bind(admin)
                .execute(&pool)
                .await?;
        }

        let suspended = update_as(&state, &manager, path).await?;
        assert_eq!(
            suspended["structuredContent"]["active"], false,
            "{suspended}"
        );
        let restoration = format!("members/{target}/restoration");
        let refused = update_as(&state, &manager, restoration.clone()).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "forbidden", "{refused}");
        assert_eq!(error["message"], crate::authz::RESTORE_REFUSED, "{refused}");
        assert_eq!(
            error["recovery"],
            "Nothing changed. Do not retry. Tell the person what the message says.",
            "{refused}"
        );
        // Someone who is not an admin reads the general sentence.
        let refused = update_as(&state, &reader, restoration).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(
            error["message"], "You do not have access to this action.",
            "{refused}"
        );
        assert!(!membership_active(&pool, &teammate).await?);

        // The owner makes someone an Admin; that person's agent may not suspend the owner, as
        // their own role would end too.
        let made = viewer(&state, &owner, "Made admin").await?;
        let input = serde_json::from_value(json!({
            "resourceId": owner.org_id, "subjectType": "user", "subjectId": made.actor_id,
            "roleId": sqlx::query_scalar::<_, uuid::Uuid>(
                "SELECT id FROM authz_roles WHERE org_id=$1 AND tier=3",
            )
            .bind(owner.org_id)
            .fetch_one(&pool)
            .await?,
            "effect": "allow", "delegable": false,
        }))?;
        crate::authz::create_grant_as(&state, owner.actor_id, owner.org_id, input).await?;
        let path = format!("members/{}/suspension", owner.actor_id);
        let refused = update_as(&state, &made, path).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_input", "{refused}");
        assert_eq!(
            error["message"],
            "You cannot suspend this person. Your own admin role depends on theirs, so you would lose it too. Ask another admin to suspend them.",
            "{refused}"
        );
        assert!(membership_active(&pool, &owner).await?);
        Ok(())
    })
    .await
}

/// An admin's agent restores a member after a conversation that Studio itself created, so the
/// restore rule and the grants of a new conversation keep fitting together. A connection that
/// does not cover every open project cannot restore.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_restoration_after_a_private_conversation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_restore_private", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let (org, project, target) = (owner.org_id, owner.project_id, teammate.actor_id);
        // SAFETY: the database suite runs each test in its own process.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"rev"}}).to_string());
        }
        let conversation = crate::integrations::conversations::ensure(
            &state, target, org, None, Some(project), "restore-test",
        )
        .await?;
        update_as(&state, &owner, format!("members/{target}/suspension")).await?;
        let restoration = format!("members/{target}/restoration");

        let uncovered = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'project',$3)")
            .bind(uncovered).bind(org).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Uncovered','uncovered')")
            .bind(uncovered).bind(org).execute(&pool).await?;
        let refused = update_as(&state, &owner, restoration.clone()).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["message"], people::NARROW, "{refused}");
        assert!(!membership_active(&pool, &teammate).await?);

        sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1").bind(uncovered).execute(&pool).await?;
        let restored = update_as(&state, &owner, restoration).await?;
        assert_eq!(restored["structuredContent"]["active"], true, "{restored}");
        state.authz.check(target, org, conversation, "comment").await?;
        let opened = state.authz.check(owner.actor_id, org, conversation, "read").await;
        assert!(matches!(opened, Err(AppError::Forbidden)), "{opened:?}");
        Ok(())
    })
    .await
}

/// A suspension or restoration repeated changes nothing: the first call bumps the
/// organization's authorization once, the same call again returns the same result and
/// bumps nothing.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_repeated_membership_change() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_repeated_suspension", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let target = teammate.actor_id;
        for (change, active) in [("suspension", false), ("restoration", true)] {
            let path = format!("members/{target}/{change}");
            let (revision, rows) = access_rules(&pool, owner.org_id).await?;
            let first = update_as(&state, &owner, path.clone()).await?;
            let after_first = access_rules(&pool, owner.org_id).await?;
            assert_eq!(after_first, (revision + 1, rows + 1), "{change}: {first}");

            let again = update_as(&state, &owner, path).await?;
            assert_eq!(again["structuredContent"], first["structuredContent"]);
            assert_eq!(again["structuredContent"]["active"], active, "{again}");
            let after_again = access_rules(&pool, owner.org_id).await?;
            assert_eq!(after_again, after_first, "{change} again: {again}");
            assert_eq!(membership_active(&pool, &teammate).await?, active);
        }
        Ok(())
    })
    .await
}

/// A suspension or restoration answers `active` as `read members` reports it: a restored
/// member whose account is inactive is still inactive there, and an ordinary one is active.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_restoration_state() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_restoration_state", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let inactive = viewer(&state, &owner, "Inactive account").await?;
        let ordinary = viewer(&state, &owner, "Ordinary").await?;
        sqlx::query("UPDATE users SET active=false WHERE id=$1")
            .bind(inactive.actor_id)
            .execute(&pool)
            .await?;
        for (teammate, listed) in [(&inactive, false), (&ordinary, true)] {
            let id = teammate.actor_id;
            update_as(&state, &owner, format!("members/{id}/suspension")).await?;
            let path = format!("members/{id}/restoration");
            let restored = update_as(&state, &owner, path).await?;
            assert!(membership_active(&pool, teammate).await?, "{restored}");
            let answered = &restored["structuredContent"]["active"];
            assert_eq!(*answered, listed, "{restored}");

            let read = json!({"path": "members"});
            let guard = agent_access::operation_guard(&state, owner.id).await?;
            let (state, owner) = (state.clone(), owner.clone());
            let response = call_as(state, owner, Some(guard), "read", read).await?;
            let members = &response["result"]["structuredContent"]["members"];
            let row = members
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["memberId"] == json!(id));
            assert_eq!(row.unwrap()["active"], *answered, "{response}");
        }
        Ok(())
    })
    .await
}

/// One call of `verb` on `path` through `grant`'s agent connection.
async fn path_call(
    state: &AppState,
    grant: &Grant,
    verb: &str,
    path: String,
) -> anyhow::Result<Value> {
    let guard = agent_access::operation_guard(state, grant.id).await?;
    let arguments = json!({"path": path});
    let (state, grant) = (state.clone(), grant.clone());
    let response = call_as(state, grant, Some(guard), verb, arguments).await?;
    Ok(response["result"].clone())
}

/// Add an `Organization manager` role holding only `manage_org`, as the earlier administrator
/// role did. The Admin tier also delegates, so tests of an administrator who may not hand
/// `manage_org` on need this role; a custom role made through Studio cannot hold it.
async fn seed_org_manager(pool: &sqlx::PgPool, org: uuid::Uuid) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Organization manager',ARRAY['manage_org']) ON CONFLICT(org_id,name) DO NOTHING")
        .bind(uuid::Uuid::new_v4())
        .bind(org)
        .execute(pool)
        .await?;
    Ok(())
}

/// A group of `org` holding `role` on the organization with `effect`, expired when `expired`.
async fn group_with(
    pool: &sqlx::PgPool,
    org: uuid::Uuid,
    role: &str,
    effect: &str,
    expired: bool,
) -> anyhow::Result<uuid::Uuid> {
    crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, org).await?;
    seed_org_manager(pool, org).await?;
    let group = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,$3)")
        .bind(group)
        .bind(org)
        .bind(format!("{role} {group}"))
        .execute(pool)
        .await?;

    let grant = "INSERT INTO authz_grants\
        (id,org_id,resource_id,subject_type,subject_id,role_id,effect,expires_at) \
        SELECT $1,$2,$2,'group',$3,id,$5,CASE WHEN $6 THEN now()-interval '1 day' END \
        FROM authz_roles WHERE org_id=$2 AND name=$4";
    let granted = sqlx::query(grant)
        .bind(uuid::Uuid::new_v4())
        .bind(org)
        .bind(group)
        .bind(role)
        .bind(effect)
        .bind(expired)
        .execute(pool)
        .await?;
    assert_eq!(granted.rows_affected(), 1, "{role} exists");
    Ok(group)
}

/// Whether `user` is in `group` of `org`.
async fn in_group(
    pool: &sqlx::PgPool,
    org: uuid::Uuid,
    group: uuid::Uuid,
    user: uuid::Uuid,
) -> anyhow::Result<bool> {
    let sql = "SELECT EXISTS(SELECT 1 FROM authz_group_members \
        WHERE org_id=$1 AND group_id=$2 AND user_id=$3)";
    let found: bool = sqlx::query_scalar(sql)
        .bind(org)
        .bind(group)
        .bind(user)
        .fetch_one(pool)
        .await?;
    Ok(found)
}

/// The organization's revision and invalidation rows, and its `group.membership` audit events.
async fn group_effects(pool: &sqlx::PgPool, org: uuid::Uuid) -> anyhow::Result<(i64, i64, i64)> {
    let (revision, rows) = access_rules(pool, org).await?;
    let audit = "SELECT count(*) FROM audit_events WHERE org_id=$1 AND action='group.membership'";
    let audited: i64 = sqlx::query_scalar(audit).bind(org).fetch_one(pool).await?;
    Ok((revision, rows, audited))
}

/// An organization admin's agent adds a member to a group and removes them, as Settings >
/// Groups does: `read members` lists the group and the member holds its access only while in it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_group_membership() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_group_membership", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let (org, user) = (owner.org_id, teammate.actor_id);
        let group = group_with(&pool, org, "Editor", "allow", false).await?;
        let edits = || state.authz.check(user, org, owner.project_id, "edit");
        assert!(
            edits().await.is_err(),
            "a Viewer cannot edit before the group"
        );

        let added = path_call(
            &state,
            &owner,
            "create",
            format!("members/{user}/groups?group={group}"),
        )
        .await?;
        let expected = json!({"memberId": user, "groupId": group, "inGroup": true});
        assert_eq!(added["structuredContent"], expected, "{added}");
        edits().await?;
        let listed = path_call(&state, &owner, "read", "members".into()).await?;
        let members = listed["structuredContent"]["members"].as_array().unwrap();
        let row = members
            .iter()
            .find(|m| m["memberId"] == json!(user))
            .unwrap();
        assert_eq!(row["groups"][0]["groupId"], json!(group), "{listed}");

        let removal = format!("members/{user}/groups/{group}/removal");
        let removed = path_call(&state, &owner, "update", removal).await?;
        let expected = json!({"memberId": user, "groupId": group, "inGroup": false});
        assert_eq!(removed["structuredContent"], expected, "{removed}");
        assert!(edits().await.is_err(), "the group's access goes with it");
        Ok(())
    })
    .await
}

/// The same add or removal again changes nothing: no revision, invalidation or audit event.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_repeated_group_change() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_repeated_group_change", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let (org, user) = (owner.org_id, teammate.actor_id);
        let group = group_with(&pool, org, "Editor", "allow", false).await?;
        let add = ("create", format!("members/{user}/groups?group={group}"));
        let removal = ("update", format!("members/{user}/groups/{group}/removal"));
        for (verb, path) in [add, removal] {
            let (revision, rows, audited) = group_effects(&pool, org).await?;
            let first = path_call(&state, &owner, verb, path.clone()).await?;
            let after_first = group_effects(&pool, org).await?;
            assert_eq!(
                after_first,
                (revision + 1, rows + 1, audited + 1),
                "{first}"
            );

            let again = path_call(&state, &owner, verb, path.clone()).await?;
            assert_eq!(again["structuredContent"], first["structuredContent"]);
            assert_eq!(
                group_effects(&pool, org).await?,
                after_first,
                "{path} again"
            );
        }
        Ok(())
    })
    .await
}

/// Changing a group's members needs delegation of every role stored on the group, in both
/// directions, including a denied or expired one the member list leaves out.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_group_delegation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_group_delegation", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let org = owner.org_id;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let user = teammate.actor_id;
        let manager = viewer(&state, &owner, "Later administrator").await?;
        let admin_role = "INSERT INTO authz_grants\
                          (id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                          SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles \
                          WHERE org_id=$2 AND name='Organization manager'";
        sqlx::query(admin_role)
            .bind(uuid::Uuid::new_v4())
            .bind(org)
            .bind(manager.actor_id)
            .execute(&pool)
            .await?;

        let role = "Organization manager";
        let admins = group_with(&pool, org, role, "allow", false).await?;
        let denied = group_with(&pool, org, role, "deny", false).await?;
        let expired = group_with(&pool, org, role, "allow", true).await?;
        for group in [admins, denied, expired] {
            let add = format!("members/{user}/groups?group={group}");
            let refused = path_call(&state, &manager, "create", add.clone()).await?;
            assert_eq!(
                refused["structuredContent"]["error"]["code"], "forbidden",
                "{refused}"
            );
            assert!(!in_group(&pool, org, group, user).await?);

            path_call(&state, &owner, "create", add).await?;
            let removal = format!("members/{user}/groups/{group}/removal");
            let refused = path_call(&state, &manager, "update", removal).await?;
            assert_eq!(
                refused["structuredContent"]["error"]["code"], "forbidden",
                "{refused}"
            );
            assert!(in_group(&pool, org, group, user).await?);
        }
        Ok(())
    })
    .await
}

/// A guest or an inactive member is refused on add; a suspended member's entry can be
/// removed; a caller without organization administration is refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_group_refusals() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_group_refusals", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let org = owner.org_id;
        let group = group_with(&pool, org, "Editor", "allow", false).await?;
        let guest = viewer(&state, &owner, "Guest").await?;
        let inactive = viewer(&state, &owner, "Inactive").await?;
        let suspended = viewer(&state, &owner, "Suspended").await?;
        let change = "UPDATE memberships SET kind=$3, active=$4 WHERE org_id=$1 AND user_id=$2";
        for (person, kind, active) in [(&guest, "guest", true), (&inactive, "member", false)] {
            sqlx::query(change)
                .bind(org)
                .bind(person.actor_id)
                .bind(kind)
                .bind(active)
                .execute(&pool)
                .await?;
        }
        let add = |user: uuid::Uuid| format!("members/{user}/groups?group={group}");

        let refused = path_call(&state, &owner, "create", add(guest.actor_id)).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_input", "{refused}");
        assert_eq!(
            error["message"], "Share artifacts with guests directly.",
            "{refused}"
        );
        let refused = path_call(&state, &owner, "create", add(inactive.actor_id)).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "forbidden", "{refused}");

        let user = suspended.actor_id;
        path_call(&state, &owner, "create", add(user)).await?;
        path_call(
            &state,
            &owner,
            "update",
            format!("members/{user}/suspension"),
        )
        .await?;
        let removal = format!("members/{user}/groups/{group}/removal");
        let removed = path_call(&state, &owner, "update", removal).await?;
        assert_eq!(removed["structuredContent"]["inGroup"], false, "{removed}");

        let reader = viewer(&state, &owner, "Reader").await?;
        let refused = path_call(&state, &reader, "create", add(user)).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "forbidden", "{refused}");
        for person in [&guest, &inactive, &suspended] {
            assert!(!in_group(&pool, org, group, person.actor_id).await?);
        }
        Ok(())
    })
    .await
}

/// A group that is not this organization's, from another organization or made up, is not
/// found in both directions; on add, so is a person who is not a member here. Nothing changes
/// in either organization.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_group_other_org() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_group_other_org", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let other = member(&state, "Other owner").await?;
        let outsider = viewer(&state, &other, "Outsider").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let theirs = group_with(&pool, other.org_id, "Editor", "allow", false).await?;
        let ours = group_with(&pool, owner.org_id, "Editor", "allow", false).await?;
        path_call(
            &state,
            &other,
            "create",
            format!("members/{}/groups?group={theirs}", outsider.actor_id),
        )
        .await?;
        let before = (
            group_effects(&pool, owner.org_id).await?,
            group_effects(&pool, other.org_id).await?,
        );

        let (stranger, mine) = (outsider.actor_id, teammate.actor_id);
        let (unknown, nobody) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        for (verb, path) in [
            ("create", format!("members/{mine}/groups?group={unknown}")),
            ("create", format!("members/{stranger}/groups?group={ours}")),
            ("create", format!("members/{nobody}/groups?group={ours}")),
            ("create", format!("members/{mine}/groups?group={theirs}")),
            (
                "update",
                format!("members/{stranger}/groups/{theirs}/removal"),
            ),
            ("update", format!("members/{mine}/groups/{unknown}/removal")),
        ] {
            let result = path_call(&state, &owner, verb, path.clone()).await?;
            let error = &result["structuredContent"]["error"];
            assert_eq!(error["code"], "not_found", "{path}: {result}");
            let after = (
                group_effects(&pool, owner.org_id).await?,
                group_effects(&pool, other.org_id).await?,
            );
            assert_eq!(after, before, "{path}: {result}");
            assert!(in_group(&pool, other.org_id, theirs, stranger).await?);
            assert!(!in_group(&pool, other.org_id, theirs, mine).await?);
        }
        assert!(!in_group(&pool, owner.org_id, ours, stranger).await?);
        Ok(())
    })
    .await
}

/// Restoration and group changes refuse an organization admin who cannot delegate a role
/// they would hand out, so their refusal names no admin-only next step; suspension refuses
/// only non-admins, and keeps its.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_refusal_recovery() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_refusal_recovery", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let org = owner.org_id;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let manager = viewer(&state, &owner, "Later administrator").await?;
        let make_admin = "INSERT INTO authz_grants\
            (id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
            SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles \
            WHERE org_id=$2 AND name='Organization manager'";
        for admin in [manager.actor_id, teammate.actor_id] {
            sqlx::query(make_admin)
                .bind(uuid::Uuid::new_v4())
                .bind(org)
                .bind(admin)
                .execute(&pool)
                .await?;
        }
        let admins = group_with(&pool, org, "Organization manager", "allow", false).await?;
        let user = teammate.actor_id;
        path_call(
            &state,
            &owner,
            "update",
            format!("members/{user}/suspension"),
        )
        .await?;

        let told = "Nothing changed. Do not retry. Tell the person what the message says.";
        for (verb, path, recovery) in [
            ("update", format!("members/{user}/restoration"), told),
            (
                "create",
                format!("members/{user}/groups?group={admins}"),
                "",
            ),
            (
                "update",
                format!("members/{user}/groups/{admins}/removal"),
                "",
            ),
        ] {
            let refused = path_call(&state, &manager, verb, path.clone()).await?;
            let error = &refused["structuredContent"]["error"];
            assert_eq!(error["code"], "forbidden", "{path}: {refused}");
            assert_eq!(error["recovery"], recovery, "{path}: {refused}");
        }

        let reader = viewer(&state, &owner, "Reader").await?;
        for (verb, path) in [
            ("update", format!("members/{}/suspension", manager.actor_id)),
            ("update", format!("members/{user}/restoration")),
            ("create", format!("members/{user}/groups?group={admins}")),
        ] {
            let refused = path_call(&state, &reader, verb, path.clone()).await?;
            let error = &refused["structuredContent"]["error"];
            assert_eq!(error["code"], "forbidden", "{path}: {refused}");
            assert_ne!(error["recovery"], "", "{path}: {refused}");
        }
        Ok(())
    })
    .await
}

/// The item of `list` whose `key` is `id`, or null.
fn with_id(list: &Value, key: &str, id: uuid::Uuid) -> Value {
    let items = list.as_array().cloned().unwrap_or_default();
    let found = items.into_iter().find(|item| item[key] == json!(id));
    found.unwrap_or(Value::Null)
}

mod members;

/// `read members` lists what each group grants, before anyone is in it, under the same
/// filter as the grants it lists on a member.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_group_grants() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_group_grants", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let org = owner.org_id;
        let group = group_with(&pool, org, "Viewer", "allow", false).await?;
        let on = "INSERT INTO authz_grants\
            (id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
            SELECT $1,$2,$3,'group',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5";
        let grant_on = |resource: uuid::Uuid, role: &'static str| {
            let pool = pool.clone();
            async move {
                let query = sqlx::query(on).bind(uuid::Uuid::new_v4()).bind(org);
                query
                    .bind(resource)
                    .bind(group)
                    .bind(role)
                    .execute(&pool)
                    .await?;
                anyhow::Ok(())
            }
        };
        grant_on(owner.project_id, "Editor").await?;

        let listed = path_call(&state, &owner, "read", "members".into()).await?;
        let entry = with_id(&listed["structuredContent"]["groups"], "groupId", group);
        let grants = entry["grants"].as_array().cloned().unwrap_or_default();
        let mut held: Vec<String> = grants
            .iter()
            .map(|g| format!("{} on {}", g["role"], g["resource"]["kind"]))
            .collect();
        held.sort();
        let expected = [r#""Editor" on "project""#, r#""Viewer" on "organization""#];
        assert_eq!(held, expected, "{listed}");

        // A private thread blocks an administrator's access authority over it.
        let private = uuid::Uuid::new_v4();
        let thread = "INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) \
            VALUES($1,$2,$2,'thread',true,$3)";
        sqlx::query(thread)
            .bind(private)
            .bind(org)
            .bind(owner.actor_id)
            .execute(&pool)
            .await?;
        grant_on(private, "Editor").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        let manager = viewer(&state, &owner, "Later administrator").await?;
        let make_admin = "INSERT INTO authz_grants\
            (id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
            SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles \
            WHERE org_id=$2 AND name='Admin'";
        sqlx::query(make_admin)
            .bind(uuid::Uuid::new_v4())
            .bind(org)
            .bind(manager.actor_id)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(org)
            .bind(group)
            .bind(teammate.actor_id)
            .execute(&pool)
            .await?;

        let listed = path_call(&state, &manager, "read", "members".into()).await?;
        let read = &listed["structuredContent"];
        let group_grants = with_id(&read["groups"], "groupId", group)["grants"].clone();
        let row = with_id(&read["members"], "memberId", teammate.actor_id);
        let rows = row["grants"].as_array().cloned().unwrap_or_default();
        let through_group: Vec<Value> = rows.into_iter().filter(|g| !g["via"].is_null()).collect();
        assert_eq!(group_grants, json!(through_group), "{listed}");
        assert!(
            !listed.to_string().contains(&private.to_string()),
            "{listed}"
        );
        assert_eq!(group_grants.as_array().map(Vec::len), Some(2), "{listed}");
        Ok(())
    })
    .await
}

/// A member of `admin`'s organization who may only read it, with an agent connection to the
/// admin's project.
async fn viewer(state: &AppState, admin: &Grant, name: &str) -> anyhow::Result<Grant> {
    let pool = &state.pool;
    crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, admin.org_id).await?;
    seed_org_manager(pool, admin.org_id).await?;
    let actor = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(actor)
        .bind(name)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(admin.org_id)
        .bind(actor)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
        .bind(uuid::Uuid::new_v4()).bind(admin.org_id).bind(actor).execute(pool).await?;
    let grant = Grant {
        id: uuid::Uuid::new_v4(),
        actor_id: actor,
        ..admin.clone()
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Viewer',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(grant.org_id).bind(grant.project_id).bind(uuid::Uuid::new_v4().to_string()).execute(pool).await?;
    Ok(grant)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and S3; creates and drops an isolated schema"]
async fn postgres_knowledge_creation_and_decisions_require_their_content_roles()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_knowledge_roles", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        for (label, roles, allowed, can_decide) in [
            ("Editor", &["Editor"][..], true, false),
            ("Contributor", &["Contributor"][..], true, true),
            ("Reviewer", &["Reviewer"][..], false, true),
            ("Viewer", &["Viewer"][..], false, false),
            ("Read only", &["Read only"][..], false, false),
            ("Admin", &["Admin"][..], true, true),
        ] {
            let actor = viewer(&state, &owner, label).await?;
            sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2")
                .bind(actor.org_id).bind(actor.actor_id).execute(&pool).await?;
            for role in roles {
                sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$4")
                    .bind(uuid::Uuid::new_v4()).bind(actor.org_id).bind(actor.actor_id).bind(role)
                    .execute(&pool).await?;
            }
            let call = |grant: &Grant, name: &'static str, arguments: Value| {
                let (state, grant) = (state.clone(), grant.clone());
                async move {
                    let guard = agent_access::operation_guard(&state, grant.id).await?;
                    let response = call_as(state, grant, Some(guard), name, arguments).await?;
                    anyhow::Ok(response["result"].clone())
                }
            };
            let root = call(&actor, "read", json!({"path":"/"})).await?;
            assert_eq!(root["isError"], false, "{label}: {root}");
            assert!(root["structuredContent"]["knowledgeTypes"]["types"].is_array(), "{label}: {root}");
            let snapshot = || async {
                sqlx::query_scalar::<_, Value>(
                    "SELECT jsonb_build_object(
                        'head', (SELECT to_jsonb(h) FROM knowledge_file_heads h WHERE project_id=$1),
                        'publications', (SELECT jsonb_agg(to_jsonb(p) ORDER BY revision) FROM knowledge_file_publications p WHERE project_id=$1),
                        'resources', (SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM resources r WHERE project_id=$1)
                    )",
                ).bind(owner.project_id).fetch_one(&pool).await
            };
            let before = snapshot().await?;
            let document = uuid::Uuid::new_v4();
            let path = format!("scope/{document}.md");
            let content = format!("---\nid: {document}\ntype: scope\ntitle: Permission proposal\nstatus: proposed\n---\n# Permission proposal\n\nA valid proposed scope.\n");
            let arguments = json!({
                "path":format!("knowledge/{path}?key=create-{document}"),
                "body":content
            });
            let created = call(&actor, "create", arguments.clone()).await?;
            if allowed {
                assert_eq!(created["isError"], false, "{label}: {created}");
                assert_eq!(created["structuredContent"]["documentId"], json!(document), "{label}: {created}");
                let revision: uuid::Uuid = serde_json::from_value(created["structuredContent"]["revision"].clone())?;
                let stored: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM knowledge_file_publications p JOIN knowledge_file_heads h ON h.project_id=p.project_id AND h.revision=p.revision WHERE p.project_id=$1 AND p.revision=$2 AND p.actor_id=$3)")
                    .bind(owner.project_id).bind(revision).bind(actor.actor_id).fetch_one(&pool).await?;
                assert!(stored, "{label} publishes the actual project head");
                let read = call(&actor, "read", json!({"path":format!("knowledge/{document}")})).await?;
                assert_eq!(read["isError"], false, "{label}: {read}");
                assert_eq!(read["structuredContent"]["document"]["standing"], "proposed", "{label}: {read}");
                assert_eq!(read["structuredContent"]["revision"], json!(revision), "{label}: {read}");
            } else {
                assert_eq!(created["isError"], true, "{label}: {created}");
                assert_eq!(created["structuredContent"]["error"]["code"], "forbidden", "{label}: {created}");
                assert_eq!(snapshot().await?, before, "{label} leaves persisted knowledge unchanged");
            }
            let proposed = if allowed {
                created
            } else {
                let seeded = call(&owner, "create", arguments).await?;
                assert_eq!(seeded["isError"], false, "{label}: {seeded}");
                seeded
            };
            let revision = proposed["structuredContent"]["revision"].as_str().unwrap();
            let before_decision = snapshot().await?;
            let decided = call(&actor, "update", json!({
                "path":format!("knowledge/{document}/decision?key=accept-{document}&revision={revision}"),
                "body":"accept"
            })).await?;
            if can_decide {
                assert_eq!(decided["isError"], false, "{label}: {decided}");
                assert_eq!(decided["structuredContent"]["action"], "accept", "{label}: {decided}");
                assert_ne!(snapshot().await?, before_decision, "{label} persists acceptance");
            } else {
                assert_eq!(decided["isError"], true, "{label}: {decided}");
                assert_eq!(decided["structuredContent"]["error"]["code"], "forbidden", "{label}: {decided}");
                assert_eq!(snapshot().await?, before_decision, "{label} cannot change the exact proposed revision");
            }
            let read = call(&owner, "read", json!({"path":format!("knowledge/{document}")})).await?;
            assert_eq!(read["isError"], false, "{label}: {read}");
            assert_eq!(read["structuredContent"]["document"]["standing"],
                if can_decide { "accepted" } else { "proposed" }, "{label}: {read}");
            if !can_decide {
                assert_eq!(read["structuredContent"]["revision"], revision, "{label}: {read}");
            }
        }
        Ok(())
    }).await
}

/// An invited member set to Read only on one project cannot write there through the System
/// MCP: the project tier masks the Contributor tier the invitation gave at the organization.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and S3; creates and drops an isolated schema"]
async fn postgres_project_read_only_masks_an_invited_member_in_mcp_writes() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_project_read_only", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let invited = viewer(&state, &owner, "Invited").await?;
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2")
            .bind(invited.org_id).bind(invited.actor_id).execute(&pool).await?;
        let mut tx = pool.begin().await?;
        state.authz.grant_invited_member_in_tx(&mut tx, invited.org_id, invited.actor_id).await?;
        tx.commit().await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','role' FROM authz_roles WHERE org_id=$2 AND tier=1")
            .bind(uuid::Uuid::new_v4()).bind(invited.org_id).bind(invited.project_id).bind(invited.actor_id)
            .execute(&pool).await?;
        let guard = agent_access::operation_guard(&state, invited.id).await?;
        let document = uuid::Uuid::new_v4();
        let created = call_as(state, invited, Some(guard), "create", json!({
            "path":format!("knowledge/scope/{document}.md?key=create-{document}"),
            "body":format!("---\nid: {document}\ntype: scope\ntitle: Read only\nstatus: proposed\n---\n# Read only\n\nA proposed scope.\n")
        })).await?["result"].clone();
        assert_eq!(created["structuredContent"]["error"]["code"], "forbidden", "{created}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_thread_question_and_delivery_paths_require_thread_read() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_thread_read_roles", |pool| async move {
        use events::tests::{member, state_for, work};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let reader = viewer(&state, &owner, "Viewer").await?;
        let blocked = viewer(&state, &owner, "Blocked viewer").await?;
        let (thread, _) = work(&pool, &owner).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).bind(thread).bind(blocked.actor_id)
            .execute(&pool).await?;
        let question = uuid::Uuid::new_v4();
        let delivery = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-read-permission','Which region?',$3)")
            .bind(question).bind(thread).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'Read-only delivery')")
            .bind(delivery).bind(thread).execute(&pool).await?;
        let snapshot = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_build_object(
                    'work', (SELECT to_jsonb(w) FROM team_work w WHERE thread_id=$1),
                    'questions', (SELECT jsonb_agg(to_jsonb(q) ORDER BY id) FROM team_questions q WHERE thread_id=$1),
                    'deliveries', (SELECT jsonb_agg(to_jsonb(d) ORDER BY sequence) FROM team_deliveries d WHERE thread_id=$1)
                )",
            ).bind(thread).fetch_one(&pool).await
        };
        let before = snapshot().await?;
        for (collection, expected) in [("questions", question), ("deliveries", delivery)] {
            for (grant, allowed) in [(&reader, true), (&blocked, false)] {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                let response = call_as(
                    state.clone(), grant.clone(), Some(guard), "read",
                    json!({"path":format!("threads/{thread}/{collection}")}),
                ).await?;
                let result = &response["result"];
                if allowed {
                    assert_eq!(result["isError"], false, "{collection}: {result}");
                    let content = &result["structuredContent"];
                    let rows = content.as_array().or_else(|| content["result"].as_array())
                        .expect("projected thread collection");
                    assert_eq!(rows.len(), 1, "{collection}: {result}");
                    assert_eq!(rows[0]["id"], json!(expected), "{collection}: {result}");
                    if collection == "questions" {
                        assert_eq!(rows[0]["question"], "Which region?", "{result}");
                    } else {
                        assert_eq!(rows[0]["state"], "queued", "{result}");
                    }
                } else {
                    assert_eq!(result["isError"], true, "{collection}: {result}");
                    assert_eq!(result["structuredContent"]["error"]["code"], "forbidden", "{collection}: {result}");
                }
                assert_eq!(snapshot().await?, before, "{collection} read leaves work unchanged");
            }
        }
        Ok(())
    }).await
}

/// Test Instance 2, 14 November 2026: a delivery stopped because its environment's model
/// credential expired, and the person's bot read the thread and said Studio gave no reason.
/// The bot's `read threads/<id>` carries the reason Studio stores for that failed turn, in its
/// progress, its attention and the text a host reads, to everyone who may read the thread.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_bot_reads_why_a_delivery_lost_its_model_access() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_thread_model_access", |pool| async move {
        use events::tests::{member, state_for, work};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let reader = viewer(&state, &owner, "Viewer").await?;
        let (thread, _) = work(&pool, &owner).await?;
        // The starter's coding subscription is connected, so the attention is the failure's.
        sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
            .bind(owner.actor_id).execute(&pool).await?;
        // What the reconcile pass stores from the failed turn the harness wrote.
        let progress = crate::team_work::observed_failure(&json!({"events":[
            {"type":"turn.started"},
            {"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED","message":"credential_unavailable",
                "details":{"name":"AI_APICallError","statusCode":500,
                    "responseBodySnippet":r#"{"error":"credential_unavailable","message":"Credential placeholder could not be resolved"}"#}}},
            {"type":"session.waiting"}
        ]}))
        .expect("a failed turn has a failure line");
        let sentence = "This installation’s model access was unavailable, so the work stopped. Ask Chief to retry this thread. If it fails again, ask the people who run this Hamster installation.";
        assert_eq!(progress, format!("Delivery execution failed: {sentence}"));
        sqlx::query("UPDATE team_work SET state='failed',progress=$2 WHERE thread_id=$1")
            .bind(thread).bind(&progress).execute(&pool).await?;
        for grant in [&owner, &reader] {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(
                state.clone(), grant.clone(), Some(guard), "read",
                json!({"path":format!("threads/{thread}")}),
            ).await?;
            let result = &response["result"];
            assert_eq!(result["isError"], false, "{result}");
            let status = &result["structuredContent"];
            assert_eq!(status["state"], "failed", "{result}");
            assert_eq!(status["progress"], json!(progress), "{result}");
            assert_eq!(
                status["attention"]["waitingFor"]["message"],
                json!(progress),
                "{result}"
            );
            assert!(result["content"][0]["text"].as_str().is_some_and(|text| text.contains(sentence)), "{result}");
        }
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_admin_manages_projects_and_people_through_their_agent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_people", projects_and_people).await
}

/// An organization admin's agent covers the project it creates, reads the members and grants
/// and removes a role, as Studio's settings do. A member who only reads the organization is
/// refused each of these, and nothing changes for them.
async fn projects_and_people(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for};
    let state = state_for(pool.clone()).await?;
    let admin = member(&state, "Admin").await?;
    let reader = viewer(&state, &admin, "Reader").await?;
    let call = |grant: &Grant, name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let refused = |result: &Value| result["structuredContent"]["error"]["code"].clone();

    // The admin's new project is covered at once and reachable by its prefix.
    let created = call(
        &admin,
        "create",
        json!({"path":"source/project","body":"Payments"}),
    )
    .await?;
    let project = &created["structuredContent"];
    assert_eq!(created["isError"], false, "{created}");
    assert_eq!(project["created"], true);
    assert_eq!(project["covered"], true);
    let prefix = project["path"].as_str().unwrap().to_owned();
    assert!(prefix.starts_with("projects/payments"), "{created}");
    let listed = call(&admin, "read", json!({"path":"projects"})).await?;
    assert!(listed.to_string().contains(&prefix), "{listed}");
    let threads = call(&admin, "read", json!({"path": format!("{prefix}threads")})).await?;
    assert_eq!(threads["isError"], false, "{threads}");
    // A project that already exists is never added by the agent: the person adds it.
    let other = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Billing','billing')")
        .bind(other)
        .bind(admin.org_id)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(other).bind(admin.org_id).bind(admin.actor_id).execute(&pool).await?;
    let existing = call(
        &admin,
        "create",
        json!({"path":"source/project","body":"Billing"}),
    )
    .await?;
    let existing = &existing["structuredContent"];
    assert_eq!(existing["created"], false, "{existing}");
    assert_eq!(existing["covered"], false, "{existing}");
    let settings = format!("{}/#settings/agents", state.config.origin());
    assert_eq!(existing["addProjectUrl"], settings);
    assert!(!agent_access::covers(&pool, admin.id, other).await?);
    let uncovered = call(&admin, "read", json!({"path":"projects/billing/threads"})).await?;
    assert!(
        uncovered["structuredContent"]["error"]["recovery"]
            .as_str()
            .unwrap()
            .contains(&settings),
        "{uncovered}"
    );
    let by_reader = call(
        &reader,
        "create",
        json!({"path":"source/project","body":"Billing"}),
    )
    .await?;
    assert_eq!(refused(&by_reader), "forbidden", "{by_reader}");
    assert!(
        !by_reader.to_string().contains(&other.to_string()),
        "{by_reader}"
    );

    // A connection missing a project still reads members, so a grantor's agent can find the
    // teammate it grants to; People's changes need every project, so cover Billing here.
    let narrow = call(&admin, "read", json!({"path":"members"})).await?;
    assert_eq!(narrow["isError"], false, "{narrow}");
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(admin.id)
    .bind(admin.org_id)
    .bind(other)
    .execute(&pool)
    .await?;

    // Members, with their grants, roles and groups.
    let members = call(&admin, "read", json!({"path":"members"})).await?;
    let read = &members["structuredContent"];
    assert_eq!(members["isError"], false, "{members}");
    let reader_row = read["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["memberId"] == json!(reader.actor_id))
        .unwrap()
        .clone();
    assert_eq!(reader_row["grants"][0]["role"], "Viewer", "{members}");
    assert_eq!(read["invitations"], json!([]), "{members}");
    assert!(
        read["untrusted"].to_string().contains("members"),
        "{members}"
    );
    let editor = read["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|role| role["name"] == "Editor")
        .unwrap()["roleId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        refused(&call(&reader, "read", json!({"path":"members"})).await?),
        "forbidden"
    );

    // A role on this project for the reader, once; then removed.
    let path = format!("grants?role={editor}&member={}", reader.actor_id);
    let granted = call(&admin, "create", json!({"path": path})).await?;
    assert_eq!(granted["structuredContent"]["created"], true, "{granted}");
    assert_eq!(
        granted["structuredContent"]["resourceId"],
        json!(admin.project_id)
    );
    let again = call(&admin, "create", json!({"path": path})).await?;
    assert_eq!(again["structuredContent"]["created"], false, "{again}");
    let grant_id = granted["structuredContent"]["grantId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(again["structuredContent"]["grantId"], grant_id);
    state
        .authz
        .check(reader.actor_id, admin.org_id, admin.project_id, "edit")
        .await?;
    let self_grant = call(&reader, "create", json!({"path": format!("grants?role={editor}&member={}&resource={}", reader.actor_id, admin.org_id)})).await?;
    assert_eq!(refused(&self_grant), "forbidden", "{self_grant}");
    // The reader's own grant is their own access, refused before any role check.
    let by_reader = call(
        &reader,
        "update",
        json!({"path": format!("grants/{grant_id}/removal")}),
    )
    .await?;
    assert_eq!(refused(&by_reader), "invalid_input", "{by_reader}");
    let removed = call(
        &admin,
        "update",
        json!({"path": format!("grants/{grant_id}/removal")}),
    )
    .await?;
    assert_eq!(removed["structuredContent"]["removed"], true, "{removed}");
    assert!(
        state
            .authz
            .check(reader.actor_id, admin.org_id, admin.project_id, "edit")
            .await
            .is_err()
    );
    let gone = call(
        &admin,
        "update",
        json!({"path": format!("grants/{grant_id}/removal")}),
    )
    .await?;
    assert_eq!(refused(&gone), "not_found", "{gone}");
    // A project Admin tier asked for again is the one that exists: the check on it does not
    // ask for manage_org, which exists only at the organization.
    let admin_tier: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND tier=3")
            .bind(admin.org_id)
            .fetch_one(&pool)
            .await?;
    let tiered = viewer(&state, &admin, "Tiered").await?;
    let tier_path = format!("grants?role={admin_tier}&member={}", tiered.actor_id);
    let tier = call(&admin, "create", json!({"path": tier_path})).await?;
    assert_eq!(tier["structuredContent"]["created"], true, "{tier}");
    let tier_again = call(&admin, "create", json!({"path": tier_path})).await?;
    assert_eq!(
        tier_again["structuredContent"]["created"], false,
        "{tier_again}"
    );
    let tier_id = tier["structuredContent"]["grantId"]
        .as_str()
        .unwrap()
        .to_owned();
    let by_reader = call(
        &reader,
        "update",
        json!({"path": format!("grants/{tier_id}/removal")}),
    )
    .await?;
    assert_eq!(refused(&by_reader), "forbidden", "{by_reader}");

    // The agent never changes its own person's access: not their grants, groups or membership.
    let own = "This would change your own access. Make that change yourself in Studio.";
    let group = group_with(&pool, admin.org_id, "Editor", "allow", false).await?;
    let mine: uuid::Uuid = sqlx::query_scalar("SELECT id FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2 ORDER BY id LIMIT 1")
        .bind(admin.org_id).bind(admin.actor_id).fetch_one(&pool).await?;
    for (verb, path) in [
        (
            "create",
            format!("grants?role={editor}&member={}", admin.actor_id),
        ),
        ("update", format!("grants/{mine}/removal")),
        (
            "create",
            format!("members/{}/groups?group={group}", admin.actor_id),
        ),
        (
            "update",
            format!("members/{}/groups/{group}/removal", admin.actor_id),
        ),
        ("update", format!("members/{}/restoration", admin.actor_id)),
    ] {
        let refusal = call(&admin, verb, json!({"path": path})).await?;
        assert_eq!(
            refusal["structuredContent"]["error"]["message"], own,
            "{path}: {refusal}"
        );
    }
    let kept: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM authz_grants WHERE id=$1)")
        .bind(mine)
        .fetch_one(&pool)
        .await?;
    assert!(kept);

    // A connection that no longer covers every project still grants on a project it covers,
    // as a grantor's agent does for a teammate, but nothing wider and no People changes.
    let elsewhere = call(&admin, "create", json!({"path": format!("grants?role={editor}&member={}&resource={other}", reader.actor_id)})).await?;
    let elsewhere = elsewhere["structuredContent"]["grantId"]
        .as_str()
        .unwrap()
        .to_owned();
    sqlx::query("DELETE FROM agent_connection_projects WHERE connection_id=$1 AND project_id=$2")
        .bind(admin.id)
        .bind(other)
        .execute(&pool)
        .await?;
    let on_project = call(&admin, "create", json!({"path": format!("grants?role={editor}&member={}&resource={}", reader.actor_id, admin.project_id)})).await?;
    assert_eq!(
        on_project["structuredContent"]["created"], true,
        "{on_project}"
    );
    let on_project = on_project["structuredContent"]["grantId"]
        .as_str()
        .unwrap()
        .to_owned();
    for (verb, path) in [
        (
            "create",
            format!(
                "grants?role={editor}&member={}&resource={}",
                reader.actor_id, admin.org_id
            ),
        ),
        (
            "create",
            format!(
                "grants?role={editor}&member={}&resource={other}",
                reader.actor_id
            ),
        ),
        ("update", format!("grants/{elsewhere}/removal")),
        (
            "create",
            format!("members/{}/groups?group={group}", reader.actor_id),
        ),
        ("update", format!("members/{}/suspension", reader.actor_id)),
        ("update", format!("members/{}/restoration", reader.actor_id)),
    ] {
        let refusal = call(&admin, verb, json!({"path": path})).await?;
        assert_eq!(refused(&refusal), "forbidden", "{path}: {refusal}");
        let recovery = refusal["structuredContent"]["error"]["recovery"]
            .as_str()
            .unwrap_or_default();
        assert!(recovery.contains("Settings > Agents"), "{path}: {refusal}");
    }
    assert!(!in_group(&pool, admin.org_id, group, reader.actor_id).await?);
    let removed = call(
        &admin,
        "update",
        json!({"path": format!("grants/{on_project}/removal")}),
    )
    .await?;
    assert_eq!(removed["structuredContent"]["removed"], true, "{removed}");

    // This test connection has no mail and cannot create identity accounts, so it can invite
    // nobody: every caller gets the same handoff refusal before any role check (server.rs,
    // `people`). Revoking still needs an organization admin first.
    let invite = json!({"path":"invitations?email=teammate@example.test","body":"Teammate"});
    for caller in [&reader, &admin] {
        let refusal = call(caller, "create", invite.clone()).await?;
        assert_eq!(refused(&refusal), "forbidden", "{refusal}");
        assert!(
            refusal
                .to_string()
                .contains("cannot create an identity account or send an email"),
            "{refusal}"
        );
    }
    let revoke = json!({"path": format!("invitations/{}/revocation", uuid::Uuid::new_v4())});
    let by_reader = call(&reader, "update", revoke.clone()).await?;
    assert_eq!(refused(&by_reader), "forbidden", "{by_reader}");
    let by_admin = call(&admin, "update", revoke).await?;
    assert_eq!(refused(&by_admin), "not_configured", "{by_admin}");
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'operation' IN ('members.list','grants.create','grants.remove','invitations.create','invitations.revoke')")
        .fetch_one(&pool).await?;
    assert!(audited >= 10, "each people call is audited: {audited}");
    Ok(())
}

#[tokio::test]
async fn tools_call_teaches_the_ontology_without_studio() -> anyhow::Result<()> {
    // A tools call always carries the grant's guard; without one, read / is an internal error.
    let root = call_tool("read", json!({"path":"/"})).await?;
    assert_eq!(root["error"]["code"], -32603, "{root}");

    let old = call_tool("thread_status", json!({"threadId": uuid::Uuid::new_v4()})).await?;
    assert_eq!(old["error"]["code"], -32602, "{old}");

    let cancel = call_tool(
        "update",
        json!({"path":"discovery/11111111-1111-4111-8111-111111111111?state=cancelled"}),
    )
    .await?;
    let error = &cancel["result"]["structuredContent"]["error"];
    assert_eq!(error["allow"], json!(["update"]), "{cancel}");
    assert!(
        error["recovery"]
            .as_str()
            .unwrap()
            .contains("discovery/<invocationId>/cancellation"),
        "{cancel}"
    );

    let deleted = call_tool(
        "delete",
        json!({"path":"discovery/11111111-1111-4111-8111-111111111111"}),
    )
    .await?;
    assert!(
        deleted["error"].is_object() || deleted["result"]["isError"] == true,
        "{deleted}"
    );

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

/// `submit_feedback` refuses a report it can't record through the real MCP path, before Studio
/// runs; a valid one reaches Studio, which needs the grant's guard.
#[tokio::test]
async fn submit_feedback_refuses_bad_reports_before_studio() -> anyhow::Result<()> {
    use feedback::tests::{PNG, image};
    let error = |response: &Value| response["result"]["structuredContent"]["error"].clone();
    let empty = call_tool("submit_feedback", json!({"kind":"broken","body":""})).await?;
    assert_eq!(empty["result"]["isError"], true, "{empty}");
    assert_eq!(error(&empty)["code"], "invalid_input");
    let mut big = PNG.to_vec();
    big.resize(feedback::IMAGE_MAX_BYTES + 1, 0);
    let large = call_tool(
        "submit_feedback",
        json!({"kind":"broken","body":"See this.","image":image(&big, "image/png")}),
    )
    .await?;
    assert!(
        error(&large)["message"]
            .as_str()
            .unwrap()
            .contains("512 KiB"),
        "{large}"
    );
    let mislabeled = call_tool(
        "submit_feedback",
        json!({"kind":"broken","body":"See this.","image":image(PNG, "image/gif")}),
    )
    .await?;
    assert_eq!(error(&mislabeled)["code"], "invalid_input", "{mislabeled}");
    let valid = call_tool(
        "submit_feedback",
        json!({"kind":"broken","body":"read threads returned 500."}),
    )
    .await?;
    assert_eq!(valid["error"]["code"], -32603, "{valid}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops an isolated schema"]
async fn postgres_submit_feedback_records_reports_under_the_grant() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_feedback", feedback_reports).await
}

async fn feedback_reports(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for};
    use feedback::tests::{PNG, image};
    let state = state_for(pool.clone()).await?;
    let reporter = member(&state, "Reporter").await?;
    // A 2026-07-28 request names its client, as a modern host sends each call.
    let send = |arguments: Value| {
        let (state, grant) = (state.clone(), reporter.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let meta: Value = serde_json::from_str(&format!("{{{MODERN_META}}}"))?;
            let body = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"submit_feedback","arguments":arguments,"_meta":meta["_meta"]}});
            let headers = [
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "tools/call"),
                ("mcp-name", "submit_feedback"),
            ];
            let response = request_as(state, grant, Some(guard), body, &headers).await?;
            anyhow::Ok(response["result"].clone())
        }
    };

    let text = json!({"kind":"broken","tool":"read threads","body":"read threads returned 500.","expected":"The thread list.","error":"Hamster could not complete this request."});
    let first = send(text.clone()).await?;
    assert_eq!(first["isError"], false, "{first}");
    let id: uuid::Uuid = serde_json::from_value(first["structuredContent"]["feedbackId"].clone())?;
    assert_eq!(first["structuredContent"]["replayed"], false);
    let row = sqlx::query_as::<_, (uuid::Uuid, uuid::Uuid, uuid::Uuid, String, Option<String>, Option<String>, String, Option<String>, String, Option<Value>)>(
        "SELECT org_id,project_id,grant_id,client_id,client_name,client_version,kind,tool,body,image_ref FROM mcp_feedback WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        row,
        (
            reporter.org_id,
            reporter.project_id,
            reporter.id,
            "other".into(),
            Some("claude-code".into()),
            Some("2".into()),
            "broken".into(),
            Some("read threads".into()),
            "read threads returned 500.".into(),
            None
        )
    );
    // A retried identical report is the same report.
    let replay = send(text.clone()).await?;
    assert_eq!(
        replay["structuredContent"]["feedbackId"],
        json!(id),
        "{replay}"
    );
    assert_eq!(replay["structuredContent"]["replayed"], true);

    let shot = send(
        json!({"kind":"confusing","body":"The card is empty.","image":image(PNG, "image/png")}),
    )
    .await?;
    assert_eq!(shot["isError"], false, "{shot}");
    let (image_ref, image_type): (Value, String) =
        sqlx::query_as("SELECT image_ref,image_type FROM mcp_feedback WHERE id=$1")
            .bind(serde_json::from_value::<uuid::Uuid>(
                shot["structuredContent"]["feedbackId"].clone(),
            )?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(image_type, "image/png");
    let stored: crate::knowledge_files::storage::ObjectRef = serde_json::from_value(image_ref)?;
    assert_eq!(
        crate::knowledge_files::Storage::configured()?
            .read(&stored)
            .await?,
        PNG,
        "the screenshot reads back from object storage"
    );

    let refused = send(json!({"kind":"broken","body":" "})).await?;
    assert_eq!(
        refused["structuredContent"]["error"]["code"],
        "invalid_input"
    );
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'operation'='feedback.send' AND data->>'grantId'=$1 AND (data->>'succeeded')::boolean",
    )
    .bind(reporter.id.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(audited, 3, "each recorded or replayed report is audited");

    // A connection-era call names no client per request, so none is recorded.
    let guard = agent_access::operation_guard(&state, reporter.id).await?;
    let era = call_as(
        state.clone(),
        reporter.clone(),
        Some(guard),
        "submit_feedback",
        json!({"kind":"idea","body":"Let read threads filter by phase."}),
    )
    .await?;
    let client: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT client_name,client_version FROM mcp_feedback WHERE id=$1")
            .bind(serde_json::from_value::<uuid::Uuid>(
                era["result"]["structuredContent"]["feedbackId"].clone(),
            )?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(client, (None, None), "{era}");

    // The same problem reported a day later is a new report.
    sqlx::query("UPDATE mcp_feedback SET created_at=now()-interval '2 days' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await?;
    let later = send(text.clone()).await?;
    assert_eq!(later["structuredContent"]["replayed"], false, "{later}");
    assert_ne!(later["structuredContent"]["feedbackId"], json!(id));

    // One person's reports are limited per hour: three in this hour so far, then the 20th
    // is recorded and the 21st refused. A repeat is still answered.
    for n in 4..feedback::PER_HOUR {
        sqlx::query("INSERT INTO mcp_feedback(org_id,project_id,actor_id,grant_id,client_id,kind,body,digest) VALUES($1,$2,$3,$4,'other','idea','Earlier.',$5)")
            .bind(reporter.org_id).bind(reporter.project_id).bind(reporter.actor_id).bind(reporter.id)
            .bind(format!("{n:064x}"))
            .execute(&pool).await?;
    }
    let last = send(json!({"kind":"missing","body":"No way to rename a thread."})).await?;
    assert_eq!(
        last["isError"], false,
        "the 20th report is recorded: {last}"
    );
    let limited = send(json!({"kind":"missing","body":"No way to archive a thread."})).await?;
    let error = &limited["structuredContent"]["error"];
    assert_eq!(error["code"], "rate_limited", "{limited}");
    assert_eq!(error["status"], 429);
    let again = send(
        json!({"kind":"confusing","body":"The card is empty.","image":image(PNG, "image/png")}),
    )
    .await?;
    assert_eq!(again["structuredContent"]["replayed"], true, "{again}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_project_feedback_is_scoped_and_replays() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_project_feedback", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let reporter = member(&state, "Reporter").await?;
        let unrelated = member(&state, "Unrelated").await?;
        let send = |body: &'static str, grant: agent_access::Grant| {
            let state = state.clone();
            async move {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                let reply = call_as(
                    state, grant, Some(guard), "create",
                    json!({"path":"feedback?key=checkout&traceId=0000000000000000000000000000000a","body":body}),
                )
                .await?;
                anyhow::Ok(reply["result"]["structuredContent"].clone())
            }
        };
        let first = send("Checkout lost the cart.", reporter.clone()).await?;
        let retry = send("Checkout lost the cart.", reporter.clone()).await?;
        assert_eq!(first["replayed"], false, "{first}");
        assert_eq!(retry["replayed"], true, "{retry}");
        assert_eq!(retry["feedbackId"], first["feedbackId"]);
        let refused = send("Checkout worked.", reporter.clone()).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");

        let other = send("Checkout lost the cart.", unrelated.clone()).await?;
        assert_ne!(other["feedbackId"], first["feedbackId"]);
        let call = |verb: &'static str, path: String, grant: agent_access::Grant| {
            let state = state.clone();
            async move {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                let reply = call_as(state, grant, Some(guard), verb, json!({"path":path})).await?;
                anyhow::Ok(reply["result"]["structuredContent"].clone())
            }
        };
        let id = first["feedbackId"].as_str().unwrap();
        let list = call("read", "feedback".into(), reporter.clone()).await?;
        assert_eq!(list["items"][0]["feedbackId"], id);
        assert_eq!(list["groups"]["unclassified"]["normal"][0], id);
        let entry = format!("feedback/{id}/entries?key=regroup&type=regroup&category=docs&priority=high");
        call("create", entry.clone(), reporter.clone()).await?;
        call("create", entry, reporter.clone()).await?;
        let report = call("read", format!("feedback/{id}"), reporter.clone()).await?;
        assert_eq!(report["body"], "Checkout lost the cart.");
        assert_eq!(report["category"], "docs");
        assert_eq!(report["priority"], "high");
        assert_eq!(report["entries"].as_array().unwrap().len(), 1);
        assert!(report["studioUrl"].is_string());
        let hidden = call("read", format!("feedback/{id}"), unrelated.clone()).await?;
        assert_eq!(hidden["error"]["code"], "not_found");
        let rows: Vec<(uuid::Uuid, Value)> = sqlx::query_as(
            "SELECT resource_id, payload->'evidence' FROM intelligence_events
             WHERE producer='studio:signals.feedback' ORDER BY cursor",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            rows,
            vec![
                (reporter.project_id, json!({"feedbackId":first["feedbackId"],"body":"Checkout lost the cart."})),
                (unrelated.project_id, json!({"feedbackId":other["feedbackId"],"body":"Checkout lost the cart."})),
            ]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_connection_acts_in_each_project_it_covers() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_projects", covered_projects).await
}

/// One connection, three projects of its organization: its home project, one it covers and
/// one it does not. A path acts in the project it names, and only in a covered one.
async fn covered_projects(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for, work};
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let (api, web) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    for (project, name, slug) in [(api, "API", "api"), (web, "Web", "web")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(project)
            .bind(owner.org_id)
            .bind(name)
            .bind(slug)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
    }
    let in_api = Grant {
        project_id: api,
        ..owner.clone()
    };
    let (home_thread, _) = work(&pool, &owner).await?;
    // `work` makes one ask per member, so the second project's thread is built here.
    let (api_thread, conversation) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(api_thread).bind(in_api.org_id).bind(api).bind(in_api.actor_id).bind(conversation).execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'API work','Contract')")
        .bind(api_thread)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(in_api.org_id).bind(api_thread).bind(api).bind(in_api.actor_id).bind(api_thread.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(api_thread).bind(in_api.org_id).bind(api).bind(conversation).bind(in_api.actor_id).bind(in_api.id).execute(&pool).await?;
    let call = |name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), owner.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let threads = |result: &Value| -> Vec<Value> {
        let listed = &result["structuredContent"];
        listed["result"]
            .as_array()
            .or(listed["threads"].as_array())
            .or(listed.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let has = |result: &Value, thread: uuid::Uuid| result.to_string().contains(&thread.to_string());

    // Before the member adds it, the connection covers its home project only.
    let listed = call("read", json!({"path":"projects"})).await?;
    let projects = listed["structuredContent"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1, "{listed}");
    assert_eq!(projects[0]["home"], true);
    assert_eq!(projects[0]["path"], "projects/events/");
    let uncovered = call("read", json!({"path":"projects/api/threads"})).await?;
    assert_eq!(uncovered["isError"], true, "{uncovered}");
    assert_eq!(uncovered["structuredContent"]["error"]["code"], "not_found");
    assert!(
        agent_access::active_grant(&state, owner.id, api)
            .await
            .is_err()
    );

    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(owner.id)
    .bind(owner.org_id)
    .bind(api)
    .execute(&pool)
    .await?;
    let listed = call("read", json!({"path":"projects"})).await?;
    let projects = listed["structuredContent"]["projects"].as_array().unwrap();
    assert_eq!(
        projects
            .iter()
            .map(|project| (project["slug"].as_str().unwrap(), project["home"] == true))
            .collect::<Vec<_>>(),
        vec![("events", true), ("api", false)],
        "{listed}"
    );

    // A prefixed path acts in that project and says so; an unprefixed one stays home.
    for path in [
        "projects/api/threads".to_owned(),
        format!("projects/{api}/threads"),
    ] {
        let scoped = call("read", json!({"path": path})).await?;
        assert_eq!(scoped["isError"], false, "{scoped}");
        assert!(
            has(&scoped, api_thread) && !has(&scoped, home_thread),
            "{scoped}"
        );
        assert!(!threads(&scoped).is_empty() || scoped["structuredContent"].is_object());
    }
    let home = call("read", json!({"path":"threads"})).await?;
    assert!(has(&home, home_thread) && !has(&home, api_thread), "{home}");
    let read = call(
        "read",
        json!({"path":format!("projects/api/threads/{api_thread}")}),
    )
    .await?;
    assert_eq!(
        read["structuredContent"]["threadId"],
        json!(api_thread),
        "{read}"
    );
    assert_eq!(
        read["structuredContent"]["project"]["slug"], "api",
        "{read}"
    );
    assert_eq!(
        read["structuredContent"]["project"]["path"],
        "projects/api/"
    );
    // Each thread exists only under its own project.
    for path in [
        format!("threads/{api_thread}"),
        format!("projects/api/threads/{home_thread}"),
    ] {
        let elsewhere = call("read", json!({"path": path})).await?;
        assert_eq!(
            elsewhere["structuredContent"]["error"]["code"], "not_found",
            "{elsewhere}"
        );
    }

    // A change in the covered project runs under the thread's own project and is audited there.
    let steer = json!({"path":format!("projects/api/threads/{api_thread}?key=steer-api"),"body":"Reuse the retry helper."});
    let sent = call("message", steer).await?;
    assert_eq!(sent["isError"], false, "{sent}");
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND operation_id='steer-api'",
    )
    .bind(api_thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(queued, 1);
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND resource_id=$1 AND data->>'grantId'=$2")
        .bind(api).bind(owner.id.to_string()).fetch_one(&pool).await?;
    assert!(
        audited >= 3,
        "calls in a project are audited on it: {audited}"
    );

    // A project of the same organization the connection does not cover names nothing, though
    // its member can read it; nor does a project that does not exist.
    for path in ["projects/web/threads", "projects/nowhere/threads"] {
        let refused = call("read", json!({"path": path})).await?;
        assert_eq!(
            refused["structuredContent"]["error"]["code"], "not_found",
            "{refused}"
        );
    }
    // Coverage removed, the next call is refused.
    sqlx::query("DELETE FROM agent_connection_projects WHERE connection_id=$1")
        .bind(owner.id)
        .execute(&pool)
        .await?;
    let removed = call("read", json!({"path":"projects/api/threads"})).await?;
    assert_eq!(
        removed["structuredContent"]["error"]["code"], "not_found",
        "{removed}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_message_names_its_project_by_the_prefix_read_projects_gives()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_message_prefix", message_prefix).await
}

/// A message's `sentIn.path` reads grantors in the message's project, through the MCP route,
/// from a connection that covers that project; from one that does not, it is refused.
async fn message_prefix(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{grantor_actor, member, state_for};
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let api = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'API','api')")
        .bind(api)
        .bind(owner.org_id)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(api).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
    let in_api = Grant {
        project_id: api,
        ..owner.clone()
    };
    let sender = grantor_actor(&state, &in_api, "Sam", &[("Editor", false, api)]).await?;
    let message: uuid::Uuid = sqlx::query_scalar("INSERT INTO team_messages(org_id,project_id,sender_id,body,operation_id,digest) VALUES($1,$2,$3,'I need approve in API.','ask',$4) RETURNING id")
        .bind(owner.org_id).bind(api).bind(sender.actor_id).bind("0".repeat(64)).fetch_one(&pool).await?;
    sqlx::query("INSERT INTO team_message_recipients(message_id,recipient_id) VALUES($1,$2)")
        .bind(message)
        .bind(owner.actor_id)
        .execute(&pool)
        .await?;
    let call = |arguments: Value| {
        let (state, grant) = (state.clone(), owner.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), "read", arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };

    let read = call(json!({"path":format!("messages/{message}")})).await?;
    let prefix = read["structuredContent"]["sentIn"]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(prefix, "projects/api/", "{read}");
    let grantors = json!({"path":format!("{prefix}teammates?grantors=approve")});

    // The receiver's connection covers only its home project: the prefix is refused, with the
    // person's next step.
    let uncovered = call(grantors.clone()).await?;
    let error = &uncovered["structuredContent"]["error"];
    assert_eq!(uncovered["isError"], true, "{uncovered}");
    assert_eq!(error["code"], "not_found", "{uncovered}");
    assert_eq!(error["message"], "This connection covers no project api.");
    assert!(
        error["recovery"]
            .as_str()
            .unwrap()
            .ends_with("/#settings/agents."),
        "{uncovered}"
    );

    // Covered, the same prefix answers for the sender's project, not the home one.
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(owner.id)
    .bind(owner.org_id)
    .bind(api)
    .execute(&pool)
    .await?;
    let covered = call(grantors).await?;
    assert_eq!(covered["isError"], false, "{covered}");
    assert_eq!(
        covered["structuredContent"]["project"]["path"], "projects/api/",
        "{covered}"
    );
    assert_eq!(
        covered["structuredContent"]["you"]["grant"]["resource"]["id"],
        json!(api),
        "{covered}"
    );
    let home = call(json!({"path":"teammates?grantors=approve"})).await?;
    assert_eq!(
        home["structuredContent"]["you"]["grant"]["resource"]["id"],
        json!(owner.project_id),
        "{home}"
    );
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
        json!({"revision":null,"types":[],"complete":true}),
        "{root}"
    );
    // A new connection with no webhook asks the person to connect one, in its first call.
    assert!(structured(&root)["suggestion"]["ask"].is_string(), "{root}");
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
    // Cancelling an ask is an update to its cancellation; it runs chief.cancel under the grant.
    let cancel = call(
        &owner,
        "update",
        json!({"path":format!("discovery/{invocation}/cancellation")}),
    )
    .await?;
    let code = cancel["structuredContent"]["error"]["code"].as_str();
    assert!(
        !matches!(code, Some("invalid_input" | "method_not_allowed")),
        "routed to Hamster: {cancel}"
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

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_person_decides_through_their_agent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_decide_on_request", decides_on_request).await
}

/// The journey from a plain host (like Grok): the model saves a scope with its lifecycle at
/// the top level, then the person says "accept it" and the agent records it.
async fn decides_on_request(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for};
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let call = |name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), owner.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let content = "---\ntype: scope\ntitle: Automatic dependency preparation\nstatus: proposed\napplies_to: [oss-system]\n---\n# Automatic dependency preparation\n\nPrepare dependencies before delivery.\n";
    let created = call(
        "create",
        json!({"path":"knowledge/scope/dependency-preparation.md?key=save-1","body":content}),
    )
    .await?;
    assert_eq!(created["isError"], false, "{created}");
    let document = created["structuredContent"]["documentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let read = call("read", json!({"path":format!("knowledge/{document}")})).await?;
    assert_eq!(
        read["structuredContent"]["document"]["standing"], "proposed",
        "a top-level status still lands as proposed: {read}"
    );

    let revision = read["structuredContent"]["revision"].as_str().unwrap();
    let decide = json!({"path":format!("knowledge/{document}/decision?key=accept-1&revision={revision}"),"body":"Accept\n\nAgreed in chat."});
    let decided = call("update", decide.clone()).await?;
    assert_eq!(decided["isError"], false, "{decided}");
    assert_eq!(
        decided["structuredContent"]["action"], "accept",
        "{decided}"
    );
    assert!(decided["structuredContent"]["studioUrl"].is_string());
    let replay = call("update", decide).await?;
    assert_eq!(replay["structuredContent"]["replayed"], true, "{replay}");
    for field in ["fileId", "action", "reviewedRevision", "revision"] {
        assert_eq!(
            replay["structuredContent"][field], decided["structuredContent"][field],
            "retry must preserve the original {field} even though acceptance moved the head"
        );
    }
    let read = call("read", json!({"path":format!("knowledge/{document}")})).await?;
    assert_eq!(
        read["structuredContent"]["document"]["standing"], "accepted",
        "{read}"
    );

    let current_revision = read["structuredContent"]["revision"].as_str().unwrap();
    let stale = call(
        "update",
        json!({"path":format!("knowledge/{document}/decision?key=stale-1&revision={revision}"),"body":"reject"}),
    ).await?;
    assert_eq!(stale["isError"], true, "{stale}");
    assert_eq!(
        stale["structuredContent"]["error"]["code"], "conflict",
        "{stale}"
    );
    // The refusal names who already decided, so the agent tells the person instead of retrying.
    let recovery = stale["structuredContent"]["error"]["recovery"]
        .as_str()
        .unwrap_or_default();
    assert!(
        recovery.contains("already accepted this document on")
            && recovery.contains("no decision is needed"),
        "{stale}"
    );

    assert_eq!(stale["structuredContent"]["error"]["documentId"], document);
    assert_eq!(
        stale["structuredContent"]["error"]["current"]["revision"],
        current_revision
    );
    assert_eq!(
        stale["structuredContent"]["error"]["current"]["document"]["standing"],
        "accepted"
    );

    // Asking again changes nothing, and rejecting accepted guidance retires it.
    let again = call(
        "update",
        json!({"path":format!("knowledge/{document}/decision?key=accept-2&revision={current_revision}"),"body":"accept"}),
    )
    .await?;
    assert_eq!(again["structuredContent"]["unchanged"], true, "{again}");
    let rejected = call(
        "update",
        json!({"path":format!("knowledge/{document}/decision?key=reject-1&revision={current_revision}"),"body":"reject"}),
    )
    .await?;
    assert_eq!(
        rejected["structuredContent"]["action"], "retire",
        "{rejected}"
    );
    let retire_replay = call(
        "update",
        json!({"path":format!("knowledge/{document}/decision?key=reject-1&revision={current_revision}"),"body":"reject"}),
    )
    .await?;
    assert_eq!(retire_replay["structuredContent"]["replayed"], true);
    assert_eq!(retire_replay["structuredContent"]["action"], "retire");
    assert_eq!(
        retire_replay["structuredContent"]["reviewedRevision"],
        rejected["structuredContent"]["reviewedRevision"]
    );
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'grantId'=$1 AND data->>'operation'='mcp.decide'",
    )
    .bind(owner.id.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(audited, 6, "each decision call is audited");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops an isolated schema"]
async fn postgres_an_author_edits_and_retires_their_own_note() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_own_note", author_edits_and_retires_own_note).await
}

/// A local session's claim note: an Editor (edit, no approve) touches it in place and releases
/// it with a retire, without Chief. Someone else's note and a proposal stay out of reach.
async fn author_edits_and_retires_own_note(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{decider_and_editor, state_for};
    let state = state_for(pool.clone()).await?;
    let (decider, editor) = decider_and_editor(&state).await?;
    let as_member = |grant: &Grant, name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let call = |name: &'static str, arguments: Value| as_member(&editor, name, arguments);
    let note = |body: &str| {
        format!("---\ntype: note\ntitle: 'Claim: own notes'\n---\n# Claim\n\n{body}\n")
    };
    let created = call(
        "create",
        json!({"path":"knowledge/notes/claims/own.md?key=claim-1","body":note("Started today.")}),
    )
    .await?;
    assert_eq!(created["isError"], false, "{created}");
    let document = created["structuredContent"]["documentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let revision = created["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    // Touch in place: same document and path, new content, still reference text.
    let touch = json!({"path":format!("knowledge/{document}?key=touch-1&revision={revision}"),"body":note("Last touched later.")});
    let touched = call("update", touch.clone()).await?;
    assert_eq!(touched["isError"], false, "{touched}");
    assert_eq!(
        touched["structuredContent"]["documentId"],
        document.as_str()
    );
    assert!(
        touched["structuredContent"]["studioUrl"].is_string(),
        "{touched}"
    );
    let replay = call("update", touch).await?;
    assert_eq!(
        replay["structuredContent"]["revision"], touched["structuredContent"]["revision"],
        "a retry returns the first publication: {replay}"
    );
    let read = call("read", json!({"path":format!("knowledge/{document}")})).await?;
    let current = &read["structuredContent"]["document"];
    assert_eq!(current["standing"], "reference", "{read}");
    assert_eq!(current["path"], "notes/claims/own.md");
    assert!(
        current["content"]
            .as_str()
            .unwrap()
            .contains("Last touched later."),
        "{read}"
    );
    let revision = read["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    // The new content stays reference text, and only its writer changes it.
    let proposed = call(
        "update",
        json!({"path":format!("knowledge/{document}?key=touch-2&revision={revision}"),"body":"---\ntype: note\ntitle: X\nsupabuild:\n  status: proposed\n---\nX\n"}),
    )
    .await?;
    assert_eq!(
        proposed["structuredContent"]["error"]["code"], "invalid_input",
        "{proposed}"
    );
    let theirs = as_member(
        &decider,
        "update",
        json!({"path":format!("knowledge/{document}?key=other-1&revision={revision}"),"body":note("Mine now.")}),
    )
    .await?;
    assert_eq!(
        theirs["structuredContent"]["error"]["code"], "forbidden",
        "{theirs}"
    );

    // Its writer may revise a proposal, which stays proposed; approvers decide it.
    let scope = call(
        "create",
        json!({"path":"knowledge/scopes/own.md?key=scope-1","body":"---\ntype: scope\ntitle: Own\nsupabuild:\n  status: proposed\n---\nOwn.\n"}),
    )
    .await?;
    let scope_id = scope["structuredContent"]["documentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let revision = scope["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let edited = call(
        "update",
        json!({"path":format!("knowledge/{scope_id}?key=scope-edit&revision={revision}"),"body":"---\ntype: scope\ntitle: Own\n---\nOwn.\n"}),
    )
    .await?;
    assert!(edited["structuredContent"]["error"].is_null(), "{edited}");
    let revision = edited["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let read = call("read", json!({"path":format!("knowledge/{scope_id}")})).await?;
    assert_eq!(
        read["structuredContent"]["document"]["standing"], "proposed",
        "{read}"
    );
    let retired = call(
        "update",
        json!({"path":format!("knowledge/{scope_id}/decision?key=scope-retire&revision={revision}"),"body":"retire"}),
    )
    .await?;
    assert_eq!(
        retired["structuredContent"]["error"]["code"], "forbidden",
        "{retired}"
    );

    // Someone else's note can't be retired without approve, nor one's own rejected.
    let other = as_member(
        &decider,
        "create",
        json!({"path":"knowledge/notes/other.md?key=other-note","body":note("Theirs.")}),
    )
    .await?;
    let other_id = other["structuredContent"]["documentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let revision = other["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = call(
        "update",
        json!({"path":format!("knowledge/{other_id}/decision?key=other-retire&revision={revision}"),"body":"retire"}),
    )
    .await?;
    assert_eq!(
        refused["structuredContent"]["error"]["code"], "forbidden",
        "{refused}"
    );
    let rejected = call(
        "update",
        json!({"path":format!("knowledge/{document}/decision?key=own-reject&revision={revision}"),"body":"reject"}),
    )
    .await?;
    assert_eq!(
        rejected["structuredContent"]["error"]["code"], "forbidden",
        "{rejected}"
    );

    // Release: the author retires their own note, recorded as a retire.
    let released = call(
        "update",
        json!({"path":format!("knowledge/{document}/decision?key=release-1&revision={revision}"),"body":"retire\n\nMerged."}),
    )
    .await?;
    assert_eq!(released["isError"], false, "{released}");
    assert_eq!(
        released["structuredContent"]["action"], "retire",
        "{released}"
    );
    assert_eq!(
        released["structuredContent"]["repaired"],
        "retired reference text"
    );
    let read = call("read", json!({"path":format!("knowledge/{document}")})).await?;
    assert_eq!(
        read["structuredContent"]["document"]["standing"], "historical",
        "{read}"
    );
    assert_eq!(
        read["structuredContent"]["receipts"][0]["action"], "retire",
        "{read}"
    );
    assert_eq!(read["structuredContent"]["receipts"][0]["actor"], "Editor");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops an isolated schema"]
async fn postgres_a_dictated_rule_is_accepted_without_chief() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_dictated_rule", dictated_rule_is_accepted).await
}

/// "Make it a team rule: every cutover step names its rollback before it runs. Accept it."
/// The bot publishes the rule itself and records her decision: no Chief turn, one document.
async fn dictated_rule_is_accepted(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for};
    let state = state_for(pool.clone()).await?;
    let lena = member(&state, "Lena").await?;
    let call = |name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), lena.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let path = "decision/cutover-rollback.md";
    let content = "---\ntype: decision\ntitle: Every cutover step names its rollback\nsupabuild:\n  status: proposed\n---\n# Every cutover step names its rollback\n\nEvery cutover step names its rollback before it runs.\n";
    // The whole request, as a connected bot makes it: publish, read, accept.
    let request = |turn: &'static str| {
        let call = &call;
        async move {
            let created = call(
                "create",
                json!({"path":format!("knowledge/{path}?key=rule-{turn}"),"body":content}),
            )
            .await?;
            if created["isError"] == true {
                return anyhow::Ok((created, Value::Null));
            }
            let document = created["structuredContent"]["documentId"].as_str().unwrap();
            let read = call("read", json!({"path":format!("knowledge/{document}")})).await?;
            let revision = read["structuredContent"]["revision"].as_str().unwrap();
            let decided = call(
                "update",
                json!({"path":format!("knowledge/{document}/decision?key=accept-{turn}&revision={revision}"),"body":"accept"}),
            )
            .await?;
            anyhow::Ok((created, decided))
        }
    };

    let (created, decided) = request("1").await?;
    assert_eq!(created["isError"], false, "{created}");
    assert_eq!(decided["isError"], false, "{decided}");
    let document = created["structuredContent"]["documentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let read = call("read", json!({"path":format!("knowledge/{document}")})).await?;
    let read = &read["structuredContent"];
    assert_eq!(read["document"]["standing"], "accepted", "{read}");
    let receipt = &read["receipts"][0];
    assert_eq!(receipt["action"], "accept", "{read}");
    assert_eq!(receipt["actor"], "Lena", "{read}");
    assert_eq!(receipt["channel"], "mcp-app", "{read}");

    // Asked again in a new turn: the published path is refused, so no second document.
    let (again, _) = request("2").await?;
    assert_eq!(again["isError"], true, "{again}");
    assert_eq!(
        again["structuredContent"]["error"]["code"], "conflict",
        "{again}"
    );
    let listed = call("read", json!({"path":"knowledge"})).await?;
    let documents = listed["structuredContent"]["documents"].as_array().unwrap();
    assert_eq!(
        documents.iter().filter(|d| d["path"] == path).count(),
        1,
        "{listed}"
    );

    let chief: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'grantId'=$1 AND data->>'operation' LIKE 'chief.%'",
    )
    .bind(lena.id.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(chief, 0, "no Chief turn or capture started");
    Ok(())
}

// Keep the provider in the parent; each admission case owns its process configuration.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; isolated schemas and identity provider"]
async fn postgres_admitted_teammates_use_real_day_one_handlers() -> anyhow::Result<()> {
    const CASE: &str = "STUDIO_TEST_DAY_ONE_ADMISSION";
    const TEST: &str = "system_mcp::tests::postgres_admitted_teammates_use_real_day_one_handlers";
    let Ok(case) = std::env::var(CASE) else {
        let users = Arc::new(tokio::sync::Mutex::new(vec![
            json!({"id":"member","email":"member@example.test","name":"Member"}),
            json!({"id":"admin","email":"admin@example.test","name":"Admin"}),
        ]));
        let provider = Router::new().fallback(move |request: Request| {
            let users = users.clone();
            async move {
                let path = request.uri().path().to_owned();
                let method = request.method().clone();
                let bytes = axum::body::to_bytes(request.into_body(), 16384).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let mut users = users.lock().await;
                let value = match (method.as_str(), path.as_str()) {
                    ("POST", "/v2/users/human") => {
                        let id = uuid::Uuid::new_v4().to_string();
                        users.push(json!({"id":id,"email":body["email"]["email"],"name":body["profile"]["givenName"]}));
                        json!({"userId":id,"emailCode":"fixture-email-code"})
                    }
                    // A search by email or user name (`find_by_email`, `resolve_login`) returns
                    // only that address's holder, shaped as the identity service returns it.
                    ("POST", "/v2/users") => {
                        fn searched(queries: &Value) -> Option<String> {
                            queries.as_array()?.iter().find_map(|query| {
                                query["emailQuery"]["emailAddress"].as_str()
                                    .or(query["userNameQuery"]["userName"].as_str())
                                    .map(str::to_owned)
                                    .or_else(|| searched(&query["orQuery"]["queries"]))
                            })
                        }
                        match searched(&body["queries"]) {
                            Some(login) => json!({"result": users.iter()
                                .filter(|user| user["email"].as_str().is_some_and(|email| email.eq_ignore_ascii_case(&login)))
                                .map(|user| json!({"userId":user["id"],"human":{"email":{"email":user["email"]}}}))
                                .collect::<Vec<_>>()}),
                            None => json!({"result":*users}),
                        }
                    }
                    ("POST", "/v2/sessions") => {
                        let checks = &body["checks"];
                        let user = users.iter().find(|user| user["id"] == checks["user"]["userId"]
                            || user["email"] == checks["user"]["loginName"]).expect("known fixture person");
                        assert_eq!(checks["password"]["password"], "fixture-current-password");
                        json!({"sessionId":user["id"],"sessionToken":"fixture-session-proof"})
                    }
                    ("GET", "/v2/settings/login") => json!({"settings":{"allowLocalAuthentication":true}}),
                    // The identity service's own answer when it has no mail: a private link.
                    ("GET", "/admin/v1/email") => return (StatusCode::NOT_FOUND, axum::Json(json!({
                        "code":5,"message":"SMTP configuration not found (QUERY-fwofw)",
                        "details":[{"id":"QUERY-fwofw","message":"SMTP configuration not found"}],
                    }))),
                    ("POST", "/management/v1/users/grants/_search") => {
                        let subject = &body["queries"][0]["userIdQuery"]["userId"];
                        let role = if subject == "admin" { "tenant_admin" } else { "tenant_member" };
                        json!({"result":[{"userId":subject,"projectId":"fixture-project",
                            "state":"USER_GRANT_STATE_ACTIVE","roleKeys":[role]}]})
                    }
                    _ if path.starts_with("/v2/sessions/") => {
                        let id = path.trim_start_matches("/v2/sessions/");
                        json!({"session":{"expirationDate":(chrono::Utc::now()+chrono::Duration::minutes(5)).to_rfc3339(),
                            "factors":{"user":{"id":id},"password":{"verifiedAt":chrono::Utc::now().to_rfc3339()}}}})
                    }
                    _ if path.ends_with("/authentication_methods") => json!({"authMethodTypes":["AUTHENTICATION_METHOD_TYPE_PASSWORD"]}),
                    _ if path.ends_with("/password_reset") => json!({"verificationCode":"fixture-reset-code"}),
                    _ if path.ends_with("/email/verify") || path.ends_with("/password") => json!({}),
                    _ if path.starts_with("/v2/users/") => {
                        let id = path.trim_start_matches("/v2/users/");
                        let user = users.iter().find(|user| user["id"] == id).expect("known fixture subject");
                        json!({"user":{"state":"USER_STATE_ACTIVE","details":{"resourceOwner":"fixture-org"},
                            "human":{"profile":{"displayName":user["name"]},"email":{"email":user["email"]}}}})
                    }
                    _ => return (StatusCode::NOT_FOUND, axum::Json(json!({"path":path}))),
                };
                (StatusCode::OK, axum::Json(value))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let provider = tokio::spawn(async move { axum::serve(listener, provider).await });
        let mut token = tempfile::NamedTempFile::new()?;
        std::io::Write::write_all(&mut token, b"disposable-provider-fixture-service-token")?;
        let mut setup = tempfile::NamedTempFile::new()?;
        std::io::Write::write_all(&mut setup, b"disposable-first-owner-setup-token")?;
        for case in ["self-host", "member", "admin"] {
            let mut child = tokio::process::Command::new(std::env::current_exe()?);
            child
                .args([
                    TEST,
                    "--exact",
                    "--ignored",
                    "--nocapture",
                    "--skip",
                    "eval",
                ])
                .env(CASE, case)
                .env("STUDIO_OIDC_ISSUER", &origin)
                .env("STUDIO_ZITADEL_API_URL", &origin)
                .env("STUDIO_ZITADEL_SERVICE_TOKEN_FILE", token.path())
                .env("STUDIO_IDENTITY_SETUP_TOKEN_FILE", setup.path())
                .env("STUDIO_OIDC_CLIENT_ID", "fixture-client")
                .env("STUDIO_ZITADEL_ORG_ID", "fixture-org")
                .env("STUDIO_ZITADEL_PROJECT_ID", "fixture-project")
                .env("STUDIO_IDENTITY_MODE", "hosted")
                .env_remove("STUDIO_IDENTITY_ROLE_SYNC")
                .env_remove("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT")
                .env_remove("STUDIO_ZITADEL_SERVICE_KEY_FILE")
                .env_remove("STUDIO_OIDC_CLIENT_SECRET_FILE")
                .env_remove("STUDIO_ZITADEL_UPSTREAM_IDP_ID")
                .env_remove("STUDIO_FEDERATION_DASHBOARD_ORIGIN");
            let output = child.output().await?;
            anyhow::ensure!(
                output.status.success(),
                "{case}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        provider.abort();
        return Ok(());
    };
    studio_db::test_util::isolated("admitted_day_one", |pool| async move {
        use base64::Engine;
        use events::tests::state_for;
        let state = state_for(pool.clone()).await?;
        let owner = admission_http(&state, "POST", "/auth/signup", None, json!({
            "email":"owner@example.test","password":"fixture-current-password",
            "loginToken":ADMISSION_BINDING,"setupToken":"disposable-first-owner-setup-token",
        })).await?;
        let (owner, owner_cookie) = admission_session(owner).await?;
        let org: uuid::Uuid = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1")
            .bind(owner).fetch_one(&pool).await?;
        let (actor, cookie) = if case == "self-host" {
            let invitation = admission_http(&state, "POST",
                &format!("/api/v1/identity/{org}/invitations"), Some(&owner_cookie),
                json!({"name":"Teammate","email":"teammate@example.test"})).await?;
            let status = invitation.status();
            let invitation = admission_json(invitation).await?;
            assert_eq!(status, StatusCode::OK, "{invitation}");
            let encoded = invitation["signInUrl"].as_str().unwrap().split_once("#invite=").unwrap().1;
            let payload: Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)?)?;
            let accepted = admission_http(&state, "POST", "/auth/recovery/finish", None, json!({
                "subject":payload["subject"],"code":payload["code"],"emailCode":payload["emailCode"],
                "password":"fixture-current-password","loginToken":ADMISSION_BINDING,
            })).await?;
            admission_session(accepted).await?
        } else {
            // SAFETY: this exact test case runs alone in its child process.
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var("STUDIO_BOOTSTRAP_ORGANIZATION_ID", org.to_string());
                std::env::set_var("STUDIO_IDENTITY_ROLE_SYNC", "true");
            }
            let signed_in = admission_http(&state, "POST", "/auth/password", None, json!({
                "loginName":format!("{case}@example.test"),"password":"fixture-current-password",
                "loginToken":ADMISSION_BINDING,
            })).await?;
            admission_session(signed_in).await?
        };
        let administrator = case == "admin";
        let roles: Vec<String> = sqlx::query_scalar("SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.org_id=$1 AND g.subject_id=$2 ORDER BY r.name")
            .bind(org).bind(actor).fetch_all(&pool).await?;
        assert_eq!(roles, if administrator { vec!["Admin"] }
            else { vec!["Contributor"] }, "{case}: roles must come from admission");
        let project = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Day one','day-one')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let grant = Grant { id: uuid::Uuid::new_v4(), actor_id: actor, org_id: org, project_id: project, client_id: "other".into() };
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Day one',$5,now()+interval '1 hour')")
            .bind(grant.id).bind(actor).bind(org).bind(project).bind(uuid::Uuid::new_v4().to_string()).execute(&pool).await?;
        let call = |name: &'static str, arguments: Value| {
            let (state, grant) = (state.clone(), grant.clone());
            async move {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                anyhow::Ok(call_as(state, grant, Some(guard), name, arguments).await?["result"].clone())
            }
        };
        let projects = call("read", json!({"path":"projects"})).await?;
        assert_eq!(projects["isError"], false, "{case}: {projects}");
        assert!(projects.to_string().contains("day-one"), "{projects}");
        // workspace/mod.rs:238 checks create on this project, not on the future thread.
        let thread = crate::workspace::create_thread_as(&state, actor, crate::workspace::CreateThread {
            org_id: org, project_id: Some(project), idea: "Day-one contribution".into(),
            operation_id: "day-one-thread".into(),
            attachment_ids: vec![],
        }).await?;
        let thread: uuid::Uuid = serde_json::from_value(thread["id"].clone())?;
        for (kind, slug) in [("decision", "day-one-decision"), ("scope", "day-one-scope")] {
            // knowledge_files/create.rs:42-59 checks edit and publishes the actual proposed file.
            let content = format!("---\ntype: {kind}\ntitle: Day one\nstatus: proposed\n---\n# Day one\n\nA teammate's proposal.\n");
            let saved = call("create", json!({"path":format!("knowledge/{kind}/{slug}.md?key={slug}"),"body":content})).await?;
            assert_eq!(saved["isError"], false, "{case}: {saved}");
            let document = saved["structuredContent"]["documentId"].as_str().unwrap();
            let read = call("read", json!({"path":format!("knowledge/{document}")})).await?;
            assert_eq!(read["structuredContent"]["document"]["standing"], "proposed", "{read}");
            let revision = read["structuredContent"]["revision"].as_str().unwrap();
            // An Admin and a Contributor both hold approve (authz/tiers.rs), so either accepts.
            let decided = call("update", json!({"path":format!("knowledge/{document}/decision?key=accept-{slug}&revision={revision}"),"body":"accept"})).await?;
            assert_eq!(decided["isError"], false, "{case}: {decided}");
            assert_eq!(decided["structuredContent"]["action"], "accept", "{case}: {decided}");
        }
        let overview = admission_http(&state, "GET", &format!("/api/v1/admin/organizations/{org}"), Some(&cookie), Value::Null).await?;
        assert_eq!(overview.status(), if administrator { StatusCode::OK } else { StatusCode::FORBIDDEN },
            "{case}: authz/admin_overview.rs:22 gates People, Groups and Roles");
        let access = admission_http(&state, "GET", &format!("/api/v1/admin/organizations/{org}/resources/{project}/access"), Some(&cookie), Value::Null).await?;
        assert_eq!(access.status(), if administrator { StatusCode::OK } else { StatusCode::FORBIDDEN },
            "{case}: Access settings on this project");
        // Reuse source/permissions_tests.rs:52-57,148-155's recorded repository fixture.
        // No forge runtime is needed to approve a persisted exact-head submission.
        let repository = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
            .bind(repository).bind(format!("source-{repository}")).bind(org).bind(owner)
            .bind(json!({"remote":"https://forge.example/fixture/permissions.git"})).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/permissions','main',true)")
            .bind(repository).bind(project).execute(&pool).await?;
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
            .bind(thread).bind(project)
            .bind(json!([{"provider":"our_git","repositoryId":repository,"fullName":"fixture/permissions","defaultBranch":"main","remote":"https://forge.example/fixture/permissions.git"}]))
            .execute(&pool).await?;
        let submission = uuid::Uuid::new_v4();
        let head = "c".repeat(40);
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(submission).bind(project).bind(thread).bind(repository)
            .bind("a".repeat(40)).bind(&head).bind("b".repeat(40)).bind(owner).execute(&pool).await?;
        let source = admission_http(&state, "POST",
            &format!("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/submissions/{submission}/approve"),
            Some(&cookie), json!({"headSha":head})).await?;
        // source/submissions.rs requires project and repository git_merge, which an Admin and a
        // Contributor both hold (authz/tiers.rs).
        assert_eq!(source.status(), StatusCode::OK, "{case}: git_merge approves the merge");
        let persisted: (String, Option<uuid::Uuid>) = sqlx::query_as(
            "SELECT state,approved_by FROM source_submissions WHERE id=$1",
        ).bind(submission).fetch_one(&pool).await?;
        assert_eq!(persisted, ("approved".into(), Some(actor)), "{case}");
        // Runtime-dependent work is checked at the exact handler resource/action, with no
        // model or sandbox harness: commands.rs:270-281 maps build/stop/retry to execute.
        state.authz.check(actor, org, thread, "execute").await?;
        // Private Chief's runtime needs installation execution. Reproduce only its ownership
        // setup (conversations.rs:498-503), then exercise its persisted comment authorization.
        let chief = uuid::Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
            .bind(chief).bind(org).bind(project).bind(actor).execute(&mut *tx).await?;
        state.authz.grant_owner_in_tx(&mut tx, org, chief, actor).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id,runtime_url,execution_tenant,execution_project) VALUES($1,$2,$3,$4,'day-one-chief','system-agent','http://127.0.0.1:9','fixture-tenant','fixture-project')")
            .bind(chief).bind(org).bind(project).bind(actor).execute(&mut *tx).await?;
        tx.commit().await?;
        crate::integrations::conversations::authorized(&state, actor, chief, "comment").await?;
        Ok(())
    }).await
}

const ADMISSION_BINDING: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn admission_json(response: Response) -> anyhow::Result<Value> {
    Ok(serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1 << 20).await?,
    )?)
}

async fn admission_session(response: Response) -> anyhow::Result<(uuid::Uuid, String)> {
    if response.status() != StatusCode::OK {
        let status = response.status();
        anyhow::bail!(
            "admission returned {status}: {}",
            admission_json(response).await?
        );
    }
    let cookie = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .find(|value| value.starts_with("studio-session-"))
        .expect("admitted browser session")
        .to_owned();
    let body = admission_json(response).await?;
    Ok((serde_json::from_value(body["userId"].clone())?, cookie))
}

async fn admission_http(
    state: &AppState,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Value,
) -> anyhow::Result<Response> {
    use sha2::{Digest, Sha256};
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::ORIGIN, state.config.origin())
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        let token = cookie.split_once('=').unwrap().1;
        let csrf: String =
            sqlx::query_scalar("SELECT csrf_token FROM browser_sessions WHERE session_hash=$1")
                .bind(hex::encode(Sha256::digest(token)))
                .fetch_one(&state.pool)
                .await?;
        request = request
            .header(header::COOKIE, cookie)
            .header("x-studio-csrf", csrf);
    } else {
        let origin_hash = hex::encode(Sha256::digest(state.config.origin()));
        request = request.header(
            header::COOKIE,
            format!("studio-login-{}={ADMISSION_BINDING}", &origin_hash[..12]),
        );
    }
    let router = crate::auth::identity::router()
        .merge(crate::auth::identity_admin::router())
        .merge(crate::authz::router())
        .merge(crate::source::router())
        .with_state(state.clone());
    Ok(router
        .oneshot(request.body(Body::from(serde_json::to_vec(&body)?))?)
        .await?)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_member_chooses_each_jobs_model_through_their_agent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_models", models_per_job).await
}

/// A member's agent reads Settings → Personal → Inference (Models tab), sets and clears their own Discovery model (a Delivery choice is refused), and is
/// refused the instance's defaults without the installation administrator role, a model the
/// provider does not take, and another member's provider.
async fn models_per_job(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for};
    // Each database case runs in its own process.
    unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "mcp-models-test") };
    let state = state_for(pool.clone()).await?;
    let mine = member(&state, "Ada").await?;
    let other = viewer(&state, &mine, "Grace").await?;
    let connect = |owner: uuid::Uuid| {
        let pool = pool.clone();
        async move {
            let id = uuid::Uuid::new_v4();
            let name = id.simple().to_string();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'mcp-models-test','openrouter','oauth','openrouter','personal',$2,$2,'Mine',$3,$4,'active',true)")
                .bind(id).bind(owner).bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&pool).await?;
            anyhow::Ok(id)
        }
    };
    let (connection, theirs) = (
        connect(mine.actor_id).await?,
        connect(other.actor_id).await?,
    );
    let call = |name: &'static str, path: String, body: Option<&str>| {
        let (state, grant) = (state.clone(), mine.clone());
        let mut arguments = json!({"path": path});
        if let Some(body) = body {
            arguments["body"] = json!(body);
        }
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"]["structuredContent"].clone())
        }
    };
    let set = |scope: &str, id: uuid::Uuid| {
        format!("models/defaults/discovery?scope={scope}&connection={id}")
    };
    // Delivery has no job of its own: it runs on the Discovery model.
    let delivery = call(
        "update",
        format!("models/defaults/delivery?scope=personal&connection={connection}"),
        Some("openai/test-model:free"),
    )
    .await?;
    assert_eq!(delivery["error"]["code"], "invalid_input", "{delivery}");
    assert!(
        delivery["error"]["message"]
            .as_str()
            .unwrap()
            .contains("runs on the Discovery model"),
        "{delivery}"
    );

    let saved = call(
        "update",
        set("personal", connection),
        Some("openai/test-model:free"),
    )
    .await?;
    assert_eq!(saved["saved"], true, "{saved}");
    let read = call("read", "models".into(), None).await?;
    assert_eq!(read["canManageInstance"], false, "{read}");
    assert_eq!(
        read["defaults"],
        json!([{"role":"discovery","scope":"personal","connectionId":connection,"modelId":"openai/test-model:free"}]),
        "{read}"
    );
    // The page names administrators across every organization the member is in, so they stay
    // with the person, as on the Models setting.
    assert!(read.get("administrators").is_none(), "{read}");

    let instance = call(
        "update",
        set("instance", connection),
        Some("openai/test-model:free"),
    )
    .await?;
    assert_eq!(instance["error"]["code"], "forbidden", "{instance}");
    let bad = call("update", set("personal", connection), Some("not a model")).await?;
    assert_eq!(bad["error"]["code"], "invalid_input", "{bad}");
    let foreign = call(
        "update",
        set("personal", theirs),
        Some("openai/test-model:free"),
    )
    .await?;
    assert_eq!(foreign["error"]["code"], "not_found", "{foreign}");

    let chief = call(
        "update",
        "models/defaults/chief/removal?scope=personal".into(),
        None,
    )
    .await?;
    assert!(
        chief["error"]["message"]
            .as_str()
            .unwrap()
            .contains("system, discovery or decisions"),
        "{chief}"
    );

    // An installation administrator changes the instance's defaults, with an instance provider.
    unsafe {
        std::env::set_var("STUDIO_OIDC_ISSUER", "https://identity.example.test");
        std::env::set_var("STUDIO_ZITADEL_API_URL", "https://identity.example.test");
        std::env::set_var("STUDIO_OIDC_CLIENT_ID", "studio");
        std::env::set_var("STUDIO_ZITADEL_ORG_ID", "installation");
    }
    let identity = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,'https://identity.example.test','ada')")
        .bind(identity).bind(mine.actor_id).execute(&pool).await?;
    sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)")
        .bind(identity)
        .execute(&pool)
        .await?;
    let shared = uuid::Uuid::new_v4();
    let name = shared.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'mcp-models-test','openrouter','oauth','openrouter','instance',NULL,$2,'Team',$3,$4,'active',true)")
        .bind(shared).bind(mine.actor_id).bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&pool).await?;
    let read = call("read", "models".into(), None).await?;
    assert_eq!(read["canManageInstance"], true, "{read}");
    let instance = call(
        "update",
        set("instance", shared),
        Some("openai/test-model:free"),
    )
    .await?;
    assert_eq!(instance["saved"], true, "{instance}");
    let cleared = call(
        "update",
        "models/defaults/discovery/removal?scope=instance".into(),
        None,
    )
    .await?;
    assert_eq!(cleared["cleared"], true, "{cleared}");

    let cleared = call(
        "update",
        "models/defaults/discovery/removal?scope=personal".into(),
        None,
    )
    .await?;
    assert_eq!(cleared["cleared"], true, "{cleared}");
    // Decisions: instance only, and the platform choice is the id `read models` names.
    let read = call("read", "models".into(), None).await?;
    let platform = read["decisions"]["platformConnectionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let personal = call(
        "update",
        format!("models/defaults/decisions?scope=personal&connection={platform}"),
        Some("jev-1.14.0"),
    )
    .await?;
    assert_eq!(personal["error"]["code"], "invalid_input", "{personal}");
    let chosen = call(
        "update",
        format!("models/defaults/decisions?scope=instance&connection={platform}"),
        Some("jev-1.14.0"),
    )
    .await?;
    assert_eq!(chosen["saved"], true, "{chosen}");
    let read = call("read", "models".into(), None).await?;
    assert_eq!(read["defaults"][0]["role"], "decisions", "{read}");
    assert_eq!(
        read["defaults"][0]["connectionId"],
        platform.as_str(),
        "{read}"
    );
    let cleared = call(
        "update",
        "models/defaults/decisions/removal?scope=instance".into(),
        None,
    )
    .await?;
    assert_eq!(cleared["cleared"], true, "{cleared}");
    let read = call("read", "models".into(), None).await?;
    assert_eq!(read["defaults"], json!([]), "{read}");
    Ok(())
}

/// Teammate messages count as delivered once they reach a client of the member.
mod message_delivery;

/// The instance's Web search settings as every caller and every connection state meets them
/// through the agent route: an installation administrator reads and changes them, Studio's own
/// grant follows the agent rules, and nothing a refusal is asked to change is left changed.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_agent_web_search_settings_follow_instance_authority() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_WEB_SEARCH_SETTINGS_TEST_CHILD";
    const TEST: &str =
        "system_mcp::tests::postgres_agent_web_search_settings_follow_instance_authority";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("RUST_MIN_STACK", "16777216")
            .env("STUDIO_OIDC_ISSUER", "https://identity.example.test")
            .env("STUDIO_ZITADEL_API_URL", "https://identity.example.test")
            .env("STUDIO_OIDC_CLIENT_ID", "studio")
            .env("STUDIO_ZITADEL_ORG_ID", "installation")
            .env("STUDIO_IDENTITY_ROLE_SYNC", "false")
            .status()?;
        anyhow::ensure!(
            status.success(),
            "Web search settings fixture failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_web_search_settings", web_search_authority).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_instance_source_settings_match_the_github_app_owner() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_SOURCE_SETTINGS_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "system_mcp::tests::postgres_instance_source_settings_match_the_github_app_owner",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_OIDC_ISSUER", "https://identity.example.test")
            .env("STUDIO_ZITADEL_API_URL", "https://identity.example.test")
            .env("STUDIO_OIDC_CLIENT_ID", "studio")
            .env("STUDIO_ZITADEL_ORG_ID", "installation")
            .env("STUDIO_IDENTITY_ROLE_SYNC", "false")
            .status()?;
        anyhow::ensure!(status.success(), "Instance Source fixture failed: {status}");
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_instance_source", instance_source_authority).await
}

async fn instance_source_authority(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use crate::github::{
        access::tests::{SandboxAccessStandIn, own},
        app::{GitHub, Source},
    };
    use crate::settings::tests::{browser_get, web_search_browser_session};
    use events::tests::{member, state_for};

    let state = state_for(pool.clone()).await?;
    let (_, api) = system_github_authority::fake::GitHub::serve().await?;
    let gateway = SandboxAccessStandIn::serve(&api).await?;
    crate::github::install_fixture(GitHub::new(
        Source::Access {
            access: gateway.access(),
            api: api.clone(),
            web: api,
        },
        state.config.origin(),
    ))?;
    let grant = member(&state, "Installation administrator").await?;
    let issuer = "https://identity.example.test";
    installation_administrator(&pool, &grant, issuer).await?;
    let identity =
        sqlx::query_scalar("SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2")
            .bind(grant.actor_id)
            .bind(issuer)
            .fetch_one(&pool)
            .await?;
    let (cookie, _) = web_search_browser_session(&pool, &state, grant.actor_id, identity).await?;
    let app = crate::router(state.clone());
    let admin = WebSearchAgent::new(&state, &grant);
    let outsider = WebSearchAgent::new(&state, &member(&state, "Project owner only").await?);
    let key = "settings/instance/source";
    assert_eq!(
        outsider.call("read", key, None).await?["error"]["code"],
        "not_found"
    );
    for query in ["github%20app", "source"] {
        let search = format!("settings/instance?q={query}");
        assert_eq!(
            outsider.call("search", &search, None).await?["items"],
            json!([])
        );
        let result = admin.call("search", &search, None).await?;
        assert_eq!(result["items"].as_array().map(Vec::len), Some(1));
        assert_eq!(result["items"][0]["key"], "source");
    }
    let mut external = own(4);
    external.own = None;
    for (saved, connections, available) in [
        (Some(own(2)), false, true),
        (Some(own(3)), true, true),
        (Some(external), true, false),
        (None, true, false),
    ] {
        gateway.hold(saved);
        if connections {
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,5,'fixture') ON CONFLICT DO NOTHING")
                .bind(grant.actor_id).execute(&pool).await?;
        }
        let (status, browser) = browser_get(&app, "/api/v1/admin/github/app", &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        assert_eq!(browser["available"], available, "{browser}");
        let entry = admin.call("read", key, None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        assert_eq!(
            entry["url"],
            crate::system_mcp::links::SettingsPage::InstanceSource.url(state.config.origin())
        );
        assert_eq!(entry["value"], browser);
        assert!(entry.get("changes").is_none(), "{entry}");
        let update = admin
            .call("update", &format!("{key}?expectedValue=old"), Some("new"))
            .await?;
        assert_eq!(update["error"]["code"], "not_found", "{update}");
        assert_eq!(
            admin.call("read", key, None).await?["value"],
            entry["value"]
        );
    }
    assert!(gateway.changes().is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_instance_build_network_and_secret_settings_show_their_pages() -> anyhow::Result<()>
{
    const CHILD: &str = "STUDIO_INSTANCE_INFRASTRUCTURE_SETTINGS_TEST_CHILD";
    const ISSUER: &str = "https://identity.example.test";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "system_mcp::tests::postgres_instance_build_network_and_secret_settings_show_their_pages", "--ignored", "--nocapture"])
            .env(CHILD, "1").env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_OIDC_ISSUER", ISSUER).env("STUDIO_ZITADEL_API_URL", ISSUER)
            .env("STUDIO_OIDC_CLIENT_ID", "studio").env("STUDIO_ZITADEL_ORG_ID", "installation")
            .env("STUDIO_IDENTITY_ROLE_SYNC", "false")
            .env("STUDIO_SANDBOX_ACCESS_TENANT", "infrastructure-fixture")
            .env("STUDIO_SECRETS_KEYS", "fixture:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=")
            .env_remove("STUDIO_SECRETS_KEYS_FILE")
            .status()?;
        anyhow::ensure!(
            status.success(),
            "Instance infrastructure settings fixture failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_instance_infrastructure", |pool| async move {
        use crate::settings::tests::{browser_get, web_search_browser_session};
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let admin_grant = member(&state, "Installation administrator").await?;
        installation_administrator(&pool, &admin_grant, ISSUER).await?;
        let identity = sqlx::query_scalar("SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2")
            .bind(admin_grant.actor_id).bind(ISSUER).fetch_one(&pool).await?;
        for (library, slot, label, config, connection_state) in [
            ("dagger", "dagger", "Fixture build Mac", json!({"concurrency": 2, "platforms": ["linux/arm64"], "sshHostAlias": "build-mac"}), "active"),
            ("tailcat", "tailcat", "Fixture tailnet", json!({}), "active"),
            ("tailcat", "tailcat", "Leaving tailnet", json!({}), "revoking"),
        ] {
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'infrastructure-fixture',$2,'connection',$3,'instance',$4,$5,$5,'',$6,$7)")
                .bind(uuid::Uuid::new_v4()).bind(library).bind(slot).bind(admin_grant.actor_id).bind(label).bind(config).bind(connection_state).execute(&pool).await?;
        }
        crate::variables::sealed::register(&pool);
        const SEALED: &str = "fixture sealed secret value";
        let reference = crate::variables::sealed::store(admin_grant.project_id, uuid::Uuid::new_v4(), SEALED).await?;
        let (cookie, _) = web_search_browser_session(&pool, &state, admin_grant.actor_id, identity).await?;
        let app = crate::router(state.clone());
        let admin = WebSearchAgent::new(&state, &admin_grant);
        let outsider = WebSearchAgent::new(&state, &member(&state, "Project owner only").await?);
        let mut page = std::collections::BTreeMap::new();
        for path in ["/api/v1/infrastructure/builds", "/api/v1/infrastructure/networks", "/api/v1/admin/secret-keys"] {
            let (status, read) = browser_get(&app, path, &cookie).await?;
            assert_eq!(status.as_u16(), 200, "{path}: {read}");
            page.insert(path, read);
        }
        assert_eq!(page["/api/v1/infrastructure/builds"]["connections"][0]["name"], "Fixture build Mac");
        assert_eq!(page["/api/v1/infrastructure/networks"]["connections"][0]["name"], "Fixture tailnet");
        assert_eq!(page["/api/v1/admin/secret-keys"]["currentKeyId"], "fixture");
        assert_eq!(page["/api/v1/admin/secret-keys"]["keys"][0]["secrets"], 1);
        assert_eq!(page["/api/v1/infrastructure/networks"]["connections"].as_array().map(Vec::len), Some(2));

        for (key, query, url) in [
            ("build-providers", "build%20providers", crate::system_mcp::links::SettingsPage::InstanceBuildProviders),
            ("networks", "tailnet", crate::system_mcp::links::SettingsPage::InstanceNetworks),
            ("secrets", "encryption%20keys", crate::system_mcp::links::SettingsPage::InstanceSecrets),
        ] {
            let found = admin.call("search", &format!("settings/instance?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], key, "{query}: {found}");
            assert!(found["items"][0].get("value").is_none(), "{found}");
            assert_eq!(outsider.call("search", &format!("settings/instance?q={query}"), None).await?["items"], json!([]), "{key}");
            assert_eq!(outsider.call("read", &format!("settings/instance/{key}"), None).await?["error"]["code"], "not_found", "{key}");
            let entry = admin.call("read", &format!("settings/instance/{key}"), None).await?;
            assert_eq!(entry["state"], "readable", "{entry}");
            assert_eq!(entry["url"], url.url(state.config.origin()));
            let changes = match key {
                "build-providers" => json!(["build-providers/capacity", "build-providers/disconnect"]),
                "networks" => json!(["networks/disconnect"]),
                _ => Value::Null,
            };
            assert_eq!(entry.get("changes").cloned().unwrap_or(Value::Null), changes, "{entry}");
            match key {
                "build-providers" => {
                    let mut shown = page["/api/v1/infrastructure/builds"].clone();
                    let network = &page["/api/v1/infrastructure/networks"]["connections"][0];
                    assert_eq!(network["name"], "Fixture tailnet");
                    shown["networks"] = json!({"connections": [{"id": network["id"], "name": "Fixture tailnet"}]});
                    assert_eq!(entry["value"], shown);
                }
                "networks" => assert_eq!(entry["value"], page["/api/v1/infrastructure/networks"]),
                _ => {
                    assert_eq!(entry["value"], page["/api/v1/admin/secret-keys"]);
                    let answer = entry.to_string();
                    assert!(!answer.contains("AAECAwQF") && !answer.contains(&reference) && !answer.contains(SEALED), "{entry}");
                }
            }
        }

        // Settings and Disconnect act on a connection the page shows beside them, at the
        // revision the person saw.
        let connection = |label: &'static str| {
            let pool = pool.clone();
            async move { anyhow::Ok(sqlx::query_as::<_, (uuid::Uuid, String, i64, Value)>("SELECT id,state,revision,public_config FROM provider_connections WHERE label=$1").bind(label).fetch_one(&pool).await?) }
        };
        let (tailnet, ..) = connection("Fixture tailnet").await?;
        sqlx::query("UPDATE provider_connections SET public_config=public_config||jsonb_build_object('network',$1::text,'daggerPort',8080) WHERE label='Fixture build Mac'")
            .bind(tailnet.to_string()).execute(&pool).await?;
        let (mac, _, revision, _) = connection("Fixture build Mac").await?;
        let capacity = |revision: i64| json!({"connection": mac, "revision": revision, "concurrency": 4, "platforms": ["linux/amd64", "linux/arm64"]});
        let refused = outsider.call("update", "settings/instance/build-providers/capacity", Some(&capacity(revision).to_string())).await?;
        assert!(refused["error"]["code"] == "forbidden" || refused["error"]["code"] == "not_found", "{refused}");
        let stale = admin.call("update", "settings/instance/build-providers/capacity", Some(&capacity(revision + 1).to_string())).await?;
        assert_eq!(stale["error"]["code"], "conflict", "{stale}");
        for form in [json!({"connection": mac, "revision": revision, "concurrency": 4}), {let mut form = capacity(revision); form["sshHostAlias"] = json!("elsewhere"); form}] {
            let refused = admin.call("update", "settings/instance/build-providers/capacity", Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{form}: {refused}");
        }
        assert_eq!(connection("Fixture build Mac").await?.2, revision, "nothing changed");
        let saved = admin.call("update", "settings/instance/build-providers/capacity", Some(&capacity(revision).to_string())).await?;
        assert_eq!(saved["changed"], true, "{saved}");
        let (_, _, revision, config) = connection("Fixture build Mac").await?;
        assert_eq!(config, json!({"concurrency": 4, "platforms": ["linux/amd64", "linux/arm64"], "sshHostAlias": "build-mac", "network": tailnet.to_string(), "daggerPort": 8080}));

        let (leaving, _, leaving_revision, _) = connection("Leaving tailnet").await?;
        let refused = admin.call("update", "settings/instance/networks/disconnect", Some(&json!({"connection": leaving, "revision": leaving_revision}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "a disconnect already under way: {refused}");
        let (_, _, tailnet_revision, _) = connection("Fixture tailnet").await?;
        let refused = admin.call("update", "settings/instance/build-providers/disconnect", Some(&json!({"connection": tailnet, "revision": tailnet_revision}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        assert!(refused["error"]["message"].as_str().unwrap().starts_with("The page doesn't show that item now"), "the Build providers page refuses its network picker's id itself: {refused}");
        let stale = admin.call("update", "settings/instance/networks/disconnect", Some(&json!({"connection": tailnet, "revision": tailnet_revision + 1}).to_string())).await?;
        assert_eq!(stale["error"]["code"], "conflict", "{stale}");
        assert_eq!(connection("Fixture tailnet").await?.1, "active");
        let gone = admin.call("update", "settings/instance/networks/disconnect", Some(&json!({"connection": tailnet, "revision": tailnet_revision}).to_string())).await?;
        assert_eq!(gone["changed"], true, "{gone}");
        assert_eq!(connection("Fixture tailnet").await?.1, "revoked");
        let gone = admin.call("update", "settings/instance/build-providers/disconnect", Some(&json!({"connection": mac, "revision": revision}).to_string())).await?;
        assert_eq!(gone["changed"], true, "{gone}");
        assert_eq!(connection("Fixture build Mac").await?.1, "revoked");
        assert!(!gone["answer"]["connections"].to_string().contains(&mac.to_string()), "the page no longer lists it: {gone}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_inference_settings_show_each_scope_of_the_inference_pages() -> anyhow::Result<()>
{
    const CHILD: &str = "STUDIO_INFERENCE_SETTINGS_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "system_mcp::tests::postgres_inference_settings_show_each_scope_of_the_inference_pages", "--ignored", "--nocapture"])
            .env(CHILD, "1").env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_SANDBOX_ACCESS_TENANT", "inference-fixture")
            .env("STUDIO_SECRETS_KEYS", "fixture:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=")
            .env_remove("STUDIO_SECRETS_KEYS_FILE")
            .status()?;
        anyhow::ensure!(
            status.success(),
            "Inference settings fixture failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_inference_settings", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        const KEY: &str = "sk-fixture-inference-provider-key";
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("inference-browser-fixture".into());
        crate::variables::sealed::register(&pool);
        crate::provider_models::catalog::set_for_test(json!([{"id": "particle-ai/particle-1", "context_length": 1_048_576,
            "reasoning": {"supported_efforts": ["high", "medium", "low"], "default_effort": "medium"}}])).await;
        let owner = member(&state, "Inference owner").await?;
        let elsewhere = member(&state, "Other organization owner").await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true) ON CONFLICT DO NOTHING")
            .bind(elsewhere.org_id).bind(owner.actor_id).execute(&pool).await?;
        let other_person = viewer(&state, &owner, "Inference viewer").await?;
        let mut ids = std::collections::BTreeMap::new();
        for (scope, label, person, org) in [
            ("instance", "Instance Codex", None, None),
            ("personal", "Personal Codex", Some(owner.actor_id), None),
            ("personal", "Viewer personal Codex", Some(other_person.actor_id), None),
            ("organization", "Own organization Codex", None, Some(owner.org_id)),
            ("organization", "Other organization Codex", None, Some(elsewhere.org_id)),
        ] {
            let id = uuid::Uuid::new_v4();
            let name = id.simple().to_string();
            let reference = crate::variables::sealed::store(id, uuid::Uuid::new_v4(), KEY).await?;
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,org_id,created_by,label,provider_name,profile_name,state,selected,secret_reference) VALUES($1,'inference-fixture','codex','oauth','codex',$2,$3,$4,$5,$6,$7,$8,'active',true,$9)")
                .bind(id).bind(scope).bind(person).bind(org).bind(owner.actor_id).bind(label)
                .bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).bind(&reference).execute(&pool).await?;
            ids.insert(label, (id, reference));
        }
        for (scope, person, role, connection, model) in [
            ("instance", None, "decisions", "Instance Codex", "instance-decisions-model"),
            ("personal", Some(owner.actor_id), "system", "Personal Codex", "personal-review-model"),
            ("personal", Some(other_person.actor_id), "system", "Viewer personal Codex", "viewer-review-model"),
        ] {
            sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES('inference-fixture',$1,$2,$3,$4,$5,$6)")
                .bind(scope).bind(person).bind(role).bind(ids[connection].0).bind(model).bind(owner.actor_id).execute(&pool).await?;
        }
        for (scope, person, effort) in [("instance", None, "high"), ("personal", Some(owner.actor_id), "low")] {
            sqlx::query("INSERT INTO provider_model_reasoning(tenant_id,scope,owner_user_id,role,effort,updated_by) VALUES('inference-fixture',$1,$2,'discovery',$3,$4)")
                .bind(scope).bind(person).bind(effort).bind(owner.actor_id).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO member_coding_subscriptions(user_id,codex_saved_at) VALUES($1,now())")
            .bind(owner.actor_id).execute(&pool).await?;
        const IMPORTED: &str = "SELECT count(*) FROM provider_connections WHERE legacy_kind IS NOT NULL";

        let connection = WebSearchAgent::new(&state, &owner);
        let viewer_agent = WebSearchAgent::new(&state, &other_person);
        for scope in ["instance", "personal"] {
            for (query, key) in [("model%20providers", "inference/connections"), ("default%20model", "inference/models")] {
                for agent in [&connection, &viewer_agent] {
                    let found = agent.call("search", &format!("settings/{scope}?q={query}"), None).await?;
                    assert_eq!(found["items"][0]["key"], key, "{scope} {query}: {found}");
                    let tab = if key.ends_with("models") { "models" } else { "connections" };
                    assert!(found["items"][0]["url"].as_str().unwrap().ends_with(&format!("-inference?tab={tab}")), "{found}");
                }
            }
        }
        assert_eq!(sqlx::query_scalar::<_, i64>(IMPORTED).fetch_one(&pool).await?, 0, "search ran the providers read");
        let first = connection.call("read", "settings/personal/inference/connections", None).await?;
        assert_eq!(first["state"], "readable", "{first}");
        assert_eq!(sqlx::query_scalar::<_, i64>(IMPORTED).fetch_one(&pool).await?, 1, "an explicit read runs the page's import");

        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let app = crate::router(state.clone());
        let mut page = std::collections::BTreeMap::new();
        for path in ["/api/v1/providers", "/api/v1/provider-library", "/api/v1/models/settings"] {
            let (status, read) = browser_get(&app, path, &cookie).await?;
            assert_eq!(status.as_u16(), 200, "{path}: {read}");
            page.insert(path, read);
        }
        let listed = |scope: &str| -> Vec<Value> {
            page["/api/v1/providers"]["connections"].as_array().unwrap().iter().filter(|connection| connection["scope"] == scope).cloned().collect()
        };
        assert_eq!(listed("organization").len(), 2, "{}", page["/api/v1/providers"]);
        let settings = &page["/api/v1/models/settings"];
        assert!(settings["administrators"].to_string().contains("Other organization owner"), "{settings}");
        assert!(settings.get("codingAgent").is_some() && settings.get("decisions").is_some(), "{settings}");
        for scope in ["instance", "personal"] {
            let url = if scope == "instance" { crate::system_mcp::links::SettingsPage::InstanceInference } else { crate::system_mcp::links::SettingsPage::PersonalInference };
            let connections = connection.call("read", &format!("settings/{scope}/inference/connections"), None).await?;
            assert_eq!(connections["state"], "readable", "{connections}");
            assert_eq!(connections["url"], format!("{}?tab=connections", url.url(state.config.origin())));
            let managed: Vec<Value> = listed(scope).into_iter().filter(|connection| connection["canManage"] == true).collect();
            let mut changes = Vec::new();
            if managed.iter().any(|connection| connection["state"] == "active" && connection["selected"] == false) {
                changes.push(format!("inference/connections/use"));
            }
            if !managed.is_empty() {
                changes.push(format!("inference/connections/disconnect"));
            }
            assert_eq!(connections.get("changes").cloned().unwrap_or(Value::Null), if changes.is_empty() { Value::Null } else { json!(changes) }, "{connections}");
            assert_eq!(connections["value"]["connections"], json!(listed(scope)), "{connections}");
            assert_eq!(connections["value"]["canManageInstance"], page["/api/v1/providers"]["canManageInstance"]);
            assert_eq!(connections["value"]["library"]["providers"], page["/api/v1/provider-library"]["providers"]);
            let models = connection.call("read", &format!("settings/{scope}/inference/models"), None).await?;
            assert_eq!(models["state"], "readable", "{models}");
            assert_eq!(models["url"], format!("{}?tab=models", url.url(state.config.origin())));
            let value = &models["value"];
            assert!(value.get("administrators").is_none(), "{models}");
            if scope == "instance" {
                for list in ["connections", "defaults", "reasoning"] {
                    let items = value[list].as_array().unwrap();
                    assert!(items.iter().all(|item| item["scope"] == "instance"), "{list}: {models}");
                }
                assert_eq!(value["defaults"].as_array().map(Vec::len), Some(1), "{models}");
                assert_eq!(value["defaults"][0]["modelId"], "instance-decisions-model");
                assert_eq!(value["reasoning"], json!([{"scope": "instance", "role": "discovery", "effort": "high"}]));
                assert!(value.get("codingAgent").is_none() && value["reasoningOptions"].get("personal").is_none(), "{models}");
                assert_eq!(value["decisions"], settings["decisions"]);
            } else {
                let defaults: Vec<Value> = settings["defaults"].as_array().unwrap().iter().filter(|default| default["role"] != "decisions").cloned().collect();
                assert_eq!(value["defaults"], json!(defaults));
                assert_eq!(value["reasoning"], json!([{"scope": "personal", "role": "discovery", "effort": "low"}]));
                assert_eq!(value["codingAgent"], settings["codingAgent"]);
                assert!(value.get("decisions").is_none() && value["reasoningOptions"].get("instance").is_none(), "{models}");
                assert!(!models.to_string().contains("instance-decisions-model"), "{models}");
                assert!(models.to_string().contains("personal-review-model"), "{models}");
            }
            for answer in [&connections, &models] {
                let text = answer.to_string();
                assert!(!text.contains("organization Codex") && !text.contains("Other organization owner"), "{text}");
                assert!(!text.contains("Viewer personal Codex") && !text.contains("viewer-review-model"), "{text}");
                assert!(!text.contains(KEY) && ids.values().all(|(_, reference)| !text.contains(reference.as_str())), "{text}");
            }
        }

        // The Models tabs change only their own scope's choices, with every field the form
        // marks required, and the instance tab only for an installation administrator.
        let instance_models = connection.call("read", "settings/instance/inference/models", None).await?;
        assert!(instance_models.get("changes").is_none(), "not an installation administrator: {instance_models}");
        let models_key = "settings/personal/inference/models";
        let personal_models = connection.call("read", models_key, None).await?;
        assert_eq!(personal_models["changes"], json!(["inference/models/default", "inference/models/coding-agent"]), "Codex advertises no reasoning levels: {personal_models}");
        assert!(personal_models["forms"]["inference/models/default"].get("scope").is_none(), "{personal_models}");
        let defaults = "SELECT scope, model_id FROM provider_model_defaults WHERE role='system' ORDER BY scope, owner_user_id NULLS FIRST";
        let before = sqlx::query_as::<_, (String, String)>(defaults).fetch_all(&pool).await?;
        let refused = connection.call("update", "settings/instance/inference/models/default", Some(&json!({"role": "decisions", "connectionId": null, "modelId": null}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        let personal_codex = ids["Personal Codex"].0;
        for form in [json!({"role": "system"}), json!({"role": "system", "connectionId": personal_codex, "modelId": "gpt-5-codex", "scope": "instance"}), json!({})] {
            let refused = connection.call("update", &format!("{models_key}/default"), Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{form}: {refused}");
        }
        assert_eq!(sqlx::query_as::<_, (String, String)>(defaults).fetch_all(&pool).await?, before, "a refused form changed nothing");
        let saved = connection.call("update", &format!("{models_key}/default"), Some(&json!({"role": "system", "connectionId": personal_codex, "modelId": "gpt-5-codex"}).to_string())).await?;
        assert_eq!(saved["changed"], true, "{saved}");
        assert!(saved["answer"]["defaults"].as_array().unwrap().iter().any(|default| default["scope"] == "personal" && default["modelId"] == "gpt-5-codex"), "{saved}");
        let owned = sqlx::query_scalar::<_, String>("SELECT model_id FROM provider_model_defaults WHERE role='system' AND scope='personal' AND owner_user_id=$1").bind(owner.actor_id).fetch_one(&pool).await?;
        assert_eq!(owned, "gpt-5-codex");
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT model_id FROM provider_model_defaults WHERE role='decisions' AND scope='instance'").fetch_one(&pool).await?, "instance-decisions-model");
        let openrouter = uuid::Uuid::new_v4();
        let name = openrouter.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'inference-fixture','openrouter','api-key','openrouter','personal',$2,$2,'Personal OpenRouter',$3,$4,'active',true)")
            .bind(openrouter).bind(owner.actor_id).bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&pool).await?;
        let discovery = connection.call("update", &format!("{models_key}/default"), Some(&json!({"role": "discovery", "connectionId": openrouter, "modelId": "particle-ai/particle-1"}).to_string())).await?;
        assert_eq!(discovery["changed"], true, "{discovery}");
        let reread = connection.call("read", models_key, None).await?;
        assert!(reread["changes"].as_array().unwrap().contains(&json!("inference/models/reasoning")), "the model advertises levels: {reread}");
        let refused = connection.call("update", &format!("{models_key}/reasoning"), Some("{}")).await?;
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        let set = connection.call("update", &format!("{models_key}/reasoning"), Some(&json!({"effort": "high"}).to_string())).await?;
        assert_eq!(set["changed"], true, "{set}");
        assert_eq!(set["answer"]["reasoning"], json!([{"scope": "personal", "role": "discovery", "effort": "high"}]), "{set}");
        let cleared = connection.call("update", &format!("{models_key}/reasoning"), Some(&json!({"effort": null}).to_string())).await?;
        assert_eq!(cleared["changed"], true, "{cleared}");
        let efforts = sqlx::query_scalar::<_, String>("SELECT scope FROM provider_model_reasoning ORDER BY scope").fetch_all(&pool).await?;
        assert_eq!(efforts, ["instance"], "the personal level is cleared and the instance's stays");
        let refused = connection.call("update", &format!("{models_key}/coding-agent"), Some("{}")).await?;
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        let chosen = connection.call("update", &format!("{models_key}/coding-agent"), Some(&json!({"codingAgent": "codex"}).to_string())).await?;
        assert_eq!(chosen["changed"], true, "{chosen}");
        assert_eq!(chosen["answer"]["codingAgent"], "codex", "{chosen}");
        // The picker lists Automatic and the coding agents the person connected, so only Codex here.
        let models = connection.call("read", models_key, None).await?;
        assert_eq!(models["value"]["connectedCodingAgents"], json!(["codex"]), "{models}");
        let refused = connection.call("update", &format!("{models_key}/coding-agent"), Some(&json!({"codingAgent": "cursor"}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        assert_eq!(connection.call("read", models_key, None).await?["value"]["codingAgent"], "codex");
        // A saved choice whose subscription was disconnected stays in the picker, so it saves again.
        sqlx::query("UPDATE users SET preferred_coding_agent='claude' WHERE id=$1").bind(owner.actor_id).execute(&pool).await?;
        let kept = connection.call("update", &format!("{models_key}/coding-agent"), Some(&json!({"codingAgent": "claude"}).to_string())).await?;
        assert_eq!(kept["answer"]["codingAgent"], "claude", "{kept}");
        let automatic = connection.call("update", &format!("{models_key}/coding-agent"), Some(&json!({"codingAgent": null}).to_string())).await?;
        assert_eq!(automatic["changed"], true, "{automatic}");

        // Use provider and Disconnect act on a connection the page shows beside them, at the
        // revision the person saw.
        let spare = uuid::Uuid::new_v4();
        let name = spare.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'inference-fixture','codex','oauth','codex','personal',$2,$2,'Spare personal Codex',$3,$4,'active',false)")
            .bind(spare).bind(owner.actor_id).bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&pool).await?;
        let pool_ref = &pool;
        let row = |id: uuid::Uuid| async move {
            anyhow::Ok(sqlx::query_as::<_, (String, bool, i64)>("SELECT state,selected,revision FROM provider_connections WHERE id=$1").bind(id).fetch_one(pool_ref).await?)
        };
        let key = "settings/personal/inference/connections";
        let entry = connection.call("read", key, None).await?;
        assert!(entry["changes"].as_array().is_some_and(|changes| changes.contains(&json!("inference/connections/use"))), "{entry}");
        assert!(entry["forms"]["inference/connections/use"]["revision"].is_string(), "{entry}");
        let (_, _, revision) = row(spare).await?;
        let theirs = ids["Viewer personal Codex"].0;
        for form in [json!({"connection": theirs, "revision": 0}), json!({"connection": ids["Personal Codex"].0, "revision": 0})] {
            let refused = connection.call("update", &format!("{key}/use"), Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "not shown beside Use provider: {form}: {refused}");
        }
        for form in [json!({"connection": spare, "revision": revision, "action": "revoke"}), json!({"revision": revision})] {
            let refused = connection.call("update", &format!("{key}/use"), Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{form}: {refused}");
        }
        // Without installation administrator the instance page offers neither change, and
        // it never reaches a personal connection.
        for (connection_id, revision) in [(ids["Instance Codex"].0, 0), (spare, revision)] {
            for change in ["use", "disconnect"] {
                let form = json!({"connection": connection_id, "revision": revision}).to_string();
                let refused = connection.call("update", &format!("settings/instance/inference/connections/{change}"), Some(&form)).await?;
                assert_eq!(refused["error"]["code"], "conflict", "instance {change}: {refused}");
            }
        }
        assert_eq!(row(ids["Instance Codex"].0).await?.0, "active");
        let stale = connection.call("update", &format!("{key}/use"), Some(&json!({"connection": spare, "revision": revision + 1}).to_string())).await?;
        assert_eq!(stale["error"]["code"], "conflict", "the route checks the revision: {stale}");
        assert_eq!(row(spare).await?, ("active".to_owned(), false, revision));
        let used = connection.call("update", &format!("{key}/use"), Some(&json!({"connection": spare, "revision": revision}).to_string())).await?;
        assert_eq!(used["changed"], true, "{used}");
        assert!(row(spare).await?.1 && !row(ids["Personal Codex"].0).await?.1, "the spare is now the one in use");
        let refused = viewer_agent.call("update", "settings/personal/inference/connections/disconnect", Some(&json!({"connection": spare, "revision": row(spare).await?.2}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "another person's connection isn't on their page: {refused}");
        let (_, _, revision) = row(spare).await?;
        // With no sandbox service here, the route starts the disconnect and says it can't
        // finish it yet; the page then shows it pending, with Retry disconnect.
        let pending = connection.call("update", &format!("{key}/disconnect"), Some(&json!({"connection": spare, "revision": revision}).to_string())).await?;
        assert_eq!(pending["error"]["code"], "unavailable", "{pending}");
        assert_eq!(row(spare).await?.0, "revoking");
        let entry = connection.call("read", key, None).await?;
        assert!(entry["value"]["connections"].as_array().unwrap().iter().any(|connection| connection["id"] == json!(spare) && connection["state"] == "revoking"), "{entry}");
        assert!(!entry.to_string().contains(KEY) && !pending.to_string().contains(KEY), "{entry}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_instance_updates_settings_run_the_update_page_routes() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_INSTANCE_UPDATES_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let fixture = tempfile::tempdir()?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "system_mcp::tests::postgres_instance_updates_settings_run_the_update_page_routes",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, fixture.path())
            .env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_OIDC_ISSUER", "https://identity.example.test")
            .env("STUDIO_ZITADEL_API_URL", "https://identity.example.test")
            .env("STUDIO_OIDC_CLIENT_ID", "studio")
            .env("STUDIO_ZITADEL_ORG_ID", "installation")
            .env("STUDIO_IDENTITY_ROLE_SYNC", "false")
            .env("STUDIO_SYSTEM_UPDATE_STATE", fixture.path())
            .env_remove("SYSTEM_UPDATE_CONFIGMAP")
            .status()?;
        anyhow::ensure!(
            status.success(),
            "Instance Updates fixture failed: {status}"
        );
        return Ok(());
    }
    let path =
        std::path::PathBuf::from(std::env::var_os(CHILD).unwrap()).join("data/system-update");
    std::fs::create_dir_all(&path)?;
    let fixture = json!({
        "request_id": null, "phase": "checked", "error": "Internal fixture diagnostics",
        "installed": {"release_id": "installed-1"},
        "available": {"release_id": "available-2", "catalog_sha256": "ab".repeat(32), "no_change": false},
        "schedule": {"enabled": true, "minute_utc": 195}, "services": [], "updated_at": 1,
        "track": "early-release", "installed_track": "general-release",
    });
    std::fs::write(path.join("status.json"), fixture.to_string())?;
    studio_db::test_util::isolated("mcp_instance_updates", |pool| async move {
        use crate::settings::tests::{browser_get, web_search_browser_session};
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let admin_grant = member(&state, "Installation administrator").await?;
        let issuer = "https://identity.example.test";
        installation_administrator(&pool, &admin_grant, issuer).await?;
        let identity = sqlx::query_scalar("SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2")
            .bind(admin_grant.actor_id).bind(issuer).fetch_one(&pool).await?;
        let (cookie, _) = web_search_browser_session(&pool, &state, admin_grant.actor_id, identity).await?;
        let app = crate::router(state.clone());
        let admin = WebSearchAgent::new(&state, &admin_grant);
        let outsider = WebSearchAgent::new(&state, &member(&state, "Project owner only").await?);
        let key = "settings/instance/updates";
        let (status, browser) = browser_get(&app, "/api/v1/system/updates", &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        assert_eq!(outsider.call("search", "settings/instance?q=updates", None).await?["items"], json!([]));
        assert_eq!(outsider.call("read", key, None).await?["error"]["code"], "not_found");
        assert_eq!(outsider.call("update", "settings/instance/updates/check", None).await?["error"]["code"], "forbidden");
        assert_eq!(outsider.call("update", "settings/instance/updates/install", Some(&json!({"release_id": "available-2", "catalog_sha256": "ab".repeat(32)}).to_string())).await?["error"]["code"], "forbidden");
        assert!(!path.join("request.json").exists());
        for query in ["updates", "release%20track", "update%20policy", "installed%20release", "available%20release", "update%20status", "version", "upgrade", "releases"] {
            let result = admin.call("search", &format!("settings/instance?q={query}"), None).await?;
            assert_eq!(result["items"][0]["key"], "updates", "{query}: {result}");
            assert!(result["items"][0].get("value").is_none());
        }
        let entry = admin.call("read", key, None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        let mut shown = browser.clone();
        shown["status"].as_object_mut().unwrap().remove("error");
        assert_eq!(entry["value"], shown);
        assert!(!entry.to_string().contains("Internal fixture diagnostics"));
        assert_eq!(entry["url"], crate::system_mcp::links::SettingsPage::InstanceUpdates.url(state.config.origin()));
        assert_eq!(entry["changes"], json!(["updates/check", "updates/install", "updates/track", "updates/automatic", "updates/schedule"]));
        let release = json!({"release_id": "available-2", "catalog_sha256": "ab".repeat(32)});
        assert_eq!(entry["forms"]["updates/install"], release, "{entry}");
        let confirmed = release.to_string();
        let refused = admin.call("update", "settings/instance/updates/policy", None).await?;
        assert_eq!(refused["error"]["code"], "not_found", "{refused}");
        let valued = admin.call("update", "settings/instance/updates/check", Some("install")).await?;
        assert_eq!(valued["error"]["code"], "invalid_input", "{valued}");
        assert!(!path.join("request.json").exists());
        let checked = admin.call("update", "settings/instance/updates/check", None).await?;
        assert_eq!(checked["changed"], true, "{checked}");
        let request: Value = serde_json::from_str(&std::fs::read_to_string(path.join("request.json"))?)?;
        assert_eq!(request["action"], json!({"action": "check"}));
        assert_eq!(checked["answer"]["pending"], request["id"], "the answer is the page as it now reads: {checked}");
        // The receipt names the request the updater accepted; the check itself hasn't run yet.
        assert_eq!(checked["receipt"], json!({"requestId": request["id"]}), "{checked}");
        assert_eq!(checked["answer"]["status"]["phase"], "checked", "accepted, not completed: {checked}");
        let again = admin.call("update", "settings/instance/updates/check", None).await?;
        assert_eq!(again["error"]["code"], "conflict", "{again}");
        let audits: Vec<(bool,)> = sqlx::query_as("SELECT (data->>'succeeded')::bool FROM audit_events WHERE action='agent.operation' AND actor_id=$1 AND data->>'setting'='updates/check' ORDER BY created_at")
            .bind(admin_grant.actor_id).fetch_all(&pool).await?;
        assert_eq!(audits, [(false,), (true,), (false,)]);
        let busy = admin.call("read", key, None).await?;
        assert_eq!(busy["value"]["pending"], request["id"]);
        assert!(busy.get("changes").is_none(), "{busy}");
        // While a request waits, install is not offered and sends nothing.
        let held = std::fs::read_to_string(path.join("request.json"))?;
        let waiting = admin.call("update", "settings/instance/updates/install", Some(&confirmed)).await?;
        assert_eq!(waiting["error"]["code"], "conflict", "{waiting}");
        assert_eq!(std::fs::read_to_string(path.join("request.json"))?, held);

        // The updater took the check: install sends the release the page shows, exactly as its button does.
        std::fs::remove_file(path.join("request.json"))?;
        let unconfirmed = admin.call("update", "settings/instance/updates/install", None).await?;
        assert_eq!(unconfirmed["error"]["code"], "invalid_input", "{unconfirmed}");
        // The person confirmed a release the page no longer shows: nothing is sent.
        let stale = json!({"release_id": "available-1", "catalog_sha256": "ab".repeat(32)}).to_string();
        let moved = admin.call("update", "settings/instance/updates/install", Some(&stale)).await?;
        assert_eq!(moved["error"]["code"], "conflict", "{moved}");
        assert!(!path.join("request.json").exists());
        // A newer release is checked after the person confirmed the one they read: still nothing.
        let read_status = std::fs::read_to_string(path.join("status.json"))?;
        let mut newer: Value = serde_json::from_str(&read_status)?;
        newer["available"] = json!({"release_id": "available-3", "catalog_sha256": "cd".repeat(32), "no_change": false});
        std::fs::write(path.join("status.json"), newer.to_string())?;
        let overtaken = admin.call("update", "settings/instance/updates/install", Some(&confirmed)).await?;
        assert_eq!(overtaken["error"]["code"], "conflict", "{overtaken}");
        assert!(!path.join("request.json").exists());
        std::fs::write(path.join("status.json"), read_status)?;
        let installing = admin.call("update", "settings/instance/updates/install", Some(&confirmed)).await?;
        assert_eq!(installing["changed"], true, "{installing}");
        let request: Value = serde_json::from_str(&std::fs::read_to_string(path.join("request.json"))?)?;
        assert_eq!(request["action"], json!({"action": "install", "release_id": "available-2", "catalog_sha256": "ab".repeat(32)}));
        assert_eq!(installing["receipt"], json!({"requestId": request["id"]}), "{installing}");
        let pending = std::fs::read_to_string(path.join("request.json"))?;
        for (change, body) in [("install", Some(confirmed.as_str())), ("check", None)] {
            let again = admin.call("update", &format!("settings/instance/updates/{change}"), body).await?;
            assert_eq!(again["error"]["code"], "conflict", "{change}: {again}");
        }
        assert_eq!(std::fs::read_to_string(path.join("request.json"))?, pending);
        let installs: Vec<(bool,)> = sqlx::query_as("SELECT (data->>'succeeded')::bool FROM audit_events WHERE action='agent.operation' AND actor_id=$1 AND data->>'setting'='updates/install' ORDER BY created_at")
            .bind(admin_grant.actor_id).fetch_all(&pool).await?;
        assert_eq!(installs, [(false,), (false,), (false,), (false,), (true,), (false,)]);

        // Up to date, or waiting on recovery, the page shows no install button.
        std::fs::remove_file(path.join("request.json"))?;
        for (phase, no_change) in [("checked", true), ("recovery_required", false)] {
            let mut status: Value = serde_json::from_str(&std::fs::read_to_string(path.join("status.json"))?)?;
            status["phase"] = json!(phase);
            status["available"]["no_change"] = json!(no_change);
            std::fs::write(path.join("status.json"), status.to_string())?;
            let shown = admin.call("read", key, None).await?;
            assert!(!shown["changes"].to_string().contains("install"), "{phase}: {shown}");
            let refused = admin.call("update", "settings/instance/updates/install", Some(&confirmed)).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{phase}: {refused}");
            assert!(!path.join("request.json").exists(), "{phase}");
        }

        // The release track and the update policy send what the page's controls send.
        let mut status: Value = serde_json::from_str(&std::fs::read_to_string(path.join("status.json"))?)?;
        status["phase"] = json!("checked");
        std::fs::write(path.join("status.json"), status.to_string())?;
        for (change, body, why) in [
            ("track", r#"{"track":"nightly"}"#, "the route's own check"),
            ("track", "{}", "no track"),
            ("schedule", r#"{"schedule":{"enabled":true,"minute_utc":1440}}"#, "the route's own check"),
            ("schedule", r#"{"schedule":{"enabled":true,"minute_utc":60},"action":"install"}"#, "a field the form doesn't name"),
            ("automatic", "{}", "a button takes no value"),
        ] {
            let refused = admin.call("update", &format!("settings/instance/updates/{change}"), Some(body)).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{change} {why}: {refused}");
            assert!(!path.join("request.json").exists(), "{change} {why}");
        }
        for (change, body, sent) in [
            ("track", Some(r#"{"track":"developer-preview"}"#), json!({"action": "track", "track": "developer-preview"})),
            ("schedule", Some(r#"{"schedule":{"enabled":false,"minute_utc":195}}"#), json!({"action": "schedule", "schedule": {"enabled": false, "minute_utc": 195}})),
            ("automatic", None, json!({"action": "automatic"})),
        ] {
            let changed = admin.call("update", &format!("settings/instance/updates/{change}"), body).await?;
            assert_eq!(changed["changed"], true, "{change}: {changed}");
            let request: Value = serde_json::from_str(&std::fs::read_to_string(path.join("request.json"))?)?;
            assert_eq!(request["action"], sent, "{change}");
            std::fs::remove_file(path.join("request.json"))?;
        }
        // With automatic updates on, the page offers no Use automatic updates.
        status["automatic_updates"] = json!(true);
        std::fs::write(path.join("status.json"), status.to_string())?;
        let automatic = admin.call("read", key, None).await?;
        assert!(!automatic["changes"].to_string().contains("updates/automatic"), "{automatic}");
        let refused = admin.call("update", "settings/instance/updates/automatic", None).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        status["automatic_updates"] = json!(false);
        status["phase"] = json!("recovery_required");
        std::fs::write(path.join("status.json"), status.to_string())?;
        // While recovery is required the page still offers the track and the policy, as its
        // controls do; only checking and installing wait.
        let recovering = admin.call("read", key, None).await?;
        assert_eq!(recovering["changes"], json!(["updates/track", "updates/automatic", "updates/schedule"]), "{recovering}");
        let refused = admin.call("update", "settings/instance/updates/check", None).await?;
        assert_eq!(refused["error"]["code"], "conflict", "check while recovery is required: {refused}");
        assert!(!path.join("request.json").exists(), "a button the page hides sends nothing");
        let automatic = admin.call("update", "settings/instance/updates/automatic", None).await?;
        assert_eq!(automatic["changed"], true, "{automatic}");
        let request: Value = serde_json::from_str(&std::fs::read_to_string(path.join("request.json"))?)?;
        assert_eq!(request["action"], json!({"action": "automatic"}));
        std::fs::remove_file(path.join("request.json"))?;
        assert_eq!(outsider.call("update", "settings/instance/updates/track", Some(r#"{"track":"early-release"}"#)).await?["error"]["code"], "forbidden");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_personal_agents_settings_show_only_visible_connection_fields()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_personal_agents", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("personal-agents-fixture".into());
        let caller = member(&state, "Connection owner").await?;
        let other = member(&state, "Other owner").await?;
        let client = WebSearchAgent::new(&state, &caller);
        let fixture = [("Visible sibling", "other", caller.org_id, caller.project_id, false),
            ("Revoked sibling", "other", caller.org_id, caller.project_id, true),
            ("Studio held", "studio-web", caller.org_id, caller.project_id, false),
            ("Different organization", "other", other.org_id, other.project_id, false)];
        for (label, client_id, org, project, revoked) in fixture {
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at,last_used_at,revoked_at) VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '1 hour',now(),CASE WHEN $8 THEN now() END)")
                .bind(uuid::Uuid::new_v4()).bind(caller.actor_id).bind(org).bind(project).bind(client_id).bind(label)
                .bind(format!("fictional token hash for {label}")).bind(revoked).execute(&pool).await?;
        }
        sqlx::query("UPDATE agent_connections SET label='Other member' WHERE id=$1").bind(other.id).execute(&pool).await?;
        let reach = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Extra project','extra','tenant-extra','project-extra')")
            .bind(reach).bind(caller.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(reach).bind(caller.org_id).bind(caller.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(caller.id).bind(caller.org_id).bind(reach).execute(&pool).await?;
        let sibling_only = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Sibling only project','sibling-only','tenant-sibling','project-sibling')")
            .bind(sibling_only).bind(caller.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(sibling_only).bind(caller.org_id).bind(caller.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) SELECT id, org_id, $1 FROM agent_connections WHERE actor_id=$2 AND label='Visible sibling'")
            .bind(sibling_only).bind(caller.actor_id).execute(&pool).await?;
        let cookie = smoke_browser_session(&state, caller.actor_id).await?;
        let (status, browser) = browser_get(&crate::router(state.clone()), "/api/v1/agent-connections", &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        let key = "settings/personal/agents/connections";
        let search = client.call("search", "settings/personal?q=agents", None).await?;
        assert_eq!(search["items"][0]["key"], "agents/connections");
        assert!(!search.to_string().contains("Sibling only project"));
        let entry = client.call("read", key, None).await?;
        assert!(!entry.to_string().contains("Sibling only project"));
        assert!(browser.to_string().contains("Sibling only project"));
        assert_eq!(entry["state"], "readable", "{entry}");
        assert_eq!(entry["url"], format!("{}/#settings/agents", state.config.origin().trim_end_matches('/')));
        let rows = entry["value"]["connections"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{entry}");
        let browser_rows = browser["connections"].as_array().unwrap();
        assert!(browser_rows.iter().any(|r| r["label"] == "Revoked sibling") && browser_rows.iter().any(|r| r["label"] == "Different organization"), "{browser}");
        for row in rows {
            let mut shown = browser_rows.iter().find(|r| r["label"] == row["label"]).unwrap().clone();
            let covered = |project: &Value| ["Events", "Extra project"].contains(&project["name"].as_str().unwrap_or_default());
            shown["alsoProjects"].as_array_mut().unwrap().retain(covered);
            assert_eq!(*row, shown);
        }
        assert!(rows.iter().any(|r| r["label"] == "Visible sibling"));
        let removal = client.call("update", &format!("{key}/removal?expectedValue=1"), None).await?;
        assert_eq!(removal["error"]["code"], "not_found");

        // Rename, a notification level, Revoke and Remove beside a webhook, as the page offers
        // them, only on a connection covering every project. Only Revoke refuses the connection
        // in use.
        let sibling = sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM agent_connections WHERE label='Visible sibling'").fetch_one(&pool).await?;
        let elsewhere = sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM agent_connections WHERE label='Different organization'").fetch_one(&pool).await?;
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin) VALUES($1,$2,'message.updated','{}','https://receiver.example/hook','whsec_fixture','studio')")
            .bind("sub_00000000000000000000000000000a11").bind(sibling).execute(&pool).await?;
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin) VALUES($1,$2,'message.updated','{}','https://receiver.example/hook','whsec_fixture','studio')")
            .bind("sub_00000000000000000000000000000a12").bind(caller.id).execute(&pool).await?;
        let narrow = client.call("read", key, None).await?;
        assert!(narrow.get("changes").is_none(), "{narrow}");
        assert!(narrow["value"]["slackDirectMessages"].is_object() && narrow["value"]["slackDirectMessages"].get("projectName").is_none(), "{narrow}");
        let refused = client.call("update", &format!("{key}/revoke"), Some(&json!({"connection": sibling}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "forbidden", "{refused}");
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(caller.id).bind(caller.org_id).bind(sibling_only).execute(&pool).await?;
        let entry = client.call("read", key, None).await?;
        assert_eq!(entry["changes"], json!(["agents/connections/rename", "agents/connections/notifications", "agents/connections/revoke", "agents/connections/webhook-remove"]), "{entry}");
        assert_eq!(entry["value"]["updates"]["destinations"][0]["host"], "receiver.example", "{entry}");
        assert!(!entry.to_string().contains("receiver.example/hook") && !entry.to_string().contains("whsec_fixture"), "{entry}");
        let change = |name: &'static str, form: Value| {
            let client = &client;
            async move { client.call("update", &format!("{key}/{name}"), Some(&form.to_string())).await }
        };
        let live = |id: uuid::Uuid| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, bool>("SELECT revoked_at IS NULL FROM agent_connections WHERE id=$1").bind(id).fetch_one(&pool).await?) } };
        for (name, form, code) in [
            ("revoke", json!({"connection": caller.id}), "invalid_input"),
            ("revoke", json!({"connection": elsewhere}), "conflict"),
            ("rename", json!({"connection": elsewhere, "label": "Moved"}), "conflict"),
            ("rename", json!({"connection": sibling}), "invalid_input"),
            ("notifications", json!({"target": sibling, "profile": "loud"}), "invalid_input"),
        ] {
            let refused = change(name, form.clone()).await?;
            assert_eq!(refused["error"]["code"], code, "{name} {form}: {refused}");
        }
        assert!(live(caller.id).await? && live(elsewhere).await?);
        let renamed = change("rename", json!({"connection": sibling, "label": "Renamed sibling"})).await?;
        assert_eq!(renamed["changed"], true, "{renamed}");
        assert!(renamed["answer"].to_string().contains("Renamed sibling"), "{renamed}");
        // A name changes nobody's reach, so the connection in use may rename itself.
        let in_use = change("rename", json!({"connection": caller.id, "label": "Renamed in use"})).await?;
        assert_eq!(in_use["changed"], true, "{in_use}");
        assert_eq!(change("notifications", json!({"target": caller.id, "profile": "balanced"})).await?["changed"], true);
        assert_eq!(change("webhook-remove", json!({"connection": caller.id})).await?["changed"], true);
        assert_eq!(change("notifications", json!({"target": sibling, "profile": "none"})).await?["changed"], true);
        let profile = sqlx::query_scalar::<_, String>("SELECT profile FROM member_notification_profiles WHERE target=$1").bind(sibling.to_string()).fetch_one(&pool).await?;
        assert_eq!(profile, "none");
        assert_eq!(change("webhook-remove", json!({"connection": sibling})).await?["changed"], true);
        let hooks = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio'").bind(sibling).fetch_one(&pool).await?;
        assert_eq!(hooks, 0);
        assert_eq!(change("revoke", json!({"connection": sibling})).await?["changed"], true);
        assert!(!live(sibling).await?);
        let after = client.call("read", key, None).await?;
        assert_eq!(after["value"]["connections"].as_array().map(Vec::len), Some(1), "{after}");

        // A standalone webhook has its own notification level on the page.
        let standalone = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at,last_used_at) VALUES($1,$2,$3,$4,'webhook','Standalone receiver','fixture hash standalone',now()+interval '1 hour',now())")
            .bind(standalone).bind(caller.actor_id).bind(caller.org_id).bind(caller.project_id).execute(&pool).await?;
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin) VALUES($1,$2,'message.updated','{}','https://standalone.example/hook','whsec_fixture','studio')")
            .bind("sub_00000000000000000000000000000a13").bind(standalone).execute(&pool).await?;
        let entry = client.call("read", key, None).await?;
        assert!(entry["value"]["updates"]["destinations"].to_string().contains("Standalone receiver"), "{entry}");
        assert_eq!(change("notifications", json!({"target": standalone, "profile": "none"})).await?["changed"], true);
        let profile = sqlx::query_scalar::<_, String>("SELECT profile FROM member_notification_profiles WHERE target=$1").bind(standalone.to_string()).fetch_one(&pool).await?;
        assert_eq!(profile, "none");

        // Search finds Agents by what the page holds, Security by its methods, and with no
        // words lists every Personal page.
        for query in ["notifications", "webhooks", "slack", "mcp"] {
            let found = client.call("search", &format!("settings/personal?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], "agents/connections", "{query}: {found}");
        }
        let security_url = crate::system_mcp::links::SettingsPage::PersonalSecurity.url(state.config.origin());
        let found = client.call("search", "settings/personal?q=passkeys", None).await?;
        assert_eq!((&found["items"][0]["key"], &found["items"][0]["state"], &found["items"][0]["url"]), (&json!("security"), &json!("needs_person"), &json!(security_url)), "{found}");
        let security = client.call("read", "settings/personal/security", None).await?;
        assert_eq!((&security["state"], &security["url"]), (&json!("needs_person"), &json!(security_url)), "{security}");
        assert!(security.get("changes").is_none() && security.get("value").is_none(), "{security}");
        let every = client.call("search", "settings/personal", None).await?;
        let keys: Vec<_> = every["items"].as_array().unwrap_or_else(|| panic!("{every}")).iter().map(|item| item["key"].clone()).collect();
        for page in ["agents/connections", "security", "inference/models", "inference/connections", "source"] {
            assert!(keys.contains(&json!(page)), "{page}: {every}");
        }
        assert!(every["items"].as_array().unwrap().iter().all(|item| item.get("value").is_none() || item["key"].as_str().is_some_and(|key| key.starts_with("profile/"))), "{every}");
        // The coding agent is on the personal Models tab and the Decisions choice on the instance one.
        for (scope, query) in [("personal", "coding%20agent"), ("instance", "decisions%20model")] {
            let found = client.call("search", &format!("settings/{scope}?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], "inference/models", "{scope} {query}: {found}");
        }
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_delivery_dependencies_settings_run_the_dependencies_page_routes()
-> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_DEPENDENCIES_SETTINGS_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let runtime = json!([{"platform":"linux/amd64","base_image":format!("sha256:{}", "a".repeat(64)),"implementation":"b".repeat(64)}]);
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "system_mcp::tests::postgres_delivery_dependencies_settings_run_the_dependencies_page_routes", "--ignored", "--nocapture"])
            .env(CHILD, "1").env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_DEPENDENCY_PREPARATION_URL", "http://127.0.0.1:9")
            .env("STUDIO_DEPENDENCY_PREPARATION_TOKEN", "local-fixture-placeholder-not-a-credential")
            .env("STUDIO_DEPENDENCY_RUNTIMES_JSON", runtime.to_string()).status()?;
        anyhow::ensure!(
            status.success(),
            "Dependencies settings fixture failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_delivery_dependencies", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("dependency-browser-fixture".into());
        let owner = member(&state, "Dependencies owner").await?;
        let client = WebSearchAgent::new(&state, &owner);
        let outsider = WebSearchAgent::new(&state, &member(&state, "Other project").await?);
        for (workspace, status) in [(".", json!({"result":{"outcome":{"status":"succeeded"}}})), ("server", json!({"build":{"state":"failed"},"logTail":"fixture diagnostics"}))] {
            sqlx::query("INSERT INTO project_dependency_preparations(project_id,repository_id,platform,workspace,ecosystem,fingerprint,source_commit,request,build_id,status) VALUES($1,'repo-fixture','linux/amd64',$2,'rust','fingerprint','commit',$3,'fixture-build',$4)")
                .bind(owner.project_id).bind(workspace).bind(json!({"source":{"provider":"github","remote":"https://example.test/team/cache.git"}}))
                .bind(status).execute(&pool).await?;
        }
        for (repository, status) in [("fallback-failed", json!({"result":{"outcome":{"status":"failed"}}})), ("fallback-unsupported", json!({"result":{"outcome":{"status":"unsupported"}}}))] {
            sqlx::query("INSERT INTO project_dependency_preparations(project_id,repository_id,platform,workspace,ecosystem,fingerprint,source_commit,request,build_id,status) VALUES($1,$2,'linux/amd64','.','rust','fingerprint','commit','{}','fixture-build',$3)")
                .bind(owner.project_id).bind(repository).bind(status).execute(&pool).await?;
        }
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let app = crate::router(state.clone());
        let path = format!("/api/v1/organizations/{}/projects/{}/dependency-preparations", owner.org_id, owner.project_id);
        let (status, browser) = browser_get(&app, &path, &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        assert_eq!(browser["available"], true);
        assert_eq!(browser["preparations"].as_array().map(Vec::len), Some(4));
        let key = "settings/project/delivery/dependencies";
        for query in ["dependencies", "cache", "caches", "preparation", "preparations", "packages", "rebuild%20caches", "cache%20status"] {
            let result = client.call("search", &format!("settings/project?q={query}"), None).await?;
            assert_eq!(result["items"][0]["key"], "delivery/dependencies", "{query}: {result}");
        }
        let entry = client.call("read", key, None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        let mut shown = browser.clone();
        for record in shown["preparations"].as_array_mut().unwrap() {
            record["status"].as_object_mut().unwrap().remove("logTail");
        }
        assert_eq!(entry["value"], shown);
        assert!(browser.to_string().contains("fixture diagnostics"));
        assert!(!entry.to_string().contains("fixture diagnostics"));
        assert_eq!(entry["changes"], json!(["delivery/dependencies/retry"]));
        let plain = WebSearchAgent::new(&state, &viewer(&state, &owner, "Dependencies viewer").await?);
        let viewed = plain.call("read", key, None).await?;
        assert_eq!(viewed["value"]["permissions"]["retry"], false, "{viewed}");
        assert!(viewed.get("changes").is_none(), "{viewed}");
        let elsewhere = outsider.call("read", key, None).await?;
        assert!(!elsewhere.to_string().contains("team/cache"), "{elsewhere}");
        let sibling = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Sibling project','sibling')")
            .bind(sibling).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(sibling).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO project_dependency_preparations(project_id,repository_id,platform,workspace,ecosystem,fingerprint,source_commit,request,build_id,status) VALUES($1,'sibling-repo','linux/amd64','.','rust','fingerprint','commit','{}','fixture-build',$2)")
            .bind(sibling).bind(json!({"result":{"outcome":{"status":"failed"}}})).execute(&pool).await?;
        let aimed = client.call("update", "projects/sibling/settings/project/delivery/dependencies/retry", None).await?;
        assert_eq!(aimed["error"]["code"], "not_found", "{aimed}");
        let retried = client.call("update", "settings/project/delivery/dependencies/retry", None).await?;
        assert_eq!(retried["changed"], true, "{retried}");
        let requested = |project: uuid::Uuid| sqlx::query_scalar::<_, bool>("SELECT bool_or(retry_requested) FROM project_dependency_preparations WHERE project_id=$1").bind(project);
        assert!(requested(owner.project_id).fetch_one(&pool).await?);
        assert!(!requested(sibling).fetch_one(&pool).await?);
        sqlx::query("UPDATE project_dependency_preparations SET status='{\"result\":{\"outcome\":{\"status\":\"succeeded\"}}}' WHERE project_id=$1")
            .bind(owner.project_id).execute(&pool).await?;
        assert!(client.call("read", key, None).await?.get("changes").is_none());
        sqlx::query("UPDATE project_dependency_preparations SET status='{\"result\":{\"outcome\":{\"status\":\"failed\"}}}' WHERE project_id=$1")
            .bind(owner.project_id).execute(&pool).await?;
        unsafe { std::env::set_var("STUDIO_DEPENDENCY_RUNTIMES_JSON", "[]") };
        let (_, unavailable) = browser_get(&app, &path, &cookie).await?;
        assert_eq!(unavailable["available"], false, "{unavailable}");
        assert!(unavailable["preparations"].as_array().is_some_and(|all| !all.is_empty()));
        let hidden = client.call("read", key, None).await?;
        assert_eq!(hidden["value"]["preparations"], json!([]), "{hidden}");
        assert!(hidden.get("changes").is_none(), "{hidden}");
        let reader = viewer(&state, &owner, "Source denied").await?;
        let role = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Dependency source denial',ARRAY['git_read'])")
            .bind(role).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'deny')")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).bind(owner.project_id).bind(reader.actor_id).bind(role).execute(&pool).await?;
        sqlx::query("UPDATE project_dependency_preparations SET request=jsonb_set(request,'{source}','{\"provider\":\"our_git\"}') WHERE project_id=$1")
            .bind(owner.project_id).execute(&pool).await?;
        state.authz.check(reader.actor_id, owner.org_id, owner.project_id, "read").await?;
        let reader_client = WebSearchAgent::new(&state, &reader);
        let reader_cookie = smoke_browser_session(&state, reader.actor_id).await?;
        assert_eq!(browser_get(&app, &path, &reader_cookie).await?.0.as_u16(), 403);
        assert_eq!(reader_client.call("search", "settings/project?q=dependencies", None).await?["items"], json!([]));
        assert_eq!(reader_client.call("read", key, None).await?["error"]["code"], "not_found");
        let retry = reader_client.call("update", "settings/project/delivery/dependencies/retry", None).await?;
        assert_eq!(retry["error"]["code"], "forbidden", "{retry}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_project_knowledge_settings() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_project_knowledge_settings", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("knowledge-browser-fixture".into());
        let owner = member(&state, "Knowledge owner").await?;
        let connection = WebSearchAgent::new(&state, &owner);
        let project = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Second project','second')")
            .bind(project).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO knowledge_maintenance_projects(project_id,granted_by,enabled,comparisons) VALUES($1,$2,true,7)")
            .bind(project).bind(owner.actor_id).execute(&pool).await?;
        let key = "settings/project/knowledge";
        let prefixed = format!("projects/second/{key}");
        let search = "projects/second/settings/project?q=manual%20review";
        let endpoint = format!("/api/v1/projects/{project}/knowledge/maintenance?permissionOnly=true");
        let app = crate::router(state.clone());
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let (status, browser) = browser_get(&app, &endpoint, &cookie).await?;
        assert_eq!(status.as_u16(), 200);
        assert_eq!(browser["enabled"], true);
        assert_eq!(browser["canChange"], true);
        assert_eq!(browser["comparisons"], 7);
        let home = connection.call("read", key, None).await?;
        assert_eq!((&home["value"]["enabled"], &home["value"]["comparisons"]), (&json!(false), &json!(3)), "{home}");
        assert_eq!(connection.call("read", &prefixed, None).await?["error"]["code"], "not_found");
        assert_eq!(connection.call("search", search, None).await?["error"]["code"], "not_found");

        let reader = viewer(&state, &owner, "Knowledge reader").await?;
        for grant in [&owner, &reader] {
            sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
                .bind(grant.id).bind(owner.org_id).bind(project).execute(&pool).await?;
        }
        let entry = connection.call("read", &prefixed, None).await?;
        assert_eq!(entry["project"]["slug"], "second");
        assert_eq!(entry["state"], "readable");
        assert_eq!(entry["url"], format!("{}/#settings/projects/{project}/knowledge", state.config.origin().trim_end_matches('/')));
        assert_eq!(entry["value"], json!({"enabled": true, "comparisons": 7, "canChange": true, "activeRun": null, "cooldownUntil": null, "lastReview": null}));
        assert_eq!(entry["changes"], json!(["knowledge/dreaming", "knowledge/comparisons", "knowledge/run"]), "{entry}");
        assert_eq!(entry["forms"]["knowledge/run"], json!({"lastReview": null}), "{entry}");
        assert!(browser.get("modelCalls").is_some(), "{browser}");
        assert_eq!(connection.call("search", search, None).await?["items"][0]["key"], "knowledge");
        let update = connection.call("update", &format!("{prefixed}?expectedValue=true"), Some("false")).await?;
        assert_eq!(update["error"]["code"], "not_found", "{update}");
        let enabled: bool = sqlx::query_scalar("SELECT enabled FROM knowledge_maintenance_projects WHERE project_id=$1")
            .bind(project).fetch_one(&pool).await?;
        assert!(enabled);

        // Each change runs the page's own save; the browser then reads what it saved.
        let stored = || async { anyhow::Ok(browser_get(&app, &endpoint, &cookie).await?.1) };
        let budget = connection.call("update", &format!("{prefixed}/comparisons"), Some(r#"{"enabled":true,"comparisons":9}"#)).await?;
        assert_eq!(budget["changed"], true, "{budget}");
        assert_eq!(stored().await?["comparisons"], 9);
        // The budget change leaves the switch as the page shows it.
        let switched = connection.call("update", &format!("{prefixed}/comparisons"), Some(r#"{"enabled":false,"comparisons":8}"#)).await?;
        assert_eq!(switched["error"]["code"], "conflict", "{switched}");
        let read = stored().await?;
        assert_eq!((&read["enabled"], &read["comparisons"]), (&json!(true), &json!(9)), "{read}");
        let refused = connection.call("update", &format!("{prefixed}/comparisons"), Some(r#"{"enabled":true,"comparisons":13}"#)).await?;
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        // The switch keeps the stored budget, as the page's switch does.
        let off = connection.call("update", &format!("{prefixed}/dreaming"), Some(r#"{"enabled":false,"comparisons":2}"#)).await?;
        assert_eq!(off["changed"], true, "{off}");
        let read = stored().await?;
        assert_eq!((&read["enabled"], &read["comparisons"]), (&json!(false), &json!(9)), "{read}");
        assert_eq!(connection.call("read", &prefixed, None).await?["changes"], json!(["knowledge/dreaming"]));
        // A stale budget save after dreaming is turned off is refused, and dreaming stays off:
        // the page shows no budget while dreaming is off.
        let stale = connection.call("update", &format!("{prefixed}/comparisons"), Some(r#"{"enabled":true,"comparisons":9}"#)).await?;
        assert_eq!(stale["error"]["code"], "conflict", "{stale}");
        let read = stored().await?;
        assert_eq!((&read["enabled"], &read["comparisons"]), (&json!(false), &json!(9)), "{read}");
        let refused = connection.call("update", &format!("{prefixed}/dreaming"), Some(r#"{"enabled":true}"#)).await?;
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        let refused = connection.call("update", &format!("{prefixed}/run"), Some(r#"{"lastReview":null}"#)).await?;
        assert_eq!(refused["error"]["code"], "conflict", "dreaming is off: {refused}");
        connection.call("update", &format!("{prefixed}/dreaming"), Some(r#"{"enabled":true,"comparisons":9}"#)).await?;
        let started = connection.call("update", &format!("{prefixed}/run"), Some(r#"{"lastReview":null}"#)).await?;
        assert_eq!((&started["changed"], &started["answer"]["activeRun"]["trigger"]), (&json!(true), &json!("manual")), "{started}");
        // Each answer is the page as it reads, never the route's fuller answer.
        let run: uuid::Uuid = sqlx::query_scalar("SELECT id FROM knowledge_maintenance_runs WHERE project_id=$1").bind(project).fetch_one(&pool).await?;
        sqlx::query("UPDATE knowledge_maintenance_runs SET error='fixture-only diagnostics' WHERE id=$1").bind(run).execute(&pool).await?;
        let again = connection.call("update", &format!("{prefixed}/run"), Some(r#"{"lastReview":null}"#)).await?;
        let budget = connection.call("update", &format!("{prefixed}/comparisons"), Some(r#"{"enabled":true,"comparisons":9}"#)).await?;
        for answer in [&started, &again, &budget, &off] {
            let text = answer.to_string();
            for hidden in ["fixture-only diagnostics", "modelCalls", "repairs", "nextReview", &run.to_string()] {
                assert!(!text.contains(hidden), "{hidden}: {answer}");
            }
        }
        let queued = connection.call("read", &prefixed, None).await?;
        assert_eq!(queued["value"]["activeRun"]["trigger"], "manual", "{queued}");
        assert_eq!(queued["changes"], json!(["knowledge/dreaming", "knowledge/comparisons"]), "a review is queued: {queued}");
        // Once that review has finished, the same retry no longer matches the page and starts nothing.
        sqlx::query("UPDATE knowledge_maintenance_runs SET state='completed',finished_at=now()-interval '1 hour' WHERE project_id=$1").bind(project).execute(&pool).await?;
        sqlx::query("UPDATE knowledge_maintenance_projects SET last_review=now()-interval '1 hour' WHERE project_id=$1").bind(project).execute(&pool).await?;
        let retry = connection.call("update", &format!("{prefixed}/run"), Some(r#"{"lastReview":null}"#)).await?;
        assert_eq!(retry["error"]["code"], "conflict", "{retry}");
        let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM knowledge_maintenance_runs WHERE project_id=$1").bind(project).fetch_one(&pool).await?;
        assert_eq!(runs, 1, "a stale retry queued nothing");
        sqlx::query("DELETE FROM knowledge_maintenance_runs WHERE project_id=$1").bind(project).execute(&pool).await?;

        let run = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO knowledge_maintenance_runs(id,project_id,state,trigger,error) \
                     VALUES($1,$2,'queued','manual','fixture-only diagnostics')")
            .bind(run).bind(project).execute(&pool).await?;
        let (_, browser) = browser_get(&app, &endpoint, &cookie).await?;
        assert_eq!(browser["activeRun"]["state"], "queued");
        assert_eq!(browser["activeRun"]["deferredReason"], "fixture-only diagnostics");
        let queued = connection.call("read", &prefixed, None).await?;
        assert_eq!(queued["value"]["activeRun"]["state"], browser["activeRun"]["state"]);
        assert!(!queued.to_string().contains("fixture-only diagnostics"));
        assert!(!queued.to_string().contains(&run.to_string()));
        sqlx::query("UPDATE knowledge_maintenance_runs SET state='running',started_at=now()-interval '7 days' WHERE id=$1")
            .bind(run).execute(&pool).await?;
        assert_eq!(connection.call("search", search, None).await?["items"][0]["key"], "knowledge");
        let stale: String = sqlx::query_scalar("SELECT state FROM knowledge_maintenance_runs WHERE id=$1")
            .bind(run).fetch_one(&pool).await?;
        assert_eq!(stale, "running", "search must not expire a stale review");

        // Someone who manages access but is denied read can't open the page, so search doesn't
        // list it either.
        let unread = viewer(&state, &owner, "Access without read").await?;
        for (name, actions, effect) in [("Access only", "{manage_access}", "allow"), ("No read", "{read}", "deny")] {
            let role = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4::text[])")
                .bind(role).bind(owner.org_id).bind(name).bind(actions).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,$6)")
                .bind(uuid::Uuid::new_v4()).bind(owner.org_id).bind(project).bind(unread.actor_id).bind(role).bind(effect).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(unread.id).bind(owner.org_id).bind(project).execute(&pool).await?;
        let unread_connection = WebSearchAgent::new(&state, &unread);
        assert!(state.authz.check(unread.actor_id, owner.org_id, project, "manage_access").await.is_ok());
        assert_eq!(unread_connection.call("read", &prefixed, None).await?["error"]["code"], "not_found");
        let hidden = unread_connection.call("search", search, None).await?;
        assert_eq!(hidden["error"]["code"], "not_found", "the project itself is out of reach: {hidden}");

        state.authz.check(reader.actor_id, owner.org_id, project, "read").await?;
        let reader_cookie = smoke_browser_session(&state, reader.actor_id).await?;
        assert_eq!(browser_get(&app, &endpoint, &reader_cookie).await?.0.as_u16(), 403);
        let reader_connection = WebSearchAgent::new(&state, &reader);
        assert_eq!(reader_connection.call("search", search, None).await?["items"], json!([]));
        assert_eq!(reader_connection.call("read", &prefixed, None).await?["error"]["code"], "not_found");
        for (change, form) in [("dreaming", Some(r#"{"enabled":false,"comparisons":9}"#)), ("comparisons", Some(r#"{"enabled":true,"comparisons":1}"#)), ("run", Some(r#"{"lastReview":null}"#))] {
            let refused = reader_connection.call("update", &format!("{prefixed}/{change}"), form).await?;
            assert_eq!(refused["error"]["code"], "forbidden", "{change}: {refused}");
        }
        let read = stored().await?;
        assert_eq!((&read["enabled"], &read["comparisons"]), (&json!(true), &json!(9)), "{read}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_project_settings_show_each_project_page() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_PROJECT_SETTINGS_PAGES_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "system_mcp::tests::postgres_project_settings_show_each_project_page",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_SANDBOX_ACCESS_TENANT", "project-pages-fixture")
            // Start unconfigured (503). The test adds a URL later to exercise missing service identity (401).
            .env_remove("STUDIO_HARNESS_URL")
            .status()?;
        anyhow::ensure!(
            status.success(),
            "Project settings pages fixture failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_project_settings_pages", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use crate::system_mcp::links::ProjectSettingsPage;
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("project-pages-browser-fixture".into());
        let owner = member(&state, "Project pages owner").await?;
        let (org, project) = (owner.org_id, owner.project_id);
        let reader = viewer(&state, &owner, "Project pages reader").await?;
        let merger = viewer(&state, &owner, "Project merger").await?;
        let role = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Project merger',ARRAY['read','git_read','git_write','git_merge'])")
            .bind(role).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(uuid::Uuid::new_v4()).bind(org).bind(project).bind(merger.actor_id).bind(role).execute(&pool).await?;
        // The organization's GitHub installation reaches a repository no project links.
        const ELSEWHERE: &str = "fixture-owner/linked-to-no-project";
        let github = std::sync::Arc::new(crate::github::app::GitHubApp::fixture("http://127.0.0.1:9"));
        let _github = crate::github::app::install_test_app(github.clone());
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,71,'fixture-owner','Organization')")
            .bind(org).execute(&pool).await?;
        for (person, login) in [(owner.actor_id, "owner"), (merger.actor_id, "merger")] {
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,$3,'{\"71\":[9001]}')")
                .bind(person).bind(if login == "owner" { 501_i64 } else { 502 }).bind(login).execute(&pool).await?;
            let (app_api, app_slug) = github.cache_scope();
            let key = crate::github::cache::RepoCacheKey { app_api, app_slug, org, installation: 71, member: person };
            crate::github::cache::repositories(key, false, || async {
                Ok(vec![system_github_authority::Repository { id: 9001, full_name: ELSEWHERE.into(), default_branch: "main".into(), private: true }])
            }).await?;
        }
        let app = crate::router(state.clone());
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let page = |path: String| {
            let (app, cookie) = (app.clone(), cookie.clone());
            async move {
                let (status, read) = browser_get(&app, &path, &cookie).await?;
                anyhow::Ok(if status.is_success() { read } else { json!(null) })
            }
        };
        let admin = format!("/api/v1/admin/organizations/{org}/projects/{project}");
        let telemetry = format!("/api/v1/organizations/{org}/projects/{project}/telemetry");
        let delivery = page(format!("{admin}/delivery-settings")).await?;
        let build = page(format!("/api/v1/organizations/{org}/projects/{project}/build-connection")).await?;
        let mut source = page(format!("{admin}/source")).await?;
        let mut github = page(format!("{admin}/github")).await?;
        assert!(github.get("githubWaitingAuthorizations").is_some(), "{github}");
        assert!(github["repositories"].to_string().contains(ELSEWHERE), "the picker lists it: {github}");
        assert_eq!(github["installations"][0]["account"], "fixture-owner", "{github}");
        for field in ["githubWaitingAuthorizations", "installations", "repositories"] {
            github.as_object_mut().unwrap().remove(field);
        }
        source["github"] = github;
        assert!(source.get("exports").is_some(), "an administrator reads export targets: {source}");
        assert_eq!(source["ourGitAvailable"], json!(false), "{source}");
        let mut signals = page(format!("{telemetry}/github")).await?;
        assert!(signals.is_object(), "{signals}");
        let (status, credentials) = browser_get(&app, &format!("{telemetry}?view=credentials"), &cookie).await?;
        assert_eq!(status.as_u16(), 503, "Signals is not configured here, so the page shows the rest: {credentials}");
        signals["credentials"] = json!(null);
        signals["handoff"] = page(format!("{telemetry}/handoff")).await?;
        signals["incidentDestinations"] = page(format!("{telemetry}/incident-destinations")).await?;
        assert!(signals["incidentDestinations"]["routes"].is_array(), "{signals}");
        let mut access = page(format!("{admin}/access-options")).await?;
        access["access"] = page(format!("/api/v1/admin/organizations/{org}/resources/{project}/access")).await?;
        for (name, read) in [("delivery", &delivery), ("build", &build), ("source", &source), ("telemetry", &signals), ("access", &access)] {
            assert!(read.is_object(), "{name}: {read}");
        }
        assert_eq!(access["project"]["id"], json!(project));
        assert!(access["access"]["effectiveActions"].as_array().is_some_and(|actions| !actions.is_empty()), "{access}");

        let connection = WebSearchAgent::new(&state, &owner);
        let reader_connection = WebSearchAgent::new(&state, &reader);
        state.authz.check(reader.actor_id, org, project, "read").await?;
        for (key, query, link, shown, reader_sees) in [
            ("delivery/general", "sandbox%20size", ProjectSettingsPage::Delivery, &delivery, false),
            ("build", "build%20connection", ProjectSettingsPage::Build, &build, false),
            ("source", "base%20branch", ProjectSettingsPage::Source, &source, false),
            ("telemetry", "telemetry%20credentials", ProjectSettingsPage::Telemetry, &signals, true),
            ("access", "project%20access", ProjectSettingsPage::Access, &access, false),
        ] {
            let found = connection.call("search", &format!("settings/project?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], key, "{query}: {found}");
            assert!(found["items"][0].get("value").is_none(), "{found}");
            let entry = connection.call("read", &format!("settings/project/{key}"), None).await?;
            assert_eq!(entry["state"], "readable", "{entry}");
            assert_eq!(entry["url"], link.url(state.config.origin(), project));
            let changes = match key {
                "delivery/general" => json!(["delivery/general/save"]),
                // The organization is the only parent, and the project is in it already.
                "access" => json!(["access/share", "access/inheritance", "access/revoke"]),
                _ => Value::Null,
            };
            assert_eq!(entry.get("changes").cloned().unwrap_or(Value::Null), changes, "{entry}");
            assert_eq!(&entry["value"], shown, "{key}");
            let hits = reader_connection.call("search", &format!("settings/project?q={query}"), None).await?;
            let read = reader_connection.call("read", &format!("settings/project/{key}"), None).await?;
            if reader_sees {
                assert_eq!(hits["items"][0]["key"], key, "{hits}");
                assert_eq!(read["state"], "readable", "{read}");
            } else {
                assert!(hits["items"].as_array().is_some_and(|items| items.iter().all(|item| item["key"] != key)), "{key}: {hits}");
                assert_eq!(read["error"]["code"], "not_found", "{key}: {read}");
            }
        }

        // Changing a project's parent needs an organization admin, so a project manager's page
        // doesn't offer it.
        let manager = viewer(&state, &owner, "Project access manager").await?;
        let manages = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Project access manager',ARRAY['read','manage_access'])")
            .bind(manages).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(uuid::Uuid::new_v4()).bind(org).bind(project).bind(manager.actor_id).bind(manages).execute(&pool).await?;
        let manager_connection = WebSearchAgent::new(&state, &manager);
        let managed = manager_connection.call("read", "settings/project/access", None).await?;
        assert_eq!(managed["state"], "readable", "{managed}");
        assert!(!managed["changes"].to_string().contains("access/move"), "{managed}");
        let parent = managed["value"]["resources"].as_array().unwrap().iter().find(|resource| resource["kind"] == "organization").expect("the organization")["id"].clone();
        let refused = manager_connection.call("update", "settings/project/access/move", Some(&json!({"parentId": parent}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");

        // Variables has no rows yet, and search still finds the page for someone who can open it.
        let variables_url = ProjectSettingsPage::Variables.url(state.config.origin(), project);
        let found = connection.call("search", "settings/project?q=variables", None).await?;
        assert_eq!((&found["items"][0]["key"], &found["items"][0]["state"], &found["items"][0]["url"]), (&json!("variables"), &json!("needs_person"), &json!(variables_url)), "{found}");
        let hits = reader_connection.call("search", "settings/project?q=variables", None).await?;
        assert!(hits["items"].as_array().is_some_and(|items| items.iter().all(|item| item["key"] != "variables")), "{hits}");
        // Reading the key search gave answers the same entry, and points plain variables at create.
        let empty = connection.call("read", "settings/project/variables", None).await?;
        assert_eq!((&empty["key"], &empty["state"], &empty["url"]), (&json!("variables"), &json!("needs_person"), &json!(variables_url)), "{empty}");
        assert!(empty["reason"].as_str().is_some_and(|reason| reason.contains("create variables")), "{empty}");
        let unread = reader_connection.call("read", "settings/project/variables", None).await?;
        assert_eq!(unread["error"]["code"], "not_found", "{unread}");
        let every = connection.call("search", "settings/project", None).await?;
        let keys: Vec<_> = every["items"].as_array().unwrap_or_else(|| panic!("{every}")).iter().map(|item| item["key"].clone()).collect();
        for page in ["variables", "delivery/general", "build", "source", "telemetry", "access", "knowledge"] {
            assert!(keys.contains(&json!(page)), "{page}: {every}");
        }

        // Delivery saves through the page's own route; the browser then reads what it saved.
        let saved = connection.call("update", "settings/project/delivery/general/save", Some(r#"{"docker":"off"}"#)).await?;
        assert_eq!(saved["changed"], true, "{saved}");
        assert_eq!(page(format!("{admin}/delivery-settings")).await?["docker"], "off");
        for form in ["{}", r#"{"docker":"sometimes"}"#, r#"{"docker":"always","colour":"red"}"#] {
            let refused = connection.call("update", "settings/project/delivery/general/save", Some(form)).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{form}: {refused}");
        }
        // Previews isn't offered on this installation, so the page hides it and the save can't set it.
        let delivery = page(format!("{admin}/delivery-settings")).await?;
        assert_ne!(delivery["previewLinks"]["offered"], true, "{delivery}");
        let refused = connection.call("update", "settings/project/delivery/general/save", Some(r#"{"docker":"off","previewLinks":true}"#)).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        assert_eq!(page(format!("{admin}/delivery-settings")).await?["previewLinks"], delivery["previewLinks"]);
        // This installation offers one size, so the page shows no size pickers and the save can't set one.
        assert_ne!(delivery["chooseSize"], true, "{delivery}");
        for form in [json!({"size": delivery["size"]}), json!({"docker": "off", "largestSize": delivery["largestSize"]})] {
            let refused = connection.call("update", "settings/project/delivery/general/save", Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{form}: {refused}");
        }
        let refused = reader_connection.call("update", "settings/project/delivery/general/save", Some(r#"{"docker":"always"}"#)).await?;
        assert_eq!(refused["error"]["code"], "forbidden", "{refused}");
        assert_eq!(page(format!("{admin}/delivery-settings")).await?["docker"], "off");
        // The connection's own project fills the path; a project named in the form never moves the save.
        let sibling = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery sibling','delivery-sibling')")
            .bind(sibling).bind(org).execute(&pool).await?;
        let sibling_delivery = format!("/api/v1/admin/organizations/{org}/projects/{sibling}/delivery-settings");
        let untouched = page(sibling_delivery.clone()).await?;
        assert!(untouched.is_object(), "the owner manages the sibling in the browser: {untouched}");
        let form = json!({"docker": "always", "org": org, "project": sibling}).to_string();
        let refused = connection.call("update", "settings/project/delivery/general/save", Some(&form)).await?;
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        assert_eq!(page(sibling_delivery).await?, untouched);
        assert_eq!(page(format!("{admin}/delivery-settings")).await?["docker"], "off");

        let owner_source = connection.call("read", "settings/project/source", None).await?;
        assert!(!owner_source.to_string().contains(ELSEWHERE), "{owner_source}");
        let merged = WebSearchAgent::new(&state, &merger).call("read", "settings/project/source", None).await?;
        assert_eq!(merged["state"], "readable", "{merged}");
        assert!(merged["value"].get("exports").is_none(), "export targets stay with administrators: {merged}");
        assert!(!merged.to_string().contains(ELSEWHERE) && !merged.to_string().contains("fixture-owner"), "{merged}");
        let merger_cookie = smoke_browser_session(&state, merger.actor_id).await?;
        let (status, browser) = browser_get(&app, &format!("{admin}/source"), &merger_cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        assert!(browser.get("exports").is_none(), "{browser}");
        let (status, picker) = browser_get(&app, &format!("{admin}/github"), &merger_cookie).await?;
        assert_eq!(status.as_u16(), 200, "{picker}");
        assert!(picker["repositories"].to_string().contains(ELSEWHERE), "{picker}");

        // With no provider chosen or active the page shows no build choice, so a form naming
        // its fields is refused too.
        let refused = connection.call("update", "settings/project/build/providers", Some(r#"{"connectionIds":[]}"#)).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        // Build providers save as the page's whole ordered list.
        let providers = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()];
        for (provider, name) in providers.iter().zip(["Mac", "Linux"]) {
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state) VALUES($1,'project-pages-fixture','dagger','connection','dagger','instance',$2,$3,$3,'','active')")
                .bind(provider).bind(owner.actor_id).bind(name).execute(&pool).await?;
            sqlx::query("INSERT INTO build_connection_projects(connection_id,project_id) VALUES($1,$2)").bind(provider).bind(project).execute(&pool).await?;
        }
        let chosen = || async {
            anyhow::Ok(sqlx::query_scalar::<_, uuid::Uuid>("SELECT connection_id FROM project_build_candidates WHERE project_id=$1 ORDER BY position")
                .bind(project).fetch_all(&pool).await?)
        };
        let entry = connection.call("read", "settings/project/build", None).await?;
        assert_eq!(entry["changes"], json!(["build/providers"]), "providers can be added now: {entry}");
        let saved = connection.call("update", "settings/project/build/providers", Some(&json!({"connectionIds": [providers[1], providers[0]]}).to_string())).await?;
        assert_eq!((&saved["changed"], &saved["answer"]["connectionIds"]), (&json!(true), &json!([providers[1], providers[0]])), "{saved}");
        assert_eq!(chosen().await?, vec![providers[1], providers[0]]);
        // A form naming none of its fields would clear the list through the route's default.
        for form in ["{}".to_owned(), r#"{"connectionId":null}"#.to_owned(), json!({"connectionIds": [uuid::Uuid::new_v4()]}).to_string(), json!({"connectionIds": [providers[0], providers[0]]}).to_string()] {
            let refused = connection.call("update", "settings/project/build/providers", Some(&form)).await?;
            assert!(refused.get("error").is_some(), "{form}: {refused}");
        }
        let refused = reader_connection.call("update", "settings/project/build/providers", Some(r#"{"connectionIds":[]}"#)).await?;
        assert_eq!(refused["error"]["code"], "forbidden", "{refused}");
        assert_eq!(chosen().await?, vec![providers[1], providers[0]]);
        let cleared = connection.call("update", "settings/project/build/providers", Some(r#"{"connectionIds":[]}"#)).await?;
        assert_eq!(cleared["answer"]["connectionIds"], json!([]), "the installation default: {cleared}");
        assert_eq!(chosen().await?, Vec::<uuid::Uuid>::new());

        // The incident hand-off, Start work and GitHub intake set up work that runs in the
        // person's name, so the person switches them on in Studio; an agent only switches them off.
        let handoff = || async {
            anyhow::Ok(sqlx::query_scalar::<_, uuid::Uuid>("SELECT grant_id FROM signals_discovery_settings WHERE project_id=$1")
                .bind(project).fetch_optional(&pool).await?)
        };
        let reader_entry = reader_connection.call("read", "settings/project/telemetry", None).await?;
        assert!(reader_entry.get("changes").is_none(), "a reader sees no switches: {reader_entry}");
        let refused = connection.call("update", "settings/project/telemetry/handoff-on", Some(r#"{"runningAs":null}"#)).await?;
        assert_eq!(refused["error"]["code"], "not_found", "turning the hand-off on isn't a change here: {refused}");
        assert_eq!(handoff().await?, None);
        let (status, on) = crate::settings::tests::browser_send(&app, &state, "PUT", &format!("{telemetry}/handoff"), &cookie, json!({})).await?;
        assert!(status.is_success(), "the person turns it on in Studio: {on}");
        let held = handoff().await?.expect("the hand-off is on");
        sqlx::query("UPDATE signals_discovery_settings SET start_work=true WHERE project_id=$1").bind(project).execute(&pool).await?;
        let entry = connection.call("read", "settings/project/telemetry", None).await?;
        assert_eq!(entry["changes"], json!(["telemetry/handoff-off", "telemetry/start-work"]), "{entry}");
        assert!(entry.get("forms").is_none(), "{entry}");
        for form in [r#"{"on":true}"#, r#"{"on":false}"#] {
            let refused = connection.call("update", "settings/project/telemetry/start-work", Some(form)).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "Start work only switches off: {refused}");
        }
        let refused = reader_connection.call("update", "settings/project/telemetry/start-work", None).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        let start_work = || async {
            anyhow::Ok(sqlx::query_scalar::<_, bool>("SELECT start_work FROM signals_discovery_settings WHERE project_id=$1").bind(project).fetch_one(&pool).await?)
        };
        assert!(start_work().await?);
        let off = connection.call("update", "settings/project/telemetry/start-work", None).await?;
        assert_eq!((&off["changed"], &off["answer"]["handoff"]["startWork"]), (&json!(true), &json!(false)), "{off}");
        assert!(!start_work().await?);
        let entry = connection.call("read", "settings/project/telemetry", None).await?;
        assert_eq!(entry["changes"], json!(["telemetry/handoff-off"]), "Start work is off: {entry}");
        let refused = connection.call("update", "settings/project/telemetry/start-work", None).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        // The reader's page shows no Turn off, so the button isn't offered to their connection.
        let refused = reader_connection.call("update", "settings/project/telemetry/handoff-off", None).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        assert_eq!(handoff().await?, Some(held));
        let off = connection.call("update", "settings/project/telemetry/handoff-off", None).await?;
        assert_eq!((&off["changed"], &off["answer"]["handoff"]["on"]), (&json!(true), &json!(false)), "{off}");
        assert_eq!(handoff().await?, None);
        let ended: bool = sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM agent_connections WHERE id=$1").bind(held).fetch_one(&pool).await?;
        assert!(ended, "turning it off ends its connection");

        // GitHub intake switches off one repository through the page's route, routes and the
        // member it acts as untouched.
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,71,9002,'fixture-owner/intake','main',$3)")
            .bind(project).bind(org).bind(owner.actor_id).execute(&pool).await?;
        let entry = connection.call("read", "settings/project/telemetry", None).await?;
        assert!(entry.get("changes").is_none(), "intake is off, so there is nothing to switch off: {entry}");
        let mut routes = entry["value"]["repositories"][0]["routes"].clone();
        assert_eq!(entry["value"]["repositories"][0]["repositoryId"], "9002", "{entry}");
        routes["bugsOnly"] = json!(true);
        let (status, saved) = crate::settings::tests::browser_send(&app, &state, "PUT", &format!("{telemetry}/github"), &cookie, json!({"repositoryId": "9002", "enabled": false, "routes": routes})).await?;
        assert!(status.is_success(), "{saved}");
        let stored = || async {
            anyhow::Ok(sqlx::query_scalar::<_, Value>("SELECT github_intake FROM projects WHERE id=$1").bind(project).fetch_one(&pool).await?)
        };
        let refused = connection.call("update", "settings/project/telemetry/github", Some(&json!({"repositoryId": "9002", "routes": routes}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "it is already off: {refused}");
        sqlx::query("UPDATE projects SET github_intake=jsonb_set(github_intake,'{9002,enabled}','true') WHERE id=$1").bind(project).execute(&pool).await?;
        let before = stored().await?;
        let entry = connection.call("read", "settings/project/telemetry", None).await?;
        assert_eq!(entry["changes"], json!(["telemetry/github"]), "{entry}");
        let mut changed = routes.clone();
        changed["bugsOnly"] = json!(false);
        for form in [json!({"repositoryId": "9002", "enabled": true, "routes": routes}), json!({"repositoryId": "9002"}), json!({"repositoryId": "9002", "routes": changed}), json!({"repositoryId": "9003", "routes": routes})] {
            let refused = connection.call("update", "settings/project/telemetry/github", Some(&form.to_string())).await?;
            assert!(refused.get("error").is_some(), "{form}: {refused}");
        }
        let form = json!({"repositoryId": "9002", "routes": routes}).to_string();
        let refused = reader_connection.call("update", "settings/project/telemetry/github", Some(&form)).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        assert_eq!(stored().await?, before);
        let off = connection.call("update", "settings/project/telemetry/github", Some(&form)).await?;
        assert_eq!((&off["changed"], &off["answer"]["repositories"][0]["enabled"]), (&json!(true), &json!(false)), "{off}");
        let after = stored().await?;
        assert_eq!((&after["9002"]["routes"], &after["9002"]["actor"]), (&before["9002"]["routes"], &before["9002"]["actor"]), "{after}");
        sqlx::query("DELETE FROM project_repositories WHERE project_id=$1").bind(project).execute(&pool).await?;
        // Once the repository is gone from Source its intake is paused, and can still be switched off.
        sqlx::query("UPDATE projects SET github_intake=jsonb_set(github_intake,'{9002,enabled}','true') WHERE id=$1").bind(project).execute(&pool).await?;
        let entry = connection.call("read", "settings/project/telemetry", None).await?;
        assert_eq!(entry["value"]["repositories"][0]["paused"], true, "{entry}");
        assert_eq!(entry["changes"], json!(["telemetry/github"]), "{entry}");
        let paused_off = connection.call("update", "settings/project/telemetry/github", Some(&form)).await?;
        assert_eq!((&paused_off["changed"], &paused_off["answer"]["repositories"]), (&json!(true), &json!([])), "{paused_off}");

        // Built-in Git's picker shows only while Built-in Git is available, so a form naming its
        // fields is refused before then.
        let refused = connection.call("update", "settings/project/source/our-git", Some(&json!({"repositoryIds": []}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        // Built-in Git's picker selects among the project's own repositories.
        unsafe { std::env::set_var("STUDIO_OUR_GIT_URL", "http://127.0.0.1:1/git/") };
        let mut ours = Vec::new();
        for name in ["fixture/alpha", "fixture/beta"] {
            let repository = uuid::Uuid::new_v4();
            let key = repository.simple().to_string();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'project-pages-fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,'{}','active')")
                .bind(repository).bind(format!("source-{repository}")).bind(org).bind(owner.actor_id)
                .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',false)")
                .bind(repository).bind(project).bind(name).execute(&pool).await?;
            ours.push(repository);
        }
        let entry = connection.call("read", "settings/project/source", None).await?;
        assert_eq!(entry["changes"], json!(["source/our-git"]), "{entry}");
        let selected = || async {
            anyhow::Ok(sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM our_git_repositories WHERE project_id=$1 AND selected ORDER BY full_name")
                .bind(project).fetch_all(&pool).await?)
        };
        // While the project uses GitHub repositories, selecting one here would switch it off them.
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,71,9002,'fixture-owner/in-use','main',$3)")
            .bind(project).bind(org).bind(owner.actor_id).execute(&pool).await?;
        let on_github = connection.call("read", "settings/project/source", None).await?;
        assert_eq!(on_github["value"]["provider"], "github", "{on_github}");
        assert!(on_github.get("changes").is_none(), "the switch stays with the person: {on_github}");
        for form in [json!({"repositoryId": ours[0]}), json!({"repositoryIds": [ours[0]]})] {
            let refused = connection.call("update", "settings/project/source/our-git", Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        }
        assert_eq!(selected().await?, Vec::<uuid::Uuid>::new());
        // A project already on Built-in Git keeps the change, even with GitHub repositories left from before.
        sqlx::query("UPDATE our_git_repositories SET selected=true WHERE id=$1").bind(ours[0]).execute(&pool).await?;
        let switched = connection.call("read", "settings/project/source", None).await?;
        assert_eq!((&switched["value"]["provider"], &switched["changes"]), (&json!("our_git"), &json!(["source/our-git"])), "{switched}");
        sqlx::query("UPDATE our_git_repositories SET selected=false WHERE id=$1").bind(ours[0]).execute(&pool).await?;
        sqlx::query("DELETE FROM project_repositories WHERE project_id=$1").bind(project).execute(&pool).await?;
        let added = connection.call("update", "settings/project/source/our-git", Some(&json!({"repositoryId": ours[0]}).to_string())).await?;
        assert_eq!(added["changed"], true, "{added}");
        assert_eq!(selected().await?, vec![ours[0]]);
        let replaced = connection.call("update", "settings/project/source/our-git", Some(&json!({"repositoryIds": [ours[1]]}).to_string())).await?;
        assert_eq!(replaced["changed"], true, "{replaced}");
        assert_eq!(selected().await?, vec![ours[1]]);
        for form in [json!({"repositoryId": uuid::Uuid::new_v4()}), json!({"repositoryIds": [ours[0]], "colour": "red"}), json!({})] {
            let refused = connection.call("update", "settings/project/source/our-git", Some(&form.to_string())).await?;
            assert!(refused.get("error").is_some(), "{form}: {refused}");
        }
        let refused = reader_connection.call("update", "settings/project/source/our-git", Some(&json!({"repositoryIds": []}).to_string())).await?;
        assert_eq!(refused["error"]["code"], "forbidden", "{refused}");
        assert_eq!(selected().await?, vec![ours[1]]);

        // Without the installation's own service sign-in the credentials read answers 401. That
        // part of the page goes empty; the rest still shows, and the person isn't sent to sign in.
        unsafe {
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "isolated-studio-test-secret-for-column-sealing");
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
            std::env::remove_var("SYSTEM_SERVICE_IDENTITY_FILE");
        }
        let (status, credentials) = browser_get(&app, &format!("{telemetry}?view=credentials"), &cookie).await?;
        assert_eq!(status.as_u16(), 401, "{credentials}");
        let entry = connection.call("read", "settings/project/telemetry", None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        assert_eq!(entry["value"]["credentials"], Value::Null, "{entry}");
        assert!(entry["value"]["handoff"].is_object() && entry["value"]["repositories"].is_array(), "{entry}");

        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_alerts_and_agents_settings_keep_to_the_connections_coverage() -> anyhow::Result<()>
{
    const CHILD: &str = "STUDIO_COVERED_SETTINGS_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let identity = tempfile::NamedTempFile::new()?;
        std::fs::write(identity.path(), json!({"issuer":"https://identity.example","subject":"studio","audience":"studio","client_id":"studio","client_secret_file":"/tmp/unused","introspection_client_id":"studio","introspection_client_secret_file":"/tmp/unused","scopes":["openid"]}).to_string())?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "system_mcp::tests::postgres_alerts_and_agents_settings_keep_to_the_connections_coverage", "--ignored", "--nocapture"])
            .env(CHILD, "1").env("RUST_MIN_STACK", "33554432")
            .env("SYSTEM_SERVICE_IDENTITY_FILE", identity.path())
            .env("STUDIO_HARNESS_URL", "http://127.0.0.1:1")
            .env("STUDIO_SIGNALS_URL", "http://127.0.0.1:1")
            .env("STUDIO_HARNESS_SERVICE_SECRET", "isolated-studio-test-secret-for-column-sealing")
            .status()?;
        anyhow::ensure!(
            status.success(),
            "Covered settings fixture failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_covered_settings", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("covered-settings-fixture".into());
        // The person works in two organizations. In the first, their whole-organization
        // connection covers both projects, and a narrow one covers only the home project.
        let whole = member(&state, "Covered person").await?;
        let (first, home) = (whole.org_id, whole.project_id);
        let second = state.authz.bootstrap_org(whole.actor_id).await?;
        let project = |org: uuid::Uuid, name: &'static str, backend: &'static str| {
            let pool = pool.clone();
            let actor = whole.actor_id;
            async move {
                let id = uuid::Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,$3,$4,'tenant',$5)")
                    .bind(id).bind(org).bind(name).bind(backend).bind(backend).execute(&pool).await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                    .bind(id).bind(org).bind(actor).execute(&pool).await?;
                anyhow::Ok(id)
            }
        };
        sqlx::query("UPDATE projects SET backend_tenant_id='tenant',backend_project_id='backend-home' WHERE id=$1").bind(home).execute(&pool).await?;
        let uncovered = project(first, "Uncovered project", "backend-uncovered").await?;
        let elsewhere = project(second, "Second organization project", "backend-elsewhere").await?;
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({
                "backend-home": {"organizationId": first, "tenantId": "tenant", "signalsToken": "fixture-signals"},
                "backend-uncovered": {"organizationId": first, "tenantId": "tenant", "signalsToken": "fixture-signals"},
                "backend-elsewhere": {"organizationId": second, "tenantId": "tenant", "signalsToken": "fixture-signals"},
            }).to_string());
        }
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(whole.id).bind(first).bind(uncovered).execute(&pool).await?;
        let narrow = Grant { id: uuid::Uuid::new_v4(), ..whole.clone() };
        let abroad = uuid::Uuid::new_v4();
        for (id, org, project, label) in [(narrow.id, first, home, "Narrow agent"), (abroad, second, elsewhere, "Second organization agent")] {
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at,last_used_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '1 hour',now())")
                .bind(id).bind(whole.actor_id).bind(org).bind(project).bind(label).bind(format!("fixture hash {label}")).execute(&pool).await?;
        }
        // Another of the person's agents works only on the project the narrow connection doesn't cover.
        let elsewhere_agent = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at,last_used_at) VALUES($1,$2,$3,$4,'other','Other project agent','fixture hash other project',now()+interval '1 hour',now())")
            .bind(elsewhere_agent).bind(whole.actor_id).bind(first).bind(uncovered).execute(&pool).await?;
        // A standalone webhook the person added on the Agents page reaches any project.
        let standalone = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at,last_used_at) VALUES($1,$2,$3,$4,'webhook','Standalone receiver','fixture hash standalone',now()+interval '1 hour',now())")
            .bind(standalone).bind(whole.actor_id).bind(first).bind(uncovered).execute(&pool).await?;
        for (n, connection, project) in [(1, whole.id, home), (2, narrow.id, home), (3, abroad, elsewhere), (4, standalone, uncovered), (5, elsewhere_agent, uncovered)] {
            sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,origin,arguments,url,secret,last_delivery_at) VALUES($1,$2,'message.updated','studio',$3,'https://hooks.example/alert','whsec_fixture',CASE WHEN $4 THEN now() END)")
                .bind(format!("sub_0000000000000000000000000000c{n:03}")).bind(connection).bind(json!({"project": project.to_string()})).bind(connection == standalone).execute(&pool).await?;
        }
        let mut destinations = std::collections::BTreeMap::new();
        for name in ["Home pager", "Billing pager", "Unused pager"] {
            let id = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO alert_destinations(id,actor_id,name,url,headers,signing_secret,request_hash) VALUES($1,$2,$3,'https://pager.example/hook','{}',$4,'fixture')")
                .bind(id).bind(whole.actor_id).bind(name).bind(format!("whsec_{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [5u8; 32]))).execute(&pool).await?;
            destinations.insert(name, id);
        }
        studio_core::column_seal::backfill(&pool, None).await?;
        for (org, project, name) in [(first, home, "Home alert"), (first, uncovered, "Uncovered alert"), (second, elsewhere, "Second organization alert")] {
            let destination = match name {
                "Home alert" => json!(destinations["Home pager"]),
                "Second organization alert" => json!(destinations["Billing pager"]),
                _ => json!(null),
            };
            let definition = json!({"name": name, "projectId": project, "destinationId": destination, "environment": "production", "service": "api", "kind": "log_count", "threshold": 1.0, "windowSeconds": 300, "durationSeconds": 0, "enabled": true});
            sqlx::query("INSERT INTO telemetry_alerts(id,actor_id,org_id,project_id,definition,enabled,last_delivery_error) VALUES($1,$2,$3,$4,$5,true,'fixture delivery diagnostics')")
                .bind(uuid::Uuid::new_v4()).bind(whole.actor_id).bind(org).bind(project).bind(definition).execute(&pool).await?;
        }

        let app = crate::router(state.clone());
        let cookie = smoke_browser_session(&state, whole.actor_id).await?;
        let (status, alerts) = browser_get(&app, "/api/v1/alerts", &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{alerts}");
        let (status, agents) = browser_get(&app, "/api/v1/agent-connections", &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{agents}");
        let (alerts_page, agents_page) = (alerts.to_string(), agents.to_string());
        for shown in ["Uncovered alert", "Second organization alert", "Second organization project", "Uncovered project", "fixture delivery diagnostics", "Billing pager", "Unused pager", "Home pager"] {
            assert!(alerts_page.contains(shown), "the Alerts page shows {shown}: {alerts}");
        }
        assert!(alerts_page.contains(&abroad.to_string()), "{alerts}");
        for shown in ["Second organization agent", "Second organization project", "Uncovered project"] {
            assert!(agents_page.contains(shown), "the Agents page shows {shown}: {agents}");
        }
        assert!(agents_page.contains(&second.to_string()), "{agents}");

        assert!(alerts_page.contains(&whole.id.to_string()), "{alerts}");
        let elsewhere_names = ["Second organization alert", "Second organization project", "Second organization agent", "fixture delivery diagnostics", "Billing pager", "Unused pager"];
        for (grant, covered) in [(&whole, true), (&narrow, false)] {
            let connection = WebSearchAgent::new(&state, grant);
            let found = connection.call("search", "settings/instance?q=alerts", None).await?;
            assert_eq!(found["items"][0]["key"], "alerts", "{found}");
            let alerts = connection.call("read", "settings/instance/alerts", None).await?;
            assert_eq!(alerts["state"], "readable", "{alerts}");
            let agents = connection.call("read", "settings/personal/agents/connections", None).await?;
            assert_eq!(agents["state"], "readable", "{agents}");
            for answer in [&alerts, &agents] {
                let text = answer.to_string();
                for hidden in elsewhere_names {
                    assert!(!text.contains(hidden), "{hidden} reached an agent: {answer}");
                }
                assert!(!text.contains(&second.to_string()) && !text.contains(&abroad.to_string()), "{answer}");
                assert_eq!(text.contains("Uncovered"), covered, "{answer}");
            }
            assert!(alerts.to_string().contains("Home alert"), "{alerts}");
            // Only destinations a covered alert uses show.
            let shown: Vec<_> = alerts["value"]["destinations"].as_array().unwrap().iter().map(|destination| destination["name"].clone()).collect();
            assert_eq!(shown, vec![json!("Home pager")], "{alerts}");
            // Each of the person's agents shows with its webhook; a standalone webhook can reach
            // any project, so only a connection covering every project sees it.
            let receivers: Vec<_> = agents["value"]["updates"]["destinations"].as_array().unwrap().iter().map(|destination| destination["label"].clone()).collect();
            assert!(receivers.contains(&json!("Narrow agent")), "{agents}");
            assert_eq!(receivers.contains(&json!("Standalone receiver")), covered, "{agents}");
            assert_eq!(receivers.contains(&json!("Other project agent")), covered, "{agents}");
            // Only the standalone webhook has delivered, so a connection that can't see it isn't told when.
            assert_eq!(agents["value"]["updates"]["lastDeliveredAt"].is_null(), !covered, "{agents}");
            assert!(!alerts.to_string().contains(&whole.id.to_string()) && !alerts.to_string().contains(&narrow.id.to_string()), "connection ids stay out: {alerts}");
            let names: Vec<_> = alerts["value"]["items"].as_array().unwrap().iter().map(|alert| alert["name"].clone()).collect();
            assert_eq!(names, if covered { vec![json!("Home alert"), json!("Uncovered alert")] } else { vec![json!("Home alert")] });
            let labels: Vec<_> = agents["value"]["connections"].as_array().unwrap().iter().map(|connection| connection["label"].clone()).collect();
            assert!(labels.contains(&json!("Narrow agent")), "{agents}");
        }

        // The narrow connection adds, edits and deletes alerts only on the project it covers and
        // to a destination its page shows.
        let connection = WebSearchAgent::new(&state, &narrow);
        let alert_id = |name: &'static str| {
            let pool = pool.clone();
            async move { anyhow::Ok(sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM telemetry_alerts WHERE definition->>'name'=$1").bind(name).fetch_one(&pool).await?) }
        };
        let entry = connection.call("read", "settings/instance/alerts", None).await?;
        assert_eq!(entry["changes"], json!(["alerts/add", "alerts/edit", "alerts/delete", "alerts/test-destination"]), "{entry}");
        let alert = |project: uuid::Uuid, destination: uuid::Uuid| json!({"name": "Agent alert", "projectId": project, "destinationId": destination, "environment": "production", "service": "api", "kind": "log_count", "message": "panic", "statusCode": null, "threshold": 2.0, "windowSeconds": 300, "durationSeconds": 0, "enabled": true});
        let with = |mut form: Value, key: &str, value: Value| { form[key] = value; form };
        let operation = uuid::Uuid::new_v4();
        let added = with(alert(home, destinations["Home pager"]), "operationId", json!(operation));
        for form in [with(alert(uncovered, destinations["Home pager"]), "operationId", json!(operation)), with(alert(home, destinations["Billing pager"]), "operationId", json!(operation)), with(alert(elsewhere, destinations["Billing pager"]), "operationId", json!(operation)), with(alert(home, destinations["Unused pager"]), "operationId", json!(operation))] {
            let refused = connection.call("update", "settings/instance/alerts/add", Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "not on the page: {form}: {refused}");
        }
        for form in [alert(home, destinations["Home pager"]), with(added.clone(), "agentId", json!(narrow.id))] {
            let refused = connection.call("update", "settings/instance/alerts/add", Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{form}: {refused}");
        }
        let count = || { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM telemetry_alerts").fetch_one(&pool).await?) } };
        assert_eq!(count().await?, 3, "a refused alert isn't saved");
        let saved = connection.call("update", "settings/instance/alerts/add", Some(&added.to_string())).await?;
        assert_eq!(saved["changed"], true, "{saved}");
        assert!(saved["answer"]["items"].as_array().unwrap().iter().any(|item| item["id"] == json!(operation)), "{saved}");
        assert_eq!(sqlx::query_scalar::<_, uuid::Uuid>("SELECT project_id FROM telemetry_alerts WHERE id=$1").bind(operation).fetch_one(&pool).await?, home);

        let paused = with(with(alert(home, destinations["Home pager"]), "alert", json!(operation)), "enabled", json!(false));
        for (target, project) in [(alert_id("Uncovered alert").await?, home), (alert_id("Second organization alert").await?, home), (operation, uncovered)] {
            let form = with(with(paused.clone(), "alert", json!(target)), "projectId", json!(project));
            let refused = connection.call("update", "settings/instance/alerts/edit", Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{form}: {refused}");
        }
        let edited = connection.call("update", "settings/instance/alerts/edit", Some(&paused.to_string())).await?;
        assert_eq!(edited["changed"], true, "{edited}");
        assert!(!sqlx::query_scalar::<_, bool>("SELECT enabled FROM telemetry_alerts WHERE id=$1").bind(operation).fetch_one(&pool).await?, "paused");

        let agent_alert = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO telemetry_alerts(id,actor_id,org_id,project_id,agent_id,definition,enabled) VALUES($1,$2,$3,$4,$5,$6,true)")
            .bind(agent_alert).bind(whole.actor_id).bind(first).bind(home).bind(narrow.id)
            .bind(json!({"name": "Agent-notifying alert", "projectId": home, "agentId": narrow.id, "environment": "production", "service": "api", "kind": "log_count", "message": "panic", "threshold": 1.0, "windowSeconds": 300, "durationSeconds": 0, "enabled": true})).execute(&pool).await?;
        for target in [alert_id("Uncovered alert").await?, alert_id("Second organization alert").await?, agent_alert] {
            let refused = connection.call("update", "settings/instance/alerts/delete", Some(&json!({"alert": target}).to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        }
        assert_eq!(count().await?, 5);
        let deleted = connection.call("update", "settings/instance/alerts/delete", Some(&json!({"alert": operation}).to_string())).await?;
        assert_eq!(deleted["changed"], true, "{deleted}");
        assert_eq!(count().await?, 4, "only the alert the agent added is gone");
        // Test reaches only a destination the page shows, and answers with the delivery's failure.
        for hidden in ["Billing pager", "Unused pager"] {
            let refused = connection.call("update", "settings/instance/alerts/test-destination", Some(&json!({"destination": destinations[hidden]}).to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{hidden}: {refused}");
        }
        let tested = connection.call("update", "settings/instance/alerts/test-destination", Some(&json!({"destination": destinations["Home pager"]}).to_string())).await?;
        assert_eq!(tested["error"]["code"], "unavailable", "the unreachable receiver's failure comes back: {tested}");
        assert!(!tested["error"]["message"].as_str().unwrap_or_default().is_empty(), "{tested}");
        for answer in [&saved, &edited, &deleted, &tested] {
            let text = answer.to_string();
            assert!(!text.contains("whsec_") && !text.contains("fixture delivery diagnostics") && !text.contains(&narrow.id.to_string()), "{text}");
        }

        // A delivered test says so in the change's receipt.
        let receiver = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = receiver.local_addr()?;
        let hook = axum::Router::new().route("/hook", axum::routing::post(|| async { "ok" }));
        tokio::spawn(async move { axum::serve(receiver, hook).await });
        unsafe { std::env::set_var("STUDIO_DEV_WEBHOOKS", "loopback") };
        let fresh = member(&state, "Fresh alerts person").await?;
        sqlx::query("UPDATE projects SET backend_tenant_id='tenant',backend_project_id='backend-fresh' WHERE id=$1").bind(fresh.project_id).execute(&pool).await?;
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({
                "backend-home": {"organizationId": first, "tenantId": "tenant", "signalsToken": "fixture-signals"},
                "backend-uncovered": {"organizationId": first, "tenantId": "tenant", "signalsToken": "fixture-signals"},
                "backend-elsewhere": {"organizationId": second, "tenantId": "tenant", "signalsToken": "fixture-signals"},
                "backend-fresh": {"organizationId": fresh.org_id, "tenantId": "tenant", "signalsToken": "fixture-signals"},
            }).to_string());
        }
        let first_destination = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO alert_destinations(id,actor_id,name,url,headers,signing_secret,request_hash) VALUES($1,$2,'First pager',$3,'{}',$4,'fixture')")
            .bind(first_destination).bind(fresh.actor_id).bind(format!("http://{address}/hook")).bind(format!("whsec_{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [6u8; 32]))).execute(&pool).await?;
        let definition = json!({"name": "First alert", "projectId": fresh.project_id, "destinationId": first_destination, "environment": "production", "service": "api", "kind": "log_count", "threshold": 1.0, "windowSeconds": 300, "durationSeconds": 0, "enabled": true});
        sqlx::query("INSERT INTO telemetry_alerts(id,actor_id,org_id,project_id,definition,enabled) VALUES($1,$2,$3,$4,$5,true)")
            .bind(uuid::Uuid::new_v4()).bind(fresh.actor_id).bind(fresh.org_id).bind(fresh.project_id).bind(definition).execute(&pool).await?;
        studio_core::column_seal::backfill(&pool, None).await?;
        let fresh_connection = WebSearchAgent::new(&state, &fresh);
        let entry = fresh_connection.call("read", "settings/instance/alerts", None).await?;
        assert!(entry["changes"].as_array().is_some_and(|changes| changes.contains(&json!("alerts/test-destination"))), "{entry}");
        let tested = fresh_connection.call("update", "settings/instance/alerts/test-destination", Some(&json!({"destination": first_destination}).to_string())).await?;
        assert_eq!((&tested["changed"], &tested["receipt"]), (&json!(true), &json!({"delivered": true})), "{tested}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_personal_source_settings_show_the_persons_own_connections() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("mcp_personal_source", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("personal-source-fixture".into());
        let owner = member(&state, "Personal source owner").await?;
        let other = member(&state, "Someone else").await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,601,'owner-login')")
            .bind(owner.actor_id).execute(&pool).await?;
        for (actor, label, hash) in [(owner.actor_id, "Laptop Git", "fixture-hash-owner"), (owner.actor_id, "Revoked Git", "fixture-hash-revoked"), (other.actor_id, "Other person's Git", "fixture-hash-other")] {
            sqlx::query("INSERT INTO git_connections(id,actor_id,label,ceiling,issued_by,token_hash,expires_at) VALUES($1,$2,$3,'write','settings',$4,now()+interval '30 days')")
                .bind(uuid::Uuid::new_v4()).bind(actor).bind(label).bind(hash).execute(&pool).await?;
        }
        sqlx::query("UPDATE git_connections SET revoked_at=now() WHERE label='Revoked Git'").execute(&pool).await?;
        let app = crate::router(state.clone());
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let (status, mut account) = browser_get(&app, "/api/v1/github/account", &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{account}");
        let (status, connections) = browser_get(&app, "/api/v1/git-connections", &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{connections}");
        assert_eq!(account["account"]["login"], "owner-login", "{account}");
        assert_eq!(connections["connections"].as_array().map(Vec::len), Some(2), "{connections}");
        assert!(account.get("githubWaitingAuthorizations").is_some(), "{account}");
        account.as_object_mut().unwrap().remove("githubWaitingAuthorizations");
        let mut connections = connections;
        connections["connections"].as_array_mut().unwrap().retain(|connection| connection["status"] != "revoked");
        assert_eq!(connections["connections"][0]["label"], "Laptop Git", "the page lists live connections only");
        account["gitConnections"] = connections;

        let connection = WebSearchAgent::new(&state, &owner);
        for query in ["github", "git", "github%20account", "git%20connections"] {
            let found = connection.call("search", &format!("settings/personal?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], "source", "{query}: {found}");
            assert!(found["items"][0].get("value").is_none(), "{found}");
        }
        let entry = connection.call("read", "settings/personal/source", None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        assert_eq!(entry["url"], crate::system_mcp::links::SettingsPage::PersonalSource.url(state.config.origin()));
        assert!(entry.get("changes").is_none(), "{entry}");
        assert_eq!(entry["value"], account);
        let answer = entry.to_string();
        assert!(!answer.contains("Other person's Git") && !answer.contains("Revoked Git") && !answer.contains("fixture-hash"), "{entry}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_organization_settings_bind_the_connections_organization() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_organization_settings", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("organization-browser-fixture".into());
        let owner = member(&state, "Organization owner").await?;
        let other = member(&state, "Other organization").await?;
        assert_ne!(owner.org_id, other.org_id);
        let (home, elsewhere) = (owner.org_id.to_string(), other.org_id.to_string());
        let key = "settings/organization/units";
        let search = "settings/organization?q=business%20units";
        let app = crate::router(state.clone());
        for (org, name) in [(owner.org_id, "Home unit"), (other.org_id, "Other unit")] {
            let unit = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO business_units(id,org_id,name) VALUES($1,$2,$3)").bind(unit).bind(org).bind(name).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'business_unit',$3)")
                .bind(unit).bind(org).bind(owner.actor_id).execute(&pool).await?;
        }

        // The owner also manages the other organization, so only the binding keeps calls home.
        seed_org_manager(&pool, other.org_id).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(other.org_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Organization manager'")
            .bind(uuid::Uuid::new_v4()).bind(other.org_id).bind(owner.actor_id).execute(&pool).await?;
        for org in [owner.org_id, other.org_id] {
            state.authz.check(owner.actor_id, org, org, "manage_org").await?;
        }

        let connection = WebSearchAgent::new(&state, &owner);
        let entry = connection.call("read", key, None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        assert!(entry["value"].to_string().contains("Home unit") && !entry["value"].to_string().contains("Other unit"), "{entry}");
        let found = connection.call("search", search, None).await?;
        assert_eq!(found["items"][0]["key"], "units");
        assert!(!found.to_string().contains(&elsewhere), "{found}");
        let named = connection.call("read", &format!("{key}?organization={elsewhere}"), None).await?;
        assert_eq!(named["error"]["code"], "invalid_input", "{named}");
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let page = |org: &str| format!("/api/v1/admin/organizations/{org}");
        let (status, browser) = browser_get(&app, &page(&home), &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        assert_eq!(browser["units"], entry["value"]["units"]);

        let other_connection = WebSearchAgent::new(&state, &other);
        let other_entry = other_connection.call("read", key, None).await?;
        assert!(other_entry["value"].to_string().contains("Other unit") && !other_entry["value"].to_string().contains("Home unit"), "{other_entry}");
        let other_cookie = smoke_browser_session(&state, other.actor_id).await?;
        assert_ne!(browser_get(&app, &page(&home), &other_cookie).await?.0.as_u16(), 200);

        let viewer = viewer(&state, &owner, "Organization viewer").await?;
        assert!(state.authz.check(viewer.actor_id, owner.org_id, owner.org_id, "manage_org").await.is_err());
        let reader = WebSearchAgent::new(&state, &viewer);
        assert_eq!(reader.call("search", search, None).await?["items"], json!([]));
        assert_eq!(reader.call("read", key, None).await?["error"]["code"], "not_found");
        let viewer_cookie = smoke_browser_session(&state, viewer.actor_id).await?;
        assert_ne!(browser_get(&app, &page(&home), &viewer_cookie).await?.0.as_u16(), 200);

        sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1").bind(owner.id).execute(&pool).await?;
        let revoked = connection.call("read", key, None).await?;
        assert_eq!(revoked["error"]["code"], "unauthorized", "{revoked}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_project_rename_keeps_its_slug_and_refuses_taken_names() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_project_rename", |pool| async move {
        use crate::settings::tests::{browser_send, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("rename-fixture".into());
        let owner = member(&state, "Rename owner").await?;
        let reader = viewer(&state, &owner, "Rename viewer").await?;
        let (app, project) = (crate::router(state.clone()), owner.project_id);
        let admin = format!("/api/v1/admin/organizations/{}/projects", owner.org_id);
        let route = format!("{admin}/{project}");
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let reader_cookie = smoke_browser_session(&state, reader.actor_id).await?;
        let send = |method: &'static str, path: String, cookie: String, body: Value| {
            let (app, state) = (app.clone(), state.clone());
            async move { browser_send(&app, &state, method, &path, &cookie, body).await }
        };
        let stored = || { let pool = pool.clone(); async move {
            anyhow::Ok(sqlx::query_as::<_, (String, String, i64)>("SELECT p.name,p.slug,r.version FROM projects p JOIN resources r ON r.id=p.id WHERE p.id=$1").bind(project).fetch_one(&pool).await?)
        } };
        let before = stored().await?;
        for name in ["Taken", "Old"] {
            let (status, made) = send("POST", admin.clone(), cookie.clone(), json!({"name": name})).await?;
            assert_eq!(status.as_u16(), 200, "{made}");
        }
        sqlx::query("UPDATE projects SET archived_at=now() WHERE org_id=$1 AND name='Old'").bind(owner.org_id).execute(&pool).await?;
        sqlx::query("UPDATE projects SET slug='plain-slug' WHERE org_id=$1 AND name='Taken'").bind(owner.org_id).execute(&pool).await?;

        // Creating and renaming refuse the same names.
        for name in [" tAKEN ", "Plain-Slug"] {
            let (status, refused) = send("POST", admin.clone(), cookie.clone(), json!({"name": name})).await?;
            assert_eq!(status.as_u16(), 400, "{name}: {refused}");
        }
        let version = before.2;
        for (who, name, sent, code) in [
            (&reader_cookie, "Renamed".to_owned(), version, 403),
            (&cookie, "  ".into(), version, 400),
            (&cookie, "a".repeat(201), version, 400),
            (&cookie, " tAKEN ".into(), version, 400),
            (&cookie, "Plain-Slug".into(), version, 400),
            (&cookie, "Renamed".into(), version + 1, 409),
        ] {
            let (status, refused) = send("PUT", route.clone(), who.clone(), json!({"name": name, "expectedVersion": sent})).await?;
            assert_eq!(status.as_u16(), code, "{name:?} {sent}: {refused}");
        }
        assert_eq!(stored().await?, before);

        // An archived project's name is free, and a project may change its own name's case.
        for (offset, name) in [(0, " Old "), (1, "OLD")] {
            let (status, renamed) = send("PUT", route.clone(), cookie.clone(), json!({"name": name, "expectedVersion": version + offset})).await?;
            assert_eq!(status.as_u16(), 200, "{renamed}");
            assert_eq!(stored().await?, (name.trim().to_owned(), before.1.clone(), version + offset + 1));
        }

        // An agent makes the same change from the Projects page's read.
        const RENAME: &str = "settings/organization/projects/rename";
        let agent = WebSearchAgent::new(&state, &owner);
        // A connection that covers every project makes it; one that misses a project leaves it to the person.
        let missing = agent.call("update", RENAME, Some(&json!({"resource": project, "name": "Agent name", "expectedVersion": version + 2}).to_string())).await?;
        assert!(missing.get("error").is_some(), "{missing}");
        sqlx::query("UPDATE projects SET archived_at=now() WHERE org_id=$1 AND name='Taken'").bind(owner.org_id).execute(&pool).await?;
        let page = agent.call("read", "settings/organization/projects", None).await?;
        let shown = page["value"]["projects"].as_array().into_iter().flatten().find(|item| item["id"] == json!(project)).cloned().unwrap_or_default();
        assert_eq!(shown["name"], "OLD", "{page}");
        let form = |id: uuid::Uuid, name: &str, version: &Value| json!({"resource": id, "name": name, "expectedVersion": version}).to_string();
        for (id, name, version, code) in [
            (project, " ", &shown["version"], "invalid_input"),
            (project, "Agent name", &json!(version), "conflict"),
            (uuid::Uuid::new_v4(), "Agent name", &shown["version"], "conflict"),
        ] {
            let refused = agent.call("update", RENAME, Some(&form(id, name, version))).await?;
            assert_eq!(refused["error"]["code"], code, "{name:?}: {refused}");
        }
        let sent = form(project, "Agent name", &shown["version"]);
        let refused = WebSearchAgent::new(&state, &reader).call("update", RENAME, Some(&sent)).await?;
        assert!(refused.get("error").is_some(), "{refused}");
        assert_eq!(stored().await?.0, "OLD");
        let renamed = agent.call("update", RENAME, Some(&sent)).await?;
        assert_eq!(renamed["changed"], true, "{renamed}");
        assert!(renamed["answer"]["projects"].to_string().contains("Agent name"), "{renamed}");
        assert_eq!(renamed["receipt"], json!({"previousName": "OLD", "name": "Agent name"}), "{renamed}");
        assert!(renamed["url"].as_str().is_some_and(|url| url.contains(&format!("/#settings/projects/{project}/"))), "{renamed}");
        let recorded: Value = sqlx::query_scalar("SELECT data FROM audit_events WHERE resource_id=$1 AND action='organization.rename' ORDER BY (data->>'version')::bigint DESC LIMIT 1").bind(project).fetch_one(&pool).await?;
        assert_eq!((&recorded["previousName"], &recorded["name"]), (&json!("OLD"), &json!("Agent name")));
        assert_eq!(stored().await?, ("Agent name".to_owned(), before.1, version + 3));

        // An archived project has no Settings page of its own, so its link is the Projects page.
        let archived = page["value"]["projects"].as_array().into_iter().flatten().find(|item| item["name"] == "Old").cloned().unwrap_or_default();
        let sent = json!({"resource": archived["id"], "name": "Older", "expectedVersion": archived["version"]}).to_string();
        let renamed = agent.call("update", RENAME, Some(&sent)).await?;
        assert_eq!(renamed["receipt"], json!({"previousName": "Old", "name": "Older"}), "{renamed}");
        assert!(renamed["url"].as_str().is_some_and(|url| url.ends_with(&format!("/#settings/projects?organization={}", owner.org_id))), "{renamed}");

        // Creating by a name in other letters returns the project that has it, as it is named.
        let existing = agent.call("create", "source/project", Some("AGENT NAME")).await?;
        assert_eq!((&existing["created"], &existing["name"], &existing["id"]), (&json!(false), &json!("Agent name"), &json!(project)), "{existing}");

        // The link holds when the page can't be read again after the rename: first a project the
        // connection doesn't cover is restored meanwhile, then the person loses access.
        sqlx::raw_sql(&format!("CREATE FUNCTION close_projects() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF NEW.name='Closed' THEN UPDATE projects SET archived_at=NULL WHERE name='Taken';
            ELSE DELETE FROM authz_grants WHERE subject_id='{}'; END IF; RETURN NULL; END $$;
            CREATE TRIGGER close_projects AFTER UPDATE OF name ON projects FOR EACH ROW EXECUTE FUNCTION close_projects()", owner.actor_id)).execute(&pool).await?;
        for name in ["Closed", "Unreadable"] {
            sqlx::query("UPDATE projects SET archived_at=now() WHERE name='Taken'").execute(&pool).await?;
            let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1::uuid").bind(archived["id"].as_str()).fetch_one(&pool).await?;
            let renamed = agent.call("update", RENAME, Some(&json!({"resource": archived["id"], "name": name, "expectedVersion": version}).to_string())).await?;
            assert_eq!((&renamed["changed"], &renamed["answer"]), (&json!(true), &json!(null)), "{renamed}");
            assert_eq!(renamed["receipt"]["name"], name, "{renamed}");
            assert!(renamed["url"].as_str().is_some_and(|url| url.ends_with(&format!("/#settings/projects?organization={}", owner.org_id))), "{renamed}");
        }
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_archiving_a_project_keeps_its_work_and_one_project_live() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_project_archive", |pool| async move {
        use crate::settings::tests::{browser_get, browser_send, smoke_browser_session};
        use events::tests::{member, state_for, work};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("archive-fixture".into());
        let owner = member(&state, "Archive owner").await?;
        let reader = viewer(&state, &owner, "Archive viewer").await?;
        let (app, home) = (crate::router(state.clone()), owner.project_id);
        let admin = format!("/api/v1/admin/organizations/{}/projects", owner.org_id);
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let reader_cookie = smoke_browser_session(&state, reader.actor_id).await?;
        let archive = |project: uuid::Uuid, cookie: &str, archived: bool| {
            let (app, state, cookie) = (app.clone(), state.clone(), cookie.to_owned());
            let path = format!("{admin}/{project}/archived");
            async move { browser_send(&app, &state, "PUT", &path, &cookie, json!({"archived": archived})).await }
        };
        let live = || { let pool = pool.clone(); async move {
            anyhow::Ok(sqlx::query_scalar::<_, String>("SELECT name FROM projects WHERE archived_at IS NULL ORDER BY name").fetch_all(&pool).await?)
        } };

        // The only live project stays live.
        let (status, refused) = archive(home, &cookie, true).await?;
        assert_eq!(status.as_u16(), 400, "{refused}");
        assert!(refused.to_string().contains("only live project"), "{refused}");
        assert_eq!(live().await?, ["Events"]);

        let (status, made) = browser_send(&app, &state, "POST", &admin, &cookie, json!({"name": "Spare"})).await?;
        assert_eq!(status.as_u16(), 200, "{made}");
        let spare: uuid::Uuid = made["id"].as_str().unwrap().parse()?;
        let (thread, _) = work(&pool, &Grant { project_id: spare, ..owner.clone() }).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'document',$4)")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).bind(spare).bind(owner.actor_id).execute(&pool).await?;
        // The project's slug, threads, documents and grants, which an archive leaves as they are.
        let kept = || { let pool = pool.clone(); async move {
            anyhow::Ok(sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('slug',(SELECT slug FROM projects WHERE id=$1),'resources',(SELECT jsonb_agg(to_jsonb(r) ORDER BY r.id) FROM resources r WHERE r.project_id=$1),'threads',(SELECT jsonb_agg(to_jsonb(t) ORDER BY t.id) FROM workspace_threads t),'grants',(SELECT jsonb_agg(to_jsonb(g) ORDER BY g.id) FROM authz_grants g))").bind(spare).fetch_one(&pool).await?)
        } };
        let before = kept().await?;

        for archived in [true, false] {
            let (status, refused) = archive(spare, &reader_cookie, archived).await?;
            assert_eq!(status.as_u16(), 403, "{refused}");
        }
        assert_eq!(archive(uuid::Uuid::new_v4(), &cookie, true).await?.0.as_u16(), 404);
        assert_eq!(live().await?, ["Events", "Spare"]);

        // Archiving again changes nothing and is recorded once.
        for _ in 0..2 {
            let (status, archived) = archive(spare, &cookie, true).await?;
            assert_eq!((status.as_u16(), &archived["archived"]), (200, &json!(true)), "{archived}");
        }
        let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='project.archive'").bind(spare).fetch_one(&pool).await?;
        assert_eq!(recorded, 1);
        assert_eq!(live().await?, ["Events"]);
        assert_eq!(kept().await?, before);
        let (status, opened) = browser_get(&app, &format!("/api/v1/threads/{thread}"), &cookie).await?;
        assert_eq!(status.as_u16(), 200, "the thread's link still opens: {opened}");
        assert_eq!(archive(home, &cookie, true).await?.0.as_u16(), 400, "an archived project doesn't count as live");

        // A name taken meanwhile keeps the project archived until one of the two is renamed.
        let (status, taken) = browser_send(&app, &state, "POST", &admin, &cookie, json!({"name": "spare"})).await?;
        assert_eq!(status.as_u16(), 200, "{taken}");
        assert_eq!(archive(spare, &cookie, false).await?.0.as_u16(), 400);
        let taken: uuid::Uuid = taken["id"].as_str().unwrap().parse()?;
        assert_eq!(archive(taken, &cookie, true).await?.0.as_u16(), 200);
        assert_eq!(archive(spare, &cookie, false).await?.0.as_u16(), 200);
        assert_eq!(live().await?, ["Events", "Spare"]);
        assert_eq!(kept().await?, before);

        // An agent makes the same changes from the Projects page's read.
        const PAGE: &str = "settings/organization/projects";
        let agent = WebSearchAgent::new(&state, &owner);
        let change = |name: &'static str, project: uuid::Uuid| {
            let agent = &agent;
            async move { agent.call("update", &format!("{PAGE}/{name}"), Some(&json!({"resource": project}).to_string())).await }
        };
        let missing = change("archive", spare).await?;
        assert!(missing.get("error").is_some(), "a connection that misses a project leaves it to the person: {missing}");
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(owner.id).bind(owner.org_id).bind(spare).execute(&pool).await?;
        let own = change("archive", home).await?;
        assert_eq!(own["error"]["code"], "invalid_input", "{own}");
        assert!(own.to_string().contains("end the connection"), "{own}");
        // Naming another covered project in the path doesn't hide which project the connection signs in through.
        let through = format!("projects/{spare}/{PAGE}/archive");
        let own = agent.call("update", &through, Some(&json!({"resource": home}).to_string())).await?;
        assert!(own.to_string().contains("end the connection"), "{own}");
        let archived = agent.call("update", &through, Some(&json!({"resource": spare}).to_string())).await?;
        assert_eq!(archived["receipt"]["archived"], true, "{archived}");
        assert_eq!(change("restore", spare).await?["changed"], true);
        let refused = WebSearchAgent::new(&state, &reader).call("update", &format!("{PAGE}/archive"), Some(&json!({"resource": spare}).to_string())).await?;
        assert!(refused.get("error").is_some(), "{refused}");
        assert_eq!(live().await?, ["Events", "Spare"]);
        let archived = change("archive", spare).await?;
        assert_eq!((&archived["changed"], &archived["receipt"]), (&json!(true), &json!({"name": "Spare", "archived": true})), "{archived}");
        assert_eq!(live().await?, ["Events"]);
        let page = agent.call("read", PAGE, None).await?;
        assert_eq!(page["changes"], json!(["projects/rename", "projects/restore"]), "the only live project offers no archive: {page}");
        assert!(change("archive", home).await?.get("error").is_some());
        let restored = change("restore", spare).await?;
        assert_eq!((&restored["changed"], &restored["receipt"]), (&json!(true), &json!({"name": "Spare", "archived": false})), "{restored}");
        assert_eq!(live().await?, ["Events", "Spare"]);
        assert_eq!(kept().await?, before);

        // A connection whose home project is archived keeps its webhook for the restore, and loses it once revoked.
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin) VALUES('sub_00000000000000000000000000000001',$1,$2,'{}','http://127.0.0.1:1/hook',$3,'studio')")
            .bind(owner.id).bind(events::MESSAGE_UPDATED).bind(format!("whsec_{}", "A".repeat(44))).execute(&pool).await?;
        studio_core::column_seal::backfill(&pool, None).await?;
        let reach = || { let (pool, owner) = (pool.clone(), owner.clone()); async move { crate::team_messages::message_delivery(&pool, &owner).await } };
        assert_eq!(reach().await?["member"], "receiving");
        let swept = || { let (state, pool) = (state.clone(), pool.clone()); async move {
            events::tests::sweep_and_settle(&state).await?;
            anyhow::Ok(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_event_subscriptions WHERE id='sub_00000000000000000000000000000001'").fetch_one(&pool).await?)
        } };
        assert_eq!(archive(home, &cookie, true).await?.0.as_u16(), 200);
        assert_eq!(swept().await?, 1);
        assert_eq!(reach().await?["member"], "none", "a waiting webhook is nobody's way to be reached");
        assert_eq!(archive(home, &cookie, false).await?.0.as_u16(), 200);
        assert_eq!(reach().await?["member"], "receiving");
        sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1").bind(owner.id).execute(&pool).await?;
        assert_eq!(swept().await?, 0);
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_organization_admin_settings_show_their_part_of_the_overview() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("mcp_organization_admin", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("admin-browser-fixture".into());
        let owner = member(&state, "Admin owner").await?;
        let (unit, group, role) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        sqlx::query("INSERT INTO business_units(id,org_id,name) VALUES($1,$2,'Platform unit')")
            .bind(unit).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'business_unit',$3)")
            .bind(unit).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Reviewers group')")
            .bind(group).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(owner.org_id).bind(group).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Release reader',ARRAY['read'])")
            .bind(role).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'test.overview_event','{}')")
            .bind(owner.org_id).bind(owner.actor_id).bind(owner.project_id).execute(&pool).await?;
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let app = crate::router(state.clone());
        let overview = format!("/api/v1/admin/organizations/{}", owner.org_id);
        let (status, browser) = browser_get(&app, &overview, &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        assert!(browser["members"].as_array().is_some_and(|members| !members.is_empty()), "{browser}");
        assert!(browser["resources"].is_array(), "{browser}");
        let connection = WebSearchAgent::new(&state, &owner);
        let project = owner.project_id.to_string();
        let pages = [
            ("units", "business%20units", &["units"][..], "Platform unit"),
            ("projects", "projects", &["projects", "units", "repositories", "repositoriesUnavailable"][..], project.as_str()),
            ("groups", "groups", &["groups"][..], "Reviewers group"),
            ("roles", "roles", &["tiers", "roles", "actions"][..], "Release reader"),
            ("activity", "audit", &["audit"][..], "test.overview_event"),
        ];
        for (page, query, fields, shown) in pages {
            let found = connection.call("search", &format!("settings/organization?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], page, "{query}: {found}");
            let entry = connection.call("read", &format!("settings/organization/{page}"), None).await?;
            assert_eq!(entry["state"], "readable", "{entry}");
            let (_, browser) = browser_get(&app, &overview, &cookie).await?;
            let mut expected: serde_json::Map<String, Value> = fields.iter().map(|field| (field.to_string(), browser[*field].clone())).collect();
            if page == "roles" {
                let actions = expected["actions"].as_array_mut().unwrap();
                for admin_only in ["manage_access", "manage_org", "delegate"] {
                    assert!(actions.contains(&json!(admin_only)), "{admin_only}");
                }
                actions.retain(|action| !["manage_access", "manage_org", "delegate"].contains(&action.as_str().unwrap()));
                assert!(actions.contains(&json!("read")));
            }
            assert_eq!(entry["value"], Value::Object(expected), "{page}");
            assert!(entry.to_string().contains(shown), "{page}: {entry}");
            for withheld in ["members", "resources", "actorId", "memberCount"] {
                assert!(entry["value"].get(withheld).is_none(), "{page} shows {withheld}");
            }
            assert_eq!(entry["url"], format!("{}/#settings/{page}?organization={}", state.config.origin().trim_end_matches('/'), owner.org_id));
            let changes = match page {
                "activity" => Value::Null,
                "projects" => json!(["projects/rename"]),
                "groups" => json!(["groups/add", "groups/add-member", "groups/remove-member"]),
                _ => json!([format!("{page}/add")]),
            };
            assert_eq!(entry.get("changes").cloned().unwrap_or(Value::Null), changes, "{entry}");
            let write = connection.call("update", &format!("settings/organization/{page}/create"), None).await?;
            assert_eq!(write["error"]["code"], "not_found", "{write}");
        }

        // Add business unit, group and role, as the pages' own forms do.
        let add = |page: &'static str, form: Value| {
            let connection = &connection;
            async move { connection.call("update", &format!("settings/organization/{page}/add"), Some(&form.to_string())).await }
        };
        let count = |sql: &'static str| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool).await?) } };
        for (page, form, code) in [
            ("units", json!({"name": "Agent unit", "parentId": uuid::Uuid::new_v4()}), "conflict"),
            ("units", json!({"name": "Agent unit"}), "invalid_input"),
            ("units", json!({"name": "Agent unit", "parentId": null, "slug": "chosen"}), "invalid_input"),
            ("roles", json!({"name": "Agent admin", "actions": ["manage_org"]}), "invalid_input"),
        ] {
            let refused = add(page, form.clone()).await?;
            assert_eq!(refused["error"]["code"], code, "{page} {form}: {refused}");
        }
        assert_eq!(count("SELECT count(*) FROM business_units").await?, 1);
        assert_eq!(count("SELECT count(*) FROM authz_roles WHERE name='Agent admin'").await?, 0);
        let unit_added = add("units", json!({"name": "Agent unit", "parentId": unit})).await?;
        assert_eq!(unit_added["changed"], true, "{unit_added}");
        assert!(unit_added["answer"]["units"].to_string().contains("Agent unit"), "{unit_added}");
        assert_eq!(count("SELECT count(*) FROM business_units WHERE name='Agent unit' AND parent_id IS NOT NULL").await?, 1);
        let replayed = add("units", json!({"name": "Agent unit", "parentId": unit})).await?;
        assert_eq!(replayed["error"]["code"], "conflict", "sending it again adds no second unit: {replayed}");
        assert_eq!(count("SELECT count(*) FROM business_units WHERE name='Agent unit'").await?, 1);
        assert_eq!(add("groups", json!({"name": "Agent group"})).await?["changed"], true);
        assert_eq!(add("groups", json!({"name": "Agent group"})).await?["error"]["code"], "conflict", "a group name already shown");
        assert_eq!(add("roles", json!({"name": "Agent reader", "actions": ["read"]})).await?["changed"], true);
        assert_eq!(count("SELECT count(*) FROM authz_groups WHERE name='Agent group'").await? + count("SELECT count(*) FROM authz_roles WHERE name='Agent reader'").await?, 2);

        let plain = WebSearchAgent::new(&state, &viewer(&state, &owner, "Admin viewer").await?);
        let refused = plain.call("update", "settings/organization/groups/add", Some(&json!({"name": "Viewer group"}).to_string())).await?;
        assert!(refused.get("error").is_some(), "{refused}");
        assert_eq!(count("SELECT count(*) FROM authz_groups WHERE name='Viewer group'").await?, 0);
        for (page, query, _, _) in pages {
            assert_eq!(plain.call("search", &format!("settings/organization?q={query}"), None).await?["items"], json!([]), "{page}");
            assert_eq!(plain.call("read", &format!("settings/organization/{page}"), None).await?["error"]["code"], "not_found", "{page}");
        }

        // People, Groups and Project access take access away as their pages do, but never from
        // the person the connection acts for.
        let other = viewer(&state, &owner, "Removable member").await?;
        let (org, project) = (owner.org_id, owner.project_id);
        let tier = |level: i16| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM authz_roles WHERE org_id=$1 AND tier=$2").bind(org).bind(level).fetch_one(&pool).await?) } };
        let give = |subject: uuid::Uuid, role: uuid::Uuid, source: &'static str| { let pool = pool.clone(); async move {
            let id = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow',$6)")
                .bind(id).bind(org).bind(project).bind(subject).bind(role).bind(source).execute(&pool).await?;
            anyhow::Ok(id)
        } };
        let (admin_tier, contributor) = (tier(3).await?, tier(2).await?);
        let own_project_role = give(owner.actor_id, admin_tier, "role").await?;
        let other_project_role = give(other.actor_id, contributor, "role").await?;
        let own_reader = give(owner.actor_id, role, "explicit").await?;
        let other_reader = give(other.actor_id, role, "explicit").await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(org).bind(group).bind(other.actor_id).execute(&pool).await?;
        let change = |key: &'static str, form: Value| {
            let connection = &connection;
            async move { connection.call("update", key, Some(&form.to_string())).await }
        };
        let granted = |id: uuid::Uuid| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM authz_grants WHERE id=$1)").bind(id).fetch_one(&pool).await?) } };
        let active = |user: uuid::Uuid| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, bool>("SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).fetch_one(&pool).await?) } };
        let in_group = |user: uuid::Uuid| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM authz_group_members WHERE group_id=$1 AND user_id=$2)").bind(group).bind(user).fetch_one(&pool).await?) } };
        let people = connection.call("read", "settings/organization/people", None).await?;
        assert_eq!(people["value"]["projects"], json!([{"id": project, "name": "Events"}]), "{people}");
        assert_eq!(people["changes"], json!(["people/suspend", "people/set-workspace-role", "people/set-project-role", "people/remove-project-role"]), "{people}");
        let access = connection.call("read", "settings/project/access", None).await?;
        assert_eq!(access["changes"], json!(["access/share", "access/inheritance", "access/move", "access/revoke"]), "{access}");
        for (key, form) in [
            ("settings/organization/people/suspend", json!({"member": owner.actor_id})),
            ("settings/organization/people/remove-project-role", json!({"grant": own_project_role})),
            ("settings/organization/groups/remove-member", json!({"group": group, "userId": owner.actor_id})),
            ("settings/project/access/revoke", json!({"grant": own_reader})),
        ] {
            let refused = change(key, form.clone()).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{key} {form}: {refused}");
            assert!(refused.to_string().contains("This would change your own access."), "{refused}");
        }
        assert!(active(owner.actor_id).await? && in_group(owner.actor_id).await?);
        assert!(granted(own_project_role).await? && granted(own_reader).await?);
        for (key, form, code) in [
            ("settings/organization/people/remove-project-role", json!({"grant": uuid::Uuid::new_v4()}), "conflict"),
            ("settings/organization/groups/remove-member", json!({"group": uuid::Uuid::new_v4(), "userId": other.actor_id}), "conflict"),
            ("settings/organization/groups/remove-member", json!({"group": group}), "invalid_input"),
            ("settings/organization/groups/remove-member", json!({"group": group, "userId": other.actor_id, "remove": false}), "invalid_input"),
            ("settings/project/access/revoke", json!({"grant": own_project_role, "depth": 1}), "invalid_input"),
        ] {
            let refused = change(key, form.clone()).await?;
            assert_eq!(refused["error"]["code"], code, "{key} {form}: {refused}");
        }
        assert!(in_group(other.actor_id).await?);
        let removed = change("settings/organization/groups/remove-member", json!({"group": group, "userId": other.actor_id})).await?;
        assert_eq!(removed["changed"], true, "{removed}");
        assert!(!in_group(other.actor_id).await?);
        assert_eq!(change("settings/organization/people/remove-project-role", json!({"grant": other_project_role})).await?["changed"], true);
        assert!(!granted(other_project_role).await?);
        assert_eq!(change("settings/project/access/revoke", json!({"grant": other_reader})).await?["changed"], true);
        assert!(!granted(other_reader).await?);
        // An inherited row has no Revoke on the project's page; a group's grant does, even for
        // a group the person belongs to.
        let inherited = sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM authz_grants WHERE org_id=$1 AND resource_id=$1 AND subject_type='user' AND subject_id=$2 LIMIT 1")
            .bind(org).bind(owner.actor_id).fetch_one(&pool).await?;
        assert_eq!(change("settings/project/access/revoke", json!({"grant": inherited})).await?["error"]["code"], "conflict");
        assert!(granted(inherited).await?);
        let group_reader = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'group',$4,$5,'allow','explicit')")
            .bind(group_reader).bind(org).bind(project).bind(group).bind(role).execute(&pool).await?;
        assert_eq!(change("settings/project/access/revoke", json!({"grant": group_reader})).await?["changed"], true);
        assert!(!granted(group_reader).await?);
        let suspended = change("settings/organization/people/suspend", json!({"member": other.actor_id})).await?;
        assert_eq!(suspended["changed"], true, "{suspended}");
        assert!(!active(other.actor_id).await?);
        let again = change("settings/organization/people/suspend", json!({"member": other.actor_id})).await?;
        assert_eq!(again["error"]["code"], "conflict", "a suspended member shows no Suspend: {again}");

        // Restoring, roles, group members and sharing give access as the pages do, and never to
        // the person the connection acts for.
        assert_eq!(change("settings/organization/people/restore", json!({"member": other.actor_id})).await?["changed"], true);
        assert!(active(other.actor_id).await?);
        let read_only = tier(1).await?;
        sqlx::query("DELETE FROM authz_group_members WHERE group_id=$1 AND user_id=$2").bind(group).bind(owner.actor_id).execute(&pool).await?;
        let role_grants = |user: uuid::Uuid, resource: uuid::Uuid, role_id: uuid::Uuid| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND resource_id=$3 AND role_id=$4 AND source='role'").bind(org).bind(user).bind(resource).bind(role_id).fetch_one(&pool).await?) } };
        for (key, form) in [
            ("settings/organization/people/set-workspace-role", json!({"subjectId": owner.actor_id, "roleId": contributor})),
            ("settings/organization/people/set-project-role", json!({"resourceId": project, "subjectId": owner.actor_id, "roleId": read_only})),
            ("settings/organization/groups/add-member", json!({"group": group, "userId": owner.actor_id})),
            ("settings/project/access/share", json!({"subjectType": "user", "subjectId": owner.actor_id, "roleId": role, "effect": "deny", "delegable": false, "expiresAt": null})),
        ] {
            let refused = change(key, form.clone()).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{key} {form}: {refused}");
            assert!(refused.to_string().contains("This would change your own access."), "{refused}");
        }
        assert_eq!(role_grants(owner.actor_id, org, contributor).await? + role_grants(owner.actor_id, project, read_only).await?, 0);
        let shouted = change("settings/organization/groups/add-member", json!({"group": group, "userId": owner.actor_id.to_string().to_uppercase()})).await?;
        assert!(shouted.get("error").is_some(), "an id written differently is still the person: {shouted}");
        assert!(!in_group(owner.actor_id).await?);
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)").bind(org).bind(group).bind(owner.actor_id).execute(&pool).await?;
        for (key, form) in [
            ("settings/organization/people/set-workspace-role", json!({"subjectId": other.actor_id, "roleId": uuid::Uuid::new_v4()})),
            ("settings/organization/people/set-project-role", json!({"resourceId": uuid::Uuid::new_v4(), "subjectId": other.actor_id, "roleId": read_only})),
            ("settings/organization/groups/add-member", json!({"group": uuid::Uuid::new_v4(), "userId": other.actor_id})),
            ("settings/project/access/share", json!({"subjectType": "user", "subjectId": other.actor_id, "roleId": contributor, "effect": "deny", "delegable": false, "expiresAt": null})),
        ] {
            let refused = change(key, form.clone()).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{key} {form}: {refused}");
        }
        assert_eq!(change("settings/organization/people/set-workspace-role", json!({"subjectId": other.actor_id, "roleId": contributor})).await?["changed"], true);
        assert_eq!(role_grants(other.actor_id, org, contributor).await?, 1);
        assert_eq!(change("settings/organization/people/set-project-role", json!({"resourceId": project, "subjectId": other.actor_id, "roleId": read_only})).await?["changed"], true);
        assert_eq!(role_grants(other.actor_id, project, read_only).await?, 1);
        // Where the account site sets the role, choosing that role removes the one set here.
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','tenant_identity')")
            .bind(uuid::Uuid::new_v4()).bind(org).bind(other.actor_id).bind(admin_tier).execute(&pool).await?;
        let refused = change("settings/organization/people/set-workspace-role", json!({"subjectId": other.actor_id, "roleId": admin_tier})).await?;
        assert_eq!(refused["error"]["code"], "conflict", "{refused}");
        let set_here = sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM authz_grants WHERE org_id=$1 AND resource_id=$1 AND subject_id=$2 AND source='role'").bind(org).bind(other.actor_id).fetch_one(&pool).await?;
        assert_eq!(change("settings/organization/people/reset-workspace-role", json!({"grant": set_here})).await?["changed"], true);
        assert!(!granted(set_here).await?);
        assert_eq!(change("settings/organization/groups/add-member", json!({"group": group, "userId": other.actor_id})).await?["changed"], true);
        assert!(in_group(other.actor_id).await?);
        let shared = change("settings/project/access/share", json!({"subjectType": "user", "subjectId": other.actor_id, "roleId": role, "effect": "deny", "delegable": false, "expiresAt": null})).await?;
        assert_eq!(shared["changed"], true, "{shared}");
        let repeated = change("settings/project/access/share", json!({"subjectType": "user", "subjectId": other.actor_id, "roleId": role, "effect": "deny", "delegable": false, "expiresAt": null})).await?;
        assert_eq!(repeated["error"]["code"], "conflict", "the page shows that grant already: {repeated}");
        let group_shared = change("settings/project/access/share", json!({"subjectType": "group", "subjectId": group, "roleId": role, "effect": "allow", "delegable": false, "expiresAt": null})).await?;
        assert_eq!(group_shared["changed"], true, "a group the person belongs to is ordinary work: {group_shared}");
        let explicit = |subject: uuid::Uuid| { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3 AND role_id=$4").bind(org).bind(project).bind(subject).bind(role).fetch_one(&pool).await?) } };
        assert_eq!(explicit(other.actor_id).await? + explicit(group).await?, 2);
        // An access request's grant goes through the setting at the message project's path, and
        // the setting answers with the saved grant. The older grants path saves the same grant.
        let requester = viewer(&state, &owner, "Access requester").await?;
        let requested = || { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3 AND role_id=$4").bind(org).bind(project).bind(requester.actor_id).bind(role).fetch_all(&pool).await?) } };
        let form = json!({"subjectType": "user", "subjectId": requester.actor_id, "roleId": role, "effect": "allow", "delegable": false, "expiresAt": null});
        let shared = connection.call("update", &format!("projects/{project}/settings/project/access/share"), Some(&form.to_string())).await?;
        assert_eq!(shared["changed"], true, "{shared}");
        let [saved] = requested().await?[..] else { panic!("one grant: {shared}") };
        assert!(shared["answer"]["access"]["grants"].as_array().unwrap().iter().any(|grant| grant["id"] == json!(saved)), "{shared}");
        assert_eq!(change("settings/project/access/revoke", json!({"grant": saved})).await?["changed"], true);
        let older = connection.call("create", &format!("projects/{project}/grants?role={role}&member={}&resource={project}", requester.actor_id), None).await?;
        let [again] = requested().await?[..] else { panic!("one grant: {older}") };
        assert_eq!(older["grantId"], json!(again), "{older}");

        // Making the project private is refused while the person reaches it only through what
        // its parents give.
        sqlx::query("DELETE FROM authz_grants WHERE id=ANY($1)").bind(vec![own_project_role, own_reader]).execute(&pool).await?;
        let private = || { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, bool>("SELECT private FROM resources WHERE id=$1").bind(project).fetch_one(&pool).await?) } };
        let refused = change("settings/project/access/inheritance", json!({"private": true})).await?;
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        assert!(refused.to_string().contains("Making this private would remove your own access to it."), "{refused}");
        assert!(!private().await?);
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source,expires_at) VALUES($1,$2,$3,'user',$4,$5,'allow','explicit',now()-interval '1 hour')")
            .bind(uuid::Uuid::new_v4()).bind(org).bind(project).bind(owner.actor_id).bind(admin_tier).execute(&pool).await?;
        let expired = change("settings/project/access/inheritance", json!({"private": true})).await?;
        assert_eq!(expired["error"]["code"], "invalid_input", "an expired grant keeps nothing: {expired}");
        assert!(!private().await?);
        assert_eq!(change("settings/project/access/inheritance", json!({"private": false})).await?["error"]["code"], "conflict", "it already inherits");
        give(owner.actor_id, admin_tier, "role").await?;
        assert_eq!(change("settings/project/access/inheritance", json!({"private": true})).await?["changed"], true);
        assert!(private().await?);
        assert_eq!(change("settings/project/access/inheritance", json!({"private": false})).await?["changed"], true);
        assert!(!private().await?);
        let parent = || { let pool = pool.clone(); async move { anyhow::Ok(sqlx::query_scalar::<_, uuid::Uuid>("SELECT parent_id FROM resources WHERE id=$1").bind(project).fetch_one(&pool).await?) } };
        assert_eq!(change("settings/project/access/move", json!({"parentId": project})).await?["error"]["code"], "conflict");
        assert_eq!(change("settings/project/access/move", json!({"parentId": unit})).await?["changed"], true);
        assert_eq!(parent().await?, unit);
        assert_eq!(change("settings/project/access/move", json!({"parentId": org})).await?["changed"], true);
        assert_eq!(parent().await?, org);
        assert_eq!(change("settings/project/access/move", json!({"parentId": org})).await?["error"]["code"], "conflict", "it is there already");

        // A connection limited to some projects still sees the pages that name no project.
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Uncovered admin project','uncovered-admin')")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
        // A group's grants can reach any project, so only a connection covering them all removes
        // someone from one.
        let plain_id = sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM users WHERE name='Admin viewer'").fetch_one(&pool).await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(org).bind(group).bind(plain_id).execute(&pool).await?;
        let narrow_groups = connection.call("read", "settings/organization/groups", None).await?;
        assert_eq!(narrow_groups["changes"], json!(["groups/add"]), "{narrow_groups}");
        let refused = change("settings/organization/groups/remove-member", json!({"group": group, "userId": plain_id})).await?;
        assert_eq!(refused["error"]["code"], "forbidden", "{refused}");
        assert!(in_group(plain_id).await?);
        sqlx::query("DELETE FROM authz_group_members WHERE group_id=$1 AND user_id=$2").bind(group).bind(plain_id).execute(&pool).await?;
        let refused = change("settings/organization/groups/add-member", json!({"group": group, "userId": plain_id})).await?;
        assert_eq!(refused["error"]["code"], "forbidden", "{refused}");
        assert!(!in_group(plain_id).await?);
        for (page, state_now) in [("units", "readable"), ("groups", "readable"), ("roles", "readable"), ("projects", "needs_person"), ("activity", "needs_person")] {
            let entry = connection.call("read", &format!("settings/organization/{page}"), None).await?;
            assert_eq!(entry["state"], state_now, "{page}: {entry}");
            if state_now == "needs_person" {
                assert!(entry.get("value").is_none(), "{entry}");
                assert!(!entry.to_string().contains("Uncovered admin project"), "{entry}");
            }
        }
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_organization_people_and_sign_in_settings_show_their_reads() -> anyhow::Result<()>
{
    const CHILD: &str = "STUDIO_PEOPLE_SETTINGS_TEST_CHILD";
    const ISSUER: &str = "http://127.0.0.1:9";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "system_mcp::tests::postgres_organization_people_and_sign_in_settings_show_their_reads", "--ignored", "--nocapture"])
            .env(CHILD, "1").env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_OIDC_ISSUER", ISSUER).env("STUDIO_ZITADEL_API_URL", ISSUER)
            .env("STUDIO_OIDC_CLIENT_ID", "studio").env("STUDIO_ZITADEL_ORG_ID", "installation")
            .status()?;
        anyhow::ensure!(status.success(), "People settings fixture failed: {status}");
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_organization_people", |pool| async move {
        use crate::settings::tests::{browser_get, web_search_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("people-browser-fixture".into());
        let owner = member(&state, "People owner").await?;
        let identity_id = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,'owner-subject')")
            .bind(identity_id).bind(owner.actor_id).bind(ISSUER).execute(&pool).await?;
        sqlx::query("INSERT INTO identity_invitations(id,org_id,issuer,subject,invited_by,email,note) VALUES($1,$2,'https://elsewhere.example','invited-subject',$3,'invited@example.test','Welcome note')")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO identity_providers(id,org_id,name) VALUES('provider-1',$1,'Company SSO')")
            .bind(owner.org_id).execute(&pool).await?;
        let (cookie, _) = web_search_browser_session(&pool, &state, owner.actor_id, identity_id).await?;
        let app = crate::router(state.clone());
        let overview = format!("/api/v1/admin/organizations/{}", owner.org_id);
        let identity_path = format!("/api/v1/identity/{}", owner.org_id);
        let (status, admin) = browser_get(&app, &overview, &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{admin}");
        let (status, identity) = browser_get(&app, &identity_path, &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{identity}");
        assert_eq!(identity["users"][0]["subject"], "owner-subject", "{identity}");
        assert_eq!(identity["invitations"][0]["subject"], "invited-subject", "{identity}");
        let connection = WebSearchAgent::new(&state, &owner);

        let found = connection.call("search", "settings/organization?q=invitations", None).await?;
        assert_eq!(found["items"][0]["key"], "people", "{found}");
        let people = connection.call("read", "settings/organization/people", None).await?;
        assert_eq!(people["state"], "readable", "{people}");
        let value = &people["value"];
        for field in ["members", "memberCount", "tiers"] {
            assert_eq!(value[field], admin[field], "{field}");
        }
        for field in ["invitations", "invitationPolicyError", "capabilities", "mode"] {
            assert!(value["identity"].get(field).is_some(), "{field}: {people}");
        }
        assert_eq!(value["identity"]["capabilities"], identity["capabilities"]);
        assert_eq!(value["identity"]["invitations"][0]["note"], "Welcome note");
        assert_eq!(value["identity"]["users"][0]["id"], identity["users"][0]["id"]);
        assert!(value["identity"]["users"][0].get("issuer").is_none(), "{people}");
        assert!(value["identity"]["users"][0].get("subject").is_none(), "{people}");
        // The page titles an invitation nobody has claimed by its subject, so it stays.
        assert_eq!(value["identity"]["invitations"][0]["subject"], "invited-subject", "{people}");
        assert!(!people.to_string().contains("owner-subject"));
        assert!(value.get("units").is_none() && value["identity"].get("providers").is_none(), "{people}");
        assert_eq!(people["url"], format!("{}/#settings/people?organization={}", state.config.origin().trim_end_matches('/'), owner.org_id));

        let found = connection.call("search", "settings/organization?q=sso", None).await?;
        assert_eq!(found["items"][0]["key"], "sign-in", "{found}");
        let sign_in = connection.call("read", "settings/organization/sign-in", None).await?;
        assert_eq!(sign_in["state"], "readable", "{sign_in}");
        assert_eq!(sign_in["value"], json!({"issuer": identity["issuer"], "providers": identity["providers"], "capabilities": {"manageIdentity": identity["capabilities"]["manageIdentity"]}}));
        for invitation_flag in ["inviteMembers", "inviteNewIdentity", "emailInvitations"] {
            assert!(identity["capabilities"].get(invitation_flag).is_some(), "{invitation_flag}");
        }
        assert!(sign_in.to_string().contains("Company SSO"));

        let plain = WebSearchAgent::new(&state, &viewer(&state, &owner, "People viewer").await?);
        for (page, query) in [("people", "invitations"), ("sign-in", "sso")] {
            assert_eq!(plain.call("search", &format!("settings/organization?q={query}"), None).await?["items"], json!([]), "{page}");
            assert_eq!(plain.call("read", &format!("settings/organization/{page}"), None).await?["error"]["code"], "not_found", "{page}");
        }

        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Uncovered people project','uncovered-people')")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
        let narrow = connection.call("read", "settings/organization/people", None).await?;
        assert_eq!(narrow["state"], "needs_person", "{narrow}");
        assert!(narrow.get("value").is_none(), "{narrow}");
        assert!(!narrow.to_string().contains("invited-subject"), "{narrow}");
        // Groups names people, not projects, so a narrow connection still reads it, members included.
        let group = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Narrow group')")
            .bind(group).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(owner.org_id).bind(group).bind(owner.actor_id).execute(&pool).await?;
        let groups = connection.call("read", "settings/organization/groups", None).await?;
        assert_eq!(groups["state"], "readable", "{groups}");
        assert_eq!(groups["value"]["groups"][0]["members"][0]["name"], "People owner", "{groups}");

        assert_eq!(connection.call("read", "settings/organization/sign-in", None).await?["state"], "readable");

        // Without the identity service People still shows its members, as the page does.
        sqlx::query("DELETE FROM projects WHERE slug='uncovered-people'").execute(&pool).await?;
        unsafe { std::env::remove_var("STUDIO_OIDC_ISSUER") };
        let (status, _) = browser_get(&app, &identity_path, &cookie).await?;
        assert_ne!(status.as_u16(), 200);
        let without = connection.call("read", "settings/organization/people", None).await?;
        assert_eq!(without["state"], "readable", "{without}");
        let members = without["value"]["members"].as_array().unwrap();
        assert!(["People owner", "People viewer"].iter().all(|name| members.iter().any(|member| member["name"] == *name)), "{without}");
        assert_eq!(without["value"]["identity"], Value::Null, "{without}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_organization_agents_settings_show_the_agents_page_reads() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_AGENTS_SETTINGS_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "system_mcp::tests::postgres_organization_agents_settings_show_the_agents_page_reads", "--ignored", "--nocapture"])
            .env(CHILD, "1").env("RUST_MIN_STACK", "33554432")
            .env("STUDIO_SECRETS_KEYS", "fixture:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=")
            .env_remove("STUDIO_SECRETS_KEYS_FILE")
            .status()?;
        anyhow::ensure!(status.success(), "Agents settings fixture failed: {status}");
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_organization_agents", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        use std::sync::atomic::{AtomicUsize, Ordering};
        const TOKEN: &str = "xoxb-agents-fixture-token";
        let listed = std::sync::Arc::new(AtomicUsize::new(0));
        let slack = axum::Router::new().route("/conversations.list", axum::routing::post({
            let listed = listed.clone();
            move || {
                listed.fetch_add(1, Ordering::SeqCst);
                async { axum::Json(json!({"ok": true, "channels": [{"id": "C1", "name": "agents-list", "is_private": true, "is_member": true}]})) }
            }
        }))
        .route("/conversations.info", axum::routing::post(|body: String| async move {
            let public = body.contains("C2");
            axum::Json(json!({"ok": true, "channel": {"id": if public { "C2" } else { "C1" }, "is_private": !public, "is_member": true}}))
        }))
        .fallback(|| async { axum::Json(json!({"ok": true, "ts": "1.0", "channel": "C1"})) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { let _ = axum::serve(listener, slack).await; });
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base) };

        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("agents-browser-fixture".into());
        crate::variables::sealed::register(&pool);
        let owner = member(&state, "Agents owner").await?;
        let install = uuid::Uuid::new_v4();
        let reference = crate::variables::sealed::store(install, uuid::Uuid::new_v4(), TOKEN).await?;
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','Agents workspace','UBOT',$3,1,$4)")
            .bind(install).bind(owner.org_id).bind(&reference).bind(owner.project_id).execute(&pool).await?;
        let connection = WebSearchAgent::new(&state, &owner);
        for query in ["slack", "thread list", "external sharing"] {
            let found = connection.call("search", &format!("settings/organization?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], "agents", "{query}: {found}");
        }
        assert_eq!(listed.load(Ordering::SeqCst), 0, "search reached Slack");
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let app = crate::router(state.clone());
        let org = format!("/api/v1/admin/organizations/{}", owner.org_id);
        let mut page = std::collections::BTreeMap::new();
        for (name, path) in [("status", "/chat/slack"), ("threadList", "/chat/slack/thread-list"), ("alignmentChannel", "/chat/slack/alignment-channel"), ("externalSharing", "/media/external-sharing")] {
            let (status, read) = browser_get(&app, &format!("{org}{path}"), &cookie).await?;
            assert_eq!(status.as_u16(), 200, "{name}: {read}");
            page.insert(name, read);
        }
        assert_eq!(page["threadList"]["options"][0]["name"], "agents-list");
        assert!(listed.load(Ordering::SeqCst) > 0, "the page's channel read asks Slack");

        let agents = connection.call("read", "settings/organization/agents", None).await?;
        assert_eq!(agents["state"], "readable", "{agents}");
        assert_eq!(agents["changes"], json!(["agents/thread-list", "agents/alignment-channel", "agents/external-sharing", "agents/disconnect"]), "{agents}");
        assert_eq!(agents["forms"]["agents/external-sharing"], json!({"enabled": "required: true or false"}));
        let workspace = r#"{"workspaceId":"T1","workspaceName":"Agents workspace"}"#;
        assert_eq!(agents["forms"]["agents/disconnect"], serde_json::from_str::<Value>(workspace)?);
        assert!(agents["forms"]["agents/thread-list"]["channel"].is_string(), "{agents}");
        let mut value = agents["value"].clone();
        let object = value.as_object_mut().unwrap();
        assert_eq!(object.remove("threadList").unwrap(), page["threadList"]);
        assert_eq!(object.remove("alignmentChannel").unwrap(), page["alignmentChannel"]);
        assert_eq!(object.remove("externalSharing").unwrap(), json!({"enabled": page["externalSharing"]["enabled"], "canManage": true}));
        let mut status = page["status"].clone();
        // The quiet time between unprompted posts is not on the Agents page.
        assert!(status.as_object_mut().unwrap().remove("cooldownMinutes").is_some());
        status.as_object_mut().unwrap().remove("provider");
        assert_eq!(value, status);
        assert_eq!(agents["value"]["install"]["workspaceName"], "Agents workspace");
        // One workspace install can now serve several projects.
        assert_eq!(agents["value"]["install"]["workspaceId"], "T1");
        assert!(agents["value"]["install"].get("projectId").is_none());
        assert!(!agents.to_string().contains(TOKEN) && !agents.to_string().contains(&reference), "{agents}");
        assert_eq!(agents["url"], format!("{}/#settings/organization-agents?organization={}", state.config.origin().trim_end_matches('/'), owner.org_id));

        // Each change runs the page's own save as the person; the browser then reads what it saved.
        let browser = |path: &'static str| {
            let (app, cookie, org) = (app.clone(), cookie.clone(), org.clone());
            async move { anyhow::Ok(browser_get(&app, &format!("{org}{path}"), &cookie).await?.1) }
        };
        let sharing = connection.call("update", "settings/organization/agents/external-sharing", Some(r#"{"enabled":false}"#)).await?;
        assert_eq!(sharing["changed"], true, "{sharing}");
        assert_eq!(browser("/media/external-sharing").await?["enabled"], false);
        for (body, why) in [(None, "no form"), (Some("off"), "not JSON"), (Some("[false]"), "not an object"), (Some(r#"{"enabled":"no"}"#), "the route's own check")] {
            let refused = connection.call("update", "settings/organization/agents/external-sharing", body).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{why}: {refused}");
            assert!(!refused["error"]["message"].as_str().unwrap_or_default().is_empty(), "{why}: {refused}");
        }
        assert_eq!(browser("/media/external-sharing").await?["enabled"], false);
        let preconditioned = connection.call("update", "settings/organization/agents/external-sharing?expectedValue=false", Some(r#"{"enabled":true}"#)).await?;
        assert_eq!(preconditioned["error"]["code"], "invalid_input", "{preconditioned}");
        assert_eq!(browser("/media/external-sharing").await?["enabled"], false);
        // The list feed falls back to the oldest project when the app has none chosen.
        sqlx::query("UPDATE chat_installs SET project_id=NULL WHERE id=$1").bind(install).execute(&pool).await?;
        let listed = connection.call("update", "settings/organization/agents/thread-list", Some(r#"{"channel":"C1"}"#)).await?;
        assert_eq!(listed["changed"], true, "{listed}");
        assert_eq!(browser("/chat/slack/thread-list").await?["channel"], "C1");
        let public = connection.call("update", "settings/organization/agents/thread-list", Some(r#"{"channel":"C2"}"#)).await?;
        assert_eq!(public["error"]["code"], "invalid_input", "{public}");
        // A form that leaves out the channel or misnames a field changes nothing.
        for form in ["{}", r#"{"projectChannels":[]}"#, r#"{"channel":"C1","projectChannel":[]}"#] {
            for change in ["thread-list", "alignment-channel"] {
                let refused = connection.call("update", &format!("settings/organization/agents/{change}"), Some(form)).await?;
                assert_eq!(refused["error"]["code"], "invalid_input", "{change} {form}: {refused}");
                assert!(!refused["error"]["message"].as_str().unwrap_or_default().is_empty(), "{refused}");
            }
        }
        assert_eq!(browser("/chat/slack/thread-list").await?["channel"], "C1");
        // A project entry copied from the read, notices and all, saves as the page saves it.
        let project = format!(r#"{{"channel":"C1","projectChannels":[{{"projectId":"{}","mode":"channel","channel":"C1","unlinked":0,"problem":null}}]}}"#, owner.project_id);
        let routed = connection.call("update", "settings/organization/agents/thread-list", Some(&project)).await?;
        assert_eq!(routed["changed"], true, "{routed}");
        let kept = connection.call("update", "settings/organization/agents/thread-list", Some(r#"{"channel":"C1"}"#)).await?;
        assert_eq!(kept["answer"]["threadList"]["projectChannels"][0]["projectId"], json!(owner.project_id), "{kept}");
        let read = browser("/chat/slack/thread-list").await?;
        assert_eq!((read["projectChannels"][0]["mode"].clone(), read["projectChannels"][0]["channel"].clone()), (json!("channel"), json!("C1")), "{read}");
        let cleared = connection.call("update", "settings/organization/agents/thread-list", Some(r#"{"channel":"C1","projectChannels":[]}"#)).await?;
        assert_eq!(cleared["answer"]["threadList"]["projectChannels"], json!([]), "{cleared}");
        let aligned = connection.call("update", "settings/organization/agents/alignment-channel", Some(r#"{"channel":"C1"}"#)).await?;
        assert_eq!(aligned["changed"], true, "{aligned}");
        assert_eq!(browser("/chat/slack/alignment-channel").await?["channel"], "C1");
        let audited: Vec<(String,)> = sqlx::query_as("SELECT data->>'setting' FROM audit_events WHERE action='agent.operation' AND actor_id=$1 AND (data->>'succeeded')::bool AND data->>'setting' LIKE 'agents/%' ORDER BY created_at")
            .bind(owner.actor_id).fetch_all(&pool).await?;
        assert_eq!(audited, [("agents/external-sharing".into(),), ("agents/thread-list".into(),), ("agents/thread-list".into(),), ("agents/thread-list".into(),), ("agents/thread-list".into(),), ("agents/alignment-channel".into(),)]);

        let plain = WebSearchAgent::new(&state, &viewer(&state, &owner, "Agents viewer").await?);
        assert_eq!(plain.call("search", "settings/organization?q=slack", None).await?["items"], json!([]));
        assert_eq!(plain.call("read", "settings/organization/agents", None).await?["error"]["code"], "not_found");
        for (change, form) in [("external-sharing", r#"{"enabled":true}"#), ("thread-list", r#"{"channel":null}"#), ("alignment-channel", r#"{"channel":null}"#), ("disconnect", workspace)] {
            let refused = plain.call("update", &format!("settings/organization/agents/{change}"), Some(form)).await?;
            assert_eq!(refused["error"]["code"], "forbidden", "{change}: {refused}");
        }
        assert_eq!(browser("/media/external-sharing").await?["enabled"], false);
        assert_eq!(browser("/chat/slack/thread-list").await?["channel"], "C1");
        assert_eq!(browser("/chat/slack/alignment-channel").await?["channel"], "C1");

        // Channel choices name each project, so a connection reaching only some gets the link
        // and changes nothing.
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Uncovered agents project','uncovered-agents')")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
        let narrow = connection.call("read", "settings/organization/agents", None).await?;
        assert_eq!(narrow["state"], "needs_person", "{narrow}");
        assert!(narrow.get("value").is_none() && !narrow.to_string().contains("agents-list"), "{narrow}");
        for (change, form) in [("external-sharing", r#"{"enabled":true}"#), ("thread-list", r#"{"channel":null}"#), ("alignment-channel", r#"{"channel":null}"#), ("disconnect", workspace)] {
            let refused = connection.call("update", &format!("settings/organization/agents/{change}"), Some(form)).await?;
            assert_eq!(refused["error"]["code"], "forbidden", "{change}: {refused}");
        }
        assert_eq!(browser("/media/external-sharing").await?["enabled"], false);
        assert_eq!(browser("/chat/slack/thread-list").await?["channel"], "C1");
        sqlx::query("DELETE FROM projects WHERE slug='uncovered-agents'").execute(&pool).await?;

        // Cancel stops the waiting app the person saw.
        sqlx::query("INSERT INTO chat_setups(install_id,org_id,provider,app_id,client_id,client_reference,app_version,state_hash,expires_at) VALUES($1,$2,'slack','A-WAITING','1.2','client-ref',2,repeat('a',64),now()+interval '1 day')")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
        let waiting = connection.call("read", "settings/organization/agents", None).await?;
        assert_eq!(waiting["forms"]["agents/cancel-waiting-app"], json!({"appId": "A-WAITING"}), "{waiting}");
        let stale = connection.call("update", "settings/organization/agents/cancel-waiting-app", Some(r#"{"appId":"A-OTHER"}"#)).await?;
        assert_eq!(stale["error"]["code"], "conflict", "{stale}");
        let cancelled = connection.call("update", "settings/organization/agents/cancel-waiting-app", Some(r#"{"appId":"A-WAITING"}"#)).await?;
        assert_eq!(cancelled["changed"], true, "{cancelled}");
        assert_eq!(browser("/chat/slack").await?["pending"], Value::Null);
        // Disconnect removes the app the person saw, and never from a connection made through it.
        let through = agent_access::create_internal(&state, owner.actor_id, owner.project_id, "slack", "Slack").await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U1',$3,$4)")
            .bind(uuid::Uuid::new_v4()).bind(install).bind(owner.actor_id).bind(through.id).execute(&pool).await?;
        let own = WebSearchAgent::new(&state, &through).call("update", "settings/organization/agents/disconnect", Some(workspace)).await?;
        assert_eq!(own["error"]["code"], "invalid_input", "{own}");
        assert!(own["error"]["message"].as_str().unwrap_or_default().contains("through Slack"), "{own}");
        let other = connection.call("update", "settings/organization/agents/disconnect", Some(r#"{"workspaceId":"T2","workspaceName":"Agents workspace"}"#)).await?;
        assert_eq!(other["error"]["code"], "conflict", "{other}");
        assert!(browser("/chat/slack").await?["install"].is_object());
        let disconnected = connection.call("update", "settings/organization/agents/disconnect", Some(workspace)).await?;
        assert_eq!(disconnected["changed"], true, "{disconnected}");
        let ended: bool = sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM agent_connections WHERE id=$1").bind(through.id).fetch_one(&pool).await?;
        assert!(ended, "removing the app ends the connections made through it");

        // With no app installed the page shows only its setup and sharing, and so does the entry.
        let bare = connection.call("read", "settings/organization/agents", None).await?;
        assert_eq!(bare["state"], "readable", "{bare}");
        assert_eq!(bare["value"]["install"], Value::Null);
        assert_eq!(bare["value"]["threadList"], Value::Null);
        assert_eq!(bare["value"]["alignmentChannel"], Value::Null);
        assert_eq!(bare["value"]["externalSharing"]["canManage"], true);
        assert_eq!(bare["changes"], json!(["agents/external-sharing"]), "{bare}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_organization_usage_settings_run_the_usage_page_route() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_organization_usage", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token =
            Some("usage-browser-fixture".into());
        let owner = member(&state, "Usage owner").await?;
        let other = member(&state, "Other organization").await?;
        let key = "settings/organization/usage";
        let endpoint = format!("/api/v1/admin/organizations/{}/usage", owner.org_id);
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let connection = WebSearchAgent::new(&state, &owner);

        let (status, browser) =
            browser_get(&crate::router(state.clone()), &endpoint, &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        assert_eq!(browser["billed"], false);
        let entry = connection.call("read", key, None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        assert_eq!(entry["value"], browser);
        assert!(entry.get("changes").is_none());
        for query in ["usage", "cost", "billing", "spend"] {
            let found = connection
                .call("search", &format!("settings/organization?q={query}"), None)
                .await?;
            assert_eq!(found["items"][0]["key"], "usage", "{query}: {found}");
        }

        // Closed environment time and model calls inside this month for each organization, an
        // hour and 200,000 tokens here, two hours and 600,000 tokens there, so the amounts differ.
        for (grant, hours, tokens) in [(&owner, 1, 200_000), (&other, 2, 600_000)] {
            let (thread, _) = events::tests::work(&pool, grant).await?;
            sqlx::query("UPDATE workspace_threads SET title='Distinct usage thread' WHERE id=$1")
                .bind(thread).execute(&pool).await?;
            let mut tx = pool.begin().await?;
            crate::team_work::minion::place_in_tx(&mut tx, thread).await?;
            tx.commit().await?;
            sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,sandbox_size,sandbox_docker,created_at,revoked_at) SELECT $1,$2,1,$3,'usage-test','http://127.0.0.1:1/','medium',false,m,m+make_interval(hours => $4) FROM (SELECT date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS m) month")
                .bind(uuid::Uuid::new_v4()).bind(thread).bind(format!("sbx-usage-{hours}")).bind(hours).execute(&pool).await?;
            let conversation: uuid::Uuid = sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
                .bind(thread).fetch_one(&pool).await?;
            let (connection_id, aggregate, interactive) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
            let at = "date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' + interval '1 minute'";
            sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,enrollment_id,google_subject,exchange_verified_at,inference_verified_at) VALUES($1,$2,$2::text,'anthropic.messages','platform','Platform','active',$1::text,$1::text,now(),now())")
                .bind(connection_id).bind(grant.org_id).execute(&pool).await?;
            sqlx::query(&format!("INSERT INTO model_aggregate_budgets(id,tenant_id,org_id,window_start,deadline,max_calls,max_input_bytes,max_output_bytes) VALUES($1,$2::text,$2,{at},{at} + interval '1 hour',10,1048576,1048576)"))
                .bind(aggregate).bind(grant.org_id).execute(&pool).await?;
            sqlx::query(&format!("INSERT INTO model_interactive_budgets(id,org_id,conversation_id,max_calls,max_input_bytes,max_output_bytes,max_output_tokens,deadline,created_at) VALUES($1,$2,$3,50,65536,65536,8192,{at} + interval '1 hour',{at})"))
                .bind(interactive).bind(grant.org_id).bind(conversation).execute(&pool).await?;
            sqlx::query(&format!("INSERT INTO model_call_permits(aggregate_budget_id,call_id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,interactive_budget_id,connection_id,connection_revision,provider,model_id,request_hash,permit_hash,permit_expires_at,deadline,input_reserved,output_reserved,max_output_tokens,created_at,completion) VALUES($1,gen_random_uuid(),$2::text,$2,$3,$4,'s-usage','{{}}'::jsonb,$5,$6,1,'anthropic.messages','claude-sonnet',repeat('a',64),md5(gen_random_uuid()::text)||md5(gen_random_uuid()::text),{at} + interval '1 hour',{at} + interval '1 hour',1024,1024,4096,{at},jsonb_build_object('input_tokens',$7::bigint,'output_tokens',0))"))
                .bind(aggregate).bind(grant.org_id).bind(grant.actor_id).bind(conversation).bind(interactive).bind(connection_id).bind(tokens as i64).execute(&pool).await?;
        }
        std::sync::Arc::make_mut(&mut state.config).federation.mode =
            studio_identity::auth::federation::config::Mode::Tenant;
        let app = crate::router(state.clone());
        let (_, browser) = browser_get(&app, &endpoint, &cookie).await?;
        assert_eq!(browser["billed"], true, "{browser}");
        let connection = WebSearchAgent::new(&state, &owner);
        let entry = connection.call("read", key, None).await?;
        assert_eq!(entry["value"], browser, "{entry}");
        assert_eq!(entry["value"]["total"]["tokens"], 200_000);
        assert!(entry.to_string().contains("Distinct usage thread"));
        let update = connection.call("update", "settings/organization/usage/month", None).await?;
        assert_eq!(update["error"]["code"], "not_found", "{update}");

        let foreign = WebSearchAgent::new(&state, &other);
        let own = foreign.call("read", key, None).await?;
        let other_cookie = smoke_browser_session(&state, other.actor_id).await?;
        let other_endpoint = format!("/api/v1/admin/organizations/{}/usage", other.org_id);
        let (_, other_browser) = browser_get(&app, &other_endpoint, &other_cookie).await?;
        assert_eq!(own["value"], other_browser);
        assert_eq!(own["value"]["total"]["tokens"], 600_000);
        assert_ne!(browser_get(&app, &endpoint, &other_cookie).await?.0.as_u16(), 200);
        let viewer = viewer(&state, &owner, "Usage viewer").await?;
        let viewer_cookie = smoke_browser_session(&state, viewer.actor_id).await?;
        assert_ne!(browser_get(&app, &endpoint, &viewer_cookie).await?.0.as_u16(), 200);
        let reader = WebSearchAgent::new(&state, &viewer);
        assert_eq!(reader.call("search", "settings/organization?q=usage", None).await?["items"], json!([]));
        assert_eq!(reader.call("read", key, None).await?["error"]["code"], "not_found");

        // A connection limited to some of the organization's projects sees no whole-organization
        // page, only the way to it, until it covers every project.
        let sibling = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Sibling usage project','sibling-usage')")
            .bind(sibling).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(sibling).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        let narrow = connection.call("read", key, None).await?;
        assert_eq!(narrow["state"], "needs_person", "{narrow}");
        assert_eq!(narrow["url"], format!("{}/#settings/usage?organization={}", state.config.origin().trim_end_matches('/'), owner.org_id));
        assert!(narrow.get("value").is_none(), "{narrow}");
        let found = connection.call("search", "settings/organization?q=usage", None).await?;
        assert_eq!(found["items"][0]["state"], "needs_person", "{found}");
        assert!(!found.to_string().contains("Distinct usage thread"));
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(owner.id).bind(owner.org_id).bind(sibling).execute(&pool).await?;
        assert_eq!(connection.call("read", key, None).await?["value"], browser);
        // A connection can't cover an archived project, so one covering every live project still
        // reads the whole-organization pages, archived projects' history included.
        let archived = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,archived_at) VALUES($1,$2,'Archived usage project','archived-usage',now())")
            .bind(archived).bind(owner.org_id).execute(&pool).await?;
        let (_, browser) = browser_get(&app, &endpoint, &cookie).await?;
        assert_eq!(connection.call("read", key, None).await?["value"], browser);
        let people = connection.call("read", "settings/organization/people", None).await?;
        assert_eq!(people["state"], "readable", "{people}");
        // The archived project itself stays closed to the connection.
        for (verb, path) in [("read", "settings/project/access"), ("update", "settings/project/delivery/general/save")] {
            let refused = connection.call(verb, &format!("projects/{archived}/{path}"), Some(r#"{"docker":"off"}"#).filter(|_| verb == "update")).await?;
            assert!(refused["error"]["code"].is_string(), "{verb} {path}: {refused}");
        }
        // A live project the connection doesn't cover still sends it to the page.
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Uncovered live project','uncovered-live')")
            .bind(uuid::Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
        assert_eq!(connection.call("read", key, None).await?["state"], "needs_person");
        assert_eq!(connection.call("read", "settings/organization/people", None).await?["state"], "needs_person");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_organization_source_settings_run_the_github_overview_route() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("mcp_organization_source", |pool| async move {
        use crate::settings::tests::{browser_get, smoke_browser_session};
        use events::tests::{member, state_for};
        let mut state = state_for(pool.clone()).await?;
        std::sync::Arc::make_mut(&mut state.config).smoke_token = Some("source-browser-fixture".into());
        let owner = member(&state, "Source owner").await?;
        let app = crate::router(state.clone());
        let endpoint = format!("/api/v1/admin/organizations/{}/github", owner.org_id);
        let key = "settings/organization/source";
        let cookie = smoke_browser_session(&state, owner.actor_id).await?;
        let (status, browser) = browser_get(&app, &endpoint, &cookie).await?;
        assert_eq!(status.as_u16(), 200, "{browser}");
        let connection = WebSearchAgent::new(&state, &owner);
        for query in ["source", "github", "repositories"] {
            let found = connection.call("search", &format!("settings/organization?q={query}"), None).await?;
            assert_eq!(found["items"][0]["key"], "source", "{query}: {found}");
        }
        let entry = connection.call("read", key, None).await?;
        assert_eq!(entry["state"], "readable", "{entry}");
        let mut shown = browser.clone();
        shown.as_object_mut().unwrap().remove("githubWaitingAuthorizations");
        assert_eq!(entry["value"], shown);
        assert!(browser.get("githubWaitingAuthorizations").is_some());
        assert!(entry.get("changes").is_none(), "no account is connected: {entry}");

        // Disconnect shows beside each account; the agent sends back the one the person chose.
        for (installation, account) in [(81_i64, "acme"), (82, "beta")] {
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,$2,$3,'Organization')")
                .bind(owner.org_id).bind(installation).bind(account).execute(&pool).await?;
        }
        let entry = connection.call("read", key, None).await?;
        assert!(entry.get("changes").is_none(), "the page shows no Disconnect without a working GitHub App: {entry}");
        let github = std::sync::Arc::new(crate::github::app::GitHubApp::fixture("http://127.0.0.1:9"));
        let _github = crate::github::app::install_test_app(github);
        let entry = connection.call("read", key, None).await?;
        assert_eq!(entry["changes"], json!(["source/disconnect"]), "{entry}");
        assert!(entry["forms"]["source/disconnect"]["installation"].is_string(), "{entry}");
        let acme = json!({"installation": 81});
        let connected = || async {
            anyhow::Ok(sqlx::query_scalar::<_, i64>("SELECT installation_id FROM github_installations WHERE org_id=$1 ORDER BY installation_id")
                .bind(owner.org_id).fetch_all(&pool).await?)
        };
        for form in [json!({"installation": 99}), json!({"installation": "81/../82"}), json!({"installation": "81"})] {
            let refused = connection.call("update", &format!("{key}/disconnect"), Some(&form.to_string())).await?;
            assert_eq!(refused["error"]["code"], "conflict", "{form}: {refused}");
        }
        for form in [None, Some(r#"{"installation":81,"account":"acme"}"#), Some("{}")] {
            let refused = connection.call("update", &format!("{key}/disconnect"), form).await?;
            assert_eq!(refused["error"]["code"], "invalid_input", "{form:?}: {refused}");
        }
        assert_eq!(connected().await?, vec![81, 82]);
        let gone = connection.call("update", &format!("{key}/disconnect"), Some(&acme.to_string())).await?;
        assert_eq!(gone["changed"], true, "{gone}");
        assert_eq!(gone["answer"]["installations"].as_array().map(Vec::len), Some(1), "{gone}");
        assert_eq!(connected().await?, vec![82]);
        let again = connection.call("update", &format!("{key}/disconnect"), Some(&acme.to_string())).await?;
        assert_eq!(again["error"]["code"], "conflict", "a retry disconnects nothing more: {again}");

        let viewer = viewer(&state, &owner, "Source viewer").await?;
        let viewer_cookie = smoke_browser_session(&state, viewer.actor_id).await?;
        assert_eq!(browser_get(&app, &endpoint, &viewer_cookie).await?.0.as_u16(), 403);
        let reader = WebSearchAgent::new(&state, &viewer);
        assert_eq!(reader.call("search", "settings/organization?q=github", None).await?["items"], json!([]));
        assert_eq!(reader.call("read", key, None).await?["error"]["code"], "not_found");

        let sibling = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Sibling source project','sibling-source')")
            .bind(sibling).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(sibling).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        let (_, browser) = browser_get(&app, &endpoint, &cookie).await?;
        assert!(browser.to_string().contains("Sibling source project"), "{browser}");
        let narrow = connection.call("read", key, None).await?;
        assert_eq!(narrow["state"], "needs_person", "{narrow}");
        assert!(!narrow.to_string().contains("Sibling source project"), "{narrow}");
        // A connection that no longer covers every project can't disconnect an account.
        let beta = json!({"installation": 82}).to_string();
        let refused = connection.call("update", &format!("{key}/disconnect"), Some(&beta)).await?;
        assert_eq!(refused["error"]["code"], "forbidden", "{refused}");
        let refused = reader.call("update", &format!("{key}/disconnect"), Some(&beta)).await?;
        assert!(refused.get("error").is_some(), "{refused}");
        assert_eq!(connected().await?, vec![82]);
        Ok(())
    })
    .await
}

/// One person's agent connection, calling the real routes as that connection does.
struct WebSearchAgent {
    state: AppState,
    grant: Grant,
}

impl WebSearchAgent {
    fn new(state: &AppState, grant: &Grant) -> Self {
        Self {
            state: state.clone(),
            grant: grant.clone(),
        }
    }

    /// A call carrying the grant's admission guard, as an admitted request arrives. Admission
    /// takes only the grant's lock, so a connection that died since still reaches the handler,
    /// and the handler's own re-read is what has to refuse it.
    async fn call(&self, verb: &str, path: &str, body: Option<&str>) -> anyhow::Result<Value> {
        let mut arguments = json!({"path": path});
        if let Some(body) = body {
            arguments["body"] = json!(body);
        }
        let guard = agent_access::operation_guard(&self.state, self.grant.id)
            .await
            .ok();
        let response = call_as(
            self.state.clone(),
            self.grant.clone(),
            guard,
            verb,
            arguments,
        )
        .await?;
        Ok(response["result"]["structuredContent"].clone())
    }

    async fn search(&self) -> anyhow::Result<Value> {
        Ok(self
            .call("search", "settings/instance?q=web%20search", None)
            .await?["items"]
            .clone())
    }

    async fn read(&self, key: &str) -> anyhow::Result<Value> {
        self.call("read", &format!("settings/instance/{key}"), None)
            .await
    }

    async fn update(&self, key: &str, change: &Value) -> anyhow::Result<Value> {
        let expected = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("expectedValue", change["expectedValue"].as_str().unwrap())
            .finish();
        let path = format!("settings/instance/{key}?{expected}");
        self.call("update", &path, change["value"].as_str()).await
    }
}

/// A refusal's stable code. A refusal carries no entry, so nothing about the setting leaks.
fn refusal(label: &str, response: &Value) -> String {
    for field in ["key", "label", "state", "value", "validValues"] {
        assert!(
            response.get(field).is_none(),
            "{label}: a refusal carries no {field}: {response}"
        );
    }
    response["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("{label}: the refusal names no code: {response}"))
        .to_owned()
}

/// A member of `admin`'s organization whose agent works in another team's project.
async fn teammate_elsewhere(state: &AppState, admin: &Grant, name: &str) -> anyhow::Result<Grant> {
    let teammate = viewer(state, admin, name).await?;
    let project = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,$3,$4,'tenant-teams','project-teams')")
        .bind(project)
        .bind(admin.org_id)
        .bind(name)
        .bind(name.to_lowercase().replace(' ', "-"))
        .execute(&state.pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project)
        .bind(admin.org_id)
        .bind(teammate.actor_id)
        .execute(&state.pool)
        .await?;
    sqlx::query("UPDATE agent_connections SET project_id=$2 WHERE id=$1")
        .bind(teammate.id)
        .bind(project)
        .execute(&state.pool)
        .await?;
    Ok(Grant {
        project_id: project,
        ..teammate
    })
}

async fn web_search_authority(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for};
    let state = state_for(pool.clone()).await?;
    let admin_grant = member(&state, "Administrator").await?;
    let issuer = "https://identity.example.test";
    installation_administrator(&pool, &admin_grant, issuer).await?;
    let admin_identity: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2")
            .bind(admin_grant.actor_id)
            .bind(issuer)
            .fetch_one(&pool)
            .await?;
    let admin = WebSearchAgent::new(&state, &admin_grant);
    let internal = WebSearchAgent::new(
        &state,
        &connect(&state, &admin_grant, agent_access::WEB_CLIENT, "w").await?,
    );
    let member = WebSearchAgent::new(&state, &viewer(&state, &admin_grant, "Member").await?);
    let teammate = WebSearchAgent::new(
        &state,
        &teammate_elsewhere(&state, &admin_grant, "Other Team").await?,
    );
    let outsider = WebSearchAgent::new(&state, &events::tests::member(&state, "Outsider").await?);

    // 1. The administrator sees a choice and two browser handoffs, never a stored secret.
    let items = admin.search().await?;
    assert_eq!(
        items.as_array().map(Vec::len),
        Some(crate::web_research::settings::definitions().count()),
        "{items}"
    );
    let provider = admin.read("web-search/provider").await?;
    assert_eq!(provider["state"], "changeable", "{provider}");
    assert_eq!(provider["value"], "auto", "{provider}");
    assert_eq!(
        provider["validValues"],
        json!({"type": "choice", "options": ["auto", "off"]}),
        "{provider}"
    );
    let address = admin.read("web-search/server-address").await?;
    assert_eq!(address["state"], "needs_person", "{address}");
    assert!(address["value"].is_null(), "{address}");
    assert_eq!(
        address["validValues"],
        json!({"type": "address", "maxBytes": 2048}),
        "{address}"
    );
    let key = admin.read("web-search/api-key").await?;
    assert_eq!(key["state"], "needs_person", "{key}");
    assert_eq!(key["value"], json!({"present": false}), "{key}");

    use crate::settings::tests::{browser_get, web_search_browser_session};
    let (cookie, _) =
        web_search_browser_session(&pool, &state, admin_grant.actor_id, admin_identity).await?;
    let app = crate::router(state.clone());
    let (status, browser) = browser_get(&app, "/api/v1/web-search", &cookie).await?;
    assert_eq!(status.as_u16(), 200, "{browser}");
    assert_eq!(browser["provider"], provider["value"]);
    assert_eq!(browser["serverUrl"], address["value"]);
    assert_eq!(browser["hasApiKey"], key["value"]["present"]);
    let (status, shared) = browser_get(
        &app,
        "/api/v1/settings/instance/current/web-search",
        &cookie,
    )
    .await?;
    assert_eq!(status.as_u16(), 200, "{shared}");
    let entries = shared["entries"].as_array().unwrap();
    assert_eq!(
        entries.len(),
        crate::web_research::settings::definitions().count()
    );
    for agent_entry in [&provider, &address, &key] {
        let browser_entry = entries
            .iter()
            .find(|entry| entry["key"] == agent_entry["key"])
            .unwrap();
        assert_eq!(browser_entry["value"], agent_entry["value"]);
    }
    let personal = admin
        .call("search", "settings/personal?q=my%20name", None)
        .await?;
    let name = personal["items"][0]["key"].as_str().unwrap();
    assert_eq!(name, "profile/display-name");
    let read_name = admin
        .call("read", &format!("settings/personal/{name}"), None)
        .await?;
    assert_eq!(read_name["value"], personal["items"][0]["value"]);
    assert_eq!(read_name["state"], "readable");
    assert!(
        address["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("?control=provider"))
    );
    assert!(
        key["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("?control=provider"))
    );
    let unknown = admin
        .call("read", "settings/project/web-search/provider", None)
        .await?;
    assert_eq!(refusal("unknown scope", &unknown), "not_found");

    // 2. The administrator changes the provider, and a stale change is refused.
    let change = json!({"value": "off", "expectedValue": "auto"});
    assert_eq!(
        admin.update("web-search/provider", &change).await?["value"],
        "off"
    );
    assert_eq!(admin.read("web-search/provider").await?["value"], "off");
    // Saving the value it already has succeeds and records nothing, least of all a failure.
    let recorded = || async {
        anyhow::Ok(sqlx::query_scalar::<_, bool>("SELECT (data->>'succeeded')::boolean FROM audit_events WHERE action='agent.operation' AND data->>'operation'='settings.update'")
            .fetch_all(&pool).await?)
    };
    assert_eq!(recorded().await?, [true]);
    let same = json!({"value": "off", "expectedValue": "off"});
    assert_eq!(
        admin.update("web-search/provider", &same).await?["value"],
        "off"
    );
    assert_eq!(recorded().await?, [true]);
    let stale = json!({"value": "auto", "expectedValue": "auto"});
    assert_eq!(
        refusal(
            "stale change",
            &admin.update("web-search/provider", &stale).await?
        ),
        "conflict"
    );
    assert_eq!(
        crate::settings::tests::stored_search(&pool).await?,
        ("off".to_owned(), None, None),
        "a refused change changed what is stored"
    );

    sqlx::query("ALTER TABLE audit_events ADD CONSTRAINT web_search_fixture_rejects_success CHECK (action <> 'agent.operation' OR data->>'operation' <> 'settings.update' OR data->>'succeeded' <> 'true') NOT VALID").execute(&pool).await?;
    let change = json!({"value": "auto", "expectedValue": "off"});
    let audit_refusal = admin.update("web-search/provider", &change).await?;
    assert!(audit_refusal.get("error").is_some(), "{audit_refusal}");
    assert_eq!(
        crate::settings::tests::stored_search(&pool).await?,
        ("off".to_owned(), None, None)
    );
    sqlx::query("ALTER TABLE audit_events DROP CONSTRAINT web_search_fixture_rejects_success")
        .execute(&pool)
        .await?;

    // 3. Studio's own grant follows the agent rules: it may switch the provider and never
    //    write the address or the key, which belong to the signed-in page.
    let studio_provider = internal.read("web-search/provider").await?;
    assert_eq!(studio_provider["state"], "changeable", "{studio_provider}");
    let change = json!({"value": "auto", "expectedValue": "off"});
    assert_eq!(
        internal.update("web-search/provider", &change).await?["value"],
        "auto"
    );
    for key_path in ["web-search/server-address", "web-search/api-key"] {
        let entry = internal.read(key_path).await?;
        assert_eq!(entry["state"], "needs_person", "{key_path}: {entry}");
        let change = json!({"value": "https://search.example.test", "expectedValue": "absent"});
        assert_eq!(
            refusal(key_path, &internal.update(key_path, &change).await?),
            "forbidden",
            "{key_path}"
        );
    }

    // 4. Every other caller is refused, and the stored settings stay as the administrator left
    //    them.
    for (label, agent) in [
        ("member", &member),
        ("other team", &teammate),
        ("outsider", &outsider),
    ] {
        let identity = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)",
        )
        .bind(identity)
        .bind(agent.grant.actor_id)
        .bind(issuer)
        .bind(format!("fixture-{identity}"))
        .execute(&pool)
        .await?;
        let (cookie, _) =
            web_search_browser_session(&pool, &state, agent.grant.actor_id, identity).await?;
        let (status, body) = browser_get(&app, "/api/v1/web-search", &cookie).await?;
        assert_eq!(status.as_u16(), 403, "{label}: {body}");
        assert_eq!(agent.search().await?, json!([]), "{label}");
        for key_path in
            crate::web_research::settings::definitions().map(|definition| definition.key)
        {
            assert_eq!(
                refusal(label, &agent.read(key_path).await?),
                "not_found",
                "{label}: {key_path}"
            );
        }
        let change = json!({"value": "off", "expectedValue": "auto"});
        assert_eq!(
            refusal(label, &agent.update("web-search/provider", &change).await?),
            "not_found",
            "{label}"
        );
        assert_eq!(
            crate::settings::tests::stored_search(&pool).await?,
            ("auto".to_owned(), None, None),
            "{label}"
        );
    }

    // 5. A configured provider no agent may choose is read-only to agents, and its key stays a
    //    sealed reference: an entry carries presence, never the reference itself.
    let address = "https://search.example.test";
    for provider in ["brave", "tavily", "exa", "searxng"] {
        let server = (provider == "searxng").then_some(address);
        let reference = (provider != "searxng").then_some("fixture-key-reference");
        sqlx::query("UPDATE web_search_settings SET provider=$1,server_url=$2,secret_ref=$3 WHERE singleton")
            .bind(provider)
            .bind(server)
            .bind(reference)
            .execute(&pool)
            .await?;
        let configured = admin.read("web-search/provider").await?;
        assert_eq!(
            configured["state"], "needs_person",
            "{provider}: {configured}"
        );
        assert_eq!(configured["value"], provider, "{provider}: {configured}");
        let (field, value) = if provider == "searxng" {
            ("server-address", json!(address))
        } else {
            ("api-key", json!({"present": true}))
        };
        let handoff = admin.read(&format!("web-search/{field}")).await?;
        assert_eq!(handoff["value"], value);
        assert!(handoff["url"].as_str().is_some_and(|url| url.ends_with(&format!("/#settings/web-search?control={field}"))));
        let change = json!({"value": "off", "expectedValue": provider});
        assert_eq!(
            refusal(
                provider,
                &admin.update("web-search/provider", &change).await?
            ),
            "forbidden",
            "{provider}"
        );
        assert_eq!(
            crate::settings::tests::stored_search(&pool).await?,
            (
                provider.to_owned(),
                server.map(str::to_owned),
                reference.map(str::to_owned)
            ),
            "{provider}"
        );
        let key = admin.read("web-search/api-key").await?;
        assert_eq!(
            key["value"],
            json!({"present": reference.is_some()}),
            "{provider}: {key}"
        );
        assert!(
            !key.to_string().contains("fixture-key-reference"),
            "{provider}: the sealed reference reached the agent: {key}"
        );
    }

    // 6. The configured SearXNG address is a browser handoff too: a direct write is refused and
    //    leaves the address exactly as it was.
    let address_path = "web-search/server-address";
    let configured = admin.read(address_path).await?;
    assert_eq!(configured["state"], "needs_person", "{configured}");
    assert_eq!(configured["value"], address, "{configured}");
    let change = json!({"value": "https://other.example.test", "expectedValue": address});
    assert_eq!(
        refusal("address", &admin.update(address_path, &change).await?),
        "forbidden"
    );
    assert_eq!(
        crate::settings::tests::stored_search(&pool).await?,
        ("searxng".to_owned(), Some(address.to_owned()), None),
        "a refused address write changed what is stored"
    );
    sqlx::query("UPDATE web_search_settings SET provider='auto',server_url=NULL,secret_ref=NULL WHERE singleton")
        .execute(&pool)
        .await?;

    // 7. A live connection whose authority was narrowed is refused at the handler.
    sqlx::query("DELETE FROM identity_administrators WHERE identity_id=$1")
        .bind(admin_identity)
        .execute(&pool)
        .await?;
    assert_eq!(
        admin.search().await?,
        json!([]),
        "a narrowed administrator sees no entries"
    );
    let change = json!({"value": "off", "expectedValue": "auto"});
    let (status, browser) = browser_get(&app, "/api/v1/web-search", &cookie).await?;
    assert_eq!(
        status.as_u16(),
        403,
        "role narrowing also affects the browser: {browser}"
    );
    assert_eq!(
        refusal("narrowed read", &admin.read("web-search/provider").await?),
        "not_found"
    );
    assert_eq!(
        refusal(
            "narrowed change",
            &admin.update("web-search/provider", &change).await?
        ),
        "not_found"
    );
    assert_eq!(
        crate::settings::tests::stored_search(&pool).await?,
        ("auto".to_owned(), None, None),
        "a narrowed administrator changed what is stored"
    );
    sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)")
        .bind(admin_identity)
        .execute(&pool)
        .await?;

    let (status, browser) = browser_get(&app, "/api/v1/web-search", &cookie).await?;
    assert_eq!(
        status.as_u16(),
        200,
        "browser access after restoring installation authority: {browser}"
    );

    // 8. Revoked, expired and archived connections are refused at the handler, and none of them
    //    changes what is stored.
    let states = [
        (
            "revoked",
            "UPDATE agent_connections SET revoked_at=now() WHERE id=$1",
            "UPDATE agent_connections SET revoked_at=NULL WHERE id=$1",
        ),
        (
            "expired",
            "UPDATE agent_connections SET expires_at=now()-interval '1 minute' WHERE id=$1",
            "UPDATE agent_connections SET expires_at=now()+interval '1 hour' WHERE id=$1",
        ),
        (
            "archived",
            "UPDATE projects SET archived_at=now() WHERE id=$1",
            "UPDATE projects SET archived_at=NULL WHERE id=$1",
        ),
    ];
    for (case, remove, restore) in states {
        let target = if case == "archived" {
            admin_grant.project_id
        } else {
            admin_grant.id
        };
        sqlx::query(remove).bind(target).execute(&pool).await?;
        let (status, browser) = browser_get(&app, "/api/v1/web-search", &cookie).await?;
        assert_eq!(
            status.as_u16(),
            200,
            "{case} affects the connection, not the browser: {browser}"
        );
        assert_eq!(
            refusal(case, &admin.read("web-search/provider").await?),
            "unauthorized",
            "{case}"
        );
        assert_eq!(
            refusal(
                case,
                &admin
                    .call("search", "settings/instance?q=web%20search", None)
                    .await?
            ),
            "unauthorized",
            "{case}"
        );
        assert_eq!(
            refusal(case, &admin.update("web-search/provider", &change).await?),
            "unauthorized",
            "{case}"
        );
        assert_eq!(
            crate::settings::tests::stored_search(&pool).await?,
            ("auto".to_owned(), None, None),
            "{case}: a refused call changed what is stored"
        );
        sqlx::query(restore).bind(target).execute(&pool).await?;
    }
    anyhow::Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_variable_rows_match_the_variables_route() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_VARIABLE_ROWS_TEST_CHILD";
    const TEST: &str = "system_mcp::tests::postgres_variable_rows_match_the_variables_route";
    if std::env::var_os(CHILD).is_none() {
        for mode in ["ready", "unavailable"] {
            let mut child = std::process::Command::new(std::env::current_exe()?);
            child
                .args(["--exact", TEST, "--ignored", "--nocapture"])
                .env(CHILD, mode)
                .env("RUST_MIN_STACK", "33554432")
                .env_remove("STUDIO_SECRETS_KEYS_FILE")
                .env_remove("STUDIO_PROJECT_SECRETS_PROJECT")
                .env_remove("STUDIO_PROJECT_SECRETS_SECRET");
            if mode == "ready" {
                child.env(
                    "STUDIO_SECRETS_KEYS",
                    "fixture:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
                );
            } else {
                child.env_remove("STUDIO_SECRETS_KEYS");
            }
            let status = child.status()?;
            anyhow::ensure!(
                status.success(),
                "Variables fixture in {mode} mode failed: {status}"
            );
        }
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_variable_rows", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Variables owner").await?;
        let stranger = member(&state, "Variables stranger").await?;
        let call = |grant: &Grant, verb: &'static str, path: &str, body: Option<&str>| {
            let (state, grant) = (state.clone(), grant.clone());
            let mut arguments = json!({"path": path});
            if let Some(body) = body {
                arguments["body"] = json!(body);
            }
            async move {
                let guard = agent_access::operation_guard(&state, grant.id).await?;
                let response = call_as(state, grant, Some(guard), verb, arguments).await?;
                anyhow::Ok(response["result"]["structuredContent"].clone())
            }
        };

        let variable = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO project_variables(id,project_id,name,kind,value,consumers) \
             VALUES($1,$2,'API_ORIGIN','variable','https://example.test',ARRAY['build'])",
        )
        .bind(variable)
        .bind(owner.project_id)
        .execute(&pool)
        .await?;
        let row = format!("settings/project/variables/{variable}");
        let revision = |n: i64| format!("variables/{variable}?revision={n}");
        let unknown = call(&owner, "update", "settings/project/unknown?expectedValue=bad", Some("bad")).await?;
        assert_eq!(unknown["error"]["code"], "not_found", "{unknown}");
        let invalid_removal = call(&owner, "update", &format!("{row}/removal?expectedValue=1"), Some("not JSON")).await?;
        assert_eq!(invalid_removal["error"]["message"], "Provide only expectedValue when removing a row.", "{invalid_removal}");


        // Both routes answer a stale write with the page's own conflict, word for word.
        let variables_stale = call(&owner, "update", &revision(2), Some("stale")).await?;
        let settings_stale = call(
            &owner,
            "update",
            &format!("{row}?expectedValue=2"),
            Some(r#"{"value":"stale","consumers":["build"]}"#),
        )
        .await?;
        assert_eq!(
            variables_stale["error"]["code"], "conflict",
            "{variables_stale}"
        );
        assert_eq!(
            settings_stale["error"]["code"], "conflict",
            "{settings_stale}"
        );
        assert_eq!(
            variables_stale["error"]["message"], settings_stale["error"]["message"],
            "both routes word a stale write the same way"
        );

        assert!(settings_stale["error"]["recovery"].as_str().unwrap().contains("Read the setting again"));

        // One save on each route; the row and the audit trail are the writer's own.
        let first = call(&owner, "update", &revision(1), Some("https://first.test")).await?;
        assert_eq!(first["variable"]["revision"], json!(2), "{first}");
        let read = call(&owner, "read", &row, None).await?;
        assert_eq!(read["revision"], json!(2), "{read}");
        // The page's own key keeps reading once it has rows, and lists the rows search lists.
        let page = call(&owner, "read", "settings/project/variables", None).await?;
        let listed = call(&owner, "search", "settings/project?q=variables", None).await?;
        assert_eq!(page["key"], "variables", "{page}");
        let keys = |answer: &Value| { let mut keys: Vec<_> = answer["items"].as_array().into_iter().flatten().filter_map(|item| item["key"].as_str()).filter(|key| key.starts_with("variables/")).map(str::to_owned).collect(); keys.sort(); keys };
        assert!(!keys(&page).is_empty() && keys(&page) == keys(&listed), "{page} {listed}");
        // Someone else's connection reads its own project's page, never these rows.
        let other = call(&stranger, "read", "settings/project/variables", None).await?;
        assert!(keys(&page).iter().all(|key| !other.to_string().contains(key.as_str())), "{other}");
        assert_eq!(read["value"]["value"], "https://first.test", "{read}");
        let second = call(
            &owner,
            "update",
            &format!("{row}?expectedValue=2"),
            Some(r#"{"value":"https://second.test","consumers":["build"]}"#),
        )
        .await?;
        assert_eq!(second["revision"], json!(3), "{second}");
        assert_eq!(second["value"]["value"], "https://second.test", "{second}");
        let saved: Vec<Value> = sqlx::query_scalar(
            "SELECT data FROM audit_events WHERE org_id=$1 AND resource_id=$2 \
             AND action='project.variable.save' ORDER BY id",
        )
        .bind(owner.org_id)
        .bind(owner.project_id)
        .fetch_all(&pool)
        .await?;
        assert_eq!(saved.len(), 2, "one save writes one audit event: {saved:?}");
        let (from_variables, from_settings) = (&saved[0], &saved[1]);
        assert_eq!(from_variables["revision"], json!(2), "{from_variables}");
        assert_eq!(from_settings["revision"], json!(3), "{from_settings}");
        assert_eq!(from_variables["name"], from_settings["name"]);
        assert_eq!(from_variables["environment"], from_settings["environment"]);
        assert_eq!(from_variables["consumers"], from_settings["consumers"]);
        assert_eq!(
            from_variables
                .as_object()
                .map(|data| data.keys().cloned().collect::<Vec<_>>()),
            from_settings
                .as_object()
                .map(|data| data.keys().cloned().collect::<Vec<_>>()),
            "one writer, one audit shape"
        );

        // A caller outside the project is refused by both routes, and neither writes.
        let stranger_read = call(&stranger, "read", &row, None).await?;
        let stranger_update = call(&stranger, "update", &revision(3), Some("nope")).await?;
        assert_eq!(
            stranger_read["error"]["code"], "not_found",
            "{stranger_read}"
        );
        assert_eq!(
            stranger_update["error"]["code"], "not_found",
            "{stranger_update}"
        );
        let stored: String = sqlx::query_scalar("SELECT value FROM project_variables WHERE id=$1")
            .bind(variable)
            .fetch_one(&pool)
            .await?;
        assert_eq!(stored, "https://second.test");
        let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'grantId'=$1 AND data->>'operation'='settings.update' AND data->>'succeeded'='true'").bind(owner.id.to_string()).fetch_one(&pool).await?;
        assert_eq!(audited, 1);
        sqlx::query("ALTER TABLE audit_events ADD CONSTRAINT variables_fixture_rejects_success CHECK (action <> 'agent.operation' OR data->>'operation' <> 'settings.update' OR data->>'succeeded' <> 'true') NOT VALID").execute(&pool).await?;
        let refused = call(&owner, "update", &format!("{row}?expectedValue=3"), Some(r#"{"value":"rolled back","consumers":["build"]}"#)).await?;
        assert!(refused.get("error").is_some(), "{refused}");
        let read = call(&owner, "read", &row, None).await?;
        assert_eq!(read["revision"], 3);
        assert_eq!(read["value"]["value"], "https://second.test");
        sqlx::query("ALTER TABLE audit_events DROP CONSTRAINT variables_fixture_rejects_success").execute(&pool).await?;
        let wide = json!({"value":"é".repeat(32_768),"consumers":["build"]}).to_string();
        let too_wide = json!({"value":"é".repeat(32_769),"consumers":["build"]}).to_string();
        let refused = call(&owner, "update", &format!("{row}?expectedValue=3"), Some(&too_wide)).await?;
        assert_eq!(refused["error"]["code"], "invalid_input", "{refused}");
        let saved = call(&owner, "update", &format!("{row}?expectedValue=3"), Some(&wide)).await?;
        assert_eq!(saved["revision"], 4);
        let removed = call(&owner, "update", &format!("{row}/removal?expectedValue=4"), None).await?;
        assert_eq!(removed["removed"], true);
        for path in [format!("{row}/removal?expectedValue=4"), format!("variables/{variable}/removal?revision=4")] {
            let retry = call(&owner, "update", &path, None).await?;
            assert_eq!(retry["error"]["code"], "conflict", "{retry}");
        }

        use crate::variables::sealed;
        let deletes: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='project.variable.delete' AND resource_id=$1 AND data->>'name'='API_ORIGIN'")
            .bind(owner.project_id).fetch_one(&pool).await?;
        assert_eq!(deletes, 1);

        let ready = std::env::var(CHILD)? == "ready";
        sealed::register(&pool);
        assert_eq!(sealed::available(), ready);
        let fixture_keys = sealed::test_keys("fixture:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=");
        for settings_path in [false, true] {
            let secret = uuid::Uuid::new_v4();
            let credential = uuid::Uuid::new_v4();
            let reference = sealed::store_with(&pool, &fixture_keys, owner.project_id, credential, "fictional fixture", None).await?;
            sqlx::query("INSERT INTO project_variables(id,project_id,name,kind,secret_reference) VALUES($1,$2,$3,'secret',$4)")
                .bind(secret).bind(owner.project_id).bind(if settings_path { "SETTINGS_SECRET" } else { "LEGACY_SECRET" }).bind(&reference).execute(&pool).await?;
            let key = format!("settings/project/variables/{secret}");
            let read = call(&owner, "read", &key, None).await?;
            assert_eq!(read["value"], json!({"present":true}));
            assert_eq!(read["canRemove"], ready);
            let legacy = |n| format!("secrets/{secret}/removal?revision={n}");
            let settings = |n| format!("{key}/removal?expectedValue={n}");
            for path in [legacy(2), settings(2)] {
                let reply = call(&owner, "update", &path, None).await?;
                assert_eq!(reply["error"]["code"], "conflict", "{reply}");
            }
            let exists = || async {
                let row: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM project_variables WHERE id=$1)").bind(secret).fetch_one(&pool).await?;
                let ciphertext: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM app_secrets WHERE id=$1)").bind(credential).fetch_one(&pool).await?;
                anyhow::Ok((row, ciphertext))
            };
            let target = if settings_path { settings(1) } else { legacy(1) };
            let stranger_reply = call(&stranger, "update", &target, None).await?;
            let unknown_target = target.replace(&secret.to_string(), &uuid::Uuid::new_v4().to_string());
            let unknown_reply = call(&stranger, "update", &unknown_target, None).await?;
            assert_eq!(stranger_reply["error"], unknown_reply["error"]);
            assert_eq!(exists().await?, (true, true));
            if ready {
                sqlx::query("ALTER TABLE audit_events ADD CONSTRAINT variables_fixture_deny_secret_delete CHECK (action <> 'project.secret.delete') NOT VALID").execute(&pool).await?;
                assert!(call(&owner, "update", &target, None).await?.get("error").is_some());
                assert_eq!(exists().await?, (true, true), "late audit failure must keep both rows");
                sqlx::query("ALTER TABLE audit_events DROP CONSTRAINT variables_fixture_deny_secret_delete").execute(&pool).await?;
                let reply = call(&owner, "update", &target, None).await?;
                assert_eq!(reply["removed"], true, "{reply}");
                assert_eq!(exists().await?, (false, false));
                let op = if settings_path { "settings.update" } else { "secrets.remove" };
                let operations: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'grantId'=$1 AND data->>'operation'=$2 AND data->>'succeeded'='true'")
                    .bind(owner.id.to_string()).bind(op).fetch_one(&pool).await?;
                assert_eq!(operations, if settings_path { 4 } else { 1 });
            } else {
                let reply = call(&owner, "update", &target, None).await?;
                assert_eq!(reply["error"]["message"], "Project credential storage is unavailable.", "{reply}");
                assert_eq!(exists().await?, (true, true));
            }
            let events: Vec<Value> = sqlx::query_scalar("SELECT data FROM audit_events WHERE org_id=$1 AND actor_id=$2 AND resource_id=$3 AND action='project.secret.delete' AND data->>'id'=$4")
                .bind(owner.org_id).bind(owner.actor_id).bind(owner.project_id).bind(secret.to_string()).fetch_all(&pool).await?;
            assert_eq!(events, if ready { vec![json!({"id":secret,"revision":1})] } else { vec![] });
        }
        anyhow::Ok(())
    })
    .await
}
