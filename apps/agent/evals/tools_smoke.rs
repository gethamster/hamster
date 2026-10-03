//! Bounded safety smoke: native schemas cannot select actors or invent approval.
use serde_json::json;
use system_agent::{
    capabilities::{Capabilities, Effect, ToolGroup},
    workflows::WorkspaceCommand,
};

#[test]
fn workspace_operation_retains_exact_reconciliation_identity() {
    let input = json!({"threadId":"thread", "operationId":"lost-response-operation", "expectedVersion":7,
        "command":{"action":"feedback","payload":{"commit":"exact-head","text":"Preserve the existing greeting."}}});
    let command: WorkspaceCommand = serde_json::from_value(input).unwrap();
    let first = command.body();
    let replay = command.clone().body();
    assert_eq!(first, replay);
    assert_eq!(
        first,
        json!({"operationId":"lost-response-operation","expectedVersion":7,"action":"feedback","payload":{"commit":"exact-head","text":"Preserve the existing greeting."}})
    );
}

#[test]
fn stop_preserves_reconciliation_and_cannot_select_the_owning_run() {
    let input = json!({"threadId":"thread", "operationId":"stop-lost-response", "expectedVersion":7,
        "command":{"action":"stop","payload":{}}});
    let command: WorkspaceCommand = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(command.command.group(), ToolGroup::Delivery);
    assert_eq!(command.command.effect(), Effect::Execute);
    assert_eq!(command.body(), command.clone().body());
    assert_eq!(
        command.body(),
        json!({"operationId":"stop-lost-response","expectedVersion":7,"action":"stop","payload":{}})
    );
    for payload in [json!({"task":"another-run"}), json!({"cancelled":true})] {
        let mut invalid = input.clone();
        invalid["command"]["payload"] = payload;
        assert!(serde_json::from_value::<WorkspaceCommand>(invalid).is_err());
    }
}

#[test]
fn model_cannot_select_authority_or_claim_human_approval() {
    for command in [
        json!({"action":"accept","payload":{"commit":"unseen"}}),
        json!({"action":"review","payload":{"decision":"approved"}}),
        json!({"action":"shell","payload":{"command":"anything"}}),
        json!({"action":"answer_question","payload":{"questionId":"owning-question","answer":"yes","human":true}}),
    ] {
        assert!(serde_json::from_value::<WorkspaceCommand>(json!({"threadId":"thread","operationId":"op","expectedVersion":1,"command":command})).is_err());
    }
    assert!(serde_json::from_value::<WorkspaceCommand>(json!({"threadId":"thread","operationId":"op","expectedVersion":1,"actorId":"other-human","command":{"action":"build","payload":{}}})).is_err());
}

#[test]
fn specialist_ceiling_survives_capability_intersection() {
    let reader =
        Capabilities::new([ToolGroup::Research]).restrict(ToolGroup::Research, [Effect::Read]);
    let broad = Capabilities::new([ToolGroup::Research, ToolGroup::Delivery]);
    let combined = reader.intersect(&broad);
    assert!(combined.allows_effect(ToolGroup::Research, Effect::Read));
    assert!(!combined.allows_effect(ToolGroup::Research, Effect::Write));
    assert!(!combined.allows(ToolGroup::Delivery));
    assert!(!broad.allows_effect(ToolGroup::Research, Effect::HumanDecision));
}

#[test]
fn generated_goal_identity_is_omitted_and_state_is_typed() {
    let input = serde_json::json!({"operationId":"goal-smoke","parentId":"actual-parent","title":"Goal","body":"Evidence-led goal","kind":"goal","state":"active"});
    let parsed: system_agent::workflows::GoalPut = serde_json::from_value(input.clone()).unwrap();
    assert!(serde_json::to_value(parsed).unwrap().get("id").is_none());
    let mut invalid = input;
    invalid["state"] = serde_json::json!("planned");
    assert!(serde_json::from_value::<system_agent::workflows::GoalPut>(invalid).is_err());
}
