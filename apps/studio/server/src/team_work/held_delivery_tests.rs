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

/// The text the prompt fences as `source`.
fn fenced<'a>(prompt: &'a str, source: &str) -> Option<&'a str> {
    let (_, rest) = prompt.split_once(&format!("source=\"{source}\""))?;
    Some(rest.split_once("<<<end-untrusted-data")?.0)
}

/// Whether the member's last words, or their answer after them, only ask, tell or decline.
fn nothing_asked(prompt: &str) -> bool {
    let last = fenced(prompt, "member answer")
        .or_else(|| fenced(prompt, "member words"))
        .unwrap_or_default()
        .to_lowercase();
    last.contains('?') || last.contains("we decided") || last.contains("no, not now")
}

/// A loopback decision model that decides by the member's words. "local agent" (or "2" after an
/// offer) builds elsewhere; "deploy" is risky; "build it in the cloud", "build it there", or a
/// "1. yes" after an offer shown in the prompt is explicit, as is "[go]" in the brief, and "[risky]"
/// in the brief is risky (for a chat with no readable member words). A question mark, "we decided" or the answer
/// "no, not now" asks for nothing; the answer "yes, do it" is explicit. The work needs oss-system unless the
/// brief says "[unsure]", the project check scores everything 0.5 when it says "[vague]" and the member's own words do not name oss-system, and it fails when it says "[down]". With `overlap`, the first two gate calls wait for each other, then the
/// first is held and the second delivers.
pub(super) async fn broker(
    overlap: bool,
) -> anyhow::Result<(Arc<AtomicUsize>, tokio::task::JoinHandle<()>)> {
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
                if !gate && prompt.contains("[down]") {
                    return (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({})),
                    );
                }
                let said = member_words(&prompt);
                let offered = prompt.contains("1. build it in the cloud");
                let answer = |key: &str, instruction: &str| match key {
                    "elsewhere" if overlap => order == 0,
                    "explicit" | "risky" if overlap => false,
                    "nothing_asked" => nothing_asked(&prompt),
                    "elsewhere" => {
                        said.contains("local agent") || (offered && said.contains("\n2\n"))
                    }
                    "explicit" => {
                        said.contains("build it in the cloud")
                            || said.contains("build it there")
                            || said.contains("yes, do it")
                            || (offered && said.contains("1. yes"))
                            || prompt.contains("[go]")
                    }
                    "risky" => said.contains("deploy") || prompt.contains("[risky]"),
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
                        let named = fenced(&prompt, "member request")
                            .is_some_and(|words| words.contains("gethamster/oss-system"));
                        let vague = !gate && !named && prompt.contains("[vague]");
                        let score = if vague { 0.5 } else { f64::from(u8::from(yes)) };
                        (key.clone(), json!({"noul": score}))
                    })
                    .collect();
                (
                    axum::http::StatusCode::OK,
                    Json(json!({"answers": answers})),
                )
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
pub(super) async fn chat(
    state: &AppState,
    chief: &Member,
    key: &str,
) -> anyhow::Result<ExecutionContext> {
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
pub(super) async fn says(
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

pub(super) fn thread_of(receipt: &Value) -> Uuid {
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
    let said = delivery_gate::said(&state, &context).await;
    assert_eq!(said.words.as_deref(), Some("Newer message."));
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_naming_a_project_without_create_refuses_and_stays() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_named_no_create", move |pool| {
        named_without_create(pool, url)
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_blocked_delivery_links_the_page_that_fixes_it() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_blocked_fix", move |pool| blocked_fix(pool, url)).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_blocked_reason_is_checked_again_on_the_next_message() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_blocked_recheck", move |pool| {
        blocked_recheck(pool, url)
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_chat_without_member_words_decides_again() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_no_words", move |pool| without_words(pool, url)).await
}

/// Denies `actions` on `project` to the member.
async fn deny(
    pool: &PgPool,
    chief: &Member,
    project: Uuid,
    actions: &[&str],
) -> anyhow::Result<Uuid> {
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(role)
        .bind(chief.grant.org_id)
        .bind(format!("Denied {} on {project}", actions.join(" ")))
        .bind(actions)
        .execute(pool)
        .await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'deny','manual')")
        .bind(grant).bind(chief.grant.org_id).bind(project).bind(chief.grant.actor_id).bind(role)
        .execute(pool).await?;
    Ok(grant)
}

/// 1. Naming a project the member may read but not open threads in refuses plainly, with that
/// project's access page, and the guessed record stays where it is.
async fn named_without_create(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, platform, system) = fixture(&pool, url).await?;
    deny(&pool, &chief, system, &["create"]).await?;
    let named = chat(&state, &chief, "review-named").await?;
    says(&pool, &named, "Fix the stale banner.", 30).await?;
    let unsure = json!({"title": "Stale banner", "message": "It flickers on load. [unsure]"});
    let held = delegate(&state, &named, &unsure).await?;
    assert_eq!(held["delivery"]["reason"], "project_unsure", "{held}");
    let thread = thread_of(&held);
    says(
        &pool,
        &named,
        "It is in System, I will fix it in my local agent.",
        10,
    )
    .await?;
    let mut in_system = unsure.clone();
    in_system["projectId"] = json!(system);
    match delegate(&state, &named, &in_system).await {
        Err(AppError::ConflictWithRecovery { message, recovery }) => {
            assert!(
                message.contains("cannot open threads in System"),
                "{message}"
            );
            assert!(
                recovery.contains(&format!("#settings/projects/{system}/access")),
                "{recovery}"
            );
        }
        other => panic!("naming a project without create must refuse: {other:?}"),
    }
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(project, platform);

    // A new ask that names such a project refuses the same way and opens no thread there or at
    // home.
    let fresh = chat(&state, &chief, "review-named-fresh").await?;
    says(&pool, &fresh, "Build it in the cloud, in System.", 10).await?;
    let mut ask = json!({"title": "Login button overlaps the logo",
        "message": "The login button overlaps the logo in gethamster/oss-system."});
    ask["projectId"] = json!(system);
    match delegate(&state, &fresh, &ask).await {
        Err(AppError::ConflictWithRecovery { message, recovery }) => {
            assert!(
                message.contains("cannot open threads in System"),
                "{message}"
            );
            assert!(message.contains("No thread was opened"), "{message}");
            assert!(
                recovery.contains(&format!("#settings/projects/{system}/access")),
                "{recovery}"
            );
        }
        other => panic!("a new ask naming a project without create must refuse: {other:?}"),
    }
    assert!(
        started_by(&pool, fresh.organization_id, fresh.conversation_id.unwrap())
            .await?
            .is_empty()
    );

    // The conversation's own project refuses the same way when the member cannot open threads
    // there (a Slack DM whose project is that one), instead of a bare refusal.
    deny(&pool, &chief, platform, &["create"]).await?;
    let home = chat(&state, &chief, "review-named-home").await?;
    says(&pool, &home, "Open a thread for the stale banner.", 10).await?;
    match delegate(&state, &home, &unsure).await {
        Err(AppError::ConflictWithRecovery { message, recovery }) => {
            assert!(
                message.contains("cannot open threads in Platform"),
                "{message}"
            );
            assert!(message.contains("No thread was opened"), "{message}");
            assert!(
                recovery.contains(&format!("#settings/projects/{platform}/access")),
                "{recovery}"
            );
        }
        other => panic!("the home project without create must refuse plainly: {other:?}"),
    }
    server.abort();
    Ok(())
}

/// With hosted coding off and no coding subscription of their own, the member has no coding
/// model, so delivery cannot run.
fn hosted_coding(on: bool) {
    // SAFETY: these ignored database tests run alone, one per process.
    unsafe {
        std::env::set_var(
            crate::model_access::coding::SWITCH,
            if on { "1" } else { "0" },
        );
    }
}

const LOGIN: &str = "The login button overlaps the logo in gethamster/oss-system.";

/// 2. Delivery that cannot run says what fixes it, linked to the page that fixes it.
async fn blocked_fix(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    hosted_coding(false);
    let blocked = chat(&state, &chief, "review-blocked").await?;
    says(&pool, &blocked, "Build it in the cloud.", 30).await?;
    let ask = json!({"title": "Login button overlaps the logo", "message": LOGIN});
    let first = delegate(&state, &blocked, &ask).await?;
    assert_eq!(first["delivery"]["reason"], "blocked_model", "{first}");
    let fix = first["delivery"]["fix"].as_str().unwrap_or_default();
    assert!(
        fix.contains("](http://localhost/#settings/personal-inference)"),
        "{first}"
    );
    server.abort();
    Ok(())
}

/// 4. Once fixed, the next message no longer gives the old reason and offers the build again.
async fn blocked_recheck(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    hosted_coding(false);
    let blocked = chat(&state, &chief, "review-recheck").await?;
    says(&pool, &blocked, "Build it in the cloud.", 30).await?;
    let ask = json!({"title": "Login button overlaps the logo", "message": LOGIN});
    let first = delegate(&state, &blocked, &ask).await?;
    assert_eq!(first["delivery"]["reason"], "blocked_model", "{first}");
    hosted_coding(true);
    says(&pool, &blocked, "It also happens on Safari.", 10).await?;
    let later = delegate(&state, &blocked, &ask).await?;
    assert_eq!(later["threadId"], first["threadId"], "{later}");
    assert_ne!(later["delivery"]["reason"], "blocked_model", "{later}");
    assert_eq!(later["delivery"]["offer"], true, "{later}");
    assert!(later["delivery"].get("fix").is_none(), "{later}");
    server.abort();
    Ok(())
}

/// 3. A chat with no readable member words decides again on each call, but the brief alone is
/// never a go-ahead: a held risky ask stays held until a person says to build it.
async fn without_words(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let silent = chat(&state, &chief, "review-silent").await?;
    let risky = json!({"title": "Deploy banner is stale",
        "message": "The deploy banner is stale in gethamster/oss-system. [risky]"});
    let held = delegate(&state, &silent, &risky).await?;
    assert_eq!(held["delivery"]["reason"], "risky", "{held}");
    let mut go = risky.clone();
    go["message"] = json!("The deploy banner is stale in gethamster/oss-system. [risky] [go]");
    let still = delegate(&state, &silent, &go).await?;
    assert_eq!(still["threadId"], held["threadId"], "{still}");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "it decides again");
    assert_eq!(still["delivery"]["started"], false, "{still}");
    assert_eq!(still["delivery"]["reason"], "risky", "{still}");
    assert!(!has_work(&pool, thread_of(&still)).await?);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_overlapping_calls_hold_no_connection_while_one_decides() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_overlap_pool", move |pool| overlap_pool(pool, url)).await
}

