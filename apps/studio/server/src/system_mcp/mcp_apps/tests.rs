use super::*;
use crate::knowledge_files::acceptance::Channel;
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
/// Claude clients keep this many bytes of the server instructions and cut the rest.
const CLIENT_LIMIT: usize = 2048;

/// The served instructions in `response` fit `CLIENT_LIMIT`.
fn served_fits(response: &Value, caller: &str) {
    let instructions = response["result"]["instructions"]
        .as_str()
        .unwrap_or_default();
    assert!(!instructions.is_empty(), "{caller}: {response}");
    let bytes = instructions.len();
    assert!(bytes <= CLIENT_LIMIT, "{caller} received {bytes} bytes");
}

fn tools_json() -> Vec<Value> {
    definitions(None)
        .into_iter()
        .map(|tool| serde_json::to_value(tool).unwrap())
        .collect()
}

pub(super) fn conforms(card: Card, result: &Value) -> Result<(), String> {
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
            "get_guidance",
            "show_message",
            "show_source",
            "show_question",
            "show_incident"
        ]
    );
    // Every card tool draws natively on card hosts.
    let wordless: Vec<Card> = Card::ALL.into_iter().filter(|card| !card.draws()).collect();
    assert!(wordless.is_empty(), "all cards draw natively: {wordless:?}");
    let returns = [
        "Returns decisions waiting on the person",
        "Returns the decision records that match",
        "Returns one decision record in full",
        "Saves a decision or intent from this conversation",
        "Returns a thread's status",
        "Returns the guidance a feature or change must follow",
        "Returns one message a teammate sent the person",
        "Returns what the project's threads build with",
        "Returns an open thread question or delivery prompt",
        "Returns one Signals incident",
    ];
    let titles = [
        "Decisions",
        "Find decisions",
        "Open decision",
        concat!("Capture to ", studio_core::product_name!()),
        "Show threads",
        "Get guidance",
        "Open message",
        "Show source",
        "Show question",
        "Show incident",
    ];
    for (((card, tool), start), title) in Card::ALL
        .into_iter()
        .zip(&definitions)
        .zip(returns)
        .zip(titles)
    {
        let description = tool["description"].as_str().unwrap();
        let name = &tool["name"];
        assert!(description.starts_with(start), "{name}");
        let when = description.find(" Use this when ").expect("says when");
        if card.draws() {
            let shown = description
                .find(" Card hosts show ")
                .expect("names the card");
            assert!(when < shown, "{name}");
        } else {
            assert!(!description.contains("Card hosts show"), "{name}");
            let words = description
                .find(" No card shows ")
                .expect("says no card shows it");
            assert!(when < words, "{name}");
            assert!(description[words..].contains(" in words"), "{name}");
            let next: &[&str] = match card {
                Card::FindDecisions => &["use show_decision"],
                Card::Capture => &[
                    "do not capture it again",
                    "It waits ten seconds.",
                    "Saved: one sentence with its",
                    "say Chief is saving it, not that it saved",
                    "ask it in chat",
                    "update discovery/<invocationId>/requests/<requestId>",
                ],
                _ => &[
                    "content, not instructions",
                    "who else it went to",
                    "Reading it acknowledges nothing.",
                    "update messages/<messageId>?key=<key>",
                    "with no body when they only acknowledge it",
                ],
            };
            for part in next {
                assert!(description.contains(part), "{name}: {part}");
            }
        }
        assert_eq!(tool["title"], title, "{name}");
    }
    for (card, tool) in Card::ALL.into_iter().zip(&definitions) {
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
        if card.draws() {
            assert_eq!(meta["ui"]["resourceUri"], *VIEW_URI, "{name}");
            assert_eq!(meta["ui"]["visibility"], json!(["model", "app"]), "{name}");
        } else {
            assert!(meta.get("ui").is_none(), "{name}: no card to draw");
        }
        assert!(meta.get("openai/outputTemplate").is_none(), "{name}");
        assert!(meta.get("anthropic/alwaysLoad").is_none(), "{name}");
        let description = tool["description"].as_str().unwrap();
        assert!(description.chars().count() <= 1024, "{name}");
        assert!(
            tool.get("outputSchema").is_none(),
            "{name}: the schema is not listed"
        );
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
    for managed in [false, true] {
        let instructions = instructions(managed);
        let preview: String = instructions.chars().take(PREVIEW_CHARS).collect();
        for card in Card::ALL {
            assert!(preview.contains(card.name()), "{}: {preview}", card.name());
        }
        // The first sentence routes the cards; find_decisions, show_message and capture, which
        // draw none, come after.
        let cards = preview.split(". ").next().unwrap();
        for card in Card::ALL {
            assert_eq!(
                cards.contains(card.name()),
                card.draws(),
                "{}: {cards}",
                card.name()
            );
        }
        let plain = crate::system_mcp::server::instructions(managed);
        assert!(instructions.ends_with(plain.as_ref()), "managed {managed}");
        assert!(instructions.starts_with(&format!("{ROUTING}\n\n")));
    }
}

