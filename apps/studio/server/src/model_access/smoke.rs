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
            coding: None,
        },
    )
    .unwrap()
}
pub(crate) async fn body(r: axum::response::Response) -> Value {
    serde_json::from_slice(&to_bytes(r.into_body(), 1_048_576).await.unwrap()).unwrap()
}
/// A model refusal a person can act on: 409 with its code, its `retryable` and its own
/// sentence. `model_refusals_answer_their_code_and_sentence` pins each sentence.
pub(crate) async fn assert_refused(error: AppError, code: &str) {
    let refusal = ModelRefusal::from_code(code).expect("a refusal code");
    assert!(
        matches!(error, AppError::ModelRefusal(found) if found == refusal),
        "{error:?}"
    );
    let response = axum::response::IntoResponse::into_response(error);
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        body(response).await,
        json!({"error":refusal.sentence(),"code":code,"retryable":refusal.retryable()})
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
        assert!(matches!(
            error,
            AppError::ModelRefusal(ModelRefusal::HostedModelNotEnrolled)
        ));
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

/// The web app's map (`apps/studio/web/src/model-refusals.json`) is exactly Studio's table:
/// the same codes, each with Studio's own sentence and `retryable`, and the same earlier
/// sentences.
#[test]
fn the_web_map_holds_studios_refusals_exactly() {
    use std::collections::BTreeMap;
    let web: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../web/src/model-refusals.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let sentences: BTreeMap<String, String> =
        serde_json::from_value(web["sentences"].clone()).unwrap();
    let studio: BTreeMap<String, String> = ModelRefusal::ALL
        .iter()
        .map(|refusal| (refusal.code().into(), refusal.sentence().into()))
        .collect();
    assert_eq!(sentences, studio);
    let retryable: BTreeMap<String, bool> =
        serde_json::from_value(web["retryable"].clone()).unwrap();
    let studio: BTreeMap<String, bool> = ModelRefusal::ALL
        .iter()
        .map(|refusal| (refusal.code().into(), refusal.retryable()))
        .collect();
    assert_eq!(retryable, studio);
    assert_eq!(
        web["earlierSentences"],
        json!(ModelRefusal::EARLIER_SENTENCES)
    );
}

/// The one test that states every refusal: its code, its `retryable`, its sentence, in the
/// table's order. Every other test takes the sentence from the table.
#[tokio::test]
async fn model_refusals_answer_their_code_and_sentence() {
    use ModelRefusal::*;
    let pinned = [
        (
            HostedModelNotEnrolled,
            "hosted_model_not_enrolled",
            false,
            concat!(
                "The hosted model isn’t enrolled on this installation. Ask the people who run this ",
                studio_core::product_name!(),
                " installation to enroll it.",
            ),
        ),
        (
            ProviderNotSupportedOnHostedTransport,
            "provider_not_supported_on_hosted_transport",
            false,
            "This installation's hosted model transport does not support the selected provider yet.",
        ),
        (
            HostedProviderTransportNotConfigured,
            "hosted_provider_transport_not_configured",
            false,
            concat!(
                "Your provider is connected, but this installation isn’t set up to use personal API keys. Ask the people who run this ",
                studio_core::product_name!(),
                " installation to set that up.",
            ),
        ),
        (
            HostedModelNotTurnedOn,
            "hosted_model_not_turned_on",
            false,
            concat!(
                "This organization has no AI model selected. Ask the people who run this ",
                studio_core::product_name!(),
                " installation.",
            ),
        ),
        (
            PlatformConnectionNotAdded,
            "platform_connection_not_added",
            false,
            concat!(
                studio_core::product_name!(),
                " can’t use this organization’s AI model connection. Ask the people who run this ",
                studio_core::product_name!(),
                " installation.",
            ),
        ),
        (
            ConversationModelBudgetUsed,
            "conversation_model_budget_used",
            true,
            "This conversation has used its model allowance for now. Try again later.",
        ),
        (
            InstanceModelBudgetUsed,
            "instance_model_budget_used",
            true,
            concat!(
                "This installation has used its model allowance for now. Try again later. If it keeps happening, ask the people who run this ",
                studio_core::product_name!(),
                " installation to raise it.",
            ),
        ),
        (
            ModelRequestTooLarge,
            "model_request_too_large",
            false,
            "This message and the conversation before it are too large for one model call.",
        ),
        (
            ModelProviderRateLimited,
            "model_provider_rate_limited",
            true,
            "The model provider is rate limiting the selected model, so the model was not asked. Try again in a few minutes, or choose another model in Settings.",
        ),
        (
            TeamModelCallsFull,
            "team_model_calls_full",
            true,
            "The team is making too many model calls at once, so the model was not asked. Try again in a few minutes.",
        ),
        (
            TeamModelOutOfCredit,
            "team_model_out_of_credit",
            false,
            "I can't run this right now: the team's model account is out of credit.",
        ),
        (
            TeamModelKeyInvalid,
            "team_model_key_invalid",
            false,
            "I can't run this right now: the team's model key no longer works.",
        ),
        (
            TeamModelBusy,
            "team_model_busy",
            true,
            "I can't run this right now: the model is busy.",
        ),
        (
            TeamModelProviderProblems,
            "team_model_provider_problems",
            true,
            "I can't run this right now: the model provider is having problems.",
        ),
        (
            TeamModelNotOffered,
            "team_model_not_offered",
            false,
            "I can't run this right now: the team's chosen model is no longer offered.",
        ),
        (
            TeamModelUnreachable,
            "team_model_unreachable",
            true,
            "I can't run this right now: I can't reach the model.",
        ),
        (
            InstallationModelBilling,
            "installation_model_billing",
            false,
            "I can't run this right now: this installation's model billing refused the call.",
        ),
        (
            PersonalModelOutOfCredit,
            "personal_model_out_of_credit",
            false,
            "I can't run this right now: the personal model provider used for this is out of credit.",
        ),
        (
            PersonalModelKeyInvalid,
            "personal_model_key_invalid",
            false,
            "I can't run this right now: the key for the personal model provider used for this no longer works.",
        ),
        (
            PersonalModelNotOffered,
            "personal_model_not_offered",
            false,
            "I can't run this right now: the model chosen in personal settings is no longer offered.",
        ),
    ];
    assert_eq!(
        pinned.iter().map(|row| row.0).collect::<Vec<_>>(),
        ModelRefusal::ALL,
        "the pin lists every refusal in the table's order"
    );
    for (refusal, code, retryable, message) in pinned {
        let response = axum::response::IntoResponse::into_response(AppError::from(refusal));
        assert_eq!(response.status(), StatusCode::CONFLICT, "{code}");
        assert_eq!(
            body(response).await,
            json!({"error":message,"code":code,"retryable":retryable})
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
    let connection = customer_connection(state, app, cookie, session, "openai.responses").await?;
    let scope = conversation(state, actor, org).await?;
    let permit = permits::reserve(state, &config(), &reserve(&scope)).await?;
    assert_eq!(permit["connectionId"], connection.to_string());
    sqlx::query("UPDATE model_call_permits SET permit_expires_at=now() WHERE claimed_at IS NULL")
        .execute(pool)
        .await?;
    Ok((connection, scope))
}

/// A customer connection for `provider` the administrator created, enrolled and selected.
async fn customer_connection(
    state: &AppState,
    app: &Router,
    cookie: &str,
    session: &Value,
    provider: &str,
) -> anyhow::Result<Uuid> {
    let org = id(&session["organizations"][0], "id")?;
    let csrf = text(session, "csrfToken", 128)?;
    let connection = Uuid::new_v4();
    let path = format!("/api/v1/organizations/{org}/model-connections");
    let created = http(
        app,
        &path,
        json!({"operationId":connection,"provider":provider,"label":"Customer"}),
        None,
        cookie,
        csrf,
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let mut enrolled = enrollment(org, connection, "customer");
    enrolled["provider"] = json!(provider);
    connections::enroll(state, &config(), &enrolled).await?;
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
    Ok(connection)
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
        sqlx::query("DELETE FROM authz_grants g USING authz_roles r WHERE r.id=g.role_id AND r.org_id=g.org_id AND g.org_id=$1 AND r.name='Admin'")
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
    // Another request (the same one would replace the pending reservation): the pending
    // permit owns the conversation's whole remaining output.
    let error = permits::reserve(&state, &cfg, &request(&scope, "c", 500))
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
    // The pending reservations hold the whole aggregate output window, so the next
    // conversation's call is refused although input is left.
    let aggregate: Uuid = sqlx::query_scalar(
        "SELECT id FROM model_aggregate_budgets WHERE tenant_id='tenant-fixture' AND deadline>now()",
    )
    .fetch_one(&pool)
    .await?;
    let usage = permits::budget_usage(&mut *pool.acquire().await?, aggregate, true).await?;
    assert_eq!(usage.get::<i64, _>("output"), 8192);
    assert!(usage.get::<i64, _>("input") < 16_384);
    let scope3 = conversation(&state, actor, org).await?;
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

/// The documented example policy (`docs/model-studio-admission.md`, "Operator
/// configuration"), as hosted instances run it: 20 calls and 4 MiB of input per
/// conversation, 1 MiB of output.
fn blueprint() -> config::Config {
    policy(4_194_304, 67_108_864)
}
/// The example policy with a conversation and an aggregate input window of the given sizes.
fn policy(window_input: i64, aggregate_input: i64) -> config::Config {
    config::Config::new(
        "tenant-fixture".into(),
        AUTH.into(),
        config::Policy {
            max_calls: 20,
            max_input_bytes: window_input,
            max_output_bytes: 1_048_576,
            max_output_tokens: 4096,
            duration_seconds: 3600,
            aggregate: config::Aggregate {
                max_calls: 200,
                max_input_bytes: aggregate_input,
                max_output_bytes: 16_777_216,
                window_seconds: 3600,
            },
            coding: None,
        },
    )
    .unwrap()
}
/// A conversation of the session's organization whose selected connection is ready.
async fn hosted_conversation(pool: &PgPool) -> anyhow::Result<(AppState, Value)> {
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    customer_connection(&state, &app, &cookie, &session, "openai.responses").await?;
    let scope = conversation(
        &state,
        id(&session["user"], "id")?,
        id(&session["organizations"][0], "id")?,
    )
    .await?;
    Ok((state, scope))
}
/// One request of the agent: the same hash on every attempt of that request.
fn request(scope: &Value, hash: &str, input_bytes: i64) -> Value {
    let mut args = reserve(scope);
    args["requestHash"] = json!(format!("{hash:0>64}"));
    args["inputBytes"] = json!(input_bytes);
    args
}

/// A request no call or window can admit answers the too-large refusal, whichever limit it
/// is above, and before any remaining-allowance check: nobody is told to try again later for
/// a request that will never fit. An empty request stays a generic 403: the agent never
/// sends one, so it is nothing a person can act on.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_request_too_large_for_one_call_names_what_helps() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("request_too_large", 2).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        // A 20 000-byte conversation window and a 16 KiB instance window; one admitted call
        // leaves the conversation 10 000 bytes.
        let small = policy(20_000, 16_384);
        permits::reserve(&state, &small, &request(&scope, "a", 10_000)).await?;
        // Above the instance's whole window and above what the conversation has left: the
        // request never fits, so it is not the conversation's used allowance.
        let error = permits::reserve(&state, &small, &request(&scope, "b", 17_000))
            .await
            .unwrap_err();
        assert_refused(error, "model_request_too_large").await;
        // Above the conversation's whole window.
        let error = permits::reserve(&state, &small, &request(&scope, "c", 100_000))
            .await
            .unwrap_err();
        assert_refused(error, "model_request_too_large").await;
        // Above the per-call ceiling with the documented 4 MiB conversation window: the
        // request never fits, so it is `model_request_too_large`, not the conversation's used
        // allowance.
        let error = permits::reserve(&state, &blueprint(), &request(&scope, "d", 3_145_728))
            .await
            .unwrap_err();
        assert_refused(error, "model_request_too_large").await;
        let error = permits::reserve(&state, &blueprint(), &request(&scope, "e", 0))
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::Forbidden), "{error:?}");
        let held: i64 = sqlx::query_scalar("SELECT count(*) FROM model_call_permits")
            .fetch_one(&pool)
            .await?;
        assert_eq!(held, 1, "only the admitted request holds a reservation");
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}
/// The broker's claim of a permit for a wire body of `wire` bytes.
async fn claimed(
    state: &AppState,
    cfg: &config::Config,
    permit: &Value,
    wire: i64,
) -> AppResult<Value> {
    let mut args = claim(permit);
    args["input_bytes"] = json!(wire);
    permits::claim(state, cfg, &args).await
}
/// The broker's receipt for a claimed call.
async fn settle(
    state: &AppState,
    cfg: &config::Config,
    lease: &Value,
    outcome: &str,
    output_bytes: i64,
) -> anyhow::Result<()> {
    let mut args = binding(lease);
    args["outcome"] = json!(outcome);
    args["output_bytes"] = json!(output_bytes);
    if outcome == "completed" {
        args["input_tokens"] = json!(10);
        args["output_tokens"] = json!(5);
    }
    permits::complete(state, cfg, &args).await?;
    Ok(())
}
/// What the conversation's current window counts: (calls, input bytes, output bytes).
pub(crate) async fn window_usage(pool: &PgPool, scope: &Value) -> anyhow::Result<(i64, i64, i64)> {
    let window: Uuid = sqlx::query_scalar(
        "SELECT id FROM model_interactive_budgets WHERE conversation_id=$1 AND deadline>now()",
    )
    .bind(id(scope, "conversationId")?)
    .fetch_one(pool)
    .await?;
    let mut conn = pool.acquire().await?;
    let usage = permits::budget_usage(&mut conn, window, false).await?;
    Ok((usage.get("calls"), usage.get("input"), usage.get("output")))
}
/// The conversation's permits, oldest first: (call, request hash, claimed).
async fn permit_rows(pool: &PgPool, scope: &Value) -> anyhow::Result<Vec<(Uuid, String, bool)>> {
    Ok(sqlx::query_as(
        "SELECT call_id,request_hash,lease_id IS NOT NULL FROM model_call_permits WHERE conversation_id=$1 ORDER BY created_at,call_id",
    )
    .bind(id(scope, "conversationId")?)
    .fetch_all(pool)
    .await?)
}

/// The agent's wait-out reserves one request again on every attempt, with a new call id.
/// Each attempt replaces the session's unclaimed reservation for that request, so 25
/// attempts hold one reservation and count one call. A different request adds its own,
/// and a claimed reservation is never replaced.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_retried_request_holds_one_reservation_and_one_call() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_retry", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        let mut last = Uuid::nil();
        for _ in 0..25 {
            let permit = permits::reserve(&state, &cfg, &request(&scope, "a", 300_000)).await?;
            last = id(&permit, "callId")?;
        }
        assert_eq!(
            permit_rows(&pool, &scope).await?,
            vec![(last, format!("{:0>64}", "a"), false)]
        );
        assert_eq!(window_usage(&pool, &scope).await?.0, 1);
        assert_eq!(window_usage(&pool, &scope).await?.1, 300_000);
        permits::reserve(&state, &cfg, &request(&scope, "c", 1000)).await?;
        assert_eq!(permit_rows(&pool, &scope).await?.len(), 2);
        let attempt = permits::reserve(&state, &cfg, &request(&scope, "a", 300_000)).await?;
        claimed(&state, &cfg, &attempt, 300_000).await?;
        permits::reserve(&state, &cfg, &request(&scope, "a", 300_000)).await?;
        let same: Vec<bool> = permit_rows(&pool, &scope)
            .await?
            .into_iter()
            .filter(|(_, hash, _)| *hash == format!("{:0>64}", "a"))
            .map(|(_, _, claimed)| claimed)
            .collect();
        assert_eq!(same, [true, false], "the claimed attempt stays");
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A call reserves its own input bytes, so two calls of 3,000 bytes fit in an 8 KiB window
/// at once and a third is refused. An empty request or one above the per-call ceiling is
/// refused outright.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_reservation_takes_its_own_input_bytes() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_own_bytes", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = policy(8192, 16_384);
        for hash in ["a", "c"] {
            let permit = permits::reserve(&state, &cfg, &request(&scope, hash, 3000)).await?;
            assert_eq!(permit["policy"]["maxInputBytes"], 3000);
        }
        let third = permits::reserve(&state, &cfg, &request(&scope, "d", 3000)).await;
        assert!(
            matches!(
                third,
                Err(AppError::ModelRefusal(
                    ModelRefusal::ConversationModelBudgetUsed
                ))
            ),
            "{third:?}"
        );
        let empty = permits::reserve(&state, &cfg, &request(&scope, "e", 0)).await;
        assert!(matches!(empty, Err(AppError::Forbidden)), "{empty:?}");
        let large = permits::reserve(&state, &cfg, &request(&scope, "e", 2_097_153)).await;
        assert!(
            matches!(
                large,
                Err(AppError::ModelRefusal(ModelRefusal::ModelRequestTooLarge))
            ),
            "{large:?}"
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The broker measures the provider wire body, which can exceed the request's own size.
/// The claim tops the reservation up to it when the conversation and the instance both
/// have room for the difference, and the lease carries the new bound; otherwise the claim
/// is refused and the permit stays unclaimed.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_claim_tops_up_to_the_wire_size_only_when_there_is_room() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_top_up", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = policy(8192, 10_000);
        let reserved = |call: Uuid| {
            sqlx::query_as::<_, (i64, bool)>(
                "SELECT input_reserved,lease_id IS NOT NULL FROM model_call_permits WHERE call_id=$1",
            )
            .bind(call)
            .fetch_one(&pool)
        };
        let first = permits::reserve(&state, &cfg, &request(&scope, "a", 500)).await?;
        let lease = claimed(&state, &cfg, &first, 800).await?;
        assert_eq!(lease["max_input_bytes"], 800);
        assert_eq!(reserved(id(&first, "callId")?).await?, (800, true));

        // The conversation has 8192 - 800 - 7000 = 392 bytes left.
        let second = permits::reserve(&state, &cfg, &request(&scope, "c", 7000)).await?;
        let refused = claimed(&state, &cfg, &second, 7500).await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert_eq!(reserved(id(&second, "callId")?).await?, (7000, false));
        let lease = claimed(&state, &cfg, &second, 7392).await?;
        assert_eq!(lease["max_input_bytes"], 7392);

        // Another conversation has its whole window, but the instance has
        // 10,000 - 800 - 7392 - 1500 = 308 bytes left.
        let actor = id(&scope, "actorId")?;
        let org = id(&scope, "organizationId")?;
        let other = conversation(&state, actor, org).await?;
        let third = permits::reserve(&state, &cfg, &request(&other, "d", 1500)).await?;
        let refused = claimed(&state, &cfg, &third, 1900).await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert_eq!(reserved(id(&third, "callId")?).await?, (1500, false));
        let lease = claimed(&state, &cfg, &third, 1808).await?;
        assert_eq!(lease["max_input_bytes"], 1808);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// What each receipt charges the conversation, as (calls, input, output). A `failed`
/// receipt with no output byte counts nothing; one with output charges it; `completed`
/// charges its output; `unknown` and `cancelled` keep the whole output reservation until
/// the deadline and then charge their measured output; an expired unclaimed permit counts
/// its call only.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_settled_receipts_charge_their_measured_output() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_usage", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        let call = |hash: &'static str| {
            let (state, cfg, scope) = (&state, &cfg, &scope);
            async move {
                let permit = permits::reserve(state, cfg, &request(scope, hash, 900)).await?;
                anyhow::Ok(claimed(state, cfg, &permit, 1000).await?)
            }
        };
        for hash in ["d", "e", "f"] {
            settle(&state, &cfg, &call(hash).await?, "failed", 0).await?;
        }
        assert_eq!(window_usage(&pool, &scope).await?, (0, 0, 0));
        settle(&state, &cfg, &call("1").await?, "failed", 500).await?;
        assert_eq!(window_usage(&pool, &scope).await?, (1, 1000, 500));
        settle(&state, &cfg, &call("2").await?, "completed", 700).await?;
        assert_eq!(window_usage(&pool, &scope).await?, (2, 2000, 1200));
        let unknown = call("3").await?;
        let reserved = unknown["max_output_bytes"].as_i64().unwrap();
        settle(&state, &cfg, &unknown, "unknown", 400).await?;
        assert_eq!(
            window_usage(&pool, &scope).await?,
            (3, 3000, 1200 + reserved)
        );
        let cancelled = call("4").await?;
        settle(&state, &cfg, &cancelled, "cancelled", 300).await?;
        assert_eq!(
            window_usage(&pool, &scope).await?,
            (4, 4000, 1200 + 2 * reserved)
        );
        // After the deadline, each charges the output bytes the broker measured.
        for held in [&unknown, &cancelled] {
            sqlx::query("UPDATE model_call_permits SET deadline=now() WHERE call_id=$1")
                .bind(id(held, "call_id")?)
                .execute(&pool)
                .await?;
        }
        assert_eq!(window_usage(&pool, &scope).await?, (4, 4000, 1200 + 700));
        let unclaimed = permits::reserve(&state, &cfg, &request(&scope, "5", 900)).await?;
        sqlx::query("UPDATE model_call_permits SET permit_expires_at=now() WHERE call_id=$1")
            .bind(id(&unclaimed, "callId")?)
            .execute(&pool)
            .await?;
        assert_eq!(window_usage(&pool, &scope).await?, (5, 4000, 1900));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The case that started this, with the documented policy: a ten-second broker fault, in
/// which the agent's wait-out tries one message eight times. Four attempts get the broker's
/// 503 before it claims, three are claimed and then refused by an unreachable billing
/// check (settled `failed` with no output byte), one more gets the 503 before the claim.
/// The attempt after recovery is answered, and the conversation has used one call.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_ten_second_broker_fault_leaves_the_message_answered_with_one_call()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_broker_fault", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        // Every attempt is the same request with a new call id.
        let attempt = || request(&scope, "a", 300_000);
        for _ in 0..4 {
            permits::reserve(&state, &cfg, &attempt()).await?;
        }
        for _ in 0..3 {
            let permit = permits::reserve(&state, &cfg, &attempt()).await?;
            let lease = claimed(&state, &cfg, &permit, 302_048).await?;
            settle(&state, &cfg, &lease, "failed", 0).await?;
        }
        permits::reserve(&state, &cfg, &attempt()).await?;
        let answered = permits::reserve(&state, &cfg, &attempt()).await?;
        let lease = claimed(&state, &cfg, &answered, 302_048).await?;
        settle(&state, &cfg, &lease, "completed", 4000).await?;
        assert_eq!(window_usage(&pool, &scope).await?, (1, 302_048, 4000));
        let outcome: String = sqlx::query_scalar(
            "SELECT completion->>'outcome' FROM model_call_permits WHERE call_id=$1",
        )
        .bind(id(&answered, "callId")?)
        .fetch_one(&pool)
        .await?;
        assert_eq!(outcome, "completed");
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Reserves of one request, reserves of other requests and the broker's claim of the
/// request's earlier permit, all at once, ten times over. Nothing deadlocks or fails, one
/// unclaimed reservation of the request remains, and the earlier permit is either claimed
/// (the claim came first) or gone with the claim refused (a retry replaced it first).
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_concurrent_reserves_and_claims_of_one_request_never_deadlock()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_race", 16).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let mut cfg = blueprint();
        // Room for every round's unclaimed reservations of other requests: what is under
        // test is that nothing deadlocks, not the limits.
        cfg.policy.max_calls = 100;
        cfg.policy.max_output_bytes = 16_777_216;
        for round in 0..10 {
            let earlier = permits::reserve(&state, &cfg, &request(&scope, "a", 1000)).await?;
            let mut reserves = Vec::new();
            for k in 0..8 {
                let hash = if k < 6 {
                    "a".to_owned()
                } else {
                    format!("{:x}", 100 * round + k)
                };
                let (state, cfg, args) = (state.clone(), cfg.clone(), request(&scope, &hash, 1000));
                reserves.push(tokio::spawn(async move {
                    permits::reserve(&state, &cfg, &args).await
                }));
            }
            let claim = tokio::spawn({
                let (state, cfg, earlier) = (state.clone(), cfg.clone(), earlier.clone());
                async move { claimed(&state, &cfg, &earlier, 1000).await }
            });
            let done = tokio::time::timeout(std::time::Duration::from_secs(60), async {
                let mut results = Vec::new();
                for reserve in reserves {
                    results.push(reserve.await?);
                }
                anyhow::Ok((results, claim.await?))
            })
            .await??;
            for result in done.0 {
                result?;
            }
            let present: Option<bool> = sqlx::query_scalar(
                "SELECT lease_id IS NOT NULL FROM model_call_permits WHERE call_id=$1",
            )
            .bind(id(&earlier, "callId")?)
            .fetch_optional(&pool)
            .await?;
            match done.1 {
                Ok(lease) => {
                    assert_eq!(present, Some(true), "round {round}");
                    settle(&state, &cfg, &lease, "failed", 0).await?;
                }
                Err(AppError::Forbidden) => assert_eq!(present, None, "round {round}"),
                Err(other) => anyhow::bail!("round {round}: {other:?}"),
            }
            let unclaimed: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM model_call_permits WHERE conversation_id=$1 AND request_hash=$2 AND lease_id IS NULL",
            )
            .bind(id(&scope, "conversationId")?)
            .bind(format!("{:0>64}", "a"))
            .fetch_one(&pool)
            .await?;
            assert_eq!(unclaimed, 1, "round {round}");
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Only the same session's unclaimed reservation for the same request on the same model is
/// replaced. The same request hash from another session of the conversation, from another
/// conversation, for another model or through another provider keeps its reservation.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_replacement_touches_only_the_same_sessions_request() -> anyhow::Result<()> {
    let scratch =
        studio_db::test_util::TestSchema::create("reservation_replacement_key", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        for provider in ["openai.responses", "anthropic.messages"] {
            customer_connection(&state, &app, &cookie, &session, provider).await?;
        }
        let actor = id(&session["user"], "id")?;
        let org = id(&session["organizations"][0], "id")?;
        let scope = conversation(&state, actor, org).await?;
        let cfg = blueprint();
        let other_conversation = conversation(&state, actor, org).await?;
        let mut other_model = request(&scope, "a", 1000);
        other_model["modelId"] = json!("another-fixture-model");
        let mut other_provider = request(&scope, "a", 1000);
        other_provider["provider"] = json!("anthropic.messages");
        let replaced = permits::reserve(&state, &cfg, &request(&scope, "a", 1000)).await?;
        let mut kept = Vec::new();
        for args in [
            request(&other_conversation, "a", 1000),
            other_model,
            other_provider,
        ] {
            kept.push(id(&permits::reserve(&state, &cfg, &args).await?, "callId")?);
        }
        let last = permits::reserve(&state, &cfg, &request(&scope, "a", 1000)).await?;
        kept.push(id(&last, "callId")?);
        kept.sort();
        let mut present: Vec<Uuid> = sqlx::query_scalar("SELECT call_id FROM model_call_permits")
            .fetch_all(&pool)
            .await?;
        present.sort();
        assert_eq!(present, kept);
        assert!(!present.contains(&id(&replaced, "callId")?));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A claim that needs a top-up and a reservation of another request race for the
/// conversation's last room. Exactly one wins, and the window never holds more than it
/// allows.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_top_up_and_a_reservation_never_both_take_the_last_room() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_top_up_race", 8).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        customer_connection(&state, &app, &cookie, &session, "openai.responses").await?;
        let actor = id(&session["user"], "id")?;
        let org = id(&session["organizations"][0], "id")?;
        let cfg = policy(8192, 67_108_864);
        for round in 0..20 {
            let scope = conversation(&state, actor, org).await?;
            // 7,692 bytes are left; the top-up wants 3,500 of them and the reservation 7,000.
            let permit = permits::reserve(&state, &cfg, &request(&scope, "a", 500)).await?;
            let claim = tokio::spawn({
                let (state, cfg, permit) = (state.clone(), cfg.clone(), permit.clone());
                async move { claimed(&state, &cfg, &permit, 4000).await }
            });
            let reserve = tokio::spawn({
                let (state, cfg, args) = (state.clone(), cfg.clone(), request(&scope, "c", 7000));
                async move { permits::reserve(&state, &cfg, &args).await }
            });
            let (claim, reserve) = (claim.await?, reserve.await?);
            match (&claim, &reserve) {
                (
                    Ok(lease),
                    Err(AppError::ModelRefusal(ModelRefusal::ConversationModelBudgetUsed)),
                ) => {
                    assert_eq!(lease["max_input_bytes"], 4000)
                }
                (Err(AppError::Forbidden), Ok(_)) => {}
                other => anyhow::bail!("round {round}: {other:?}"),
            }
            assert!(
                window_usage(&pool, &scope).await?.1 <= 8192,
                "round {round}"
            );
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The broker reads permit P1 (call X, conversation A) to claim it. Before its claim takes
/// a lock, a retry in A replaces P1, and a reservation in conversation B reuses call id X.
/// The claim is refused: it can only ever claim the permit its token names. Conversation
/// B stays within its window.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_stale_claim_never_takes_a_reused_call_id() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_stale_claim", 8).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        customer_connection(&state, &app, &cookie, &session, "openai.responses").await?;
        let actor = id(&session["user"], "id")?;
        let org = id(&session["organizations"][0], "id")?;
        let cfg = policy(8192, 67_108_864);
        let (a, b) = (
            conversation(&state, actor, org).await?,
            conversation(&state, actor, org).await?,
        );
        let p1 = permits::reserve(&state, &cfg, &request(&a, "a", 4000)).await?;
        permits::reserve(&state, &cfg, &request(&b, "b", 8000)).await?;
        let mut reused = request(&b, "c", 100);
        reused["callId"] = p1["callId"].clone();
        // Every path takes the organization row first, so holding it queues the three in
        // the order they start.
        let mut holder = pool.begin().await?;
        sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .execute(&mut *holder)
            .await?;
        let steps: [std::pin::Pin<Box<dyn Future<Output = AppResult<()>> + Send>>; 3] = [
            Box::pin({
                let (state, cfg, args) = (state.clone(), cfg.clone(), request(&a, "a", 4000));
                async move { permits::reserve(&state, &cfg, &args).await.map(|_| ()) }
            }),
            Box::pin({
                let (state, cfg) = (state.clone(), cfg.clone());
                async move { permits::reserve(&state, &cfg, &reused).await.map(|_| ()) }
            }),
            Box::pin({
                let (state, cfg, p1) = (state.clone(), cfg.clone(), p1.clone());
                async move { claimed(&state, &cfg, &p1, 4000).await.map(|_| ()) }
            }),
        ];
        let mut queued = Vec::new();
        for step in steps {
            queued.push(tokio::spawn(step));
            while sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock' AND datname=current_database()",
            )
            .fetch_one(&pool)
            .await?
                < queued.len() as i64
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
        holder.commit().await?;
        let claim = queued.pop().unwrap().await?;
        for reserve in queued {
            reserve.await??;
        }
        assert!(matches!(claim, Err(AppError::Forbidden)), "{claim:?}");
        let (_, input, _) = window_usage(&pool, &b).await?;
        assert_eq!(input, 8100);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Moves time `seconds` forward for every unclaimed hold, by moving each permit's expiry
/// back by that much.
async fn advance(pool: &PgPool, seconds: f64) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE model_call_permits SET permit_expires_at=permit_expires_at-make_interval(secs=>$1)",
    )
    .bind(seconds)
    .execute(pool)
    .await?;
    Ok(())
}
/// A permit's unclaimed expiry, if its row still exists.
async fn expiry(
    pool: &PgPool,
    permit: &Value,
) -> anyhow::Result<Option<chrono::DateTime<chrono::Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT permit_expires_at FROM model_call_permits WHERE call_id=$1")
            .bind(id(permit, "callId")?)
            .fetch_optional(pool)
            .await?,
    )
}
/// Seconds until a permit's unclaimed expiry, by the database's clock.
async fn left(pool: &PgPool, permit: &Value) -> anyhow::Result<f64> {
    Ok(sqlx::query_scalar(
        "SELECT extract(epoch FROM permit_expires_at-now())::float8 FROM model_call_permits WHERE call_id=$1",
    )
    .bind(id(permit, "callId")?)
    .fetch_one(pool)
    .await?)
}