/// 5. Overlapping calls for one chat wait without a database connection: with a pool as small
/// as the number of calls, the call that decides still gets the connections it needs.
async fn overlap_pool(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(true).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "held-overlap-pool").await?;
    says(&pool, &context, "Fix the misaligned footer.", 10).await?;
    let small = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .connect_with(pool.connect_options().as_ref().clone())
        .await?;
    let small = AppState {
        pool: small,
        ..state.clone()
    };
    let ask = json!({"title": "Misaligned footer",
        "message": "The footer is misaligned in gethamster/oss-system."});
    let (first, second) = tokio::join!(
        delegate(&small, &context, &ask),
        delegate(&small, &context, &ask)
    );
    let (first, second) = (first?, second?);
    assert_eq!(first["threadId"], second["threadId"], "{first} {second}");
    assert_eq!(
        first["delivery"]["started"], second["delivery"]["started"],
        "{first} {second}"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_one_delegate_claim_per_chat_at_a_time() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_claim", move |pool| claim(pool, url)).await
}

/// 6. Concurrent claims on one chat run one at a time; a dropped claim frees the chat.
async fn claim(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "held-claim").await?;
    let (org, conversation) = (context.organization_id, context.conversation_id.unwrap());
    let holding = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let calls = (0..4).map(|_| {
        let (pool, holding, most) = (pool.clone(), holding.clone(), most.clone());
        tokio::spawn(async move {
            let claim = delegate_claim::take(&pool, org, conversation).await?;
            let now = holding.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            holding.fetch_sub(1, Ordering::SeqCst);
            claim.release().await
        })
    });
    for call in futures::future::join_all(calls).await {
        call??;
    }
    assert_eq!(most.load(Ordering::SeqCst), 1);
    // A claim dropped without release (a cancelled request) does not block the next call.
    drop(delegate_claim::take(&pool, org, conversation).await?);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        delegate_claim::take(&pool, org, conversation),
    )
    .await??
    .release()
    .await?;
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_lapsed_delegate_claim_is_taken_over() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_claim_lapse", move |pool| lapse(pool, url)).await
}