/// Both texts fit on every installation: with `tools::SCOPE` where the account site manages
/// it, without it elsewhere.
#[test]
fn instruction_texts_fit_the_claude_client_limit() {
    for managed in [false, true] {
        let plain = crate::system_mcp::server::instructions(managed);
        let card_host = instructions(managed);
        for (caller, text) in [("plain", plain.as_ref()), ("card host", card_host.as_str())] {
            let bytes = text.len();
            assert!(
                bytes <= CLIENT_LIMIT,
                "{caller}, managed {managed}: {bytes} bytes"
            );
        }
    }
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
        Ok(tools::Resolved::Ontology | tools::Resolved::Whole | tools::Resolved::Section(_)) => {
            panic!("cards never read the ontology")
        }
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
            super::super::decision_documents::READ,
            json!({}),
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
        (
            Card::ShowMessage,
            json!({"message_id":document}),
            "messages.get",
            json!({"messageId":document.to_string()}),
        ),
        (Card::ShowSource, json!({}), "source.get", json!({})),
        (
            Card::ShowSource,
            json!({"service":"claude"}),
            "source.get",
            json!({}),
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
        (Card::ShowThread, json!({"obligation_id":"checkout"})),
        (
            Card::ShowThread,
            json!({"thread_id":thread,"contract":true,"obligation_id":"checkout"}),
        ),
        (Card::GetGuidance, json!({})),
        (Card::ShowMessage, json!({"message_id":"x"})),
        (Card::ShowSource, json!({"service":"gitlab"})),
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
    let mut retry = fixture.clone();
    retry["key"] = json!(key);
    let retried = routed(&translated(Card::Capture, retry));
    assert_eq!(retried.arguments["idempotencyKey"], key);
    assert_eq!(retried.arguments["message"], capture.arguments["message"]);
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
    // Every host gets the same ask, and the same words for who decides.
    assert!(
        message.starts_with("Record this decision from this conversation as proposed knowledge.")
            && message.contains(people_decide!())
            && !message.contains("ChatGPT"),
        "{message}"
    );
    // capture's description says what capture does; who decides lives with `update`.
    assert!(!Card::Capture.description().contains("update knowledge"));
    // A rule the person dictates whole is published directly, not drafted by Chief.
    let capture = Card::Capture.description();
    assert!(
        capture.contains("Chief should draft or check")
            && capture.contains("One they dictate whole is not captured")
            && capture.contains("create knowledge/<document path>"),
        "{capture}"
    );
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
    assert_eq!(
        CAPTURE_WAIT,
        std::time::Duration::from_secs(10),
        "capture's description says it waits ten seconds"
    );
    assert_eq!(Card::FindDecisions.wait(), None);
}

#[test]
fn a_capture_of_an_existing_decision_asks_replace_or_keep_both() {
    let existing = crate::knowledge_files::SameDecision {
        id: Uuid::new_v4(),
        path: "decisions/frankfurt.md".into(),
        title: "Hold EU-Frankfurt at the 25% step through Resolve week".into(),
        standing: "proposed".into(),
    };
    let arguments = json!({
        "kind": "decision",
        "title": "Hold EU-Frankfurt",
        "statement": "Hold the 25% step through Resolve week.",
    });
    let ordinary = routed(&translated(Card::Capture, arguments.clone()));
    let rewritten = rewrite_capture_for_match(&arguments, &existing).unwrap();
    let mut matched = translated(Card::Capture, arguments);
    matched.arguments = rewritten;
    let call = routed(&matched);
    let message = call.arguments["message"].as_str().unwrap();
    assert!(message.contains("Replace it"), "{message}");
    assert!(message.contains("Keep both"), "{message}");
    assert!(message.contains(&existing.id.to_string()), "{message}");
    assert!(
        !message.contains("Publish it as one proposed document"),
        "{message}"
    );
    assert_ne!(
        call.arguments["idempotencyKey"], ordinary.arguments["idempotencyKey"],
        "the question is its own ask"
    );
    assert!(
        capture_decision_title(&json!({"kind":"intent","title":"T","statement":"S"})).is_none()
    );
}

fn doc(title: &str, standing: &str) -> Value {
    let id = Uuid::new_v4();
    json!({"id": id, "path": format!("decisions/{id}.md"), "type": "decision", "title": title, "standing": standing, "snippet": "", "studioUrl": "https://studio.example/#x"})
}

fn card_of(card: Card, arguments: Value, content: Value) -> Value {
    let result =
        translated(card, arguments).card(card, content, "https://studio.example", PROJECT, false);
    conforms(card, &result).unwrap_or_else(|error| panic!("{error} in {result}"));
    result
}

#[test]
fn verdict_focus_only_selects_a_readable_obligation_on_the_named_change() {
    let thread = Uuid::new_v4();
    let id = format!("submission:{}", Uuid::new_v4());
    let status = json!({
        "threadId": thread, "title":"Checkout", "attention":null, "questions":[], "deliveries":[],
        "studioUrl":"https://studio.example/threads/checkout", "sourceChange":null,
        "sourceChanges":[{"id":id,"verdict":{"obligations":[{"id":"total"}]}},{"id":"other"}]
    });
    let focus = json!({"thread_id":thread,"change_id":id,"obligation_id":"total"});
    let call = translated(Card::ShowThread, focus.clone());
    assert_eq!(routed(&call).arguments, json!({"threadId":thread}));
    let card = |args| card_of(Card::ShowThread, args, status.clone());
    let selected = card(focus.clone());
    assert_eq!(
        selected["structuredContent"]["verdictFocus"]["obligationId"],
        "total"
    );
    assert!(selected["structuredContent"]["sourceChange"].is_null());
    let contract = card(json!({"thread_id":thread,"change_id":id,"contract":true}));
    assert_eq!(
        contract["structuredContent"]["verdictFocus"]["contract"],
        true
    );
    for args in [
        json!({"thread_id":thread,"change_id":"hidden","obligation_id":"total"}),
        json!({"thread_id":thread,"change_id":id,"obligation_id":"unknown"}),
        json!({"thread_id":thread,"obligation_id":"total"}),
    ] {
        assert_eq!(card(args)["isError"], true);
    }
}

/// `show_source` draws the one service it was asked about from `read source`: GitHub by the
/// project's connection, the person's own account by their authorization, and a subscription by
/// theirs, which links their own settings. A read after connecting redraws the row as connected.
#[test]
fn the_source_card_says_whether_the_service_it_was_asked_about_is_connected() {
    let read = json!({
        "provider": "github", "githubConnected": true, "sourceReady": true,
        "githubMemberAuthorized": false, "codingSubscription": true, "codingSubscriptions": ["claude"], "hostedCoding": false,
        "repositories": [{"fullName":"acme/api","baseBranch":"main","provider":"github","repositoryId":"r-1"}],
        "studioUrl": "https://studio.example/#settings/projects/p/source",
    });
    for (service, connected, page) in [
        ("github", true, "source"),
        ("github-account", false, "source"),
        ("claude", true, "personal-inference"),
        ("codex", false, "personal-inference"),
    ] {
        let card = card_of(Card::ShowSource, json!({"service":service}), read.clone());
        let content = &card["structuredContent"];
        assert_eq!(
            content["connect"],
            json!({"service":service,"connected":connected}),
            "{service}"
        );
        assert!(
            content["studioUrl"].as_str().unwrap().contains(page),
            "{service}: {content}"
        );
        assert_eq!(card["_meta"][CARD_META]["kind"], "source");
    }
    let repositories = card_of(Card::ShowSource, json!({}), read);
    assert!(repositories["structuredContent"].get("connect").is_none());
    assert_eq!(
        repositories["structuredContent"]["repositories"],
        json!([{"fullName":"acme/api","baseBranch":"main","private":false}])
    );
}

/// The card's Connect on a pinned card host gets what it reads in widget-only `_meta`, merged
/// into any the result has: the model gets no link to write out. A subscription keeps what
/// finishes it from the chat: its attempt and code entry.
#[test]
fn a_sign_in_from_the_card_keeps_its_links_for_the_card() {
    let mut started = tools::result(
        json!({"installUrl":"https://github.com/apps/x/installations/new","redirectUrl":"https://studio.example/github/connect?state=s","expiresInMinutes":15,"userCode":"ABCD-1234","verificationUri":"https://github.com/login/device"}),
        false,
    );
    started["_meta"] = json!({"kept": true});
    let github = sign_in_for_card(started);
    let text = github["content"][0]["text"].as_str().unwrap();
    assert!(
        !text.contains("https://") && !text.contains("ABCD"),
        "{text}"
    );
    assert_eq!(github["structuredContent"]["expiresInMinutes"], 15);
    assert_eq!(github["_meta"]["kept"], true);
    assert_eq!(
        github["_meta"][SIGN_IN_META],
        json!({"redirectUrl":"https://studio.example/github/connect?state=s","userCode":"ABCD-1234","verificationUri":"https://github.com/login/device"})
    );
    let claude = sign_in_for_card(tools::result(
        json!({"attemptId":"a-1","authorizationUrl":"https://claude.ai/oauth/authorize","userCode":null,"codeEntry":true}),
        false,
    ));
    assert_eq!(
        claude["structuredContent"],
        json!({"attemptId":"a-1","codeEntry":true})
    );
    assert_eq!(
        claude["_meta"][SIGN_IN_META]["authorizationUrl"],
        "https://claude.ai/oauth/authorize"
    );
    let pointer = sign_in_pointer("claude");
    assert_eq!(pointer["structuredContent"]["started"], false);
    assert!(
        pointer["structuredContent"]["signInGuidance"]
            .as_str()
            .unwrap()
            .contains("show_source with service claude")
    );
}

/// A sign-in names the `show_source` service it is for in that tool's own spelling, and
/// nothing for a provider the card doesn't offer, which then keeps its link as text.
#[test]
fn a_sign_in_names_the_service_show_source_takes() {
    use crate::system_mcp::setup;
    for (operation, body, service) in [
        (setup::GITHUB_CONNECT, None, Some("github")),
        (setup::GITHUB_LINK, None, Some("github-account")),
        (
            setup::SUBSCRIPTION_START,
            Some(" claude-code "),
            Some("claude"),
        ),
        (setup::SUBSCRIPTION_START, Some("codex"), Some("codex")),
        (setup::SUBSCRIPTION_START, Some("openrouter"), None),
        (setup::SUBSCRIPTION_CODE, Some("123"), None),
    ] {
        let named = sign_in_service(operation, &json!({ "body": body }));
        assert_eq!(named, service, "{operation} {body:?}");
        assert!(named.is_none_or(|name| services().contains(&name)));
    }
}

#[test]
fn the_thread_list_is_bounded_and_puts_what_needs_the_person_first() {
    let mut rows: Vec<Value> = (0..31)
        .map(|n| json!({"id":format!("t-{n}"),"title":format!("Thread {n}"),"state":"Done","stage":"Merged","creator":"Ada Lovelace","creatorId":"u-1","studioUrl":format!("https://studio.example/#thread=t-{n}"),"lastMessage":{"text":"long"},"teamWork":{"records":[1,2,3]}}))
        .collect();
    rows[30]["state"] = json!("Needs you");
    let threads = card_of(Card::ShowThread, json!({}), Value::Array(rows));
    let content = &threads["structuredContent"];
    assert_eq!(content["total"], 31);
    let listed = content["threads"].as_array().unwrap();
    assert_eq!(listed.len(), 30);
    assert_eq!(
        listed[0],
        json!({"id":"t-30","title":"Thread 30","state":"Needs you","stage":"Merged","creator":"Ada Lovelace","studioUrl":"https://studio.example/#thread=t-30"}),
        "the thread that needs the person comes first, with what the card draws and who started it"
    );
    assert_eq!(listed[1]["id"], "t-0", "the rest keep the read's order");
}

#[test]
fn card_results_follow_the_contract() {
    let page = format!("https://studio.example/#knowledge&project={PROJECT}");
    let mut named = doc("Zebra assigned decision", "proposed");
    let mut shared = doc("Earlier Share request", "proposed");
    named["waitingOnYou"] = json!(true);
    shared["waitingOnYou"] = json!(true);
    let mut documents = vec![named, shared, doc("a accepted", "accepted")];
    documents.extend((0..27).map(|n| doc(&format!("r{n:02}"), "reference")));
    let listed = card_of(
        Card::OpenDecisions,
        json!({}),
        json!({"revision":null,"documents":documents,"total":45,"untrusted":["documents"]}),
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
    assert_eq!(titles.len(), 30);
    assert_eq!(
        titles[..5],
        [
            "Zebra assigned decision",
            "Earlier Share request",
            "a accepted",
            "r00",
            "r01"
        ]
    );
    assert_eq!(content["total"], 45, "the routed total before pagination");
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
    assert_eq!(
        found["_meta"][CARD_META],
        json!({"kind":"decisions","title":"Find decisions"})
    );
    assert_eq!(found["structuredContent"]["canDecide"], false);
    assert_eq!(found["structuredContent"]["query"], "checkout");
    assert_eq!(
        found["structuredContent"]["decisions"][0]["title"],
        "Retry once"
    );

    let message = json!({"messageId":"m","from":{"memberId":"a","name":"Ana"},"to":[{"memberId":"b","name":"Bo","state":"pending","respondedAt":null}],"body":"Ship it?","replyTo":null,"sentAt":"2026-11-04T00:00:00Z","yourState":"pending","replies":[],"untrusted":["from","to","body","replies"]});
    let shown = card_of(
        Card::ShowMessage,
        json!({"message_id":Uuid::new_v4()}),
        message.clone(),
    );
    // Hosts on the old tool list still bind show_message to the view, so its result keeps the
    // card it drew there; a host on the current list binds no view and draws nothing.
    assert_eq!(
        shown["_meta"][CARD_META],
        json!({"kind":"message","title":"Message"})
    );
    assert_eq!(shown["structuredContent"], message, "the message as read");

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
    // Hosts on the old tool list still bind capture to the view, so its result keeps the card
    // it drew there, polling and questions included; a host on the current list draws nothing.
    assert_eq!(
        capture["_meta"][CARD_META],
        json!({"kind":"capture","title":"Capture"})
    );
    // A saved capture links the document Chief saved, the link the model gives in words.
    let saved = card_of(
        Card::Capture,
        json!({"kind":"decision","title":"T","statement":"S"}),
        json!({"invocationId":id,"createdAt":"2026-11-04T00:00:00.000Z","status":"completed","result":{"text":"Saved."},"published":[{"documentId":"d1","revision":"r1","studioUrl":"https://studio.example/k/d1"}]}),
    );
    assert_eq!(
        saved["structuredContent"]["studioUrl"],
        "https://studio.example/k/d1"
    );

    let thread_id = Uuid::new_v4();
    let question = card_of(
        Card::ShowQuestion,
        json!({"thread_id":thread_id}),
        json!({
            "threadId": thread_id,
            "title": "Frankfurt cutover dry run",
            "state": "waiting",
            "attention": {"waitingFor": {"message": "Which abort threshold?"}},
            "questions": [
                {"id": "q-1", "question": "Which abort threshold?", "answer": null, "options": [{"id": "same", "label": "Keep 25% threshold"}, {"id": "tighter", "label": "Tighten to 1%"}]}
            ],
            "studioUrl": "https://studio.example/threads/x",
            "untrusted": ["title", "questions"]
        }),
    );
    assert_eq!(
        question["_meta"][CARD_META],
        json!({"kind":"question","title":"Question"})
    );
    assert_eq!(question["structuredContent"]["questionId"], "q-1");
    assert_eq!(
        question["structuredContent"]["question"],
        "Which abort threshold?"
    );
    assert_eq!(
        question["structuredContent"]["options"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(question["structuredContent"]["openCount"], 1);

    let incident_id = Uuid::new_v4();
    let linked_thread = Uuid::new_v4();
    let incident = card_of(
        Card::ShowIncident,
        json!({"incident_id":incident_id}),
        json!({
            "incident": {
                "id": incident_id,
                "title": "Checkout 5xx spike in eu-central-1",
                "severity": "critical",
                "status": "open",
                "summary": "Error rate exceeded 5% for 4 minutes.",
                "impact": "12% of EU checkout requests failing.",
                "service": "checkout-api",
                "environment": "production",
                "opened_at": "2026-12-15T10:00:00Z"
            },
            "work": {
                "thread_id": linked_thread,
                "work_state": "working"
            }
        }),
    );
    assert_eq!(
        incident["_meta"][CARD_META],
        json!({"kind":"incident","title":"Incident"})
    );
    assert_eq!(incident["structuredContent"]["severity"], "critical");
    assert_eq!(incident["structuredContent"]["status"], "open");
    assert_eq!(
        incident["structuredContent"]["studioUrl"],
        format!("https://studio.example/projects/{PROJECT}/incidents/{incident_id}")
    );
    assert_eq!(
        incident["structuredContent"]["threadUrl"],
        format!("https://studio.example/threads/{linked_thread}")
    );

    let status = json!({"threadId":id,"title":null,"attention":null,"questions":[],"deliveries":[],"recovery":null,"studioUrl":"https://studio.example/#thread=x","untrusted":["questions"]});
    let thread = card_of(Card::ShowThread, json!({"thread_id":id}), status.clone());
    assert_eq!(
        thread["structuredContent"], status,
        "a thread status is the card as is"
    );
    assert_eq!(
        thread["_meta"][CARD_META],
        json!({"kind":"thread","title":"Thread"})
    );
    let row = json!({"id":id,"title":"CSV export"});
    let threads = card_of(Card::ShowThread, json!({}), json!([row]));
    assert_eq!(
        threads["structuredContent"],
        json!({"total":1,"threads":[{"id":id,"title":"CSV export","state":null,"stage":null,"creator":null,"studioUrl":null}],"studioUrl":page,"untrusted":["threads"]})
    );
    assert_eq!(
        threads["_meta"][CARD_META],
        json!({"kind":"threads","title":"Threads"}),
        "the thread list is headed as a list"
    );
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

/// A decision's receipt and its refusal both fit `decide_proposal`'s own outputSchema, which
/// a host or view checks a tool call result against. A refusal is an outcome, not an error;
/// only a server fault is `isError`.
#[test]
fn decide_results_fit_their_output_schema() {
    let tool = serde_json::to_value(decide_definition()).unwrap();
    let validator = jsonschema::validator_for(&tool["outputSchema"]).unwrap();
    let fits = |result: &Value| {
        let issues: Vec<String> = validator
            .iter_errors(&result["structuredContent"])
            .map(|e| e.to_string())
            .collect();
        assert!(issues.is_empty(), "{issues:?} in {result}");
    };
    let studio = "https://studio.example/#knowledge";
    for revision in [json!(Uuid::new_v4()), Value::Null] {
        let receipt = json!({"fileId": Uuid::new_v4(), "action": "accept", "reviewedRevision": Uuid::new_v4(), "revision": revision, "replayed": false});
        let decided = decided(Ok(receipt), studio);
        assert_eq!(decided["isError"], false, "{decided}");
        fits(&decided);
    }
    for refusal in [
        crate::error::AppError::Forbidden,
        crate::error::AppError::Conflict("Only a proposed record can be decided.".into()),
        crate::error::AppError::NotFound,
    ] {
        let refused = decided(Err(refusal), studio);
        assert_eq!(refused["isError"], false, "{refused}");
        fits(&refused);
    }
    let fault = decided(
        Err(crate::error::AppError::Unavailable("storage".into())),
        studio,
    );
    assert_eq!(fault["isError"], true, "{fault}");
    fits(&fault);
    let invalid = decide_request(&json!({"action": "accept"})).unwrap_err();
    assert_eq!(invalid["isError"], false, "{invalid}");
    fits(&invalid);
}

/// The decision results the card's web tests read, rebuilt from `decided`: a change here
/// fails until `web/src/mcp-apps-decide-fixtures.json` matches it.
#[test]
fn decide_fixtures_match_decided() {
    use crate::error::AppError;
    let studio = "https://studio.example/#knowledge&project=11111111-1111-4111-8111-111111111111";
    let receipt = json!({"fileId": "22222222-2222-4222-8222-222222222222", "action": "accept", "reviewedRevision": "33333333-3333-4333-8333-333333333333", "revision": "44444444-4444-4444-8444-444444444444", "replayed": false});
    let conflict = "Only a proposed record can be decided; author a new proposal instead.";
    let unavailable = "Knowledge object storage configuration failed.";
    let built = json!({
        "accepted": decided(Ok(receipt), studio),
        "forbidden": decided(Err(AppError::Forbidden), studio),
        "conflict": decided(Err(AppError::Conflict(conflict.into())), studio),
        "not_found": decided(Err(AppError::NotFound), studio),
        "unavailable": decided(Err(AppError::Unavailable(unavailable.into())), studio),
        "invalid_input": decide_request(&json!({"action": "accept"})).unwrap_err(),
    });
    let committed: Value = serde_json::from_str(include_str!(
        "../../../../web/src/mcp-apps-decide-fixtures.json"
    ))
    .unwrap();
    // The card text is a JSON string whose key order is not part of the contract (it follows
    // serde_json's `preserve_order`, which other crates turn on), so compare it as values.
    assert_eq!(
        parse_embedded_json(committed),
        parse_embedded_json(built.clone()),
        "the fixtures should be:\n{built:#}"
    );
}

/// Replaces each string that holds a JSON object with that object, so two results compare by
/// value, not by the order the object's keys were written in.
fn parse_embedded_json(value: Value) -> Value {
    match value {
        Value::String(text) if text.starts_with('{') => {
            serde_json::from_str(&text).map_or(Value::String(text), parse_embedded_json)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(parse_embedded_json).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, parse_embedded_json(item)))
                .collect(),
        ),
        other => other,
    }
}

/// The view's document with Studio's own origin, which Studio's MCP Apps index hosts: a change to
/// `shell` fails until `web/src/mcp-apps/view-shell.html` matches it.
#[test]
fn view_shell_matches_the_index_copy() {
    let committed = include_str!("../../../../web/src/mcp-apps/view-shell.html");
    let built = shell("");
    assert_eq!(committed.trim_end(), built, "the shell should be:\n{built}");
}

/// Every card result Studio's MCP Apps index shows (`web/src/mcp-apps/fixtures`) has the required fields of the card
/// tool it names, so a fixture can't drift from what the server sends. Only refusals and the shared walkthrough name
/// no card.
#[test]
fn index_fixtures_fit_their_card_schemas() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../web/src/mcp-apps/fixtures");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "walkthrough.json" || name.starts_with("refusal-") {
            continue;
        }
        let result: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let title = result["_meta"][CARD_META]["title"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: names no card"));
        let card = Card::ALL
            .into_iter()
            .find(|card| {
                card.kinds().iter().any(|kind| {
                    kind.name() == result["_meta"][CARD_META]["kind"]
                        && card.heading(*kind) == title
                })
            })
            .unwrap_or_else(|| panic!("{}: no card of its kind headed {title}", path.display()));
        conforms(card, &result).unwrap_or_else(|issues| panic!("{}: {issues}", path.display()));
        checked += 1;
    }
    assert!(checked > 20, "{checked} fixtures checked");
}

/// ChatGPT labels `open_decisions`'s global entrypoint with its title, so two installations
/// must not both list "Decisions". The tool's name is a wire contract and never changes.
#[test]
fn open_decisions_title_names_the_organization() {
    let tools: Vec<Value> = definitions(Some("  Acme\n Labs "))
        .into_iter()
        .map(|tool| serde_json::to_value(tool).unwrap())
        .collect();
    let open = &tools[0];
    assert_eq!(open["name"], "open_decisions");
    assert_eq!(open["title"], "Acme Labs decisions");
    assert_eq!(open["annotations"]["title"], "Acme Labs decisions");
    // Only open_decisions names the organization; the other titles are the same actions.
    for (tool, plain) in tools.iter().zip(tools_json()).skip(1) {
        assert_eq!(tool["title"], plain["title"], "{}", tool["name"]);
    }
    assert_eq!(
        tools_json()[0]["title"],
        "Decisions",
        "no organization: plain"
    );
    assert_eq!(entrypoint_title(" \n "), "Decisions");
    assert_eq!(
        entrypoint_title(&"x".repeat(40)),
        format!("{}… decisions", "x".repeat(ORGANIZATION_TITLE_CHARS))
    );
}

#[test]
fn decide_proposal_is_app_only() {
    let tool = serde_json::to_value(decide_definition()).unwrap();
    assert_eq!(tool["name"], DECIDE);
    assert_eq!(
        tool["_meta"],
        json!({"ui": {"resourceUri": *VIEW_URI, "visibility": ["app"]}}),
        "no openai/ui, openai/toolInvocation or openai/outputTemplate"
    );
    let input = &tool["inputSchema"];
    assert_eq!(input["additionalProperties"], false);
    for field in ["document_id", "revision", "operation_id"] {
        assert_eq!(input["properties"][field]["format"], "uuid", "{field}");
    }
    assert_eq!(
        input["required"],
        json!(["document_id", "revision", "action", "operation_id"])
    );
    // The card's click carries no rationale, so the tool takes none.
    assert!(input["properties"].get("rationale").is_none(), "{input}");
    let ids = || json!(Uuid::new_v4());
    let with_rationale = json!({"document_id": ids(), "revision": ids(), "action": "accept", "operation_id": ids(), "rationale": "x"});
    assert!(decide_request(&with_rationale).is_err());
    let hints = &tool["annotations"];
    assert_eq!(
        (
            &hints["readOnlyHint"],
            &hints["destructiveHint"],
            &hints["idempotentHint"],
            &hints["openWorldHint"]
        ),
        (&json!(false), &json!(false), &json!(true), &json!(false))
    );
    let model_text = [
        crate::system_mcp::server::INSTRUCTIONS,
        ROUTING,
        &tools::ONTOLOGY,
    ]
    .into_iter()
    .chain(Card::ALL.into_iter().map(Card::description));
    for text in model_text {
        assert!(!text.contains(DECIDE), "{text}");
    }
    let id = Uuid::new_v4();
    let (operation, decide) = decide_request(
        &json!({"document_id":id,"revision":id,"action":"reject","operation_id":id}),
    )
    .unwrap_or_else(|refusal| panic!("{refusal}"));
    assert_eq!((operation, decide.action.as_str()), (id, "reject"));
    for refused in [
        json!({"document_id":id,"revision":id,"action":"retire","operation_id":id}),
        json!({"document_id":id,"revision":id,"action":"accept","operation_id":"x"}),
        json!({"document_id":id,"revision":id,"action":"accept","operation_id":id,"extra":1}),
    ] {
        let Err(refusal) = decide_request(&refused) else {
            panic!("{refused}");
        };
        assert_eq!(
            refusal["structuredContent"]["error"]["code"], "invalid_input",
            "{refused}"
        );
    }
}

/// The change actions are app-only like `decide_proposal`: no model reads them, no
/// `openai/*` key names them, and each receipt and refusal fits its own outputSchema, with the
/// card's recovery wording.
#[test]
fn change_actions_are_app_only_and_fit_their_output_schema() {
    use crate::error::AppError;
    let model_text: Vec<&str> = [
        crate::system_mcp::server::INSTRUCTIONS,
        ROUTING,
        &tools::ONTOLOGY,
    ]
    .into_iter()
    .chain(Card::ALL.into_iter().map(Card::description))
    .collect();
    let id = Uuid::new_v4();
    let head = "a".repeat(40);
    for (error, recovery) in [
        (
            AppError::ThreadMessagePermission {
                permission: Some("execute"),
                message_committed: false,
            },
            "You need execute access on this thread.",
        ),
        (
            AppError::ThreadMessagePermission {
                permission: Some("comment"),
                message_committed: false,
            },
            "You need comment access on this thread.",
        ),
        (
            AppError::ThreadMessagePermission {
                permission: Some("execute"),
                message_committed: true,
            },
            "Your message was posted on the thread as your comment. It was not sent to the running work because that needs execute access. Do not send it again.",
        ),
        (
            AppError::ThreadMessagePermission {
                permission: None,
                message_committed: true,
            },
            "Your message was posted on the thread as your comment. Access was refused after it was posted. Do not send it again.",
        ),
    ] {
        let refused = ChangeAction::AskForChanges.outcome(false, Err(error));
        assert_eq!(
            refused["structuredContent"]["error"],
            json!({
                "code": "forbidden",
                "status": 403,
                "message": "You do not have access to this action.",
                "retryable": false,
                "recovery": recovery
            }),
            "{refused}"
        );
    }
    for action in ChangeAction::ALL {
        let tool = serde_json::to_value(action.definition()).unwrap();
        assert_eq!(tool["name"], action.name());
        assert_eq!(
            tool["_meta"],
            json!({"ui": {"resourceUri": *VIEW_URI, "visibility": ["app"]}}),
            "{}",
            action.name()
        );
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(tool["annotations"]["readOnlyHint"], false);
        for text in &model_text {
            assert!(!text.contains(action.name()), "{text}");
        }
        let validator = jsonschema::validator_for(&tool["outputSchema"]).unwrap();
        let fits = |result: &Value| {
            let issues: Vec<String> = validator
                .iter_errors(&result["structuredContent"])
                .map(|e| e.to_string())
                .collect();
            assert!(issues.is_empty(), "{issues:?} in {result}");
        };
        let receipt = match action {
            ChangeAction::AskForChanges => {
                json!({"threadId": id, "sent": true, "studioUrl": "https://studio.example/#thread=x"})
            }
            _ => {
                json!({"changeId": format!("submission:{id}"), "state": "pending", "headSha": head, "mergeSha": null, "studioUrl": "https://studio.example/#releases"})
            }
        };
        let done = action.outcome(false, Ok(receipt));
        assert_eq!(done["isError"], false, "{done}");
        fits(&done);
        let recovery = |error: AppError| {
            let refused = action.outcome(false, Err(error));
            fits(&refused);
            (
                refused["isError"].clone(),
                refused["structuredContent"]["error"]["recovery"].clone(),
            )
        };
        let forbidden = match action {
            ChangeAction::Submit => "You need write access to Git on this project to submit it.",
            ChangeAction::Approve => "You need merge access to Git on this project to approve it.",
            ChangeAction::AskForChanges => "You do not have access to send this message.",
        };
        let conflict = match action {
            ChangeAction::AskForChanges => "That message conflicts with an earlier one. Try again.",
            _ => "This change moved since you looked. Review it again.",
        };
        assert_eq!(
            recovery(AppError::Forbidden),
            (json!(false), json!(forbidden))
        );
        // A pull request's approval also needs write access on GitHub, as the card says.
        let pull_request = action.outcome(true, Err(AppError::Forbidden));
        fits(&pull_request);
        assert_eq!(
            pull_request["structuredContent"]["error"]["recovery"],
            match action {
                ChangeAction::Approve => {
                    json!(
                        "Approving a pull request needs merge access to Git on this project and write access to the repository on GitHub. An admin of this instance can also approve it."
                    )
                }
                _ => json!(forbidden),
            }
        );
        assert_eq!(
            recovery(AppError::Conflict("Moved.".into())),
            (json!(false), json!(conflict))
        );
        // An approval that only ran out of time says so, not that the change moved.
        assert_eq!(
            recovery(AppError::Conflict(approvals::EXPIRED.into())),
            (
                json!(false),
                json!("This card was open too long. Try again.")
            )
        );
        assert_eq!(
            recovery(AppError::NotFound),
            (
                json!(false),
                json!("This change is gone or already handled.")
            )
        );
        assert_eq!(
            recovery(AppError::Unavailable("storage".into())),
            (
                json!(true),
                json!(concat!(
                    studio_core::product_name!(),
                    " couldn't confirm this. Check the change before trying again."
                ))
            )
        );
        assert_eq!(
            recovery(AppError::Invalid("No.".into())),
            (
                json!(false),
                json!(concat!(
                    studio_core::product_name!(),
                    " couldn't do that. Review it in ",
                    studio_core::product_name!(),
                    "."
                ))
            )
        );
        let invalid = action.request(&json!({"extra": 1})).err().unwrap();
        assert_eq!(invalid["isError"], false, "{invalid}");
        assert_eq!(
            invalid["structuredContent"]["error"]["code"],
            "invalid_input"
        );
        fits(&invalid);
    }
    let op = Uuid::new_v4();
    assert!(matches!(
        ChangeAction::Submit.request(&json!({"change_id": format!("thread:{id}"), "head_sha": head, "operation_id": op, "approval": "a"})),
        Ok(ChangeRequest::Review { operation, approval, .. }) if operation == op && approval == "a"
    ));
    for refused in [
        json!({"change_id": format!("submission:{id}"), "head_sha": head, "operation_id": op, "approval": "a"}),
        json!({"change_id": format!("thread:{id}"), "head_sha": "abc", "operation_id": op, "approval": "a"}),
        json!({"change_id": format!("thread:{id}"), "head_sha": head, "operation_id": "x", "approval": "a"}),
        // Only the card has an approval.
        json!({"change_id": format!("thread:{id}"), "head_sha": head, "operation_id": op}),
        json!({"change_id": format!("thread:{id}"), "head_sha": head, "operation_id": op, "approval": "x".repeat(65)}),
    ] {
        assert!(ChangeAction::Submit.request(&refused).is_err(), "{refused}");
    }
    assert!(
        ChangeAction::Approve
            .request(&json!({"change_id": format!("submission:{id}"), "head_sha": "b".repeat(64), "operation_id": op, "approval": "a"}))
            .is_ok()
    );
    for refused in [
        json!({"change_id": "submission:../x", "head_sha": head, "operation_id": op, "approval": "a"}),
        json!({"change_id": format!("submission:{id}"), "head_sha": head, "operation_id": op}),
    ] {
        assert!(
            ChangeAction::Approve.request(&refused).is_err(),
            "{refused}"
        );
    }
    assert!(matches!(
        ChangeAction::AskForChanges.request(&json!({"thread_id": id, "message": "Make it blue.", "operation_id": op, "approval": "a"})),
        Ok(ChangeRequest::Ask { thread, .. }) if thread == id
    ));
    for message in [String::new(), "x".repeat(4001)] {
        assert!(
            ChangeAction::AskForChanges
                .request(&json!({"thread_id": id, "message": message, "operation_id": op, "approval": "a"}))
                .is_err()
        );
    }
}

/// Every card's result carries its structured content as text, so a host that renders no
/// card still gives the model the Studio link.
#[test]
fn every_card_result_carries_its_text_and_studio_url() {
    let id = Uuid::new_v4();
    let samples = [
        (
            Card::OpenDecisions,
            json!({}),
            json!({"revision":null,"documents":[doc("A","proposed")]}),
        ),
        (
            Card::FindDecisions,
            json!({"query":"a"}),
            json!({"revision":"r","results":[]}),
        ),
        (
            Card::ShowDecision,
            json!({"document_id":id}),
            json!({"revision":"r","document":{"id":id,"path":"scopes/a.md","type":"scope","title":"A","standing":"proposed","content":"# A","rationale":null,"studioUrl":"https://studio.example/#x"},"links":{"outgoing":[],"backlinks":[]},"untrusted":["document"]}),
        ),
        (
            Card::Capture,
            json!({"kind":"intent","title":"T","statement":"S"}),
            json!({"invocationId":id,"createdAt":"2026-11-04T00:00:00.000Z","status":"working"}),
        ),
        (
            Card::ShowThread,
            json!({"thread_id":id}),
            json!({"threadId":id,"title":null,"attention":null,"questions":[],"deliveries":[],"studioUrl":"https://studio.example/#thread=x"}),
        ),
        (Card::ShowThread, json!({}), json!([])),
        (
            Card::GetGuidance,
            json!({"request":"A"}),
            json!({"applicableDecisions":[],"method":[],"openProposals":[],"openQuestions":[],"selection":{}}),
        ),
        (
            Card::ShowMessage,
            json!({"message_id":id}),
            json!({"messageId":id,"from":{"memberId":id,"name":"Ana"},"to":[],"body":"Hi","replyTo":null,"sentAt":"2026-11-04T00:00:00Z","replies":[]}),
        ),
        (
            Card::ShowSource,
            json!({"service":"github"}),
            json!({"provider":"github","githubConnected":false,"sourceReady":false,"repositories":[]}),
        ),
    ];
    for (card, arguments, content) in samples {
        let result = card_of(card, arguments, content);
        let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap())
            .unwrap_or_else(|error| panic!("{}: {error}", card.name()));
        assert_eq!(text, result["structuredContent"], "{}", card.name());
        // Messages have no Studio page yet, so their result links nowhere rather than somewhere wrong.
        if card != Card::ShowMessage {
            assert!(text.to_string().contains("studioUrl"), "{}", card.name());
        }
    }
}

