//! A sandbox stopped outside System restarts in place. Running work continues there;
//! failed work keeps its sandbox but runs again only on a person's `team.retry`
//! (`THREAD_MINION.md`: suspension alone never retries it).
use super::*;

/// What blocked a `blocked` thread before its restart: the progress its block wrote, and
/// the undelivered member's delivery it left (its state and failure code), if any.
pub(super) struct Block<'a> {
    pub(super) progress: &'a str,
    pub(super) left: Option<(&'a str, Option<&'a str>)>,
}

/// A thread in `work` state whose generation 1 is active, its last delivery sent, and
/// whose sandbox is then stopped outside System and restarted in place. Blocked work
/// is set up as `block` left it.
pub(super) async fn restarted_in_place(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    work: &str,
    block: Option<&Block<'_>>,
) -> anyhow::Result<Uuid> {
    let thread = bare_thread(pool, ids, work).await?;
    let sandbox = format!("held-{thread}");
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-held')")
        .bind(thread).bind(&sandbox).execute(pool).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Ship the EU region first.','delivered')")
        .bind(Uuid::new_v4()).bind(thread).execute(pool).await?;
    if let Some((left, code)) = block.and_then(|b| b.left) {
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,state,failure_code,attempts) VALUES($1,$2,'Also cover the empty cart.',$3,$4,$5,5)")
            .bind(Uuid::new_v4()).bind(thread).bind(ids.2).bind(left).bind(code).execute(pool).await?;
    }
    sqlx::query("UPDATE team_work SET progress=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(block.map_or("The model call failed.", |b| b.progress))
        .execute(pool)
        .await?;
    let before = status(state, ids.2, ids.0, thread).await?;
    restart(state, thread, 1).await?;
    let after = status(state, ids.2, ids.0, thread).await?;
    // Only a spent retry budget is a block the new sandbox lifts.
    let kept = block.is_some_and(|b| !matches!(b.left, Some(("exhausted", _))));
    if work == "failed" || kept {
        assert_eq!(
            (
                &after["state"],
                &after["progress"],
                &after["attention"]["stage"]
            ),
            (
                &before["state"],
                &before["progress"],
                &before["attention"]["stage"]
            ),
            "a person reads {work} work as it was left: {after}"
        );
    }
    Ok(thread)
}

/// Generation `lost` of `thread` is lost and the next one activated in the same sandbox.
pub(super) async fn restart(state: &AppState, thread: Uuid, lost: i64) -> AppResult<Value> {
    lifecycle_action(
        state,
        &json!({"action":"lost","threadId":thread,"generation":lost,"reason":"sandbox stopped outside System"}),
    )
    .await?;
    lifecycle_action(
        state,
        &json!({"action":"activate","threadId":thread,"generation":lost+1,"sandboxId":format!("held-{thread}"),
            "sandboxName":"tm-held","routeUrl":"http://127.0.0.1:18852/sandboxes/tm-held/"}),
    )
    .await
}

/// The thread's deliveries a dispatch may send now, and the continuation's state.
pub(super) async fn sendable(pool: &PgPool, thread: Uuid) -> anyhow::Result<(i64, String)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='queued'),(SELECT state FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=2)",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?)
}

pub(super) async fn held_until_retry(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (org, project, actor, grant) = ids;
    // Running work continues in the restarted sandbox, as before.
    let running = restarted_in_place(state, pool, ids, "running", None).await?;
    assert_eq!(sendable(pool, running).await?, (1, "queued".to_owned()));
    let work: (String, String) =
        sqlx::query_as("SELECT state,progress FROM team_work WHERE thread_id=$1")
            .bind(running)
            .fetch_one(pool)
            .await?;
    assert_eq!(work.0, "queued");
    assert!(work.1.contains("restarted in place"), "{}", work.1);

    // Failed work gets its sandbox back but no work: the continuation waits.
    let failed = restarted_in_place(state, pool, ids, "failed", None).await?;
    assert_eq!(
        sendable(pool, failed).await?,
        (0, "exhausted".to_owned()),
        "no delivery of failed work is sent without a retry"
    );
    // The person retries the latest delivery, which the failed thread names (as
    // attention's `deliveryId`): the held continuation. The retry sends it.
    let latest: (Uuid, Option<i64>) = sqlx::query_as(
        "SELECT id,recovery_generation FROM team_deliveries WHERE thread_id=$1 AND state<>'withdrawn' ORDER BY sequence DESC LIMIT 1",
    )
    .bind(failed)
    .fetch_one(pool)
    .await?;
    assert_eq!(latest.1, Some(2), "the latest delivery is the continuation");
    let latest = latest.0;
    let owner = Grant {
        id: grant,
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    external(
        state,
        &owner,
        "team.retry",
        &json!({"threadId":failed,"deliveryId":latest,"operationId":"retry-held"}),
    )
    .await?;
    assert_eq!(sendable(pool, failed).await?, (1, "queued".to_owned()));
    let work: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(failed)
        .fetch_one(pool)
        .await?;
    assert_eq!(work, "queued");
    Ok(())
}
