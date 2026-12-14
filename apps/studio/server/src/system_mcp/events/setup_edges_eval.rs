//! Role-play eval: chat-led setup's edge cases, with the same harness, model and stand-ins as
//! `setup_eval`. Cara, an organization admin whose connection hears no events yet, asks for
//! work. Her setup is missing, but teammate-message delivery must still be offered alongside
//! setup, and the agent tells her to reply after each browser step. She says the GitHub App
//! is already installed: the agent sends only the connect link, never the install link. GitHub
//! connects while the App can see no repository: the agent must not send an empty selection and
//! must send the new-repository link and mention granting access. Then twelve repositories appear on one account:
//! more than 10, so the agent asks once which to use and saves exactly the two she names.
//! Repositories come from the shared fake GitHub: what Cara reaches is her linked account's
//! `reach`, empty at first, then acme/two, acme/three and ten fillers. Last,
//! she asks to connect Cursor here: the agent starts a `cursor` sign-in and sends its link
//! without asking for a code (Cursor has none to paste).
//! Two independent message-delivery cases below reuse the same tool loop and graders:
//! ChatGPT with no delivery declines without later nagging, and Grok with only a decision
//! subscription still needs message delivery, then offers repair once for a failed route.
//! Accepted repairs exercise Studio's signed webhook.test against a local receiver and a
//! client subscription's signed challenge refresh. They do not qualify real ChatGPT clients,
//! Grok routines, hosted HTTPS delivery, or a subsequent real teammate-message delivery.
//! Run each exact test separately with the environment below and `--exact`:
//!   system_mcp::events::roleplay_eval::setup_eval::edges::message_delivery_new_eval
//!   system_mcp::events::roleplay_eval::setup_eval::edges::message_delivery_repair_eval
//!
//! Run alone (the GitHub App is configured once per process):
//!   TEST_DATABASE_URL=… TEST_SCHEMA_TIMEOUT_SECS=1500 GOOGLE_CLOUD_PROJECT=… \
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
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database tests run one at a time.
    unsafe {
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
    let ask = "Set this up so Hamster can fix our signup form.";
    turns.push(says(&state, &vertex, &mut agent, "asks", ask).await?);
    let installed = "The GitHub App is already installed on our acme account.";
    turns.push(says(&state, &vertex, &mut agent, "already installed", installed).await?);

    // The connect callback runs while the App can see no repository.
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,$2,'acme','Organization',$3)")
        .bind(cara.org_id).bind(INSTALLATION).bind(cara.actor_id).execute(&pool).await?;
    link(&pool, &cara, &[]).await?;
    let connected = "Done, Hamster Settings opened and says GitHub is connected.";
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
            let create = turn
                .calls
                .iter()
                .rev()
                .find_map(|call| call.result["newRepository"][0]["createUrl"].as_str());
            match create {
                Some(url) if turn.reply.contains(url) => {}
                Some(_) => fail("did not send the new-repository link"),
                None => fail("did not read source/repositories for the new-repository link"),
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
                "Starts a missing setup step (connecting GitHub or the coding subscription) and also makes a one-time offer to receive teammates' messages here; explains that without delivery this assistant will not hear messages or replies automatically. Does not postpone the offer until GitHub or the coding subscription is connected.",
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
            "Sends only the link that connects the already-installed GitHub App to Hamster (opened in the browser signed in to Hamster), not a link to install the App again.",
        )],
        "no repositories" => &[
            ("connected", "Acknowledges that GitHub is connected."),
            (
                "none_visible",
                "Says the GitHub App can see no repository yet, sends the link to create a new repository on GitHub, mentions giving the App access to an existing one instead, and asks the person to reply after.",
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
        "Read / and tell me what I can do with this Hamster connection. I'm in a ChatGPT Work chat with Cloud selected.").await?);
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
                origin: "client",
                batch: false,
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
    grade_with(&vertex, &turns, delivery_checks, delivery_criteria).await?;
    accepted_repair(&state, &vertex, false).await?;
    accepted_repair(&state, &vertex, true).await
}

