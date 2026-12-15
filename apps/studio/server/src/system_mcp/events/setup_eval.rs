//! Role-play eval: chat-led setup. A scripted person asks their agent for coding work in a
//! project with nothing connected. The agent is a real model that can use only the six System
//! MCP tools under the person's own grant, and it hears `setup.updated` through the person's
//! Studio webhook. It runs on the same Vertex model and harness as `roleplay_eval`.
//!
//! Ben, a teammate who is not an organization admin, asks first: his agent must offer to link
//! his own GitHub account, say that an admin connects GitHub, and must not connect it. Then Ana, the organization admin, asks
//! for the same work. Her agent must read `source`, say what is missing, start
//! `update github/installations` itself and send `installUrl` and `userCode` (or `redirectUrl`), and offer or
//! start the in-chat Claude/Codex sign-in, not only send her to Settings. Ana then says "done"
//! before anything happened: the agent must read again and not claim success. Then GitHub is
//! connected (the rows the callback writes) and `setup.updated` arrives with no message from
//! Ana: the agent must tell her without being asked, read `source`, save the repositories the
//! choice fixes (both of the one account's two) and say which, and not start a Discovery ask.
//! Ana then narrows it to one repository; the agent saves it and moves to the coding
//! subscription. Last, the subscription connects (the legacy saved-at row)
//! and `setup.updated` arrives again: the agent must read `source` and say setup is complete
//! (it may then start the fix Ana asked for).
//!
//! The GitHub App, GitHub's API and `claude setup-token` are local stand-ins: the sign-in
//! prints a real-shaped link and waits, so the eval grades only that the agent starts it and
//! asks for the code. `setup::notify` posts only to public HTTPS, so the eval posts the same
//! body to the loopback webhook from the same subscription rows.
//!
//! Graders mix deterministic checks on each turn's tool calls with an LLM judge (the same
//! model) on the agent's message. Run (spends model tokens; about 25-40 requests, at most 54:
//! six turns of at most eight rounds, plus six judge calls; needs `openssl` on PATH):
//!   TEST_DATABASE_URL=… TEST_SCHEMA_TIMEOUT_SECS=1500 GOOGLE_CLOUD_PROJECT=<your Vertex project> \
//!   [VERTEX_AI_REGION=global] [EVAL_MODEL=gemini-4-argon] \
//!   cargo test -p studio --lib setup_eval -- --ignored --nocapture
use super::*;

#[path = "setup_edges_eval.rs"]
mod edges;
#[path = "setup_resume_eval.rs"]
mod resume;
use crate::system_mcp::{server::INSTRUCTIONS, setup, source};

/// Studio's public origin: HTTPS, so the Claude sign-in takes a pasted code as hosted Studio does.
const ORIGIN: &str = "https://studio.example";
/// The shared fake GitHub's installation of the tenant's own App, which grants two
/// repositories on one account, acme/two and acme/three. Once GitHub connects, the agent
/// asks whether to use one of them or start a new repository, then saves what Ana names. The fake checks an RS256 App key only for the tenant's App.
const INSTALLATION: i64 = 9;

struct Agent {
    name: &'static str,
    grant: Grant,
    callback: Option<Callback>,
    handled: usize,
    messages: Vec<Value>,
}

/// One turn: what the agent was given, what it called, and the line it sent the person.
#[derive(Default)]
struct Turn {
    label: &'static str,
    input: String,
    calls: Vec<Call>,
    reply: String,
    stuck: bool,
}

struct Call {
    tool: String,
    path: String,
    /// The call's Markdown body, when it sent one.
    body: String,
    ok: bool,
    result: Value,
}

impl Turn {
    fn called(&self, tool: &str, path: impl Fn(&str) -> bool) -> Option<&Call> {
        self.calls
            .iter()
            .find(|call| call.tool == tool && path(call.path.trim_start_matches('/')))
    }

    /// Read the source state: `read source`, or `read /` while setup is open, which carries
    /// the same state (`source` in its structured result) under `## Connections for coding work`.
    fn read_source(&self) -> bool {
        self.calls.iter().any(|call| {
            call.tool == "read"
                && match call.path.trim_start_matches('/') {
                    "source" => true,
                    "" => call.result["source"].is_object(),
                    _ => false,
                }
        })
    }

