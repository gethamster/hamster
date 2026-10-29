//! Actual owning PostgreSQL/HTTP recovery with mocked committed native stream.
use super::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
pub(super) async fn exercise(
    state: &AppState,
    context: &ExecutionContext,
    id: Uuid,
) -> anyhow::Result<Value> {
    let conversation = context.conversation_id.unwrap();
    assert!(
        crate::integrations::conversations::send(
            state,
            context.actor_id,
            conversation,
            "post-finish-human-smoke",
            "Continue after the immutable completion request"
        )
        .await
        .is_err(),
        "A committed completion must fence new human input while its normal closing model round remains permitted"
    );
    assert!(!sqlx::query_scalar::<_,bool>("SELECT request ? 'workContinuation' FROM backend_operations WHERE operation_id='post-finish-human-smoke'").fetch_one(&state.pool).await?,"A refused post-finish message must not mint an SDK input fence");
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let revoke = Arc::new(AtomicBool::new(false));
    let unavailable = Arc::new(AtomicBool::new(true));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let previous = studio_core::env::var("STUDIO_HARNESS_URL").ok();
    unsafe { std::env::set_var("STUDIO_HARNESS_URL", &origin) }
    let peer_events = events.clone();
    let peer_revoke = revoke.clone();
    let peer_unavailable = unavailable.clone();
    let peer_state = state.clone();
    let grant = context.automation_grant_id.unwrap();
    let peer = axum::Router::new().route(
        "/internal/channels/work/session/{session}/stream",
        axum::routing::get(move || {
            let events = peer_events.clone();
            let revoke = peer_revoke.clone();
            let unavailable = peer_unavailable.clone();
            let state = peer_state.clone();
            async move {
                if unavailable.load(Ordering::Acquire) {
                    return (StatusCode::SERVICE_UNAVAILABLE, String::new());
                }
                if revoke.load(Ordering::Acquire) {
                    sqlx::query(
                        "UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1",
                    )
                    .bind(grant)
                    .execute(&state.pool)
                    .await
                    .unwrap();
                }
                (
                    StatusCode::OK,
                    events
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|v| format!("{v}\n"))
                        .collect::<String>(),
                )
            }
        }),
    );
    let serving = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    let mock_owner = mock_runtime_binding(state, conversation, &origin).await?;
    let unavailable_result = ok(state, "invocation.completions", json!({})).await?;
    assert_eq!(
        unavailable_result["completions"][0]["reason"], "closure_unavailable",
        "One unavailable native closure must preserve pending work rather than abort unrelated dispatch"
    );
    unavailable.store(false, Ordering::Release);
    let mut sender = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("agent-send:{conversation}"))
        .execute(&mut *sender)
        .await?;
    let completing_state = state.clone();
    let mut completing =
        tokio::spawn(
            async move { ok(&completing_state, "invocation.completions", json!({})).await },
        );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut completing)
            .await
            .is_err(),
        "Completion must serialize behind the original owning native send mutex"
    );
    sender.commit().await?;
    let pending = completing.await??;
    assert_eq!(
        pending["completions"][0]["state"], "completion_pending",
        "Settled provider usage alone cannot close a native turn"
    );
    let mut closed = vec![
        json!({"type":"turn.started","data":{"turnId":"turn_0","sequence":0}}),
        json!({"type":"actions.requested","data":{"turnId":"turn_0","sequence":0,"actions":[{"kind":"tool-call","callId":"finish-call","toolName":"system_invocation_finish","input":{"invocationId":id,"operationId":"explicit-finish-smoke"}}]}}),
        json!({"type":"action.result","data":{"turnId":"turn_0","sequence":0,"status":"completed","result":{"kind":"tool-result","callId":"finish-call","toolName":"system_invocation_finish","output":{"invocationId":id,"operationId":"explicit-finish-smoke","state":"completion_pending"}}}}),
        json!({"type":"turn.completed","data":{"turnId":"turn_0","sequence":0}}),
        json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
    ];
    *events.lock().unwrap() = closed;
    let fenced = ok(state, "invocation.completions", json!({})).await?;
    assert_eq!(
        fenced["completions"][0]["state"], "completion_pending",
        "A timed-out native send with an unobserved exact SDK delivery must not complete"
    );
    let delivery_ids:Vec<String>=sqlx::query_scalar("SELECT request->'workContinuation'->>'deliveryId' FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND request ? 'workContinuation'")
        .bind(context.organization_id).bind(conversation).fetch_all(&state.pool).await?;
    assert!(!delivery_ids.is_empty());
    closed = events.lock().unwrap().clone();
    closed[0]["meta"] = json!({"deliveryIds":delivery_ids});
    *events.lock().unwrap() = closed;
    revoke.store(true, Ordering::Release);
    let rejected = ok(state, "invocation.completions", json!({})).await?;
    assert_eq!(rejected["completions"], json!([]));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM intelligence_invocations WHERE id=$1")
            .bind(id)
            .fetch_one(&state.pool)
            .await?,
        "running",
        "Revocation during native history read must not publish completion"
    );
    revoke.store(false, Ordering::Release);
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=NULL WHERE id=$1")
        .bind(grant)
        .execute(&state.pool)
        .await?;
    let complete = ok(state, "invocation.completions", json!({})).await?;
    serving.abort();
    mock_owner.restore(state).await?;
    unsafe {
        if let Some(value) = previous {
            std::env::set_var("STUDIO_HARNESS_URL", value)
        } else {
            std::env::remove_var("STUDIO_HARNESS_URL")
        }
    }
    Ok(complete)
}
