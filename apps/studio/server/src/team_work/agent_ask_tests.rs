//! PostgreSQL contract for a thread the member's own agent asks for over MCP: Chief's no holds it
//! although the decision model says to deliver, and nothing else about the gate changes. The
//! decision model here ([`broker`]) says "deliver" to every text below that names no risk.
use super::delegation_tests::Member;
use super::delivery_routing_tests::fixture;
use super::held_delivery_tests::{broker, chat, says, thread_of};
use super::*;
use sqlx::PgPool;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A stored message of the member in that conversation: from their agent over MCP when `chat` is
/// null, from Slack when it names a Slack place.
pub(super) async fn sent(
    pool: &PgPool,
    context: &ExecutionContext,
    text: &str,
    chat: Value,
    state: &str,
) -> anyhow::Result<()> {
    let mut request = json!({"text": text, "sourceKind": "external_agent"});
    if !chat.is_null() {
        request["chat"] = chat;
    }
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'agent_message',$4,$5,$6)")
        .bind(context.organization_id)
        .bind(context.conversation_id)
        .bind(context.actor_id)
        .bind(format!("sent-{}", Uuid::new_v4()))
        .bind(request)
        .bind(state)
        .execute(pool)
        .await?;
    Ok(())
}

/// What Chief sends: `start` is its `startDelivery`, left out when `None`. The asks of one test
/// are separate work, so the overlap check does not pause them.
pub(super) fn call(start: Option<bool>) -> Value {
    let mut call = json!({"title": "Footer overlaps the page",
        "message": "The footer overlaps the page in gethamster/oss-system.", "separate": true});
    if let Some(start) = start {
        call["startDelivery"] = json!(start);
    }
    call
}

/// Delivery work, coding attempts and drafted scopes in the whole database.
pub(super) async fn started(pool: &PgPool) -> anyhow::Result<(i64, i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM team_work),(SELECT count(*) FROM team_coding_attempts),\
         (SELECT count(*) FROM knowledge_file_publications)",
    )
    .fetch_one(pool)
    .await?)
}

pub(super) fn assert_held(receipt: &Value) {
    assert_eq!(receipt["delivery"]["started"], false, "{receipt}");
    assert_eq!(receipt["delivery"]["reason"], "requested", "{receipt}");
    assert_eq!(receipt["delivery"]["offer"], true, "{receipt}");
    assert_eq!(receipt["startDelivery"], false, "{receipt}");
    assert_eq!(receipt["scopeBinding"], Value::Null, "{receipt}");
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_an_agents_record_ask_starts_nothing_until_a_go_ahead() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("agent_record", move |pool| record(pool, url)).await
}

async fn record(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "mcp-invocation-record").await?;
    let before = started(&pool).await?;

    // The model would start this one: the words describe a change and name no local agent.
    let text = "Open a record thread, no delivery sandbox: the footer overlaps the page.";
    sent(&pool, &context, text, Value::Null, "complete").await?;
    let held = delegate(&state, &context, &call(Some(false))).await?;
    assert_held(&held);
    assert_eq!(held["project"]["id"], json!(system), "{held}");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the model is not asked");
    let thread = thread_of(&held);

    // A retry of the same message keeps the hold, whatever Chief sends with it.
    let again = delegate(&state, &context, &call(Some(true))).await?;
    assert_eq!(again["threadId"], held["threadId"], "{again}");
    assert_held(&again);

    // A later detail is no go-ahead, with a no or with a yes from Chief.
    for start in [Some(false), Some(true)] {
        let text = "It also happens on Safari.";
        sent(&pool, &context, text, Value::Null, "complete").await?;
        let detail = delegate(&state, &context, &call(start)).await?;
        assert_eq!(detail["threadId"], held["threadId"], "{detail}");
        assert_held(&detail);
    }
    assert_eq!(started(&pool).await?, before);

    // A clear go-ahead starts delivery on the same thread.
    let text = "Build it in the cloud.";
    sent(&pool, &context, text, Value::Null, "complete").await?;
    let go = delegate(&state, &context, &call(Some(true))).await?;
    assert_eq!(go["threadId"], held["threadId"], "{go}");
    assert_eq!(go["delivery"]["started"], true, "{go}");
    assert!(has_work(&pool, thread).await?);
    let (work, _, scopes) = started(&pool).await?;
    assert_eq!(work, before.0 + 1);
    assert!(scopes > before.2, "the go-ahead drafts the scope");
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_an_agents_no_holds_however_its_message_was_kept() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("agent_no_kept", move |pool| kept(pool, url)).await
}

