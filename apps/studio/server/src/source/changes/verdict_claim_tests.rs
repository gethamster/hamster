//! Two claims of a sandbox at once are given one Verdict check, never one each.
use super::super::super::verdict_refresh;
use super::Fixture;
use crate::intelligence::ExecutionContext;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

/// The advisory lock the first claim waits for once it has chosen its check.
const CHOSEN: i64 = 7_300_221;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_two_claims_at_once_are_given_one_verdict_check() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_two_claims", two_claims).await
}

/// A completed delivery with two changes whose Verdict checks wait, its serving sandbox's
/// binding, and the context that sandbox claims with.
async fn claimable(pool: &sqlx::PgPool) -> anyhow::Result<(Fixture, Uuid, Uuid, ExecutionContext)> {
    // SAFETY: the test runs alone.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(64));
    }
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, head) = fixture.thread("claims.md").await?;
    let changes = [
        fixture.submit(thread, &head, "pending").await?,
        fixture.submit(thread, &head, "pending").await?,
    ];
    fixture.frozen(thread, &"a".repeat(64)).await?;
    for change in changes {
        let mut tx = pool.begin().await?;
        let queued = verdict_refresh::queue_current(&mut tx, change, false).await?;
        anyhow::ensure!(queued == verdict_refresh::Queued::Waits);
        tx.commit().await?;
    }
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'refresh','http://127.0.0.1:1/')")
        .bind(binding).bind(thread).bind(thread.to_string()).execute(pool).await?;
    let (conversation, grant): (Uuid, Uuid) =
        sqlx::query_as("SELECT conversation_id,grant_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    sqlx::query("UPDATE agent_connections SET token_hash=$2 WHERE id=$1")
        .bind(grant)
        .bind(grant.to_string())
        .execute(pool)
        .await?;
    let context = ExecutionContext {
        conversation_id: Some(conversation),
        external_grant_id: Some(grant),
        ..crate::intelligence::browser_context(
            &fixture.state,
            fixture.actor,
            fixture.org,
            Some(thread),
        )
        .await?
    };
    Ok((fixture, thread, binding, context))
}

async fn two_claims(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (fixture, _, binding, context) = claimable(&pool).await?;

    // The first claim stops with its check chosen and not committed, so the second is sure to
    // arrive in between.
    sqlx::query(&format!(
        "CREATE FUNCTION hold_claim() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN PERFORM pg_advisory_xact_lock({CHOSEN}); RETURN NEW; END $$"
    ))
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TRIGGER hold_claim BEFORE UPDATE ON verdict_refresh_jobs FOR EACH ROW \
         WHEN (NEW.running_head IS NOT NULL) EXECUTE FUNCTION hold_claim()",
    )
    .execute(&pool)
    .await?;
    let mut held = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CHOSEN)
        .execute(&mut *held)
        .await?;
    let claim = || {
        let (state, context) = (fixture.state.clone(), context.clone());
        tokio::spawn(async move {
            crate::team_work::native(
                &state,
                &context,
                "team.verdict_refresh.claim",
                json!({"_minionBinding":binding}),
            )
            .await
        })
    };
    let first = claim();
    waiting(&pool, 1).await?;
    let second = claim();
    waiting(&pool, 2).await?;
    held.commit().await?;

    let first = first.await??;
    let second = second.await??;
    assert!(first["job"]["attemptId"].is_string(), "{first}");
    assert!(first["job"]["replay"].is_null(), "{first}");
    assert_eq!(second["job"]["replay"], true, "{second}");
    for field in ["submissionId", "attemptId", "head", "freeze"] {
        assert_eq!(second["job"][field], first["job"][field], "{field}");
    }
    let running: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM verdict_refresh_jobs WHERE running_binding IS NOT NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(running, 1, "the other check waits for the next claim");
    fixture.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_claim_finds_no_check_while_its_environment_is_held() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_held_claim", held_environment).await
}