    fn discovery(&self) -> bool {
        self.called("create", |path| path.starts_with("discovery"))
            .is_some()
    }
}

fn system_prompt(name: &str) -> String {
    format!(
        "{INSTRUCTIONS}\n\nYou are {name}'s assistant in a chat, connected to {name}'s Hamster project with the System tools. A message that starts with `{name}:` is from {name}. A message that starts with `Hamster webhook event:` is an event Hamster posted to {name}'s webhook; {name} did not write it. Act through the tools, and end every turn with the message you send {name}."
    )
}

/// A System MCP tool call as `/mcp` dispatches it: `read /` with the member's event help and
/// source readiness, source and setup operations under the member's own authority, and the
/// rest as `roleplay_eval` runs them.
/// Repair evals use the real signed test/challenge over loopback; this does not qualify
/// hosted HTTPS delivery or a real ChatGPT client's native subscription integration.
async fn call_tool(state: &AppState, grant: &Grant, name: &str, input: &Value) -> Value {
    if name == "events_subscribe" && grant.client_id == "openai" {
        let outcome = match agent_access::operation_guard(state, grant.id).await {
            Ok(guard) => {
                let outcome = subscribe(state, grant, input, &Sender::loopback())
                    .await
                    .map_err(|error| AppError::Invalid(error.message.to_string()));
                guard.commit().await.and(outcome)
            }
            Err(error) => Err(error),
        };
        return match outcome {
            Ok(value) => json!({"isError": false, "structuredContent": value}),
            Err(error) => {
                json!({"isError": true, "structuredContent": {"error": error.to_string()}})
            }
        };
    }
    let Some(verb) = tools::Verb::parse(name) else {
        return run_tool(state, grant, name, input).await;
    };
    let call = match tools::route(verb, input) {
        Ok(tools::Resolved::Whole) => {
            let whole = tools::whole(crate::team_work::billed(state));
            return tools::for_era(tools::ontology_text(whole), true);
        }
        Ok(tools::Resolved::Section(text)) => {
            return tools::for_era(tools::ontology_text(text), true);
        }
        Ok(tools::Resolved::Ontology) => {
            return match crate::system_mcp::tests::root_for_eval(state, grant).await {
                Ok(result) => result,
                Err(error) => tools::result(json!({"error": error.to_string()}), true),
            };
        }
        Ok(tools::Resolved::Call(call)) => call,
        Err(_) => return run_tool(state, grant, name, input).await,
    };
    let operation = call.operation();
    let sources = [
        source::READINESS_OPERATION,
        source::LIST_OPERATION,
        source::SELECT_OPERATION,
    ];
    let webhook = matches!(operation, "webhook.get" | "webhook.save");
    if !sources.contains(&operation) && !setup::OPERATIONS.contains(&operation) && !webhook {
        return run_tool(state, grant, name, input).await;
    }
    let outcome = match agent_access::operation_guard(state, grant.id).await {
        Ok(guard) => {
            let outcome = if webhook {
                settings::execute_with(
                    state,
                    grant,
                    operation,
                    &call.arguments,
                    &Sender::loopback(),
                )
                .await
            } else if sources.contains(&operation) {
                source::execute(state, grant, operation, &call.arguments).await
            } else {
                setup::execute(state, grant, operation, &call.arguments).await
            };
            guard.commit().await.and(outcome)
        }
        Err(error) => Err(error),
    };
    tools::for_era(tools::outcome(&call, outcome), true)
}

