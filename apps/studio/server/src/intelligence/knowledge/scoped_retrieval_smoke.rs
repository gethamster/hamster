//! Scoped native recall must not require access outside its approved work subtree.
use super::*;
use anyhow::Context;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc};

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_scoped_native_retrieval_preserves_source_and_audience_limits()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("scoped_retrieval_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: "isolated-regression".into(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "scoped-retrieval-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let other = Uuid::new_v4();
    let target = Uuid::new_v4();
    let approved_memory = Uuid::new_v4();
    let unrelated_memory = Uuid::new_v4();
    let work_knowledge = Uuid::new_v4();
    let unrelated_knowledge = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    for user in [actor, other] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Scoped retrieval fixture')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(other)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)",
    )
    .bind(target)
    .bind(org)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    for (resource, parent, kind) in [
        (approved_memory, org, "memory"),
        (unrelated_memory, org, "memory"),
        (work_knowledge, target, "knowledge"),
        (unrelated_knowledge, org, "knowledge"),
    ] {
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(resource)
        .bind(org)
        .bind(parent)
        .bind(kind)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO intelligence_records(resource_id,title,body) VALUES($1,'Scope evidence','Scoped native retrieval evidence')").bind(resource).execute(&mut *tx).await?;
        if kind == "memory" {
            sqlx::query("INSERT INTO intelligence_memory(resource_id,org_id,owner_id,key,origin) VALUES($1,$2,$3,$4,'explicit')").bind(resource).bind(org).bind(actor).bind(resource.to_string()).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    let context = super::super::browser_context(&state, actor, org, Some(target)).await?;
    let scoped = AppState {
        authz: Arc::new(
            state
                .authz
                .within_resource(org, target)
                .within_approved_read_sources(org, vec![(approved_memory, 1)])?,
        ),
        ..state.clone()
    };
    assert!(matches!(
        scoped.authz.check(actor, org, org, "read").await,
        Err(AppError::Forbidden)
    ));
    scoped.authz.check(actor, org, target, "read").await?;
    let memory =
        super::super::memory::execute(&scoped, &context, "memory.recall", json!({"limit":20}))
            .await
            .context("native scoped memory recall")?;
    assert_eq!(memory["items"].as_array().unwrap().len(), 1);
    assert_eq!(memory["items"][0]["id"], json!(approved_memory));
    let knowledge = execute(
        &scoped,
        &context,
        "knowledge.search",
        json!({"query":"evidence","retrieval":"lexical"}),
    )
    .await
    .context("native scoped knowledge search")?;
    assert_eq!(knowledge["items"].as_array().unwrap().len(), 1);
    assert_eq!(knowledge["items"][0]["id"], json!(work_knowledge));
    let shared = ExecutionContext {
        audience: vec![actor, other],
        ..context.clone()
    };
    assert_eq!(
        super::super::memory::execute(&scoped, &shared, "memory.recall", json!({"limit":20}))
            .await?["items"],
        json!([])
    );
    assert_eq!(
        execute(
            &scoped,
            &shared,
            "knowledge.search",
            json!({"retrieval":"lexical"})
        )
        .await?["items"],
        json!([])
    );
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=now() WHERE resource_id=$1")
        .bind(approved_memory)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(
        super::super::memory::execute(&scoped, &context, "memory.recall", json!({"limit":20}))
            .await?["items"],
        json!([])
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM intelligence_model_calls")
            .fetch_one(&pool)
            .await?,
        0
    );
    Ok(())
}