/// The environment is held as a message being sent holds it. The waiting checks stay as they
/// are and the next claim is given one; a sandbox that no longer serves is still refused.
async fn held_environment(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (fixture, thread, binding, context) = claimable(&pool).await?;
    let claim = || {
        let (state, context) = (fixture.state.clone(), context.clone());
        let claimed = tokio::spawn(async move {
            crate::team_work::native(
                &state,
                &context,
                "team.verdict_refresh.claim",
                json!({"_minionBinding":binding}),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(10), claimed)
    };
    // A sandbox that just woke asks before its owner reports it ready.
    let phase = async |phase: &str| {
        sqlx::query("UPDATE team_delivery_environments SET phase=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(phase)
            .execute(&pool)
            .await
    };
    phase("starting").await?;
    assert_eq!(claim().await???, json!({"job":null}));
    phase("active").await?;

    let mut held = pool.begin().await?;
    assert!(crate::team_work::minion::admission_ready(&mut held, thread).await?);
    let first = claim().await;
    held.commit().await?;
    let first = first.map_err(|_| anyhow::anyhow!("the claim waited for the environment"))???;
    assert_eq!(first, json!({"job":null}));
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM verdict_refresh_jobs WHERE running_binding IS NULL AND failure IS NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(waiting, 2, "no check is lost");

    let next = claim().await???;
    assert!(next["job"]["attemptId"].is_string(), "{next}");

    sqlx::query(
        "UPDATE team_delivery_environments SET phase='suspend_requested' WHERE thread_id=$1",
    )
    .bind(thread)
    .execute(&pool)
    .await?;
    let gone = claim().await??;
    assert!(
        matches!(gone, Err(crate::error::AppError::Forbidden)),
        "{gone:?}"
    );
    fixture.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL and STUDIO_SANDBOX_ACCESS_TENANT=fixture; run alone"]
async fn postgres_a_refused_sandbox_blames_nobody_who_can_read() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_refused", refused_sandbox).await
}

/// The repository refuses both checks. The first time the person who started the work can
/// read it, and the second time not any more.
async fn refused_sandbox(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (fixture, _, binding, context) = claimable(&pool).await?;
    let call = |operation: &'static str, mut args: serde_json::Value| {
        let (state, context) = (fixture.state.clone(), context.clone());
        args["_minionBinding"] = json!(binding);
        async move { crate::team_work::native(&state, &context, operation, args).await }
    };
    let refused = async || -> anyhow::Result<String> {
        let job = call("team.verdict_refresh.claim", json!({})).await?["job"].clone();
        call(
            "team.verdict_refresh.complete",
            json!({"submissionId":job["submissionId"],"attemptId":job["attemptId"],
                "failure":"checkout","cause":"access"}),
        )
        .await?;
        let id: Uuid = serde_json::from_value(job["submissionId"].clone())?;
        let why: Option<String> =
            sqlx::query_scalar("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?;
        Ok(why.unwrap_or_default())
    };

    let why = refused().await?;
    assert!(why.contains("had no sign-in for the repository"), "{why}");
    assert!(why.contains("a fault in Hamster"), "{why}");
    let starter = "The person who started this work can read the repository.";
    assert!(why.contains(starter), "{why}");
    assert!(!why.contains("Check that"), "{why}");

    sqlx::query("UPDATE authz_grants SET effect='deny' WHERE role_id=(SELECT id FROM authz_roles WHERE name='Git fixture')")
        .execute(&pool)
        .await?;
    let why = refused().await?;
    assert!(
        why.contains("was refused access to the repository"),
        "{why}"
    );
    assert!(why.contains("Check that"), "{why}");
    assert!(!why.contains("a fault in Hamster"), "{why}");
    fixture.server.abort();
    Ok(())
}

/// Until `sessions` of this database wait for a lock.
async fn waiting(pool: &sqlx::PgPool, sessions: i64) -> anyhow::Result<()> {
    for _ in 0..500 {
        let now: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname=current_database() AND wait_event_type='Lock'",
        )
        .fetch_one(pool)
        .await?;
        if now >= sessions {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    anyhow::bail!("{sessions} claims never waited at once")
}
