//! Isolated owning PostgreSQL + mocked original native history, never live Slack/model evidence.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub(super) async fn exercise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    connection: Uuid,
    inbound: &Value,
) -> anyhow::Result<()> {
    let mut message = inbound.clone();
    message["providerMessageId"] = json!("T-smoke:C-smoke:123.8");
    let admission = ok(state, "channel.admit", message.clone()).await?;
    let event = c::id(&admission, "eventId")?;
    let conversation = c::id(&admission, "conversationId")?;
    let binding = json!({"id":event,"leaseId":admission["leaseId"],"conversationId":conversation,"connectionId":connection,"threadKey":inbound["threadKey"],"sessionId":"native-broker-smoke"});
    ok(state, "channel.bind", binding.clone()).await?;
    let attributed = json!({"senderId":message["externalMemberId"],"text":message["text"],"providerMessageId":"123.8"}).to_string();
    let input = json!({"context":[],"message":attributed});
    let native_delivery = Uuid::new_v4().to_string();
    let mut fence = binding.clone();
    fence["audienceProof"] = inbound["authenticationEvidence"]["audienceProof"].clone();
    fence["commandId"] = json!(event);
    fence["input"] = input.clone();
    fence["inputHash"] = json!(c::digest(&input)?);
    fence["delivery"] =
        json!({"channelKind":"channel:slack","channelName":"slack","deliveryId":native_delivery});
    let mut wrong = fence.clone();
    wrong["inputHash"] = json!("0".repeat(64));
    assert_eq!(
        request(
            state,
            "channel.dispatching",
            wrong,
            "channel.dispatching",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ok(state, "channel.dispatching", fence.clone()).await?["sendAllowed"],
        true
    );
    assert_eq!(
        ok(state, "channel.dispatching", fence.clone()).await?["sendAllowed"],
        false,
        "A prior send permit cannot replay"
    );
    wrong = fence.clone();
    wrong["sessionId"] = json!("replacement-session");
    assert_eq!(
        request(
            state,
            "channel.dispatching",
            wrong,
            "channel.dispatching",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    wrong = fence.clone();
    wrong["input"]["context"] = json!(["changed context"]);
    wrong["inputHash"] = json!(c::digest(&wrong["input"])?);
    assert_eq!(
        request(
            state,
            "channel.dispatching",
            wrong,
            "channel.dispatching",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    // Binding/re-entry must retain the immutable SDK metadata instead of erasing the fence.
    ok(state, "channel.bind", binding).await?;
    sqlx::query("UPDATE intelligence_events SET lease_until=now()-interval '1 second' WHERE id=$1")
        .bind(event)
        .execute(&state.pool)
        .await?;
    let scan = ok(
        state,
        "channel.ingress",
        json!({"connectionId":connection,"limit":20}),
    )
    .await?;
    assert_eq!(scan["ingress"].as_array().unwrap().len(), 1);
    let mut reconcile = scan["ingress"][0].clone();
    assert_eq!(reconcile["eventId"], event.to_string());
    reconcile["audienceProof"] = inbound["authenticationEvidence"]["audienceProof"].clone();
    let reads = Arc::new(AtomicUsize::new(0));
    let accepted = Arc::new(AtomicBool::new(false));
    let revoke = Arc::new(AtomicBool::new(false));
    let record_reads = reads.clone();
    let record_accepted = accepted.clone();
    let revoke_during_read = revoke.clone();
    let pool = state.pool.clone();
    let native_id = native_delivery.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new().route("/eve/v1/session/native-broker-smoke/stream",axum::routing::get(move || {
        let reads=record_reads.clone(); let accepted=record_accepted.clone(); let revoke=revoke_during_read.clone(); let pool=pool.clone(); let native_id=native_id.clone();
        async move {
            reads.fetch_add(1,Ordering::SeqCst);
            if revoke.swap(false,Ordering::SeqCst) { sqlx::query("UPDATE intelligence_channel_bindings SET revoked_at=now() WHERE connection_id=$1 AND actor_id=$2").bind(connection).bind(actor).execute(&pool).await.unwrap(); }
            let delivery = if accepted.load(Ordering::SeqCst) { native_id } else { event.to_string() };
            json!({"type":"message.received","meta":{"id":"original-native-event","deliveryIds":[delivery]},"data":{}}).to_string()+"\n"
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let prior = studio_core::env::var("STUDIO_HARNESS_URL").ok();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_URL", format!("http://{address}"));
    }
    let mock_owner =
        mock_runtime_binding(state, conversation, &format!("http://{address}")).await?;
    assert_eq!(
        ok(state, "channel.reconcile", reconcile.clone()).await?["reconciled"],
        false,
        "Command identity must never stand in for SDK stream delivery identity"
    );
    accepted.store(true, Ordering::SeqCst);
    revoke.store(true, Ordering::SeqCst);
    assert_eq!(
        request(
            state,
            "channel.reconcile",
            reconcile.clone(),
            "channel.reconcile",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN,
        "Authority must remain live after the awaited history read"
    );
    let status: String = sqlx::query_scalar("SELECT state FROM intelligence_events WHERE id=$1")
        .bind(event)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(status, "unknown");
    sqlx::query("UPDATE intelligence_channel_bindings SET revoked_at=NULL WHERE connection_id=$1 AND actor_id=$2").bind(connection).bind(actor).execute(&state.pool).await?;
    let result = ok(state, "channel.reconcile", reconcile).await?;
    assert_eq!(result["reconciled"], true);
    assert_eq!(result["state"], "complete");
    let receipt: Value = sqlx::query_scalar("SELECT receipt FROM intelligence_events WHERE id=$1")
        .bind(event)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(
        receipt["nativeDispatch"]["delivery"]["deliveryId"],
        native_delivery
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        3,
        "Recovery reads only original history, never a native input route"
    );
    assert!(
        ok(
            state,
            "channel.ingress",
            json!({"connectionId":connection,"limit":20})
        )
        .await?["ingress"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    mock_owner.restore(state).await?;
    unsafe {
        match prior {
            Some(v) => std::env::set_var("STUDIO_HARNESS_URL", v),
            None => std::env::remove_var("STUDIO_HARNESS_URL"),
        }
    }
    server.abort();
    let _ = org;
    Ok(())
}
