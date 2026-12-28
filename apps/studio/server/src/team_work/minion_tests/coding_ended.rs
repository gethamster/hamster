//! The idle rule (`idle_one`) counts its hold from the later of the last recorded code change
//! and the end of the last coding turn. How long it holds stays the same.
//!
//! Foundry, 24 December 2026: a coding turn ended after more than 70 minutes without a
//! recorded code change. The idle rule stopped the thread in the same second, one second
//! before the new code was recorded, and cut the agent's own turn off ten minutes later.
use super::*;

type Ids = (Uuid, Uuid, Uuid, Uuid);

/// A serving thread in generation 1 whose work, last message and start are `minutes` old.
async fn serving(
    pool: &PgPool,
    (org, project, actor, grant): Ids,
    work: &str,
    minutes: i32,
) -> anyhow::Result<Binding> {
    let thread = bare_thread(pool, (org, project, actor, grant), work).await?;
    let conversation: Uuid = sqlx::query_scalar(
        "UPDATE team_work SET updated_at=now()-make_interval(mins=>$2) WHERE thread_id=$1 RETURNING conversation_id",
    )
    .bind(thread)
    .bind(minutes)
    .fetch_one(pool)
    .await?;
    let sandbox = format!("coding-ended-{thread}");
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,updated_at) VALUES($1,'openshell','active',1,$2,$2,now()-make_interval(mins=>$3))")
        .bind(thread).bind(&sandbox).bind(minutes).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,created_at) VALUES($1,$2,1,$3,$3,'http://owner/thread/',now()-make_interval(mins=>$4))")
        .bind(id).bind(thread).bind(&sandbox).bind(minutes).execute(pool).await?;
    Ok(Binding {
        id,
        thread,
        conversation,
        org,
        actor,
        grant,
        generation: 1,
        sandbox_id: sandbox.clone(),
        sandbox_name: sandbox,
    })
}

/// What the agent reports for coding turn 4, with `bytes` of output.
async fn coding(pool: &PgPool, thread: &Binding, state: &str, bytes: i64) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    record_coding(
        &mut tx,
        thread,
        &json!({"attemptId":"att-coding-ended","harness":"claude","nativeSessionId":"s-coding-ended",
            "turn":4,"state":state,"generation":1,"exitCode":null,"cancelled":false,
            "outputBytes":bytes}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Coding turn 4 that ran for an hour and ended `minutes` ago.
async fn coded(pool: &PgPool, thread: &Binding, minutes: i32) -> anyhow::Result<()> {
    coding(pool, thread, "running", 100).await?;
    coding(pool, thread, "idle", 200).await?;
    sqlx::query("UPDATE team_coding_turns SET started_at=now()-make_interval(mins=>$2+60),last_seen_at=now()-make_interval(mins=>$2),ended_at=now()-make_interval(mins=>$2) WHERE thread_id=$1")
        .bind(thread.thread).bind(minutes).execute(pool).await?;
    sqlx::query("UPDATE team_coding_attempts SET updated_at=now()-make_interval(mins=>$2),progressed_at=now()-make_interval(mins=>$2) WHERE thread_id=$1")
        .bind(thread.thread).bind(minutes).execute(pool).await?;
    Ok(())
}

/// Code of generation 1 recorded `minutes` ago.
async fn code_saved(pool: &PgPool, thread: &Binding, minutes: i32) -> anyhow::Result<()> {
    let digest = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at,progressed_at) VALUES($1,$2,$3,1,1,1,$4,'[]',now()-make_interval(mins=>$5),now()-make_interval(mins=>$5))")
        .bind(Uuid::new_v4()).bind(thread.thread).bind(digest).bind(&thread.sandbox_id).bind(minutes)
        .execute(pool).await?;
    Ok(())
}

/// Whether the idle rule asks `thread` to stop now.
async fn stops(state: &AppState, pool: &PgPool, thread: &Binding) -> anyhow::Result<bool> {
    while idle_one(state).await? {}
    let phase: String =
        sqlx::query_scalar("SELECT phase FROM team_delivery_environments WHERE thread_id=$1")
            .bind(thread.thread)
            .fetch_one(pool)
            .await?;
    match phase.as_str() {
        "active" => Ok(false),
        "suspend_requested" => Ok(true),
        other => anyhow::bail!("unexpected phase {other}"),
    }
}

/// Runs `test` on a fresh schema with one organization, project, member and grant.
async fn on_a_project<F, Fut>(name: &str, test: F) -> anyhow::Result<()>
where
    F: FnOnce(AppState, PgPool, Ids) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let url = std::env::var("TEST_DATABASE_URL")?;
    let scratch = studio_db::test_util::TestSchema::create(name, 4).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        let state = workspace_test_state(&pool, url).await?;
        let (actor, project, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Coding ended contract')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Turns','turns')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
            .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        test(state, pool.clone(), (org, project, actor, grant)).await
    }
    .await;
    scratch.drop().await?;
    result
}

