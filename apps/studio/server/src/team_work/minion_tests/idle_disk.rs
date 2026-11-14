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
