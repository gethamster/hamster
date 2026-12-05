use super::*;

#[test]
fn dispatch_receipts_stay_bound_to_the_accepted_session_and_operation() {
    let receipt = json!({
        "sessionId":"session-1",
        "delivery":{"sessionId":"session-1","deliveryId":"event-1"}
    });
    assert_eq!(
        receipt_delivery(&receipt, "session-1", "event-1").unwrap(),
        adam_protocol::DeliveryReceipt {
            session_id: "session-1".into(),
            delivery_id: "event-1".into(),
        }
    );
    assert!(receipt_delivery(&receipt, "other-session", "event-1").is_err());
    assert!(receipt_delivery(&receipt, "session-1", "other-event").is_err());
    assert!(receipt_delivery(&json!({"sessionId":"session-1"}), "session-1", "event-1").is_err());
    assert!(
        receipt_delivery(
            &json!({"sessionId":"other-session","delivery":receipt["delivery"]}),
            "session-1",
            "event-1"
        )
        .is_err()
    );
}
#[test]
fn stateful_wrapper_uses_a_unique_non_framework_adapter_kind() {
    let base = Arc::new(CompiledChannel::new(
        Vec::new(),
        adam::channel::adapter::ChannelAdapter::bare("http"),
        None,
        None,
        None,
    ));
    let channel = attach_route(base.clone(), "email");
    assert_eq!(channel.adapter.kind, "system-email");
    assert_eq!(base.adapter.kind, "http");
    assert!(channel.adapter.behavior.has_deliver());
}

fn input() -> PrewarmRequest {
    let organization = "00000000-0000-0000-0000-000000000001";
    let conversation = "00000000-0000-0000-0000-000000000002";
    let actor = "00000000-0000-0000-0000-000000000003";
    let attributes = [
        ("studio_organization_id", organization),
        ("studio_conversation_id", conversation),
        ("studio_actor_id", actor),
    ]
    .into_iter()
    .map(|(key, value)| {
        (
            key.into(),
            adam_protocol::AuthAttributeValue::One(value.into()),
        )
    })
    .collect();
    PrewarmRequest {
        action: "prewarm".into(),
        channel: "email".into(),
        address: conversation.into(),
        operation_id: "event-1".into(),
        auth: SessionAuthContext {
            attributes,
            authenticator: "studio-service".into(),
            issuer: Some("https://identity.example".into()),
            principal_id: system_identity::Principal::new("https://identity.example", "studio")
                .unwrap()
                .gateway_subject(),
            principal_type: "service".into(),
            subject: Some("studio".into()),
        },
        state: JsonObject::new(),
        bind_capability: "channel.bind".into(),
        binding: JsonObject::new(),
        session_id: None,
        message: None,
        context: vec![],
    }
}
#[test]
fn private_requests_are_bound_to_bytes_action_channel_identity_and_expiry() {
    let key = "fixture-only-private-prewarm-key-with-32-bytes";
    let input = input();
    let body = serde_json::to_vec(&input).unwrap();
    let token = sign(&body, &input, key, 1000).unwrap();
    verify(&body, &token, "email", "prewarm", key, 1000).expect("valid prewarm proof");
    assert!(verify(&body, &token, "unknown", "prewarm", key, 1000).is_err());
    assert!(verify(&body, &token, "email", "dispatch", key, 1000).is_err());
    assert!(verify(&body, &token, "email", "prewarm", key, 1060).is_err());
    assert!(verify(&body, &token, "email", "prewarm", key, 990).is_err());
    let changed = PrewarmRequest {
        operation_id: "replacement-event".into(),
        ..input.clone()
    };
    assert!(
        verify(
            &serde_json::to_vec(&changed).unwrap(),
            &token,
            "email",
            "prewarm",
            key,
            1000
        )
        .is_err()
    );
    let wrong_address = PrewarmRequest {
        address: "00000000-0000-0000-0000-000000000099".into(),
        ..input
    };
    let body = serde_json::to_vec(&wrong_address).unwrap();
    let token = sign(&body, &wrong_address, key, 1000).unwrap();
    assert!(verify(&body, &token, "email", "prewarm", key, 1000).is_err());
}
#[tokio::test]
async fn initializing_channel_state_never_becomes_model_input() {
    let adapter = PrewarmState(Arc::new(adam::channel::adapter::NoBehavior));
    let ctx = AdapterContext::new(
        JsonObject::new(),
        adam::context::share(adam::context::ContextContainer::new()),
    );
    let payload = DeliverPayload {
        state: Some(
            json!({"recipient":"fixture@example.invalid"})
                .as_object()
                .unwrap()
                .clone(),
        ),
        extra: json!({"systemPrewarmState":true})
            .as_object()
            .unwrap()
            .clone(),
        ..Default::default()
    };
    assert!(adapter.deliver(&payload, &ctx).await.unwrap().is_none());
    assert_eq!(ctx.state_snapshot()["recipient"], "fixture@example.invalid");
    let malicious = DeliverPayload {
        message: Some(UserContent::Text("start a turn".into())),
        ..payload
    };
    assert!(adapter.deliver(&malicious, &ctx).await.is_err());
}
