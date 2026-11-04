//! Closed workspace operations. Actor, organization and policy come from the host,
//! never from model arguments. A caller must preserve an operation on uncertainty.
use crate::capabilities::{Effect, ToolGroup};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceCommand {
    pub thread_id: String,
    pub operation_id: String,
    pub expected_version: i64,
    pub command: WorkspaceAction,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "action",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum WorkspaceAction {
    CreateArtifact {
        title: String,
        kind: ArtifactKind,
        body: String,
    },
    ArtifactMetadata {
        #[serde(rename = "artifactId")]
        artifact_id: String,
        title: String,
    },
    CreateDiscussion {
        title: String,
        handoff: String,
        #[serde(rename = "parentId", skip_serializing_if = "Option::is_none")]
        parent_id: Option<String>,
    },
    RequestReview {
        #[serde(rename = "artifactId")]
        artifact_id: String,
        #[serde(rename = "reviewerId")]
        reviewer_id: String,
        version: i64,
    },
    Feedback {
        commit: String,
        text: String,
        #[serde(rename = "findingIds", default, skip_serializing_if = "Vec::is_empty")]
        finding_ids: Vec<String>,
    },
    Retry {},
    Stop {},
    AnswerQuestion {
        #[serde(rename = "questionId")]
        question_id: String,
        answer: String,
    },
    AssignQuestion {
        #[serde(rename = "questionId")]
        question_id: String,
        #[serde(rename = "assigneeId")]
        assignee_id: String,
    },
    Finding {
        summary: String,
        kind: FindingKind,
        severity: Severity,
    },
    ResolveFinding {
        #[serde(rename = "findingId")]
        finding_id: String,
        summary: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Brief,
    Criteria,
    Plan,
    Document,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    Bug,
    Improvement,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

impl WorkspaceAction {
    pub fn group(&self) -> ToolGroup {
        match self {
            Self::CreateDiscussion { .. } => ToolGroup::Collaboration,
            Self::CreateArtifact { .. }
            | Self::ArtifactMetadata { .. }
            | Self::RequestReview { .. } => ToolGroup::Artifacts,
            Self::Feedback { .. }
            | Self::Retry { .. }
            | Self::Stop { .. }
            | Self::AnswerQuestion { .. }
            | Self::AssignQuestion { .. } => ToolGroup::Delivery,
            Self::Finding { .. } | Self::ResolveFinding { .. } => ToolGroup::Signals,
        }
    }
    pub fn effect(&self) -> Effect {
        match self {
            Self::Feedback { .. }
            | Self::Retry { .. }
            | Self::Stop { .. }
            | Self::AnswerQuestion { .. }
            | Self::ResolveFinding { .. } => Effect::Execute,
            _ => Effect::Write,
        }
    }
}
impl WorkspaceCommand {
    /// The exact Studio command body, with no replacement operation ID generated.
    pub fn body(&self) -> Value {
        let action = serde_json::to_value(&self.command).expect("closed serializable command");
        json!({"operationId":self.operation_id,"expectedVersion":self.expected_version,"action":action["action"],"payload":action["payload"]})
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateThread {
    pub operation_id: String,
    pub idea: String,
    pub thread_kind: ThreadKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub parent_thread_ids: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    Work,
    Goal,
    Initiative,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContextQuery {
    Projects {},
    Threads {},
    Thread {
        id: String,
    },
    ThreadDelivery {
        id: String,
    },
    Document {
        id: String,
    },
    ThreadEvents {
        id: String,
        cursor: Option<i64>,
    },
    DocumentRevisions {
        id: String,
    },
    DocumentRevision {
        id: String,
        #[serde(rename = "checkpointId")]
        checkpoint_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentRead {
    pub document_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentEdit {
    pub operation_id: String,
    pub document_id: String,
    pub expected_sequence: i64,
    pub find: String,
    pub replacement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignalsInspect {
    pub thread_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignalsInvestigation {
    pub operation_id: String,
    pub action: SignalsInvestigationAction,
    pub investigation_id: Option<String>,
    pub payload: serde_json::Value,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignalsInvestigationAction {
    Claim,
    Query,
    Complete,
}

#[cfg(test)]
mod signals_contract_tests {
    use super::*;

    #[test]
    fn event_trigger_proposal_has_no_caller_selected_authority() {
        let original = json!({"operationId":"stable-proposal","targetId":"work",
            "targetVersion":3,"action":"agent.invoke","intent":"routine","arguments":{},
            "expiresAt":"2026-10-12T00:00:00Z","maxInvocations":2,"maxAttempts":1,
            "budgetKind":"bounded_calls","maxModelCalls":2,"maxInputBytes":10000,"maxOutputBytes":10000});
        let legacy: AutomationRequest = serde_json::from_value(original.clone()).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap(), original);
        let mut event = original;
        event["trigger"] = json!({"kind":"signals.finding.created.v1"});
        let parsed: AutomationRequest = serde_json::from_value(event.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), event);
        for key in [
            "binding",
            "cursor",
            "runId",
            "releaseId",
            "grantId",
            "actorId",
        ] {
            let mut forged = event.clone();
            forged["trigger"][key] = json!("forged");
            assert!(serde_json::from_value::<AutomationRequest>(forged).is_err());
        }
        event["trigger"]["kind"] = json!("caller.custom_event");
        assert!(serde_json::from_value::<AutomationRequest>(event).is_err());
    }

    #[test]
    fn feedback_preserves_exact_findings_and_operation() {
        let input = json!({"threadId":"thread","operationId":"original-repair","expectedVersion":7,
            "command":{"action":"feedback","payload":{"commit":"exact-commit","text":"Repair",
                "findingIds":["exact-finding"]}}});
        let command: WorkspaceCommand = serde_json::from_value(input.clone()).unwrap();
        let body = command.body();
        assert_eq!(body["operationId"], "original-repair");
        assert_eq!(body["payload"], input["command"]["payload"]);
        assert_eq!(command.command.effect(), Effect::Execute);
        let simple: WorkspaceAction = serde_json::from_value(json!({"action":"feedback",
            "payload":{"commit":"exact-commit","text":"Repair"}}))
        .unwrap();
        assert!(
            serde_json::to_value(simple).unwrap()["payload"]
                .get("findingIds")
                .is_none()
        );
        for key in ["actorId", "approved", "grantId", "releaseId"] {
            let mut forged = input.clone();
            forged["command"]["payload"][key] = json!("claim");
            assert!(serde_json::from_value::<WorkspaceCommand>(forged).is_err());
        }
        assert!(
            serde_json::from_value::<SignalsInspect>(
                json!({"threadId":"thread","actorId":"forged"})
            )
            .is_err()
        );
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    pub id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Search {
    pub query: String,
    pub limit: Option<u16>,
    /// accepted, proposed, historical or reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}
/// The project's vocabulary terms.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VocabularyTerms {
    /// accepted, proposed, historical or reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}
/// One vocabulary term by stable ID.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VocabularyTerm {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}
/// Phrases a request or message uses for business concepts.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VocabularyCoverage {
    /// Each phrase as the person wrote it, for example "tenant group" or "pitch".
    pub phrases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Neighbors {
    pub id: String,
    pub limit: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rels: Vec<String>,
    /// in, out or both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgePut {
    pub operation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub parent_id: String,
    pub title: String,
    pub body: String,
    pub source_resource_id: Option<String>,
    pub source_version: Option<i64>,
    pub expected_version: Option<i64>,
    pub supersedes_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeLink {
    pub operation_id: String,
    pub from_id: String,
    pub to_id: String,
    pub relation: String,
    pub expected_version: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteVersioned {
    pub operation_id: String,
    pub id: String,
    pub expected_version: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalPut {
    pub operation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub parent_id: String,
    pub title: String,
    pub body: String,
    pub kind: GoalKind,
    pub state: GoalState,
    pub goal_id: Option<String>,
    pub measure_value: Option<f64>,
    pub measure_target: Option<f64>,
    pub unit: Option<String>,
    pub source_resource_id: Option<String>,
    pub source_version: Option<i64>,
    pub expected_version: Option<i64>,
    pub supersedes_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalKind {
    Goal,
    Initiative,
    Measure,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalState {
    Draft,
    Active,
    Paused,
    Achieved,
    Abandoned,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalEvidence {
    pub operation_id: String,
    pub id: String,
    pub source_id: String,
    pub source_version: i64,
    pub body: String,
    pub expected_version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionCreate {
    pub invocation_id: String,
    pub respondent_id: String,
    pub kind: DecisionKind,
    pub question: String,
    pub operation_id: String,
    pub expires_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Approval,
    Clarification,
    Connection,
    Scope,
    Budget,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvocationCreate {
    pub grant_id: String,
    pub target_id: String,
    pub target_version: i64,
    pub action: RegisteredAction,
    pub operation_id: String,
    pub arguments: serde_json::Map<String, Value>,
    pub work_ref: Option<Value>,
    pub max_tokens: i64,
    pub max_attempts: u8,
    pub deadline: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AutomationRequest {
    pub operation_id: String,
    pub target_id: String,
    pub target_version: i64,
    pub action: RegisteredAction,
    pub intent: AutomationIntent,
    pub arguments: serde_json::Map<String, Value>,
    pub expires_at: String,
    pub max_invocations: u8,
    pub max_attempts: u8,
    pub budget_kind: BoundedCallBudget,
    pub max_model_calls: u8,
    pub max_input_bytes: i64,
    pub max_output_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<AutomationTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekdays: Option<Vec<u8>>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum AutomationTrigger {
    #[serde(rename = "signals.finding.created.v1")]
    SignalsFindingCreated {},
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationIntent {
    Invocation,
    Routine,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub enum BoundedCallBudget {
    #[serde(rename = "bounded_calls")]
    BoundedCalls,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub enum RegisteredAction {
    #[serde(rename = "agent.invoke")]
    AgentInvoke,
    #[serde(rename = "agent.continue")]
    AgentContinue,
    #[serde(rename = "work.submit")]
    WorkSubmit,
    #[serde(rename = "work.feedback")]
    WorkFeedback,
    #[serde(rename = "signals.remediate")]
    SignalsRemediate,
    #[serde(rename = "signals.inspect")]
    SignalsInspect,
    #[serde(rename = "connection.use")]
    ConnectionUse,
    #[serde(rename = "outbound.send")]
    OutboundSend,
    #[serde(rename = "document.edit")]
    DocumentEdit,
    #[serde(rename = "discussion.message")]
    DiscussionMessage,
    #[serde(rename = "release.accept")]
    ReleaseAccept,
    #[serde(rename = "release.promote")]
    ReleasePromote,
    #[serde(rename = "knowledge.read")]
    KnowledgeRead,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoutineCreate {
    pub grant_id: String,
    pub target_id: String,
    pub action: RegisteredAction,
    pub timezone: String,
    pub local_time: String,
    pub weekdays: Vec<u8>,
    pub arguments: serde_json::Map<String, Value>,
    pub max_tokens: i64,
    pub max_attempts: u8,
    pub operation_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutinePause {
    pub id: String,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvocationFinish {
    pub invocation_id: String,
    pub operation_id: String,
    pub summary: String,
    pub source_refs: Vec<InvocationEvidence>,
    #[serde(default)]
    pub receipt_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvocationEvidence {
    pub resource_id: String,
    pub version: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceLookup {
    pub resource_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "origin", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryRemember {
    Explicit {
        #[serde(rename = "operationId")]
        operation_id: String,
        title: Option<String>,
        body: String,
        /// Not needed: Studio checks the fact against the person's latest message.
        #[serde(rename = "sourceMessageOperationId")]
        source_message_operation_id: Option<String>,
        /// Correct an existing fact instead of adding one.
        #[serde(rename = "factId")]
        fact_id: Option<String>,
        #[serde(rename = "expectedVersion")]
        expected_version: Option<i64>,
        #[serde(rename = "validUntil")]
        valid_until: Option<String>,
    },
    Inferred {
        #[serde(rename = "operationId")]
        operation_id: String,
        title: Option<String>,
        body: String,
        #[serde(rename = "sourceId")]
        source_id: String,
        #[serde(rename = "sourceVersion")]
        source_version: i64,
        #[serde(rename = "factId")]
        fact_id: Option<String>,
        #[serde(rename = "expectedVersion")]
        expected_version: Option<i64>,
        #[serde(rename = "validUntil")]
        valid_until: Option<String>,
    },
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GuidanceGet {
    pub id: String,
    pub revision: Option<i64>,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GuidancePut {
    pub operation_id: String,
    pub id: Option<String>,
    pub parent_id: Option<String>,
    pub name: String,
    pub title: String,
    pub description: String,
    pub markdown: String,
    pub roles: Vec<String>,
    pub enabled: bool,
    pub expected_version: Option<i64>,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectionRequest {
    pub operation_id: String,
    pub project_id: String,
    pub ownership: ConnectionOwnership,
    pub provider: ConnectionProvider,
    pub invocation_id: Option<String>,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionOwnership {
    Personal,
    Organization,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionProvider {
    Claude,
    Openai,
    Grok,
    Other,
    Slack,
    Email,
}
