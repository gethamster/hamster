//! Exercise broker recovery in the existing isolated PostgreSQL smoke schema.
use super::{ok, request};
use crate::{
    AppState,
    intelligence::{ExecutionContext, coordination as c},
};
use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn exercise(
    state: &AppState,
    context: &ExecutionContext,
    target: Uuid,
) -> anyhow::Result<()> {
    let grant = c::execute(state, context, "automation.grant.create", json!({
        "targetId":target,"action":"agent.invoke","operationId":"native-stage-recovery-grant",
        "expiresAt":Utc::now()+chrono::Duration::hours(1),"maxInvocations":4,"tokenBudget":400,
        "maxAttempts":1,"budgetKind":"bounded_calls","maxModelCalls":2,"maxInputBytes":4096,"maxOutputBytes":4096
    })).await?;
    let mut invocations = Vec::new();
    for stage in ["absent", "prewarmed", "sending", "unprepared"] {
        invocations.push(c::execute(state, context, "invocation.create", json!({
            "grantId":grant["id"],"targetId":target,"targetVersion":1,"action":"agent.invoke",
            "operationId":format!("native-stage-recovery-{stage}"),"arguments":{"prompt":"Bounded recovery smoke"},
            "maxTokens":100,"maxAttempts":1,"deadline":Utc::now()+chrono::Duration::minutes(5)
        })).await?);
    }
    // Reproduce a committed claim whose conversation preparation was interrupted.
    c::execute(
        state,
        context,
        "invocation.claim",
        json!({"id":invocations[3]["id"],"leaseSeconds":1}),
    )
    .await?;
    sqlx::query(
        "UPDATE intelligence_invocations SET lease_until=now()-interval '1 second' WHERE id=$1",
    )
    .bind(c::id(&invocations[3], "id")?)
    .execute(&state.pool)
    .await?;
    let claimed = ok(
        state,
        "invocation.claim",
        json!({"limit":20,"leaseSeconds":5,"allowModel":true}),
    )
    .await?;
    let claims: Vec<Value> = invocations
        .iter()
        .map(|invocation| {
            claimed["claims"]
                .as_array()
                .unwrap()
                .iter()
                .find(|claim| claim["invocationId"] == invocation["id"])
                .unwrap()
                .clone()
        })
        .collect();
    assert_eq!(claims[3]["reconcileOnly"], true);
    assert!(
        claims[3]["conversationId"].is_string(),
        "interrupted preparation keeps the original invocation and creates its conversation"
    );
    for (index, session) in [(1, "native-prewarmed-smoke"), (2, "native-sending-smoke")] {
        let binding = json!({"invocationId":claims[index]["invocationId"],"conversationId":claims[index]["conversationId"],"leaseId":claims[index]["leaseId"],"sessionId":session,"dispatchStage":"prewarmed"});
        ok(state, "invocation.bind", binding.clone()).await?;
        if index == 2 {
            let fence = json!({"invocationId":claims[index]["invocationId"],"operationId":claims[index]["invocationId"],"conversationId":claims[index]["conversationId"],"leaseId":claims[index]["leaseId"],"sessionId":session});
            ok(state, "invocation.dispatching", fence.clone()).await?;
            assert_eq!(
                request(
                    state,
                    "invocation.dispatching",
                    fence,
                    "invocation.dispatching",
                    false
                )
                .await?
                .0,
                StatusCode::CONFLICT
            );
        }
    }
    // Leave room for live OIDC checks while binding, then exercise public lease expiry.
    tokio::time::sleep(std::time::Duration::from_millis(5200)).await;
    let reconciliation = ok(
        state,
        "invocation.claim",
        json!({"limit":20,"allowModel":true}),
    )
    .await?;
    for claim in &claims {
        let observed = reconciliation["claims"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["invocationId"] == claim["invocationId"])
            .unwrap();
        assert_eq!(observed["reconcileOnly"], true);
    }
    let unprepared = ok(
        state,
        "invocation.recover",
        recovery_args(&claims[3], Value::Null),
    )
    .await?;
    assert_eq!(unprepared["invocationId"], invocations[3]["id"]);
    assert_eq!(unprepared["attempts"], 1);
    let absent = recovery_args(&claims[0], Value::Null);
    let bad_identity = changed_observation(&absent, "operationId", json!(Uuid::new_v4()));
    assert_eq!(
        request(
            state,
            "invocation.recover",
            bad_identity,
            "invocation.recover",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let recovered = ok(state, "invocation.recover", absent.clone()).await?;
    assert_eq!(recovered["invocationId"], claims[0]["invocationId"]);
    assert_eq!(recovered["conversationId"], claims[0]["conversationId"]);
    assert_eq!(recovered["attempts"], 1);
    assert_eq!(recovered["maxAttempts"], 1);
    assert_ne!(recovered["leaseId"], claims[0]["leaseId"]);
    assert_eq!(
        request(
            state,
            "invocation.recover",
            absent,
            "invocation.recover",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    let old_binding = json!({"invocationId":claims[0]["invocationId"],"conversationId":claims[0]["conversationId"],"leaseId":claims[0]["leaseId"],"sessionId":"stale-native-smoke"});
    assert_eq!(
        request(
            state,
            "invocation.bind",
            old_binding,
            "invocation.bind",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    let before = &invocations[0];
    let after = c::execute(state, context, "invocation.get", json!({"id":before["id"]})).await?;
    for field in [
        "operationId",
        "maxAttempts",
        "maxTokens",
        "maxModelCalls",
        "maxInputBytes",
        "maxOutputBytes",
        "budgetKind",
    ] {
        assert_eq!(after[field], before[field]);
    }
    let bound = recovery_args(&claims[1], json!("native-prewarmed-smoke"));
    let input_observed = changed_observation(&bound, "nativeInputObserved", json!(true));
    assert_eq!(
        request(
            state,
            "invocation.recover",
            input_observed,
            "invocation.recover",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let replacement = recovery_args(&claims[1], json!("replacement-native-smoke"));
    assert_eq!(
        request(
            state,
            "invocation.recover",
            replacement,
            "invocation.recover",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    let resumed = ok(state, "invocation.recover", bound).await?;
    assert_eq!(resumed["attempts"], 1);
    assert_eq!(resumed["conversationId"], claims[1]["conversationId"]);
    let fenced = recovery_args(&claims[2], json!("native-sending-smoke"));
    assert_eq!(
        request(
            state,
            "invocation.recover",
            fenced.clone(),
            "invocation.recover",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    let witness = changed_observation(&fenced, "nativeDeliveryAccepted", json!(true));
    let witness = changed_observation(&witness, "nativeInputObserved", json!(true));
    let witness = Value::Object(
        witness
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .chain([("sessionId".into(), json!("native-sending-smoke"))])
            .collect(),
    );
    let wrong = changed_observation(&witness, "operationId", json!(Uuid::new_v4()));
    assert_eq!(
        request(
            state,
            "invocation.observe",
            wrong,
            "invocation.observe",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    // A verified SDK terminal owner is distinct from stream delivery acceptance.
    let owner_terminal = changed_observation(&witness, "nativeDeliveryAccepted", json!(false));
    let owner_terminal = changed_observation(&owner_terminal, "nativeOwnerVerified", json!(true));
    let owner_terminal = changed_observation(&owner_terminal, "nativeTerminal", json!("failed"));
    let owner_terminal = changed_observation(&owner_terminal, "tailIndex", json!(400));
    assert_eq!(
        request(
            state,
            "invocation.observe",
            owner_terminal.clone(),
            "invocation.observe",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN,
        "owner evidence cannot invent the original dispatch receipt"
    );
    let settled = ok(state, "invocation.observe", witness.clone()).await?;
    assert_eq!(settled["invocationId"], claims[2]["invocationId"]);
    assert_eq!(settled["sessionId"], "native-sending-smoke");
    assert_eq!(settled["dispatchAccepted"], true);
    let original = c::execute(
        state,
        context,
        "invocation.get",
        json!({"id":claims[2]["invocationId"]}),
    )
    .await?;
    assert_eq!(original["state"], "running");
    assert_eq!(original["leaseId"], claims[2]["leaseId"]);
    assert_eq!(original["attempts"], 1);
    assert_eq!(original["workRef"]["dispatchAccepted"], true);
    let due = ok(
        state,
        "invocation.claim",
        json!({"limit":20,"allowModel":true}),
    )
    .await?;
    let accepted_claim = due["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["invocationId"] == claims[2]["invocationId"])
        .expect("accepted running work must remain observable after its admission lease expires");
    assert_eq!(accepted_claim["reconcileOnly"], true);
    assert_eq!(accepted_claim["recoveryCandidate"], false);
    assert_eq!(accepted_claim["sessionId"], "native-sending-smoke");
    for leased in &claims[..2] {
        assert!(
            due["claims"]
                .as_array()
                .unwrap()
                .iter()
                .all(|claim| claim["invocationId"] != leased["invocationId"]),
            "live leases are not reconciliation candidates"
        );
    }
    let still_running = c::execute(
        state,
        context,
        "invocation.get",
        json!({"id":claims[2]["invocationId"]}),
    )
    .await?;
    assert_eq!(
        still_running["state"], "running",
        "observing healthy accepted work must not invalidate its live model policy"
    );
    assert_eq!(still_running["attempts"], original["attempts"]);
    assert_eq!(still_running["leaseId"], original["leaseId"]);
    assert_eq!(still_running["workRef"], original["workRef"]);
    let cancelled = changed_observation(&owner_terminal, "nativeTerminal", json!("cancelled"));
    assert_eq!(
        request(
            state,
            "invocation.observe",
            cancelled,
            "invocation.observe",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let wrong_owner = changed_observation(&owner_terminal, "sessionId", json!("another-session"));
    assert_eq!(
        request(
            state,
            "invocation.observe",
            wrong_owner,
            "invocation.observe",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let observed = ok(state, "invocation.observe", owner_terminal).await?;
    assert_eq!(observed["state"], "unknown");
    assert_eq!(observed["nativeRuntimeTerminal"]["state"], "failed");
    let after_terminal = c::execute(
        state,
        context,
        "invocation.get",
        json!({"id":claims[2]["invocationId"]}),
    )
    .await?;
    assert_eq!(after_terminal["attempts"], original["attempts"]);
    assert_eq!(after_terminal["leaseId"], original["leaseId"]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM intelligence_invocations WHERE grant_id=$1"
        )
        .bind(c::id(&grant, "id")?)
        .fetch_one(&state.pool)
        .await?,
        4
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM intelligence_model_calls WHERE invocation_id=$1"
        )
        .bind(c::id(&original, "id")?)
        .fetch_one(&state.pool)
        .await?,
        0
    );
    assert_eq!(
        after_terminal["workRef"]["sessionId"],
        original["workRef"]["sessionId"]
    );
    let older = ok(state, "invocation.observe", witness.clone()).await?;
    assert_eq!(
        older["state"], "unknown",
        "a historical acceptance cannot erase terminal evidence"
    );
    let due = ok(
        state,
        "invocation.claim",
        json!({"limit":20,"allowModel":true}),
    )
    .await?;
    let original_claim = due["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["invocationId"] == claims[2]["invocationId"])
        .unwrap();
    assert_eq!(original_claim["reconcileOnly"], true);
    assert_eq!(original_claim["recoveryCandidate"], false);
    c::execute(
        state,
        context,
        "invocation.cancel",
        json!({"id":claims[2]["invocationId"]}),
    )
    .await?;
    assert_eq!(
        request(
            state,
            "invocation.recover",
            fenced,
            "invocation.recover",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            state,
            "invocation.observe",
            witness,
            "invocation.observe",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    c::execute(
        state,
        context,
        "automation.grant.revoke",
        json!({"id":grant["id"]}),
    )
    .await?;
    assert_eq!(
        request(
            state,
            "invocation.recover",
            recovery_args(&claims[1], json!("native-prewarmed-smoke")),
            "invocation.recover",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

fn recovery_args(claim: &Value, session: Value) -> Value {
    json!({"invocationId":claim["invocationId"],"operationId":claim["invocationId"],"conversationId":claim["conversationId"],"leaseId":claim["leaseId"],"observation":{
        "conversationId":claim["conversationId"],"operationId":claim["invocationId"],"sessionId":session,
        "nativeInputObserved":false,"tailIndex":-1,"observedAt":Utc::now().timestamp()
    }})
}

fn changed_observation(args: &Value, field: &str, value: Value) -> Value {
    let observation = args["observation"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(key, _)| key.as_str() != field)
        .map(|(key, value)| (key.clone(), value.clone()))
        .chain([(field.to_string(), value)])
        .collect();
    Value::Object(
        args.as_object()
            .unwrap()
            .iter()
            .filter(|(key, _)| key.as_str() != "observation")
            .map(|(key, value)| (key.clone(), value.clone()))
            .chain([("observation".into(), Value::Object(observation))])
            .collect(),
    )
}
