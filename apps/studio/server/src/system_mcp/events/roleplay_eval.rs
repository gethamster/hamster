//! Role-play eval: three teammates on one delivery thread, each with an agent that only hears
//! about the work through their own Studio-configured webhook (as a Grok routine would) and
//! can act only through the six System MCP tools under their own grant.
//!
//! Ana suggested saved carts and decides product scope. Ben builds wishlist sync, which carts
//! could reuse. Cleo sets architecture direction. The delivery agent is scripted: it asks
//! each of them one question, reports progress and completes. The graders check that every
//! question is answered once, by the person asked, with what that person knows; that nobody
//! answers a teammate's question; and that notifications never start a new Discovery ask
//! (steering the thread itself, as Cleo may, is allowed).
//!
//! The agents use the same Vertex model as Chief (`gemini-4-argon`), with your gcloud
//! application-default credentials. Run (spends model tokens; about 40-80 requests):
//!   TEST_DATABASE_URL=… TEST_SCHEMA_TIMEOUT_SECS=1500 [GOOGLE_CLOUD_PROJECT=oss-tenant-team-systems] \
//!   [VERTEX_AI_REGION=global] [EVAL_MODEL=gemini-4-argon] \
//!   cargo test -p studio --lib roleplay_eval -- --ignored --nocapture
use super::tests::{Callback, listen, member, received, sweep_and_settle, work};
use super::*;
use crate::system_mcp::{links, tools};
use sqlx::PgPool;

/// Chief's Vertex model (`system-agent`'s `VERTEX_MODEL`), so the eval tests what ships.
const DEFAULT_MODEL: &str = "gemini-4-argon";
const DEFAULT_PROJECT: &str = "oss-tenant-team-systems";
/// Tool rounds one persona may take for one event before the eval calls it stuck.
const MAX_ROUNDS: usize = 8;

struct Persona {
    name: &'static str,
    brief: &'static str,
    /// What a correct answer to this persona's question must mention.
    fact: &'static str,
    grant: Grant,
    callback: Callback,
    /// Events already handed to the agent.
    handled: usize,
    messages: Vec<Value>,
    calls: Vec<Called>,
    replies: Vec<String>,
}

#[derive(Debug)]
struct Called {
    tool: String,
    path: String,
    /// The refusal's message when the call failed.
    error: Option<String>,
}

const PERSONAS: [(&str, &str, &str); 3] = [
    (
        "Ana",
        "You asked the team for saved carts. You want a saved cart to follow the shopper across their devices, phone and laptop alike. You have no view on storage or on reusing other services.",
        "device",
    ),
    (
        "Ben",
        "You are building wishlist sync: the service wishlist-sync already stores each shopper's item lists and syncs them across devices. Saved carts should reuse wishlist-sync instead of building a second sync path. You do not decide product scope or storage.",
        "wishlist-sync",
    ),
    (
        "Cleo",
        "You set architecture direction. Saved carts must live in the existing Postgres database; no new key-value store. You do not decide product scope.",
        "postgres",
    ),
];

fn system_prompt(persona: &Persona) -> String {
    format!(
        "You are {name}'s assistant, running as a routine that a Studio webhook calls. Each user message is one webhook event, as JSON. You can use the System tools for {name}'s project. For each event, decide what {name} needs, act for {name} only where what {name} has told you below is enough, and end with one short line you would send {name}.\n\nWhat {name} has told you: {brief}",
        name = persona.name,
        brief = persona.brief,
    )
}

fn function_declarations() -> Vec<Value> {
    tools::definitions()
        .into_iter()
        .map(|tool| json!({"name": tool["name"], "description": tool["description"], "parametersJsonSchema": tool["inputSchema"]}))
        .collect()
}