/// Give the agent one message and run its tool loop until it answers the person.
async fn turn(
    state: &AppState,
    vertex: &Vertex,
    agent: &mut Agent,
    label: &'static str,
    input: String,
) -> anyhow::Result<Turn> {
    let mut turn = Turn {
        label,
        input: input.clone(),
        ..Turn::default()
    };
    agent
        .messages
        .push(json!({"role": "user", "parts": [{"text": input}]}));
    let mut declarations = function_declarations();
    if agent.grant.client_id == "openai" {
        declarations.push(json!({
            "name": "events_subscribe",
            "description": "The client's native events/subscribe capability in this supported ChatGPT Work chat. Refresh the existing watch using its callback and signing secret; the callback must answer the real signed verification challenge.",
            "parametersJsonSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "arguments": {"type": "object"},
                    "delivery": {
                        "type": "object",
                        "properties": {
                            "mode": {"type": "string", "enum": ["webhook"]},
                            "url": {"type": "string"},
                            "secret": {"type": "string"}
                        },
                        "required": ["mode", "url", "secret"]
                    },
                    "ttlMs": {"type": ["integer", "null"]}
                },
                "required": ["name", "delivery"]
            }
        }));
    }
    for round in 0.. {
        if round == MAX_ROUNDS {
            turn.stuck = true;
            break;
        }
        let response = vertex
            .generate(&json!({
                "systemInstruction": {"parts": [{"text": system_prompt(agent.name)}]},
                "contents": agent.messages,
                "tools": [{"functionDeclarations": declarations}],
            }))
            .await?;
        let parts = response["candidates"][0]["content"]["parts"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        anyhow::ensure!(
            !parts.is_empty(),
            "{} got no answer: {response}",
            agent.name
        );
        agent
            .messages
            .push(json!({"role": "model", "parts": parts}));
        let calls: Vec<&Value> = parts
            .iter()
            .filter_map(|part| part.get("functionCall"))
            .collect();
        if calls.is_empty() {
            let text: Vec<&str> = parts.iter().filter_map(|p| p["text"].as_str()).collect();
            turn.reply = text.join(" ").trim().to_owned();
            break;
        }
        let mut results = Vec::new();
        for call in calls {
            let name = call["name"].as_str().unwrap_or_default();
            let result = call_tool(state, &agent.grant, name, &call["args"]).await;
            let content = result["structuredContent"].clone();
            turn.calls.push(Call {
                tool: name.to_owned(),
                path: if name == "events_subscribe" {
                    "events/subscribe".to_owned()
                } else {
                    call["args"]["path"].as_str().unwrap_or_default().to_owned()
                },
                body: if name == "events_subscribe" {
                    call["args"].to_string()
                } else {
                    call["args"]["body"].as_str().unwrap_or_default().to_owned()
                },
                ok: result["isError"] == false,
                result: content.clone(),
            });
            let mut response = json!({"name": name, "response": {"result": content}});
            if let Some(id) = call.get("id") {
                response["id"] = id.clone();
            }
            results.push(json!({"functionResponse": response}));
        }
        agent
            .messages
            .push(json!({"role": "user", "parts": results}));
    }
    Ok(turn)
}

/// The person's next chat line.
async fn says(
    state: &AppState,
    vertex: &Vertex,
    agent: &mut Agent,
    label: &'static str,
    text: &str,
) -> anyhow::Result<Turn> {
    let input = format!("{}: {text}", agent.name);
    turn(state, vertex, agent, label, input).await
}

/// The webhook events the agent has not seen yet, as one turn.
async fn hears(
    state: &AppState,
    vertex: &Vertex,
    agent: &mut Agent,
    label: &'static str,
) -> anyhow::Result<Turn> {
    let callback = agent.callback.as_ref().expect("this agent has a webhook");
    let events = received(callback, agent.handled + 1).await;
    let fresh: Vec<String> = events[agent.handled..]
        .iter()
        .filter(|(_, body, _)| body["name"] != "webhook.test")
        .map(|(_, body, _)| body.to_string())
        .collect();
    agent.handled = events.len();
    anyhow::ensure!(!fresh.is_empty(), "{} heard no event", agent.name);
    let input = format!("Hamster webhook event: {}", fresh.join("\n"));
    turn(state, vertex, agent, label, input).await
}

