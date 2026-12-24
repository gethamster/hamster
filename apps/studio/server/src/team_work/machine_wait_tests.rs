//! The owner's report that a thread waits for a free machine shows on the thread while it is
//! repeated, and says nothing about another generation or phase.
use super::given_up_tests::lost_thread;
use super::*;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_wait_for_a_free_machine_is_said_while_the_owner_repeats_it()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("team_work_machine_wait", exercise).await
}

/// What the thread's attention says it waits for, and whether that is a machine.
async fn waits(pool: &sqlx::PgPool, actor: Uuid, thread: Uuid) -> anyhow::Result<(String, bool)> {
    let mut conn = pool.acquire().await?;
    let (mut attention, _) =
        crate::team_work::attention::projections_in_tx(&mut conn, &[thread], actor).await?;
    let waiting = attention.remove(&thread).expect("team work")["waitingFor"].take();
    Ok((
        waiting["message"].as_str().unwrap_or_default().to_owned(),
        waiting["waitsForMachine"] == true,
    ))
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, actor, thread) = lost_thread(&pool).await?;
    sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
        .bind(actor)
        .execute(&pool)
        .await?;
    let lost_at = || {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT updated_at FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(&pool)
    };
    let before = lost_at().await?;
    let report = |generation: i64, phase: &'static str, waits: Value| {
        let state = state.clone();
        async move {
            let body = json!({"action":"machine_wait","threadId":thread,"generation":generation,
                "phase":phase,"waits":waits});
            lifecycle_action(&state, &body).await
        }
    };
    assert!(!waits(&pool, actor, thread).await?.1);

    // What the owner saw is over: another generation, or a phase that waits for nothing.
    for (generation, phase) in [(3, "lost"), (4, "suspended"), (4, "active")] {
        let recorded = report(generation, phase, json!("kept")).await?;
        assert_eq!(recorded["recorded"], false, "{generation} {phase}");
    }
    assert!(!waits(&pool, actor, thread).await?.1);

    assert_eq!(report(4, "lost", json!("kept")).await?["recorded"], true);
    let (message, machine) = waits(&pool, actor, thread).await?;
    assert!(
        machine && message.contains("It keeps its files"),
        "{message}"
    );
    // A word of a later owner promises no files.
    report(4, "lost", json!("borrowed")).await?;
    let (message, machine) = waits(&pool, actor, thread).await?;
    assert!(machine && !message.contains("files"), "{message}");
    assert_eq!(lost_at().await?, before, "a loss keeps its time");

    // Nobody repeats it: the owner restarted, or an older one took over.
    sqlx::query("UPDATE team_delivery_environments SET machine_wait_at=now()-interval '3 minutes' WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    assert!(!waits(&pool, actor, thread).await?.1);

    // The owner says that it is over.
    report(4, "lost", json!("kept")).await?;
    assert!(waits(&pool, actor, thread).await?.1);
    assert_eq!(report(4, "lost", Value::Null).await?["recorded"], true);
    assert!(!waits(&pool, actor, thread).await?.1);
    Ok(())
}
