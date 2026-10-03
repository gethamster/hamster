// Portable regressions exercise the mounted production contracts directly.
use crate::integrations::external_decisions::contracts::*;
use uuid::Uuid;
fn request() -> serde_json::Value {
    serde_json::json!({"operationId":"create-1","threadId":Uuid::nil(),"expectedVersion":1,"respondentId":Uuid::nil(),"action":"review","payload":{"artifactId":Uuid::nil(),"version":2,"decision":"approved","comment":"Fine"}})
}
#[test]
fn rejects_forged_fields() {
    for field in [
        "actorId",
        "orgId",
        "projectId",
        "human",
        "redirectUri",
        "originGrant",
    ] {
        let mut v = request();
        v[field] = serde_json::json!("x");
        assert!(serde_json::from_value::<ExternalDecisionRequest>(v).is_err());
    }
    let mut v = request();
    v["payload"]["actorId"] = serde_json::json!("x");
    assert!(serde_json::from_value::<ExternalDecisionRequest>(v).is_err());
    assert!(
        serde_json::from_value::<HumanResponse>(
            serde_json::json!({"operationId":"response","decision":"approve","payload":{}})
        )
        .is_err()
    );
}
#[test]
fn normalized_identity() {
    let a: ExternalDecisionRequest = serde_json::from_value(request()).unwrap();
    let mut v = request();
    v["expiresInSeconds"] = serde_json::json!(900);
    let b: ExternalDecisionRequest = serde_json::from_value(v).unwrap();
    assert_eq!(a.fingerprint(), b.fingerprint());
    let identity = SubmissionIdentity::new(Uuid::nil(), Uuid::nil(), Uuid::nil(), &a);
    assert_eq!(identity.creation_operation_id, "create-1");
    for field in [
        "operationId",
        "threadId",
        "respondentId",
        "expectedVersion",
        "expiresInSeconds",
        "payload",
    ] {
        let mut v = request();
        v[field] = match field {
            "operationId" => serde_json::json!("other"),
            "threadId" | "respondentId" => serde_json::json!(Uuid::new_v4()),
            "expectedVersion" => serde_json::json!(2),
            "expiresInSeconds" => serde_json::json!(60),
            _ => {
                serde_json::json!({"artifactId":Uuid::nil(),"version":3,"decision":"approved","comment":"Fine"})
            }
        };
        let b: ExternalDecisionRequest = serde_json::from_value(v).unwrap();
        assert_ne!(a.fingerprint(), b.fingerprint());
    }
}
#[test]
fn bounds_and_actions() {
    for expiry in [59, 3601] {
        let mut v = request();
        v["expiresInSeconds"] = serde_json::json!(expiry);
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(v)
                .unwrap()
                .validate()
                .is_err()
        );
    }
    for (action, payload) in [
        (
            "accept",
            serde_json::json!({"commit":"a".repeat(40),"validationId":"v","previewId":"p","artifactDigest":"sha256:abc"}),
        ),
        (
            "release",
            serde_json::json!({"acceptanceOperationId":"accepted"}),
        ),
    ] {
        let mut v = request();
        v["action"] = serde_json::json!(action);
        v["payload"] = payload;
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(v)
                .unwrap()
                .validate()
                .is_ok()
        );
    }
    let mut v = request();
    v["action"] = serde_json::json!("promote");
    assert!(serde_json::from_value::<ExternalDecisionRequest>(v).is_err());
}
#[test]
fn cas() {
    assert!(ChallengeState::Pending.can_transition_to(ChallengeState::Approved));
    assert!(ChallengeState::Pending.can_transition_to(ChallengeState::Declined));
    assert!(ChallengeState::Approved.can_transition_to(ChallengeState::Admitted));
    assert!(ChallengeState::Admitted.can_transition_to(ChallengeState::Completed));
    for s in [
        ChallengeState::Completed,
        ChallengeState::Declined,
        ChallengeState::Expired,
    ] {
        assert!(!s.can_transition_to(ChallengeState::Pending));
        assert!(!s.can_transition_to(ChallengeState::Admitted));
    }
    assert!(!ChallengeState::Pending.can_transition_to(ChallengeState::Completed));
}

