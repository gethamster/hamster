use super::*;

type Turn = (
    i64,
    i64,
    chrono::DateTime<chrono::Utc>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
);

async fn turns(pool: &PgPool, thread: Uuid) -> anyhow::Result<Vec<Turn>> {
    Ok(sqlx::query_as("SELECT turn,generation,started_at,last_seen_at,ended_at,final_state FROM team_coding_turns WHERE thread_id=$1 ORDER BY turn,generation")
        .bind(thread).fetch_all(pool).await?)
}

async fn report(pool: &PgPool, binding: &Binding, turn: i32, state: &str) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    record_coding(
        &mut tx,
        binding,
        &json!({"attemptId":"att-turns","harness":"claude","nativeSessionId":"s-turns",
            "turn":turn,"state":state,"generation":binding.generation}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn bind(pool: &PgPool, binding: &Binding) -> anyhow::Result<()> {
    sqlx::query("UPDATE team_delivery_bindings SET state='revoked',revoked_at=now(),revoke_reason='replaced' WHERE thread_id=$1 AND state='active'")
        .bind(binding.thread).execute(pool).await?;
    sqlx::query(
        "UPDATE team_delivery_environments SET generation=$2,updated_at=now() WHERE thread_id=$1",
    )
    .bind(binding.thread)
    .bind(binding.generation)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,$3,$4,$5,'http://127.0.0.1:1/','{3000}')")
        .bind(binding.id).bind(binding.thread).bind(binding.generation).bind(&binding.sandbox_id).bind(&binding.sandbox_name)
        .execute(pool).await?;
    Ok(())
}

/// Two turns in two sandbox generations each keep their own start and end, while the
/// attempt row keeps only the latest; a stop ends the open turn as interrupted.
pub(super) async fn kept_per_generation(
    state: &AppState,
    pool: &PgPool,
    (org, project, actor, grant): (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
    let conversation: Uuid =
        sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    let sandbox = thread.to_string();
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-turns')")
        .bind(thread).bind(&sandbox).execute(pool).await?;
    let at = |generation| Binding {
        id: Uuid::new_v4(),
        thread,
        conversation,
        org,
        actor,
        grant,
        generation,
        sandbox_id: sandbox.clone(),
        sandbox_name: "tm-turns".into(),
    };
    let first = at(1);
    bind(pool, &first).await?;
    report(pool, &first, 1, "running").await?;
    report(pool, &first, 1, "running").await?;
    report(pool, &first, 1, "idle").await?;
    let ended = turns(pool, thread).await?;
    assert_eq!(ended.len(), 1);
    let (_, _, started, seen, end, ref fin) = ended[0];
    assert!(
        started < seen,
        "a later report moves only the last seen time"
    );
    assert!(end.is_some_and(|e| e >= seen));
    assert_eq!(fin.as_deref(), Some("idle"));
    report(pool, &first, 1, "idle").await?;
    assert_eq!(
        turns(pool, thread).await?,
        ended,
        "a replayed end changes nothing"
    );

    let second = at(2);
    bind(pool, &second).await?;
    report(pool, &second, 2, "running").await?;
    report(pool, &second, 2, "running").await?;
    let both = turns(pool, thread).await?;
    assert_eq!(both.len(), 2, "one row per turn and generation: {both:?}");
    assert_eq!(
        both[0], ended[0],
        "the first generation's turn keeps its times"
    );
    let (turn, generation, started2, seen2, end2, _) = both[1];
    assert_eq!((turn, generation), (2, 2));
    assert!(started2 > end.unwrap_or(started2) && seen2 > started2 && end2.is_none());
    let attempt: (i32, i64, String) =
        sqlx::query_as("SELECT turn,generation,state FROM team_coding_attempts WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        attempt,
        (2, 2, "running".into()),
        "the attempt row is as before"
    );

    // The second generation stops while its turn still runs: past the stop's grace,
    // the owner acknowledges and reports the sandbox stopped.
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced',stop_requested_at=now()-interval '1 hour' WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    lifecycle_action(
        state,
        &json!({"action":"acknowledge","threadId":thread,"generation":2}),
    )
    .await?;
    lifecycle_action(
        state,
        &json!({"action":"stopped","threadId":thread,"generation":2,"sandboxId":sandbox}),
    )
    .await?;
    let stopped = turns(pool, thread).await?;
    assert_eq!(stopped[0], ended[0]);
    let (_, _, started3, seen3, end3, ref fin3) = stopped[1];
    assert_eq!((started3, seen3), (started2, seen2));
    assert!(
        end3.is_some_and(|e| e > seen2),
        "the stop ends the open turn"
    );
    assert_eq!(fin3.as_deref(), Some("interrupted"));
    let attempt: String =
        sqlx::query_scalar("SELECT state FROM team_coding_attempts WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!(attempt, "interrupted");
    Ok(())
}