/// 6b. A running call renews its claim. Once its lease lapses (the call stalled past it),
/// another call takes the chat over, and the first call can neither renew nor release it.
async fn lapse(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "held-claim-lapse").await?;
    let (org, conversation) = (context.organization_id, context.conversation_id.unwrap());
    let lease = |pool: PgPool| async move {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT lease_until FROM backend_operations WHERE org_id=$1 AND operation_id=$2 AND state='dispatching'",
        )
        .bind(org)
        .bind(format!("team-delegate:{conversation}"))
        .fetch_optional(&pool)
        .await
    };
    let first = delegate_claim::take(&pool, org, conversation).await?;
    let before = lease(pool.clone()).await?.flatten().expect("claimed");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(first.renew_now().await?, "the holder renews its own claim");
    first
        .fenced(async {
            let mut tx = pool.begin().await?;
            delegate_claim::fence(&mut tx).await?;
            tx.rollback().await?;
            anyhow::Ok(())
        })
        .await?;
    let after = lease(pool.clone()).await?.flatten().expect("still claimed");
    assert!(after > before, "renewal moves the lease on");
    // The first call stalls past its lease.
    sqlx::query("UPDATE backend_operations SET lease_until=now()-interval '1 second' WHERE org_id=$1 AND operation_id=$2")
        .bind(org)
        .bind(format!("team-delegate:{conversation}"))
        .execute(&pool)
        .await?;
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        delegate_claim::take(&pool, org, conversation),
    )
    .await??;
    assert!(
        !first.renew_now().await?,
        "a lapsed claim does not renew over the new one"
    );
    // The lapsed call's decision write is refused; the new holder's goes through.
    let write = |pool: PgPool| async move {
        let mut tx = pool.begin().await?;
        let fenced = delegate_claim::fence(&mut tx).await;
        tx.rollback().await?;
        anyhow::Ok(fenced)
    };
    match first.fenced(write(pool.clone())).await? {
        Err(AppError::Unavailable(message)) => assert!(message.contains("Try again"), "{message}"),
        other => panic!("a lapsed claim must not write its decision: {other:?}"),
    }
    second.fenced(write(pool.clone())).await??;
    first.release().await?;
    assert!(
        lease(pool.clone()).await?.flatten().is_some(),
        "the lapsed call's release leaves the new claim in place"
    );
    assert!(second.renew_now().await?);
    second.release().await?;
    assert!(
        lease(pool.clone()).await?.is_none(),
        "the holder's release frees the chat"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_lapsed_claim_cannot_move_a_guessed_thread() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_lapsed_move", move |pool| lapsed_move(pool, url)).await
}

