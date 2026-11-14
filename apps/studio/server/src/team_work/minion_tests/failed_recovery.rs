//! A sandbox stopped outside System restarts in place. Running work continues there;
//! failed work keeps its sandbox but runs again only on a person's `team.retry`
//! (`THREAD_MINION.md`: suspension alone never retries it).
use super::*;

/// A thread in `work` state whose generation 1 is active, its last delivery sent, and
/// whose sandbox is then stopped outside System and restarted in place.
async fn restarted_in_place(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    work: &str,
) -> anyhow::Result<Uuid> {
    let thread = bare_thread(pool, ids, work).await?;
    let sandbox = format!("held-{thread}");
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-held')")
        .bind(thread).bind(&sandbox).execute(pool).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Ship the EU region first.','delivered')")
        .bind(Uuid::new_v4()).bind(thread).execute(pool).await?;
    sqlx::query("UPDATE team_work SET progress='The model call failed.' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let before = status(state, ids.2, ids.0, thread).await?;
    lifecycle_action(
        state,
        &json!({"action":"lost","threadId":thread,"generation":1,"reason":"sandbox stopped outside System"}),
    )
    .await?;
    lifecycle_action(
        state,
        &json!({"action":"activate","threadId":thread,"generation":2,"sandboxId":sandbox,
            "sandboxName":"tm-held","routeUrl":"http://127.0.0.1:18852/sandboxes/tm-held/"}),
    )
    .await?;
    let after = status(state, ids.2, ids.0, thread).await?;
    if work == "failed" {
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
            "a person reads failed work as the failure left it: {after}"
        );
    }
    Ok(thread)
}

/// The thread's deliveries a dispatch may send now, and the continuation's state.
async fn sendable(pool: &PgPool, thread: Uuid) -> anyhow::Result<(i64, String)> {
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
    let running = restarted_in_place(state, pool, ids, "running").await?;
    assert_eq!(sendable(pool, running).await?, (1, "queued".to_owned()));
    let work: (String, String) =
        sqlx::query_as("SELECT state,progress FROM team_work WHERE thread_id=$1")
            .bind(running)
            .fetch_one(pool)
            .await?;
    assert_eq!(work.0, "queued");
    assert!(work.1.contains("restarted in place"), "{}", work.1);

    // Failed work gets its sandbox back but no work: the continuation waits.
    let failed = restarted_in_place(state, pool, ids, "failed").await?;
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