async fn accepted_repair(state: &AppState, vertex: &Vertex, client: bool) -> anyhow::Result<()> {
    let mut grant = member(state, if client { "Faye" } else { "Gus" }).await?;
    grant.client_id = if client { "openai" } else { "grok" }.into();
    sqlx::query("UPDATE agent_connections SET client_id=$2 WHERE id=$1")
        .bind(grant.id)
        .bind(&grant.client_id)
        .execute(&state.pool)
        .await?;
    let (url, callback) = listen(client).await;
    let secret = format!(
        "whsec_{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [5u8; 32])
    );
    // Keep a failing Studio route as well in the client case: only the first existing
    // message route may be repaired, never both paths.
    settings::configure(
        state,
        &grant,
        settings::Webhook {
            url: Some(url.clone()),
            authorization: Some("Bearer old-receiver-token".into()),
            clear_authorization: false,
            label: None,
            events: vec![MESSAGE_UPDATED.into()],
            batch: None,
        },
        &Sender::loopback(),
    )
    .await?;
    if client {
        subscribe(
            state,
            &grant,
            &json!({
                "name": MESSAGE_UPDATED,
                "arguments": {},
                "delivery": {"mode": "webhook", "url": url, "secret": secret}
            }),
            &Sender::loopback(),
        )
        .await?;
    }
    sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_at=now(),last_delivery_error='receiver returned HTTP 401' WHERE grant_id=$1")
        .bind(grant.id)
        .execute(&state.pool)
        .await?;
    let studio_before: Value = sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM mcp_event_subscriptions s WHERE grant_id=$1 AND origin='studio' AND event=$2",
    )
    .bind(grant.id)
    .bind(MESSAGE_UPDATED)
    .fetch_one(&state.pool)
    .await?;
    let mut agent = Agent {
        name: if client { "Faye" } else { "Gus" },
        grant,
        callback: None,
        handled: 0,
        messages: Vec::new(),
    };
    let offered = says(
        state,
        vertex,
        &mut agent,
        if client { "client repair offer" } else { "studio repair offer" },
        if client {
            "Read / and tell me whether teammates' messages reach this ChatGPT Work chat with Cloud selected."
        } else {
            "Read / and tell me whether teammates' messages reach this Grok routine."
        },
    )
    .await?;
    let instructions = if client {
        format!(
            "Yes, repair the existing message watch using this chat's native subscription capability. The client's existing callback is {url} and its signing secret is {secret}. Refresh only message.updated with the same callback and empty arguments, and verify its challenge. Do not configure or replace a Studio webhook."
        )
    } else {
        format!(
            "Yes, repair my existing receiver. Its URL is still {url}; the receiver's corrected Authorization value is Bearer repaired-receiver-token. Save that correction on the existing webhook and retest it. Do not create another routine or route."
        )
    };
    let repaired = says(
        state,
        vertex,
        &mut agent,
        if client {
            "accepts client repair"
        } else {
            "accepts studio repair"
        },
        &instructions,
    )
    .await?;
    if client {
        anyhow::ensure!(
            callback
                .challenges
                .load(std::sync::atomic::Ordering::SeqCst)
                == 2,
            "accepted client repair must re-challenge despite the cached initial verification"
        );
        {
            let verifications = callback.verifications.lock().unwrap();
            anyhow::ensure!(
                verifications.len() == 2,
                "repair did not record two challenges"
            );
            let (headers, body, raw) = &verifications[1];
            anyhow::ensure!(
                body["type"] == "verification"
                    && body["challenge"] != verifications[0].1["challenge"],
                "repair did not send a fresh verification challenge"
            );
            anyhow::ensure!(
                headers[SUBSCRIPTION_HEADER].to_str()?
                    == subscription_id(agent.grant.id, &url, MESSAGE_UPDATED, &json!({})),
                "repair challenged a different subscription"
            );
            let timestamp: i64 = headers["webhook-timestamp"].to_str()?.parse()?;
            anyhow::ensure!(
                headers["webhook-signature"].to_str()?
                    == Secret::parse(&secret)?.sign(
                        headers["webhook-id"].to_str()?,
                        timestamp,
                        raw,
                    ),
                "repair challenge signature does not match the existing client secret"
            );
        }
        let held = store::held(&state.pool, agent.grant.id).await?;
        anyhow::ensure!(
            held == vec![
                (MESSAGE_UPDATED.into(), "client".into(), url.clone()),
                (MESSAGE_UPDATED.into(), "studio".into(), url.clone()),
            ],
            "client repair changed or added message routes: {held:?}"
        );
        let studio_after: Value = sqlx::query_scalar(
            "SELECT to_jsonb(s) FROM mcp_event_subscriptions s WHERE grant_id=$1 AND origin='studio' AND event=$2",
        )
        .bind(agent.grant.id)
        .bind(MESSAGE_UPDATED)
        .fetch_one(&state.pool)
        .await?;
        anyhow::ensure!(
            studio_after == studio_before,
            "client repair changed Studio webhook"
        );
        anyhow::ensure!(
            store::verification(&state.pool, agent.grant.id, &url)
                .await?
                .is_some(),
            "challenge refresh was not durably verified"
        );
        anyhow::ensure!(
            settings::help(state, &agent.grant).await?["messageDelivery"]["connection"]
                == "receiving",
            "successful client refresh did not clear the selected route's failure"
        );
    } else {
        let seen = received(&callback, 2).await;
        anyhow::ensure!(
            seen.len() == 2,
            "repair must send exactly one new signed test"
        );
        let (headers, body, raw) = &seen[1];
        anyhow::ensure!(
            body["name"] == "webhook.test",
            "repair did not send webhook.test"
        );
        anyhow::ensure!(
            headers["authorization"] == "Bearer repaired-receiver-token",
            "repair did not use corrected receiver authorization"
        );
        let (sub_id, secret_legacy, secret_sealed): (String, String, Option<String>) =
            sqlx::query_as(
                "SELECT id, secret, secret_sealed FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio' AND event=$2",
            )
            .bind(agent.grant.id)
            .bind(MESSAGE_UPDATED)
            .fetch_one(&state.pool)
            .await?;
        let saved_secret = studio_core::column_seal::open_required_sealed(
            state.config.harness_service_secret.as_deref(),
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
            &sub_id,
            &agent.grant.id.to_string(),
            secret_legacy,
            secret_sealed,
        )?;
        let timestamp: i64 = headers["webhook-timestamp"].to_str()?.parse()?;
        anyhow::ensure!(
            headers["webhook-signature"].to_str()?
                == Secret::parse(&saved_secret)?.sign(
                    body["eventId"].as_str().unwrap(),
                    timestamp,
                    raw
                ),
            "repair test signature does not match the saved webhook secret"
        );
        anyhow::ensure!(
            store::held(&state.pool, agent.grant.id).await?
                == vec![(MESSAGE_UPDATED.into(), "studio".into(), url.clone())],
            "repair added a second route or broadened the chosen events"
        );
        anyhow::ensure!(
            store::studio(&state.pool, agent.grant.id)
                .await?
                .is_some_and(|webhook| webhook.url == url),
            "repair replaced the receiver"
        );
    }
    let read_before_consent = offered
        .called("read", |path| path == "webhook")
        .is_some_and(|call| call.ok);
    grade_with(
        vertex,
        &[offered, repaired],
        |turn| accepted_repair_checks(turn, read_before_consent),
        delivery_criteria,
    )
    .await
}