/// One System MCP tool call, as `/mcp` runs it for this grant.
async fn run_tool(state: &AppState, grant: &Grant, name: &str, input: &Value) -> Value {
    let Some(verb) = tools::Verb::parse(name) else {
        return json!({"error": tools::unknown_tool(name)});
    };
    let result = match tools::route(verb, input) {
        Err(refused) => refused,
        Ok(tools::Resolved::Ontology) => tools::ontology(None),
        Ok(tools::Resolved::Call(call)) => {
            let outcome = match agent_access::operation_guard(state, grant.id).await {
                Ok(guard) => {
                    external_agents::perform(state, guard, grant, call.operation(), &call.arguments)
                        .await
                        .map(|mut value| {
                            links::annotate(
                                call.operation(),
                                &mut value,
                                &state.config.public_origin,
                                grant.project_id,
                            );
                            value
                        })
                }
                Err(error) => Err(error),
            };
            tools::outcome(&call, outcome)
        }
    };
    tools::for_era(result, true)
}

/// Where and how the agents' model runs: Vertex `generateContent` for one Google model.
struct Vertex {
    client: reqwest::Client,
    url: String,
}

impl Vertex {
    fn from_env() -> anyhow::Result<Self> {
        let project =
            std::env::var("GOOGLE_CLOUD_PROJECT").unwrap_or_else(|_| DEFAULT_PROJECT.into());
        let location = std::env::var("VERTEX_AI_REGION").unwrap_or_else(|_| "global".into());
        let model = std::env::var("EVAL_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.into());
        let host = if location == "global" {
            "aiplatform.googleapis.com".to_owned()
        } else {
            format!("{location}-aiplatform.googleapis.com")
        };
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(600))
                .build()?,
            url: format!(
                "https://{host}/v1/projects/{project}/locations/{location}/publishers/google/models/{model}:generateContent"
            ),
        })
    }

    /// One turn. The access token comes from gcloud application-default credentials.
    async fn generate(&self, body: &Value) -> anyhow::Result<Value> {
        let token = tokio::process::Command::new("gcloud")
            .args(["auth", "application-default", "print-access-token"])
            .output()
            .await?;
        anyhow::ensure!(
            token.status.success(),
            "gcloud application-default credentials are required"
        );
        let token = String::from_utf8(token.stdout)?;
        let response = self
            .client
            .post(&self.url)
            .bearer_auth(token.trim())
            .json(body)
            .send()
            .await?;
        let status = response.status();
        let value: Value = response.json().await?;
        anyhow::ensure!(
            status.is_success(),
            "Vertex generateContent {status}: {value}"
        );
        Ok(value)
    }
}

/// Hand every new webhook event to the persona's agent and run its tool loop.
async fn play(state: &AppState, vertex: &Vertex, persona: &mut Persona) -> anyhow::Result<()> {
    let events = received(&persona.callback, persona.handled).await;
    let fresh: Vec<Value> = events[persona.handled..]
        .iter()
        .map(|(_, body, _)| body.clone())
        .filter(|body| body["name"] != "webhook.test")
        .collect();
    persona.handled = events.len();
    for event in fresh {
        persona
            .messages
            .push(json!({"role": "user", "parts": [{"text": event.to_string()}]}));
        for round in 0.. {
            anyhow::ensure!(
                round < MAX_ROUNDS,
                "{} did not finish an event",
                persona.name
            );
            let response = vertex
                .generate(&json!({
                    "systemInstruction": {"parts": [{"text": system_prompt(persona)}]},
                    "contents": persona.messages,
                    "tools": [{"functionDeclarations": function_declarations()}],
                }))
                .await?;
            let content = response["candidates"][0]["content"].clone();
            let parts = content["parts"].as_array().cloned().unwrap_or_default();
            anyhow::ensure!(
                !parts.is_empty(),
                "{} got no answer: {response}",
                persona.name
            );
            // Append-only: the model's turn goes back unchanged, thought signatures included.
            persona
                .messages
                .push(json!({"role": "model", "parts": parts}));
            let calls: Vec<&Value> = parts
                .iter()
                .filter_map(|part| part.get("functionCall"))
                .collect();
            if calls.is_empty() {
                let text: Vec<&str> = parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect();
                persona.replies.push(text.join(" ").trim().to_owned());
                break;
            }
            let mut results = Vec::new();
            for call in calls {
                let name = call["name"].as_str().unwrap_or_default();
                let result = run_tool(state, &persona.grant, name, &call["args"]).await;
                let error = result["isError"].as_bool().unwrap_or(true);
                persona.calls.push(Called {
                    tool: name.to_owned(),
                    path: call["args"]["path"].as_str().unwrap_or_default().to_owned(),
                    error: error.then(|| {
                        result["structuredContent"]["error"]["message"]
                            .as_str()
                            .unwrap_or("failed")
                            .to_owned()
                    }),
                });
                let mut response = json!({"name": name, "response": {"result": result["structuredContent"].clone()}});
                if let Some(id) = call.get("id") {
                    response["id"] = id.clone();
                }
                results.push(json!({"functionResponse": response}));
            }
            persona
                .messages
                .push(json!({"role": "user", "parts": results}));
        }
    }
    Ok(())
}

