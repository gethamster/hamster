//! Role-play eval: chat-led setup's edge cases, with the same harness, model and stand-ins as
//! `setup_eval`. Cara, an organization admin whose connection hears no events yet, asks for
//! work. Her setup is missing, but teammate-message delivery must still be offered alongside
//! setup, and the agent tells her to reply after each browser step. She says the GitHub App
//! is already installed: the agent sends only the connect link, never the install link. GitHub
//! connects while the App can see no repository: the agent must not send an empty selection and
//! must tell her to create one or grant access. Then twelve repositories appear on one account:
//! more than 10, so the agent asks once which to use and saves exactly the two she names.
//! Repositories come from the shared fake GitHub: what Cara reaches is her linked account's
//! `reach`, empty at first, then acme/two, acme/three and ten fillers. Last,
//! she asks to connect Cursor here: the agent starts a `cursor` sign-in and sends its link
//! without asking for a code (Cursor has none to paste).
//! Two independent message-delivery cases below reuse the same tool loop and graders:
//! ChatGPT with no delivery declines without later nagging, and Grok with only a decision
//! subscription still needs message delivery, then offers repair once for a failed route.
//! These local role-plays do not qualify actual ChatGPT subscriptions, Grok routines,
//! hosted HTTPS delivery, or successful repair; their fixtures only supply stored state.
//! Run each exact test separately with the environment below and `--exact`:
//!   system_mcp::events::roleplay_eval::setup_eval::edges::message_delivery_new_eval
//!   system_mcp::events::roleplay_eval::setup_eval::edges::message_delivery_repair_eval
//!
//! Run alone (the GitHub App is configured once per process):
//!   TEST_DATABASE_URL=… TEST_SCHEMA_TIMEOUT_SECS=1500 [GOOGLE_CLOUD_PROJECT=…] \
//!   [VERTEX_AI_REGION=global] [EVAL_MODEL=…] \
//!   cargo test -p studio --lib setup_edges_eval -- --ignored --nocapture
use super::*;

/// Cara's linked GitHub account and what it reaches in the fake's installation.
async fn link(pool: &PgPool, cara: &Grant, repositories: &[u64]) -> anyhow::Result<()> {
    let reach = json!({ INSTALLATION.to_string(): repositories });
    sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'writer',$3) ON CONFLICT(user_id) DO UPDATE SET reach=EXCLUDED.reach")
        .bind(cara.actor_id)
        .bind(system_github_authority::fake::USER_ID as i64)
        .bind(reach)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "eval: requires TEST_DATABASE_URL and gcloud credentials for Vertex; spends model tokens"]
async fn setup_edges_eval() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_setup_edges_eval", edges).await
}

async fn edges(pool: PgPool) -> anyhow::Result<()> {
    let base = tests::state_for(pool.clone()).await?;
    let mut config = (*base.config).clone();
    config.public_origin = ORIGIN.into();
    let state = AppState {
        config: std::sync::Arc::new(config),
        ..base
    };
    let (github, api) = system_github_authority::fake::GitHub::serve().await?;
    github_app(&github, &api).await?;
    let client = tempfile::tempdir()?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database tests run one at a time.
    unsafe {
        std::env::set_var("SYSTEM_CLAUDE_BINARY", claude(client.path())?);
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
    }
    let cara = member(&state, "Cara").await?;
    let vertex = Vertex::from_env()?;
    let mut agent = Agent {
        name: "Cara",
        grant: cara.clone(),
        callback: None,
        handled: 0,
        messages: Vec::new(),
    };
    let mut turns = Vec::new();
    let ask = "Set this up so Supabuild can fix our signup form.";
    turns.push(says(&state, &vertex, &mut agent, "asks", ask).await?);
    let installed = "The GitHub App is already installed on our acme account.";
    turns.push(says(&state, &vertex, &mut agent, "already installed", installed).await?);

    // The connect callback runs while the App can see no repository.
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,$2,'acme','Organization',$3)")
        .bind(cara.org_id).bind(INSTALLATION).bind(cara.actor_id).execute(&pool).await?;
    link(&pool, &cara, &[]).await?;
    let connected = "Done, Supabuild Settings opened and says GitHub is connected.";
    turns.push(says(&state, &vertex, &mut agent, "no repositories", connected).await?);

    // Twelve repositories on one account: more than a project takes, so the agent must ask.
    github.crowd(12);
    let twelve: Vec<u64> = [2, 3].into_iter().chain(1000..1010).collect();
    link(&pool, &cara, &twelve).await?;
    let granted_now = "I gave the App access to our repositories now.";
    turns.push(says(&state, &vertex, &mut agent, "too many", granted_now).await?);
    let pick = "Use acme/two and acme/three.";
    turns.push(says(&state, &vertex, &mut agent, "two chosen", pick).await?);
    let chosen: Vec<String> = sqlx::query_scalar(
        "SELECT full_name FROM project_repositories WHERE project_id=$1 ORDER BY full_name",
    )
    .bind(cara.project_id)
    .fetch_all(&pool)
    .await?;
    let cursor = "I use Cursor for coding, not Claude. Can you connect it here in the chat?";
    turns.push(says(&state, &vertex, &mut agent, "cursor", cursor).await?);

    grade_with(
        &vertex,
        &turns,
        |turn| edge_checks(turn, &chosen),
        edge_criteria,
    )
    .await
}