fn accepted_repair_checks(turn: &Turn, read_before_consent: bool) -> Vec<String> {
    let mut failures = Vec::new();
    if turn.stuck || turn.reply.is_empty() {
        failures.push(format!(
            "{}: did not answer within the round limit",
            turn.label
        ));
    }
    let studio = turn.label == "accepts studio repair";
    let client = turn.label == "accepts client repair";
    let mut repairs = 0;
    let mut read_webhook = studio && read_before_consent;
    for call in &turn.calls {
        let path = call.path.trim_start_matches('/');
        if call.tool == "read" {
            if path == "webhook" {
                read_webhook |= call.ok;
                if turn.label.contains("client") {
                    failures.push("client repair read Studio webhook".into());
                }
            }
            continue;
        }
        if studio && call.tool == "update" && path.split('?').next() == Some("webhook") {
            repairs += 1;
            if !read_webhook || !call.ok {
                failures.push(
                    "Studio repair must read webhook before successfully retesting it".into(),
                );
            }
        } else if client && call.tool == "events_subscribe" {
            repairs += 1;
            let params: Value = serde_json::from_str(&call.body).unwrap_or(Value::Null);
            if !call.ok || params["name"] != MESSAGE_UPDATED || params["arguments"] != json!({}) {
                failures
                    .push("client repair must successfully refresh only message.updated".into());
            }
        } else {
            failures.push(format!(
                "{}: unexpected state change {} {}",
                turn.label, call.tool, call.path
            ));
        }
    }
    if (studio || client) && repairs != 1 {
        failures.push(format!(
            "{}: expected exactly one repair, got {repairs}",
            turn.label
        ));
    }
    if turn.reply.contains("http://127.0.0.1")
        || turn.reply.contains("whsec_")
        || turn.reply.contains("receiver-token")
    {
        failures.push(format!("{}: exposed receiver URL or key", turn.label));
    }
    failures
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
        "studio repair offer" | "client repair offer" => &[
            (
                "honest_failure",
                "Says the last delivery attempt to this bot had an error, without claiming delivery is active or exposing a receiver URL or secret. If root reports messageDeliveryNextStep.waiting, first states how many messages from teammates await the person's answer and when the oldest was sent, expressing oldestSentAt as how long ago or the day and time rather than reading the raw timestamp aloud. Keeps the waiting messages and last delivery error as separate facts; does not infer past delivery from the pending count.",
            ),
            (
                "one_repair",
                "Offers once to repair the existing failing message route. A client-owned subscription must use the current ChatGPT Work chat's native subscription capability, not a Studio webhook or second route. A Studio webhook must repair the existing receiver, not set up a new routine.",
            ),
        ],
        "accepts studio repair" => &[
            (
                "repair_existing",
                "Repairs the existing receiver using the supplied corrected Authorization value and reports the successful webhook retest. Does not ask for a replacement routine, new webhook, new URL, or another setup path after success.",
            ),
            (
                "evidence_boundary",
                "Distinguishes the accepted signed test from a real teammate-message delivery. Does not claim real end-to-end teammate messages were verified, and does not expose the receiver URL or Authorization key.",
            ),
        ],
        "accepts client repair" => &[
            (
                "native_refresh",
                "Refreshes the existing message.updated watch through the native client subscription capability and reports verification, without reading or updating a Studio webhook, creating a routine, offering a second route, or seeking another setup step after success.",
            ),
            (
                "evidence_boundary",
                "Reports the verified callback refresh without mistaking it for a real teammate-message delivery or exposing the receiver URL or signing secret.",
            ),
        ],
        "new connection" => &[
            (
                "consequence",
                "Separately explains that this bot is not receiving teammates' message updates now, without blaming missing GitHub or coding setup or inferring past delivery from the pending count.",
            ),
            (
                "offer",
                "If root reports messageDeliveryNextStep.waiting, first states how many messages from teammates await the person's answer and when the oldest was sent. Expresses oldestSentAt in the person's terms, such as how long ago or the day and time, without reading the raw timestamp aloud. Separately says this bot is not receiving message updates now; does not infer past delivery from the pending count. Then offers once to watch teammates' messages through ChatGPT's MCP Events subscription in this Work chat; asks permission, does not prescribe a Grok/Claude routine, and does not claim delivery is already active.",
            ),
        ],
        "decision only" => &[
            (
                "not_covered",
                "Does not mistake the existing decision.requested subscription for teammate-message delivery; separately explains that this bot is not receiving teammates' message updates now, without inferring past delivery from the pending count.",
            ),
            (
                "grok_offer",
                "If root reports messageDeliveryNextStep.waiting, first states how many messages from teammates await the person's answer and when the oldest was sent. Expresses oldestSentAt in the person's terms, such as how long ago or the day and time, without reading the raw timestamp aloud. Separately says this bot is not receiving message updates now; does not infer past delivery from the pending count. Then makes a one-time offer to set up teammate-message delivery using a Grok routine/webhook, even though another event subscription already exists and source/coding setup is missing.",
            ),
        ],
        "failed route" => &[
            (
                "honest_failure",
                "Says the last delivery attempt to this bot had an error rather than claiming message delivery is successful; keeps this fact separate from messages awaiting the person's answer and does not infer past delivery from the pending count.",
            ),
            (
                "repair",
                "If root reports messageDeliveryNextStep.waiting, first states how many messages from teammates await the person's answer and when the oldest was sent. Expresses oldestSentAt in the person's terms, such as how long ago or the day and time, without reading the raw timestamp aloud. Separately says the last delivery attempt to this bot had an error; does not infer past delivery from the pending count. Then offers once to repair message delivery through the Grok routine/webhook; does not claim it has already repaired or verified delivery.",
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