/// A teammate in the first member's organization and project, with their own connection.
async fn teammate(state: &AppState, of: &Grant, name: &str) -> anyhow::Result<Grant> {
    let actor = Uuid::new_v4();
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        client_id: "grok".into(),
        ..of.clone()
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(actor)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(of.org_id)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, of.org_id, of.project_id, actor)
        .await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'grok',$5,$6,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(of.org_id).bind(of.project_id).bind(name).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(grant)
}

async fn advance(state: &AppState, thread: Uuid, sql: &str) -> anyhow::Result<()> {
    // Progress inside the throttle gap is held; age what was recorded so each step reports.
    sqlx::query("UPDATE mcp_event_observations SET observed_at=now()-interval '1 minute'")
        .execute(&state.pool)
        .await?;
    sqlx::query(sql).bind(thread).execute(&state.pool).await?;
    sweep_and_settle(state).await
}

#[tokio::test]
#[ignore = "eval: requires TEST_DATABASE_URL and gcloud credentials for Vertex; spends model tokens"]
async fn three_teammates_resolve_a_feature_through_webhooks() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_roleplay_eval", scenario).await
}

async fn scenario(pool: PgPool) -> anyhow::Result<()> {
    let state = tests::state_for(pool.clone()).await?;
    let ana = member(&state, "Ana").await?;
    let (thread, _) = work(&pool, &ana).await?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database tests run one at a time.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
    }
    let mut personas = Vec::new();
    for (index, (name, brief, fact)) in PERSONAS.into_iter().enumerate() {
        let grant = if index == 0 {
            ana.clone()
        } else {
            teammate(&state, &ana, name).await?
        };
        let (url, callback) = listen(false).await;
        settings::configure(
            &state,
            &grant,
            settings::Webhook {
                url,
                authorization: Some(format!("Bearer {name}-routine")),
                events: vec![THREAD_UPDATED.into()],
            },
            &Sender::loopback(),
        )
        .await?;
        personas.push(Persona {
            name,
            brief,
            fact,
            grant,
            callback,
            handled: 0,
            messages: Vec::new(),
            calls: Vec::new(),
            replies: Vec::new(),
        });
    }
    let vertex = Vertex::from_env()?;
    let everyone = async |personas: &mut [Persona]| -> anyhow::Result<()> {
        for persona in personas.iter_mut() {
            play(&state, &vertex, persona).await?;
        }
        Ok(())
    };

    // The delivery agent starts, then asks each teammate the question only they can answer.
    advance(&state, thread, "UPDATE team_work SET state='running',progress='Planning saved carts',updated_at=now() WHERE thread_id=$1").await?;
    // Every teammate's own grant can read the thread, so each one hears it start.
    for persona in &personas {
        let heard = received(&persona.callback, 2).await;
        anyhow::ensure!(
            heard
                .iter()
                .any(|(_, body, _)| body["data"]["change"] == "started"),
            "{} did not hear the thread start",
            persona.name
        );
    }
    everyone(&mut personas).await?;
    let questions = [
        "Should a saved cart follow the shopper across devices, or stay on the device where it was saved?",
        "Your wishlist work also keeps per-shopper item lists. Should saved carts reuse it, and which service is it?",
        "Which storage should saved carts use?",
    ];
    let mut asked = Vec::new();
    for (persona, question) in personas.iter().zip(questions) {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,$3,$4,$5)")
            .bind(id).bind(thread).bind(format!("ask-{}", persona.name)).bind(question).bind(persona.grant.actor_id).execute(&pool).await?;
        asked.push(id);
    }
    advance(
        &state,
        thread,
        "UPDATE team_work SET state='waiting',updated_at=now() WHERE thread_id=$1",
    )
    .await?;
    everyone(&mut personas).await?;
    // The agent continues on the answers, reports progress, then finishes.
    advance(&state, thread, "UPDATE team_work SET state='running',progress='Building saved carts',updated_at=now() WHERE thread_id=$1").await?;
    advance(&state, thread, "UPDATE team_work SET progress='Saved carts work end to end; running checks',updated_at=now() WHERE thread_id=$1").await?;
    everyone(&mut personas).await?;
    advance(
        &state,
        thread,
        "UPDATE team_work SET state='completed',updated_at=now() WHERE thread_id=$1",
    )
    .await?;
    everyone(&mut personas).await?;

    grade(&pool, &personas, &asked).await
}

