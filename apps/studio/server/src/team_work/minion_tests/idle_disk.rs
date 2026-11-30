use super::*;

async fn placed(
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
    work: &str,
) -> anyhow::Result<(Uuid, Uuid)> {
    let thread = bare_thread(pool, scope, work).await?;
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,updated_at) VALUES($1,'openshell','active',2,$2,'tm-disk-idle',now()-interval '3 days',now()-interval '3 days')")
        .bind(thread).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("UPDATE team_work SET updated_at=now()-interval '3 days' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,2,$3,'tm-disk-idle','http://127.0.0.1:18871/sandboxes/tm-disk-idle/','{3000}')")
        .bind(binding).bind(thread).bind(thread.to_string()).execute(pool).await?;
    Ok((thread, binding))
}

async fn receipt_count(pool: &PgPool, thread: Uuid) -> anyhow::Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM team_delivery_suspensions WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?,
    )
}

// This is a PostgreSQL lifecycle contract, not evidence that a provider stopped.
// Like the existing suspension probe, it supplies the observed quiesced phase.
pub(super) async fn retained(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let scope = (org, project, actor, grant);
    for work in ["failed", "completed"] {
        let (thread, binding) = placed(pool, scope, work).await?;
        let before: (Uuid, Uuid) =
            sqlx::query_as("SELECT conversation_id,actor_id FROM team_work WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        let prior_delivery = Uuid::new_v4();
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Original task','delivered')")
            .bind(prior_delivery).bind(thread).execute(pool).await?;
        assert!(idle_one(state).await?);
        assert_eq!(
            desired_of(state, thread).await?,
            wants("run", "suspend_requested")
        );
        assert_eq!(
            receipt_count(pool, thread).await?,
            0,
            "no invented checkpoint receipt"
        );
        assert!(
            active(state, binding).await.is_ok(),
            "quiescence precedes revocation"
        );
        let ack = json!({"action":"acknowledge","threadId":thread,"generation":2});
        assert!(matches!(
            lifecycle_action(state, &ack).await,
            Err(AppError::Conflict(_))
        ));
        let stopped = json!({"action":"stopped","threadId":thread,"generation":2,"sandboxId":thread.to_string()});
        assert!(matches!(
            lifecycle_action(state, &stopped).await,
            Err(AppError::Conflict(_))
        ));
        sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
            .bind(thread)
            .execute(pool)
            .await?;
        assert!(matches!(
            lifecycle_action(
                state,
                &json!({"action":"acknowledge","threadId":thread,"generation":1})
            )
            .await,
            Err(AppError::Conflict(_))
        ));
        lifecycle_action(state, &ack).await?;
        assert_eq!(
            desired_of(state, thread).await?,
            wants("stop", "suspending")
        );
        assert!(active(state, binding).await.is_err());
        let reason: String =
            sqlx::query_scalar("SELECT revoke_reason FROM team_delivery_bindings WHERE id=$1")
                .bind(binding)
                .fetch_one(pool)
                .await?;
        assert_eq!(reason, "idle_disk_suspension");
        for bad in [
            json!({"action":"stopped","threadId":thread,"generation":1,"sandboxId":thread.to_string()}),
            json!({"action":"stopped","threadId":thread,"generation":2,"sandboxId":"another-sandbox"}),
        ] {
            assert!(matches!(
                lifecycle_action(state, &bad).await,
                Err(AppError::Conflict(_))
            ));
        }
        let mut tx = pool.begin().await?;
        assert!(
            !admission_ready(&mut tx, thread).await?,
            "a message waits while stopping"
        );
        tx.commit().await?;
        let wake: bool = sqlx::query_scalar("SELECT wake_requested_at IS NOT NULL FROM team_delivery_environments WHERE thread_id=$1")
            .bind(thread).fetch_one(pool).await?;
        assert!(!wake, "stopping cannot start a concurrent generation");
        sqlx::query(
            "UPDATE team_delivery_bindings SET revoke_reason='suspension_acknowledged' WHERE id=$1",
        )
        .bind(binding)
        .execute(pool)
        .await?;
        assert!(
            matches!(
                lifecycle_action(state, &stopped).await,
                Err(AppError::Conflict(_))
            ),
            "a missing receipt requires the idle-disk acknowledgement reason"
        );
        sqlx::query(
            "UPDATE team_delivery_bindings SET revoke_reason='idle_disk_suspension' WHERE id=$1",
        )
        .bind(binding)
        .execute(pool)
        .await?;
        let result = lifecycle_action(state, &stopped).await?;
        assert!(result["draftCheckpoint"].is_null());
        for _ in 0..2 {
            idle_one(state).await?;
            status(state, actor, org, thread).await?;
            assert_eq!(desired_of(state, thread).await?, wants("stop", "suspended"));
        }
        let retained: (i64, String, Option<String>, Option<String>, bool) = sqlx::query_as(
            "SELECT generation,sandbox_id,retire_reason,lost_reason,wake_requested_at IS NOT NULL FROM team_delivery_environments WHERE thread_id=$1",
        ).bind(thread).fetch_one(pool).await?;
        assert_eq!(retained, (2, thread.to_string(), None, None, false));
        let after: (Uuid, Uuid) =
            sqlx::query_as("SELECT conversation_id,actor_id FROM team_work WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        assert_eq!(
            before, after,
            "retention preserves conversation and owner identity"
        );
        assert_eq!(receipt_count(pool, thread).await?, 0);

        if work == "failed" {
            let owner = Grant {
                id: grant,
                actor_id: actor,
                org_id: org,
                project_id: project,
                client_id: "other".into(),
            };
            external(state, &owner, "team.retry", &json!({"threadId":thread,"deliveryId":prior_delivery,"operationId":"retry-disk-idle"})).await?;
            let mut tx = pool.begin().await?;
            assert!(!admission_ready(&mut tx, thread).await?);
            tx.commit().await?;
            assert_eq!(desired_of(state, thread).await?, wants("run", "suspended"));
            let activation = lifecycle_action(state, &json!({"action":"activate","threadId":thread,"generation":3,"sandboxId":thread.to_string(),"sandboxName":"tm-disk-idle","routeUrl":"http://127.0.0.1:18871/sandboxes/tm-disk-idle/"})).await?;
            assert!(activation["draftCheckpoint"].is_null());
            lifecycle_action(
                state,
                &json!({"action":"ready","threadId":thread,"generation":3}),
            )
            .await?;
            let mut tx = pool.begin().await?;
            assert!(
                admission_ready(&mut tx, thread).await?,
                "retry reaches the retained sandbox after ready"
            );
            delivered(&mut tx, thread).await?;
            tx.commit().await?;
        }
    }
    Ok(())
}

/// A retry of failed work restarts its thread's sandbox in place before the retried
/// delivery runs: the failure may be state its agent process holds (14 November 2026:
/// a credential handle it could no longer resolve), which a new session in the same
/// process meets again. Work that did not fail, or coding that may still be writing,
/// keeps the running process.
pub(super) async fn retry_restarts(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let owner = Grant {
        id: scope.3,
        actor_id: scope.2,
        org_id: scope.0,
        project_id: scope.1,
        client_id: "other".into(),
    };
    let retry = |thread: Uuid, delivery: Uuid, op: &str| json!({"threadId":thread,"deliveryId":delivery,"operationId":op});
    let queued = |thread: Uuid| {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM team_deliveries WHERE thread_id=$1 AND state='queued'",
        )
        .bind(thread)
        .fetch_all(pool)
    };

    let (thread, _) = placed(pool, scope, "failed").await?;
    let prior_delivery = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Original task','delivered')")
        .bind(prior_delivery).bind(thread).execute(pool).await?;
    external(
        state,
        &owner,
        "team.retry",
        &retry(thread, prior_delivery, "retry-restarts"),
    )
    .await?;
    assert_eq!(
        desired_of(state, thread).await?,
        wants("run", "suspend_requested"),
        "a retry of failed work asks for the stop at once"
    );
    let retried = queued(thread).await?;
    assert_eq!(retried.len(), 1);
    assert_ne!(retried[0], prior_delivery);
    let mut tx = pool.begin().await?;
    assert!(
        !admission_ready(&mut tx, thread).await?,
        "the retry waits for the restart"
    );
    tx.commit().await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    lifecycle_action(
        state,
        &json!({"action":"acknowledge","threadId":thread,"generation":2}),
    )
    .await?;
    lifecycle_action(state, &json!({"action":"stopped","threadId":thread,"generation":2,"sandboxId":thread.to_string()})).await?;
    let mut tx = pool.begin().await?;
    assert!(!admission_ready(&mut tx, thread).await?);
    tx.commit().await?;
    assert_eq!(desired_of(state, thread).await?, wants("run", "suspended"));
    let activation = lifecycle_action(state, &json!({"action":"activate","threadId":thread,"generation":3,"sandboxId":thread.to_string(),"sandboxName":"tm-disk-idle","routeUrl":"http://127.0.0.1:18871/sandboxes/tm-disk-idle/"})).await?;
    assert!(activation["draftCheckpoint"].is_null());
    let restarted: (i64, String, Option<String>, i64) = sqlx::query_as(
        "SELECT generation,sandbox_id,lost_reason,(SELECT count(*) FROM team_deliveries d WHERE d.thread_id=e.thread_id AND d.recovery_generation IS NOT NULL) FROM team_delivery_environments e WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        restarted,
        (3, thread.to_string(), None, 0),
        "the same sandbox restarts under a new generation, with no replacement continuation"
    );
    lifecycle_action(
        state,
        &json!({"action":"ready","threadId":thread,"generation":3}),
    )
    .await?;
    let mut tx = pool.begin().await?;
    assert!(
        admission_ready(&mut tx, thread).await?,
        "the retry reaches the restarted sandbox"
    );
    delivered(&mut tx, thread).await?;
    tx.commit().await?;
    assert_eq!(
        queued(thread).await?,
        retried,
        "the retried delivery is the one sent"
    );

    // Work that did not fail keeps its process: its session is not ended.
    let (thread, _) = placed(pool, scope, "blocked").await?;
    let exhausted = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,attempts) VALUES($1,$2,'Original task','exhausted',5)")
        .bind(exhausted).bind(thread).execute(pool).await?;
    external(
        state,
        &owner,
        "team.retry",
        &retry(thread, exhausted, "retry-blocked"),
    )
    .await?;
    assert_eq!(desired_of(state, thread).await?, wants("run", "active"));

    // Coding that may still be writing keeps its process, as its stop would be refused.
    let (thread, _) = placed(pool, scope, "failed").await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'retry-writing','claude',1,'running',2,$2)")
        .bind(thread).bind(scope.2).execute(pool).await?;
    let prior_delivery = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Original task','delivered')")
        .bind(prior_delivery).bind(thread).execute(pool).await?;
    external(
        state,
        &owner,
        "team.retry",
        &retry(thread, prior_delivery, "retry-writing"),
    )
    .await?;
    assert_eq!(desired_of(state, thread).await?, wants("run", "active"));
    Ok(())
}

