use super::*;
#[test]
fn stateful_wrapper_uses_a_unique_non_framework_adapter_kind() {
    for name in ["slack", "email", "work"] {
        let base = Arc::new(CompiledChannel::new(
            Vec::new(),
            adam::channel::adapter::ChannelAdapter::bare("http"),
            None,
            None,
            None,
        ));
        let channel = attach_route(base.clone(), name);
        assert_eq!(channel.adapter.kind, format!("system-{name}"));
        assert_eq!(base.adapter.kind, "http");
        assert!(channel.adapter.behavior.has_deliver());
    }
}

#[test]
fn cancellation_is_only_for_exact_work_sessions_without_input() {
    let mut request = input();
    request.action = "cancel".into();
    request.channel = "work".into();
    request.session_id = Some("known-session".into());
    request.bind_capability.clear();
    request.binding.clear();
    request.state.clear();
    let check = |request: &PrewarmRequest| {
        let body = serde_json::to_vec(request).unwrap();
        let token = sign(
            &body,
            request,
            "fixture-only-private-prewarm-key-with-32-bytes",
            100,
        )
        .unwrap();
        verify(
            &body,
            &token,
            &request.channel,
            "cancel",
            "fixture-only-private-prewarm-key-with-32-bytes",
            101,
        )
    };
    assert!(check(&request).is_ok());
    request.message = Some(UserContent::Text("must not dispatch".into()));
    assert!(check(&request).is_err());
    request.message = None;
    request.session_id = None;
    assert!(check(&request).is_err());
    request.session_id = Some("known-session".into());
    request.channel = "email".into();
    assert!(check(&request).is_err());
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
    assert!(verify(&body, &token, "slack", "prewarm", key, 1000).is_err());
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

#[test]
fn bounded_work_cannot_create_or_dispatch_without_runtime_budget_enforcement() {
    for action in ["prewarm", "dispatch"] {
        let mut request = input();
        request.channel = "work".into();
        request.bind_capability = "invocation.bind".into();
        request.action = action.into();
        if action == "dispatch" {
            request.session_id = Some("existing-session".into());
            request.message = Some(UserContent::Text("do authorized work".into()));
        }
        let body = serde_json::to_vec(&request).unwrap();
        let token = sign(
            &body,
            &request,
            "fixture-only-private-prewarm-key-with-32-bytes",
            100,
        )
        .unwrap();
        let error = verify(
            &body,
            &token,
            "work",
            action,
            "fixture-only-private-prewarm-key-with-32-bytes",
            101,
        )
        .err()
        .expect("work admission must require the runtime budget wrapper");
        assert!(error.to_string().contains("runtime budget wrapper"));
    }
}

#[test]
fn observation_is_read_only_and_bound_to_original_work_identity() {
    let mut request = input();
    request.action = "observe".into();
    request.channel = "work".into();
    request.bind_capability.clear();
    request.operation_id = "00000000-0000-0000-0000-000000000004".into();
    let check = |request: &PrewarmRequest| {
        let body = serde_json::to_vec(request).unwrap();
        let token = sign(
            &body,
            request,
            "fixture-only-private-prewarm-key-with-32-bytes",
            100,
        )
        .unwrap();
        verify(
            &body,
            &token,
            "work",
            "observe",
            "fixture-only-private-prewarm-key-with-32-bytes",
            101,
        )
    };
    assert!(
        check(&request).is_ok(),
        "observation may find an absent session"
    );
    request.session_id = Some("original-session".into());
    assert!(check(&request).is_ok());
    request.message = Some(UserContent::Text("must never be delivered".into()));
    assert!(check(&request).is_err());
    request.message = None;
    request.state.insert("replacement".into(), json!(true));
    assert!(check(&request).is_err());
    request.state.clear();
    request
        .binding
        .insert("sessionId".into(), json!("replacement"));
    assert!(check(&request).is_err());
    request.binding.clear();
    request.address = "00000000-0000-0000-0000-000000000005".into();
    assert!(check(&request).is_err());
}

#[test]
fn dispatch_acceptance_requires_the_exact_native_delivery_id() {
    let body = adam_protocol::StreamEventBody::TurnStarted(adam_protocol::TurnStartedData {
        sequence: 0,
        turn_id: "turn_0".into(),
        trace: None,
    });
    let exact = body.clone().stamp(Some(&["original-invocation".into()]));
    assert!(observation::accepted_delivery(
        &exact,
        "original-invocation"
    ));
    assert!(!observation::accepted_delivery(
        &exact,
        "replacement-invocation"
    ));
    assert!(!observation::accepted_delivery(
        &body.stamp(None),
        "original-invocation"
    ));
    let state_only = adam_protocol::StreamEventBody::SessionStarted(Default::default())
        .stamp(Some(&["original-invocation".into()]));
    assert!(!observation::accepted_delivery(
        &state_only,
        "original-invocation"
    ));
}
