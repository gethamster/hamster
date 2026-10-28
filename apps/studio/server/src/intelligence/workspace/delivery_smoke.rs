//! One isolated owning-record/auth smoke; no Run, provider or live runtime calls.
use super::*;
use axum::{
    Json,
    extract::{Path, State},
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc};

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_delivery_compact_review_receipt_smoke() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("delivery_compact_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}

async fn command(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    action: &str,
    payload: Value,
) -> AppResult<Value> {
    let before = crate::workspace::project_thread(state, actor, thread).await?;
    let input = crate::workspace::commands::Command {
        operation_id: Uuid::new_v4().to_string(),
        expected_version: before["version"].as_i64(),
        action: action.into(),
        payload,
    };
    if action == "review" {
        Ok(crate::workspace::commands::command(
            State(state.clone()),
            crate::auth::CurrentUser {
                user_id: actor,
                session_id: Uuid::nil(),
            },
            Path(thread),
            Json(input),
        )
        .await?
        .0)
    } else {
        crate::workspace::commands::execute_agent(state, actor, thread, input).await
    }
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "delivery-compact-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let outsider = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users(id,name) VALUES($1,'Delivery fixture owner'),($2,'Unassigned outsider')",
    )
    .bind(actor)
    .bind(outsider)
    .execute(&pool)
    .await?;
    let org = state.authz.bootstrap_org(actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&pool).await?;
    let work = crate::workspace::create_thread_as(
        &state,
        actor,
        crate::workspace::CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "Exact owning review smoke".into(),
            thread_kind: "work".into(),
            parent_thread_ids: vec![],
            operation_id: "delivery-fixture-create".into(),
        },
    )
    .await?;
    let thread: Uuid = work["id"].as_str().unwrap().parse()?;
    let (document, _) = crate::knowledge_files::artifacts::fixture(
        &state,
        actor,
        org,
        thread,
        "document",
        "Supporting document",
        "Owning artifact body stays out of compact inspection.",
    )
    .await?;
    let document = json!(document);
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(document.as_str().unwrap().parse::<Uuid>()?)
        .fetch_one(&pool)
        .await?;
    let version = json!(version);
    command(
        &state,
        actor,
        thread,
        "request_review",
        json!({"artifactId":document,"version":version,"reviewerId":actor}),
    )
    .await?;
    command(
        &state,
        actor,
        thread,
        "review",
        json!({"artifactId":document,"version":version,"decision":"approved"}),
    )
    .await?;
    let context = crate::intelligence::browser_context(&state, actor, org, Some(thread)).await?;
    let query = json!({"kind":"thread_delivery","id":thread});
    let compact =
        super::super::execute(&state, &context, "workspace.context", query.clone()).await?;
    let receipt = sqlx::query(
        "SELECT id,checkpoint_id,document_version,status FROM workspace_reviews WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        compact["artifacts"][0]["reviews"][0]["id"],
        json!(receipt.get::<Uuid, _>("id"))
    );
    assert_eq!(
        compact["artifacts"][0]["reviews"][0]["checkpointId"],
        json!(receipt.get::<Uuid, _>("checkpoint_id"))
    );
    assert_eq!(
        compact["artifacts"][0]["reviews"][0]["version"],
        json!(receipt.get::<i64, _>("document_version"))
    );
    assert_eq!(compact["artifacts"][0]["reviews"][0]["status"], "approved");
    assert_eq!(
        compact["artifacts"][0]["snapshots"][0]["checkpointId"],
        compact["artifacts"][0]["reviews"][0]["checkpointId"]
    );
    assert!(!compact.to_string().contains("Owning artifact body"));
    assert!(compact.get("messages").is_none());
    assert!(compact["runId"].is_null());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM backend_runs")
            .fetch_one(&pool)
            .await?,
        0
    );
    let mut wrong_actor = context.clone();
    wrong_actor.actor_id = outsider;
    assert!(matches!(
        super::super::execute(&state, &wrong_actor, "workspace.context", query.clone()).await,
        Err(AppError::Forbidden)
    ));
    let mut widened = context.clone();
    widened.audience.push(outsider);
    assert!(matches!(
        super::super::execute(&state, &widened, "workspace.context", query.clone()).await,
        Err(AppError::Forbidden)
    ));
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&pool)
        .await?;
    assert!(matches!(
        super::super::execute(&state, &context, "workspace.context", query).await,
        Err(AppError::Forbidden)
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM intelligence_model_calls")
            .fetch_one(&pool)
            .await?,
        0
    );
    Ok(())
}
