//! A recovery of blocked work keeps the block a new sandbox cannot lift, with its own
//! sentence, until the person does what releases it (`THREAD_MINION.md`). Only a
//! delivery that spent its retry budget is sent again by the recovery itself.
use super::failed_recovery::{Block, restart, restarted_in_place, sendable};
use super::*;

type Ids = (Uuid, Uuid, Uuid, Uuid);

/// Runs T1 to T7, each to its end, and reports every one that fails. The thread's
/// starter has a coding subscription while they run, so attention reads the block.
pub(super) async fn stays_blocked(state: &AppState, pool: &PgPool, ids: Ids) -> anyhow::Result<()> {
    let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE owner_user_id=$1 AND legacy_kind='claude')")
        .bind(ids.2).fetch_one(pool).await?;
    let subscribed = !held;
    if subscribed {
        sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
            .bind(ids.2)
            .execute(pool)
            .await?;
    }
    let (s, p) = (state, pool);
    let outcomes = [
        (
            "T1 connection ended",
            tokio::spawn(connection_ended(s.clone(), p.clone(), ids)).await,
        ),
        (
            "T2 stall exhausted",
            tokio::spawn(stall_exhausted(s.clone(), p.clone(), ids)).await,
        ),
        (
            "T3 session ceiling",
            tokio::spawn(session_ceiling(s.clone(), p.clone(), ids)).await,
        ),
        (
            "T4 member's delivery blocked",
            tokio::spawn(member_blocked(s.clone(), p.clone(), ids)).await,
        ),
        (
            "T5 continuation blocked",
            tokio::spawn(continuation_blocked(s.clone(), p.clone(), ids)).await,
        ),
        (
            "T6 retry budget spent",
            tokio::spawn(budget_spent(s.clone(), p.clone(), ids)).await,
        ),
        (
            "T7 flapping sandbox",
            tokio::spawn(flapping(s.clone(), p.clone(), ids)).await,
        ),
    ];
    if subscribed {
        sqlx::query(
            "DELETE FROM provider_connections WHERE owner_user_id=$1 AND legacy_kind='claude'",
        )
        .bind(ids.2)
        .execute(pool)
        .await?;
    }
    let failures: Vec<String> = outcomes
        .into_iter()
        .filter_map(|(name, outcome)| match outcome {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(format!("{name}: {error:#}")),
            Err(panic) => Some(format!("{name}: {panic}")),
        })
        .collect();
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

fn owner((org, project, actor, grant): Ids) -> Grant {
    Grant {
        id: grant,
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    }
}

/// The owner confirms generation `generation` serves, so a dispatch may reach it.
async fn serving(state: &AppState, thread: Uuid, generation: i64) -> AppResult<Value> {
    lifecycle_action(
        state,
        &json!({"action":"ready","threadId":thread,"generation":generation}),
    )
    .await
}

/// One dispatch that can reach only `thread`: the contract's other threads keep
/// deliveries queued, so theirs sit out this pass and are due as before after it.
async fn dispatch_only(
    state: &AppState,
    pool: &PgPool,
    thread: Uuid,
) -> anyhow::Result<AppResult<bool>> {
    let others: Vec<(Uuid, chrono::DateTime<chrono::Utc>)> = sqlx::query_as("UPDATE team_deliveries d SET next_attempt_at='infinity' FROM (SELECT id,next_attempt_at FROM team_deliveries WHERE thread_id<>$1 AND state='queued' FOR UPDATE) o WHERE d.id=o.id RETURNING d.id,o.next_attempt_at")
        .bind(thread).fetch_all(pool).await?;
    let sent = crate::team_work::dispatch_one(state).await;
    let (ids, due): (Vec<Uuid>, Vec<chrono::DateTime<chrono::Utc>>) = others.into_iter().unzip();
    sqlx::query("UPDATE team_deliveries d SET next_attempt_at=o.due FROM unnest($1::uuid[],$2::timestamptz[]) o(id,due) WHERE d.id=o.id")
        .bind(ids).bind(due).execute(pool).await?;
    Ok(sent)
}

