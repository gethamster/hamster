//! Real HTTP, Casbin and PostgreSQL regression; no provider/model success fixtures.
use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use sqlx::{PgPool, Row};
use std::sync::Arc;
use tower::ServiceExt;
const AUTH: &str = "isolated-broker-authority-not-a-production-secret";
pub(crate) fn config() -> config::Config {
    config::Config::new(
        "tenant-fixture".into(),
        AUTH.into(),
        config::Policy {
            max_calls: 4,
            max_input_bytes: 8192,
            max_output_bytes: 4096,
            max_output_tokens: 1024,
            duration_seconds: 3600,
            aggregate: config::Aggregate {
                max_calls: 6,
                max_input_bytes: 16_384,
                max_output_bytes: 8192,
                window_seconds: 3600,
            },
        },
    )
    .unwrap()
}
pub(crate) async fn body(r: axum::response::Response) -> Value {
    serde_json::from_slice(&to_bytes(r.into_body(), 1_048_576).await.unwrap()).unwrap()
}
/// A model refusal a person can act on: 409 with its code, not retryable, and its own
/// sentence. `model_refusals_answer_their_code_and_sentence` pins each sentence.
pub(crate) async fn assert_refused(error: AppError, code: &str) {
    let sentence = error.to_string();
    let response = axum::response::IntoResponse::into_response(error);
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        body(response).await,
        json!({"error":sentence,"code":code,"retryable":false})
    );
}
pub(crate) async fn http(
    app: &Router,
    path: &str,
    data: Value,
    auth: Option<&str>,
    cookie: &str,
    csrf: &str,
) -> axum::response::Response {
    let mut r = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("origin", "http://localhost:18782")
        .header("cookie", cookie)
        .header("x-studio-csrf", csrf);
    if let Some(a) = auth {
        r = r.header("authorization", format!("Bearer {a}"));
    }
    app.clone()
        .oneshot(r.body(Body::from(data.to_string())).unwrap())
        .await
        .unwrap()
}
pub(crate) async fn get(app: &Router, path: &str, cookie: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}
pub(crate) async fn seed(pool: PgPool) -> anyhow::Result<(AppState, Router, String, Value)> {
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:18782".parse()?,
            database_url: "isolated".into(),
            public_origin: "http://localhost:18782".into(),
            web_dir: "/nonexistent".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "model-smoke".into(),
            smoke_token: Some("isolated-smoke-identity-token-0000000000".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let app = Router::new()
        .merge(crate::auth::router())
        .merge(routes::router_with_config(Some(config())))
        .with_state(state.clone());
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header(
                    "x-studio-smoke-token",
                    "isolated-smoke-identity-token-0000000000",
                )
                .body(Body::from(
                    json!({"identity":"model-access-owner"}).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(r.status(), StatusCode::OK);
    let cookie = r
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|v| {
            let s = v.to_str().ok()?;
            s.contains("studio-session-")
                .then(|| s.split(';').next().unwrap().to_owned())
        })
        .unwrap();
    let session = body(get(&app, "/auth/session", &cookie).await).await;
    Ok((state, app, cookie, session))
}
pub(crate) async fn conversation(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
) -> anyhow::Result<Value> {
    let thread = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let session = Uuid::new_v4().to_string();
    for (id, parent, kind) in [
        (thread, org, "thread"),
        (conversation, thread, "conversation"),
    ] {
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(id)
        .bind(org)
        .bind(parent)
        .bind(kind)
        .bind(actor)
        .execute(&state.pool)
        .await?;
    }
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,$5,$6,'system-agent','tenant-fixture','chief','http://127.0.0.1:1/','model-fixture')").bind(conversation).bind(org).bind(thread).bind(actor).bind(Uuid::new_v4().to_string()).bind(&session).execute(&state.pool).await?;
    Ok(
        json!({"organizationId":org,"actorId":actor,"conversationId":conversation,"sessionId":session,"rootSessionId":session}),
    )
}
fn reserve(scope: &Value) -> Value {
    json!({"hostedBroker":true,"scope":scope,"callId":Uuid::new_v4(),"requestHash":"a".repeat(64),"provider":"openai.responses","modelId":"fixture-no-provider-call","inputBytes":500,"requestedOutputTokens":1024})
}
pub(super) fn enrollment(org: Uuid, id: Uuid, owner: &str) -> Value {
    let now = chrono::Utc::now() - chrono::Duration::seconds(1);
    json!({"tenant_id":"tenant-fixture","organization_id":org,"connection_id":id,"connection_revision":1,"provider":"openai.responses","ownership":owner,"enrollment_id":"verified-isolated-fixture","google_subject":"103490330938874148670","exchange_verified_at":now,"inference_verified_at":now})
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_google_broker_first_reservation_without_connection() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("google_broker_first_call", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _app, _cookie, session) = seed(pool.clone()).await?;
        let actor = id(&session["user"], "id")?;
        let org = id(&session["organizations"][0], "id")?;
        let scope = conversation(&state, actor, org).await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM model_connections WHERE org_id=$1")
                .bind(org)
                .fetch_one(&pool)
                .await?;
        assert_eq!(count, 0);
        let mut args = reserve(&scope);
        args["provider"] = json!(vertex::PROVIDER);
        args["modelId"] = json!(vertex::MODEL);
        let error = permits::reserve(&state, &config(), &args)
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::HostedModelNotEnrolled));
        assert_refused(error, "hosted_model_not_enrolled").await;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM model_connections WHERE org_id=$1")
                .bind(org)
                .fetch_one(&pool)
                .await?;
        assert_eq!(count, 0);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

