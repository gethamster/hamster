use super::*;
use crate::system_mcp::{
    events,
    tests::{INITIALIZE, MODERN_META, ORIGIN, call_as, grant_for, request_as, state_with},
};
use crate::{agent_access, integrations::external_agents};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

const PROJECT: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
/// ChatGPT shows the model about this many characters of the app description and the start of
/// the server instructions before it discovers the tools.
const PREVIEW_CHARS: usize = 219;

fn tools_json() -> Vec<Value> {
    definitions()
        .into_iter()
        .map(|tool| serde_json::to_value(tool).unwrap())
        .collect()
}

fn conforms(card: Card, result: &Value) -> Result<(), String> {
    let validator = jsonschema::validator_for(&card.output_schema()).unwrap();
    let issues: Vec<String> = validator
        .iter_errors(&result["structuredContent"])
        .map(|e| e.to_string())
        .collect();
    if issues.is_empty() {
        Ok(())
    } else {
        Err(format!("{}: {issues:?}", card.name()))
    }
}

#[test]
fn card_tools_are_complete_and_explicit() {
    let definitions = tools_json();
    let names: Vec<&str> = definitions
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "open_decisions",
            "find_decisions",
            "show_decision",
            "capture",
            "show_thread",
            "get_guidance"
        ]
    );
    let routing = [
        "Show your team's decisions as a card",
        r#"Answer "what did we decide about X""#,
        "Show one decision record as a card",
        "Capture a decision or intent from this conversation",
        "Show a delivery thread's status as a card",
        "Show the guidance a feature or change must follow",
    ];
    for ((card, tool), start) in Card::ALL.into_iter().zip(&definitions).zip(routing) {
        let name = card.name();
        let hints = &tool["annotations"];
        for hint in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(hints[hint].is_boolean(), "{name} {hint}");
        }
        assert_eq!(hints["title"], tool["title"], "{name}");
        let meta = &tool["_meta"];
        for key in [
            "openai/toolInvocation/invoking",
            "openai/toolInvocation/invoked",
        ] {
            let text = meta[key].as_str().unwrap();
            assert!(
                !text.is_empty() && text.chars().count() <= 64,
                "{name} {key}"
            );
        }
        assert_eq!(meta["ui"]["resourceUri"], *VIEW_URI, "{name}");
        assert_eq!(meta["ui"]["visibility"], json!(["model", "app"]), "{name}");
        assert!(meta.get("openai/outputTemplate").is_none(), "{name}");
        assert!(meta.get("anthropic/alwaysLoad").is_none(), "{name}");
        let description = tool["description"].as_str().unwrap();
        assert!(description.chars().count() <= 1024, "{name}");
        assert!(description.starts_with(start), "{name}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        let refusal = tools::result(tools::error("invalid_input", 400, "No.", "Fix it."), true);
        assert_eq!(conforms(card, &refusal), Ok(()), "a refusal conforms");
        assert!(
            conforms(card, &tools::result(json!({}), false)).is_err(),
            "{name}: an empty result does not"
        );
    }
    let open = &definitions[0];
    assert_eq!(
        open["_meta"]["openai/ui"]["entrypoints"],
        json!([{"type":"global"},{"type":"thread"}])
    );
    assert!(
        jsonschema::validator_for(&open["inputSchema"])
            .unwrap()
            .is_valid(&json!({}))
    );
    assert!(
        definitions[1..]
            .iter()
            .all(|tool| tool["_meta"].get("openai/ui").is_none())
    );
    let capture = &definitions[3]["annotations"];
    assert_eq!(
        (
            &capture["readOnlyHint"],
            &capture["destructiveHint"],
            &capture["openWorldHint"]
        ),
        (&json!(false), &json!(false), &json!(true))
    );
}

#[test]
fn chatgpt_instructions_route_in_the_preview() {
    let instructions = instructions();
    let preview: String = instructions.chars().take(PREVIEW_CHARS).collect();
    assert!(preview.contains("capture"), "{preview}");
    assert!(preview.contains("find_decisions"), "{preview}");
    assert!(instructions.ends_with(crate::system_mcp::server::INSTRUCTIONS));
    assert!(instructions.starts_with(&format!("{ROUTING}\n\n")));
}

