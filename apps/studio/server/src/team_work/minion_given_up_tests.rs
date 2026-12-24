//! The owner's report that it gave up on an environment already lost (a move or start that
//! keeps failing) is recorded, so the thread stops reading as recovering and a person's next
//! retry or message asks again (Foundry thread d69b0358, 1 Dec 2026).
use super::*;
use serde_json::json;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_lost_environment_the_owner_gave_up_on_is_recorded() -> anyhow::Result<()> {
    studio_db::test_util::isolated("team_work_given_up", exercise).await
}

/// A running thread whose sandbox was lost, and a person already asked for it back. Returns
/// the member it acts for and the thread.
pub(super) async fn lost_thread(pool: &sqlx::PgPool) -> anyhow::Result<(AppState, Uuid, Uuid)> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, thread, conversation, grant) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Given up','given-up')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Trim the index','Trim the index')")
        .bind(thread).execute(pool).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'fixture','Owner',now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).execute(pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,'minion-session','system-agent')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,lost_reason,wake_requested_at) VALUES($1,'openshell','lost',4,'tm-1','tm-index','sandbox deleted',now())")
        .bind(thread).execute(pool).await?;
    Ok((state, actor, thread))
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, thread) = lost_thread(&pool).await?;
    let check = format!("SELECT {}", given_up_sql("$1"));
    let given_up = || {
        sqlx::query_scalar::<_, bool>(&check)
            .bind(thread)
            .fetch_one(&pool)
    };
    assert!(!given_up().await?);

    // Any other loss of an environment already lost is still refused.
    let refused = lifecycle_action(
        &state,
        &json!({"action":"lost","threadId":thread,"generation":4,"reason":"sandbox deleted"}),
    )
    .await;
    assert!(matches!(refused, Err(AppError::Conflict(_))), "{refused:?}");

    let reason = "restarts stopped after 3 failed tries; last cause: the move stopped";
    let recorded = lifecycle_action(
        &state,
        &json!({"action":"lost","threadId":thread,"generation":4,"reason":reason}),
    )
    .await?;
    assert_eq!(recorded["parked"], true, "{recorded}");
    let (phase, lost, asked): (String, Option<String>, bool) = sqlx::query_as("SELECT phase,lost_reason,wake_requested_at IS NOT NULL FROM team_delivery_environments WHERE thread_id=$1")
        .bind(thread).fetch_one(&pool).await?;
    assert_eq!(
        (phase.as_str(), lost.as_deref(), asked),
        ("lost", Some(reason), false)
    );
    // Nothing runs on the thread until a person acts: its branch is no longer its turn's.
    assert!(given_up().await?);
    // The owner reads no pending retry, so it waits for the next one.
    let desired = lifecycle_action(&state, &json!({"action":"desired"})).await?;
    let environment = desired["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|env| env["threadId"] == json!(thread))
        .cloned()
        .unwrap();
    assert_eq!(
        environment["resumeRequestedAt"],
        Value::Null,
        "{environment}"
    );

    // A person's message asks again: the thread reads as recovering, and the owner tries.
    let mut tx = pool.begin().await?;
    request_resume(&mut tx, thread).await?;
    tx.commit().await?;
    assert!(!given_up().await?);

    // Bringing it back may take longer than 15 minutes: it is never retired for that.
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=now()-interval '40 minutes' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    // `team.retry` and a message put the work back in the queue.
    sqlx::query("UPDATE team_work SET state='queued' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let desired = lifecycle_action(&state, &json!({"action":"desired"})).await?;
    let environment = desired["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|env| env["threadId"] == json!(thread))
        .unwrap();
    assert_eq!(environment["want"], "run", "{environment}");
    Ok(())
}
