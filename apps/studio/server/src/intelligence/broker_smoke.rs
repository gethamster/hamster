//! A bounded real PostgreSQL/HTTP regression in a private schema.
use super::*;
#[path = "channels/email_smoke.rs"]
mod email_smoke;
#[path = "broker/recovery_smoke.rs"]
mod recovery_smoke;
#[path = "broker/shared_creation_smoke.rs"]
mod shared_creation_smoke;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires isolated TEST_DATABASE_URL; run this smoke alone"]
async fn postgres_broker_recovery_authorization_smoke() -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let url = std::env::var("TEST_DATABASE_URL")?;
    let scratch = studio_db::test_util::TestSchema::create("intelligence_broker", 8).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone(), url).await;
    scratch.drop().await?;
    result
}
async fn request(
    state: &AppState,
    capability: &str,
    args: Value,
    claim_capability: &str,
    expired: bool,
) -> anyhow::Result<(StatusCode, Value)> {
    let secret = studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?;
    let now = Utc::now().timestamp();
    let token = crate::identity_fixture::proof(
        &json!({"iss":"system-agent","aud":"studio-broker","sub":"system-agent-channel-broker","iat":if expired{now-120}else{now},"exp":if expired{now-60}else{now+60},"capability":claim_capability}),
        secret.as_bytes(),
    )?;
    let response = router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/agent/broker")
                .header("content-type", "application/json")
                .header("x-system-broker-assertion", token)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::from(
                    json!({"capability":capability,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}
async fn ok(state: &AppState, capability: &str, args: Value) -> anyhow::Result<Value> {
    let (status, result) = request(state, capability, args, capability, false).await?;
    anyhow::ensure!(status == StatusCode::OK, "{capability}: {status} {result}");
    Ok(result)
}
async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    studio_db::migrate(&pool).await?;
    let secret = Uuid::new_v4().to_string();
    let config = crate::config::Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:0".parse()?,
        database_url: url,
        public_origin: "http://localhost".into(),
        web_dir: "web/dist".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "broker-smoke".into(),
        smoke_token: None,
        local_container: false,
        agent_oauth_clients: vec![],
        harness_service_secret: Some(secret.clone()),
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let resource = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Broker smoke owner')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)",
    )
    .bind(resource)
    .bind(org)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // This ignored smoke runs alone in a single-thread test process; no environment changes escape it.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", &secret);
        std::env::set_var("STUDIO_RETAINED_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":"broker-smoke","projectId":"chief","runtimeUrl":"http://127.0.0.1:17511/","applicationId":"system-agent","applicationRevision":"smoke-revision"}}).to_string());
        std::env::set_var("STUDIO_CHANNEL_CONNECTIONS_JSON", "[]");
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":"broker-smoke","projectId":"chief","runtimeUrl":"http://127.0.0.1:17511","applicationId":"system-agent","revision":"smoke-revision"}}).to_string());
    }
    crate::intelligence::runtime_affinity::smoke::legacy_dns(&state, org, actor).await?;
    let conversation = crate::integrations::conversations::ensure_isolated(
        &state,
        actor,
        org,
        Some(resource),
        None,
        "broker-smoke",
    )
    .await?;
    channels::bind_session(&state, conversation, "native-broker-smoke").await?;
    let scope = json!({"organizationId":org,"conversationId":conversation,"actorId":actor,"sessionId":"native-broker-smoke"});
    assert_eq!(
        request(&state, "event.enqueue", json!({}), "event.enqueue", true)
            .await?
            .0,
        StatusCode::UNAUTHORIZED
    );
    let observed=ok(&state,"event.enqueue",json!({"scope":scope,"resourceId":conversation,"producer":"system-agent:committed-runtime","operationId":"native-committed-smoke","direction":"observe","kind":"message.completed","payload":{"sessionId":"native-broker-smoke","eventId":"native-committed-smoke","eventType":"message.completed"}})).await?;
    assert_eq!(
        observed["state"], "complete",
        "verified committed metadata is recorded"
    );
    let mut step_scope = scope.clone();
    step_scope["authority"] = json!("emitting-step");
    step_scope["turnId"] = json!("turn-smoke");
    step_scope["turnSequence"] = json!(7);
    let question = json!({"scope":step_scope,"resourceId":conversation,"producer":"system-agent:committed-runtime","operationId":"native-question-step-smoke","direction":"observe","kind":"input.requested","payload":{"sessionId":"native-broker-smoke","eventId":"native-question-step-smoke","eventType":"input.requested","inputRequestIds":["actual-request-smoke"]}});
    let question_receipt = ok(&state, "event.enqueue", question.clone()).await?;
    let proof: Value = sqlx::query_scalar("SELECT context FROM intelligence_events WHERE id=$1")
        .bind(c::id(&question_receipt, "id")?)
        .fetch_one(&pool)
        .await?;
    assert_eq!(proof["scope"]["turnId"], "turn-smoke");
    assert_eq!(proof["respondentId"], scope["actorId"]);
    assert_eq!(
        ok(&state, "event.enqueue", question.clone()).await?["id"],
        question_receipt["id"]
    );
    let mut rewritten = question.clone();
    rewritten["scope"]["turnId"] = json!("another-turn");
    assert_eq!(
        request(&state, "event.enqueue", rewritten, "event.enqueue", false)
            .await?
            .0,
        StatusCode::CONFLICT
    );
    let mut legacy = question.clone();
    legacy["operationId"] = json!("legacy-question-smoke");
    legacy["payload"]["eventId"] = json!("legacy-question-smoke");
    legacy["scope"].as_object_mut().unwrap().remove("authority");
    let old = ok(&state, "event.enqueue", legacy.clone()).await?;
    legacy["scope"]["authority"] = json!("emitting-step");
    ok(&state, "event.enqueue", legacy).await?;
    let empty: Value = sqlx::query_scalar("SELECT context FROM intelligence_events WHERE id=$1")
        .bind(c::id(&old, "id")?)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        empty,
        json!({}),
        "Old unbound events never acquire a guessed responder"
    );
    shared_creation_smoke::exercise(&state, actor, org).await?;
    crate::intelligence::presentation::runtime_limit_smoke::exercise(&state, actor, org).await?;
    email_smoke::exercise(&state, actor, org, resource)
        .await
        .map_err(|e| anyhow::anyhow!("email regression: {e:#}"))?;
    Ok(())
}