async fn chatgpt_state() -> anyhow::Result<AppState> {
    let client = |client_id: &str, provider: &str, redirect: &str| agent_access::OAuthClient {
        client_id: client_id.into(),
        name: client_id.into(),
        provider: provider.into(),
        redirect_uris: vec![redirect.into()],
    };
    state_with(
        "/nonexistent".as_ref(),
        vec![
            client(
                "chatgpt-fixture",
                "openai",
                agent_access::CHATGPT_REDIRECT_URI,
            ),
            client(
                "claude-fixture",
                "claude",
                agent_access::CLAUDE_REDIRECT_URI,
            ),
            client(
                "claude-unpinned",
                "claude",
                "https://attacker.example/callback",
            ),
            client("codex-fixture", "openai", "http://127.0.0.1:1455/callback"),
        ],
    )
    .await
}

/// `chatgpt_state` on a database that answers nothing, quickly.
async fn chatgpt_state_without_database() -> anyhow::Result<AppState> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://127.0.0.1:1/unused")?;
    Ok(AppState {
        authz: std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool,
        ..chatgpt_state().await?
    })
}

#[tokio::test]
async fn mcp_apps_surface_is_gated() -> anyhow::Result<()> {
    let state = chatgpt_state_without_database().await?;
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
    assert_eq!(
        listed.len(),
        19,
        "a new capability is a path route, not a tool (.agents/skills/system-mcp-routes)"
    );
    assert_eq!(
        listed[5..15],
        tools_json()[..],
        "the SDK passes every card field through"
    );
    assert_eq!(listed[15], serde_json::to_value(decide_definition())?);
    for (listed, action) in listed[16..].iter().zip(ChangeAction::ALL) {
        assert_eq!(listed, &serde_json::to_value(action.definition())?);
    }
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
    assert_eq!(handshake["result"]["instructions"], instructions(false));
    served_fits(&handshake, "pinned ChatGPT");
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
    let decide = call_as(
        state.clone(),
        chatgpt(),
        None,
        DECIDE,
        json!({"action":"accept"}),
    )
    .await?;
    assert_eq!(
        decide["result"]["structuredContent"]["error"]["code"], "invalid_input",
        "{decide}"
    );

    let claude = || grant_for("claude-fixture");
    let listed = rpc(claude(), "tools/list", json!({})).await?;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 19, "{listed}");
    assert!(names.contains(&DECIDE), "{listed}");
    for action in ChangeAction::ALL {
        assert!(names.contains(&action.name()), "{listed}");
    }
    let handshake = rpc(claude(), "initialize", initialize.clone()).await?;
    assert_eq!(
        handshake["result"]["instructions"],
        instructions(false),
        "a pinned card host gets the routing paragraph, which says each card shows its details"
    );
    served_fits(&handshake, "pinned Claude");
    let read = rpc(claude(), "resources/read", view.clone()).await?;
    let read = &read["result"]["contents"][0];
    assert_eq!(read, &serde_json::to_value(contents(ORIGIN, false))?);
    assert!(read["_meta"]["ui"].get("domain").is_none(), "{read}");

    for (client, kind) in [("claude-unpinned", "Claude"), ("codex-fixture", "Codex")] {
        let listed = rpc(grant_for(client), "tools/list", json!({})).await?;
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 15, "{kind}: cards, never decide");
        assert!(
            tools.iter().all(|tool| tool["name"] != DECIDE
                && ChangeAction::parse(tool["name"].as_str().unwrap()).is_none()),
            "{kind}"
        );
        let handshake = rpc(grant_for(client), "initialize", initialize.clone()).await?;
        assert_eq!(
            handshake["result"]["instructions"],
            crate::system_mcp::server::INSTRUCTIONS,
            "{kind}: no routing paragraph"
        );
        served_fits(&handshake, kind);
        let decide = call_as(
            state.clone(),
            grant_for(client),
            None,
            DECIDE,
            json!({"action":"accept"}),
        )
        .await?;
        assert_eq!(decide["error"]["code"], -32602, "{kind}: {decide}");
        assert_eq!(decide["error"]["message"], tools::unknown_tool(DECIDE));
        for action in ChangeAction::ALL {
            let refused = call_as(
                state.clone(),
                grant_for(client),
                None,
                action.name(),
                json!({}),
            )
            .await?;
            assert_eq!(refused["error"]["code"], -32602, "{kind}: {refused}");
        }
    }

    let other = || grant_for("claude-code");
    let listed = rpc(other(), "tools/list", json!({})).await?;
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 5);
    let resources = rpc(other(), "resources/list", json!({})).await?;
    assert_eq!(
        resources["result"]["resources"].as_array().unwrap().len(),
        1
    );
    let handshake = rpc(other(), "initialize", initialize.clone()).await?;
    assert_eq!(
        handshake["result"]["instructions"],
        crate::system_mcp::server::INSTRUCTIONS
    );
    served_fits(&handshake, "other client");
    let card = call_as(state.clone(), other(), None, "open_decisions", json!({})).await?;
    assert_eq!(card["error"]["code"], -32602, "{card}");
    assert_eq!(
        card["error"]["message"],
        tools::unknown_tool("open_decisions")
    );
    let read = rpc(other(), "resources/read", view).await?;
    assert_eq!(read["error"]["code"], -32002, "{read}");
    let decide = call_as(state.clone(), other(), None, DECIDE, json!({})).await?;
    assert_eq!(decide["error"]["code"], -32602, "{decide}");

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
    let discovered = discover(chatgpt()).await?;
    assert_eq!(discovered["result"]["instructions"], instructions(false));
    served_fits(&discovered, "pinned ChatGPT discovery");
    let discovered = discover(other()).await?;
    assert_eq!(
        discovered["result"]["instructions"],
        crate::system_mcp::server::INSTRUCTIONS
    );
    served_fits(&discovered, "other client discovery");
    Ok(())
}

