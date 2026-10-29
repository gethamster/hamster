//! Pure external proposal contracts. Human authentication and owning action admission
//! are deliberately performed by the existing command handlers, never by these types.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewPayload {
    pub artifact_id: Uuid,
    pub version: i64,
    pub decision: ReviewDecision,
    pub comment: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptPayload {
    pub commit: String,
    pub validation_id: String,
    pub preview_id: String,
    pub artifact_digest: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleasePayload {
    pub acceptance_operation_id: String,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "action", content = "payload", rename_all = "snake_case")]
pub enum ProposedAction {
    Review(ReviewPayload),
    Accept(AcceptPayload),
    Release(ReleasePayload),
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalDecisionRequest {
    pub operation_id: String,
    pub thread_id: Uuid,
    pub expected_version: i64,
    pub respondent_id: Uuid,
    pub expires_in_seconds: u32,
    #[serde(flatten)]
    pub proposal: ProposedAction,
}
fn default_expiry() -> u32 {
    900
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRequest {
    operation_id: String,
    thread_id: Uuid,
    expected_version: i64,
    respondent_id: Uuid,
    action: String,
    payload: serde_json::Value,
    #[serde(default = "default_expiry")]
    expires_in_seconds: u32,
}
impl<'de> Deserialize<'de> for ExternalDecisionRequest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawRequest::deserialize(deserializer)?;
        let proposal = match raw.action.as_str() {
            "review" => ProposedAction::Review(
                serde_json::from_value(raw.payload).map_err(serde::de::Error::custom)?,
            ),
            "accept" => ProposedAction::Accept(
                serde_json::from_value(raw.payload).map_err(serde::de::Error::custom)?,
            ),
            "release" => ProposedAction::Release(
                serde_json::from_value(raw.payload).map_err(serde::de::Error::custom)?,
            ),
            _ => return Err(serde::de::Error::custom("unsupported decision action")),
        };
        Ok(Self {
            operation_id: raw.operation_id,
            thread_id: raw.thread_id,
            expected_version: raw.expected_version,
            respondent_id: raw.respondent_id,
            expires_in_seconds: raw.expires_in_seconds,
            proposal,
        })
    }
}
fn bounded(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains('\0')
}
pub fn valid_operation_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":_.-".contains(&byte))
}
impl HumanResponse {
    pub fn validate(&self) -> Result<(), &'static str> {
        if valid_operation_id(&self.operation_id) {
            Ok(())
        } else {
            Err("invalid response operation ID")
        }
    }
}
impl ExternalDecisionRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !valid_operation_id(&self.operation_id)
            || self.expected_version < 0
            || !(60..=3600).contains(&self.expires_in_seconds)
        {
            return Err("invalid proposal identity, version or expiry");
        }
        let valid = match &self.proposal {
            ProposedAction::Review(p) => {
                p.version >= 0
                    && p.comment.len() <= 4_000
                    && !p.comment.contains('\0')
                    && (p.decision != ReviewDecision::ChangesRequested
                        || !p.comment.trim().is_empty())
            }
            ProposedAction::Accept(p) => {
                p.commit.len() == 40
                    && p.commit.bytes().all(|c| c.is_ascii_hexdigit())
                    && bounded(&p.validation_id, 256)
                    && bounded(&p.preview_id, 256)
                    && bounded(&p.artifact_digest, 256)
            }
            ProposedAction::Release(p) => valid_operation_id(&p.acceptance_operation_id),
        };
        if valid {
            Ok(())
        } else {
            Err("invalid action payload")
        }
    }
    /// Hash typed, normalized caller inputs only, before reading admission evidence.
    pub fn fingerprint(&self) -> String {
        hex::encode(Sha256::digest(
            serde_json::to_vec(self).expect("typed proposal serialization"),
        ))
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionIdentity {
    pub org_id: Uuid,
    pub project_id: Uuid,
    pub requester_actor_id: Uuid,
    pub creation_operation_id: String,
}
impl SubmissionIdentity {
    pub fn new(
        org_id: Uuid,
        project_id: Uuid,
        requester_actor_id: Uuid,
        request: &ExternalDecisionRequest,
    ) -> Self {
        Self {
            org_id,
            project_id,
            requester_actor_id,
            creation_operation_id: request.operation_id.clone(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HumanDecision {
    Approve,
    Decline,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HumanResponse {
    pub operation_id: String,
    pub decision: HumanDecision,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceVersion {
    pub resource_id: Uuid,
    pub version: i64,
}
/// Server-owned immutable admission evidence. Never deserialize this from an agent request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdmissionWitness {
    pub origin_grant: Uuid,
    pub auth_revision: i64,
    pub source_versions: Vec<SourceVersion>,
    pub canonical_evidence: serde_json::Value,
    pub expires_at: DateTime<Utc>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChallengeState {
    Pending,
    Approved,
    Declined,
    Admitted,
    Completed,
    Expired,
    Rejected,
}
impl ChallengeState {
    #[cfg(test)]
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Pending,
                Self::Approved | Self::Declined | Self::Expired | Self::Rejected
            ) | (
                Self::Approved,
                Self::Admitted | Self::Expired | Self::Rejected
            ) | (Self::Admitted, Self::Completed | Self::Rejected)
        )
    }
}