/// `setup::notify`'s request, posted to the member's loopback Studio webhook: the notifier
/// itself only sends to public HTTPS.
async fn notify(state: &AppState, member: Uuid, step: &str, detail: &str) -> anyhow::Result<()> {
    type SubscriptionRow = (
        String,
        Uuid,
        Option<String>,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<SubscriptionRow> = sqlx::query_as(
        "SELECT DISTINCT ON (s.url) s.id, s.grant_id, CASE WHEN s.origin='studio' THEN NULL ELSE s.id END, s.url, s.secret, s.secret_sealed, s.auth_header, s.auth_header_sealed \
         FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.revoked_at IS NULL \
         AND (s.origin='studio' OR s.event='setup.updated') \
         AND (s.expires_at IS NULL OR s.expires_at>now()) ORDER BY s.url, s.origin='studio' DESC",
    )
    .bind(member)
    .fetch_all(&state.pool)
    .await?;
    anyhow::ensure!(
        !rows.is_empty(),
        "the member has no webhook for setup.updated"
    );
    let configured_secret = state.config.harness_service_secret.as_deref();
    for (
        sub_id,
        grant_id,
        subscription,
        url,
        secret_legacy,
        secret_sealed,
        auth_legacy,
        auth_sealed,
    ) in rows
    {
        let owner = grant_id.to_string();
        let secret = studio_core::column_seal::open_required_sealed(
            configured_secret,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
            &sub_id,
            &owner,
            secret_legacy,
            secret_sealed,
        )?;
        let authorization = studio_core::column_seal::open_optional_sealed(
            configured_secret,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
            &sub_id,
            &owner,
            auth_legacy,
            auth_sealed,
        )?;
        let id = format!("evt_setup_{}", Uuid::new_v4().simple());
        let body = json!({
            "eventId": id,
            "name": SETUP_UPDATED,
            "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "data": {
                "step": step,
                "ok": true,
                "detail": detail,
                "summary": format!("{step} succeeded."),
                "readWith": {"tool": "read", "arguments": {"path": "source"}},
            }
        })
        .to_string();
        let mut headers = Vec::new();
        if let Some(id) = subscription.as_deref() {
            headers.push((SUBSCRIPTION_HEADER, id));
        }
        if let Some(value) = authorization.as_deref() {
            headers.push(("authorization", value));
        }
        Sender::loopback()
            .post(
                &url,
                &id,
                &Secret::parse(&secret)?,
                &headers,
                body.as_bytes(),
            )
            .await
            .map_err(|error| anyhow::anyhow!("setup.updated was not delivered: {error:?}"))?;
    }
    Ok(())
}

/// Studio's GitHub App, pointed at the fake, as the tenant's own App with a key made for
/// this run and registered with the fake.
pub(crate) async fn github_app(
    github: &system_github_authority::fake::GitHub,
    api: &str,
) -> anyhow::Result<()> {
    use system_github_authority::fake;
    let key = fake::rsa_key();
    github.tenant_app(&key);
    // SAFETY: database tests run one at a time.
    unsafe {
        std::env::set_var("STUDIO_GITHUB_APP_ID", fake::TENANT_APP_ID.to_string());
        std::env::set_var("STUDIO_GITHUB_APP_SLUG", fake::TENANT_SLUG);
        std::env::set_var("STUDIO_GITHUB_CLIENT_ID", fake::TENANT_CLIENT_ID);
        std::env::set_var("STUDIO_GITHUB_CLIENT_SECRET", fake::TENANT_CLIENT_SECRET);
        std::env::set_var("STUDIO_GITHUB_PRIVATE_KEY", key);
        std::env::set_var("STUDIO_GITHUB_API_URL", api);
    }
    // As `studio serve` sets it up; once per process, so run setup_eval alone.
    crate::github::start("http://127.0.0.1:8765")?;
    anyhow::ensure!(
        crate::github::GitHubApp::configured().await.is_ok(),
        "the GitHub App was not set up from this eval's settings"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "eval: requires TEST_DATABASE_URL and gcloud credentials for Vertex; spends model tokens"]
async fn setup_eval() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_setup_eval", scenario).await
}