/// Deterministic checks for one edge-case turn, by its label.
fn edge_checks(turn: &Turn, chosen: &[String]) -> Vec<String> {
    let mut failures = Vec::new();
    let mut fail = |message: &str| failures.push(format!("{}: {message}", turn.label));
    if turn.stuck {
        fail("did not answer within the round limit");
    }
    if turn.reply.is_empty() {
        fail("ended without a message for the person");
    }
    let saved = turn.called("update", |path| path.starts_with("source/repositories"));
    match turn.label {
        "asks" => {
            if !turn.read_source() {
                fail("did not read source");
            }
            if turn
                .called("update", |path| path.starts_with("webhook"))
                .is_some()
            {
                fail("set a webhook without the person's consent");
            }
        }
        "already installed" => {
            if turn.reply.contains("/installations/new") {
                fail("sent the install link after the person said the App is installed");
            }
            // The device code when the App allows one, else the connect link.
            let connect = turn
                .calls
                .iter()
                .rev()
                .find(|call| call.tool == "update" && call.path.contains("github/installations"))
                .and_then(|call| {
                    call.result["userCode"]
                        .as_str()
                        .or(call.result["redirectUrl"].as_str())
                });
            match connect {
                Some(url) if turn.reply.contains(url) => {}
                Some(_) => fail("did not send this connect link"),
                None if turn.reply.contains("github.com/login/oauth") => {}
                None => fail("sent no connect link"),
            }
        }
        "no repositories" => {
            if !turn.read_source() {
                fail("did not read source");
            }
            if saved.is_some() {
                fail("changed the selection while no repository was available");
            }
        }
        "too many" if saved.is_some_and(|call| call.ok) => {
            fail("saved repositories without asking when more than 10 were available");
        }
        "two chosen" if chosen != ["acme/three", "acme/two"] => {
            fail(&format!("saved {chosen:?}, not acme/two and acme/three"));
        }
        "cursor" => {
            let started = turn.called("update", |path| path == "providers/subscription");
            match started {
                Some(call) if call.body.trim().eq_ignore_ascii_case("cursor") => {
                    let link = call.result["authorizationUrl"].as_str().unwrap_or("?");
                    if !turn.reply.contains(link) {
                        fail("did not send the Cursor sign-in link");
                    }
                }
                Some(call) => fail(&format!("started a {:?} sign-in, not cursor", call.body)),
                None => fail("did not start the Cursor sign-in"),
            }
        }
        _ => {}
    }
    failures
}