/// The order of 24 December: the coding turn ends, the idle rule looks, and only then is the
/// code recorded.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_coding_turn_that_just_ended_holds_the_thread_until_its_code_is_saved()
-> anyhow::Result<()> {
    on_a_project("team_coding_ended", |state, pool, ids| async move {
        let thread = serving(&pool, ids, "running", 180).await?;
        code_saved(&pool, &thread, 160).await?;
        coding(&pool, &thread, "running", 100).await?;
        sqlx::query("UPDATE team_coding_turns SET started_at=now()-interval '75 minutes',last_seen_at=now()-interval '1 minute' WHERE thread_id=$1")
            .bind(thread.thread).execute(&pool).await?;
        assert!(!stops(&state, &pool, &thread).await?, "coding still writes");

        coding(&pool, &thread, "idle", 200).await?;
        assert!(
            !stops(&state, &pool, &thread).await?,
            "the turn ended this second and its code is not recorded yet"
        );
        code_saved(&pool, &thread, 0).await?;
        assert!(!stops(&state, &pool, &thread).await?, "the code is recorded");
        Ok(())
    })
    .await
}

/// The end of a coding turn holds a running thread for the usual 70 minutes and no longer.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_coding_turn_that_ended_71_minutes_ago_lets_the_thread_stop()
-> anyhow::Result<()> {
    on_a_project("team_coding_long_ended", |state, pool, ids| async move {
        for (minutes, expected) in [(69, false), (71, true)] {
            let thread = serving(&pool, ids, "running", 180).await?;
            code_saved(&pool, &thread, 160).await?;
            coded(&pool, &thread, minutes).await?;
            assert_eq!(
                stops(&state, &pool, &thread).await?,
                expected,
                "{minutes} minutes after the coding turn ended"
            );
        }
        Ok(())
    })
    .await
}

/// A thread where nothing runs stops as before: 70 minutes, or 3 and 2 when it is parked.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_really_idle_thread_stops_at_the_same_time_as_before() -> anyhow::Result<()> {
    on_a_project("team_really_idle", |state, pool, ids| async move {
        for (work, minutes, expected) in [
            ("running", 69, false),
            ("running", 71, true),
            ("waiting", 2, false),
            ("waiting", 4, true),
            ("ready", 1, false),
            ("ready", 3, true),
            ("completed", 1, false),
            ("completed", 3, true),
            ("failed", 3, true),
            ("blocked", 3, true),
        ] {
            let thread = serving(&pool, ids, work, minutes).await?;
            // Its coding ended before the work came to rest.
            code_saved(&pool, &thread, minutes + 1).await?;
            coded(&pool, &thread, minutes + 1).await?;
            assert_eq!(
                stops(&state, &pool, &thread).await?,
                expected,
                "{work} for {minutes} minutes"
            );
        }
        // A woken sandbox reports the coding turn it finds on its disk, over for long. That
        // is no coding of this generation.
        let woken = serving(&pool, ids, "ready", 3).await?;
        coding(&pool, &woken, "idle", 200).await?;
        assert!(
            stops(&state, &pool, &woken).await?,
            "an old turn holds nothing"
        );
        Ok(())
    })
    .await
}