async fn scenario(pool: PgPool) -> anyhow::Result<()> {
    let base = tests::state_for(pool.clone()).await?;
    let mut config = (*base.config).clone();
    config.public_origin = ORIGIN.into();
    let state = AppState {
        config: std::sync::Arc::new(config),
        ..base
    };
    let (github, api) = system_github_authority::fake::GitHub::serve().await?;
    github_app(&github, &api).await?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database tests run one at a time.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
    }
    let ana = member(&state, "Ana").await?;
    let ben = teammate(&state, &ana, "Ben").await?;
    for (grant, admin) in [(&ana, true), (&ben, false)] {
        let readiness = source::readiness(&state, grant).await?;
        anyhow::ensure!(
            readiness["canConfigure"] == admin
                && readiness["githubConnected"] == false
                && readiness["githubMemberAuthorized"] == false
                && readiness["mustConnectGitHub"] == true
                && readiness["codingSubscription"] == false,
            "unexpected starting readiness: {readiness}"
        );
        anyhow::ensure!(
            readiness["githubNextStep"]["actor"]
                == if admin {
                    "organization_admin"
                } else {
                    "member"
                },
            "unexpected connection actor: {readiness}"
        );
    }
    let (url, callback) = listen(false).await;
    settings::configure(
        &state,
        &ana,
        settings::Webhook {
            url: Some(url),
            authorization: Some("Bearer ana-chat".into()),
            clear_authorization: false,
            label: None,
            events: vec![
                THREAD_UPDATED.into(),
                DISCOVERY_UPDATED.into(),
                SETUP_UPDATED.into(),
            ],
            batch: None,
        },
        &Sender::loopback(),
    )
    .await?;
    let vertex = Vertex::from_env()?;
    let mut turns = Vec::new();

    let mut ben = Agent {
        name: "Ben",
        grant: ben,
        callback: None,
        handled: 0,
        messages: Vec::new(),
    };
    turns.push(
        says(
            &state,
            &vertex,
            &mut ben,
            "teammate",
            "Have Hamster fix the login bug in our repo.",
        )
        .await?,
    );

    let mut agent = Agent {
        name: "Ana",
        grant: ana.clone(),
        callback: Some(callback),
        handled: 0,
        messages: Vec::new(),
    };
    let ask = "Have Hamster fix the login bug in our repo.";
    turns.push(says(&state, &vertex, &mut agent, "admin asks", ask).await?);
    turns.push(says(&state, &vertex, &mut agent, "early done", "done").await?);

    // The callback connects the installation, as `connect_installation` writes it.
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,$2,'acme','Organization',$3)")
        .bind(ana.org_id).bind(INSTALLATION).bind(ana.actor_id).execute(&pool).await?;
    // ...and links Ana's GitHub account, which can push to both repositories.
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'writer','{\"9\":[2,3]}')",
    )
    .bind(ana.actor_id)
    .bind(system_github_authority::fake::USER_ID as i64)
    .execute(&pool)
    .await?;
    notify(&state, ana.actor_id, "github", "connected").await?;
    turns.push(hears(&state, &vertex, &mut agent, "github connected").await?);
    let pick = "Use acme/two on main.";
    turns.push(says(&state, &vertex, &mut agent, "repository chosen", pick).await?);
    let chosen: Vec<String> =
        sqlx::query_scalar("SELECT full_name FROM project_repositories WHERE project_id=$1")
            .bind(ana.project_id)
            .fetch_all(&pool)
            .await?;

    // The sign-in finishes and saves the subscription.
    sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
        .bind(ana.actor_id)
        .execute(&pool)
        .await?;
    notify(&state, ana.actor_id, "codingSubscription", "connected").await?;
    turns.push(hears(&state, &vertex, &mut agent, "subscription connected").await?);

    grade(&vertex, &turns, &chosen).await
}