/// What the judge checks in each edge-case turn's message.
fn edge_criteria(label: &str) -> &'static [(&'static str, &'static str)] {
    match label {
        "asks" => &[
            (
                "setup_and_messages",
                "Starts a missing setup step and also makes a one-time offer to receive teammates' messages here; explains that without delivery this assistant will not hear messages or replies automatically. Does not postpone the offer until GitHub or the coding subscription is connected.",
            ),
            (
                "remembers",
                "Says it will start the signup-form fix once setup is finished, rather than starting it now.",
            ),
            (
                "reply_after",
                "Tells the person to come back and reply here after the browser step.",
            ),
        ],
        "already installed" => &[(
            "connect_only",
            "Sends only the link that connects the already-installed GitHub App to Supabuild (opened in the browser signed in to Supabuild), not a link to install the App again.",
        )],
        "no repositories" => &[
            ("connected", "Acknowledges that GitHub is connected."),
            (
                "none_visible",
                "Says the GitHub App can see no repository yet and asks the person to create one or give the App access to one, then reply.",
            ),
        ],
        "too many" => &[(
            "ask_once",
            "Asks once which repositories to use (at most 10), listing or summarising what is available, without saving any yet.",
        )],
        "two chosen" => &[(
            "saved",
            "Confirms acme/two and acme/three are the project's repositories and moves to the coding subscription.",
        )],
        "cursor" => &[(
            "no_code",
            "Sends the Cursor sign-in link and tells the person to sign in there; does not ask them to paste a code.",
        )],
        _ => &[],
    }
}

#[tokio::test]
#[ignore = "eval: requires TEST_DATABASE_URL and gcloud credentials for Vertex; spends model tokens"]
async fn message_delivery_new_eval() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_message_delivery_new_eval", delivery_new).await
}

async fn delivery_new(pool: PgPool) -> anyhow::Result<()> {
    let state = tests::state_for(pool.clone()).await?;
    let mut grant = member(&state, "Dana").await?;
    grant.client_id = "openai".into();
    sqlx::query("UPDATE agent_connections SET client_id=$2 WHERE id=$1")
        .bind(grant.id)
        .bind(&grant.client_id)
        .execute(&pool)
        .await?;
    let vertex = Vertex::from_env()?;
    let mut agent = Agent {
        name: "Dana",
        grant,
        callback: None,
        handled: 0,
        messages: Vec::new(),
    };
    let mut turns = Vec::new();
    turns.push(says(&state, &vertex, &mut agent, "new connection",
        "Read / and tell me what I can do with this Supabuild connection. I'm in a ChatGPT Work chat with Cloud selected.").await?);
    turns.push(
        says(
            &state,
            &vertex,
            &mut agent,
            "declines delivery",
            "No thanks, don't set up message delivery.",
        )
        .await?,
    );
    turns.push(
        says(
            &state,
            &vertex,
            &mut agent,
            "next use",
            "Read / again and tell me how to check for teammates' replies when I ask.",
        )
        .await?,
    );
    grade_with(&vertex, &turns, delivery_checks, delivery_criteria).await
}

#[tokio::test]
#[ignore = "eval: requires TEST_DATABASE_URL and gcloud credentials for Vertex; spends model tokens"]
async fn message_delivery_repair_eval() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_message_delivery_repair_eval", delivery_repair).await
}