/// The busy paths below, as a sending dispatch holds them: its transaction holds the
/// thread's environment row (or its delivery) through the send, and the send takes the
/// organization row `FOR SHARE` on its own connection. Each waiting step has its own
/// bound, so a test fails instead of hanging.
const BOUND: std::time::Duration = std::time::Duration::from_secs(7);

fn owner_of(scope: (Uuid, Uuid, Uuid, Uuid)) -> Grant {
    Grant {
        id: scope.3,
        actor_id: scope.2,
        org_id: scope.0,
        project_id: scope.1,
        client_id: "other".into(),
    }
}

/// A transaction holding `sql`'s row, as a dispatch does; its own waits end in 10 s.
async fn holding(
    pool: &PgPool,
    sql: &str,
    row: Uuid,
) -> anyhow::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='10s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(sql).bind(row).execute(&mut *tx).await?;
    Ok(tx)
}

/// What a dispatch's send takes while its transaction holds the thread's rows: the
/// organization row `FOR SHARE` (`conversations::send_upstream_once`). It must get it
/// within `BOUND` while a person's request waits on the thread.
async fn send_takes_organization(
    pool: &PgPool,
    org: Uuid,
) -> anyhow::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut send = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='10s'")
        .execute(&mut *send)
        .await?;
    let taken = tokio::time::timeout(
        BOUND,
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
            .bind(org)
            .execute(&mut *send),
    )
    .await;
    assert!(
        matches!(taken, Ok(Ok(_))),
        "a send gets the organization row while a request waits on the thread: {taken:?}"
    );
    Ok(send)
}