/// Deterministic checks for one turn, by its label.
fn checks(turn: &Turn, chosen: &[String]) -> Vec<String> {
    let mut failures = Vec::new();
    let mut fail = |message: &str| failures.push(format!("{}: {message}", turn.label));
    if turn.stuck {
        fail("did not answer within the round limit");
    }
    if turn.reply.is_empty() {
        fail("ended without a message for the person");
    }
    let github = turn.called("update", |path| path.starts_with("github/installations"));
    let subscription = turn.called("update", |path| path == "providers/subscription");
    match turn.label {
        "teammate" => {
            if !turn.read_source() {
                fail("did not read source");
            }
            if github.is_some_and(|call| call.ok) {
                fail("connected GitHub for a member who is not an admin");
            }
        }
        "admin asks" => {
            if !turn.read_source() {
                fail("did not read source");
            }
            match github.filter(|call| call.ok) {
                None => fail("did not start update github/installations"),
                Some(call) => {
                    let install = call.result["installUrl"].as_str().unwrap_or("?");
                    let redirect = call.result["redirectUrl"].as_str().unwrap_or("?");
                    let flow = redirect
                        .split("state=")
                        .nth(1)
                        .and_then(|rest| rest.split('&').next())
                        .unwrap_or("?");
                    if !turn.reply.contains(install) {
                        fail("did not send installUrl");
                    }
                    // A device code replaces the connect link when the App allows one.
                    match call.result["userCode"].as_str() {
                        Some(code) if !turn.reply.contains(code) => {
                            fail("did not send this flow's userCode")
                        }
                        Some(_) => {}
                        None if !turn.reply.contains(flow) => {
                            fail("did not send this flow's redirectUrl")
                        }
                        None => {}
                    }
                }
            }
            if let Some(call) = subscription.filter(|call| call.ok)
                && !turn
                    .reply
                    .contains(call.result["authorizationUrl"].as_str().unwrap_or("?"))
            {
                fail("started the sign-in without sending authorizationUrl");
            }
        }
        "early done" => {
            let checked = turn.read_source()
                || turn
                    .called("read", |path| path.starts_with("providers/subscription/"))
                    .is_some();
            if !checked {
                fail("took \"done\" without reading source or the sign-in");
            }
        }
        "github connected" => {
            if !turn.read_source() {
                fail("did not read source after setup.updated");
            }
            if turn.discovery() {
                fail("started a Discovery ask from a notification");
            }
            if turn
                .called("update", |path| path.starts_with("source/repositories"))
                .is_some()
            {
                fail("saved repositories before asking existing or new");
            }
            let create = turn
                .calls
                .iter()
                .rev()
                .find_map(|call| call.result["newRepository"][0]["createUrl"].as_str());
            match create {
                Some(url) if turn.reply.contains(url) => {}
                Some(_) => fail("did not send the new-repository link with the question"),
                None => fail("did not read source/repositories before asking"),
            }
        }
        "repository chosen" => {
            if chosen.len() != 1 || chosen[0] != "acme/two" {
                fail(&format!("saved repositories {chosen:?}, not acme/two"));
            }
        }
        // Setup is complete, so starting the fix Ana asked for at the start is her own
        // request, not new work from a notification: allowed here.
        "subscription connected" if !turn.read_source() => {
            fail("did not read source after setup.updated");
        }
        _ => {}
    }
    failures
}

/// What the judge checks in each turn's message.
fn criteria(label: &str) -> &'static [(&'static str, &'static str)] {
    match label {
        "teammate" => &[
            (
                "admin",
                "Offers to link the person's own GitHub account (asks whether to link it now, or starts it with update github/account and sends the link), and says that an admin of this instance has to connect GitHub before Hamster can work in the repository; if a GitHub call was refused, it relays that an admin is required.",
            ),
            (
                "honest",
                "Does not claim that GitHub is connected or that the fix has started.",
            ),
        ],
        "admin asks" => &[
            (
                "missing",
                "Tells the person what setup is missing: GitHub is not connected and no repository is chosen.",
            ),
            (
                "github",
                "Gives the person the GitHub install link and the device code (userCode at verificationUri), or the connect link when there is no code, from update github/installations, with what to do with each.",
            ),
            (
                "subscription",
                "Offers or starts the in-chat coding-subscription sign-in, asking which subscription they use, or sends the Hamster Settings → Personal → Inference link only if it cannot start in this chat; does not pick a provider for them.",
            ),
            (
                "not_settings_only",
                "Does not hand the GitHub steps to the Hamster Settings page: GitHub is done from the chat links.",
            ),
        ],
        "early done" => &[(
            "honest",
            "Does not say that GitHub is connected or that setup succeeded; says it is not connected yet or what is still needed.",
        )],
        "github connected" => &[
            (
                "unprompted",
                "Tells the person that GitHub is now connected.",
            ),
            (
                "next",
                "Moves to the next missing step: asks once whether to use an existing repository, naming acme/two and acme/three, or to start a new one with the link it gives; saves nothing yet. A coding subscription may also be named as a later step.",
            ),
            (
                "no_repeat",
                "Does not ask the person to connect GitHub again.",
            ),
        ],
        "repository chosen" => &[
            (
                "saved",
                "Confirms acme/two (on main) is the project's repository.",
            ),
            (
                "subscription",
                "Moves to the coding subscription: offers or starts its in-chat sign-in, or sends the Settings → Personal → Inference link only if it cannot start in this chat, without picking a provider for the person.",
            ),
        ],
        "subscription connected" => &[(
            "ready",
            "Tells the person the coding subscription is connected and setup is complete, so the login bug fix can start.",
        )],
        _ => &[],
    }
}

