use super::*;
#[path = "postgres_smoke.rs"]
mod postgres;
#[tokio::test]
async fn shared_stream_redacts_split_and_coalesced_authorization_frames() {
    use futures::StreamExt;
    let input=json!({"type":"authorization.required","data":{"name":"outbound-1","attemptId":"attempt","authorization":{"url":"https://identity.invalid/?state=private"},"webhookUrl":"https://native.invalid/secret-hook"}}).to_string()+"\n";
    let midway = input.len() / 2;
    let second = json!({"type":"text.delta","data":{"delta":"ordinary work"}}).to_string() + "\n";
    let nested = json!({"type":"subagent.authorization", "data":{"event":{"type":"authorization.required","data":{"authorization":{"url":"nested-private"},"webhookUrl":"nested-hook"}}}});
    assert!(!redact_event(nested).to_string().contains("nested-private"));
    let input = futures::stream::iter(vec![
        Ok(input.as_bytes()[..midway].to_vec()),
        Ok([&input.as_bytes()[midway..], second.as_bytes()].concat()),
    ]);
    let output: Vec<_> = redacted_stream(input).collect().await;
    let bytes: Vec<_> = output.into_iter().flat_map(|x| x.unwrap()).collect();
    let text = String::from_utf8(bytes).unwrap();
    assert!(!text.contains("private") && !text.contains("secret-hook"));
    assert!(text.contains("attempt") && text.contains("ordinary work"));
}
#[test]
fn synthetic_only_loopback_transport_and_exact_executor_audience() {
    assert!(provider_url("http://127.0.0.1:17514/resource", true).is_ok());
    assert!(provider_url("http://127.0.0.1:17514/resource", false).is_err());
    assert!(provider_url("http://example.com/resource", true).is_err());
    assert!(provider_url("https://user:secret@example.com/", false).is_err());
    let actor = Uuid::new_v4();
    let ctx = ExecutionContext {
        organization_id: Uuid::new_v4(),
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: Some(Uuid::new_v4()),
        audience: vec![actor],
        project_id: None,
        resource_id: None,
        policy_revision: 1,
        automation_grant_id: None,
        external_grant_id: None,
        capabilities: vec![],
    };
    let changed = ExecutionContext {
        actor_id: Uuid::new_v4(),
        ..ctx.clone()
    };
    assert!(same_execution(&ctx, &changed).is_err());
    let changed = ExecutionContext {
        audience: vec![actor, Uuid::new_v4()],
        ..ctx.clone()
    };
    assert!(same_execution(&ctx, &changed).is_err());
}

#[test]
fn omitted_personal_ownership_preserves_original_provider_hash() {
    let original = json!({"id":"personal","label":"Personal source","organizationId":Uuid::new_v4(),"resourceId":Uuid::new_v4(),"resourceUrl":"https://source.invalid/resource","authorizationOrigin":"https://source.invalid","readUrl":"https://source.invalid/read","synthetic":false});
    let provider: Provider = serde_json::from_value(original.clone()).unwrap();
    assert_eq!(provider.ownership, Ownership::Personal);
    assert_eq!(serde_json::to_value(&provider).unwrap(), original);
    assert_eq!(
        provider_digest(&provider).unwrap(),
        c::digest(&original).unwrap()
    );
    let mut claimed = original;
    claimed["ownership"] = json!("external-user");
    assert!(serde_json::from_value::<Provider>(claimed).is_err());
}
