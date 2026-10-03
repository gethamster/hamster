use super::*;
#[test]
fn owner_identity_is_separate_from_service_executor() {
    let owner = uuid::Uuid::new_v4().to_string();
    let auth = credential_identity(&owner).unwrap();
    assert_eq!(auth.principal_type, "user");
    assert_eq!(auth.principal_id, owner);
    assert_eq!(auth.authenticator, "foundry-credential-owner");
    assert!(auth.attributes.is_empty());
    assert!(credential_identity("forged-owner").is_err());
}
#[test]
fn personal_read_does_not_accept_an_unapproved_destination_or_remote_http() {
    assert!(configured_url("http://127.0.0.1:17514/", true).is_ok());
    assert!(configured_url("http://remote.invalid/", true).is_err());
    assert!(configured_url("https://remote.invalid/?token=secret", false).is_err());
    let owner = uuid::Uuid::new_v4().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let org = uuid::Uuid::new_v4().to_string();
    let binding = Binding {
        id: id.clone(),
        credential_owner_id: owner.clone(),
        scope: format!("outbound-{id}"),
        provider: ProviderConfig {
            id: "fixture".into(),
            label: "Synthetic fixture".into(),
            organization_id: org.clone(),
            resource_id: uuid::Uuid::new_v4().to_string(),
            resource_url: "http://127.0.0.1:17514/resource".into(),
            authorization_origin: "http://127.0.0.1:17514".into(),
            read_url: "http://127.0.0.1:17514/read".into(),
            synthetic: true,
            ownership: Ownership::Personal,
        },
        ownership: Ownership::Personal,
        organization_connection_id: None,
        credential_scope: None,
    };
    let mut ctx = crate::contracts::ExecutionContext {
        organization_id: org,
        actor_id: owner.clone(),
        initiating_actor_id: owner.clone(),
        conversation_id: Some(uuid::Uuid::new_v4().to_string()),
        audience: vec![owner],
        project_id: None,
        resource_id: None,
        policy_revision: 1,
        automation_grant_id: None,
        external_grant_id: None,
        capabilities: vec![],
    };
    assert!(approved_config(&binding, &ctx).is_ok());
    ctx.audience.push(uuid::Uuid::new_v4().to_string());
    assert!(approved_config(&binding, &ctx).is_err());
}

#[test]
fn organization_binding_is_app_owned_and_cannot_borrow_a_personal_scope() {
    let org = uuid::Uuid::new_v4().to_string();
    let actor = uuid::Uuid::new_v4().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let connection = uuid::Uuid::new_v4().to_string();
    let wire = json!({"id":id,"scope":format!("outbound-{id}"),"credentialOwnerId":org,
        "ownership":"organization","organizationConnectionId":connection,"credentialScope":format!("outbound-org-{connection}"),
        "provider":{"id":"org-source","label":"Synthetic organization source","organizationId":org,
            "resourceId":uuid::Uuid::new_v4(),"resourceUrl":"http://127.0.0.1:17514/resource",
            "readUrl":"http://127.0.0.1:17514/read","authorizationOrigin":"http://127.0.0.1:17514",
            "synthetic":true,"ownership":"organization"}});
    let ctx = crate::contracts::ExecutionContext {
        organization_id: org.clone(),
        actor_id: actor.clone(),
        initiating_actor_id: actor.clone(),
        conversation_id: Some(uuid::Uuid::new_v4().to_string()),
        audience: vec![actor.clone(), uuid::Uuid::new_v4().to_string()],
        project_id: None,
        resource_id: None,
        policy_revision: 1,
        automation_grant_id: None,
        external_grant_id: None,
        capabilities: vec![],
    };
    let binding: Binding = serde_json::from_value(wire.clone()).unwrap();
    assert!(approved_config(&binding, &ctx).is_ok());
    assert!(
        binding.responder().unwrap().is_none(),
        "The approving human is never a synthetic credential user"
    );
    assert_eq!(
        binding.authorization().credential_owner(),
        CredentialOwner::App
    );
    for (field, value) in [
        ("credentialOwnerId", json!(actor)),
        ("credentialOwnerId", json!(uuid::Uuid::new_v4())),
        ("organizationConnectionId", Value::Null),
        ("organizationConnectionId", json!("not-a-connection")),
        ("credentialScope", json!(format!("outbound-{id}"))),
        ("credentialScope", json!("outbound-org-forged")),
        ("scope", json!(format!("outbound-{connection}"))),
        ("ownership", json!("personal")),
    ] {
        let mut changed = wire.clone();
        changed[field] = value;
        assert!(
            approved_config(&serde_json::from_value(changed).unwrap(), &ctx).is_err(),
            "Refuse changed {field}"
        );
    }
    let foreign = crate::contracts::ExecutionContext {
        organization_id: uuid::Uuid::new_v4().to_string(),
        ..ctx.clone()
    };
    assert!(approved_config(&binding, &foreign).is_err());
    let external = crate::contracts::ExecutionContext {
        external_grant_id: Some(uuid::Uuid::new_v4().to_string()),
        ..ctx
    };
    assert!(approved_config(&binding, &external).is_err());
}

