//! PostgreSQL contract: a message a dispatch holds while its thread's work ends is withdrawn
//! with the end's own cause.
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_held_message_names_the_cause_that_ended_its_work() -> anyhow::Result<()> {
    studio_db::test_util::isolated("merge_race", exercise).await
}

/// A running thread of `project` with one queued message, which this returns too.
async fn working(
    pool: &PgPool,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> anyhow::Result<(Uuid, Uuid)> {
    let (thread, conversation, grant, delivery) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Fix login','Fix login')")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(org).bind(project).bind(thread).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'race-'||$3::text)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'fixture','Race',now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress) VALUES($1,$2,$3,$4,$5,$6,'race-'||$1::text,repeat('a',64),'running','Running its checks')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(pool).await?;
    sqlx::query(
        "INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'Fix the login button')",
    )
    .bind(delivery)
    .bind(thread)
    .execute(pool)
    .await?;
    Ok((thread, delivery))
}

async fn failure_code(pool: &PgPool, delivery: Uuid) -> anyhow::Result<(String, Option<String>)> {
    Ok(
        sqlx::query_as("SELECT state,failure_code FROM team_deliveries WHERE id=$1")
            .bind(delivery)
            .fetch_one(pool)
            .await?,
    )
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Race','race')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;

    // A merge ends the work while a dispatch holds its message: the merge skips it, and the
    // dispatch withdraws it as the merge's, not as a member's stop.
    let (merged, held) = working(&pool, actor, org, project).await?;
    let branch = format!("system/{}-fix-login", &merged.to_string()[..8]);
    let mut dispatch = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_deliveries WHERE id=$1 FOR UPDATE")
        .bind(held)
        .execute(&mut *dispatch)
        .await?;
    let mut merge = pool.begin().await?;
    sqlx::query("INSERT INTO source_review_operations(id,project_id,actor_id,change_id,head_sha,base_sha,merge_method,stage,merge_sha,head_ref) VALUES($1,$2,$3,'github:9:7','a','b','squash','merged','c',$4)")
        .bind(Uuid::new_v4()).bind(project).bind(actor).bind(&branch).execute(&mut *merge).await?;
    end_merged_in_tx(&mut merge, project, MergedChange::PullRequest(&branch)).await?;
    merge.commit().await?;
    assert_eq!(
        failure_code(&pool, held).await?.0,
        "queued",
        "the merge skipped it"
    );
    withdraw_if_stopped(&mut dispatch, held, merged).await?;
    dispatch.commit().await?;
    assert_eq!(
        failure_code(&pool, held).await?,
        ("withdrawn".to_owned(), Some("change_merged".to_owned()))
    );

    // A member's stop of a thread whose change Studio merged earlier is still a member's stop.
    let (stopped, held) = working(&pool, actor, org, project).await?;
    let branch = format!("system/{}-fix-login", &stopped.to_string()[..8]);
    sqlx::query("INSERT INTO source_review_operations(id,project_id,actor_id,change_id,head_sha,base_sha,merge_method,stage,merge_sha,head_ref,updated_at) VALUES($1,$2,$3,'github:9:8','a','b','squash','merged','c',$4,now()-interval '1 hour')")
        .bind(Uuid::new_v4()).bind(project).bind(actor).bind(&branch).execute(&pool).await?;
    let mut dispatch = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_deliveries WHERE id=$1 FOR UPDATE")
        .bind(held)
        .execute(&mut *dispatch)
        .await?;
    member_stop(&state, actor, org, stopped, None).await?;
    withdraw_if_stopped(&mut dispatch, held, stopped).await?;
    dispatch.commit().await?;
    assert_eq!(
        failure_code(&pool, held).await?,
        ("withdrawn".to_owned(), Some("stopped".to_owned()))
    );

    // Work that ended before `ended_by` existed has none recorded: it was a member's stop.
    let (earlier, held) = working(&pool, actor, org, project).await?;
    let mut dispatch = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_deliveries WHERE id=$1 FOR UPDATE")
        .bind(held)
        .execute(&mut *dispatch)
        .await?;
    sqlx::query("UPDATE team_work SET state='stopped',ended_by=NULL WHERE thread_id=$1")
        .bind(earlier)
        .execute(&pool)
        .await?;
    withdraw_if_stopped(&mut dispatch, held, earlier).await?;
    dispatch.commit().await?;
    assert_eq!(
        failure_code(&pool, held).await?,
        ("withdrawn".to_owned(), Some("stopped".to_owned()))
    );
    Ok(())
}
