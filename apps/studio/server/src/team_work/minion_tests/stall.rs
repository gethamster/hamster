//! A running thread that shows no sign of work is reported lost so its environment is
//! restarted, and is handed to a person once restarts did not help.
use super::*;
use crate::team_work::stall::{self, Silence};

/// A running thread whose generation 1 became active `minutes` ago.
async fn running(
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    minutes: i32,
) -> anyhow::Result<(Uuid, Uuid)> {
    let thread = bare_thread(pool, ids, "running").await?;
    let sandbox = format!("stall-{thread}");
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,updated_at) VALUES($1,'openshell','active',1,$2,$2,now()-make_interval(mins=>$3))")
        .bind(thread).bind(&sandbox).bind(minutes).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,created_at) VALUES($1,$2,1,$3,$3,'http://owner/thread/',now()-make_interval(mins=>$4))")
        .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).bind(minutes).execute(pool).await?;
    let conversation =
        sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    Ok((thread, conversation))
}

async fn phase(pool: &PgPool, thread: Uuid) -> anyhow::Result<(String, Option<String>)> {
    Ok(sqlx::query_as(
        "SELECT phase,lost_reason FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_silent_running_thread_is_recovered_then_handed_to_a_person() -> anyhow::Result<()>
{
    let url = std::env::var("TEST_DATABASE_URL")?;
    let scratch = studio_db::test_util::TestSchema::create("team_stall", 4).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        let state = workspace_test_state(&pool, url).await?;
        let (actor, project, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Stall contract')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Stall','stall')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
            .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        silent_turns(&state, &pool, (org, project, actor, grant)).await
    }
    .await;
    scratch.drop().await?;
    result
}

async fn silent_turns(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    // A generation that started inside the limit is left to work.
    let (thread, conversation) = running(pool, ids, 44).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Working
    );
    assert_eq!(phase(pool, thread).await?.0, "active");

    // An old generation with a recent event is working: a long turn is not a silent one.
    let (thread, conversation) = running(pool, ids, 300).await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'minion-session')")
        .bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event,recorded_at) VALUES($1,1,0,'{\"type\":\"turn.started\"}',now()-interval '10 minutes')")
        .bind(conversation).execute(pool).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Working
    );

    // The same thread with nothing for longer than the limit is reported lost with the
    // reason its recovery notice shows; its key is revoked so the owner restarts it.
    sqlx::query("UPDATE conversation_events SET recorded_at=now()-interval '46 minutes' WHERE conversation_id=$1")
        .bind(conversation).execute(pool).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    assert_eq!(
        phase(pool, thread).await?,
        ("lost".to_owned(), Some(stall::REASON.to_owned()))
    );
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_delivery_bindings WHERE thread_id=$1 AND state='active'",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(active, 0);
    assert_eq!(
        desired_of(state, thread).await?,
        wants("run", "lost"),
        "the owner brings up the next generation"
    );
    // A recovering thread is not reported again.
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Working
    );

    // A thread hung for long has been asked to suspend, and every quiescence look
    // rewrites its environment row. That row then says nothing about work: the thread
    // is silent by its other signs, and it is recovered all the same.
    let (thread, conversation) = running(pool, ids, 300).await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='suspend_requested',updated_at=now() WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    assert_eq!(phase(pool, thread).await?.0, "lost");

    // Silent again after every restart: a person is asked, and nothing is restarted.
    let (thread, conversation) = running(pool, ids, 46).await?;
    restarted(pool, thread, stall::REASON, 1).await?;
    let Silence::Exhausted(progress) = stall::check(state, thread, conversation).await? else {
        anyhow::bail!("a thread out of restarts is handed to a person");
    };
    assert!(progress.contains("Start a new thread"), "{progress}");
    assert_eq!(phase(pool, thread).await?.0, "active");

    // Restarts for another reason, or from before the window, do not count.
    let (thread, conversation) = running(pool, ids, 46).await?;
    restarted(pool, thread, "sandbox deleted", 1).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    let (thread, conversation) = running(pool, ids, 46).await?;
    restarted(pool, thread, stall::REASON, 7).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    Ok(())
}

/// As many recoveries of `thread` as the limit allows, each for `reason`, `hours` ago.
async fn restarted(pool: &PgPool, thread: Uuid, reason: &str, hours: i32) -> anyhow::Result<()> {
    for generation in 1..=stall::RECOVERIES {
        sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,sandbox_id,restarted,lost_reason,lost_at,capture_bound_seconds,within_bound) VALUES($1,$2,$2-1,'stall',true,$3,now()-make_interval(hours=>$4),120,false)")
            .bind(thread).bind(generation).bind(reason).bind(hours).execute(pool).await?;
    }
    Ok(())
}
