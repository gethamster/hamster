// The full contract module is compiled; these tests exercise a subset of it.
#[allow(dead_code)]
#[path = "../src/integrations/external_decisions/contracts.rs"]
mod contracts;
#[path = "../src/integrations/external_decisions/view.rs"]
mod view;
use chrono::{Duration, Utc};
use contracts::*;
use uuid::Uuid;
#[test]
fn public_view_does_not_leak_grant_and_external_cannot_respond() {
    let request: ExternalDecisionRequest = serde_json::from_value(serde_json::json!({"operationId":"create-1","threadId":Uuid::nil(),"expectedVersion":1,"respondentId":Uuid::nil(),"action":"release","payload":{"acceptanceOperationId":"accept-1"}})).unwrap();
    let secret_grant = Uuid::new_v4();
    let witness = AdmissionWitness {
        origin_grant: secret_grant,
        auth_revision: 1,
        source_versions: vec![],
        canonical_evidence: serde_json::json!({"originGrant": secret_grant,"proof":{"signature":"private"},"document":{"id":Uuid::nil(),"title":"Artifact","version":1,"body":"Reviewed text","secret":"hidden"}}),
        expires_at: Utc::now() + Duration::minutes(1),
    };
    let value = view::public_view(
        Uuid::nil(),
        Uuid::nil(),
        Uuid::nil(),
        Uuid::nil(),
        &request,
        &witness,
        ChallengeState::Pending,
        None,
        "https://foundry.example",
        false,
    );
    assert_eq!(value["canRespond"], false);
    assert_eq!(
        value["decisionUrl"],
        format!("https://foundry.example/#decision={}", Uuid::nil())
    );
    assert!(!value.to_string().contains(&secret_grant.to_string()));
    assert!(value.get("authRevision").is_none());
    assert_eq!(
        value["canonicalEvidence"]["document"]["body"],
        "Reviewed text"
    );
    assert!(value["canonicalEvidence"].get("proof").is_none());
    assert!(
        value["canonicalEvidence"]["document"]
            .get("secret")
            .is_none()
    );
}
#[test]
fn terminal_states_cannot_offer_response() {
    for state in [
        ChallengeState::Expired,
        ChallengeState::Rejected,
        ChallengeState::Admitted,
        ChallengeState::Completed,
        ChallengeState::Declined,
    ] {
        assert!(!view::response_available(state, true));
    }
    assert!(!view::response_available(ChallengeState::Pending, false));
    assert!(view::response_available(ChallengeState::Pending, true));
}