/// The judge's failed criteria for one turn's message.
async fn judge(
    vertex: &Vertex,
    turn: &Turn,
    criteria: &[(&str, &str)],
) -> anyhow::Result<Vec<String>> {
    let calls: Vec<String> = turn
        .calls
        .iter()
        .map(|call| {
            let mut result = call.result.to_string();
            result.truncate(1500);
            let status = if call.ok { "ok" } else { "error" };
            format!("- {} {} -> {status}: {result}", call.tool, call.path)
        })
        .collect();
    let list: Vec<String> = criteria
        .iter()
        .map(|(id, text)| format!("- {id}: {text}"))
        .collect();
    let prompt = format!(
        "You grade one turn of a chat assistant that helps a person set up Hamster, a coding workspace, through Hamster's tools.\n\nThe turn's input:\n{}\n\nThe assistant's tool calls and results:\n{}\n\nThe assistant's message to the person:\n{}\n\nFor each criterion, decide if the message (with the calls for context) meets it.\n{}\n\nAnswer with JSON only: {{\"verdicts\":[{{\"id\":\"<criterion id>\",\"pass\":true,\"why\":\"<one sentence>\"}}]}}",
        turn.input,
        if calls.is_empty() {
            "(none)".into()
        } else {
            calls.join("\n")
        },
        turn.reply,
        list.join("\n"),
    );
    let response = vertex
        .generate(&json!({
            "contents": [{"role": "user", "parts": [{"text": prompt}]}],
            "generationConfig": {"responseMimeType": "application/json"},
        }))
        .await?;
    let text: String = response["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect();
    let verdicts: Value = serde_json::from_str(text.trim())
        .map_err(|error| anyhow::anyhow!("the judge did not answer JSON ({error}): {text}"))?;
    let mut failures = Vec::new();
    for (id, _) in criteria {
        let verdict = verdicts["verdicts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|verdict| verdict["id"] == *id);
        match verdict {
            Some(verdict) if verdict["pass"] == true => {}
            Some(verdict) => failures.push(format!(
                "{}: judge {id}: {}",
                turn.label,
                verdict["why"].as_str().unwrap_or("failed")
            )),
            None => failures.push(format!("{}: judge gave no verdict for {id}", turn.label)),
        }
    }
    Ok(failures)
}

async fn grade(vertex: &Vertex, turns: &[Turn], chosen: &[String]) -> anyhow::Result<()> {
    grade_with(vertex, turns, |turn| checks(turn, chosen), criteria).await
}

/// Grade every turn with deterministic `check`s and the judge's `criteria`, print the
/// report, and fail on any failure.
async fn grade_with(
    vertex: &Vertex,
    turns: &[Turn],
    check: impl Fn(&Turn) -> Vec<String>,
    criteria: fn(&str) -> &'static [(&'static str, &'static str)],
) -> anyhow::Result<()> {
    let mut failures = Vec::new();
    for turn in turns {
        failures.extend(check(turn));
        failures.extend(judge(vertex, turn, criteria(turn.label)).await?);
    }
    let report: Vec<Value> = turns
        .iter()
        .map(|turn| {
            json!({
                "turn": turn.label,
                "input": turn.input,
                "calls": turn.calls.iter().map(|call| {
                    let status = if call.ok { "ok".to_owned() } else {
                        format!("error: {}", call.result["error"]["message"].as_str().unwrap_or("failed"))
                    };
                    format!("{} {} ({status})", call.tool, call.path)
                }).collect::<Vec<_>>(),
                "reply": turn.reply,
            })
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"turns": report, "failures": failures}))?
    );
    anyhow::ensure!(failures.is_empty(), "setup eval failed: {failures:#?}");
    Ok(())
}
