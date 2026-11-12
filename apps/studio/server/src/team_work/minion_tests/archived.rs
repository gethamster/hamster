//! Archived delivery threads stop through the owner handshake, keep their sandbox
//! and never run or wake again, including one an earlier archive left stuck.
use super::*;

/// A thread in `project` whose environment is in `phase` at `generation`, with that
/// generation's binding when it has a sandbox.
async fn placed(
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    phase: &str,
    generation: i64,
    sandbox: Option<&str>,
) -> anyhow::Result<Uuid> {
    let thread = bare_thread(pool, ids, "running").await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell',$2,$3,$4,$4)")
        .bind(thread).bind(phase).bind(generation).bind(sandbox).execute(pool).await?;
    if let Some(sandbox) = sandbox {
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,$3,$4,$4,'http://owner/thread/')")
            .bind(Uuid::new_v4()).bind(thread).bind(generation).bind(sandbox).execute(pool).await?;
    }
    Ok(thread)
}

pub(super) async fn archived_threads(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Archiving','archiving')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(pool).await?;
    let ids = (org, project, actor, grant);
    let active = placed(pool, ids, "active", 1, Some("tm-archive-active")).await?;
    // The live shape: a runtime asked to suspend (with its draft) before the archive.
    let stuck = placed(pool, ids, "suspend_requested", 16, Some("tm-archive-stuck")).await?;
    let draft = "a".repeat(64);
    sqlx::query("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint) SELECT thread_id,generation,id,'runtime-ask',$2 FROM team_delivery_bindings WHERE thread_id=$1")
        .bind(stuck).bind(&draft).execute(pool).await?;
    // Archive revokes the runtime's binding, so its writing observation may never
    // receive a terminal update. It must not block either archive stop handshake.
    for (thread, generation) in [(active, 1_i64), (stuck, 16)] {
        sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'archive-writing','claude',1,'running',$2,$3)")
            .bind(thread).bind(generation).bind(actor).execute(pool).await?;
    }
    let sleeping = placed(pool, ids, "suspended", 2, Some("tm-archive-sleeping")).await?;
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=now() WHERE thread_id=$1")
        .bind(sleeping)
        .execute(pool)
        .await?;
    let unplaced = placed(pool, ids, "requested", 1, None).await?;
    let queued = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,operation_id) VALUES($1,$2,'later',$3,'archived-queued')")
        .bind(queued).bind(sleeping).bind(actor).execute(pool).await?;
    assert_eq!(desired_of(state, active).await?, wants("run", "active"));
    assert_eq!(
        desired_of(state, stuck).await?,
        wants("run", "suspend_requested")
    );

    // An archive recorded before this fix: the next desired state converges it.
    sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    assert_eq!(desired_of(state, active).await?, wants("stop", "quiesced"));
    assert_eq!(desired_of(state, stuck).await?, wants("stop", "quiesced"));
    assert_eq!(
        desired_of(state, sleeping).await?,
        wants("stop", "suspended")
    );
    assert_eq!(
        desired_of(state, unplaced).await?,
        None,
        "nothing placed, nothing kept"
    );
    let (bindings, wakes, running): (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM team_delivery_bindings b JOIN team_work w ON w.thread_id=b.thread_id WHERE w.project_id=$1 AND b.state='active'),(SELECT count(*) FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE w.project_id=$1 AND e.wake_requested_at IS NOT NULL),(SELECT count(*) FROM team_work WHERE project_id=$1 AND state='running')")
        .bind(project).fetch_one(pool).await?;
    assert_eq!((bindings, wakes, running), (0, 0, 0));

    // A message never wakes an archived thread; dispatch withdraws it.
    let mut tx = pool.begin().await?;
    assert!(!admission_ready(&mut tx, sleeping).await?);
    super::super::withdraw_if_stopped(&mut tx, queued, sleeping).await?;
    tx.commit().await?;
    let (wake, delivery): (bool, (String, Option<String>)) = (
        sqlx::query_scalar("SELECT wake_requested_at IS NOT NULL FROM team_delivery_environments WHERE thread_id=$1")
            .bind(sleeping).fetch_one(pool).await?,
        sqlx::query_as("SELECT state,failure_code FROM team_deliveries WHERE id=$1")
            .bind(queued).fetch_one(pool).await?,
    );
    assert!(!wake);
    assert_eq!(
        delivery,
        ("withdrawn".into(), Some("project_archived".into()))
    );
    for action in ["activate", "ready"] {
        assert!(
            lifecycle_action(
                state,
                &json!({"action":action,"threadId":active,"generation":2,
                "sandboxId":"tm-archive-active","sandboxName":"tm-archive-active",
                "routeUrl":"http://127.0.0.1:18853/sandboxes/tm-archive-active/"})
            )
            .await
            .is_err(),
            "{action} is refused for an archived thread"
        );
    }

    // The owner's stop handshake: acknowledge, stop, retain the sandbox.
    for (thread, generation, sandbox, checkpoint) in [
        (active, 1, "tm-archive-active", Value::Null),
        (stuck, 16, "tm-archive-stuck", json!(draft)),
    ] {
        lifecycle_action(
            state,
            &json!({"action":"acknowledge","threadId":thread,"generation":generation}),
        )
        .await?;
        assert_eq!(
            desired_of(state, thread).await?,
            wants("stop", "suspending")
        );
        let receipt = lifecycle_action(
            state,
            &json!({"action":"stopped","threadId":thread,"generation":generation,"sandboxId":sandbox}),
        )
        .await?;
        assert_eq!(receipt["draftCheckpoint"], checkpoint);
        assert_eq!(desired_of(state, thread).await?, wants("stop", "suspended"));
        let kept: Option<String> = sqlx::query_scalar(
            "SELECT sandbox_id FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(pool)
        .await?;
        assert_eq!(
            kept.as_deref(),
            Some(sandbox),
            "archiving retains the sandbox"
        );
    }
    // A stopped work's environment would otherwise be deleted; an archive keeps it.
    sqlx::query("UPDATE team_work SET state='stopped' WHERE thread_id=$1")
        .bind(active)
        .execute(pool)
        .await?;
    assert_eq!(desired_of(state, active).await?, wants("stop", "suspended"));
    Ok(())
}