/// Waits until `count` sessions wait on a lock (`advisory` only: on an advisory lock).
async fn waiting(pool: &PgPool, count: i64, advisory: bool) -> anyhow::Result<()> {
    let query = if advisory {
        "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND NOT granted"
    } else {
        "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock' AND datname=current_database()"
    };
    while sqlx::query_scalar::<_, i64>(query).fetch_one(pool).await? < count {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    Ok(())
}
/// The lock every reservation of the instance takes before the aggregate row.
const AGGREGATE_LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended('tenant-fixture',713502332))";

/// Retries 44 s and 49.5 s after the first reservation (66 s and 60.5 s left) replace it
/// and inherit its expiry, at no further call. Retries at 50.5 s (59.5 s left) and 111 s
/// (expired) leave the earlier row counting its call and holding no bytes, and get a fresh
/// 110 s. Every retry can still be claimed 59 s later, and the request is held once.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_retry_inherits_the_hold_only_with_more_than_a_minute_left() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("reservation_hold_age", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        let mut calls = 0;
        for (n, (hash, after, inherits)) in [
            ("44", 44.0, true),
            ("495", 49.5, true),
            ("505", 50.5, false),
            ("111", 111.0, false),
        ]
        .into_iter()
        .enumerate()
        {
            let first = permits::reserve(&state, &cfg, &request(&scope, hash, 1000)).await?;
            advance(&pool, after).await?;
            let held_until = expiry(&pool, &first).await?;
            let retry = permits::reserve(&state, &cfg, &request(&scope, hash, 1000)).await?;
            if inherits {
                calls += 1;
                assert_eq!(expiry(&pool, &first).await?, None, "{hash}");
                assert_eq!(expiry(&pool, &retry).await?, held_until, "{hash}");
            } else {
                calls += 2;
                assert!(left(&pool, &first).await? <= 0.0, "{hash}");
                assert!(left(&pool, &retry).await? > 109.0, "{hash}");
            }
            assert!(left(&pool, &retry).await? > 59.9, "{hash}");
            let (counted, input, _) = window_usage(&pool, &scope).await?;
            assert_eq!((counted, input), (calls, 1000 * (n as i64 + 1)), "{hash}");
            advance(&pool, 59.0).await?;
            claimed(&state, &cfg, &retry, 1000).await?;
            assert_eq!(window_usage(&pool, &scope).await?.0, calls, "{hash}");
        }
        assert_eq!(calls, 6);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The agent's wait-out (pauses of 0.25 s doubling to 2 s, no attempt after 45 s) holds one