async fn work(pool: &PgPool, thread: Uuid) -> anyhow::Result<(String, String)> {
    Ok(
        sqlx::query_as("SELECT state,progress FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?,
    )
}

/// The thread's deliveries in order: who sent each (a recovery's generation, or
/// `member`), its state and failure code.
async fn deliveries(
    pool: &PgPool,
    thread: Uuid,
) -> anyhow::Result<Vec<(String, String, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT COALESCE('recovery '||recovery_generation,CASE WHEN origin_actor_id IS NOT NULL THEN 'member' ELSE 'start' END),state,failure_code FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?)
}

fn row(by: &str, state: &str, code: Option<&str>) -> (String, String, Option<String>) {
    (by.to_owned(), state.to_owned(), code.map(str::to_owned))
}

/// Blocked work no retry can continue: after its restart it reads as the block left
/// it, holds no continuation and gives a dispatch nothing to send.
async fn without_continuation(
    state: &AppState,
    pool: &PgPool,
    ids: Ids,
    progress: &str,
) -> anyhow::Result<Uuid> {
    let block = Block {
        progress,
        left: None,
    };
    let thread = restarted_in_place(state, pool, ids, "blocked", Some(&block)).await?;
    assert_eq!(
        deliveries(pool, thread).await?,
        [row("start", "delivered", None)],
        "no continuation waits for a retry that cannot come"
    );
    serving(state, thread, 2).await?;
    let sent = dispatch_only(state, pool, thread).await?;
    assert!(matches!(sent, Ok(false)), "nothing is sent: {sent:?}");
    assert_eq!(
        work(pool, thread).await?,
        ("blocked".to_owned(), progress.to_owned())
    );
    Ok(thread)
}

/// T1: an ended connection keeps its true line, and gains no retry that always fails.
async fn connection_ended(state: AppState, pool: PgPool, ids: Ids) -> anyhow::Result<()> {
    let ended = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at,revoked_at) VALUES($1,$2,$3,$4,'other','Ended',$5,now()+interval '1 hour',now())")
        .bind(ended).bind(ids.2).bind(ids.0).bind(ids.1).bind(Uuid::new_v4().to_string()).execute(&pool).await?;
    let thread = without_continuation(
        &state,
        &pool,
        (ids.0, ids.1, ids.2, ended),
        crate::team_work::CONNECTION_ENDED,
    )
    .await?;
    let retryable: i64 = sqlx::query_scalar("SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND failure_code='authority_or_session'")
        .bind(thread).fetch_one(&pool).await?;
    assert_eq!(retryable, 0, "no retry is offered for an ended connection");
    Ok(())
}

/// T2: work handed to a person after its stall restarts does not run again.
async fn stall_exhausted(state: AppState, pool: PgPool, ids: Ids) -> anyhow::Result<()> {
    let text = crate::team_work::stall::exhausted();
    without_continuation(&state, &pool, ids, &text).await?;
    Ok(())
}

/// T3: work past its session token ceiling does not start and stop again.
async fn session_ceiling(state: AppState, pool: PgPool, ids: Ids) -> anyhow::Result<()> {
    without_continuation(
        &state,
        &pool,
        ids,
        "The delivery agent reached its session token limit and System could not approve another window: the session reached its ceiling",
    )
    .await?;
    Ok(())
}

