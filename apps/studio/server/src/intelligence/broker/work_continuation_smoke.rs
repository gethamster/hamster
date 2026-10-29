//! Real signed broker scope and durable SDK delivery fencing without a provider call.
use super::*;
pub(super) async fn exercise(
    state: &AppState,
    ctx: &ExecutionContext,
    invocation: Uuid,
) -> anyhow::Result<()> {
    let conversation = ctx.conversation_id.unwrap();
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || '{\"dispatchAccepted\":true}'::jsonb WHERE id=$1").bind(invocation).execute(&state.pool).await?;
    let args = json!({"mode":"context","organizationId":ctx.organization_id,"actorId":ctx.actor_id,"conversationId":conversation,"sessionId":"native-routine-smoke","attributes":{"automationGrantId":ctx.automation_grant_id,"invocationId":invocation,"initiatingActorId":ctx.initiating_actor_id}});
    assert_eq!(
        ok(state, "conversation.work", args.clone()).await?["auth"]["subject"],
        ctx.actor_id.to_string()
    );
    for (key, value) in [
        ("sessionId", json!("wrong-session")),
        ("organizationId", json!(Uuid::new_v4())),
    ] {
        let mut bad = args.clone();
        bad[key] = value;
        assert_eq!(
            request(state, "conversation.work", bad, "conversation.work", false)
                .await?
                .0,
            StatusCode::FORBIDDEN
        );
    }
    let mut bad = args.clone();
    bad["attributes"]["invocationId"] = json!(Uuid::new_v4());
    assert_eq!(
        request(state, "conversation.work", bad, "conversation.work", false)
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    // Exercise the actual conversation transport and its signed attributes. The peer models
    // native admission only; no SDK input or provider call occurs in this boundary fixture.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let previous_harness_url = studio_core::env::var("STUDIO_HARNESS_URL").ok();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_URL", &origin);
    }
    let peer_state = state.clone();
    let expected = args.clone();
    let peer=axum::Router::new().route("/internal/channels/work/session/{session}",axum::routing::post(move |headers:axum::http::HeaderMap,Json(body):Json<Value>| {
        let state=peer_state.clone();let expected=expected.clone();async move {
            let mut validation=jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);validation.set_issuer(&["foundry"]);validation.set_audience(&["adam-foundry"]);
            let claims=jsonwebtoken::decode::<Value>(headers.get("x-foundry-assertion").unwrap().to_str().unwrap(),&jsonwebtoken::DecodingKey::from_secret(studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET").unwrap().as_bytes()),&validation).unwrap().claims;
            assert_eq!(claims["automation_grant_id"],expected["attributes"]["automationGrantId"]);assert_eq!(claims["invocation_id"],expected["attributes"]["invocationId"]);assert_eq!(claims["initiating_actor_id"],expected["attributes"]["initiatingActorId"]);
            assert_eq!(body["message"],"Correct the typed request identifier");
            // This independent proof connection used to self-deadlock behind the outer org SHARE.
            crate::integrations::conversations::work::broker(&state,expected.clone()).await.unwrap();
            Json(json!({"sessionId":expected["sessionId"],"deliveryId":"mocked-sdk-admission"}))
        }
    }));
    let serving = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    let mock_owner = mock_runtime_binding(state, conversation, &origin).await?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::integrations::conversations::send(
            state,
            ctx.actor_id,
            conversation,
            "work-http-continuation-smoke",
            "Correct the typed request identifier",
        ),
    )
    .await??;
    assert_eq!(result["agentSessionId"], "native-routine-smoke");
    assert_eq!(result["operationId"], "work-http-continuation-smoke");
    mock_owner.restore(state).await?;
    serving.abort();
    unsafe {
        if let Some(url) = previous_harness_url {
            std::env::set_var("STUDIO_HARNESS_URL", url);
        } else {
            std::env::remove_var("STUDIO_HARNESS_URL");
        }
    }
    let operation = "work-human-continuation-smoke";
    crate::integrations::operations::begin(
        state,
        ctx.organization_id,
        conversation,
        ctx.actor_id,
        operation,
        "agent_message",
        &json!({"text":"Read the original approved source","sourceKind":"human"}),
    )
    .await?;
    let mut fence = args.clone();
    fence["mode"] = json!("fence");
    fence["operationId"] = json!(operation);
    fence["commandId"] = json!(format!("{}:{operation}", ctx.actor_id));
    fence["text"] = json!("Read the original approved source");
    fence["input"] = json!({"context":[],"message":"Read the original approved source"});
    fence["delivery"] =
        json!({"channelKind":"channel:work","channelName":"work","deliveryId":Uuid::new_v4()});
    let mut changed = fence.clone();
    changed["input"]["message"] = json!("Different protected action");
    assert_eq!(
        request(
            state,
            "conversation.work",
            changed,
            "conversation.work",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let first = ok(state, "conversation.work", fence.clone()).await?;
    assert_eq!(first["sendAllowed"], true);
    let mut repeat = fence.clone();
    repeat["delivery"]["deliveryId"] = json!(Uuid::new_v4());
    let repeated = ok(state, "conversation.work", repeat).await?;
    assert_eq!(repeated["sendAllowed"], false);
    assert_eq!(repeated["fence"], first["fence"]);
    let before: i32 =
        sqlx::query_scalar("SELECT attempts FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(&state.pool)
            .await?;
    let grant = ctx.automation_grant_id.unwrap();
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(&state.pool)
        .await?;
    assert_eq!(
        request(
            state,
            "conversation.work",
            fence.clone(),
            "conversation.work",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let mut history = args.clone();
    history["mode"] = json!("history");
    assert_eq!(
        request(
            state,
            "conversation.work",
            history.clone(),
            "conversation.work",
            false
        )
        .await?
        .0,
        StatusCode::OK
    );
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=NULL WHERE id=$1")
        .bind(grant)
        .execute(&state.pool)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT attempts FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(&state.pool)
            .await?,
        before
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM intelligence_model_calls")
            .fetch_one(&state.pool)
            .await?,
        0
    );
    Ok(())
}