/// reservation at one call, and its last attempt, at 43.75 s, can be claimed 59 s later.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_the_last_attempt_of_a_wait_out_is_claimable_for_a_minute() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_last_attempt", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        let (mut elapsed, mut pause) = (0.0, 0.25);
        let last = loop {
            let permit = permits::reserve(&state, &cfg, &request(&scope, "a", 300_000)).await?;
            if elapsed + pause > 45.0 {
                break permit;
            }
            advance(&pool, pause).await?;
            elapsed += pause;
            pause = f64::min(pause * 2.0, 2.0);
        };
        assert_eq!(elapsed, 43.75);
        assert_eq!(permit_rows(&pool, &scope).await?.len(), 1);
        advance(&pool, 59.0).await?;
        claimed(&state, &cfg, &last, 302_048).await?;
        assert_eq!(window_usage(&pool, &scope).await?.0, 1);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A retry with 60.5 s left that waits 1 s on the conversation lock, or 1 s on the
/// instance's aggregate lock, reads the time after the wait: it does not inherit, and its
/// permit can be claimed for more than a minute.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_retry_held_on_a_lock_still_gets_a_minute() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_lock_wait", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        let conversation_lock = format!(
            "SELECT pg_advisory_xact_lock(hashtextextended('{}',413920577))",
            id(&scope, "conversationId")?
        );
        for (hash, lock) in [("c", conversation_lock.as_str()), ("d", AGGREGATE_LOCK)] {
            let first = permits::reserve(&state, &cfg, &request(&scope, hash, 1000)).await?;
            advance(&pool, 49.5).await?;
            let mut holder = pool.begin().await?;
            sqlx::query(lock).execute(&mut *holder).await?;
            let retry = tokio::spawn({
                let (state, cfg, args) = (state.clone(), cfg.clone(), request(&scope, hash, 1000));
                async move { permits::reserve(&state, &cfg, &args).await }
            });
            waiting(&pool, 1, false).await?;
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            holder.commit().await?;
            let retry = retry.await??;
            assert!(left(&pool, &first).await? <= 0.0, "{hash}");
            assert!(left(&pool, &retry).await? > 109.0, "{hash}");
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Two retries of one request, queued together across the floor: the first finds 61 s
/// left and inherits; the second, held on the aggregate lock while 2 s pass, finds 59 s
/// left on the first one's permit, retires it and starts fresh. The retired permit's claim
/// is refused and the second's succeeds; the window counts both calls and one request.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_two_retries_across_the_floor_inherit_then_retire() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_straddle", 8).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        customer_connection(&state, &app, &cookie, &session, "openai.responses").await?;
        let actor = id(&session["user"], "id")?;
        let org = id(&session["organizations"][0], "id")?;
        let scope = conversation(&state, actor, org).await?;
        let cfg = blueprint();
        let first = permits::reserve(&state, &cfg, &request(&scope, "a", 1000)).await?;
        advance(&pool, 49.0).await?;
        let retry = || {
            let (state, cfg, args) = (state.clone(), cfg.clone(), request(&scope, "a", 1000));
            tokio::spawn(async move { permits::reserve(&state, &cfg, &args).await })
        };
        // Both queue on the organization row, which every reservation takes first.
        let mut organization = pool.begin().await?;
        sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .execute(&mut *organization)
            .await?;
        let one = retry();
        waiting(&pool, 1, false).await?;
        let two = retry();
        waiting(&pool, 2, false).await?;
        // The first stops at the aggregate lock; a second holder queues behind it there, so
        // it holds the second retry at the same place after the first commits.
        let mut aggregate = pool.begin().await?;
        sqlx::query(AGGREGATE_LOCK).execute(&mut *aggregate).await?;
        organization.commit().await?;
        waiting(&pool, 1, true).await?;
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let behind = tokio::spawn({
            let pool = pool.clone();
            async move {
                let mut tx = pool.begin().await?;
                sqlx::query(AGGREGATE_LOCK).execute(&mut *tx).await?;
                let _ = released.await;
                tx.commit().await?;
                anyhow::Ok(())
            }
        });
        waiting(&pool, 2, true).await?;
        aggregate.commit().await?;
        let one = one.await??;
        waiting(&pool, 1, true).await?;
        assert_eq!(expiry(&pool, &first).await?, None);
        assert!(left(&pool, &one).await? > 60.0);
        advance(&pool, 2.0).await?;
        let _ = release.send(());
        behind.await??;
        let two = two.await??;
        assert!(left(&pool, &one).await? <= 0.0);
        assert!(left(&pool, &two).await? > 109.0);
        assert_eq!(window_usage(&pool, &scope).await?.0, 2);
        assert!(matches!(
            claimed(&state, &cfg, &one, 1000).await,
            Err(AppError::Forbidden)
        ));
        claimed(&state, &cfg, &two, 1000).await?;
        assert_eq!(window_usage(&pool, &scope).await?.1, 1000);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A retry late in its earlier reservation's lifetime, of a request near the room left, is
/// admitted: the earlier row holds no more bytes once it is not replaced. Another request
/// that does not fit beside it is still refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_late_retry_near_the_room_is_admitted_and_held_once() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_hold_room", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = policy(8192, 67_108_864);
        permits::reserve(&state, &cfg, &request(&scope, "a", 5000)).await?;
        advance(&pool, 50.5).await?;
        let retry = permits::reserve(&state, &cfg, &request(&scope, "a", 5000)).await?;
        let (calls, input, _) = window_usage(&pool, &scope).await?;
        assert_eq!((calls, input), (2, 5000));
        assert!(matches!(
            permits::reserve(&state, &cfg, &request(&scope, "b", 3193)).await,
            Err(AppError::ModelRefusal(
                ModelRefusal::ConversationModelBudgetUsed
            ))
        ));
        claimed(&state, &cfg, &retry, 5000).await?;
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// One conversation keeps two 2 MiB requests reserved and never sends them, re-sending
/// each when its hold ends (every 110 s). It holds 4 MiB at each renewal, pays 2 calls per
/// 110 s, and is refused at 1,100 s by the window's 20 calls.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_held_request_pays_a_call_per_unclaimed_lifetime() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_holder", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        let mut seconds = 0;
        'held: loop {
            for hash in ["a", "b"] {
                match permits::reserve(&state, &cfg, &request(&scope, hash, 2_097_152)).await {
                    Ok(_) => {}
                    Err(AppError::ModelRefusal(ModelRefusal::ConversationModelBudgetUsed)) => {
                        break 'held;
                    }
                    Err(error) => anyhow::bail!("at {seconds} s: {error:?}"),
                }
            }
            let (calls, input, _) = window_usage(&pool, &scope).await?;
            assert_eq!(
                (calls, input),
                (2 * (seconds / 110 + 1), 4_194_304),
                "at {seconds} s"
            );
            anyhow::ensure!(seconds < 3000, "still held at {seconds} s");
            advance(&pool, 110.0).await?;
            seconds += 110;
        }
        assert_eq!(seconds, 1100);
        assert_eq!(window_usage(&pool, &scope).await?, (20, 0, 0));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Sixteen conversations each keep two 2 MiB requests reserved, the instance's whole 64 MiB,