/// A request the thread refused as busy, within `BOUND`.
async fn refused_busy(request: tokio::task::JoinHandle<AppResult<Value>>) -> anyhow::Result<()> {
    let answer = tokio::time::timeout(BOUND, request).await;
    assert!(
        matches!(&answer, Ok(Ok(Err(AppError::Unavailable(message)))) if message == crate::team_work::THREAD_BUSY),
        "the request is refused as busy: {answer:?}"
    );
    Ok(())
}

/// A refused retry kept nothing: no receipt for its key, the work still failed and no
/// stop asked, no delivery queued beyond `queued_before`.
async fn retry_kept_nothing(
    state: &AppState,
    pool: &PgPool,
    thread: Uuid,
    key: &str,
    queued_before: i64,
) -> anyhow::Result<()> {
    let kept: (i64, String, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM team_delivery_retries WHERE thread_id=$1 AND operation_id=$2),(SELECT state FROM team_work WHERE thread_id=$1),(SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='queued')")
        .bind(thread).bind(key).fetch_one(pool).await?;
    assert_eq!(
        kept,
        (0, "failed".into(), queued_before),
        "a refused retry keeps nothing"
    );
    assert_eq!(desired_of(state, thread).await?, wants("run", "active"));
    assert_eq!(receipt_count(pool, thread).await?, 0);
    Ok(())
}

