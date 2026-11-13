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
    let initial_policy = execute(&state, &cfg, "budget.policy", &json!({"scope":scope})).await?;
    assert!(initial_policy["connectionId"].as_str().is_some());
    let recorded: Option<Uuid> =
        sqlx::query_scalar("SELECT authorized_by FROM model_connections WHERE id=$1")
            .bind(id(&initial_policy, "connectionId")?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        recorded, None,
        "the operator's configuration, not a person, authorizes the added connection"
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
    assert_eq!(
        execute(&state, &cfg, "budget.policy", &json!({"scope":scope})).await?,
        initial_policy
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
    Ok(())
}

/// The hosted transport: the same configured binding, with the broker claiming calls.
fn brokered() -> Config {
    let mut cfg = config();
    cfg.brokered = true;
    cfg
}
fn brokered_reserve(scope: &Value) -> Value {
    let mut args = reserve(scope);
    args["hostedBroker"] = json!(true);
    args
}
/// An unclaimed permit holds the window's remaining output until it lapses; let it lapse
/// so the next reservation in the same window is admitted.
async fn lapse_unclaimed_permits(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::query("UPDATE model_call_permits SET permit_expires_at=now() WHERE claimed_at IS NULL")
        .execute(pool)
        .await?;
    Ok(())
}

/// The operator's configuration authorizes the platform connection, so no administrator's
/// standing decides whether members can use it: not on the added row, and not on a row
/// that records a person (an administrator's choice, or a row added before Studio
/// stopped recording the first administrator).
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_platform_connection_outlives_every_administrator() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_no_administrator", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let first = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        lapse_unclaimed_permits(&pool).await?;
        sqlx::query("DELETE FROM authz_grants g USING authz_roles r WHERE r.id=g.role_id AND r.org_id=g.org_id AND g.org_id=$1 AND r.name='Organization administrator'")
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(org)
            .execute(&pool)
            .await?;
        assert!(
            state
                .authz
                .check(actor, org, org, "manage_org")
                .await
                .is_err(),
            "nobody administers the organization"
        );
        for recorded in [None, Some(actor)] {
            sqlx::query("UPDATE model_connections SET authorized_by=$2 WHERE id=$1")
                .bind(id(&first, "connectionId")?)
                .bind(recorded)
                .execute(&pool)
                .await?;
            let next = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
            assert_eq!(next["connectionId"], first["connectionId"]);
            lapse_unclaimed_permits(&pool).await?;
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

async fn connection_rows(
    pool: &PgPool,
    org: Uuid,
) -> anyhow::Result<Vec<(Uuid, String, bool, i64, Option<Uuid>)>> {
    Ok(sqlx::query_as(
        "SELECT id,state,is_default,revision,authorized_by FROM model_connections WHERE org_id=$1 ORDER BY id",
    )
    .bind(org)
    .fetch_all(pool)
    .await?)
}

/// A fresh hosted installation adds the derived connection on its first reserve, active and
/// selected, and reuses it afterwards. A database that lost the row adds the same id again,
/// which is the id the broker's entry already names.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_brokered_first_reserve_adds_the_derived_connection() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_derived_connection", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        for _ in 0..2 {
            let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
            assert_eq!(permit["connectionId"], json!(derived));
            assert_eq!(permit["connectionRevision"], 1);
            lapse_unclaimed_permits(&pool).await?;
            assert_eq!(
                connection_rows(&pool, org).await?,
                vec![(derived, "active".to_owned(), true, 1, None)]
            );
        }
        // The database loses the connection and every call that named it.
        for table in ["model_call_permits", "model_connections"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE org_id=$1"))
                .bind(org)
                .execute(&pool)
                .await?;
        }
        let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        assert_eq!(permit["connectionId"], json!(derived));
        assert_eq!(
            connection_rows(&pool, org).await?,
            vec![(derived, "active".to_owned(), true, 1, None)]
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// An administrator's revocation of the derived connection is the organization's lasting
/// choice: the next reserve neither replaces nor reactivates it.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_brokered_revoked_connection_stays_revoked() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_revoked_connection", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let app = Router::new()
            .merge(crate::auth::router())
            .merge(super::super::routes::router_with_configs(
                Some(cfg.admission.clone()),
                Some(cfg.clone()),
            ))
            .with_state(state.clone());
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        lapse_unclaimed_permits(&pool).await?;
        let revoked = post(
            &app,
            &format!("/api/v1/organizations/{org}/model-connections/{derived}"),
            json!({"action":"revoke","revision":1}),
            None,
            &cookie,
            csrf,
        )
        .await;
        assert_eq!(revoked.status(), StatusCode::OK);
        let refused = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope))
            .await
            .unwrap_err();
        assert!(matches!(refused, AppError::Conflict(_)), "{refused:?}");
        assert_eq!(
            connection_rows(&pool, org).await?,
            vec![(derived, "revoked".to_owned(), false, 2, None)]
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Chief (system), the discovery specialists and the delivery steward reserve through the
/// same derived connection; their role changes only which Settings choice applies.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_brokered_reserve_serves_every_model_role() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_model_roles", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let system = super::super::smoke::conversation(&state, actor, org).await?;
        let specialist = |name: &str| {
            let mut scope = system.clone();
            scope["sessionId"] = json!(Uuid::new_v4().to_string());
            scope["parentSessionId"] = system["rootSessionId"].clone();
            scope["parentCallId"] = json!(format!("call-{name}"));
            scope["specialist"] = json!(name);
            scope
        };
        for scope in [
            system.clone(),
            specialist("researcher"),
            specialist("delivery-steward"),
        ] {
            let (scoped, context) = crate::intelligence::budgets::scoped(&state, &scope).await?;
            let choice =
                crate::provider_models::selected(&scoped, &context, scope["specialist"].as_str())
                    .await?;
            assert!(choice.is_none(), "no Settings choice applies to {scope}");
            let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
            assert_eq!(permit["connectionId"], json!(derived), "{scope}");
            lapse_unclaimed_permits(&pool).await?;
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}