#[test]
fn rejects_invalid_typed_payloads_and_identity() {
    for field in ["operationId", "expectedVersion"] {
        let mut value = request();
        value[field] = if field == "operationId" {
            serde_json::json!(" ")
        } else {
            serde_json::json!(-1)
        };
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    for payload in [
        serde_json::json!({"artifactId":Uuid::nil(),"version":-1,"decision":"approved","comment":"Fine"}),
        serde_json::json!({"artifactId":Uuid::nil(),"version":2,"decision":"approved","comment":"\u{0000}"}),
        serde_json::json!({"artifactId":Uuid::nil(),"version":2,"decision":"approved","comment":"x".repeat(16_385)}),
    ] {
        let mut value = request();
        value["payload"] = payload;
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let mut value = request();
    value["action"] = serde_json::json!("accept");
    value["payload"] = serde_json::json!({"commit":"invalid","validationId":"v","previewId":"p","artifactDigest":"digest"});
    assert!(
        serde_json::from_value::<ExternalDecisionRequest>(value.clone())
            .unwrap()
            .validate()
            .is_err()
    );
    value["action"] = serde_json::json!("release");
    value["payload"] = serde_json::json!({"acceptanceOperationId":""});
    assert!(
        serde_json::from_value::<ExternalDecisionRequest>(value.clone())
            .unwrap()
            .validate()
            .is_err()
    );
}
#[test]
fn wire_roundtrip_and_server_witness_are_separate() {
    let req: ExternalDecisionRequest = serde_json::from_value(request()).unwrap();
    let hash = req.fingerprint();
    let serialized = serde_json::to_value(&req).unwrap();
    assert_eq!(serialized["action"], "review");
    assert!(serialized.get("proposal").is_none());
    assert_eq!(
        serde_json::from_value::<ExternalDecisionRequest>(serialized).unwrap(),
        req
    );
    let witness = AdmissionWitness {
        origin_grant: Uuid::new_v4(),
        auth_revision: 1,
        source_versions: vec![SourceVersion {
            resource_id: Uuid::nil(),
            version: 2,
        }],
        canonical_evidence: serde_json::json!({"artifactId":Uuid::nil(),"version":2}),
        expires_at: chrono::Utc::now(),
    };
    assert_eq!(
        serde_json::from_value::<AdmissionWitness>(serde_json::to_value(&witness).unwrap())
            .unwrap(),
        witness
    );
    assert_eq!(req.fingerprint(), hash);
    let response: HumanResponse =
        serde_json::from_value(serde_json::json!({"operationId":"respond","decision":"decline"}))
            .unwrap();
    assert_eq!(response.decision, HumanDecision::Decline);
}

#[test]
fn canonical_operation_ids_and_review_comments() {
    for id in ["", "with space", "slash/id", "é", &"x".repeat(129)] {
        let mut value = request();
        value["operationId"] = serde_json::json!(id);
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
        let response: HumanResponse =
            serde_json::from_value(serde_json::json!({"operationId":id,"decision":"approve"}))
                .unwrap();
        assert!(response.validate().is_err());
        value["operationId"] = serde_json::json!("valid:_.-1");
        value["action"] = serde_json::json!("release");
        value["payload"] = serde_json::json!({"acceptanceOperationId":id});
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let response: HumanResponse = serde_json::from_value(
        serde_json::json!({"operationId":"valid:_.-1","decision":"approve"}),
    )
    .unwrap();
    assert!(response.validate().is_ok());
    for comment in [" ".to_string(), "é".repeat(2001)] {
        let mut value = request();
        value["payload"]["decision"] = serde_json::json!("changes_requested");
        value["payload"]["comment"] = serde_json::json!(comment);
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let original: ExternalDecisionRequest = serde_json::from_value(request()).unwrap();
    let mut changed = request();
    changed["action"] = serde_json::json!("release");
    changed["payload"] = serde_json::json!({"acceptanceOperationId":"accepted-1"});
    assert_ne!(
        original.fingerprint(),
        serde_json::from_value::<ExternalDecisionRequest>(changed)
            .unwrap()
            .fingerprint()
    );
    assert!(
        serde_json::from_value::<HumanResponse>(
            serde_json::json!({"operationId":"valid","decision":"approved"})
        )
        .is_err()
    );
}