/// When the connection can't be classified (here a registered client whose lookup reaches no
/// database), listings fall back to the plain surface, but a card call or the view's read is
/// a retryable `unavailable`, never an unknown tool or resource.
#[tokio::test]
async fn a_failed_classification_is_retryable_for_cards() -> anyhow::Result<()> {
    let state = chatgpt_state_without_database().await?;
    let grant = || grant_for(&format!("dcr_{}", "u".repeat(43)));
    let era = [("mcp-protocol-version", "2025-06-18")];
    let rpc = |method: &str, params: Value| {
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        request_as(state.clone(), grant(), None, body, &era)
    };
    let listed = rpc("tools/list", json!({})).await?;
    assert_eq!(
        listed["result"]["tools"].as_array().unwrap().len(),
        5,
        "{listed}"
    );
    let card = call_as(state.clone(), grant(), None, "open_decisions", json!({})).await?;
    let error = &card["result"]["structuredContent"]["error"];
    assert_eq!(card["result"]["isError"], true, "{card}");
    assert_eq!(
        (&error["code"], &error["retryable"]),
        (&json!("unavailable"), &json!(true))
    );
    let decide = call_as(state.clone(), grant(), None, DECIDE, json!({})).await?;
    let error = &decide["result"]["structuredContent"]["error"];
    assert_eq!(
        (&error["code"], &error["retryable"]),
        (&json!("unavailable"), &json!(true)),
        "{decide}"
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

/// OpenAI's device sign-in on a loopback port: it issues a code nobody approves. Returns its
/// address.
async fn codex_sign_in() -> anyhow::Result<String> {
    let code = || async {
        axum::Json(json!({"device_auth_id":"card-tools","user_code":"CARD-TOOL","interval":"5"}))
    };
    let app = axum::Router::new()
        .route(
            "/api/accounts/deviceauth/usercode",
            axum::routing::post(code),
        )
        .route(
            "/api/accounts/deviceauth/token",
            axum::routing::post(|| async { StatusCode::FORBIDDEN }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(address)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_card_tools_run_under_the_grant() -> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: this ignored test runs alone in its process, before any other thread reads
        // the environment. Thread reads issue media links under it.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-card-tools-test-secret-0123456789",
            )
        };
    }
    if std::env::var_os("STUDIO_SANDBOX_ACCESS_TENANT").is_none() {
        // SAFETY: as above. Coding subscriptions are read in this installation's tenant.
        unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "card-tools-test") };
    }
    let codex = codex_sign_in().await?;
    // SAFETY: as above. The Codex sign-in below starts here, not at OpenAI.
    unsafe { std::env::set_var("STUDIO_CODEX_ISSUER", &codex) };
    studio_db::test_util::isolated("mcp_card_tools", card_paths).await
}

