//! Threads whose work a recorded merge ends or leaves alone, shared by the GitHub and Our
//! Git approval tests (`team_work::end_merged_in_tx`).
use serde_json::{Value, json};
use uuid::Uuid;

/// A thread of `project` whose work is in `lifecycle`, running its checks in a sandbox
/// whose binding is active, with a message queued for its agent.
pub(super) async fn working_thread(
    pool: &sqlx::PgPool,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    lifecycle: &str,
) -> anyhow::Result<Uuid> {
    let (thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(json!({"title":"Fix login"})).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Fix login','Fix login')")
        .bind(thread).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(org).bind(project).bind(thread).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'merge-'||$3::text)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'fixture','Merge',now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress) VALUES($1,$2,$3,$4,$5,$6,'merge-start',repeat('a',64),$7,'Running its checks')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).bind(lifecycle).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-merge')")
        .bind(thread).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'tm-merge','http://127.0.0.1:1/')")
        .bind(Uuid::new_v4()).bind(thread).bind(thread.to_string()).execute(pool).await?;
    sqlx::query(
        "INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'Fix the login button')",
    )
    .bind(Uuid::new_v4())
    .bind(thread)
    .execute(pool)
    .await?;
    Ok(thread)
}

/// A thread's work, its queued message and its binding as stored, when it last changed
/// (the events sweep re-reads threads by it), and its attention.
pub(super) async fn work_of(
    pool: &sqlx::PgPool,
    actor: Uuid,
    thread: Uuid,
) -> anyhow::Result<Value> {
    let mut stored: Value = sqlx::query_scalar("SELECT jsonb_build_object('state',w.state,'progress',w.progress,'delivery',(SELECT d.state||'/'||COALESCE(d.failure_code,'') FROM team_deliveries d WHERE d.thread_id=w.thread_id),'binding',(SELECT b.state||'/'||COALESCE(b.revoke_reason,'') FROM team_delivery_bindings b WHERE b.thread_id=w.thread_id)) FROM team_work w WHERE w.thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    let mut conn = pool.acquire().await?;
    stored["attention"] =
        crate::team_work::attention::projections_in_tx(&mut conn, &[thread], actor)
            .await?
            .0
            .remove(&thread)
            .expect("team work");
    Ok(stored)
}

/// When the thread's work last changed: an untouched thread gives the events sweep nothing.
pub(super) async fn changed_at(
    pool: &sqlx::PgPool,
    thread: Uuid,
) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    Ok(
        sqlx::query_scalar("SELECT updated_at FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?,
    )
}