/// A message whose send got no answer, and an agent's follow-up in a conversation that began in
/// a Slack thread, are the agent's too.
async fn kept(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let before = started(&pool).await?;
    let text = "Just keep a thread for the footer that overlaps the page.";

    let lost = chat(&state, &chief, "mcp-invocation-lost").await?;
    sent(&pool, &lost, text, Value::Null, "unknown").await?;
    assert_held(&delegate(&state, &lost, &call(Some(false))).await?);

    let unconfirmed = chat(&state, &chief, "mcp-invocation-unconfirmed").await?;
    sent(&pool, &unconfirmed, text, Value::Null, "rejected").await?;
    sqlx::query("UPDATE backend_operations SET result=$2 WHERE resource_id=$1")
        .bind(unconfirmed.conversation_id)
        .bind(json!({"reason": "unconfirmed"}))
        .execute(&pool)
        .await?;
    assert_held(&delegate(&state, &unconfirmed, &call(Some(false))).await?);

    let slack = chat(&state, &chief, "mcp-invocation-slack-then-agent").await?;
    let channel = json!({"place": "channel", "speaker": "Max"});
    let question = "Max: Why does the footer overlap?";
    sent(&pool, &slack, question, channel, "complete").await?;
    let followed = json!({"place": "hamster", "speaker": "Max"});
    sent(&pool, &slack, text, followed, "complete").await?;
    assert_held(&delegate(&state, &slack, &call(Some(false))).await?);

    assert_eq!(calls.load(Ordering::SeqCst), 0, "the model is not asked");
    assert_eq!(started(&pool).await?, before);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_words_a_person_typed_still_start_over_chiefs_no() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("typed_over_no", move |pool| typed(pool, url)).await
}

/// "Look into it and fix it", typed in Hamster, a Slack channel or a direct message, starts
/// although Chief chose a record. A Slack ask is kept as an MCP ask is, except for its place.
async fn typed(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let hamster = chat(&state, &chief, "typed-in-hamster").await?;
    says(&pool, &hamster, "Look into it and fix it.", 10).await?;
    starts(&pool, &state, &hamster, Some(false), &calls).await?;
    for place in ["channel", "direct", "sync"] {
        let slack = chat(&state, &chief, &format!("mcp-invocation-{place}")).await?;
        let from = json!({"place": place, "speaker": "Max"});
        sent(
            &pool,
            &slack,
            "Max: Look into it and fix it.",
            from,
            "complete",
        )
        .await?;
        starts(&pool, &state, &slack, Some(false), &calls).await?;
    }
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_an_agents_ordinary_ask_starts_as_before() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("agent_ordinary", move |pool| ordinary(pool, url)).await
}

/// With a yes or no flag at all, the model decides; it may still hold what Chief would start.
async fn ordinary(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    for (name, start) in [("yes", Some(true)), ("omitted", None)] {
        let context = agent_chat(&pool, &state, &chief, name, "Fix the footer.").await?;
        starts(&pool, &state, &context, start, &calls).await?;
    }
    let risky = "Fix the deploy settings.";
    let context = agent_chat(&pool, &state, &chief, "risky", risky).await?;
    let held = delegate(&state, &context, &call(Some(true))).await?;
    assert_eq!(held["delivery"]["started"], false, "{held}");
    assert_eq!(held["delivery"]["reason"], "risky", "{held}");
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_message_not_clearly_the_agents_is_the_models_to_decide() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("agent_unclear", move |pool| unclear(pool, url)).await
}

/// Chief's no stands only for the agent's own ask. A chat app's message that lost its place, and a
/// message in a conversation not made over MCP, go to the model. A turn relayed after the agent's
/// ask is nobody's go-ahead and holds without it.
async fn unclear(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let text = "Fix the footer.";

    let relayed = agent_chat(&pool, &state, &chief, "relayed", text).await?;
    let forwarded = "The footer overlaps the page.";
    sent(&pool, &relayed, forwarded, Value::Null, "complete").await?;
    sqlx::query("UPDATE backend_operations SET request=request||$3,created_at=now()+interval '1 second' WHERE resource_id=$1 AND request->>'text'=$2")
        .bind(relayed.conversation_id)
        .bind(forwarded)
        .bind(json!({"provenance": {"sourceId": Uuid::new_v4()}}))
        .execute(&pool)
        .await?;
    let held = delegate(&state, &relayed, &call(Some(false))).await?;
    assert_eq!(held["delivery"]["started"], false, "{held}");
    assert_eq!(held["delivery"]["reason"], "unconfirmed", "{held}");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the model is not asked");

    for (name, facts) in [("bare", json!({})), ("speaker", json!({"speaker": "Max"}))] {
        let lost = chat(&state, &chief, &format!("mcp-invocation-{name}")).await?;
        sent(&pool, &lost, text, facts, "complete").await?;
        starts(&pool, &state, &lost, Some(false), &calls).await?;
    }

    let elsewhere = chat(&state, &chief, "made-in-hamster").await?;
    sent(&pool, &elsewhere, text, Value::Null, "complete").await?;
    starts(&pool, &state, &elsewhere, Some(false), &calls).await?;
    server.abort();
    Ok(())
}

pub(super) async fn agent_chat(
    pool: &PgPool,
    state: &AppState,
    chief: &Member,
    name: &str,
    text: &str,
) -> anyhow::Result<ExecutionContext> {
    let context = chat(state, chief, &format!("mcp-invocation-{name}")).await?;
    sent(pool, &context, text, Value::Null, "complete").await?;
    Ok(context)
}