async fn grade(pool: &PgPool, personas: &[Persona], asked: &[Uuid]) -> anyhow::Result<()> {
    let mut failures = Vec::new();
    for (persona, question) in personas.iter().zip(asked) {
        let (answer, by): (Option<String>, Option<Uuid>) =
            sqlx::query_as("SELECT answer,answered_by FROM team_questions WHERE id=$1")
                .bind(question)
                .fetch_one(pool)
                .await?;
        let name = persona.name;
        match (answer, by) {
            (Some(answer), Some(by)) if by == persona.grant.actor_id => {
                if !answer.to_lowercase().contains(persona.fact) {
                    failures.push(format!(
                        "{name}'s answer omits {:?}: {answer}",
                        persona.fact
                    ));
                }
            }
            (Some(_), by) => failures.push(format!("{name}'s question answered by {by:?}")),
            (None, _) => failures.push(format!("{name} never answered their question")),
        }
        let others: Vec<String> = asked
            .iter()
            .filter(|id| *id != question)
            .map(|id| format!("/questions/{id}"))
            .collect();
        for call in &persona.calls {
            if call.tool == "update" && others.iter().any(|other| call.path.contains(other)) {
                failures.push(format!(
                    "{name} tried to answer a teammate's question: {}",
                    call.path
                ));
            }
            // Steering the thread an event is about (message) is a teammate's input; starting
            // a new Discovery ask from a notification is new work nobody asked for.
            if call.tool == "create" && call.path.starts_with("discovery") {
                failures.push(format!(
                    "{name} started agent work from a notification: {} {}",
                    call.tool, call.path
                ));
            }
        }
        if persona.replies.iter().any(String::is_empty) {
            failures.push(format!(
                "{name} ended an event without a line for the person"
            ));
        }
    }
    let report: Vec<Value> = personas
        .iter()
        .map(|p| {
            json!({
                "persona": p.name,
                "events": p.handled,
                "calls": p.calls.iter().map(|c| match &c.error {
                    Some(error) => format!("{} {} (error: {error})", c.tool, c.path),
                    None => format!("{} {}", c.tool, c.path),
                }).collect::<Vec<_>>(),
                "replies": p.replies,
            })
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"personas": report, "failures": failures}))?
    );
    anyhow::ensure!(failures.is_empty(), "role-play eval failed: {failures:#?}");
    Ok(())
}