/// re-sending each when its hold ends. They pay 32 calls per 110 s, so the instance's 200
/// calls run out: 8 more are admitted at 660 s, none at 770 s, and then nothing is held.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_holders_of_the_whole_instance_are_bounded_by_its_calls() -> anyhow::Result<()> {
    let scratch =
        studio_db::test_util::TestSchema::create("reservation_instance_holders", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        customer_connection(&state, &app, &cookie, &session, "openai.responses").await?;
        let actor = id(&session["user"], "id")?;
        let org = id(&session["organizations"][0], "id")?;
        let cfg = blueprint();
        let mut holders = Vec::new();
        for _ in 0..16 {
            holders.push(conversation(&state, actor, org).await?);
        }
        let mut admitted = Vec::new();
        for _ in 0..8 {
            let mut now = 0;
            for scope in &holders {
                for hash in ["a", "b"] {
                    match permits::reserve(&state, &cfg, &request(scope, hash, 2_097_152)).await {
                        Ok(_) => now += 1,
                        Err(AppError::ModelRefusal(ModelRefusal::InstanceModelBudgetUsed)) => {}
                        Err(error) => anyhow::bail!("{error:?}"),
                    }
                }
            }
            admitted.push(now);
            advance(&pool, 110.0).await?;
        }
        // Every 110 s from 0 s to 770 s.
        assert_eq!(admitted, [32, 32, 32, 32, 32, 32, 8, 0]);
        let aggregate: Uuid = sqlx::query_scalar(
            "SELECT id FROM model_aggregate_budgets WHERE tenant_id='tenant-fixture' AND deadline>now()",
        )
        .fetch_one(&pool)
        .await?;
        let usage = permits::budget_usage(&mut *pool.acquire().await?, aggregate, true).await?;
        assert_eq!(usage.get::<i64, _>("calls"), 200);
        assert_eq!(usage.get::<i64, _>("input"), 0);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A 45 s outage the wait-out does not outlast: its attempts hold one reservation at one
/// call, which keeps the request's bytes until 110 s after the first. The person sends the
/// message again after recovery: it gets a fresh permit, is answered at once, and the
/// window counts 2 calls.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_45_second_outage_holds_one_call_and_a_resend_is_answered() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("reservation_long_outage", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = blueprint();
        let (mut elapsed, mut pause) = (0.0, 0.25);
        loop {
            permits::reserve(&state, &cfg, &request(&scope, "a", 300_000)).await?;
            if elapsed + pause > 45.0 {
                break;
            }
            advance(&pool, pause).await?;
            elapsed += pause;
            pause = f64::min(pause * 2.0, 2.0);
        }
        assert_eq!(permit_rows(&pool, &scope).await?.len(), 1);
        advance(&pool, 109.0 - elapsed).await?;
        assert_eq!(window_usage(&pool, &scope).await?.1, 300_000);
        advance(&pool, 2.0).await?;
        assert_eq!(window_usage(&pool, &scope).await?, (1, 0, 0));
        let resent = permits::reserve(&state, &cfg, &request(&scope, "a", 300_000)).await?;
        assert!(left(&pool, &resent).await? > 109.0);
        let lease = claimed(&state, &cfg, &resent, 302_048).await?;
        settle(&state, &cfg, &lease, "completed", 4000).await?;
        assert_eq!(window_usage(&pool, &scope).await?, (2, 302_048, 4000));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Model admission answers while every connection of the shared pool is held, as by a
/// background job or slow reads (Foundry, 2026-11-25): reserve, claim and settle run on the
/// admission pool, authorization checks included.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_admission_answers_while_the_shared_pool_is_full() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("admission_pool", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (seeded, scope) = hosted_conversation(&pool).await?;
        let shared = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(500))
            .connect_with((*pool.connect_options()).clone())
            .await?;
        let held = shared.acquire().await?;
        let starved = super::admission_pool::over(&seeded, &shared);
        let cfg = policy(8192, 16_384);
        let refused = permits::reserve(&starved, &cfg, &request(&scope, "a", 800)).await;
        assert!(refused.is_err(), "the shared pool is full");
        let admission = super::admission_pool::over(&starved, &pool);
        let permit = permits::reserve(&admission, &cfg, &request(&scope, "a", 800)).await?;
        let lease = claimed(&admission, &cfg, &permit, 800).await?;
        settle(&admission, &cfg, &lease, "completed", 100).await?;
        drop(held);
        shared.close().await;
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A claim within its reservation does not wait for the instance's aggregate window, which
/// every reservation locks; a claim that tops up still waits for it (Foundry, 2026-11-25:
/// claims gave up behind slow reservations).
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_claim_within_its_reservation_never_waits_for_the_windows() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("claim_unlocked", 6).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = policy(8192, 16_384);
        let within = permits::reserve(&state, &cfg, &request(&scope, "a", 800)).await?;
        let above = permits::reserve(&state, &cfg, &request(&scope, "b", 800)).await?;
        // A reservation in progress elsewhere holds the instance's window.
        let mut holder = pool.begin().await?;
        sqlx::query("SELECT id FROM model_aggregate_budgets FOR UPDATE")
            .execute(&mut *holder)
            .await?;
        let lease = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            claimed(&state, &cfg, &within, 700),
        )
        .await
        .expect("a claim within its reservation does not wait for the window")?;
        assert_eq!(lease["max_input_bytes"], 800);
        let topping_up = tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            claimed(&state, &cfg, &above, 900),
        )
        .await;
        assert!(topping_up.is_err(), "a top-up waits for the window");
        holder.rollback().await?;
        let lease = claimed(&state, &cfg, &above, 900).await?;
        assert_eq!(lease["max_input_bytes"], 900);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A reservation behind a lock held elsewhere waits for it in 5 s attempts, so a hold that