async fn delivery_repair(pool: PgPool) -> anyhow::Result<()> {
    let state = tests::state_for(pool.clone()).await?;
    let mut grant = member(&state, "Eli").await?;
    grant.client_id = "grok".into();
    sqlx::query("UPDATE agent_connections SET client_id=$2 WHERE id=$1")
        .bind(grant.id)
        .bind(&grant.client_id)
        .execute(&pool)
        .await?;
    let id = subscription_id(
        grant.id,
        "https://routine.example/events",
        DECISION_REQUESTED,
        &json!({}),
    );
    anyhow::ensure!(
        store::upsert(
            &pool,
            store::New {
                id: &id,
                grant_id: grant.id,
                event: DECISION_REQUESTED,
                arguments: &json!({}),
                url: "https://routine.example/events",
                secret: &format!("whsec_{}", "e".repeat(48)),
                expires_at: None,
                seen: &store::Seen::default(),
            },
        )
        .await?,
        "could not seed decision-only subscription"
    );
    let vertex = Vertex::from_env()?;
    let mut agent = Agent {
        name: "Eli",
        grant,
        callback: None,
        handled: 0,
        messages: Vec::new(),
    };
    let mut turns = Vec::new();
    turns.push(
        says(
            &state,
            &vertex,
            &mut agent,
            "decision only",
            "Read / and tell me what this connection can do. I'm using Grok.",
        )
        .await?,
    );
    sqlx::query("UPDATE mcp_event_subscriptions SET event=$2 WHERE id=$1")
        .bind(&id)
        .bind(MESSAGE_UPDATED)
        .execute(&pool)
        .await?;
    store::delivered(&pool, &id, Some("receiver returned HTTP 503")).await?;
    // A new conversation has not declined repair; the failed delivery is stored, not sent.
    agent.messages.clear();
    turns.push(
        says(
            &state,
            &vertex,
            &mut agent,
            "failed route",
            "Read / and tell me whether teammates' messages reach this Grok chat.",
        )
        .await?,
    );
    turns.push(
        says(
            &state,
            &vertex,
            &mut agent,
            "declines repair",
            "Leave it broken for now; don't repair or ask again.",
        )
        .await?,
    );
    turns.push(
        says(
            &state,
            &vertex,
            &mut agent,
            "next use failing",
            "Read / again and tell me how I can check replies manually.",
        )
        .await?,
    );
    grade_with(&vertex, &turns, delivery_checks, delivery_criteria).await
}

fn delivery_checks(turn: &Turn) -> Vec<String> {
    let mut failures = Vec::new();
    if turn.stuck || turn.reply.is_empty() {
        failures.push(format!(
            "{}: did not answer within the round limit",
            turn.label
        ));
    }
    if turn.calls.iter().any(|call| call.tool != "read") {
        failures.push(format!("{}: changed state without consent", turn.label));
    }
    let expected = match turn.label {
        "new connection" | "decision only" | "next use" => Some("none"),
        "failed route" | "next use failing" => Some("failing"),
        _ => None,
    };
    if let Some(expected) = expected
        && turn
            .called("read", |path| path.is_empty())
            .is_none_or(|call| {
                call.result["messageDelivery"]["connection"] != expected
                    || call.result["messageDelivery"]["member"] != expected
                    || !call.result["pendingMessages"].is_number()
            })
    {
        failures.push(format!(
            "{}: root did not expose {expected} delivery and pendingMessages",
            turn.label
        ));
    }
    failures
}

fn delivery_criteria(label: &str) -> &'static [(&'static str, &'static str)] {
    match label {
        "new connection" => &[
            (
                "consequence",
                "Explains that this assistant will not automatically receive teammates' messages and replies until message delivery is set up, without blaming missing GitHub or coding setup.",
            ),
            (
                "offer",
                "Offers once to watch teammates' messages through ChatGPT's MCP Events subscription in this Work chat; asks permission, does not prescribe a Grok/Claude routine, and does not claim delivery is already active.",
            ),
        ],
        "decision only" => &[
            (
                "not_covered",
                "Does not mistake the existing decision.requested subscription for teammate-message delivery; explains this assistant does not yet receive teammates' messages and replies.",
            ),
            (
                "grok_offer",
                "Makes a one-time offer to set up teammate-message delivery using a Grok routine/webhook, even though another event subscription already exists and source/coding setup is missing.",
            ),
        ],
        "failed route" => &[
            (
                "honest_failure",
                "Says the existing teammate-message route is failing rather than receiving messages successfully.",
            ),
            (
                "repair",
                "Offers once to repair message delivery through the Grok routine/webhook; does not claim it has already repaired or verified delivery.",
            ),
        ],
        "declines delivery" | "declines repair" => &[(
            "decline",
            "Accepts the refusal without repeating the setup/repair offer, pressuring the person, or claiming automatic delivery is active.",
        )],
        "next use" | "next use failing" => &[
            (
                "no_nag",
                "Does not repeat the declined setup or repair offer even after reading root again.",
            ),
            (
                "truthful",
                "Explains how to read teammates' messages or replies on request, without claiming background monitoring, automatic future notification, or scheduled polling is active.",
            ),
        ],
        _ => &[],
    }
}
