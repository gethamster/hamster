//! Manual browser qualification against a real isolated owner, never production auth.
use super::smoke::fixture;
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
    routing::get,
};
use serde_json::json;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tower::ServiceExt;
use uuid::Uuid;

fn private_json(path: &str, value: &serde_json::Value) -> anyhow::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    Ok(())
}
#[tokio::test]
#[ignore = "manual isolated browser fixture; requires explicit EXTERNAL_DECISION_BROWSER_FIXTURE=1"]
async fn external_decision_browser_fixture() -> anyhow::Result<()> {
    if std::env::var("EXTERNAL_DECISION_BROWSER_FIXTURE").as_deref() != Ok("1") {
        return Ok(());
    }
    let origin = std::env::var("EXTERNAL_DECISION_BROWSER_ORIGIN")?;
    anyhow::ensure!(
        origin == "http://127.0.0.1:17640",
        "fixture must use its owned loopback origin"
    );
    let web = std::path::PathBuf::from(std::env::var("EXTERNAL_DECISION_BROWSER_WEB_DIR")?);
    anyhow::ensure!(
        web.join("index.html").is_file(),
        "frontend must be built before fixture startup"
    );
    let database = std::env::var("TEST_DATABASE_URL")?;
    anyhow::ensure!(
        reqwest::Url::parse(&database)?.port() == Some(17643),
        "fixture must use dedicated scratch PostgreSQL"
    );
    let admin = PgPool::connect(&database).await?;
    let schema = format!("decision_browser_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let search_path = format!("SET search_path TO {schema}");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .after_connect(move |conn, _| {
            let command = search_path.clone();
            Box::pin(async move {
                sqlx::query(&command).execute(conn).await?;
                Ok(())
            })
        })
        .connect(&database)
        .await?;
    let result = serve(pool.clone(), &origin, &schema).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn serve(pool: PgPool, origin: &str, schema: &str) -> anyhow::Result<()> {
    let f = fixture(pool.clone()).await?;
    let challenge = f.create("browser-fixture-proposal").await?;
    let decision = challenge["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("fixture decision missing"))?
        .to_owned();
    let nonce = Uuid::new_v4();
    let bootstrap_path = format!("/__decision_fixture/bootstrap/{nonce}");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:17640").await?;
    let metadata_path = std::env::var("EXTERNAL_DECISION_BROWSER_METADATA")?;
    let private_path = std::env::var("EXTERNAL_DECISION_BROWSER_PRIVATE")?;
    private_json(
        &private_path,
        &json!({"serviceSecret":f.secret,"agentToken":f.agent_token,"grantId":f.grant,"decisionId":decision,"schema":schema}),
    )?;
    private_json(
        &metadata_path,
        &json!({"origin":origin,"bootstrapUrl":format!("{origin}{bootstrap_path}"),"decisionId":decision,"projectId":f.project,"threadId":f.thread,"artifactId":f.document,"orgId":f.org,"pid":std::process::id(),"identityKind":"synthetic isolated smoke identity"}),
    )?;
    let consumed = Arc::new(AtomicBool::new(false));
    let base = f.app.clone();
    let secret = f.smoke_secret.clone();
    let location = format!("/#decision={decision}");
    let bootstrap = get(move || {
        let consumed = consumed.clone();
        let base = base.clone();
        let secret = secret.clone();
        let location = location.clone();
        async move {
            if consumed.swap(true, Ordering::SeqCst) {
                return Err(crate::error::AppError::NotFound);
            }
            // Forward to the actual smoke login handler; it owns browser session issuance.
            let request = Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header("x-foundry-smoke-token", secret)
                .body(Body::from(
                    json!({"identity":"decision-smoke-owner"}).to_string(),
                ))
                .map_err(|e| crate::error::AppError::Internal(e.into()))?;
            let mut response = base
                .oneshot(request)
                .await
                .unwrap_or_else(|never| match never {});
            if response.status() != StatusCode::OK {
                return Ok(response);
            }
            *response.status_mut() = StatusCode::SEE_OTHER;
            response.headers_mut().insert(
                header::LOCATION,
                location
                    .parse()
                    .map_err(|e: axum::http::header::InvalidHeaderValue| {
                        crate::error::AppError::Internal(e.into())
                    })?,
            );
            Ok::<_, crate::error::AppError>(response)
        }
    });
    let app = f.app.route(&bootstrap_path, bootstrap);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    std::fs::remove_file(metadata_path)?;
    std::fs::remove_file(private_path)?;
    Ok(())
}
