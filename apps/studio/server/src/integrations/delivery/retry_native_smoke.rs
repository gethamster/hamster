//! The thread `retry` and `stop` commands: native delivery threads get the delivery route
//! or stop their team work, legacy Runs keep their path, and the `execute` check comes first.
use super::*;
use std::sync::Arc;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; Pg only; no backend, model or Run calls"]
async fn postgres_thread_retry_points_native_delivery_threads_to_delivery_retry()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_retry_native", 8).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let (actor, outsider) = (Uuid::new_v4(), Uuid::new_v4());
    let (project, native, legacy) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "thread-retry-native".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
            design_index_organizations: vec![],
        }),
    };
    let mut tx = pool.begin().await?;
    for id in [actor, outsider] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Retry synthetic user')")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    // An Our Git project has no legacy backend binding.
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Our Git project','our-git')",
    )
    .bind(project)
    .bind(org)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3),($4,$2,$1,$1,'thread',$3),($5,$2,$1,$1,'thread',$3)").bind(project).bind(org).bind(actor).bind(native).bind(legacy).execute(&mut *tx).await?;
    for thread in [native, legacy] {
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, actor)
            .await?;
    }
    // The conversation and grant rows are unrelated to this check.
    sqlx::query("SET LOCAL session_replication_role=replica")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'op','hash','failed')").bind(native).bind(org).bind(project).bind(Uuid::new_v4()).bind(actor).bind(Uuid::new_v4()).execute(&mut *tx).await?;
    let (older, latest) = (Uuid::new_v4(), Uuid::new_v4());
    for delivery in [older, latest] {
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'work')")
            .bind(delivery)
            .bind(native)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let retry = |who: Uuid, thread: Uuid, op: &'static str| {
        let state = &state;
        async move { dispatch(state, who, &json!({"id":thread}), "retry", &json!({}), op).await }
    };
    match retry(actor, native, "native").await {
        Err(AppError::Conflict(message)) => assert_eq!(
            message,
            format!(
                "This thread's work is a delivery; retry it with create threads/{native}/deliveries/{latest}/retries."
            )
        ),
        other => panic!("expected the delivery retry pointer, got {other:?}"),
    }
    match retry(actor, legacy, "legacy").await {
        Err(AppError::Invalid(message)) => assert!(message.contains("Connect a repository")),
        other => panic!("legacy thread must keep the legacy path, got {other:?}"),
    }
    assert!(
        matches!(
            retry(outsider, native, "denied").await,
            Err(AppError::Forbidden) | Err(AppError::NotFound)
        ),
        "a caller without execute access learns nothing about the delivery"
    );
    // `stop` ends a native delivery's team work: it has no Run to cancel.
    let stop = |who: Uuid, thread: Uuid, op: &'static str| {
        let state = &state;
        async move { dispatch(state, who, &json!({"id":thread}), "stop", &json!({}), op).await }
    };
    assert!(
        matches!(
            stop(outsider, native, "stop-denied").await,
            Err(AppError::Forbidden) | Err(AppError::NotFound)
        ),
        "a caller without execute access cannot stop the delivery"
    );
    assert_eq!(stop(actor, native, "stop").await?, json!({}));
    let work: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(native)
        .fetch_one(&pool)
        .await?;
    assert_eq!(work, "stopped");
    let deliveries: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT state,failure_code FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
    )
    .bind(native)
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        deliveries,
        vec![("withdrawn".to_owned(), Some("stopped".to_owned())); 2],
        "nothing queued for the stopped work is sent"
    );
    match stop(actor, legacy, "stop-legacy").await {
        Err(AppError::Invalid(message)) => assert!(message.contains("Connect a repository")),
        other => panic!("legacy thread must keep the Run cancellation path, got {other:?}"),
    }
    Ok(())
}
