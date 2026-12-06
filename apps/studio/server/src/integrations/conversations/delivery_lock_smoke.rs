//! A message delivery that waits for its agent holds no organization lock. Guarded changes and
//! model admissions take the organization's policy row `FOR UPDATE`; a delivery that kept that
//! row locked while its agent was starting held every one of them back for the whole wait, and
//! one slow agent stalled every member of the organization.

use super::fake_harness::{Environment, Harness};
use super::*;
use crate::config::Config;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

fn config() -> Arc<Config> {
    Arc::new(Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:0".parse().expect("address"),
        database_url: String::new(),
        public_origin: "http://localhost".into(),
        web_dir: "web/dist".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "delivery-lock-smoke".into(),
        smoke_token: Some("synthetic-isolated-token".into()),
        local_container: false,
        agent_oauth_clients: vec![],
        harness_service_secret: None,
    })
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_waiting_delivery_holds_no_organization_lock() -> anyhow::Result<()> {
    studio_db::test_util::isolated("delivery_lock", waiting_delivery).await
}

async fn waiting_delivery(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let (actor, thread) = (Uuid::new_v4(), Uuid::new_v4());
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: config(),
    };
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(thread)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Lock question','Does a slow agent stall the team?')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let token = "a".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4())
        .bind(actor)
        .bind(hex::encode(Sha256::digest(token.as_bytes())))
        .execute(&pool)
        .await?;
    let app = crate::router(state.clone());

    // The first message starts the session.
    let (status, view) = command(&app, &pool, thread, &token, "First question").await?;
    assert_eq!(status, StatusCode::OK, "{view}");

    // The next delivery reaches an agent that is still starting and waits for it.
    harness
        .hold_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let waiting = tokio::spawn({
        let (app, pool, token) = (app.clone(), pool.clone(), token.clone());
        async move { command(&app, &pool, thread, &token, "Second question").await }
    });
    tokio::time::timeout(Duration::from_secs(20), harness.held.notified()).await?;

    // Meanwhile a guarded change locks the organization's policy row, as revocations and
    // model admissions do. It must not wait for the delivery.
    let mut guarded = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *guarded)
        .await?;
    let locked = sqlx::query("SELECT auth_revision FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(org)
        .fetch_one(&mut *guarded)
        .await;
    assert!(
        locked.is_ok(),
        "a delivery waiting for its agent held the organization row: {locked:?}"
    );
    guarded.commit().await?;

    // The agent becomes ready and the delivery completes.
    harness.release.notify_one();
    let (status, view) = tokio::time::timeout(Duration::from_secs(30), waiting).await???;
    assert_eq!(status, StatusCode::OK, "{view}");
    let last = harness.messages.lock().unwrap().last().cloned();
    assert_eq!(
        last.map(|m| m["message"].clone()),
        Some(json!("Second question"))
    );
    server.abort();
    Ok(())
}

async fn command(
    app: &Router,
    pool: &sqlx::PgPool,
    thread: Uuid,
    token: &str,
    text: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    let cookie = format!(
        "studio-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let input = json!({"operationId":Uuid::new_v4().to_string(),"expectedVersion":version,"action":"message","payload":{"text":text}});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/threads/{thread}/commands"))
                .header("Content-Type", "application/json")
                .header("Origin", "http://localhost")
                .header("X-Studio-CSRF", "synthetic-csrf")
                .header(
                    "Cookie",
                    format!("{}={token}", &cookie[..cookie.len() - 52]),
                )
                .body(Body::from(input.to_string()))?,
        )
        .await?;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 65536).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}