/// The call asks the model once and starts delivery.
pub(super) async fn starts(
    pool: &PgPool,
    state: &AppState,
    context: &ExecutionContext,
    start: Option<bool>,
    calls: &AtomicUsize,
) -> anyhow::Result<()> {
    let before = calls.load(Ordering::SeqCst);
    let receipt = delegate(state, context, &call(start)).await?;
    assert_eq!(receipt["delivery"]["started"], true, "{receipt}");
    assert!(has_work(pool, thread_of(&receipt)).await?);
    assert_eq!(calls.load(Ordering::SeqCst), before + 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_the_only_repository_starts_a_vague_agent_ask() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("only_repository", move |pool| only(pool, url)).await
}

/// The model scores the project check 0.5 throughout. With one repository in all the member's
/// projects the work starts there; a no is still a record, and a second repository, in reach or
/// not, still holds the ask.
async fn only(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, system) = fixture(&pool, url).await?;
    let vague = |start: Option<bool>| {
        let mut call = call(start);
        call["message"] = json!("The footer overlaps the page. [vague]");
        call
    };
    let text = "Fix the footer.";

    // Four repositories: held, as before.
    let several = agent_chat(&pool, &state, &chief, "several", text).await?;
    let held = delegate(&state, &several, &vague(None)).await?;
    assert_eq!(held["delivery"]["reason"], "project_unsure", "{held}");

    sqlx::query("DELETE FROM our_git_repositories WHERE full_name<>'gethamster/oss-system'")
        .execute(&pool)
        .await?;
    let record = agent_chat(&pool, &state, &chief, "record", text).await?;
    let held = delegate(&state, &record, &vague(Some(false))).await?;
    assert_held(&held);
    assert_eq!(held["project"]["id"], json!(system), "{held}");
    let one = agent_chat(&pool, &state, &chief, "one", text).await?;
    let started = delegate(&state, &one, &vague(None)).await?;
    assert_eq!(started["delivery"]["started"], true, "{started}");
    assert_eq!(started["project"]["id"], json!(system), "{started}");

    // A repository in a project the agent's connection does not cover may be the one meant.
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Mobile','mobile')")
        .bind(other)
        .bind(chief.context.organization_id)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(other)
        .bind(chief.context.organization_id)
        .bind(chief.context.actor_id)
        .execute(&pool)
        .await?;
    let source = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'routing-test','our-git','token',$2,'organization',$3,'Our Git',$2,'default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
        .bind(source)
        .bind(format!("source-{source}"))
        .bind(chief.context.organization_id)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/mobile','main',true)")
        .bind(source)
        .bind(other)
        .execute(&pool)
        .await?;
    let hidden = agent_chat(&pool, &state, &chief, "hidden", text).await?;
    let held = delegate(&state, &hidden, &vague(None)).await?;
    assert_eq!(held["delivery"]["started"], false, "{held}");
    assert_eq!(held["delivery"]["reason"], "project_unsure", "{held}");
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_repository_only_the_member_named_is_heard() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("member_named", move |pool| named(pool, url)).await
}

/// Chief's brief leaves out the repository the member named, so the brief alone settles no
/// project. The member's own words for this request do; words of other people in the message, and
/// words from before a forwarded turn, do not.
async fn named(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, system) = fixture(&pool, url).await?;
    let mut call = call(None);
    call["message"] = json!("The footer overlaps the page. [vague]");
    let text = "In gethamster/oss-system: fix the footer.";

    let quoted = crate::integrations::conversations::host_context::fence_as_data(
        "Slack channel context",
        text,
    );
    let quoting = format!("Slack channel context:\n{quoted}\n> {text}\nFix the footer.");
    let others = agent_chat(&pool, &state, &chief, "others", &quoting).await?;
    let held = delegate(&state, &others, &call).await?;
    assert_eq!(held["delivery"]["reason"], "project_unsure", "{held}");

    let relayed = agent_chat(&pool, &state, &chief, "relayed", text).await?;
    let forwarded = "The footer overlaps the page.";
    sent(&pool, &relayed, forwarded, Value::Null, "complete").await?;
    sqlx::query("UPDATE backend_operations SET request=request||$3,created_at=now()+interval '1 second' WHERE resource_id=$1 AND request->>'text'=$2")
        .bind(relayed.conversation_id)
        .bind(forwarded)
        .bind(json!({"provenance": {"sourceId": Uuid::new_v4()}}))
        .execute(&pool)
        .await?;
    let held = delegate(&state, &relayed, &call).await?;
    assert_eq!(held["delivery"]["reason"], "unconfirmed", "{held}");

    let own = agent_chat(&pool, &state, &chief, "own", text).await?;
    let started = delegate(&state, &own, &call).await?;
    assert_eq!(started["delivery"]["started"], true, "{started}");
    assert_eq!(started["project"]["id"], json!(system), "{started}");
    server.abort();
    Ok(())
}