/// T4: a member's delivery blocked for authority stays the barrier; the continuation
/// waits behind it and goes with the retry that releases it, in order.
async fn member_blocked(state: AppState, pool: PgPool, ids: Ids) -> anyhow::Result<()> {
    let blocked = crate::team_work::AUTHORITY_BLOCKED;
    let block = Block {
        progress: blocked,
        left: Some(("blocked", Some("authority_or_session"))),
    };
    let thread = restarted_in_place(&state, &pool, ids, "blocked", Some(&block)).await?;
    assert_eq!(sendable(&pool, thread).await?, (1, "queued".to_owned()));
    serving(&state, thread, 2).await?;
    let sent = dispatch_only(&state, &pool, thread).await?;
    assert!(
        matches!(sent, Ok(false)),
        "the blocked delivery holds it: {sent:?}"
    );
    assert_eq!(
        work(&pool, thread).await?,
        ("blocked".to_owned(), blocked.to_owned())
    );
    let owner = owner(ids);
    match external(
        &state,
        &owner,
        "team.message",
        &json!({"threadId":thread,"operationId":"blocked-message","message":"Carry on."}),
    )
    .await
    {
        Err(AppError::ConflictWithRecovery { recovery, .. }) => assert!(
            recovery.starts_with("Read threads/<threadId> for the blocked delivery, then retry it"),
            "{recovery}"
        ),
        other => anyhow::bail!("a blocked thread takes no message: {other:?}"),
    }
    let member: Uuid = sqlx::query_scalar(
        "SELECT id FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id IS NOT NULL",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    external(
        &state,
        &owner,
        "team.retry",
        &json!({"threadId":thread,"deliveryId":member,"operationId":"retry-blocked-member"}),
    )
    .await?;
    assert_eq!(work(&pool, thread).await?.0, "queued");
    // A started thread's conversation carries the organization's execution profile.
    sqlx::query("UPDATE agent_conversations SET execution_tenant='contract',execution_project='contract' WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    // No agent serves this contract's sandboxes, so each dispatch reaches the send and
    // holds the delivery it took as unreachable: that marks which one it took. The
    // retried delivery is taken first, with the continuation behind it.
    let unreachable = Some("agent_unreachable");
    let sent = dispatch_only(&state, &pool, thread).await?;
    assert!(matches!(sent, Err(AppError::AgentUnreachable)), "{sent:?}");
    assert_eq!(
        deliveries(&pool, thread).await?,
        [
            row("start", "delivered", None),
            row("member", "queued", unreachable),
            row("recovery 2", "queued", None),
        ],
        "the retried delivery goes first"
    );
    // Once the agent has it, the continuation is next.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE id=$1")
        .bind(member)
        .execute(&pool)
        .await?;
    let sent = dispatch_only(&state, &pool, thread).await?;
    assert!(matches!(sent, Err(AppError::AgentUnreachable)), "{sent:?}");
    assert_eq!(
        deliveries(&pool, thread).await?[2],
        row("recovery 2", "queued", unreachable),
        "then the continuation"
    );
    Ok(())
}

/// A running thread restarted once, whose continuation (generation 2) a dispatch then
/// blocked for authority.
async fn continuation_blocked_at_2(
    state: &AppState,
    pool: &PgPool,
    ids: Ids,
) -> anyhow::Result<Uuid> {
    let thread = restarted_in_place(state, pool, ids, "running", None).await?;
    sqlx::query("UPDATE team_deliveries SET state='blocked',failure_code='authority_or_session',attempts=1 WHERE thread_id=$1 AND recovery_generation=2")
        .bind(thread).execute(pool).await?;
    sqlx::query("UPDATE team_work SET state='blocked',progress=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(crate::team_work::AUTHORITY_BLOCKED)
        .execute(pool)
        .await?;
    Ok(thread)
}

/// T5: a recovery that withdraws a blocked continuation blocks its own the same way,
/// so the person's retry names it and nothing resumes without one.
async fn continuation_blocked(state: AppState, pool: PgPool, ids: Ids) -> anyhow::Result<()> {
    let blocked = crate::team_work::AUTHORITY_BLOCKED;
    let thread = continuation_blocked_at_2(&state, &pool, ids).await?;
    restart(&state, thread, 2).await?;
    let code = Some("authority_or_session");
    assert_eq!(
        deliveries(&pool, thread).await?,
        [
            row("start", "delivered", None),
            row("recovery 2", "withdrawn", Some("superseded")),
            row("recovery 3", "blocked", code),
        ]
    );
    assert_eq!(
        work(&pool, thread).await?,
        ("blocked".to_owned(), blocked.to_owned())
    );
    let (continuation, notice): (Uuid, String) = sqlx::query_as(
        "SELECT id,text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=3",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert!(
        notice.contains("also covers the earlier loss of generation 1."),
        "{notice}"
    );
    let read = status(&state, ids.2, ids.0, thread).await?;
    assert_eq!(
        read["attention"]["waitingFor"]["deliveryId"],
        json!(continuation),
        "the person's retry names the new continuation: {read}"
    );
    assert_eq!(
        read["previewLink"],
        json!(false),
        "a project that did not opt in asks for no preview: {read}"
    );
    serving(&state, thread, 3).await?;
    let sent = dispatch_only(&state, &pool, thread).await?;
    assert!(
        matches!(sent, Ok(false)),
        "nothing resumes on its own: {sent:?}"
    );
    external(
        &state,
        &owner(ids),
        "team.retry",
        &json!({"threadId":thread,"deliveryId":continuation,"operationId":"retry-blocked-continuation"}),
    )
    .await?;
    let retried: String = sqlx::query_scalar("SELECT state FROM team_deliveries WHERE id=$1")
        .bind(continuation)
        .fetch_one(&pool)
        .await?;
    assert_eq!(retried, "queued");
    assert_eq!(work(&pool, thread).await?.0, "queued");
    Ok(())
}

/// T6: a spent retry budget is the block a new sandbox lifts: the recovery sends the
/// delivery again with a fresh budget, a member's or its own continuation.
async fn budget_spent(state: AppState, pool: PgPool, ids: Ids) -> anyhow::Result<()> {
    let spent = "Message delivery exhausted its retry budget. An authorized teammate can retry the retained delivery.";
    let block = Block {
        progress: spent,
        left: Some(("exhausted", Some("transport_unavailable"))),
    };
    let thread = restarted_in_place(&state, &pool, ids, "blocked", Some(&block)).await?;
    let member: (String, Option<String>, bool) = sqlx::query_as("SELECT state,failure_code,retry_after_attempt=attempts FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id IS NOT NULL")
        .bind(thread).fetch_one(&pool).await?;
    assert_eq!(member, ("queued".to_owned(), None, true), "a fresh budget");
    assert_eq!(sendable(&pool, thread).await?, (2, "queued".to_owned()));
    let (work_state, progress) = work(&pool, thread).await?;
    assert_eq!(work_state, "queued");
    assert!(progress.contains("restarted in place"), "{progress}");

    let thread = restarted_in_place(&state, &pool, ids, "running", None).await?;
    sqlx::query("UPDATE team_deliveries SET state='exhausted',failure_code='transport_unavailable',attempts=5 WHERE thread_id=$1 AND recovery_generation=2")
        .bind(thread).execute(&pool).await?;
    sqlx::query("UPDATE team_work SET state='blocked',progress=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(spent)
        .execute(&pool)
        .await?;
    restart(&state, thread, 2).await?;
    assert_eq!(
        deliveries(&pool, thread).await?,
        [
            row("start", "delivered", None),
            row("recovery 2", "withdrawn", Some("superseded")),
            row("recovery 3", "queued", None),
        ]
    );
    let (work_state, progress) = work(&pool, thread).await?;
    assert_eq!(work_state, "queued");
    assert!(progress.contains("restarted in place"), "{progress}");
    Ok(())
}

/// T7: a sandbox lost again and again repeats nothing: no send, one pending
/// continuation at most, and the block's own line throughout.
async fn flapping(state: AppState, pool: PgPool, ids: Ids) -> anyhow::Result<()> {
    let ended = crate::team_work::CONNECTION_ENDED;
    let block = Block {
        progress: ended,
        left: None,
    };
    let thread = restarted_in_place(&state, &pool, ids, "blocked", Some(&block)).await?;
    for lost in 2..=3 {
        restart(&state, thread, lost).await?;
    }
    assert_eq!(
        deliveries(&pool, thread).await?,
        [row("start", "delivered", None)]
    );
    assert_eq!(
        work(&pool, thread).await?,
        ("blocked".to_owned(), ended.to_owned())
    );

    let blocked = crate::team_work::AUTHORITY_BLOCKED;
    let thread = continuation_blocked_at_2(&state, &pool, ids).await?;
    for lost in 2..=4 {
        restart(&state, thread, lost).await?;
    }
    let pending: Vec<(i64, String)> = sqlx::query_as("SELECT recovery_generation,state FROM team_deliveries WHERE thread_id=$1 AND state NOT IN ('delivered','withdrawn')")
        .bind(thread).fetch_all(&pool).await?;
    assert_eq!(
        pending,
        [(5, "blocked".to_owned())],
        "one pending continuation"
    );
    assert_eq!(
        work(&pool, thread).await?,
        ("blocked".to_owned(), blocked.to_owned())
    );
    serving(&state, thread, 5).await?;
    let sent = dispatch_only(&state, &pool, thread).await?;
    assert!(matches!(sent, Ok(false)), "{sent:?}");
    Ok(())
}