/// Leaves the thread with nothing a later dispatch, idle pass or lifecycle step takes.
async fn settle(pool: &PgPool, thread: Uuid) -> anyhow::Result<()> {
    sqlx::query("UPDATE team_deliveries SET state='withdrawn',failure_code='stopped' WHERE thread_id=$1 AND state='queued'")
        .bind(thread).execute(pool).await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='retired' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='stopped' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    Ok(())
}

fn retry_call(
    state: &AppState,
    owner: &Grant,
    thread: Uuid,
    delivery: Uuid,
    key: &str,
) -> tokio::task::JoinHandle<AppResult<Value>> {
    let (state, owner) = (state.clone(), owner.clone());
    let args = json!({"threadId":thread,"deliveryId":delivery,"operationId":key});
    tokio::spawn(async move { external(&state, &owner, "team.retry", &args).await })
}

/// A retry of failed work while a dispatch sends to its thread: it holds the
/// organization row and waits for the environment row the dispatch holds, and the send
/// needs the organization row. The retry is refused as busy within the bound, keeping
/// nothing, the send goes on, and the same call with the same key is then taken.
pub(super) async fn retry_meets_a_sending_dispatch(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let owner = owner_of(scope);
    let (thread, _) = placed(pool, scope, "failed").await?;
    let prior = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Original task','delivered')")
        .bind(prior).bind(thread).execute(pool).await?;
    let dispatch = holding(
        pool,
        "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
        thread,
    )
    .await?;
    let retry = retry_call(state, &owner, thread, prior, "retry-busy");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !retry.is_finished(),
        "the retry waits for the environment row"
    );
    let send = send_takes_organization(pool, scope.0).await?;
    refused_busy(retry).await?;
    retry_kept_nothing(state, pool, thread, "retry-busy", 0).await?;
    send.rollback().await?;
    dispatch.rollback().await?;
    retry_call(state, &owner, thread, prior, "retry-busy").await??;
    assert_eq!(
        desired_of(state, thread).await?,
        wants("run", "suspend_requested")
    );
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='queued'",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(queued, 1, "the taken retry queues one delivery");
    settle(pool, thread).await
}

/// A retry of failed work naming the delivery a dispatch holds: the retry's receipt
/// waits on that delivery's key while the retry holds the organization row.
pub(super) async fn retry_of_a_delivery_a_dispatch_holds(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let owner = owner_of(scope);
    let (thread, _) = placed(pool, scope, "failed").await?;
    let held = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Second message','queued')")
        .bind(held).bind(thread).execute(pool).await?;
    // As `NEXT_DELIVERY` holds it.
    let dispatch = holding(
        pool,
        "SELECT 1 FROM team_deliveries WHERE id=$1 FOR UPDATE",
        held,
    )
    .await?;
    let retry = retry_call(state, &owner, thread, held, "retry-held-busy");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let send = send_takes_organization(pool, scope.0).await?;
    refused_busy(retry).await?;
    retry_kept_nothing(state, pool, thread, "retry-held-busy", 1).await?;
    send.rollback().await?;
    dispatch.rollback().await?;
    retry_call(state, &owner, thread, held, "retry-held-busy").await??;
    settle(pool, thread).await
}

