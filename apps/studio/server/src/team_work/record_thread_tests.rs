//! PostgreSQL contract probe: a record thread has no delivery, so a message to it is a typed
//! refusal that stores nothing, and Chief posts on it with a comment instead.
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_record_thread_refuses_a_message_and_takes_chiefs_comment() -> anyhow::Result<()>
{
    let schema = studio_db::test_util::TestSchema::create("team_record_thread", 8).await?;
    let result = exercise(&schema.pool()).await;
    schema.drop().await?;
    result
}

async fn exercise(pool: &PgPool) -> anyhow::Result<()> {
    let state = super::browser_message_tests::contract_state(pool, "test-only".into()).await?;
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Record','record')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(owner).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    // A record thread: the thread, and no team work behind it.
    let thread = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(thread).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Record','Built in a local session')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let no_delivery = |result: AppResult<Value>| match result {
        Err(AppError::ConflictWithRecovery { message, recovery }) => {
            assert_eq!(
                message,
                "This thread has no delivery to steer, so nothing was sent."
            );
            assert!(
                recovery.contains("threads/<threadId>/comments"),
                "{recovery}"
            );
        }
        other => panic!("expected the no-delivery refusal: {other:?}"),
    };
    let stored = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM team_deliveries WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await
    };

    // An MCP client's message, the same key again, and Chief's message are each refused alike.
    let owner_grant = agent_access::home_grant(&state, grant).await?;
    let args = json!({"threadId":thread,"operationId":"steer-1","message":"Make the button blue."});
    no_delivery(external(&state, &owner_grant, "team.message", &args).await);
    no_delivery(external(&state, &owner_grant, "team.message", &args).await);
    let mut chief = crate::intelligence::browser_context(&state, owner, org, Some(project)).await?;
    chief.conversation_id = Some(Uuid::new_v4());
    chief.external_grant_id = Some(grant);
    no_delivery(message_native(&state, &chief, &args).await);
    assert_eq!(stored().await?, 0);

    // Chief comments instead: the member's own comment on the thread, posted once per key.
    let comment =
        json!({"threadId":thread,"operationId":"finding-1","body":"The cause is in the queue."});
    let posted =
        crate::thread_conversation::operations::native_comment(&state, &chief, &comment).await?;
    assert_eq!(posted["commented"], true);
    assert_eq!(posted["threadId"], json!(thread));
    let again =
        crate::thread_conversation::operations::native_comment(&state, &chief, &comment).await?;
    assert_eq!(again["entryId"], posted["entryId"]);
    let (by, body): (Uuid, String) =
        sqlx::query_as("SELECT actor_id,body FROM thread_activity WHERE id=$1 AND thread_id=$2")
            .bind(Uuid::parse_str(posted["entryId"].as_str().unwrap())?)
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!((by, body.as_str()), (owner, "The cause is in the queue."));
    assert_eq!(stored().await?, 0);

    // A thread outside Chief's project is not found.
    let mut elsewhere = chief.clone();
    elsewhere.project_id = Some(Uuid::new_v4());
    assert!(matches!(
        crate::thread_conversation::operations::native_comment(&state, &elsewhere, &comment).await,
        Err(AppError::NotFound)
    ));
    Ok(())
}