#[tokio::test]
async fn model_refusals_answer_their_code_and_sentence() {
    for (error, code, message) in [
        (
            AppError::HostedModelNotEnrolled,
            "hosted_model_not_enrolled",
            "The hosted model is not enrolled for this instance. Ask your instance operator to enroll it.",
        ),
        (
            AppError::HostedModelNotTurnedOn,
            "hosted_model_not_turned_on",
            "This organization has no hosted model turned on. Ask an administrator to turn one on.",
        ),
        (
            AppError::PlatformConnectionNotAdded,
            "platform_connection_not_added",
            "Studio can’t add this organization’s AI model connection. Ask your instance operator.",
        ),
        (
            AppError::PlatformConnectionReselect,
            "platform_connection_reselect",
            "This organization’s selected AI model connection doesn’t work on this instance. Ask an administrator to select the platform connection again.",
        ),
        (
            AppError::ProviderNotSupportedOnHostedTransport,
            "provider_not_supported_on_hosted_transport",
            "This installation's hosted model transport does not support the selected provider yet.",
        ),
        (
            AppError::HostedProviderTransportNotConfigured,
            "hosted_provider_transport_not_configured",
            "Your provider is connected, but this hosted instance is not configured to use personal API keys. Ask your instance operator to enable provider transport.",
        ),
        (
            AppError::InstallationModelBudgetUsed,
            "installation_model_budget_used",
            "This installation used its model budget. Ask an administrator to raise the budget.",
        ),
        (
            AppError::ConversationModelBudgetUsed,
            "conversation_model_budget_used",
            "This conversation has used its model allowance for now. Try again later.",
        ),
        (
            AppError::InstanceModelBudgetUsed,
            "instance_model_budget_used",
            "This instance has used its model allowance for now. Try again later. If it keeps happening, ask your instance operator to raise it.",
        ),
        (
            AppError::ModelRequestTooLarge,
            "model_request_too_large",
            "This message and the conversation before it are too large for one model call. Send it again with fewer or smaller files. If it still fails, the conversation is too long to continue.",
        ),
    ] {
        let response = axum::response::IntoResponse::into_response(error);
        assert_eq!(response.status(), StatusCode::CONFLICT, "{code}");
        assert_eq!(
            body(response).await,
            json!({"error":message,"code":code,"retryable":false})
        );
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_google_broker_connection_uses_verified_enrollment() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("google_broker_enrollment", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let connection = Uuid::new_v4();
        let mut args = enrollment(org, connection, "platform");
        args["provider"] = json!("google.vertex.chat");
        let response = http(
            &app,
            "/internal/models/connections/enroll",
            args,
            Some(AUTH),
            "",
            "",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let row = body(response).await;
        assert_eq!(row["state"], "active");
        assert!(
            row["binding"].is_null(),
            "the broker owns the Google target"
        );
        let path = format!("/api/v1/organizations/{org}/model-connections/{connection}");
        let csrf = text(&session, "csrfToken", 128)?;
        assert_eq!(
            http(
                &app,
                &path,
                json!({"action":"select","revision":1}),
                None,
                &cookie,
                csrf
            )
            .await
            .status(),
            StatusCode::OK
        );
        let incomplete =
            sqlx::query("UPDATE model_connections SET inference_verified_at=NULL WHERE id=$1")
                .bind(connection)
                .execute(&pool)
                .await;
        assert!(
            incomplete.is_err(),
            "an active broker enrollment requires inference proof"
        );
        let actor = id(&session["user"], "id")?;
        let scope = conversation(&state, actor, org).await?;
        let mut args = reserve(&scope);
        args["provider"] = json!(vertex::PROVIDER);
        args["modelId"] = json!(vertex::MODEL);
        let permit = permits::reserve(&state, &config(), &args).await?;
        assert_eq!(permit["connectionId"], connection.to_string());
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The administrator's selected customer connection, used once so a reserve is known to
/// pass before the case under test changes one thing.
async fn selected_customer_connection(
    pool: &PgPool,
    state: &AppState,
    app: &Router,
    cookie: &str,
    session: &Value,
) -> anyhow::Result<(Uuid, Value)> {
    let actor = id(&session["user"], "id")?;
    let org = id(&session["organizations"][0], "id")?;
    let csrf = text(session, "csrfToken", 128)?;
    let connection = Uuid::new_v4();
    let path = format!("/api/v1/organizations/{org}/model-connections");
    let created = http(
        app,
        &path,
        json!({"operationId":connection,"provider":"openai.responses","label":"Customer"}),
        None,
        cookie,
        csrf,
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    connections::enroll(state, &config(), &enrollment(org, connection, "customer")).await?;
    let selected = http(
        app,
        &format!("{path}/{connection}"),
        json!({"action":"select","revision":1}),
        None,
        cookie,
        csrf,
    )
    .await;
    assert_eq!(selected.status(), StatusCode::OK);
    let scope = conversation(state, actor, org).await?;
    let permit = permits::reserve(state, &config(), &reserve(&scope)).await?;
    assert_eq!(permit["connectionId"], connection.to_string());
    sqlx::query("UPDATE model_call_permits SET permit_expires_at=now() WHERE claimed_at IS NULL")
        .execute(pool)
        .await?;
    Ok((connection, scope))
}

/// A customer connection spends the organization's own provider account, so it is usable
/// only while the administrator recorded on it still administers the organization.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_customer_connection_needs_a_current_authorizer() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("customer_authorizer", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        let actor = id(&session["user"], "id")?;
        let org = id(&session["organizations"][0], "id")?;
        let (_, scope) = selected_customer_connection(&pool, &state, &app, &cookie, &session).await?;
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
                .is_err()
        );
        assert!(matches!(
            permits::reserve(&state, &config(), &reserve(&scope)).await,
            Err(AppError::Forbidden)
        ));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A customer connection that records no authorizer is never usable.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_customer_connection_without_authorizer_is_refused() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("customer_no_authorizer", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        let (connection, scope) =
            selected_customer_connection(&pool, &state, &app, &cookie, &session).await?;
        sqlx::query("UPDATE model_connections SET authorized_by=NULL WHERE id=$1")
            .bind(connection)
            .execute(&pool)
            .await?;
        assert!(matches!(
            permits::reserve(&state, &config(), &reserve(&scope)).await,
            Err(AppError::Forbidden)
        ));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

async fn enrollment_rows(pool: &PgPool) -> anyhow::Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(jsonb_agg(to_jsonb(c) ORDER BY c.id),'[]'::jsonb)::text FROM model_connections c",
    )
    .fetch_one(pool)
    .await?)
}

async fn enroll_http(app: &Router, args: Value, auth: Option<&str>) -> axum::response::Response {
    http(
        app,
        "/internal/models/connections/enroll",
        args,
        auth,
        "",
        "",
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_exact_replay_preserves_selected_receipt() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("enrollment_exact_replay", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, cookie, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let path = format!("/api/v1/organizations/{org}/model-connections");
        for owner in ["platform", "customer"] {
            let connection = Uuid::new_v4();
            if owner == "customer" {
                let response = http(
                    &app,
                    &path,
                    json!({"operationId":connection,"provider":"openai.responses","label":"Replay customer"}),
                    None,
                    &cookie,
                    csrf,
                )
                .await;
                assert_eq!(response.status(), StatusCode::OK);
            }
            let mut args = enrollment(org, connection, owner);
            if owner == "customer" {
                args["google_subject"] = json!("103490330938874148671");
            }
            let response = enroll_http(&app, args.clone(), Some(AUTH)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let original = body(response).await;
            let before = enrollment_rows(&pool).await?;
            let response = enroll_http(&app, args.clone(), Some(AUTH)).await;
            assert_eq!(response.status(), StatusCode::OK, "{owner} exact replay");
            assert_eq!(body(response).await, original);
            assert_eq!(enrollment_rows(&pool).await?, before);

            let response = http(
                &app,
                &format!("{path}/{connection}"),
                json!({"action":"select","revision":1}),
                None,
                &cookie,
                csrf,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let selected = body(response).await;
            assert_eq!(selected["selected"], true);
            let before = enrollment_rows(&pool).await?;
            let stored: Value = serde_json::from_str(&before)?;
            let row = stored.as_array().unwrap().iter()
                .find(|row| row["id"] == connection.to_string()).unwrap();
            assert_eq!(row["authorized_by"], session["user"]["id"]);
            let response = enroll_http(&app, args, Some(AUTH)).await;
            assert_eq!(response.status(), StatusCode::OK, "{owner} selected replay");
            assert_eq!(body(response).await, selected);
            assert_eq!(enrollment_rows(&pool).await?, before);
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_replay_uses_stored_timestamp_precision() -> anyhow::Result<()> {
    let scratch =
        studio_db::test_util::TestSchema::create("enrollment_replay_precision", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, _, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        for nanos in [123_456_499, 123_456_501] {
            let time = chrono::DateTime::<chrono::Utc>::from_timestamp(
                chrono::Utc::now().timestamp() - 1,
                nanos,
            )
            .unwrap();
            let mut args = enrollment(org, Uuid::new_v4(), "platform");
            args["exchange_verified_at"] = json!(time);
            args["inference_verified_at"] = json!(time);
            let response = enroll_http(&app, args.clone(), Some(AUTH)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let original = body(response).await;
            let before = enrollment_rows(&pool).await?;
            let response = enroll_http(&app, args.clone(), Some(AUTH)).await;
            assert_eq!(response.status(), StatusCode::OK, "{nanos} nanoseconds");
            assert_eq!(body(response).await, original);
            assert_eq!(enrollment_rows(&pool).await?, before);
            for field in ["exchange_verified_at", "inference_verified_at"] {
                let mut changed = args.clone();
                changed[field] = json!(time + chrono::Duration::microseconds(1));
                assert_eq!(
                    enroll_http(&app, changed, Some(AUTH)).await.status(),
                    StatusCode::CONFLICT,
                    "{field} differs by one microsecond at {nanos} nanoseconds"
                );
                assert_eq!(enrollment_rows(&pool).await?, before);
            }
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_exact_replay_accepts_stored_stale_proof() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("enrollment_stale_replay", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, _, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let connection = Uuid::new_v4();
        let mut args = enrollment(org, connection, "platform");
        let response = enroll_http(&app, args.clone(), Some(AUTH)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let original = body(response).await;
        // Age the persisted receipt and replay that exact proof, without waiting a day.
        let stale = chrono::Utc::now() - chrono::Duration::hours(25);
        sqlx::query("UPDATE model_connections SET exchange_verified_at=$2,inference_verified_at=$2 WHERE id=$1")
            .bind(connection).bind(stale).execute(&pool).await?;
        args["exchange_verified_at"] = json!(stale);
        args["inference_verified_at"] = json!(stale);
        let before = enrollment_rows(&pool).await?;
        let response = enroll_http(&app, args, Some(AUTH)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body(response).await, original);
        assert_eq!(enrollment_rows(&pool).await?, before);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

async fn assert_enrollment_conflicts(
    schema: &str,
    changes: &[(&str, Value)],
) -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create(schema, 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, _, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let args = enrollment(org, Uuid::new_v4(), "platform");
        assert_eq!(
            enroll_http(&app, args.clone(), Some(AUTH)).await.status(),
            StatusCode::OK
        );
        let before = enrollment_rows(&pool).await?;
        for (field, value) in changes {
            let mut changed = args.clone();
            changed[*field] = value.clone();
            let response = enroll_http(&app, changed, Some(AUTH)).await;
            assert_eq!(response.status(), StatusCode::CONFLICT, "changed {field}");
            assert_eq!(enrollment_rows(&pool).await?, before, "changed {field}");
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_changed_identity_conflicts_without_mutation()
-> anyhow::Result<()> {
    assert_enrollment_conflicts(
        "enrollment_identity_replay",
        &[
            ("provider", json!("anthropic.messages")),
            ("ownership", json!("customer")),
        ],
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_changed_revision_conflicts_without_mutation()
-> anyhow::Result<()> {
    assert_enrollment_conflicts(
        "enrollment_revision_replay",
        &[("connection_revision", json!(2))],
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_changed_proof_conflicts_without_mutation() -> anyhow::Result<()>
{
    assert_enrollment_conflicts(
        "enrollment_proof_replay",
        &[
            ("enrollment_id", json!("different-verified-enrollment")),
            ("google_subject", json!("103490330938874148671")),
        ],
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_changed_timestamp_conflicts_without_mutation()
-> anyhow::Result<()> {
    let changed_time = chrono::Utc::now() - chrono::Duration::seconds(2);
    assert_enrollment_conflicts(
        "enrollment_timestamp_replay",
        &[
            ("exchange_verified_at", json!(changed_time)),
            ("inference_verified_at", json!(changed_time)),
        ],
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_replay_requires_authority_and_tenant() -> anyhow::Result<()> {
    let scratch =
        studio_db::test_util::TestSchema::create("enrollment_replay_authority", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, _, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let args = enrollment(org, Uuid::new_v4(), "platform");
        assert_eq!(
            enroll_http(&app, args.clone(), Some(AUTH)).await.status(),
            StatusCode::OK
        );
        let before = enrollment_rows(&pool).await?;
        for auth in [None, Some("wrong-native-ingress-secret")] {
            assert_eq!(
                enroll_http(&app, args.clone(), auth).await.status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(enrollment_rows(&pool).await?, before);
        }
        let foreign_org = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Foreign org',$2)")
            .bind(foreign_org)
            .bind(foreign_org.to_string())
            .execute(&pool)
            .await?;
        for (field, value) in [
            ("tenant_id", json!("foreign-tenant")),
            ("organization_id", json!(foreign_org)),
        ] {
            let mut foreign = args.clone();
            foreign[field] = value;
            assert_eq!(
                enroll_http(&app, foreign, Some(AUTH)).await.status(),
                StatusCode::FORBIDDEN,
                "foreign {field}"
            );
            assert_eq!(enrollment_rows(&pool).await?, before, "foreign {field}");
        }
        // A row belonging to another tenant cannot be acknowledged under this ingress.
        sqlx::query("UPDATE model_connections SET tenant_id='foreign-tenant' WHERE id=$1")
            .bind(id(&args, "connection_id")?)
            .execute(&pool)
            .await?;
        let before = enrollment_rows(&pool).await?;
        assert_eq!(
            enroll_http(&app, args, Some(AUTH)).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(enrollment_rows(&pool).await?, before);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_revoked_replay_remains_revoked() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("enrollment_revoked_replay", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, cookie, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let connection = Uuid::new_v4();
        let args = enrollment(org, connection, "platform");
        assert_eq!(
            enroll_http(&app, args.clone(), Some(AUTH)).await.status(),
            StatusCode::OK
        );
        let response = http(
            &app,
            &format!("/api/v1/organizations/{org}/model-connections/{connection}"),
            json!({"action":"revoke","revision":1}),
            None,
            &cookie,
            text(&session, "csrfToken", 128)?,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let revoked = body(response).await;
        assert_eq!(revoked["state"], "revoked");
        let before = enrollment_rows(&pool).await?;
        for revision in [json!(1), revoked["revision"].clone()] {
            let mut replay = args.clone();
            replay["connection_revision"] = revision;
            assert_eq!(
                enroll_http(&app, replay, Some(AUTH)).await.status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(enrollment_rows(&pool).await?, before);
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_fresh_activation_rejects_stale_proof() -> anyhow::Result<()> {
    let scratch =
        studio_db::test_util::TestSchema::create("enrollment_stale_activation", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, cookie, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let stale = chrono::Utc::now() - chrono::Duration::hours(25);
        for owner in ["platform", "customer"] {
            for field in ["exchange_verified_at", "inference_verified_at"] {
                let connection = Uuid::new_v4();
                if owner == "customer" {
                    let response = http(
                        &app,
                        &format!("/api/v1/organizations/{org}/model-connections"),
                        json!({"operationId":connection,"provider":"openai.responses","label":"Stale customer"}),
                        None,
                        &cookie,
                        text(&session, "csrfToken", 128)?,
                    )
                    .await;
                    assert_eq!(response.status(), StatusCode::OK);
                }
                let before = enrollment_rows(&pool).await?;
                let mut args = enrollment(org, connection, owner);
                args[field] = json!(stale);
                assert_eq!(
                    enroll_http(&app, args, Some(AUTH)).await.status(),
                    StatusCode::FORBIDDEN,
                    "{owner} stale {field}"
                );
                assert_eq!(enrollment_rows(&pool).await?, before);
            }
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_model_enrollment_concurrent_identical_requests_share_one_row()
-> anyhow::Result<()> {
    let scratch =
        studio_db::test_util::TestSchema::create("enrollment_concurrent_replay", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, app, _, session) = seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let args = enrollment(org, Uuid::new_v4(), "platform");
        let (a, b) = tokio::join!(
            enroll_http(&app, args.clone(), Some(AUTH)),
            enroll_http(&app, args.clone(), Some(AUTH)),
        );
        assert_eq!(a.status(), StatusCode::OK);
        assert_eq!(b.status(), StatusCode::OK);
        let first = body(a).await;
        assert_eq!(body(b).await, first);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM model_connections")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 1);
        let before = enrollment_rows(&pool).await?;
        let response = enroll_http(&app, args, Some(AUTH)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body(response).await, first);
        assert_eq!(enrollment_rows(&pool).await?, before);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}
pub(super) fn claim(permit: &Value) -> Value {
    json!({"tenant_id":"tenant-fixture","permit":permit["callPermit"],"route":"openai.responses","model_id":"fixture-no-provider-call","wire_sha256":"b".repeat(64),"input_bytes":800,"max_output_tokens":1024})
}
pub(super) fn binding(claim: &Value) -> Value {
    json!({"tenant_id":claim["tenant_id"],"call_id":claim["call_id"],"lease_id":claim["lease_id"],"connection_id":claim["connection_id"],"connection_revision":claim["connection_revision"]})
}
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; creates and drops a schema"]
async fn postgres_hosted_model_admission_http_smoke() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("model_access", 10).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let cfg = config();
    let actor = id(&session["user"], "id")?;
    let org = id(&session["organizations"][0], "id")?;
    let csrf = text(&session, "csrfToken", 128)?;
    let path = format!("/api/v1/organizations/{org}/model-connections");
    assert_eq!(
        get(&app, &path, "").await.status(),
        StatusCode::UNAUTHORIZED
    );
    let pending = Uuid::new_v4();
    let create =
        json!({"operationId":pending,"provider":"openai.responses","label":"Customer account"});
    assert_eq!(
        http(&app, &path, create.clone(), None, &cookie, "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http(&app, &path, create.clone(), None, &cookie, csrf)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http(&app, &path, create.clone(), None, &cookie, csrf)
            .await
            .status(),
        StatusCode::OK
    );
    let mut forged = create.clone();
    forged["google_subject"] = json!("103490330938874148670");
    assert_eq!(
        http(&app, &path, forged, None, &cookie, csrf)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let scope = conversation(&state, actor, org).await?;
    let error = permits::reserve(&state, &cfg, &reserve(&scope))
        .await
        .unwrap_err();
    assert_refused(error, "hosted_model_not_turned_on").await;
    let change = format!("{path}/{pending}");
    assert_eq!(
        http(
            &app,
            &change,
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let enroll = enrollment(org, pending, "customer");
    assert_eq!(
        http(
            &app,
            "/internal/models/connections/enroll",
            enroll.clone(),
            Some("wrong-native-ingress-secret"),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let mut unverified = enroll.clone();
    unverified["inference_verified_at"] = Value::Null;
    assert_eq!(
        http(
            &app,
            "/internal/models/connections/enroll",
            unverified,
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http(
            &app,
            "/internal/models/connections/enroll",
            enroll.clone(),
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        http(
            &app,
            "/internal/models/connections/enroll",
            enroll,
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        http(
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
    let permit = permits::reserve(&state, &cfg, &reserve(&scope)).await?;
    let stored: String =
        sqlx::query_scalar("SELECT permit_hash FROM model_call_permits WHERE call_id=$1")
            .bind(id(&permit, "callId")?)
            .fetch_one(&pool)
            .await?;
    assert_ne!(stored, permit["callPermit"].as_str().unwrap());
    assert_eq!(stored, hash(text(&permit, "callPermit", 43)?));
    // The pending permit owns the conversation's whole remaining output.
    let error = permits::reserve(&state, &cfg, &reserve(&scope))
        .await
        .unwrap_err();
    assert_refused(error, "conversation_model_budget_used").await;
    let request = claim(&permit);
    let mut wrong = request.clone();
    wrong["tenant_id"] = json!("another-tenant");
    assert_eq!(
        http(&app, "/internal/models/claim", wrong, Some(AUTH), "", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let mut wrong = request.clone();
    wrong["max_output_tokens"] = json!(1025);
    assert_eq!(
        http(&app, "/internal/models/claim", wrong, Some(AUTH), "", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let (a, b) = tokio::join!(
        http(
            &app,
            "/internal/models/claim",
            request.clone(),
            Some(AUTH),
            "",
            ""
        ),
        http(
            &app,
            "/internal/models/claim",
            request.clone(),
            Some(AUTH),
            "",
            ""
        )
    );
    let good = if a.status() == StatusCode::OK {
        assert_eq!(b.status(), StatusCode::FORBIDDEN);
        a
    } else {
        assert_eq!(a.status(), StatusCode::FORBIDDEN);
        assert_eq!(b.status(), StatusCode::OK);
        b
    };
    let claimed = body(good).await;
    assert_eq!(claimed["actor_id"], scope["actorId"]);
    assert_eq!(claimed["invocation_id"], Value::Null);
    assert_eq!(
        http(
            &app,
            "/internal/models/authorize",
            binding(&claimed),
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
    let row =
        sqlx::query("SELECT wire_sha256,wire_input_bytes FROM model_call_permits WHERE call_id=$1")
            .bind(id(&permit, "callId")?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(row.get::<String, _>("wire_sha256"), "b".repeat(64));
    assert_eq!(row.get::<i64, _>("wire_input_bytes"), 800);
    // Current Casbin membership revocation terminates authorization, while a bound receipt may finish.
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    assert_eq!(
        http(
            &app,
            "/internal/models/authorize",
            binding(&claimed),
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let mut complete = binding(&claimed);
    complete["outcome"] = json!("completed");
    complete["output_bytes"] = json!(100);
    complete["input_tokens"] = json!(50);
    complete["output_tokens"] = json!(20);
    assert_eq!(
        http(
            &app,
            "/internal/models/complete",
            complete.clone(),
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        http(
            &app,
            "/internal/models/complete",
            complete.clone(),
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
    let mut changed = complete.clone();
    changed["output_bytes"] = json!(101);
    assert_eq!(
        http(
            &app,
            "/internal/models/complete",
            changed,
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    sqlx::query("UPDATE memberships SET active=true WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    let second = permits::reserve(&state, &cfg, &reserve(&scope)).await?;
    let claimed = permits::claim(&state, &cfg, &claim(&second)).await?;
    assert_eq!(
        http(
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
        permits::authorize(&state, &cfg, &binding(&claimed))
            .await
            .is_err()
    );
    let mut unknown = binding(&claimed);
    unknown["outcome"] = json!("unknown");
    unknown["output_bytes"] = json!(0);
    permits::complete(&state, &cfg, &unknown).await?;
    let output: i64 =
        sqlx::query_scalar("SELECT output_reserved FROM model_call_permits WHERE call_id=$1")
            .bind(id(&second, "callId")?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(output, 3996);
    // No new identity can reactivate a revoked connection, and no customer can adopt platform subject.
    assert!(
        connections::enroll(&state, &cfg, &enrollment(org, pending, "customer"))
            .await
            .is_err()
    );
    let platform = Uuid::new_v4();
    let mut platform_enrollment = enrollment(org, platform, "platform");
    assert!(
        connections::enroll(&state, &cfg, &platform_enrollment)
            .await
            .is_err()
    );
    platform_enrollment["google_subject"] = json!("103490330938874148671");
    assert!(
        connections::enroll(&state, &cfg, &platform_enrollment)
            .await
            .is_ok()
    );
    assert_eq!(
        http(
            &app,
            &format!("{path}/{platform}"),
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    let scope2 = conversation(&state, actor, org).await?;
    // An ended window stays as it was; the next call opens a new one.
    let conversation2: Uuid = scope2["conversationId"].as_str().unwrap().parse()?;
    let ended = Uuid::new_v4();
    sqlx::query("INSERT INTO model_interactive_budgets(id,org_id,conversation_id,max_calls,max_input_bytes,max_output_bytes,max_output_tokens,deadline) VALUES($1,$2,$3,1,1024,1024,1,now()-interval '1 minute')")
        .bind(ended).bind(org).bind(conversation2).execute(&pool).await?;
    let _third = permits::reserve(&state, &cfg, &reserve(&scope2)).await?;
    let windows: Vec<(Uuid, i64)> = sqlx::query_as("SELECT b.id,count(p.call_id) FROM model_interactive_budgets b LEFT JOIN model_call_permits p ON p.interactive_budget_id=b.id WHERE b.conversation_id=$1 GROUP BY b.id ORDER BY b.deadline")
        .bind(conversation2).fetch_all(&pool).await?;
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0], (ended, 0));
    assert_eq!(windows[1].1, 1);
    let scope3 = conversation(&state, actor, org).await?;
    // Pending full input reservations used the instance's aggregate window.
    let error = permits::reserve(&state, &cfg, &reserve(&scope3))
        .await
        .unwrap_err();
    assert_refused(error, "instance_model_budget_used").await;
    // A second organization in this same trusted tenant cannot reset aggregate spend.
    let org2 = Uuid::new_v4();
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Second org',$2)")
        .bind(org2)
        .bind(org2.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org2)
        .bind(actor)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org2)
        .bind(actor)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Model fixture administrator',$3)").bind(role).bind(org2).bind(crate::authz::ACTIONS).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) VALUES($1,$2,$2,'user',$3,$4,'allow',true)").bind(Uuid::new_v4()).bind(org2).bind(actor).bind(role).execute(&pool).await?;
    let platform2 = Uuid::new_v4();
    let mut enroll2 = enrollment(org2, platform2, "platform");
    enroll2["google_subject"] = json!("103490330938874148671");
    connections::enroll(&state, &cfg, &enroll2).await?;
    sqlx::query("UPDATE model_connections SET is_default=true,authorized_by=$2 WHERE id=$1")
        .bind(platform2)
        .bind(actor)
        .execute(&pool)
        .await?;
    let scope4 = conversation(&state, actor, org2).await?;
    let error = permits::reserve(&state, &cfg, &reserve(&scope4))
        .await
        .unwrap_err();
    assert_refused(error, "instance_model_budget_used").await;
    let aggregate_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM model_aggregate_budgets WHERE tenant_id='tenant-fixture'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(aggregate_count, 1);
    let rows = body(get(&app, &path, &cookie).await).await;
    assert_eq!(rows["connections"].as_array().unwrap().len(), 2);
    let public = serde_json::to_string(&rows)?;
    assert!(!public.contains("google_subject") && !public.contains(AUTH));
    Ok(())
}