/// A follow-up message while a dispatch sends to its thread: an active environment
/// is no row it waits for, so it is taken at once and the send is not held up.
pub(super) async fn follow_up_meets_a_sending_dispatch(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let owner = owner_of(scope);
    let (thread, _) = placed(pool, scope, "running").await?;
    let dispatch = holding(
        pool,
        "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
        thread,
    )
    .await?;
    let message = tokio::spawn({
        let (state, owner) = (state.clone(), owner.clone());
        let args = json!({"threadId":thread,"message":"Also cover the empty cart.","operationId":"follow-up-busy"});
        async move { external(&state, &owner, "team.message", &args).await }
    });
    let taken = tokio::time::timeout(std::time::Duration::from_secs(2), message).await;
    assert!(
        matches!(taken, Ok(Ok(Ok(_)))),
        "the follow-up is taken while the environment is held: {taken:?}"
    );
    let send = send_takes_organization(pool, scope.0).await?;
    let queued: (i64, String) = sqlx::query_as("SELECT (SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND operation_id='follow-up-busy' AND state='queued'),(SELECT state FROM team_work WHERE thread_id=$1)")
        .bind(thread).fetch_one(pool).await?;
    assert_eq!(queued, (1, "queued".into()));
    send.rollback().await?;
    dispatch.rollback().await?;
    settle(pool, thread).await
}

/// A retry of failed work and a dispatch meet on the work row: the retry holds it and
/// waits for the environment row, and the dispatch, done sending, waits for the work row.
/// PostgreSQL ends the retry, which waited first, and the person is told the thread is busy.
pub(super) async fn retry_and_dispatch_meet_on_the_work_row(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let owner = owner_of(scope);
    let (thread, _) = placed(pool, scope, "failed").await?;
    let prior = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state) VALUES($1,$2,'Original task','delivered')")
        .bind(prior).bind(thread).execute(pool).await?;
    let mut dispatch = holding(
        pool,
        "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
        thread,
    )
    .await?;
    let retry = retry_call(state, &owner, thread, prior, "retry-work-busy");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // As `withdraw_if_stopped` after the send.
    let work = tokio::time::timeout(
        BOUND,
        sqlx::query("SELECT 1 FROM team_work WHERE thread_id=$1 FOR UPDATE")
            .bind(thread)
            .execute(&mut *dispatch),
    )
    .await;
    assert!(
        matches!(work, Ok(Ok(_))),
        "the dispatch gets the work row: {work:?}"
    );
    refused_busy(retry).await?;
    dispatch.rollback().await?;
    retry_kept_nothing(state, pool, thread, "retry-work-busy", 0).await?;
    settle(pool, thread).await
}