#[test]
fn resource_meta_and_shell() {
    let listed = serde_json::to_value(resource("https://acme.example", true)).unwrap();
    let read = serde_json::to_value(contents("https://acme.example", true)).unwrap();
    assert_eq!(listed["mimeType"], "text/html;profile=mcp-app");
    assert_eq!(read["mimeType"], listed["mimeType"]);
    assert_eq!(listed["uri"], *VIEW_URI);
    assert_eq!(read["uri"], *VIEW_URI);
    assert_eq!(listed["_meta"], read["_meta"]);
    let meta = &listed["_meta"];
    let csp = &meta["ui"]["csp"];
    assert_eq!(csp["resourceDomains"], json!(["https://acme.example"]));
    assert_eq!(csp["connectDomains"], json!([]));
    assert_eq!(csp["frameDomains"], json!([]));
    assert_eq!(
        meta["openai/widgetCSP"]["redirect_domains"],
        json!(["https://acme.example"])
    );
    assert_eq!(meta["ui"]["domain"], "https://acme.example");
    assert_eq!(meta["openai/widgetDomain"], "https://acme.example");
    assert_eq!(meta["ui"]["prefersBorder"], true);
    assert_eq!(meta["openai/ui"]["preferredDisplayMode"], "inline");

    let other = serde_json::to_value(resource("https://acme.example", false)).unwrap();
    let other_read = serde_json::to_value(contents("https://acme.example", false)).unwrap();
    assert_eq!(other["_meta"], other_read["_meta"]);
    assert!(other["_meta"]["ui"].get("domain").is_none());
    assert!(other["_meta"].get("openai/widgetDomain").is_none());
    assert_eq!(
        other["_meta"]["ui"]["csp"]["resourceDomains"],
        json!(["https://acme.example"])
    );

    let local =
        serde_json::to_value(resource("http://localhost:18420", true)).unwrap()["_meta"].clone();
    assert!(local["ui"].get("domain").is_none());
    assert!(local.get("openai/widgetDomain").is_none());

    let shell = read["text"].as_str().unwrap();
    assert!(shell.contains(&format!(
        r#"src="https://acme.example/chatgpt/{VIEW_VERSION}/view.js""#
    )));
    assert!(shell.contains(&format!(
        r#"href="https://acme.example/chatgpt/{VIEW_VERSION}/view.css""#
    )));
    assert!(shell.contains(r#"<div id="root"></div>"#));
    assert!(VIEW_URI.ends_with(&format!("-{VIEW_VERSION}.html")));
    assert_eq!(*ASSET_PATH, format!("/chatgpt/{VIEW_VERSION}"));
}

fn translated(card: Card, arguments: Value) -> Translated {
    card.request(&arguments)
        .unwrap_or_else(|refusal| panic!("{}: {refusal}", card.name()))
}

fn routed(translated: &Translated) -> tools::Call {
    match tools::route(translated.verb, &translated.arguments) {
        Ok(tools::Resolved::Call(call)) => call,
        Ok(tools::Resolved::Ontology) => panic!("cards never read the ontology"),
        Err(refusal) => panic!("{} did not route: {refusal}", translated.arguments),
    }
}

#[test]
fn cards_translate_to_one_routed_operation() {
    let document = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let cases = [
        (
            Card::OpenDecisions,
            json!({}),
            "knowledge.list",
            json!({"types":["decision"],"proposed":"any","limit":500}),
        ),
        (
            Card::FindDecisions,
            json!({"query":"retries? a&b #1 100% c+d"}),
            "knowledge.search",
            json!({"query":"retries? a&b #1 100% c+d","types":["decision"],"limit":8}),
        ),
        (
            Card::ShowDecision,
            json!({"document_id":document}),
            "knowledge.get",
            json!({"id":document.to_string()}),
        ),
        (
            Card::ShowThread,
            json!({"thread_id":thread}),
            "team.get",
            json!({"threadId":thread.to_string()}),
        ),
        (Card::ShowThread, json!({}), "threads.list", json!({})),
        (
            Card::GetGuidance,
            json!({"request":"A billing page"}),
            "knowledge.context",
            json!({"request":"A billing page"}),
        ),
    ];
    for (card, arguments, operation, expected) in cases {
        let call = routed(&translated(card, arguments));
        assert_eq!(call.operation(), operation, "{}", card.name());
        assert_eq!(call.arguments, expected, "{}", card.name());
    }

    for (card, arguments) in [
        (Card::OpenDecisions, json!({"x":1})),
        (Card::FindDecisions, json!({"query":""})),
        (Card::ShowDecision, json!({"document_id":"not-a-uuid"})),
        (
            Card::Capture,
            json!({"kind":"idea","title":"t","statement":"s"}),
        ),
        (Card::Capture, json!({"kind":"decision","title":"t"})),
        (Card::ShowThread, json!({"thread_id":"x"})),
        (Card::GetGuidance, json!({})),
    ] {
        let Err(refusal) = card.request(&arguments) else {
            panic!("{} accepted {arguments}", card.name());
        };
        assert_eq!(refusal["isError"], true, "{}", card.name());
        assert_eq!(
            refusal["structuredContent"]["error"]["code"],
            "invalid_input",
            "{}: {refusal}",
            card.name()
        );
    }
}

#[test]
fn a_capture_is_one_keyed_ask_for_its_wording() {
    let fixture = json!({
        "kind": "decision",
        "title": "Ship CSV export before Parquet",
        "statement": "We ship CSV export first and add Parquet later.",
        "rationale": "Most customers open exports in spreadsheets.",
    });
    let capture = routed(&translated(Card::Capture, fixture.clone()));
    assert_eq!(capture.operation(), "chief.start");
    let key = capture.arguments["idempotencyKey"]
        .as_str()
        .unwrap()
        .to_owned();
    let again = routed(&translated(Card::Capture, fixture.clone()));
    assert_eq!(
        again.arguments["idempotencyKey"], key,
        "the same wording is the same ask"
    );
    for field in ["kind", "title", "statement", "rationale", "context"] {
        let mut changed = fixture.clone();
        changed[field] = json!(if field == "kind" { "intent" } else { "other" });
        let changed = routed(&translated(Card::Capture, changed));
        assert_ne!(
            changed.arguments["idempotencyKey"], key,
            "{field} changes the key"
        );
    }
    let message = capture.arguments["message"].as_str().unwrap();
    for part in [
        "Title: Ship CSV export before Parquet\n",
        "Decision: We ship CSV export first and add Parquet later.\n",
        "Why: Most customers open exports in spreadsheets.\n",
        "None given.",
        "Do not start delivery.",
        "your team's own type for it: its type for decisions.",
    ] {
        assert!(message.contains(part), "{part:?} in {message}");
    }
    let intent = routed(&translated(
        Card::Capture,
        json!({"kind":"intent","title":"T","statement":"S"}),
    ));
    let message = intent.arguments["message"].as_str().unwrap();
    assert!(
        message.contains("\nIntent: S\nWhy: Not stated.\n"),
        "{message}"
    );
    // A deploy that changes the message template makes the same wording a new ask, not a
    // conflict with the key the earlier template's ask used.
    let input: CaptureInput = serde_json::from_value(fixture).unwrap();
    let current = input.message();
    assert_eq!(input.key(&current), key, "the key covers the message sent");
    let earlier = current.replace(
        "using your team's own type for it: its type for decisions",
        "with type: decision",
    );
    assert_ne!(earlier, current);
    let before_deploy = input.key(&earlier);
    assert_ne!(before_deploy, key, "a changed template is a new ask");
    for key in [&key, &before_deploy] {
        assert!(
            key.len() == 40
                && key
                    .strip_prefix("capture-")
                    .is_some_and(|hex| hex.chars().all(|c| c.is_ascii_hexdigit())),
            "{key} fits chief.start's idempotencyKey"
        );
    }
    assert_eq!(Card::Capture.wait(), Some(CAPTURE_WAIT));
    assert_eq!(Card::FindDecisions.wait(), None);
}

fn doc(title: &str, standing: &str) -> Value {
    let id = Uuid::new_v4();
    json!({"id": id, "path": format!("decisions/{id}.md"), "type": "decision", "title": title, "standing": standing, "snippet": "", "studioUrl": "https://studio.example/#x"})
}

fn card_of(card: Card, arguments: Value, content: Value) -> Value {
    let result = translated(card, arguments).card(card, content, "https://studio.example", PROJECT);
    conforms(card, &result).unwrap_or_else(|error| panic!("{error} in {result}"));
    result
}

#[test]
fn card_results_follow_the_contract() {
    let page = format!("https://studio.example/#knowledge&project={PROJECT}");
    let mut documents = vec![
        doc("b accepted", "accepted"),
        doc("z historical", "historical"),
        doc("B proposed", "proposed"),
        doc("a accepted", "accepted"),
        doc("a proposed", "proposed"),
    ];
    documents.extend((0..40).map(|n| doc(&format!("r{n:02}"), "reference")));
    let listed = card_of(
        Card::OpenDecisions,
        json!({}),
        json!({"revision":null,"documents":documents,"untrusted":["documents"]}),
    );
    assert_eq!(
        listed["_meta"][CARD_META],
        json!({"kind":"decisions","title":"Decisions"})
    );
    let content = &listed["structuredContent"];
    let titles: Vec<&str> = content["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles.len(), OPEN_LIMIT);
    assert_eq!(
        titles[..5],
        [
            "a proposed",
            "B proposed",
            "a accepted",
            "b accepted",
            "r00"
        ]
    );
    assert_eq!(content["total"], 45, "the count before the card's limit");
    assert_eq!(content["studioUrl"], page);
    assert_eq!(content["untrusted"], json!(["decisions"]));
    assert_eq!(
        listed["content"][0]["text"],
        content.to_string(),
        "the model reads the same card"
    );

    let found = card_of(
        Card::FindDecisions,
        json!({"query":"checkout"}),
        json!({"revision":"r","results":[doc("Retry once","accepted")],"untrusted":["results"]}),
    );
    assert_eq!(found["_meta"][CARD_META]["kind"], "decisions");
    assert_eq!(found["structuredContent"]["query"], "checkout");
    assert_eq!(
        found["structuredContent"]["decisions"][0]["title"],
        "Retry once"
    );

    let id = Uuid::new_v4();
    let decision = card_of(
        Card::ShowDecision,
        json!({"document_id":id}),
        json!({"revision":"r","document":{"id":id,"path":"decisions/a.md","type":"decision","title":"Retry","standing":"proposed","content":"# Retry","rationale":null,"studioUrl":"https://studio.example/#x"},"links":{"outgoing":[],"backlinks":[],"unresolved":[]},"untrusted":["document"]}),
    );
    assert_eq!(
        decision["_meta"][CARD_META],
        json!({"kind":"decision","title":"Decision"})
    );

    let capture = card_of(
        Card::Capture,
        json!({"kind":"decision","title":"T","statement":"S"}),
        json!({"invocationId":id,"createdAt":"2026-11-04T00:00:00.000Z","status":"input_required","inputRequests":{"r1":{"prompt":"Which?"}},"untrusted":["inputRequests"]}),
    );
    assert_eq!(capture["structuredContent"]["studioUrl"], page);
    assert_eq!(capture["_meta"][CARD_META]["kind"], "capture");

    let status = json!({"threadId":id,"title":null,"attention":null,"questions":[],"deliveries":[],"recovery":null,"studioUrl":"https://studio.example/#thread=x","untrusted":["questions"]});
    let thread = card_of(Card::ShowThread, json!({"thread_id":id}), status.clone());
    assert_eq!(
        thread["structuredContent"], status,
        "a thread status is the card as is"
    );
    assert_eq!(
        thread["_meta"][CARD_META],
        json!({"kind":"thread","title":"Delivery thread"})
    );
    let row = json!({"id":id,"title":"CSV export"});
    let threads = card_of(Card::ShowThread, json!({}), json!([row]));
    assert_eq!(
        threads["structuredContent"],
        json!({"threads":[row],"studioUrl":page,"untrusted":["threads"]})
    );
    assert_eq!(threads["_meta"][CARD_META]["kind"], "threads");
    assert_eq!(
        tools::for_era(threads.clone(), false),
        threads,
        "an object in every era"
    );

    let guidance = card_of(
        Card::GetGuidance,
        json!({"request":"A billing page"}),
        json!({"request":"A billing page","applicableDecisions":[],"method":[],"openProposals":[],"openQuestions":[],"selection":{"complete":true},"untrusted":["request"]}),
    );
    assert_eq!(guidance["_meta"][CARD_META]["kind"], "guidance");
    assert_eq!(guidance["structuredContent"]["studioUrl"], page);

    let mut missing = status;
    missing.as_object_mut().unwrap().remove("studioUrl");
    assert!(
        conforms(Card::ShowThread, &tools::result(missing, false)).is_err(),
        "a required field can't be left out"
    );
}

async fn chatgpt_state() -> anyhow::Result<AppState> {
    state_with(
        "/nonexistent".as_ref(),
        vec![agent_access::OAuthClient {
            client_id: "chatgpt-fixture".into(),
            name: "ChatGPT".into(),
            provider: "openai".into(),
            redirect_uris: vec![agent_access::CHATGPT_REDIRECT_URI.into()],
        }],
    )
    .await
}

#[tokio::test]
async fn mcp_apps_surface_is_gated() -> anyhow::Result<()> {
    let state = chatgpt_state().await?;
    let era = [("mcp-protocol-version", "2025-06-18")];
    let rpc = |grant: Grant, method: &str, params: Value| {
        let state = state.clone();
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        async move {
            let headers: &[(&str, &str)] = if body["method"] == "initialize" {
                &[]
            } else {
                &era
            };
            request_as(state, grant, None, body, headers).await
        }
    };
    let initialize: Value = serde_json::from_str::<Value>(INITIALIZE)?["params"].clone();
    let view = json!({"uri": *VIEW_URI});

    let chatgpt = || grant_for("chatgpt-fixture");
    let listed = rpc(chatgpt(), "tools/list", json!({})).await?;
    let listed = listed["result"]["tools"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 12);
    assert_eq!(
        listed[6..],
        tools_json()[..],
        "the SDK passes every card field through"
    );
    let resources = rpc(chatgpt(), "resources/list", json!({})).await?;
    let resources = resources["result"]["resources"].as_array().unwrap().clone();
    assert_eq!(resources.len(), 2);
    assert_eq!(resources[1], serde_json::to_value(resource(ORIGIN, true))?);
    let read = rpc(chatgpt(), "resources/read", view.clone()).await?;
    assert_eq!(
        read["result"]["contents"][0],
        serde_json::to_value(contents(ORIGIN, true))?,
        "{read}"
    );
    let handshake = rpc(chatgpt(), "initialize", initialize.clone()).await?;
    assert_eq!(handshake["result"]["instructions"], instructions());
    let invalid = call_as(
        state.clone(),
        chatgpt(),
        None,
        "show_decision",
        json!({"document_id":"x"}),
    )
    .await?;
    assert_eq!(invalid["result"]["isError"], true, "{invalid}");
    assert_eq!(
        invalid["result"]["structuredContent"]["error"]["code"],
        "invalid_input"
    );

    let other = || grant_for("claude-code");
    let listed = rpc(other(), "tools/list", json!({})).await?;
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 6);
    let resources = rpc(other(), "resources/list", json!({})).await?;
    assert_eq!(
        resources["result"]["resources"].as_array().unwrap().len(),
        1
    );
    let handshake = rpc(other(), "initialize", initialize).await?;
    assert_eq!(
        handshake["result"]["instructions"],
        crate::system_mcp::server::INSTRUCTIONS
    );
    let card = call_as(state.clone(), other(), None, "open_decisions", json!({})).await?;
    assert_eq!(card["error"]["code"], -32602, "{card}");
    assert_eq!(
        card["error"]["message"],
        tools::unknown_tool("open_decisions")
    );
    let read = rpc(other(), "resources/read", view).await?;
    assert_eq!(read["error"]["code"], -32002, "{read}");

    let discover = |grant: Grant| {
        let body = serde_json::from_str::<Value>(&format!(
            r#"{{"jsonrpc":"2.0","id":"d","method":"server/discover","params":{{{MODERN_META}}}}}"#
        ));
        let state = state.clone();
        async move {
            let headers = [
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "server/discover"),
            ];
            request_as(state, grant, None, body?, &headers).await
        }
    };
    assert_eq!(
        discover(chatgpt()).await?["result"]["instructions"],
        instructions()
    );
    assert_eq!(
        discover(other()).await?["result"]["instructions"],
        crate::system_mcp::server::INSTRUCTIONS
    );
    Ok(())
}

/// When the connection can't be classified (here a registered client whose lookup reaches no
/// database), listings fall back to the plain surface, but a card call or the view's read is
/// a retryable `unavailable`, never an unknown tool or resource.
#[tokio::test]
async fn a_failed_classification_is_retryable_for_cards() -> anyhow::Result<()> {
    // A database that answers nothing, quickly.
    let state = AppState {
        pool: sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://127.0.0.1:1/unused")?,
        ..chatgpt_state().await?
    };
    let grant = || grant_for(&format!("dcr_{}", "u".repeat(43)));
    let era = [("mcp-protocol-version", "2025-06-18")];
    let rpc = |method: &str, params: Value| {
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        request_as(state.clone(), grant(), None, body, &era)
    };
    let listed = rpc("tools/list", json!({})).await?;
    assert_eq!(
        listed["result"]["tools"].as_array().unwrap().len(),
        6,
        "{listed}"
    );
    let card = call_as(state.clone(), grant(), None, "open_decisions", json!({})).await?;
    let error = &card["result"]["structuredContent"]["error"];
    assert_eq!(card["result"]["isError"], true, "{card}");
    assert_eq!(
        (&error["code"], &error["retryable"]),
        (&json!("unavailable"), &json!(true))
    );
    let read = rpc("resources/read", json!({"uri": *VIEW_URI})).await?;
    assert_eq!(
        read["error"]["data"],
        json!({"code":"unavailable","retryable":true}),
        "{read}"
    );
    let unknown = call_as(state.clone(), grant(), None, "not_a_card", json!({})).await?;
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    Ok(())
}

#[tokio::test]
async fn view_assets_are_served_cross_origin() -> anyhow::Result<()> {
    let web = tempfile::tempdir()?;
    let assets = web.path().join("chatgpt").join(VIEW_VERSION);
    std::fs::create_dir_all(&assets)?;
    std::fs::write(assets.join("view.js"), "export {};")?;
    std::fs::write(web.path().join("index.html"), "<!doctype html>studio")?;
    let app = crate::router(state_with(web.path(), vec![]).await?);
    let get = |path: String| {
        let app = app.clone();
        async move {
            app.oneshot(Request::builder().uri(path).body(Body::empty())?)
                .await
                .map_err(anyhow::Error::from)
        }
    };
    let served = get(format!("{}/view.js", *ASSET_PATH)).await?;
    assert_eq!(served.status(), StatusCode::OK);
    let headers = served.headers();
    assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()?
            .starts_with("text/javascript")
    );
    let body = axum::body::to_bytes(served.into_body(), 1024).await?;
    assert_eq!(&body[..], b"export {};");
    let missing = get(format!("{}/view.css", *ASSET_PATH)).await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(missing.into_body(), 1024).await?;
    assert!(body.is_empty(), "never the web app: {body:?}");
    // Other unknown paths still get the web app.
    let app_page = get("/settings".into()).await?;
    let body = axum::body::to_bytes(app_page.into_body(), 1024).await?;
    assert_eq!(&body[..], b"<!doctype html>studio");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_card_tools_run_under_the_grant() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_card_tools", card_paths).await
}

