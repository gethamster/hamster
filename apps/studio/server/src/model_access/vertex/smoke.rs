//! Exercise real HTTP authentication, PostgreSQL selection and durable native call accounting.
use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::str::FromStr;
use tower::ServiceExt;
const AUTH: &str = "isolated-native-existing-service-authority-0000000";
fn config() -> Config {
    Config::new(
        "tenant-fixture".into(),
        Binding {
            project_id: "system-test".into(),
            location: "global".into(),
            model_id: MODEL.into(),
            service_account: "test-vertex@system-test.iam.gserviceaccount.com".into(),
        },
        AUTH.into(),
        super::super::smoke::config().policy,
    )
    .unwrap()
}
async fn post(
    app: &Router,
    path: &str,
    args: Value,
    authority: Option<&str>,
    cookie: &str,
    csrf: &str,
) -> axum::response::Response {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("origin", "http://localhost:18782")
        .header("cookie", cookie)
        .header("x-studio-csrf", csrf);
    if let Some(authority) = authority {
        request = request.header("authorization", format!("Bearer {authority}"));
    }
    app.clone()
        .oneshot(request.body(Body::from(args.to_string())).unwrap())
        .await
        .unwrap()
}
async fn body(response: axum::response::Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}
fn reserve(scope: &Value) -> Value {
    json!({"scope":scope,"provider":PROVIDER,"modelId":MODEL,"callId":Uuid::new_v4(),"requestHash":"a".repeat(64),
        "inputBytes":500,"requestedOutputTokens":512})
}
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_native_vertex_connections_and_call_accounting() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("vertex_model_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let options = PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(10)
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
    studio_db::migrate(&pool).await?;
    let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
    let cfg = config();
    let app = Router::new()
        .merge(crate::auth::router())
        .merge(super::super::routes::router_with_configs(
            None,
            Some(cfg.clone()),
        ))
        .with_state(state.clone());
    let org = id(&session["organizations"][0], "id")?;
    let actor = id(&session["user"], "id")?;
    let csrf = text(&session, "csrfToken", 128)?;
    let scope = super::super::smoke::conversation(&state, actor, org).await?;
    let connection = Uuid::new_v4();
    let endpoint = format!("/api/v1/organizations/{org}/model-connections");
    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&endpoint)
                .header("cookie", &cookie)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = body(listed).await;
    assert_eq!(listed["providers"], json!([PROVIDER]));
    assert_eq!(listed["configured"], true);
    let create = json!({"operationId":connection,"provider":PROVIDER,"label":"Studio Vertex"});
    assert!(
        execute(&state, &cfg, "budget.policy", &json!({"scope":scope}))
            .await
            .is_err()
    );
    assert_eq!(
        post(&app, &endpoint, create.clone(), None, "", "")
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(&app, &endpoint, create.clone(), None, &cookie, "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for (key, value) in [
        ("access_token", json!("must-not-persist")),
        ("binding", cfg.binding.value()?),
        ("inference_verified_at", json!(Utc::now())),
        ("credential_verified_at", json!(Utc::now())),
    ] {
        let mut forged = create.clone();
        forged[key] = value;
        assert_eq!(
            post(&app, &endpoint, forged, None, &cookie, csrf)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let response = post(&app, &endpoint, create.clone(), None, &cookie, csrf).await;
    assert_eq!(response.status(), StatusCode::OK);
    let created = body(response).await;
    assert_eq!(created["provider"], PROVIDER);
    assert_eq!(created["binding"], cfg.binding.value()?);
    assert!(!created.to_string().contains("access_token"));
    let false_claims:bool=sqlx::query_scalar("SELECT google_subject IS NOT NULL OR exchange_verified_at IS NOT NULL OR inference_verified_at IS NOT NULL OR enrollment_id IS NOT NULL FROM model_connections WHERE id=$1")
        .bind(connection).fetch_one(&pool).await?;
    assert!(
        !false_claims,
        "authorizing a native target must not invent credential/inference evidence"
    );
    assert_eq!(
        post(&app, &endpoint, create, None, &cookie, csrf)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        post(
            &app,
            "/internal/models/vertex/enroll",
            json!({}),
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert!(
        execute(&state, &cfg, "budget.policy", &json!({"scope":scope}))
            .await
            .is_err()
    );
    let change = format!("/api/v1/organizations/{org}/model-connections/{connection}");
    assert_eq!(
        post(
            &app,
            &change,
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            ""
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(
            &app,
            &change,
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    let policy = execute(&state, &cfg, "budget.policy", &json!({"scope":scope})).await?;
    assert!(policy["invocationId"].is_null());
    assert!(policy["budgetId"].as_str().is_some());
    assert_eq!(policy["connectionId"], json!(connection));
    let request = reserve(&scope);
    let receipt = execute(&state, &cfg, "budget.reserve", &request).await?;
    assert_eq!(receipt["policy"], policy);
    assert_eq!(receipt["outputTokens"], 512);
    assert!(receipt.get("callPermit").is_none());
    let call = id(&receipt, "callId")?;
    let native: bool = sqlx::query_scalar(
        "SELECT native_call AND lease_id IS NOT NULL FROM model_call_permits WHERE call_id=$1",
    )
    .bind(call)
    .fetch_one(&pool)
    .await?;
    assert!(native);
    assert!(
        execute(&state, &cfg, "budget.reserve", &request)
            .await
            .is_err()
    );
    assert!(
        execute(&state, &cfg, "budget.reserve", &reserve(&scope))
            .await
            .is_err()
    );
    let settlement =
        json!({"scope":scope,"callId":call,"outputBytes":100,"inputTokens":40,"outputTokens":20});
    let mut wrong = settlement.clone();
    wrong["scope"]["sessionId"] = json!("other-session");
    assert!(
        execute(&state, &cfg, "budget.settle", &wrong)
            .await
            .is_err()
    );
    for _ in 0..2 {
        let result = execute(&state, &cfg, "budget.settle", &settlement).await?;
        assert_eq!(result["settled"], true);
        assert_eq!(result["bytesSettled"], true);
        assert_eq!(result["providerBudgetViolation"], false);
    }
    let mut altered = settlement.clone();
    altered["outputBytes"] = json!(101);
    assert!(
        execute(&state, &cfg, "budget.settle", &altered)
            .await
            .is_err()
    );
    let second = execute(&state, &cfg, "budget.reserve", &reserve(&scope)).await?;
    assert_eq!(second["policy"], policy);
    assert_eq!(
        post(
            &app,
            &change,
            json!({"action":"revoke","revision":1}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(
        execute(&state, &cfg, "budget.policy", &json!({"scope":scope}))
            .await
            .is_err()
    );
    assert!(
        execute(&state, &cfg, "budget.reserve", &reserve(&scope))
            .await
            .is_err()
    );
    let finish = json!({"scope":scope,"callId":second["callId"],"outputBytes":90,"inputTokens":30,"outputTokens":10});
    assert_eq!(
        execute(&state, &cfg, "budget.settle", &finish).await?["settled"],
        true
    );
    super::automation_smoke::exercise(&state, &cfg).await?;
    Ok(())
}
