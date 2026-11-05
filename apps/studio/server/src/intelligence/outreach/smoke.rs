use super::*;
#[test]
fn dm_proof_rejects_group_stale_or_extra_human() {
    let actor = Uuid::new_v4();
    let route = Route {
        context: ExecutionContext {
            organization_id: Uuid::new_v4(),
            actor_id: actor,
            initiating_actor_id: actor,
            conversation_id: Some(Uuid::new_v4()),
            audience: vec![actor],
            project_id: None,
            resource_id: None,
            policy_revision: 0,
            automation_grant_id: None,
            external_grant_id: None,
            capabilities: vec![],
        },
        request_hash: "proof".into(),
        session_id: "session-original".into(),
        target_id: Uuid::new_v4(),
        target_version: 1,
        respondent_id: actor,
        binding_id: Uuid::new_v4(),
        connection_id: Uuid::new_v4(),
        workspace_id: "T-one".into(),
        external_member_id: "U-bob".into(),
        expires_at: Utc::now() + chrono::Duration::hours(1),
        invocation_id: None,
    };
    let proof = json!({"workspaceId":"T-one","channelId":"D-one","private":true,"isDirectMessage":true,"members":["U-bob"],"observedAt":Utc::now().timestamp()});
    assert_eq!(proof_matches(&route, &proof, None).unwrap(), "D-one");
    for (key, value) in [
        ("members", json!(["U-bob", "U-other"])),
        ("observedAt", json!(Utc::now().timestamp() - 31)),
        ("isDirectMessage", json!(false)),
        ("workspaceId", json!("T-other")),
    ] {
        let mut invalid = proof.clone();
        invalid[key] = value;
        assert!(proof_matches(&route, &invalid, None).is_err());
    }
    assert!(proof_matches(&route, &proof, Some("D-other")).is_err());
}
