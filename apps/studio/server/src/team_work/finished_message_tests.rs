//! PostgreSQL contract probe: `message threads/<threadId>` to a thread whose work is over.
//! Work that runs takes the message. Completed or stopped work refuses it as ended, and
//! blocked or failed work refuses it until a retry; none of them asks the sender to wait.
use super::*;
use axum::{http::StatusCode, response::IntoResponse};
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_finished_thread_refuses_a_message_as_ended() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("team_finished_message", 8).await?;
    let result = exercise(&schema.pool(), "test-only".into()).await;
    schema.drop().await?;
    result
}

async fn exercise(pool: &PgPool, url: String) -> anyhow::Result<()> {
    let state = super::browser_message_tests::contract_state(pool, url).await?;
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(owner).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(owner).bind(conversation).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Delivery','Contract')").bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,isolated,application_id) VALUES($1,$2,$3,$4,$5,true,'system-agent')")
        .bind(conversation).bind(org).bind(project).bind(owner).bind(format!("team:{thread}")).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,attempts) VALUES($1,$2,'Use the shared Button.','delivered',1)")
        .bind(Uuid::new_v4()).bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'sandbox-1','tm-finished')")
        .bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'att-1','claude',2,'running',1,$2)")
        .bind(thread).bind(owner).execute(&mut *tx).await?;
    tx.commit().await?;
    let owner_grant = agent_access::home_grant(&state, grant).await?;
    let send = |key: &'static str| {
        let (state, owner_grant) = (state.clone(), owner_grant.clone());
        async move {
            let args =
                json!({"threadId":thread,"operationId":key,"message":"Make the button blue."});
            external(&state, &owner_grant, "team.message", &args).await
        }
    };
    let queued = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='queued'",
        )
        .bind(thread)
        .fetch_one(pool)
        .await
    };
    let lifecycle = |work: &'static str| async move {
        sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(work)
            .execute(pool)
            .await
    };
    let refusal = |error: AppError| {
        let message = error.to_string();
        (error.into_response().status(), message)
    };

    // While the agent works, a message is taken and wakes it for its next turn.
    send("while-working").await?;
    assert_eq!(queued().await?, 1);
    let work: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert_eq!(work, "queued");

    // The thread then finishes as Foundry's thread 78749e9f did: its messages delivered,
    // its coding attempt idle with exit 0, its workspace suspended, its work completed.
    // Nothing of an earlier message stays open.
    sqlx::query("UPDATE team_deliveries SET state='delivered',attempts=1 WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_coding_attempts SET state='idle',exit_code=0 WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='suspended' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    lifecycle("completed").await?;

    // A message with a new key is refused as ended work, never as a message still in
    // progress: no retry can succeed. Sending it again with the same key is refused alike.
    for _ in 0..2 {
        let ended = send("after-completion")
            .await
            .expect_err("completed work takes no message");
        let (status, message) = refusal(ended);
        assert_eq!(status, StatusCode::GONE, "{message}");
        assert!(message.contains("complete"), "{message}");
        assert!(message.contains("Chief"), "{message}");
        assert!(!message.contains("Wait a moment"), "{message}");
    }
    assert_eq!(queued().await?, 0, "a refused message queues nothing");
    let work: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert_eq!(
        work, "completed",
        "a message never revives a completed thread"
    );
    // The message taken while the agent worked still replays as taken.
    send("while-working").await?;

    // Stopped work is ended for good too.
    lifecycle("stopped").await?;
    let (status, message) = refusal(send("after-stop").await.unwrap_err());
    assert_eq!(status, StatusCode::GONE, "{message}");
    assert!(message.contains("stopped"), "{message}");

    // Blocked or failed work continues after a retry, so it refuses with a conflict that
    // names the retry, not a wait.
    for (work, key) in [("blocked", "while-blocked"), ("failed", "after-failure")] {
        lifecycle(work).await?;
        let (status, message) = refusal(send(key).await.unwrap_err());
        assert_eq!(status, StatusCode::CONFLICT, "{work}: {message}");
        assert!(message.contains("Retry"), "{work}: {message}");
        assert!(!message.contains("Wait a moment"), "{work}: {message}");
    }
    assert_eq!(queued().await?, 0);
    Ok(())
}