/// 6c. Moving a guessed thread to the named project is a decision write: a call whose claim
/// lapsed leaves the thread where it is, and the current holder moves it.
async fn lapsed_move(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, platform, system) = fixture(&pool, url).await?;
    let context = chat(&state, &chief, "held-lapsed-move").await?;
    let (org, conversation) = (context.organization_id, context.conversation_id.unwrap());
    says(&pool, &context, "Fix the stale avatar.", 30).await?;
    let held = delegate(
        &state,
        &context,
        &json!({"title": "Stale avatar", "message": "It flickers on load. [unsure]"}),
    )
    .await?;
    assert_eq!(held["delivery"]["reason"], "project_unsure", "{held}");
    let thread = thread_of(&held);
    let project_of = || async {
        sqlx::query_scalar::<_, Uuid>("SELECT project_id FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await
    };
    let first = delegate_claim::take(&pool, org, conversation).await?;
    sqlx::query("UPDATE backend_operations SET lease_until=now()-interval '1 second' WHERE org_id=$1 AND operation_id=$2")
        .bind(org)
        .bind(format!("team-delegate:{conversation}"))
        .execute(&pool)
        .await?;
    let moved = first
        .fenced(project_move::guessed_record(
            &state,
            context.actor_id,
            org,
            thread,
            system,
        ))
        .await;
    assert!(matches!(moved, Err(AppError::Unavailable(_))), "{moved:?}");
    assert_eq!(
        project_of().await?,
        platform,
        "a lapsed claim leaves the thread where it is"
    );
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        delegate_claim::take(&pool, org, conversation),
    )
    .await??;
    second
        .fenced(project_move::guessed_record(
            &state,
            context.actor_id,
            org,
            thread,
            system,
        ))
        .await?;
    assert_eq!(project_of().await?, system, "the holder moves it");
    first.release().await?;
    second.release().await?;
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_routing_outage_says_so_when_home_cannot_take_the_thread() -> anyhow::Result<()>
{
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("held_routing_down", move |pool| routing_down(pool, url)).await
}

/// 7. When routing is down and a record would stay home, but the member cannot open threads
/// at home, the member hears that routing is down, not that they lack access to a project they
/// never chose. A project name is read only in the member's own organization.
async fn routing_down(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (_, server) = broker(false).await?;
    let (state, chief, platform, _system) = fixture(&pool, url).await?;
    deny(&pool, &chief, platform, &["create"]).await?;
    let down = chat(&state, &chief, "review-routing-down").await?;
    says(
        &pool,
        &down,
        "Just record it, I will fix it in my local agent.",
        10,
    )
    .await?;
    let ask = json!({"title": "Stale banner", "message": "It flickers on load. [down]"});
    match delegate(&state, &down, &ask).await {
        Err(AppError::Unavailable(message)) => {
            assert!(message.contains("Try again"), "{message}");
            // A note-only ask hears that the note was not saved, never about a build.
            assert!(message.contains("could not save this note"), "{message}");
            assert!(!message.contains("Delivery"), "{message}");
        }
        other => panic!("a routing outage must say so: {other:?}"),
    }
    let AppError::ConflictWithRecovery { message, .. } =
        project_move::cannot_create(&state, Uuid::new_v4(), platform, false).await
    else {
        panic!("cannot_create refuses with a recovery");
    };
    assert!(!message.contains("Platform"), "{message}");
    assert!(message.contains("that project"), "{message}");
    server.abort();
    Ok(())
}
