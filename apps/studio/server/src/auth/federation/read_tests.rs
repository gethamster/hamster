use crate::auth::federation::config::{FederationConfig, Mode};
use crate::{AppState, authz::Authorization, config::Config, documents::DocumentHub};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc};
use tower::ServiceExt;
use uuid::Uuid;

const AUTH: &str = "isolated-platform-authority-for-registration-read-tests";
async fn send(
    app: &Router,
    method: &str,
    path: &str,
    body: Value,
    authorized: bool,
    conditional: Option<&str>,
) -> (StatusCode, Value) {
    let mut r = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if authorized {
        r = r.header("authorization", format!("Bearer {AUTH}"));
    }
    if let Some(condition) = conditional {
        r = r.header("if-none-match", condition);
    }
    let response = app
        .clone()
        .oneshot(
            r.body(Body::from(body.to_string()))
                .expect("isolated test fixture"),
        )
        .await
        .expect("isolated test fixture");
    let status = response.status();
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .expect("isolated test fixture"),
        "no-store"
    );
    let bytes = to_bytes(response.into_body(), 65536)
        .await
        .expect("isolated test fixture");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
fn input(id: &str, org: Uuid) -> Value {
    json!({"tenant_id":id,"organization_id":org,"origin":"https://tenant.example","service_token":"isolated-tenant-token-before-any-rotation"})
}
async fn app(pool: PgPool, mode: Mode) -> anyhow::Result<Router> {
    let config = Config {
        local_auth: Default::default(),
        federation: FederationConfig {
            mode,
            platform_token: Some(AUTH.into()),
            ..Default::default()
        },
        bind: "127.0.0.1:0".parse().expect("isolated test fixture"),
        database_url: "isolated".into(),
        public_origin: "https://dashboard.example".into(),
        web_dir: "/nonexistent".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "isolated-read-test".into(),
        smoke_token: None,
        local_container: false,
        agent_mcp_url: None,
        agent_oauth_clients: vec![],
        adam_service_secret: None,
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
        documents: Arc::new(DocumentHub::new(pool).await?),
    };
    Ok(crate::auth::router().with_state(state))
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; creates/drops a private PostgreSQL schema"]
async fn postgres_registration_read_and_create_only_preserve_identity() -> anyhow::Result<()> {
    let database = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&database).await?;
    let schema = format!("registration_read_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let options =
        PgConnectOptions::from_str(&database)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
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
    let router = app(pool.clone(), Mode::Dashboard).await?;
    let path = "/internal/federation/tenants/tenant-a";
    assert_eq!(
        send(&router, "GET", path, Value::Null, false, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, absent) = send(&router, "GET", path, Value::Null, true, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(absent["error"]["code"], "registration_not_found");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM organizations")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    let body = input("tenant-a", Uuid::new_v4());
    let (one, two) = tokio::join!(
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            body.clone(),
            true,
            Some("*")
        ),
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            body.clone(),
            true,
            Some("*")
        )
    );
    assert!([one.0, two.0].contains(&StatusCode::OK));
    assert!([one.0, two.0].contains(&StatusCode::CONFLICT));
    let (status, before) = send(&router, "GET", path, Value::Null, true, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["schema_version"], 1);
    assert_eq!(before["active"], true);
    assert_eq!(before["organization_id"], body["organization_id"]);
    assert!(before.get("service_token").is_none());
    assert!(
        !before.to_string().contains(
            body["service_token"]
                .as_str()
                .expect("isolated test fixture")
        )
    );
    let mut canonical = before.as_object().expect("isolated test fixture").clone();
    let fingerprint = canonical
        .remove("registration_sha256")
        .expect("isolated test fixture");
    use sha2::Digest;
    assert_eq!(
        fingerprint,
        format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&canonical).expect("isolated test fixture"))
        )
    );
    let (_, repeat) = send(&router, "GET", path, Value::Null, true, None).await;
    assert_eq!(before, repeat);
    let mut other_org = body.clone();
    other_org["organization_id"] = json!(Uuid::new_v4());
    assert_eq!(
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            other_org,
            true,
            Some("*")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM organizations")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 1);
    let mut changed = body.clone();
    changed["service_token"] = "isolated-tenant-token-after-rotation".into();
    assert_eq!(
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            changed.clone(),
            true,
            Some("*")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, after) = send(&router, "GET", path, Value::Null, true, None).await;
    assert_eq!(before, after);
    assert_eq!(
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            changed.clone(),
            true,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, legacy) = send(&router, "GET", path, Value::Null, true, None).await;
    assert_ne!(legacy["token_sha256"], before["token_sha256"]);
    let mut rebound = changed.clone();
    rebound["organization_id"] = json!(Uuid::new_v4());
    assert_eq!(
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            rebound,
            true,
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            changed,
            true,
            Some("wrong")
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(
            &router,
            "GET",
            "/internal/federation/tenants/bad..tenant",
            Value::Null,
            true,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let off = app(pool.clone(), Mode::Off).await?;
    let (status, unsupported) = send(&off, "GET", path, Value::Null, true, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_ne!(unsupported["error"]["code"], "registration_not_found");
    sqlx::query("UPDATE federation_tenants SET active=false WHERE tenant_id='tenant-a'")
        .execute(&pool)
        .await?;
    let (_, inactive) = send(&router, "GET", path, Value::Null, true, None).await;
    assert_eq!(inactive["active"], false);
    assert_ne!(
        inactive["registration_sha256"],
        legacy["registration_sha256"]
    );
    assert_eq!(
        send(
            &router,
            "POST",
            "/internal/federation/tenants",
            body.clone(),
            true,
            Some("*")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, still_inactive) = send(&router, "GET", path, Value::Null, true, None).await;
    assert_eq!(still_inactive, inactive);
    sqlx::query("UPDATE federation_tenants SET token_hash='malformed' WHERE tenant_id='tenant-a'")
        .execute(&pool)
        .await?;
    assert_eq!(
        send(&router, "GET", path, Value::Null, true, None).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    Ok(())
}
