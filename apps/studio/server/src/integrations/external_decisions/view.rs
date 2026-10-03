//! The public projection deliberately omits admission grants and internal policy proof.
use super::contracts::{AdmissionWitness, ChallengeState, ExternalDecisionRequest};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn response_available(state: ChallengeState, eligible_human: bool) -> bool {
    eligible_human && state == ChallengeState::Pending
}

#[allow(clippy::too_many_arguments)]
pub fn public_view(
    id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    requester_id: Uuid,
    request: &ExternalDecisionRequest,
    witness: &AdmissionWitness,
    state: ChallengeState,
    receipt: Option<&Value>,
    public_origin: &str,
    eligible_human: bool,
) -> Value {
    let proposal = serde_json::to_value(&request.proposal).expect("typed proposal");
    json!({
        "id": id, "orgId": org_id, "projectId": project_id,
        "threadId": request.thread_id, "requesterId": requester_id,
        "respondentId": request.respondent_id,
        "action": proposal["action"], "payload": proposal["payload"],
        "expectedVersion": request.expected_version, "expiresAt": witness.expires_at,
        "state": state, "requestHash": request.fingerprint(),
        "sourceVersions": witness.source_versions, "canonicalEvidence": public_evidence(&witness.canonical_evidence),
        "decisionUrl": format!("{public_origin}/#decision={id}"),
        "receipt": receipt, "canRespond": response_available(state, eligible_human),
    })
}

fn public_evidence(evidence: &Value) -> Value {
    let mut result = serde_json::Map::new();
    for (key, fields) in [
        ("document", &["id", "title", "version", "body"][..]),
        (
            "revision",
            &[
                "commit",
                "validationId",
                "previewId",
                "artifactDigest",
                "expectedMainHead",
                "validatedTreeSha",
            ][..],
        ),
    ] {
        if let Some(source) = evidence[key].as_object() {
            let selected = fields
                .iter()
                .filter_map(|field| {
                    source
                        .get(*field)
                        .map(|value| ((*field).to_owned(), value.clone()))
                })
                .collect();
            result.insert(key.into(), Value::Object(selected));
        }
    }
    Value::Object(result)
}
