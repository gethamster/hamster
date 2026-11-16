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
        "max_calls":8,"max_input_bytes":16384,"max_output_bytes":16384,"window_seconds":3600},
        "coding":{"max_calls":3,"max_output_tokens":1024,"aggregate":{"max_calls":5}}});
    // This contract test runs alone in an isolated process/schema.
    unsafe {
        std::env::set_var("STUDIO_VERTEX_BINDING_JSON", config.to_string());
        std::env::set_var("STUDIO_VERTEX_POLICY_JSON", policy.to_string());
        std::env::set_var("STUDIO_VERTEX_TRANSPORT", "broker");
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", authority);
        std::env::set_var("STUDIO_HOSTED_CODING", "1");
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
    coding_class(state, conversation, &args, &reserve).await
}

/// Answer of one reservation: its status and its refusal code, if any.
async fn outcome(response: axum::response::Response) -> anyhow::Result<(StatusCode, Value)> {
    let status = response.status();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?).unwrap_or_default();
    Ok((status, body["code"].clone()))
}

/// The built-in coding session's calls (`class: "coding"`) count apart from the
/// conversation's own calls, in both directions, and in their own share of the aggregate.
async fn coding_class<F, R>(
    state: &AppState,
    conversation: Uuid,
    args: &Value,
    reserve: &F,
) -> anyhow::Result<()>
where
    F: Fn(Value) -> R,
    R: std::future::Future<Output = Result<axum::response::Response, std::convert::Infallible>>,
{
    let pool = &state.pool;
    let call = |class: Option<Value>| {
        let mut call = args.clone();
        call["callId"] = json!(Uuid::new_v4());
        // A distinct request each time: a retry of the same request would replace its
        // unclaimed permit instead of adding a call.
        call["requestHash"] = json!(format!(
            "{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        ));
        if let Some(class) = class {
            call["class"] = class;
        }
        call
    };
    let coding = || call(Some(json!("coding")));
    // An unclaimed permit holds the window's output until it lapses.
    let lapse = || async {
        sqlx::query(
            "UPDATE model_call_permits SET permit_expires_at=now() WHERE claimed_at IS NULL",
        )
        .execute(pool)
        .await
    };
    let used = (
        StatusCode::CONFLICT,
        json!("conversation_model_budget_used"),
    );
    // A class other than `coding` is refused.
    for other in [json!("conversation"), json!("other"), json!(7)] {
        assert_eq!(
            reserve(call(Some(other))).await?.status(),
            StatusCode::FORBIDDEN
        );
    }
    // Without `class`, the conversation's window allows its 4 calls (one is already made).
    for _ in 0..3 {
        lapse().await?;
        assert_eq!(reserve(call(None)).await?.status(), StatusCode::OK);
    }
    lapse().await?;
    assert_eq!(outcome(reserve(call(None)).await?).await?, used);
    // A coding call keeps the policy's per-call input limit (8192 here).
    let mut large = coding();
    large["inputBytes"] = json!(8193);
    assert_eq!(
        outcome(reserve(large).await?).await?,
        (StatusCode::CONFLICT, json!("model_request_too_large"))
    );
    // A used conversation window leaves the coding window open: 3 calls, then refused.
    // These reservations come from no live turn: Studio ties a reservation to the
    // conversation's harness session and the thread's active binding, never to a turn.
    for _ in 0..3 {
        assert_eq!(reserve(coding()).await?.status(), StatusCode::OK);
    }
    assert_eq!(outcome(reserve(coding()).await?).await?, used);
    let windows: Vec<(String, i64, i32, i64)> = sqlx::query_as("SELECT b.class,count(p.call_id),b.max_calls,b.max_output_tokens FROM model_interactive_budgets b LEFT JOIN model_call_permits p ON p.interactive_budget_id=b.id WHERE b.conversation_id=$1 GROUP BY b.id ORDER BY b.class")
        .bind(conversation).fetch_all(pool).await?;
    assert_eq!(
        windows,
        vec![
            ("coding".into(), 3, 3, 1024),
            ("conversation".into(), 4, 4, 512)
        ]
    );
    let classes: Vec<(String, i64)> = sqlx::query_as("SELECT p.class,count(*) FROM model_call_permits p JOIN model_interactive_budgets b ON b.id=p.interactive_budget_id WHERE p.conversation_id=$1 AND p.class=b.class GROUP BY p.class ORDER BY p.class")
        .bind(conversation).fetch_all(pool).await?;
    assert_eq!(
        classes,
        vec![("coding".into(), 3), ("conversation".into(), 4)]
    );
    // An ended coding window reopens on the next coding call; the conversation's stays used.
    sqlx::query(
        "ALTER TABLE model_interactive_budgets DISABLE TRIGGER preserve_hosted_interactive_budget",
    )
    .execute(pool)
    .await?;
    sqlx::query("UPDATE model_interactive_budgets SET deadline=now()-interval '1 second' WHERE conversation_id=$1 AND class='coding'")
        .bind(conversation).execute(pool).await?;
    sqlx::query(
        "ALTER TABLE model_interactive_budgets ENABLE TRIGGER preserve_hosted_interactive_budget",
    )
    .execute(pool)
    .await?;
    assert_eq!(reserve(coding()).await?.status(), StatusCode::OK);
    lapse().await?;
    assert_eq!(outcome(reserve(call(None)).await?).await?, used);
    // The instance allows 5 coding calls per aggregate window, whatever the conversation
    // count (4 of 8) has left.
    assert_eq!(reserve(coding()).await?.status(), StatusCode::OK);
    assert_eq!(
        outcome(reserve(coding()).await?).await?,
        (StatusCode::CONFLICT, json!("instance_model_budget_used"))
    );
    let aggregate: Uuid =
        sqlx::query_scalar("SELECT id FROM model_aggregate_budgets WHERE deadline>now()")
            .fetch_one(pool)
            .await?;
    let mut conn = pool.acquire().await?;
    let conversations = crate::model_access::budget_usage(&mut conn, aggregate, true).await?;
    assert_eq!(sqlx::Row::get::<i64, _>(&conversations, "calls"), 4);
    let coding_calls: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM model_call_permits WHERE aggregate_budget_id=$1 AND class='coding'",
    )
    .bind(aggregate)
    .fetch_one(pool)
    .await?;
    assert_eq!(coding_calls, 5);
    Ok(())
}