#[test]
fn broker_error_projection_never_publishes_state_code_or_provider_body() {
    let scope = "outbound-safe";
    let error =
        ConnectionAuthError::Failed(adam_protocol::ConnectionAuthorizationFailedError::new(
            "secret-inner-name",
            Some("state=secret-state&code=secret-code provider-body".into()),
            Some("unknown_state".into()),
            Some(false),
        ));
    let safe = provider::safe_broker_error(scope, error);
    let output = format!("{safe:?}");
    assert!(!output.contains("secret-") && !output.contains("provider-body"));
    assert!(output.contains("unknown_state"));
    let required =
        ConnectionAuthError::Required(adam_protocol::ConnectionAuthorizationRequiredError::new(
            "secret-inner-name",
            Some("secret-state".into()),
        ));
    assert!(matches!(
        provider::safe_broker_error(scope, required),
        ConnectionAuthError::Required(_)
    ));
}

#[test]
fn regenerated_tool_operation_uses_exact_runtime_callback_scope() {
    let id = uuid::Uuid::new_v4();
    let result = adam_harness::authorization::NamedAuthorizationResult {
        name: format!("outbound-{id}"),
        result: adam_harness::authorization::AuthorizationResult {
            attempt_id: Some("original-attempt".into()),
            instance_id: None,
            resume: None,
            callback: adam::AuthorizationCallback {
                method: "GET".into(),
                params: std::collections::BTreeMap::new(),
                body: None,
            },
            hook_url: "https://native.invalid/exact-original-hook".into(),
            principal: None,
        },
    };
    let resumed = resume_scope(std::slice::from_ref(&result))
        .unwrap()
        .unwrap();
    assert_eq!(resumed["bindingId"], id.to_string());
    assert_eq!(resumed["attemptId"], "original-attempt");
    assert_eq!(
        resumed["callbackUrl"],
        "https://native.invalid/exact-original-hook"
    );
    assert!(
        resume_scope(&[result.clone(), result]).is_err(),
        "ambiguous callback cannot pick another scope"
    );
}

#[test]
fn refused_original_callback_is_consumed_before_a_fresh_read_operation() {
    let id = uuid::Uuid::new_v4();
    let callback = adam_harness::authorization::NamedAuthorizationResult {
        name: format!("outbound-{id}"),
        result: adam_harness::authorization::AuthorizationResult {
            attempt_id: Some("declined-original".into()),
            instance_id: None,
            resume: None,
            callback: adam::AuthorizationCallback {
                method: "GET".into(),
                params: std::collections::BTreeMap::from([(
                    "error".into(),
                    "access_denied".into(),
                )]),
                body: None,
            },
            hook_url: "https://native.invalid/original".into(),
            principal: None,
        },
    };
    let mut container = adam::context::ContextContainer::new();
    container.set(
        &adam_harness::authorization::PENDING_AUTHORIZATION_RESULT_KEY,
        vec![callback],
    );
    let context = adam::context::share(container);
    adam::context::with_context(&context, || {
        let original = resume_scope(&adam_harness::authorization::get_authorization_results())
            .unwrap()
            .unwrap();
        clear_failed_callback(&original).unwrap();
        assert!(adam_harness::authorization::get_authorization_results().is_empty());
        assert!(
            resume_scope(&adam_harness::authorization::get_authorization_results())
                .unwrap()
                .is_none(),
            "fresh operation is no longer silently rebound to the declined attempt"
        );
        clear_failed_callback(&original).unwrap();
    });
}
