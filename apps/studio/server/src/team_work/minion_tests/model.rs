//! Model admission retains the same principal and live generation as tool callbacks.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

pub(super) async fn exercise(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    grant: Uuid,
    binding: Uuid,
    identity: (&str, &str),
) -> anyhow::Result<()> {
    let authority = "isolated-model-broker-authority-not-production-0000000";
    let config = json!({"tenant_id":"minion-contract","binding":{
        "project_id":"oss-foundry","location":"global","model_id":"gemini-4-argon",
        "service_account":"foundry-vertex@oss-foundry.iam.gserviceaccount.com"}});
    let policy = json!({"max_calls":4,"max_input_bytes":8192,"max_output_bytes":8192,
        "max_output_tokens":512,"duration_seconds":3600,"aggregate":{
        "max_calls":8,"max_input_bytes":16384,"max_output_bytes":16384,"window_seconds":3600}});
    // This contract test runs alone in an isolated process/schema.
    unsafe {
        std::env::set_var("STUDIO_VERTEX_BINDING_JSON", config.to_string());
        std::env::set_var("STUDIO_VERTEX_POLICY_JSON", policy.to_string());
        std::env::set_var("STUDIO_VERTEX_TRANSPORT", "broker");
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", authority);
    }
    let connection = Uuid::new_v4();
    sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,authorized_by,is_default) VALUES($1,$2,'minion-contract','google.vertex.chat','platform','Isolated model','active',$3,$4,true)")
        .bind(connection).bind(org).bind(config["binding"].clone()).bind(actor).execute(&state.pool).await?;
    let app = crate::router(state.clone());
    let scope = json!({"organizationId":org,"conversationId":conversation,"actorId":actor,
        "sessionId":"minion-session","externalGrantId":grant});
    let args = json!({"hostedBroker":true,"scope":scope,"callId":Uuid::new_v4(),
        "requestHash":"a".repeat(64),"provider":"google.vertex.chat","modelId":"gemini-4-argon",
        "inputBytes":100,"requestedOutputTokens":128});
    let reserve = |args: Value| {
        app.clone().oneshot(
            Request::post(format!(
                "/internal/agent/conversations/{conversation}/operations"
            ))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", identity.1))
            .header(
                "x-adam-tool-assertion",
                assertion(identity.0, org, conversation, actor, grant),
            )
            .header(BINDING_HEADER, binding.to_string())
            .body(Body::from(
                json!({"capability":"budget.reserve","arguments":args}).to_string(),
            ))
            .unwrap(),
        )
    };
    let mut forged = args.clone();
    forged["scope"]["actorId"] = json!(Uuid::new_v4());
    assert_eq!(reserve(forged).await?.status(), StatusCode::FORBIDDEN);
    let response = reserve(args.clone()).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let receipt: Value = serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?)?;
    let permit = receipt["callPermit"]
        .as_str()
        .expect("single-use model permit");
    let stored: Value = sqlx::query_scalar("SELECT scope FROM model_call_permits WHERE call_id=$1")
        .bind(args["callId"].as_str().unwrap().parse::<Uuid>()?)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(stored["sandboxBindingId"], json!(binding));
    let authorize = |selected_binding: Uuid| {
        app.clone().oneshot(
            Request::post("/internal/agent/model/authorize")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {}", identity.1))
                .header(BINDING_HEADER, selected_binding.to_string())
                .body(Body::from(json!({"permit":permit}).to_string()))
                .unwrap(),
        )
    };
    assert_eq!(authorize(binding).await?.status(), StatusCode::OK);
    assert!(!authorize(Uuid::new_v4()).await?.status().is_success());
    // Revocation terminates both model use and later callbacks, despite an unexpired permit.
    sqlx::query("UPDATE team_delivery_bindings SET state='revoked' WHERE id=$1")
        .bind(binding)
        .execute(&state.pool)
        .await?;
    assert!(!authorize(binding).await?.status().is_success());
    sqlx::query("UPDATE team_delivery_bindings SET state='active' WHERE id=$1")
        .bind(binding)
        .execute(&state.pool)
        .await?;
    // This restoration is fixture state only, before the owning lifecycle tests continue.
    Ok(())
}
