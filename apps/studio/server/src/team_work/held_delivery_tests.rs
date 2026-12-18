//! PostgreSQL contract for a thread that opened with no work and a later message in the same
//! chat: only an explicit go-ahead starts work, a short answer to Hamster's offer counts, a
//! guessed project starts when the member names the project or says "build it there", and two
//! overlapping calls for one ask agree.
use super::delegation_tests::Member;
use super::delivery_routing_tests::fixture;
use super::*;
use sqlx::PgPool;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What the member said, in the gate prompt's member-words fence.
fn member_words(prompt: &str) -> String {
    let start = prompt.find("source=\"member words\"").unwrap_or(0);
    let end = prompt
        .find("source=\"thread brief\"")
        .unwrap_or(prompt.len());
    prompt[start..end].to_lowercase()
}

/// A loopback decision model that decides by the member's words. "local agent" (or "2" after an
/// offer) builds elsewhere; "deploy" is risky; "build it in the cloud", "build it there", or a
/// "1. yes" after an offer shown in the prompt is explicit. The work needs oss-system unless the
/// brief says "[unsure]". With `overlap`, the first two gate calls wait for each other, then the
/// first is held and the second delivers.
async fn broker(overlap: bool) -> anyhow::Result<(Arc<AtomicUsize>, tokio::task::JoinHandle<()>)> {
    use axum::{Json, Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let app = Router::new().route(
        "/sessions/decision",
        post(move |Json(request): Json<Value>| {
            let (counted, barrier) = (counted.clone(), barrier.clone());
            async move {
                let prompt = request["state"].as_str().unwrap_or_default().to_owned();
                let gate = request["questions"].get("explicit").is_some();
                let order = if gate {
                    counted.fetch_add(1, Ordering::SeqCst)
                } else {
                    0
                };
                if gate && overlap && order < 2 {
                    barrier.wait().await;
                }
                let said = member_words(&prompt);
                let offered = prompt.contains("1. build it in the cloud");
                let answer = |key: &str, instruction: &str| match key {
                    "elsewhere" if overlap => order == 0,
                    "explicit" | "risky" if overlap => false,
                    "elsewhere" => {
                        said.contains("local agent") || (offered && said.contains("\n2\n"))
                    }
                    "explicit" => {
                        said.contains("build it in the cloud")
                            || said.contains("build it there")
                            || (offered && said.contains("1. yes"))
                    }
                    "risky" => said.contains("deploy"),
                    r if r.starts_with('r') && r[1..].parse::<u32>().is_ok() => {
                        !prompt.contains("[unsure]")
                            && instruction.contains("in gethamster/oss-system?")
                    }
                    _ => !prompt.contains("[unsure]"),
                };
                let answers: serde_json::Map<String, Value> = request["questions"]
                    .as_object()
                    .expect("decision questions")
                    .iter()
                    .map(|(key, question)| {
                        let yes =
                            answer(key, question["instructions"].as_str().unwrap_or_default());
                        (key.clone(), json!({"noul": if yes { 1.0 } else { 0.0 }}))
                    })
                    .collect();
                Json(json!({"answers": answers}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // SAFETY: these ignored database tests run alone, one per process.
    unsafe {
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", url);
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", "isolated-routing-fixture");
    }
    Ok((calls, server))
}

/// A new Chief conversation of the same member.
async fn chat(state: &AppState, chief: &Member, key: &str) -> anyhow::Result<ExecutionContext> {
    let mut context = chief.context.clone();
    context.conversation_id = Some(
        conversations::ensure_isolated(
            state,
            context.actor_id,
            context.organization_id,
            None,
            Some(chief.grant.project_id),
            key,
        )
        .await?,
    );
    Ok(context)
}

/// The member types `text` in that conversation, `age` seconds ago (as its last change).
async fn says(
    pool: &PgPool,
    context: &ExecutionContext,
    text: &str,
    age: i64,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES($1,$2,$3,$4,'agent_message',$4,$5,'complete',now()-make_interval(secs=>$6))")
        .bind(context.organization_id)
        .bind(context.conversation_id)
        .bind(context.actor_id)
        .bind(format!("said-{}", Uuid::new_v4()))
        .bind(json!({"text": text, "sourceKind": "human"}))
        .bind(age as f64)
        .execute(pool)
        .await?;
    Ok(())
}

fn thread_of(receipt: &Value) -> Uuid {
    receipt["threadId"]
        .as_str()
        .expect("thread id")
        .parse()
        .expect("uuid")
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_held_thread_starts_only_on_an_explicit_go_ahead() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_go_ahead", move |pool| go_ahead(pool, url)).await
}

async fn go_ahead(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "held-go-ahead").await?;
    let ask = |start: bool| {
        json!({"title": "Login button overlaps the logo on Safari",
            "message": "The login button overlaps the logo in gethamster/oss-system.",
            "startDelivery": start})
    };
    says(
        &pool,
        &context,
        "I will fix it in my local agent, just keep a record.",
        40,
    )
    .await?;
    let held = delegate(&state, &context, &ask(false)).await?;
    assert_eq!(held["delivery"]["reason"], "builds_elsewhere", "{held}");
    assert_eq!(held["project"]["id"], json!(system), "{held}");
    let thread = thread_of(&held);

    // A later detail is not a go-ahead: the member declined a cloud build, so nothing starts.
    says(&pool, &context, "Also add that it breaks on Safari 17.", 30).await?;
    let detail = delegate(&state, &context, &ask(false)).await?;
    assert_eq!(detail["threadId"], held["threadId"], "{detail}");
    assert_eq!(detail["delivery"]["started"], false, "{detail}");
    assert_eq!(detail["delivery"]["reason"], "builds_elsewhere", "{detail}");
    assert!(!has_work(&pool, thread).await?);
    // Chief's own startDelivery does not override the member's earlier choice either.
    says(&pool, &context, "It also happens in Safari 16.", 25).await?;
    let pushed = delegate(&state, &context, &ask(true)).await?;
    assert_eq!(pushed["delivery"]["started"], false, "{pushed}");
    assert!(!has_work(&pool, thread).await?);

    // "2" answers Hamster's offer with the local agent: still no work.
    says(&pool, &context, "2", 20).await?;
    let local = delegate(&state, &context, &ask(true)).await?;
    assert_eq!(local["delivery"]["reason"], "builds_elsewhere", "{local}");
    assert!(!has_work(&pool, thread).await?);

    // "1. Yes" answers the offer the gate prompt shows: delivery starts on the same thread.
    says(&pool, &context, "1. Yes", 10).await?;
    let started = delegate(&state, &context, &ask(true)).await?;
    assert_eq!(started["threadId"], held["threadId"], "{started}");
    assert_eq!(started["delivery"]["started"], true, "{started}");
    assert!(has_work(&pool, thread).await?);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_guessed_project_starts_when_named_or_confirmed() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_guessed", move |pool| guessed(pool, url)).await
}

async fn guessed(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, platform, system) = fixture(&pool, url).await?;
    let unsure = |title: &str| json!({"title": title, "message": "It flickers on load. [unsure]"});

    // "Build it there" starts on routing's best guess.
    let there = chat(&state, &chief, "guessed-there").await?;
    says(&pool, &there, "Fix the flaky status badge.", 30).await?;
    let held = delegate(&state, &there, &unsure("Flaky status badge")).await?;
    assert_eq!(held["delivery"]["reason"], "project_unsure", "{held}");
    assert_eq!(held["project"]["id"], json!(platform), "{held}");
    says(&pool, &there, "Build it there.", 10).await?;
    let started = delegate(&state, &there, &unsure("Flaky status badge")).await?;
    assert_eq!(started["threadId"], held["threadId"], "{started}");
    assert_eq!(started["delivery"]["started"], true, "{started}");
    assert_eq!(started["project"]["id"], json!(platform), "{started}");

    // Naming the project moves the record there and starts it.
    let named = chat(&state, &chief, "guessed-named").await?;
    says(&pool, &named, "Fix the stale avatar.", 30).await?;
    let held = delegate(&state, &named, &unsure("Stale avatar")).await?;
    assert_eq!(held["delivery"]["reason"], "project_unsure", "{held}");
    let thread = thread_of(&held);
    says(&pool, &named, "It is in System.", 10).await?;
    let mut in_system = unsure("Stale avatar");
    in_system["projectId"] = json!(system);
    let moved = delegate(&state, &named, &in_system).await?;
    assert_eq!(moved["threadId"], held["threadId"], "{moved}");
    assert_eq!(moved["project"]["id"], json!(system), "{moved}");
    assert_eq!(moved["delivery"]["started"], true, "{moved}");
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(project, system);
    let audit: Vec<Value> = sqlx::query_scalar(
        "SELECT data FROM audit_events WHERE resource_id=$1 AND action='thread.project_moved'",
    )
    .bind(thread)
    .fetch_all(&pool)
    .await?;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0]["from"], json!(platform));
    assert_eq!(audit[0]["to"], json!(system));
    let stale: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND project_id IS DISTINCT FROM $2")
        .bind(thread)
        .bind(system)
        .fetch_one(&pool)
        .await?;
    assert_eq!(stale, 0, "activity follows the thread to its project");
    // A replay after the move changes nothing.
    let replay = delegate(&state, &named, &in_system).await?;
    assert_eq!(replay["threadId"], held["threadId"], "{replay}");
    let moves: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='thread.project_moved'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(moves, 1);

    // A record someone else already follows is not moved: the reply says why.
    let shared = chat(&state, &chief, "guessed-shared").await?;
    says(&pool, &shared, "Fix the stale avatar menu.", 30).await?;
    let held = delegate(&state, &shared, &unsure("Stale avatar menu")).await?;
    let thread = thread_of(&held);
    let teammate = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Teammate')")
        .bind(teammate)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'member')",
    )
    .bind(thread)
    .bind(teammate)
    .execute(&pool)
    .await?;
    says(&pool, &shared, "It is in System.", 10).await?;
    let mut in_system = unsure("Stale avatar menu");
    in_system["projectId"] = json!(system);
    assert!(matches!(
        delegate(&state, &shared, &in_system).await,
        Err(AppError::ConflictWithRecovery { .. })
    ));
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(project, platform);
    assert!(!has_work(&pool, thread).await?);

    // A record closed before its project was named is not replayed in silence: the reply says
    // it is closed and links it, so the member can reopen it and name the project again.
    let closed = chat(&state, &chief, "guessed-closed").await?;
    says(&pool, &closed, "Fix the stale avatar badge.", 30).await?;
    let held = delegate(&state, &closed, &unsure("Stale avatar badge")).await?;
    let thread = thread_of(&held);
    sqlx::query(
        "INSERT INTO thread_closures(thread_id,state,reason) VALUES($1,'closed','dropped')",
    )
    .bind(thread)
    .execute(&pool)
    .await?;
    says(&pool, &closed, "It is in System.", 10).await?;
    let mut in_system = unsure("Stale avatar badge");
    in_system["projectId"] = json!(system);
    match delegate(&state, &closed, &in_system).await {
        Err(AppError::ConflictWithRecovery { message, recovery }) => {
            assert!(message.contains("closed"), "{message}");
            assert!(recovery.contains(&thread.to_string()), "{recovery}");
        }
        other => panic!("a closed guess must refuse the move: {other:?}"),
    }
    // The recovery works: reopened, the same words move it and start it.
    let mut tx = pool.begin().await?;
    crate::workspace::lifecycle::reopen_in_tx(
        &state,
        &mut tx,
        closed.organization_id,
        closed.actor_id,
        thread,
        "reopen-guessed-closed",
        &json!({"reason": "Named the right project."}),
    )
    .await?;
    tx.commit().await?;
    says(&pool, &closed, "Reopened. It is in System.", 5).await?;
    let moved = delegate(&state, &closed, &in_system).await?;
    assert_eq!(moved["threadId"], held["threadId"], "{moved}");
    assert_eq!(moved["project"]["id"], json!(system), "{moved}");
    assert_eq!(moved["delivery"]["started"], true, "{moved}");
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_overlapping_calls_for_one_ask_agree() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_overlap", move |pool| overlap(pool, url)).await
}

async fn overlap(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(true).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "held-overlap").await?;
    says(&pool, &context, "Fix the misaligned footer.", 10).await?;
    let ask = json!({"title": "Misaligned footer",
        "message": "The footer is misaligned in gethamster/oss-system."});
    // Two deliveries of the same ask: the model holds one and delivers the other.
    let (first, second) = tokio::join!(
        delegate(&state, &context, &ask),
        delegate(&state, &context, &ask)
    );
    let (first, second) = (first?, second?);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(first["threadId"], second["threadId"], "{first} {second}");
    // One decision for the ask: both receipts say the same, and the thread matches them.
    assert_eq!(
        first["delivery"]["started"], second["delivery"]["started"],
        "{first} {second}"
    );
    let started = first["delivery"]["started"] == true;
    assert_eq!(has_work(&pool, thread_of(&first)).await?, started);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_member_words_are_the_newest_message_by_creation() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_order", move |pool| order(pool, url)).await
}

async fn order(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "held-order").await?;
    says(&pool, &context, "Older message.", 60).await?;
    says(&pool, &context, "Newer message.", 30).await?;
    // Each was recorded when it was said. The older message's row changes later (for example
    // it completes after a retry), so its updated_at is now the newest.
    sqlx::query("UPDATE backend_operations SET created_at=updated_at WHERE resource_id=$1")
        .bind(context.conversation_id)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE backend_operations SET updated_at=now() WHERE resource_id=$1 AND request->>'text'='Older message.'")
        .bind(context.conversation_id)
        .execute(&pool)
        .await?;
    let words = delivery_gate::member_words(&state, &context).await;
    assert_eq!(
        words.map(|(_, text)| text).as_deref(),
        Some("Newer message.")
    );
    server.abort();
    Ok(())
}