/// clears in time goes through; a longer one answers 503 in about 25 s, inside the agent's
/// 30 s cutoff, instead of holding its connection and the organization row past it (local
/// stack, 2026-11-26).
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_reservation_behind_a_held_lock_waits_then_answers_busy_in_time()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reserve_lock_wait", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = policy(8192, 16_384);
        let lock = "LOCK TABLE model_call_permits IN ACCESS EXCLUSIVE MODE";
        let mut short = pool.begin().await?;
        sqlx::query(lock).execute(&mut *short).await?;
        let release = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(8)).await;
            short.rollback().await
        });
        permits::reserve(&state, &cfg, &request(&scope, "a", 800)).await?;
        release.await??;

        let mut held = pool.begin().await?;
        sqlx::query(lock).execute(&mut *held).await?;
        let started = std::time::Instant::now();
        let refused = tokio::time::timeout(
            std::time::Duration::from_secs(35),
            permits::reserve(&state, &cfg, &request(&scope, "b", 800)),
        )
        .await
        .expect("the reservation stops waiting on its own")
        .expect_err("the lock is still held");
        assert!(matches!(refused, AppError::Unavailable(_)), "{refused:?}");
        let waited = started.elapsed();
        assert!(
            waited >= std::time::Duration::from_secs(20)
                && waited < std::time::Duration::from_secs(28),
            "{waited:?}"
        );
        held.rollback().await?;
        permits::reserve(&state, &cfg, &request(&scope, "b", 800)).await?;
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Today's hosted OpenAI reservation: 64 bytes per token plus framing, stored on the permit.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_todays_hosted_reservation_charge_is_stored_on_the_permit() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("reservation_charge", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, scope) = hosted_conversation(&pool).await?;
        let cfg = policy(8192, 16_384);
        let permit = permits::reserve(&state, &cfg, &request(&scope, "a", 500)).await?;
        let reserved = 16 * 1024 + 1024 * 64;
        assert_eq!(permit["outputBytes"], reserved);
        let stored: i64 =
            sqlx::query_scalar("SELECT output_reserved FROM model_call_permits WHERE call_id=$1")
                .bind(id(&permit, "callId")?)
                .fetch_one(&pool)
                .await?;
        assert_eq!(stored, reserved);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}