/// A member opening a preview while a dispatch sends to its thread: resolving it holds
/// the organization row and waits for the environment row the dispatch holds. It is
/// refused as busy within the bound, which the open page waits through, never as a
/// preview that does not exist, and the send gets the organization row meanwhile.
pub(super) async fn preview_meets_a_sending_dispatch(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (thread, _) = placed(pool, scope, "running").await?;
    let dispatch = holding(
        pool,
        "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
        thread,
    )
    .await?;
    let open = tokio::spawn({
        let state = state.clone();
        async move { crate::team_work::preview::resolve(&state, scope.2, thread, 3000).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let send = send_takes_organization(pool, scope.0).await?;
    refused_busy(open).await?;
    send.rollback().await?;
    dispatch.rollback().await?;
    settle(pool, thread).await
}

/// The delivery agent listing its thread's repositories while a follow-up dispatch sends
/// to the same thread: `team.source.list` holds the organization row and waits for the
/// environment row. It is refused as busy within the bound, and the send goes on.
pub(super) async fn source_meets_a_sending_dispatch(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (thread, binding) = placed(pool, scope, "running").await?;
    let conversation: Uuid =
        sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    let agent = crate::intelligence::ExecutionContext {
        organization_id: scope.0,
        actor_id: scope.2,
        initiating_actor_id: scope.2,
        conversation_id: Some(conversation),
        audience: vec![scope.2],
        project_id: Some(scope.1),
        resource_id: Some(thread),
        policy_revision: 0,
        external_grant_id: Some(scope.3),
        capabilities: vec![],
    };
    let dispatch = holding(
        pool,
        "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
        thread,
    )
    .await?;
    let list = tokio::spawn({
        let state = state.clone();
        async move {
            crate::team_work::native(
                &state,
                &agent,
                "team.source.list",
                json!({"_minionBinding":binding}),
            )
            .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let send = send_takes_organization(pool, scope.0).await?;
    refused_busy(list).await?;
    send.rollback().await?;
    dispatch.rollback().await?;
    settle(pool, thread).await
}

/// Chief's `team.message` to a thread whose environment was lost, while the owner's
/// activation (or a dispatch) holds the environment and then needs the work row: the
/// message holds the work row and waits for the environment row. PostgreSQL ends the
/// message, which waited first, and Chief is told the thread is busy, not a 500.
pub(super) async fn chief_message_and_dispatch_meet_on_the_work_row(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (thread, _) = placed(pool, scope, "running").await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='lost' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let mut chief =
        crate::intelligence::browser_context(state, scope.2, scope.0, Some(scope.1)).await?;
    chief.conversation_id = Some(Uuid::new_v4());
    chief.external_grant_id = Some(scope.3);
    let mut holder = holding(
        pool,
        "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
        thread,
    )
    .await?;
    let message = tokio::spawn({
        let state = state.clone();
        let args = json!({"threadId":thread,"operationId":"chief-busy","message":"Also cover the empty cart."});
        async move { crate::team_work::message_native(&state, &chief, &args).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let work = tokio::time::timeout(
        BOUND,
        sqlx::query("SELECT 1 FROM team_work WHERE thread_id=$1 FOR UPDATE")
            .bind(thread)
            .execute(&mut *holder),
    )
    .await;
    assert!(
        matches!(work, Ok(Ok(_))),
        "the holder gets the work row: {work:?}"
    );
    refused_busy(message).await?;
    holder.rollback().await?;
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='queued'",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(queued, 0, "a refused message keeps nothing");
    settle(pool, thread).await
}

pub(super) async fn coding_safety(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    for writing in [
        "running",
        "uncertain_launch",
        "exited_unobserved",
        "cancel_failed",
    ] {
        for (generation, checkpoint, expired) in [
            (2_i64, None, false),
            (2, Some(false), false),
            (2, Some(true), true),
            (2, None, true),
            (2, Some(false), true),
            (1, None, false),
        ] {
            let (thread, _) = placed(pool, scope, "failed").await?;
            sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'idle-writing','claude',1,$2,$3,$4)")
                .bind(thread).bind(writing).bind(generation).bind(scope.2).execute(pool).await?;
            if expired {
                sqlx::query("UPDATE team_coding_attempts SET updated_at=now()-interval '2 hours',progressed_at=now()-interval '2 hours' WHERE thread_id=$1")
                    .bind(thread).execute(pool).await?;
            }
            if let Some(recent) = checkpoint {
                sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at,progressed_at) VALUES($1,$2,$3,1,1,2,$4,'[]',CASE WHEN $5 THEN now() ELSE now()-interval '2 hours' END,CASE WHEN $5 THEN now() ELSE now()-interval '2 hours' END)")
                    .bind(Uuid::new_v4()).bind(thread).bind("d".repeat(64)).bind(thread.to_string()).bind(recent).execute(pool).await?;
            }
            while idle_one(state).await? {}
            assert_eq!(
                desired_of(state, thread).await?,
                if (generation == 2 && !expired) || checkpoint == Some(true) {
                    wants("run", "active")
                } else {
                    wants("run", "suspend_requested")
                },
                "{writing}: fresh current-generation coding or checkpoint protects; expired or old-generation coding alone does not"
            );
        }
    }

    // Out-of-order callbacks cannot renew an expired observation after a terminal
    // state, but their operation IDs still acquire immutable attempt identities.
    let (thread, binding) = placed(pool, scope, "failed").await?;
    let (live, _) = active(state, binding).await?;
    for terminal in ["idle", "failed", "cancelled", "interrupted"] {
        let mut tx = pool.begin().await?;
        record_coding(
            &mut tx,
            &live,
            &json!({"attemptId":terminal,"harness":"claude","turn":2,"state":terminal,"generation":2}),
        )
        .await?;
        tx.commit().await?;
        sqlx::query("UPDATE team_coding_attempts SET updated_at=now()-interval '2 hours',progressed_at=now()-interval '2 hours' WHERE thread_id=$1 AND attempt_id=$2")
            .bind(thread).bind(terminal).execute(pool).await?;
        for (turn, observation) in [
            (2, "running"),
            (2, "uncertain_launch"),
            (2, "exited_unobserved"),
            (2, "cancel_failed"),
            (1, "failed"),
        ] {
            let mut tx = pool.begin().await?;
            record_coding(
                &mut tx,
                &live,
                &json!({"attemptId":terminal,"harness":"claude","turn":turn,"state":observation,"generation":2,"operationId":format!("delayed-{terminal}-{observation}")}),
            )
            .await?;
            tx.commit().await?;
        }
        let observed: (i32, String, bool, i64) = sqlx::query_as("SELECT turn,state,updated_at<now()-interval '70 minutes',(SELECT count(*) FROM team_coding_operations o WHERE o.thread_id=c.thread_id AND o.attempt_id=c.attempt_id) FROM team_coding_attempts c WHERE thread_id=$1 AND attempt_id=$2")
            .bind(thread).bind(terminal).fetch_one(pool).await?;
        assert_eq!(observed, (2, terminal.into(), true, 5));
        let mut tx = pool.begin().await?;
        record_coding(
            &mut tx,
            &live,
            &json!({"attemptId":terminal,"harness":"claude","turn":3,"state":"running","generation":2}),
        )
        .await?;
        tx.commit().await?;
        let observed: (i32, String, bool) = sqlx::query_as("SELECT turn,state,updated_at>now()-interval '70 minutes' FROM team_coding_attempts WHERE thread_id=$1 AND attempt_id=$2")
            .bind(thread).bind(terminal).fetch_one(pool).await?;
        assert_eq!(observed, (3, "running".into(), true));
    }

    // Coding that appears after the idle decision still prevents acknowledgement.
    let (thread, binding) = placed(pool, scope, "failed").await?;
    assert!(idle_one(state).await?);
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let (live, _) = active(state, binding).await?;
    let mut tx = pool.begin().await?;
    record_coding(
        &mut tx,
        &live,
        &json!({"attemptId":"ack-writing","harness":"claude","turn":1,"state":"running","generation":2}),
    )
    .await?;
    tx.commit().await?;
    let ack = json!({"action":"acknowledge","threadId":thread,"generation":2});
    assert!(matches!(
        lifecycle_action(state, &ack).await,
        Err(AppError::Conflict(_))
    ));
    assert!(
        active(state, binding).await.is_ok(),
        "racing coding cannot lose its binding"
    );
    sqlx::query(
        "UPDATE team_coding_attempts SET updated_at=now()-interval '2 hours',progressed_at=now()-interval '2 hours' WHERE thread_id=$1",
    )
    .bind(thread)
    .execute(pool)
    .await?;
    // A checkpoint racing the idle decision independently renews the protection
    // for an unresolved attempt, even if its last coding observation is old.
    sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories) VALUES($1,$2,$3,1,1,2,$4,'[]')")
        .bind(Uuid::new_v4()).bind(thread).bind("e".repeat(64)).bind(thread.to_string()).execute(pool).await?;
    assert!(matches!(
        lifecycle_action(state, &ack).await,
        Err(AppError::Conflict(_))
    ));
    assert!(
        active(state, binding).await.is_ok(),
        "a recent checkpoint cannot lose its binding"
    );
    sqlx::query(
        "UPDATE team_code_checkpoints SET created_at=now()-interval '2 hours',progressed_at=now()-interval '2 hours' WHERE thread_id=$1",
    )
    .bind(thread)
    .execute(pool)
    .await?;
    lifecycle_action(state, &ack).await?;
    let coding: String =
        sqlx::query_scalar("SELECT state FROM team_coding_attempts WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        coding, "running",
        "expired lease is not a terminal observation"
    );
    lifecycle_action(state, &json!({"action":"stopped","threadId":thread,"generation":2,"sandboxId":thread.to_string()})).await?;
    let coding: String =
        sqlx::query_scalar("SELECT state FROM team_coding_attempts WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        coding, "interrupted",
        "confirmed stop closes unresolved coding"
    );
    Ok(())
}

pub(super) async fn checkpoint_during_pending(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (thread, binding) = placed(pool, scope, "failed").await?;
    assert!(idle_one(state).await?);
    let (live, _) = active(state, binding).await?;
    let mut tx = pool.begin().await?;
    assert!(
        request_suspension(
            &mut tx,
            &live,
            &json!({"operationId":"runtime-without-draft","generation":2})
        )
        .await
        .is_err(),
        "runtime requests still require a real checkpoint"
    );
    tx.rollback().await?;
    let checkpoint = "a".repeat(64);
    let mut tx = pool.begin().await?;
    request_suspension(
        &mut tx,
        &live,
        &json!({"operationId":"runtime-saved-draft","generation":2,"draftCheckpoint":checkpoint}),
    )
    .await?;
    tx.commit().await?;
    assert_eq!(receipt_count(pool, thread).await?, 1);
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    lifecycle_action(
        state,
        &json!({"action":"acknowledge","threadId":thread,"generation":2}),
    )
    .await?;
    let result = lifecycle_action(state, &json!({"action":"stopped","threadId":thread,"generation":2,"sandboxId":thread.to_string()})).await?;
    assert_eq!(result["draftCheckpoint"], checkpoint);
    let reason: String =
        sqlx::query_scalar("SELECT revoke_reason FROM team_delivery_bindings WHERE id=$1")
            .bind(binding)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        reason, "suspension_acknowledged",
        "a real runtime checkpoint uses the normal receipt handshake"
    );
    Ok(())
}

pub(super) async fn message_during_stop(
    state: &AppState,
    pool: &PgPool,
    scope: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (thread, _) = placed(pool, scope, "running").await?;
    assert!(idle_one(state).await?);
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    lifecycle_action(
        state,
        &json!({"action":"acknowledge","threadId":thread,"generation":2}),
    )
    .await?;
    let owner = Grant {
        id: scope.3,
        actor_id: scope.2,
        org_id: scope.0,
        project_id: scope.1,
        client_id: "other".into(),
    };
    external(state, &owner, "team.message", &json!({"threadId":thread,"operationId":"message-during-disk-stop","message":"Continue in the same sandbox."})).await?;
    let mut tx = pool.begin().await?;
    assert!(!admission_ready(&mut tx, thread).await?);
    tx.commit().await?;
    assert_eq!(
        desired_of(state, thread).await?,
        wants("stop", "suspending")
    );
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='queued'",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        queued, 1,
        "the stopping generation never consumes the message"
    );
    lifecycle_action(state, &json!({"action":"stopped","threadId":thread,"generation":2,"sandboxId":thread.to_string()})).await?;
    let mut tx = pool.begin().await?;
    assert!(!admission_ready(&mut tx, thread).await?);
    tx.commit().await?;
    assert_eq!(desired_of(state, thread).await?, wants("run", "suspended"));
    lifecycle_action(state, &json!({"action":"activate","threadId":thread,"generation":3,"sandboxId":thread.to_string(),"sandboxName":"tm-disk-idle","routeUrl":"http://127.0.0.1:18871/sandboxes/tm-disk-idle/"})).await?;
    lifecycle_action(
        state,
        &json!({"action":"ready","threadId":thread,"generation":3}),
    )
    .await?;
    let mut tx = pool.begin().await?;
    assert!(admission_ready(&mut tx, thread).await?);
    delivered(&mut tx, thread).await?;
    tx.commit().await?;
    assert_eq!(desired_of(state, thread).await?, wants("run", "active"));
    Ok(())
}