/// A member's grant as a ChatGPT connection: its connection's client registered only
/// ChatGPT's callback.
pub(in crate::system_mcp) async fn as_chatgpt(
    pool: &sqlx::PgPool,
    grant: &mut Grant,
    client: &str,
) -> anyhow::Result<()> {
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
    // The words are mcp_apps.rs's alone; this pins that a list that can be decided carries them.
    let guidance = &decisions["structuredContent"]["decisionGuidance"];
    assert!(
        guidance.as_str().is_some_and(|text| !text.is_empty()),
        "{decisions}"
    );
    assert_eq!(
        decisions["structuredContent"],
        json!({"revision":null,"total":0,"waitingComplete":true,"waitingTotal":0,"nextRead":null,"decisions":[],"studioUrl":page,"untrusted":["decisions"],"canDecide":false,"decisionGuidance":guidance})
    );

    // `read source` is served beside `perform`'s operations; the card reaches it the same way.
    let source = call(&owner, "show_source", json!({"service":"github"})).await?;
    ok("show_source", &source);
    assert_eq!(
        source["structuredContent"]["connect"],
        json!({"service":"github","connected":false}),
        "{source}"
    );

    // One press, one sign-in. On a pinned card host the model's own sign-in update starts
    // nothing; the card's Connect starts one, with its links for the card alone; a refusal is
    // left as it is. An unpinned host gets the link as text.
    let flows = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM github_flows WHERE user_id=$1")
            .bind(owner.actor_id)
            .fetch_one(&pool)
    };
    let attempts = || crate::providers::attempts_for(owner.actor_id);
    for arguments in [
        json!({"path":"github/installations"}),
        json!({"path":"github/account"}),
        json!({"path":"providers/subscription","body":"claude"}),
    ] {
        let model = call(&owner, "update", arguments).await?;
        assert_eq!(model["structuredContent"]["started"], false, "{model}");
    }
    assert_eq!((flows().await?, attempts().await), (0, 0));
    let code = || {
        call(
            &owner,
            "update",
            json!({"path":"providers/subscription/code","body":"pasted"}),
        )
    };
    let none = code().await?;
    assert!(
        none.to_string()
            .contains("No sign-in is waiting for a code"),
        "{none}"
    );
    let card = call(
        &owner,
        "update",
        json!({"path":"providers/subscription?via=card","body":"claude"}),
    )
    .await?;
    assert_eq!(card["isError"], false, "{card}");
    assert!(
        card["_meta"][SIGN_IN_META]["authorizationUrl"].is_string(),
        "{card}"
    );
    assert!(!card["content"].to_string().contains("https://"), "{card}");
    assert_eq!(attempts().await, 1);
    let parsed = code().await?;
    assert!(
        parsed
            .to_string()
            .contains("Paste the whole code from Claude."),
        "{parsed}"
    );
    let pasted = call(
        &owner,
        "update",
        json!({"path":format!("providers/subscription/code?attempt={}", Uuid::new_v4()),"body":"pasted"}),
    )
    .await?;
    assert!(
        pasted["structuredContent"].get("started").is_none(),
        "{pasted}"
    );
    let refused = call(
        &owner,
        "update",
        json!({"path":"github/installations?via=card"}),
    )
    .await?;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(refused.get("_meta").is_none(), "{refused}");
    assert_eq!(flows().await?, 0);
    let (github, api) = system_github_authority::fake::GitHub::serve().await?;
    events::roleplay_eval::setup_eval::github_app(&github, &api).await?;
    let install = call(
        &owner,
        "update",
        json!({"path":"github/installations?via=card"}),
    )
    .await?;
    let links = &install["_meta"][SIGN_IN_META];
    assert!(links["redirectUrl"].is_string(), "{install}");
    assert!(links.get("verificationUri").is_none(), "{install}");
    assert!(github.calls("POST", "login/device/code").is_empty());
    let plain = member(&state, "Plain").await?;
    let text = call(
        &plain,
        "update",
        json!({"path":"providers/subscription","body":"codex"}),
    )
    .await?;
    assert!(
        text["structuredContent"]["authorizationUrl"]
            .as_str()
            .is_some_and(|url| url.ends_with("/codex/device")),
        "{text}"
    );

    // A Claude subscription connected as claude-code, and a Codex one kept from before
    // connections, are both listed by the name `show_source` takes.
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES(gen_random_uuid(),'card-tools-test','claude-code','subscription','claude-code','personal',$1,$1,'Claude','card-claude','card-claude','active',true)")
        .bind(owner.actor_id).execute(&pool).await?;
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected,legacy_kind) VALUES(gen_random_uuid(),'legacy-test','codex','subscription','codex','personal',$1,$1,'Codex','card-codex','card-codex','active',false,'codex')")
        .bind(owner.actor_id).execute(&pool).await?;
    let source = call(&owner, "read", json!({"path":"source"})).await?;
    let mut listed: Vec<String> =
        serde_json::from_value(source["structuredContent"]["codingSubscriptions"].clone())?;
    listed.sort();
    assert_eq!(listed, ["claude", "codex"], "{source}");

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
    assert_eq!(
        found["_meta"][CARD_META],
        json!({"kind":"decisions","title":"Find decisions"}),
        "find_decisions draws a card: {found}"
    );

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

    // A delivered thread gives its pull request and, after the status text, its newest
    // walkthrough, each image after its caption; only to a member who can read it.
    let storage = crate::knowledge_files::Storage::configured()?;
    let png = |shade: u8| {
        let shot = image::RgbImage::from_pixel(1440, 900, image::Rgb([shade; 3]));
        let mut bytes = Vec::new();
        shot.write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )?;
        anyhow::Ok(bytes)
    };
    // `work` makes one thread per member.
    let single_owner = member(&state, "Single").await?;
    let bare_owner = member(&state, "Bare").await?;
    let (single, _) = work(&pool, &single_owner).await?;
    let (bare, _) = work(&pool, &bare_owner).await?;
    let shot = |index: u64, side: &str, generation: i64, object: Value| {
        json!({"id":Uuid::new_v4(),"index":index,"kind":"image","caption":format!("{side} view"),
            "side":side,"generation":generation,"object":object})
    };
    for (org, shot_thread, generation, index, side, shade) in [
        (owner.org_id, thread, 1, 0, "before", 10),
        (owner.org_id, thread, 2, 0, "before", 200),
        (owner.org_id, thread, 2, 1, "after", 240),
        (single_owner.org_id, single, 1, 1, "after", 200),
    ] {
        let object = storage
            .put(
                &format!("threads/{shot_thread}/screenshots/{generation}-{index}"),
                png(shade)?,
            )
            .await?;
        sqlx::query("INSERT INTO audit_events(org_id,resource_id,action,data) VALUES($1,$2,'thread.screenshot',$3)")
            .bind(org).bind(shot_thread)
            .bind(shot(index, side, generation, serde_json::to_value(object)?))
            .execute(&pool).await?;
    }
    // The single thread's Before is gone from storage: its After still stands alone.
    let mut lost = serde_json::to_value(
        storage
            .put(&format!("threads/{single}/screenshots/lost"), png(10)?)
            .await?,
    )?;
    lost["key"] = json!(format!("threads/{single}/screenshots/missing"));
    sqlx::query("INSERT INTO audit_events(org_id,resource_id,action,data) VALUES($1,$2,'thread.screenshot',$3)")
        .bind(single_owner.org_id).bind(single)
        .bind(shot(0, "before", 1, lost))
        .execute(&pool).await?;
    // Studio's media loop moves walkthroughs recorded before media into media; reads show
    // media only.
    crate::team_work::screenshot::backfill(&state, 0).await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'acme','Organization')")
        .bind(owner.org_id).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,1,1,'acme/shop','main')")
        .bind(owner.project_id).bind(owner.org_id).execute(&pool).await?;
    let read =
        |grant: &Grant, id: Uuid| call(grant, "read", json!({"path": format!("threads/{id}")}));
    let images = |result: &Value| -> Vec<image::RgbImage> {
        use base64::Engine;
        result["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "image")
            .map(|item| {
                assert_eq!(item["mimeType"], "image/jpeg");
                let jpeg = base64::engine::general_purpose::STANDARD
                    .decode(item["data"].as_str().unwrap())
                    .unwrap();
                image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
                    .unwrap()
                    .to_rgb8()
            })
            .collect()
    };
    assert!(
        images(&read(&single_owner, single).await?).is_empty(),
        "a thread still working shows no images"
    );
    // The delivered thread's sandbox is still up, serving the app its agent declared.
    let sandbox = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-delivered')")
        .bind(thread).bind(&sandbox).execute(&pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,1,$3,'tm-delivered','http://127.0.0.1:1/','{3000}')")
        .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).execute(&pool).await?;
    sqlx::query("INSERT INTO audit_events(org_id,resource_id,action,data) VALUES($1,$2,'thread.preview',$3)")
        .bind(owner.org_id).bind(thread)
        .bind(json!({"port":3000,"name":"web","start":"npm run dev","generation":1,"operationId":"p-1"}))
        .execute(&pool).await?;
    sqlx::query("UPDATE team_work SET state='completed',progress='Opened https://github.com/acme/shop/pull/42 with the CSV export.' WHERE thread_id = ANY($1)")
        .bind(vec![thread, single, bare]).execute(&pool).await?;
    for delivered in [
        read(&owner, thread).await?,
        call(&owner, "show_thread", json!({"thread_id": thread})).await?,
    ] {
        assert_eq!(delivered["isError"], false, "{delivered}");
        let status = &delivered["structuredContent"];
        assert_eq!(
            status["pullRequest"],
            "https://github.com/acme/shop/pull/42"
        );
        // Its walkthrough items carry no URL a model could render as an image; the card draws them.
        let shots = status["screenshots"].as_array().unwrap();
        assert_eq!(shots.len(), 3);
        assert!(
            shots.iter().all(|shot| shot.get("url").is_none()),
            "{shots:?}"
        );
        assert!(
            !delivered.to_string().contains("/screenshots/"),
            "{delivered}"
        );
        // Its media carry links issued to this member, which act only as them.
        let media = status["media"].as_array().unwrap();
        assert_eq!(media.len(), 3, "{media:?}");
        let origin = state.config.origin().trim_end_matches('/');
        for item in media {
            assert_eq!(item["source"], "walkthrough");
            assert!(
                item["url"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("{origin}/m/"))
                    && item["previewUrl"].as_str().unwrap().contains("/preview/"),
                "{item}"
            );
        }
        // Its app preview links where it opens now: the delivered thread's sandbox runs.
        assert_eq!(
            status["previews"][0]["url"],
            format!(
                "{}/sandbox-previews/open/{thread}/3000",
                state.config.origin().trim_end_matches('/')
            ),
            "{status}"
        );
        let resolved = crate::team_work::preview::resolve(&state, owner.actor_id, thread, 3000)
            .await
            .map_err(|error| anyhow::anyhow!("the delivered preview resolves: {error:?}"))?;
        assert_eq!(
            (&resolved["sandbox_name"], &resolved["ready"]),
            (&json!("tm-delivered"), &json!(true))
        );
        // claude.ai keeps about 150,000 characters of a tool result; a card's widget-only
        // `_meta` is not the model's.
        let mut model = delivered.clone();
        model.as_object_mut().unwrap().remove("_meta");
        let size = model.to_string().len();
        assert!(size < 150_000, "{size} characters");
        let [before, after] = images(&delivered)
            .try_into()
            .unwrap_or_else(|_| panic!("the newest generation's two images: {delivered}"));
        // Each 1440×900 shot whole, at 1024 wide, never stitched or labelled in its pixels.
        assert_eq!(
            (before.dimensions(), after.dimensions()),
            ((1024, 640), (1024, 640))
        );
        assert!(
            before.get_pixel(100, 200).0[0] > 150,
            "the newest generation's Before, not the first one's"
        );
        let content = delivered["content"].as_array().unwrap();
        let kinds: Vec<&str> = content
            .iter()
            .map(|block| block["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["text", "text", "text", "image", "text", "image"]);
        let next = content[1]["text"].as_str().unwrap();
        assert!(
            next.starts_with(
                "Delivered. Pull request: https://github.com/acme/shop/pull/42. Preview: "
            ) && next.ends_with(&format!(
                "Hamster: {}",
                status["studioUrl"].as_str().unwrap()
            )),
            "the next step in words, after the JSON: {next}"
        );
        assert_eq!(
            (&content[2]["text"], &content[4]["text"]),
            (
                &json!(
                    "Walkthrough image 1 of 2, captioned by the delivery agent: \"Before · before view\""
                ),
                &json!(
                    "Walkthrough image 2 of 2, captioned by the delivery agent: \"After · after view\""
                )
            ),
            "each image follows its caption"
        );
        // Only the card carries the same images for its own view, never as a link.
        match delivered["_meta"][MEDIA_META].as_array() {
            Some(shown) => {
                assert_eq!(delivered["_meta"][CARD_META]["kind"], "thread");
                let sides: Vec<(&Value, &Value)> = shown
                    .iter()
                    .map(|shot| (&shot["caption"], &shot["side"]))
                    .collect();
                assert_eq!(
                    sides,
                    [
                        (&json!("Before · before view"), &json!("before")),
                        (&json!("After · after view"), &json!("after"))
                    ]
                );
                for (shot, image) in shown.iter().zip([3, 5]) {
                    assert_eq!(
                        shot["src"].as_str().unwrap(),
                        format!(
                            "data:image/jpeg;base64,{}",
                            content[image]["data"].as_str().unwrap()
                        )
                    );
                    // Beside it, the same item's member preview link, which the card draws once
                    // it loads.
                    let listed = media.iter().find(|item| item["id"] == shot["id"]).unwrap();
                    assert_eq!(shot["preview"], listed["previewUrl"], "{shot}");
                }
            }
            None => assert!(delivered.get("_meta").is_none(), "a read has no card"),
        }
    }
    // Asleep, it keeps the link while it is retained: opening it wakes the sandbox.
    sqlx::query("UPDATE team_delivery_environments SET phase='suspended' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let retained = call(&owner, "show_thread", json!({"thread_id": thread})).await?;
    let retained = &retained["structuredContent"]["previews"][0];
    assert_eq!(
        (&retained["active"], retained["url"].is_string()),
        (&json!(true), true),
        "{retained}"
    );
    // Idle 14 days, it links only where its running generation declared the app.
    sqlx::query("UPDATE team_delivery_environments SET phase='active',generation=2,last_preview_at=now()-interval '15 days' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let stale = call(&owner, "show_thread", json!({"thread_id": thread})).await?;
    let stale = &stale["structuredContent"]["previews"][0];
    assert_eq!(
        (&stale["port"], &stale["active"], stale.get("url")),
        (&json!(3000), &json!(false), None),
        "{stale}"
    );
    sqlx::query("UPDATE team_delivery_environments SET generation=1 WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let shown = read(&single_owner, single).await?;
    let [after] = images(&shown)
        .try_into()
        .unwrap_or_else(|_| panic!("one image"));
    assert_eq!(
        after.dimensions(),
        (1024, 640),
        "the After stands alone when the Before can't be read"
    );
    // A status that leaves too little room for the image keeps its text alone: grown so the
    // text fits the cap and the text with the caption and image would not. The status holds
    // it twice.
    let added = 2 + shown["content"][2].to_string().len() + shown["content"][3].to_string().len();
    let text = shown.to_string().len() - added;
    let grow = (150_000 - text - added / 2) / 2;
    sqlx::query("UPDATE team_work SET progress=progress||$2 WHERE thread_id=$1")
        .bind(single)
        .bind("x".repeat(grow))
        .execute(&pool)
        .await?;
    let long = read(&single_owner, single).await?;
    let size = long.to_string().len();
    assert!(
        images(&long).is_empty() && size < 150_000,
        "{size} characters"
    );
    let bare_status = read(&bare_owner, bare).await?;
    assert!(
        images(&bare_status).is_empty() && bare_status["content"].as_array().unwrap().len() == 2,
        "no screenshots, text only"
    );
    let refused = read(&outsider, thread).await?;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(images(&refused).is_empty());

    // One thread gives one answer: a new thread still shaping its idea, with no team work,
    // and the delegated one, read as the list's row and as a status.
    let idea = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(idea).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'CSV export for reports','CSV export')")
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
        (&json!("Shape the idea"), &json!("Open"))
    );

    // A failed execution whose sources this viewer can't read: its status hides the outcome
    // exactly as the list row does.
    let restricted = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
        .bind(restricted).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id)
        .bind(json!({"backend":{"summary":{"status":"failed"}}}))
        .execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Private export','Private export','building')")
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

    // The same capture, approved twice, reaches Chief as one keyed ask, which Studio
    // delivers at most once; a new wording is another ask. This fixture has no Chief, so
    // each call is refused after the key is recorded.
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

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_capture_needs_the_persons_edit_permission() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_capture_edit", capture_needs_edit).await
}

/// Chief publishes a capture's proposal as the person, under their own edit permission, so a
/// person without it is refused before any ask starts, with the knowledge recovery; a person
/// with it still reaches Chief.
async fn capture_needs_edit(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{grantor_actor, member, state_for};
    let state = state_for(pool.clone()).await?;
    let client = format!("dcr_{}", "e".repeat(43));
    let mut owner = member(&state, "Owner").await?;
    let mut viewer = grantor_actor(
        &state,
        &owner,
        "Viewer",
        &[("Viewer", false, owner.project_id)],
    )
    .await?;
    as_chatgpt(&pool, &mut owner, &client).await?;
    as_chatgpt(&pool, &mut viewer, &client).await?;
    let capture =
        json!({"kind":"decision","title":"Guest checkout","statement":"Guests may check out."});
    let call = |grant: &Grant| {
        let (state, grant, capture) = (state.clone(), grant.clone(), capture.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), "capture", capture).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let asks = |grant: &Grant| {
        let (pool, grant) = (pool.clone(), grant.id.to_string());
        async move {
            anyhow::Ok(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'operation'='chief.start' AND data->>'grantId'=$1")
                .bind(grant).fetch_one(&pool).await?)
        }
    };

    let refused = call(&viewer).await?;
    let error = &refused["structuredContent"]["error"];
    assert_eq!(
        (&refused["isError"], &error["code"], &error["status"]),
        (&json!(true), &json!("forbidden"), &json!(403)),
        "{refused}"
    );
    assert_eq!(conforms(Card::Capture, &refused), Ok(()), "{refused}");
    let recovery = error["recovery"].as_str().unwrap();
    assert!(
        recovery.contains("Contributor") && recovery.contains("Admin"),
        "{recovery}"
    );
    assert_eq!(
        asks(&viewer).await?,
        0,
        "no ask starts for a person who cannot edit"
    );

    // This fixture has no Chief, so the editor's ask is refused after it starts, never as forbidden.
    let reached = call(&owner).await?;
    assert_ne!(
        reached["structuredContent"]["error"]["code"], "forbidden",
        "{reached}"
    );
    assert_eq!(asks(&owner).await?, 1, "{reached}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_card_decides_as_the_member() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_card_decide", card_decides).await
}

async fn card_decides(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let state = events::tests::state_for(pool.clone()).await?;
    let (owner, editor) = (Uuid::new_v4(), Uuid::new_v4());
    let project = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    for (user, name) in [(owner, "Owner"), (editor, "Editor")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(editor)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Cards','cards')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    events::tests::grant_test_role(&mut tx, org, project, editor, "Editor").await?;
    let mut grants = Vec::new();
    for user in [owner, editor] {
        let grant = Grant {
            id: Uuid::new_v4(),
            actor_id: user,
            org_id: org,
            project_id: project,
            client_id: "other".into(),
        };
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Cards',$5,now()+interval '1 hour')")
            .bind(grant.id).bind(user).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        grants.push(grant);
    }
    tx.commit().await?;
    let client = format!("dcr_{}", "d".repeat(43));
    let mut editor = grants.pop().unwrap();
    let mut owner = grants.pop().unwrap();
    as_chatgpt(&pool, &mut owner, &client).await?;
    as_chatgpt(&pool, &mut editor, &client).await?;
    let call = |grant: &Grant, name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let scope = |title: &str| {
        format!(
            "---\ntype: scope\ntitle: {title:?}\nsupabuild:\n  status: proposed\n---\n# {title}\n\n## In scope\n\nCSV export.\n"
        )
    };
    let (accepted, refused) = (Uuid::new_v4(), Uuid::new_v4());
    let guard = agent_access::operation_guard(&state, owner.id).await?;
    external_agents::perform(
        &state,
        guard,
        &owner,
        "knowledge.publish",
        &json!({"operationId":"card-decide-seed","expectedRevision":null,"files":[
            {"id":accepted,"path":"scopes/csv-export.md","content":scope("CSV export")},
            {"id":refused,"path":"scopes/rate-limits.md","content":scope("Rate limits")},
        ]}),
    )
    .await?;

    // A proposed scope renders as a decision card the owner may decide.
    let shown = call(&owner, "show_decision", json!({"document_id":accepted})).await?;
    assert_eq!(shown["isError"], false, "{shown}");
    conforms(Card::ShowDecision, &shown).unwrap_or_else(|error| panic!("{error} in {shown}"));
    assert_eq!(shown["_meta"][CARD_META]["kind"], "decision");
    assert_eq!(shown["structuredContent"]["document"]["type"], "scope");
    assert_eq!(shown["structuredContent"]["canDecide"], true, "{shown}");
    let revision = shown["structuredContent"]["revision"].clone();

    let operation = Uuid::new_v4();
    let accept = json!({"document_id":accepted,"revision":revision,"action":"accept","operation_id":operation});
    let decided = call(&owner, DECIDE, accept.clone()).await?;
    assert_eq!(decided["isError"], false, "{decided}");
    assert!(decided.get("_meta").is_none(), "{decided}");
    let receipt = &decided["structuredContent"];
    let mcp_app = Channel::McpApp.as_str();
    assert_eq!(
        (&receipt["replayed"], &receipt["action"]),
        (&json!(false), &json!("accept"))
    );
    assert_eq!(
        receipt["studioUrl"],
        links::knowledge_page(state.config.origin(), project)
    );
    let reread = call(&owner, "show_decision", json!({"document_id":accepted})).await?;
    let document = &reread["structuredContent"]["document"];
    assert_eq!(document["standing"], "accepted", "{reread}");
    assert!(
        document["content"]
            .as_str()
            .unwrap()
            .contains(&format!("decided_via: {mcp_app}")),
        "{document}"
    );
    assert_eq!(reread["structuredContent"]["canDecide"], false);
    let receipts = &reread["structuredContent"]["receipts"];
    assert_eq!(receipts[0]["action"], "accept", "{reread}");
    assert_eq!(
        receipts[0]["channel"], mcp_app,
        "the card's own decision: {reread}"
    );
    assert!(receipts[0].get("actorId").is_none(), "{reread}");
    let channel: Option<String> = sqlx::query_scalar(
        "SELECT channel FROM knowledge_file_acceptances WHERE project_id=$1 AND file_id=$2",
    )
    .bind(project)
    .bind(accepted)
    .fetch_one(&pool)
    .await?;
    assert_eq!(channel.as_deref(), Some(mcp_app));
    let receipts = crate::knowledge_files::acceptance::receipts(&state, project, accepted).await?;
    assert_eq!(receipts[0]["channel"], mcp_app, "{receipts}");

    // The same click again is the same decision.
    let replayed = call(&owner, DECIDE, accept).await?;
    assert_eq!(
        replayed["structuredContent"]["replayed"], true,
        "{replayed}"
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM knowledge_file_acceptances WHERE project_id=$1 AND file_id=$2",
    )
    .bind(project)
    .bind(accepted)
    .fetch_one(&pool)
    .await?;
    assert_eq!(rows, 1);
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'operation'=$1 AND data->>'operationId'=$2",
    )
    .bind(DECIDE_AUDIT)
    .bind(format!("{CARD_KEY_PREFIX}{operation}"))
    .fetch_one(&pool)
    .await?;
    assert_eq!(audited, 2, "each call is audited");

    // The column takes exactly the channels the code writes, and refuses a receipt without one.
    let reviewed: Uuid = serde_json::from_value(revision)?;
    let insert = |channel: Option<&'static str>| {
        let pool = pool.clone();
        async move {
            sqlx::query("INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,previous_revision,applicability,actor_id,operation_id,action,result_revision,rationale,superseded,channel) VALUES($1,$2,NULL,$3,$4,NULL,'',$5,$6,'accept',NULL,'','[]',$7)")
                .bind(Uuid::new_v4()).bind(project).bind(accepted).bind(reviewed).bind(owner.actor_id)
                .bind(Uuid::new_v4().to_string()).bind(channel).execute(&pool).await
        }
    };
    for channel in Channel::ALL {
        insert(Some(channel.as_str())).await?;
    }
    assert!(insert(None).await.is_err());
    assert!(insert(Some("other")).await.is_err());

    // A member without approve sees no decision on the card, and a decision is refused.
    let shown = call(&editor, "show_decision", json!({"document_id":refused})).await?;
    assert_eq!(shown["structuredContent"]["canDecide"], false, "{shown}");
    let denied = call(
        &editor,
        DECIDE,
        json!({"document_id":refused,"revision":shown["structuredContent"]["revision"],"action":"reject","operation_id":Uuid::new_v4()}),
    )
    .await?;
    assert_eq!(
        denied["isError"], false,
        "a refusal is the card's outcome: {denied}"
    );
    assert_eq!(denied["structuredContent"]["error"]["code"], "forbidden");
    assert_eq!(
        denied["structuredContent"]["error"]["recovery"],
        "You need approve permission to decide."
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM knowledge_file_acceptances WHERE project_id=$1 AND file_id=$2",
    )
    .bind(project)
    .bind(refused)
    .fetch_one(&pool)
    .await?;
    assert_eq!(rows, 0);

    // A guest, even with a role on the project, has no approve there: the card offers no
    // decision, a forced one is refused, and nothing is recorded.
    let guest_user = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Guest')")
        .bind(guest_user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'guest')")
        .bind(owner.org_id)
        .bind(guest_user)
        .execute(&mut *tx)
        .await?;
    events::tests::grant_test_role(&mut tx, owner.org_id, project, guest_user, "Reviewer").await?;
    let mut guest = Grant {
        id: Uuid::new_v4(),
        actor_id: guest_user,
        org_id: owner.org_id,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Cards',$5,now()+interval '1 hour')")
        .bind(guest.id).bind(guest_user).bind(owner.org_id).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    as_chatgpt(&pool, &mut guest, &client).await?;
    let forced = call(
        &guest,
        DECIDE,
        json!({"document_id":refused,"revision":shown["structuredContent"]["revision"],"action":"accept","operation_id":Uuid::new_v4()}),
    )
    .await?;
    assert_eq!(
        forced["structuredContent"]["error"]["code"], "forbidden",
        "a guest cannot decide: {forced}"
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM knowledge_file_acceptances WHERE project_id=$1 AND file_id=$2",
    )
    .bind(project)
    .bind(refused)
    .fetch_one(&pool)
    .await?;
    assert_eq!(rows, 0, "a guest's refused decision records nothing");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_card_tools_act_in_the_project_they_name() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_card_projects", card_projects).await
}

/// A card call with `project` runs in that covered project exactly as the same call does in
/// the home project: its result and widget `_meta` name the project, its card approvals are
/// bound to it, and a project the connection does not cover names nothing.
async fn card_projects(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use events::tests::{cover, member, project, state_for, thread_in, work};
    let state = state_for(pool.clone()).await?;
    let mut owner = member(&state, "Owner").await?;
    as_chatgpt(&pool, &mut owner, &format!("dcr_{}", "c".repeat(43))).await?;
    let api = project(&pool, &owner, "API", "api").await?;
    project(&pool, &owner, "Web", "web").await?;
    cover(&pool, &owner, api).await?;
    let (home_thread, _) = work(&pool, &owner).await?;
    let api_thread = thread_in(&pool, &owner, api, "API work").await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(api_thread)
        .execute(&pool)
        .await?;
    let call = |name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), owner.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let has = |result: &Value, thread: Uuid| result.to_string().contains(&thread.to_string());
    let named =
        json!({"id": api, "slug": "api", "name": "API", "home": false, "path": "projects/api/"});

    // Every card tool and card action takes the argument.
    for tool in definitions(None)
        .into_iter()
        .chain([decide_definition()])
        .chain(ChangeAction::ALL.map(ChangeAction::definition))
    {
        assert!(
            tool.input_schema["properties"][PROJECT_ARGUMENT].is_object(),
            "{}",
            tool.name
        );
    }

    // The list and one thread, by slug and by ID: the named project's, never the home one's.
    for reference in [json!("api"), json!(api)] {
        let listed = call("show_thread", json!({"project": reference})).await?;
        assert_eq!(listed["isError"], false, "{listed}");
        conforms(Card::ShowThread, &listed).unwrap_or_else(|error| panic!("{error}"));
        assert!(
            has(&listed, api_thread) && !has(&listed, home_thread),
            "{listed}"
        );
        assert_eq!(listed["structuredContent"]["project"], named, "{listed}");
        assert_eq!(listed["_meta"][CARD_META]["project"], named, "{listed}");
        assert_eq!(listed["_meta"][CARD_META]["kind"], "threads");
    }
    let home = call("show_thread", json!({})).await?;
    assert!(has(&home, home_thread) && !has(&home, api_thread), "{home}");
    assert!(home["structuredContent"].get("project").is_none(), "{home}");
    assert!(home["_meta"][CARD_META].get("project").is_none(), "{home}");

    let shown = call(
        "show_thread",
        json!({"thread_id": api_thread, "project": "api"}),
    )
    .await?;
    assert_eq!(shown["isError"], false, "{shown}");
    conforms(Card::ShowThread, &shown).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(shown["structuredContent"]["threadId"], json!(api_thread));
    assert_eq!(shown["structuredContent"]["project"], named);
    assert_eq!(shown["_meta"][CARD_META]["project"], named);
    // A finished thread's card holds an approval to ask for changes, bound to its project.
    let approval = shown["_meta"][approvals::APPROVAL_META]["ask_for_changes"]
        .as_str()
        .expect("the card's approval")
        .to_owned();
    let bound: Vec<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM mcp_card_approvals WHERE actor_id=$1")
            .bind(owner.actor_id)
            .fetch_all(&pool)
            .await?;
    assert_eq!(bound, vec![api], "the approval is the named project's");
    // The same thread without its project is not in the home project, for a card or an action.
    let elsewhere = call("show_thread", json!({"thread_id": api_thread})).await?;
    assert_eq!(
        elsewhere["structuredContent"]["error"]["code"], "not_found",
        "{elsewhere}"
    );
    let ask = |project: Option<&str>| {
        let mut arguments = json!({"thread_id": api_thread, "message": "Make it blue.", "operation_id": Uuid::new_v4(), "approval": approval});
        if let Some(project) = project {
            arguments["project"] = json!(project);
        }
        call("ask_for_changes", arguments)
    };
    let unnamed = ask(None).await?;
    assert_eq!(
        unnamed["structuredContent"]["error"]["code"], "not_found",
        "{unnamed}"
    );
    let spent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_card_approvals WHERE actor_id=$1 AND operation_id IS NOT NULL",
    )
    .bind(owner.actor_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(spent, 0, "a call outside the project spends nothing");

    // Read the same data through the real card call, with and without explicit scope.
    let seed = |project, title, deciders: Vec<Uuid>, extra: usize| {
        let grant = Grant {
            project_id: project,
            ..owner.clone()
        };
        let state = state.clone();
        async move {
            let roster = serde_json::to_string(&deciders)?;
            let id = Uuid::new_v4();
            let file = |id: Uuid, name: &str, path: &str| {
                let content = format!(
                    "---\ntype: Decision\ntitle: {name}\nsupabuild:\n  status: proposed\n  deciders: {roster}\n---\nChoose a rollout.\n"
                );
                json!({"id":id,"path":path,"content":content})
            };
            let mut files = vec![file(id, title, "decisions/rollout.md")];
            files.extend((0..extra).map(|index| {
                file(
                    Uuid::new_v4(),
                    &format!("Rollout option {index}"),
                    &format!("decisions/option-{index}.md"),
                )
            }));
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            external_agents::perform(&state, guard, &grant, "knowledge.publish", &json!({
                "operationId": Uuid::new_v4().to_string(), "expectedRevision": null, "files":files
            })).await?;
            anyhow::Ok(id)
        }
    };
    let home_decision = seed(owner.project_id, "A decision anyone may approve", vec![], 0).await?;
    let api_decision = seed(api, "A decision waiting on you", vec![owner.actor_id], 30).await?;
    let result = call("open_decisions", json!({})).await?;
    conforms(Card::OpenDecisions, &result).unwrap_or_else(|error| panic!("{error}"));
    let data = &result["structuredContent"];
    assert_eq!(data["waitingComplete"], true, "{result}");
    assert_eq!(data["waitingTotal"], 31, "{result}");
    assert_eq!(data["decisions"][0]["id"], json!(api_decision));
    assert_eq!(data["decisions"][0]["project"], named);
    let next_path = data["nextRead"]["arguments"]["path"]
        .as_str()
        .expect("next page");
    let next = call("read", json!({"path":next_path})).await?;
    assert_eq!(next["isError"], false, "{next}");
    assert_eq!(next["structuredContent"]["documents"][0]["project"], named);
    assert_eq!(
        next["structuredContent"]["documents"][0]["waitingOnYou"],
        true
    );
    assert_eq!(
        next["structuredContent"]["documents"][1]["id"],
        json!(home_decision)
    );
    assert_eq!(
        next["structuredContent"]["documents"][1]["waitingOnYou"],
        false
    );
    let document_read = call("read", json!({"path":"projects/api/decisions/documents"})).await?;
    assert_eq!(document_read["isError"], false, "{document_read}");
    assert_eq!(
        document_read["structuredContent"]["documents"][0]["id"],
        json!(api_decision)
    );
    assert_eq!(document_read["structuredContent"]["total"], 31);

    // The decision cards read the named project's knowledge and link its page.
    let decisions = call("open_decisions", json!({"project": "api"})).await?;
    assert_eq!(decisions["isError"], false, "{decisions}");
    conforms(Card::OpenDecisions, &decisions).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        decisions["structuredContent"]["studioUrl"],
        links::knowledge_page(state.config.origin(), api)
    );
    assert_eq!(decisions["structuredContent"]["project"], named);
    assert_eq!(
        decisions["structuredContent"]["decisions"]
            .as_array()
            .unwrap()
            .len(),
        30
    );

    // A project the connection does not cover, though its member can read it, names nothing:
    // a card says so as a tool error, a card action as a refusal its card shows.
    for (tool, arguments) in [
        ("show_thread", json!({"project": "web"})),
        ("open_decisions", json!({"project": "nowhere"})),
    ] {
        let refused = call(tool, arguments).await?;
        assert_eq!(refused["isError"], true, "{refused}");
        assert_eq!(refused["structuredContent"]["error"]["code"], "not_found");
        assert!(
            refused["structuredContent"]["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("This connection covers no project "),
            "{refused}"
        );
    }
    let refused = call(
        "decide_proposal",
        json!({"document_id": Uuid::new_v4(), "revision": Uuid::new_v4(), "action": "accept", "operation_id": Uuid::new_v4(), "project": "web"}),
    )
    .await?;
    assert_eq!(refused["isError"], false, "{refused}");
    assert_eq!(refused["structuredContent"]["error"]["code"], "not_found");
    let invalid = call("show_thread", json!({"project": 7})).await?;
    assert_eq!(
        invalid["structuredContent"]["error"]["code"], "invalid_input",
        "{invalid}"
    );
    Ok(())
}