/// A member's grant as a ChatGPT connection: its connection's client registered only
/// ChatGPT's callback.
async fn as_chatgpt(pool: &sqlx::PgPool, grant: &mut Grant, client: &str) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO agent_oauth_registrations(client_id,name,redirect_uris,expires_at) VALUES($1,'ChatGPT',$2,now()+interval '1 day') ON CONFLICT DO NOTHING")
        .bind(client)
        .bind(vec![agent_access::CHATGPT_REDIRECT_URI])
        .execute(pool)
        .await?;
    sqlx::query("UPDATE agent_connections SET client_id=$2 WHERE id=$1")
        .bind(grant.id)
        .bind(client)
        .execute(pool)
        .await?;
    grant.client_id = client.into();
    Ok(())
}

async fn card_paths(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{member, state_for, work};
    let state = state_for(pool.clone()).await?;
    let client = format!("dcr_{}", "c".repeat(43));
    let mut owner = member(&state, "Owner").await?;
    let mut outsider = member(&state, "Outsider").await?;
    as_chatgpt(&pool, &mut owner, &client).await?;
    as_chatgpt(&pool, &mut outsider, &client).await?;
    let (thread, _) = work(&pool, &owner).await?;
    let call = |grant: &Grant, name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let ok = |name: &'static str, result: &Value| {
        let card = Card::parse(name).unwrap();
        assert_eq!(result["isError"], false, "{name}: {result}");
        conforms(card, result).unwrap_or_else(|error| panic!("{error} in {result}"));
    };
    let page = links::knowledge_page(state.config.origin(), owner.project_id);

    let decisions = call(&owner, "open_decisions", json!({})).await?;
    ok("open_decisions", &decisions);
    assert_eq!(
        decisions["structuredContent"],
        json!({"revision":null,"total":0,"decisions":[],"studioUrl":page,"untrusted":["decisions"]})
    );

    // Published knowledge: one decision among better-matching goals.
    let decision = Uuid::new_v4();
    let okf = |kind: &str, title: &str, body: &str| {
        format!(
            "---\ntype: {kind}\ntitle: {title:?}\nsupabuild:\n  status: proposed\n---\n{body}\n"
        )
    };
    let mut files = vec![
        json!({"id":decision,"path":"decisions/retries.md","content":okf("Decision","Retry failed checkouts once","A failed checkout is tried again once.")}),
    ];
    files.extend((0..3).map(|n| json!({"id":Uuid::new_v4(),"path":format!("goals/retries-{n}.md"),"content":okf("Goal",&format!("Checkout retries {n}"),"Checkout retries checkout retries.")})));
    let guard = agent_access::operation_guard(&state, owner.id).await?;
    external_agents::perform(
        &state,
        guard,
        &owner,
        "knowledge.publish",
        &json!({"operationId":"cards-seed","expectedRevision":null,"files":files}),
    )
    .await?;

    // Captures use the team's own types: every proposal is awaiting a person, beside the
    // decisions, and each keeps its type.
    let home = call(&owner, "open_decisions", json!({})).await?;
    ok("open_decisions", &home);
    let rows = home["structuredContent"]["decisions"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        4,
        "the decision and the three proposed goals: {home}"
    );
    assert!(rows.iter().all(|row| row["standing"] == "proposed"));
    assert!(
        rows.iter()
            .any(|row| row["id"] == json!(decision) && row["type"] == "Decision")
    );
    assert_eq!(rows.iter().filter(|row| row["type"] == "Goal").count(), 3);

    let found = call(
        &owner,
        "find_decisions",
        json!({"query":"checkout retries"}),
    )
    .await?;
    ok("find_decisions", &found);
    let ids: Vec<&Value> = found["structuredContent"]["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| &d["id"])
        .collect();
    assert_eq!(
        ids,
        [&json!(decision)],
        "only decisions, though goals match better: {found}"
    );
    assert_eq!(found["_meta"][CARD_META]["kind"], "decisions");

    let shown = call(&owner, "show_decision", json!({"document_id":decision})).await?;
    ok("show_decision", &shown);
    let document = &shown["structuredContent"]["document"];
    assert_eq!(document["title"], "Retry failed checkouts once");
    assert_eq!(document["standing"], "proposed");
    assert!(
        document["studioUrl"]
            .as_str()
            .unwrap()
            .contains(&decision.to_string())
    );
    let foreign = call(&outsider, "show_decision", json!({"document_id":decision})).await?;
    assert_eq!(foreign["isError"], true, "{foreign}");
    assert_eq!(
        foreign["structuredContent"]["error"]["code"], "not_found",
        "another project's decision is not found"
    );

    let status = call(&owner, "show_thread", json!({"thread_id": thread})).await?;
    ok("show_thread", &status);
    assert_eq!(status["structuredContent"]["threadId"], json!(thread));
    assert_eq!(status["structuredContent"]["title"], "Events");
    assert!(
        status["structuredContent"]["untrusted"]
            .as_array()
            .unwrap()
            .contains(&json!("title"))
    );
    let listed = call(&owner, "show_thread", json!({})).await?;
    ok("show_thread", &listed);
    let row = listed["structuredContent"]["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == json!(thread))
        .cloned()
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(
        row["title"], status["structuredContent"]["title"],
        "one thread, one title"
    );
    assert_eq!(listed["structuredContent"]["studioUrl"], page);

    // One thread gives one answer: a new thread still shaping its idea, with no team work,
    // and the delegated one, read as the list's row and as a status.
    let idea = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(idea).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','CSV export for reports','CSV export')")
        .bind(idea).execute(&pool).await?;
    let listed = call(&owner, "show_thread", json!({})).await?;
    for id in [idea, thread] {
        let row = listed["structuredContent"]["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == json!(id))
            .cloned()
            .unwrap_or_else(|| panic!("{listed}"));
        let status = call(&owner, "show_thread", json!({"thread_id": id})).await?;
        ok("show_thread", &status);
        let attention = &status["structuredContent"]["attention"];
        assert_eq!(
            (&attention["stage"], &attention["state"]),
            (&row["stage"], &row["state"]),
            "the status and the list agree: {status}"
        );
    }
    let shaping = call(&owner, "show_thread", json!({"thread_id": idea})).await?;
    let attention = &shaping["structuredContent"]["attention"];
    assert_eq!(
        (&attention["stage"], &attention["state"]),
        (&json!("Shape the idea"), &json!("Needs you"))
    );

    // A failed execution whose sources this viewer can't read: its status hides the outcome
    // exactly as the list row does.
    let restricted = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
        .bind(restricted).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id)
        .bind(json!({"backend":{"summary":{"status":"failed"}}}))
        .execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief,phase) VALUES($1,'work','Private export','Private export','building')")
        .bind(restricted).execute(&pool).await?;
    sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation,evidence) VALUES($1,$2,$3,'run-restricted','submit-restricted',$4)")
        .bind(restricted).bind(owner.org_id).bind(owner.project_id)
        .bind(json!({"inputSourceResourceIds":[Uuid::new_v4()]}))
        .execute(&pool).await?;
    let listed = call(&owner, "show_thread", json!({})).await?;
    let row = listed["structuredContent"]["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == json!(restricted))
        .cloned()
        .unwrap_or_else(|| panic!("{listed}"));
    let status = call(&owner, "show_thread", json!({"thread_id": restricted})).await?;
    ok("show_thread", &status);
    let attention = &status["structuredContent"]["attention"];
    for (stage, state) in [
        (&row["stage"], &row["state"]),
        (&attention["stage"], &attention["state"]),
    ] {
        assert_eq!(
            (stage, state),
            (&json!("Execution access restricted"), &json!("Needs you")),
            "never the hidden outcome: {row} {status}"
        );
    }

    let guidance = call(
        &owner,
        "get_guidance",
        json!({"request":"Add saved carts."}),
    )
    .await?;
    ok("get_guidance", &guidance);

    // The same capture, approved twice, reaches Discovery as one keyed ask, which Studio
    // delivers at most once; a new wording is another ask. This fixture has no Discovery
    // agent, so each call is refused after the key is recorded.
    let capture = json!({"kind":"decision","title":"CSV first","statement":"We ship CSV export before Parquet."});
    let first = call(&owner, "capture", capture.clone()).await?;
    assert_eq!(
        first["structuredContent"]["error"]["retryable"], true,
        "{first}"
    );
    call(&owner, "capture", capture.clone()).await?;
    let mut changed = capture;
    changed["statement"] = json!("We ship Parquet first.");
    call(&owner, "capture", changed).await?;
    let keys: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT data->>'operationId' FROM audit_events WHERE action='agent.operation' AND data->>'operation'='chief.start' AND data->>'grantId'=$1 ORDER BY id",
    )
    .bind(owner.id.to_string())
    .fetch_all(&pool)
    .await?;
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert_eq!(keys[0], keys[1], "the same wording is the same ask");
    assert_ne!(keys[0], keys[2], "a new wording is a new ask");
    assert!(keys.iter().flatten().all(|key| key.starts_with("capture-")));
    Ok(())
}
