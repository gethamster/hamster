//! The unmetered development fallback against a disposable PostgreSQL schema.
use super::*;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_unmetered_policy_verifies_scope_and_refuses_reservations() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("native_budget", 8).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}
async fn state(pool: PgPool) -> anyhow::Result<AppState> {
    Ok(AppState {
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
            installation: "budget-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
            design_index_organizations: vec![],
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    })
}
async fn fixture(state: &AppState) -> anyhow::Result<Value> {
    let actor = Uuid::new_v4();
    let target = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Budget regression')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    for (id, parent, kind) in [
        (target, org, "thread"),
        (conversation, target, "conversation"),
    ] {
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(id)
        .bind(org)
        .bind(parent)
        .bind(kind)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,$5,'budget-native-session','system-agent','synthetic','chief','http://127.0.0.1:1/','budget-fixture')").bind(conversation).bind(org).bind(target).bind(actor).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    let scope = json!({"organizationId":org,"actorId":actor,"conversationId":conversation,"sessionId":"budget-native-session","rootSessionId":"budget-native-session"});
    Ok(scope)
}
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let state = state(pool).await?;
    let scope = fixture(&state).await?;
    assert_eq!(
        unmetered(&state, "budget.policy", &json!({"scope":scope})).await?,
        json!({"kind":"unmetered"})
    );
    for capability in ["budget.reserve", "budget.settle"] {
        assert!(matches!(
            unmetered(&state, capability, &json!({"scope":scope})).await,
            Err(AppError::Forbidden)
        ));
    }
    // A scope for another session is refused before any policy is reported.
    let mut foreign = scope.clone();
    foreign["sessionId"] = json!("another-session");
    foreign["rootSessionId"] = json!("another-session");
    assert!(
        unmetered(&state, "budget.policy", &json!({"scope":foreign}))
            .await
            .is_err()
    );
    Ok(())
}
