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
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContextQuery {
    Projects {},
    Threads {
        /// Only for `kind: "threads"`: words matched against every thread's title and brief,
        /// including Done threads older than the newest 100. Omit it to list those newest 100.
        /// `kind: "threads"` has no `cursor` pagination; use `q` to search older threads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        q: Option<String>,
        /// Only for `kind: "threads"`: set `true` for silent internal or pre-flight overlap checks
        /// so chat surfaces do not render an unrequested inline Threads card. Omit or set `false`
        /// when the person explicitly asked to list or view threads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        silent: Option<bool>,
    },
    Thread {
        /// Resource UUID. Required for `kind: "thread"`, `"thread_delivery"`, `"document"`,
        /// `"thread_events"`, `"document_revisions"`, and `"document_revision"`.
        /// Not used for `kind: "projects"` or `"threads"`.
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
        /// Only for `kind: "thread_events"`: integer event sequence cursor from a previous
        /// `thread_events` page. Not supported for `kind: "threads"` (use `q` instead).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<i64>,
    },
    DocumentRevisions {
        id: String,
    },
    DocumentRevision {
        id: String,
        /// Only for `kind: "document_revision"`: the checkpoint/revision UUID to read.
        #[serde(rename = "checkpointId")]
        checkpoint_id: String,
    },
}

/// Known optional/sibling fields across [`ContextQuery`] variants that appear together after
/// `object_root` flattens the tagged enum schema.
const CONTEXT_QUERY_SIBLING_FIELDS: [&str; 5] = ["q", "silent", "id", "cursor", "checkpointId"];

/// Sanitize flattened `context` tool inputs before strict [`ContextQuery`] deserialization:
/// - Rejects non-null `cursor` on `kind: "threads"` with an actionable error instead of a raw
///   serde `unknown field 'cursor', expected 'q'` failure.
/// - Strips explicit `null` values only for the known sibling variant fields above so models
///   filling unused nullable properties of the flattened schema do not fail deserialization,
///   while preserving `deny_unknown_fields` for any unknown key (even when `null`).
pub(crate) fn sanitize_context_input(mut input: Value) -> anyhow::Result<Value> {
    if let Some(map) = input.as_object_mut() {
        if map.get("kind").and_then(Value::as_str) == Some("threads")
            && map.get("cursor").is_some_and(|v| !v.is_null())
        {
            anyhow::bail!(
                "`cursor` is only supported for kind \"thread_events\". kind \"threads\" returns up to 100 newest threads and has no cursor pagination; pass `q` to search older threads by title or brief."
            );
        }
        for key in CONTEXT_QUERY_SIBLING_FIELDS {
            if map.get(key).is_some_and(Value::is_null) {
                map.remove(key);
            }
        }
    }
    Ok(input)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupHelpQuery {
    /// Optional setup topic: `slack`, `agent_kit` (or `claude_code`, `codex`, `cursor`,
    /// `antigravity`, `capy`, `omp`), `invite` (or `members`, `access`), `models`, `webhooks`, `telemetry`
    /// (or `error_alerts`), or `source`. Omit for an overview of all workspace setup links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Only for `telemetry`: the repository the person said their app runs from, as
    /// `owner/name`, or the name alone if that is all they gave. From a link, take only its
    /// `owner/name`, without `.git`. Omit when they named none: the name of an app is not the
    /// name of a repository. Never guess one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Only for `telemetry`, and only when the person asks to add or create an application, also
    /// when they give no name for it. Omit for a question and for plain telemetry setup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_application: Option<NewApplication>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewApplication {
    /// The name they gave the application, as they wrote it. The project it goes in is not its
    /// name. Omit when they gave none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The environment they gave: `production`, `staging`, `preview` or `development`. Omit when
    /// they gave none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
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
pub struct ResearchRead {
    pub source_id: String,
    pub path: String,
    /// First line to return, counted from 1. Use a search result's line, less a few, to read around a match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// Lines to return: 200 when omitted, 500 at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_count: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResearchSearchMode {
    /// Matching lines with their path and line number.
    Lines,
    /// Paths of the files that contain a match.
    Files,
    /// Paths of files whose name contains the query; with no query, every file under `path`.
    Paths,
}

/// Tells the model `query` is required, as plain text with no default. Studio refuses a search
/// without one, and a model that is told the field is optional leaves it out again and again.
/// The Rust type still accepts a call without it, so that call gets Studio's explanation.
fn require_query(schema: &mut schemars::Schema) {
    let Some(schema) = schema.as_object_mut() else {
        return;
    };
    if let Some(query) = schema
        .get_mut("properties")
        .and_then(|properties| properties.get_mut("query"))
        .and_then(serde_json::Value::as_object_mut)
    {
        query.remove("default");
        query.insert("type".into(), "string".into());
    }
    let required = schema
        .entry("required")
        .or_insert_with(|| serde_json::json!([]));
    if let Some(required) = required.as_array_mut()
        && !required.iter().any(|name| name == "query")
    {
        required.push("query".into());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = require_query)]
pub struct ResearchSearch {
    pub source_id: String,
    /// Text to find, on one line. Literal unless `regex` is true. Always send it; use an empty string only in `paths` mode, to list every file under `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// What to return: `lines` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ResearchSearchMode>,
    /// Limit the search to a directory or glob, such as `apps/studio` or `**/*.rs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Read `query` as a POSIX extended regular expression (PCRE syntax like `(?:...)` or `(?i)` is unsupported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<bool>,
    /// Most results: 10 lines when omitted and 50 at most; 50 paths when omitted and 200 at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignalsInspect {
    pub thread_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignalsLookupError {
    pub error_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncidentsList {
    /// A project the person names. Omit for the project of this conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncidentGet {
    /// The incident link or ID that the person gives, or the one they pick from a list. Omit for
    /// the incident of the message that this conversation is under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignalsInvestigation {
    pub operation_id: String,
    pub action: SignalsInvestigationAction,
    /// Required for query and complete: the ID claim returned.
    pub investigation_id: Option<String>,
    /// claim: {}. errors: text filters start, end (RFC 3339, last 30 days), scope, environment, service,
    /// operation, fingerprint, cohort, track, code, error_id, cursor. query: {tool, arguments} with
    /// startTime and endTime in arguments. complete: {summary, evidence, hypotheses, limitations},
    /// evidence being evidence_id values.
    #[schemars(schema_with = "any_value")]
    pub payload: serde_json::Value,
}

/// Any JSON value, written `{}`. schemars writes `true` for a `serde_json::Value`, which
/// JSON Schema allows but some OpenAI-compatible servers refuse: Ollama rejects the whole
/// request ("cannot unmarshal bool into ... ToolProperty"), so Chief could not answer.
fn any_value(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({})
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignalsInvestigationAction {
    Claim,
    Query,
    Complete,
    Errors,
}

#[cfg(test)]
mod signals_contract_tests {
    use super::*;

    #[test]
    fn the_investigation_payload_schema_is_an_object_that_allows_any_value() {
        let schema = schemars::schema_for!(SignalsInvestigation);
        let payload = schema.as_value()["properties"]["payload"]
            .as_object()
            .unwrap();
        assert!(payload.keys().eq(["description"]), "{payload:?}");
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
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("enum" = ["in", "out", "both", null]))]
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
pub struct ResourceLookup {
    pub resource_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "origin", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryRemember {
    Explicit {
        #[serde(rename = "operationId")]
        operation_id: String,
        /// A few words that name the fact.
        // Studio names a fact from its first line when there is no title, but a model that may
        // leave it out writes `titlePreference` and the like instead, and the call is refused.
        #[schemars(required)]
        title: Option<String>,
        /// At most 4000 characters.
        body: String,
        #[serde(rename = "sourceMessageOperationId")]
        #[schemars(skip)]
        source_message_operation_id: Option<String>,
        /// Correct an existing fact instead of adding one. Needs expectedVersion.
        #[serde(rename = "factId")]
        fact_id: Option<String>,
        #[serde(rename = "expectedVersion")]
        expected_version: Option<i64>,
        #[serde(rename = "validUntil")]
        #[schemars(extend("format" = "date"))]
        valid_until: Option<String>,
    },
    Inferred {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[schemars(required)]
        title: Option<String>,
        body: String,
        /// Required for inferred, and only for it: the ID of the source that shows the fact.
        #[serde(rename = "sourceId")]
        source_id: String,
        /// Required for inferred, and only for it.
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
    Email,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceProjectQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    pub project_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceRepositoriesSelect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    pub project_id: Option<String>,
    /// One or more repositories as `owner/name` or `owner/name@branch`.
    pub repositories: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceRepositoriesNew {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    pub project_id: Option<String>,
    /// The new repository's name, when the person gave one: letters, digits, `.`, `-` or `_`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The GitHub account or organization for it, when the person named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadCloseReason {
    Finished,
    Replaced,
    Dropped,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadClose {
    pub thread_id: String,
    pub operation_id: String,
    /// Why the thread closes.
    pub reason: ThreadCloseReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// At most 500 characters.
    pub note: Option<String>,
    /// Required when `reason` is `replaced`: the replacing thread. Leave out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadReopen {
    pub thread_id: String,
    pub operation_id: String,
    /// Why the closed thread reopens, in at most 500 characters.
    #[schemars(length(min = 1))]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadRetry {
    pub thread_id: String,
    pub operation_id: String,
    /// Optional delivery id to retry. When omitted, retries the latest blocked, exhausted, or failed delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadAnswerQuestion {
    pub thread_id: String,
    pub question_id: String,
    pub operation_id: String,
    pub answer: String,
}

// The states Studio gives a change. Studio's filter compares names and answers an unknown one
// with an empty list, which reads as "nothing is waiting", so the schema offers only these.
// A plain comment: a doc comment would be sent to the model with every request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum SourceChangeState {
    Pending,
    Held,
    Draft,
    Available,
    Approved,
    Merged,
    Rejected,
    Closed,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceChangesList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    pub project_id: Option<String>,
    /// Only changes in these states; omit for all. `pending` waits for approval, `held` is
    /// blocked, `draft` is a draft pull request, `available` is pushed but not raised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub states: Option<Vec<SourceChangeState>>,
    /// Maximum changes to return (default 25, max 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceChangeGet {
    /// The `id` from `source_changes_list`, as written there.
    pub change_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    pub project_id: Option<String>,
    /// Whether to include a bounded diff excerpt (default true, capped at 8 KB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_diff: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceChangeComment {
    /// The `id` from `source_changes_list`, as written there.
    pub change_id: String,
    pub operation_id: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    pub project_id: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 200))]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 20))]
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationCreateUnit {
    pub operation_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationCreateProject {
    pub operation_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationRename {
    pub operation_id: String,
    pub id: String,
    pub name: String,
    pub expected_version: i64,
}

// The standings of a knowledge document. As with `SourceChangeState`, Studio answers an
// unknown one with an empty list.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum KnowledgeStanding {
    Accepted,
    Proposed,
    Historical,
    Reference,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalsList {
    /// Only documents of this standing; omit for all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<KnowledgeStanding>,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalsGet {
    /// Stable document ID (provide exactly one of `id` or `path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// OKF path under `goals/` (provide exactly one of `id` or `path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResearchList {
    /// Optional target project ID from `[HOST CONTEXT]`. Omit to list the current project's repositories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    pub project_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = require_query)]
pub struct ProjectsSearch {
    // The wording says nothing about an empty string: Particle-1 then sent one without `since`.
    /// Search words (up to 200 characters): the topic of the question. A thread or change hit needs one of them, and hits holding more rank first.
    #[serde(default)]
    pub query: String,
    /// Optional: of the threads and changes that match, only those changed at or after this date (`YYYY-MM-DD`, counted from when that day begins anywhere) or RFC 3339 time. Knowledge is matched by words only. For everything since a date, whatever its topic, use `recent_work`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Optional subset of `knowledge`, `thread`, and `change` (Built-in Git changes only; use `source_changes_list` with `projectId` for GitHub pull requests). Defaults to all three.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    /// Optional OKF knowledge document type filter (for example `["decision"]` or `["lesson"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Optional knowledge standing filter: `accepted`, `proposed`, `historical`, or `reference`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<String>,
    /// Optional project IDs to narrow the search. Omit to search every allowed project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_ids: Option<Vec<String>>,
    /// Maximum hits to return (1 to 25, default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum RecentKind {
    Thread,
    Change,
}

// Studio lists by date when `projects.search` has a date and no words. That is its own tool
// because words became required in `search`: Particle-1 then stopped sending a date at all, and
// guessed words such as "shipped release merge" that few titles hold. Letting `search` take an
// empty query brought back searches with neither.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecentWork {
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    query: &'static str,
    /// The first day to list, `YYYY-MM-DD` (counted from when that day begins anywhere), or an RFC 3339 time.
    pub since: String,
    /// `thread`, `change`, or both; omit for both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<RecentKind>>,
    /// Project IDs to narrow the list; omit for every project this conversation can search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_ids: Option<Vec<String>>,
    /// Maximum hits to return (1 to 25, default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectsRead {
    /// Project ID from a `search` hit's `project.id`.
    pub project_id: String,
    /// `knowledge` or `thread`.
    #[schemars(extend("enum" = ["knowledge", "thread"]))]
    pub kind: String,
    /// Document or thread UUID from `search`.
    pub id: String,
}

#[cfg(test)]
mod search_query_tests {
    use super::*;

    /// A list by date needs only the date, and reaches Studio as a search without words.
    #[test]
    fn recent_work_lists_by_date_without_words() {
        let schema = schemars::schema_for!(RecentWork);
        assert_eq!(schema.as_value()["required"], json!(["since"]));
        assert!(schema.as_value()["properties"].get("query").is_none());
        let sent = |input| {
            serde_json::from_value::<RecentWork>(input).map(|r| serde_json::to_value(r).unwrap())
        };
        assert_eq!(
            sent(json!({"since": "2026-12-18", "kinds": ["change"], "limit": 25})).unwrap(),
            json!({"query": "", "since": "2026-12-18", "kinds": ["change"], "limit": 25})
        );
        assert!(sent(json!({"kinds": ["change"]})).is_err());
        assert!(sent(json!({"since": "2026-12-18", "query": "slack"})).is_err());
    }

    #[test]
    fn both_searches_tell_the_model_the_query_is_required() {
        for (name, schema) in [
            ("search", schemars::schema_for!(ProjectsSearch)),
            ("research_search", schemars::schema_for!(ResearchSearch)),
        ] {
            let required = schema.as_value()["required"].as_array().unwrap();
            assert!(required.iter().any(|field| field == "query"), "{name}");
            let query = &schema.as_value()["properties"]["query"];
            assert_eq!(query["type"], "string", "{name}");
            assert!(query.get("default").is_none(), "{name}");
        }
        // Only what Studio needs: every filter stays optional.
        let search = schemars::schema_for!(ProjectsSearch);
        assert_eq!(search.as_value()["required"], json!(["query"]));
        let research = schemars::schema_for!(ResearchSearch);
        assert_eq!(
            research.as_value()["required"],
            json!(["sourceId", "query"])
        );
    }

    /// Studio, not a parse error, answers a call without a query, and an empty query is sent
    /// as the model wrote it.
    #[test]
    fn a_query_is_never_dropped_on_the_way_to_studio() {
        let sent = |input: serde_json::Value| {
            serde_json::to_value(serde_json::from_value::<ProjectsSearch>(input).unwrap()).unwrap()
        };
        assert_eq!(sent(json!({"kinds": ["thread"]}))["query"], "");
        assert_eq!(
            sent(json!({"query": "", "since": "2026-12-01"})),
            json!({"query": "", "since": "2026-12-01"})
        );
        let listing: ResearchSearch = serde_json::from_value(
            json!({"sourceId": "s", "query": "", "mode": "paths", "path": "apps"}),
        )
        .unwrap();
        assert_eq!(serde_json::to_value(listing).unwrap()["query"], "");
    }
}

#[cfg(test)]
mod list_filter_tests {
    use super::*;

    fn property(schema: schemars::Schema, name: &str) -> serde_json::Value {
        schema.as_value()["properties"][name].clone()
    }

    /// The words of a list in Studio's own source, so the two cannot drift apart.
    fn studio_words(source: &str, list: &str) -> std::collections::BTreeSet<String> {
        let (_, rest) = source
            .split_once(&format!("const {list}: [&str; "))
            .unwrap_or_else(|| panic!("Studio has no {list}: point this test at its new place"));
        let (words, _) = rest.split_once("];").unwrap();
        words
            .split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    fn offered_words(schema: &serde_json::Value) -> std::collections::BTreeSet<String> {
        schema["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|word| word.as_str().map(str::to_owned))
            .collect()
    }

    /// Chief once offered `open` and `awaiting_review`. Studio has neither, so a change that
    /// waited for approval was reported as no change at all.
    #[test]
    fn a_list_offers_exactly_the_filter_words_studio_has() {
        let states = property(schemars::schema_for!(SourceChangesList), "states");
        assert_eq!(
            offered_words(&states["items"]),
            studio_words(
                include_str!("../../studio/server/src/source/changes.rs"),
                "CHANGE_STATES"
            )
        );
        assert!(states["items"].get("description").is_none(), "{states}");
        assert_eq!(
            offered_words(&property(schemars::schema_for!(GoalsList), "standing")),
            studio_words(
                include_str!("../../studio/server/src/knowledge_files/retrieval.rs"),
                "STANDINGS"
            )
        );
        for unknown in ["open", "awaiting_review"] {
            assert!(
                serde_json::from_value::<SourceChangesList>(json!({"states": [unknown]})).is_err()
            );
        }
        assert!(serde_json::from_value::<GoalsList>(json!({"standing": "active"})).is_err());
    }

    /// Studio receives the same words as before, and an omitted filter still means all.
    #[test]
    fn a_filter_is_sent_as_written_and_may_be_left_out() {
        let sent = |input| {
            serde_json::to_value(serde_json::from_value::<SourceChangesList>(input).unwrap())
                .unwrap()
        };
        assert_eq!(
            sent(json!({"states": ["pending", "held"]})),
            json!({"states": ["pending", "held"]})
        );
        assert_eq!(sent(json!({"states": null})), json!({}));
        assert_eq!(sent(json!({})), json!({}));
    }
}

#[cfg(test)]
mod context_query_tests {
    use super::*;

    #[test]
    fn threads_with_null_cursor_deserializes_cleanly() {
        let sanitized =
            sanitize_context_input(json!({"kind": "threads", "cursor": null, "q": null})).unwrap();
        let parsed: ContextQuery = serde_json::from_value(sanitized).unwrap();
        assert!(matches!(
            parsed,
            ContextQuery::Threads {
                q: None,
                silent: None
            }
        ));
    }

    #[test]
    fn threads_silent_flag_deserializes_and_strips_null_on_siblings() {
        let silent =
            sanitize_context_input(json!({"kind": "threads", "q": "auth", "silent": true}))
                .unwrap();
        let parsed: ContextQuery = serde_json::from_value(silent).unwrap();
        assert!(matches!(
            parsed,
            ContextQuery::Threads {
                q: Some(ref q),
                silent: Some(true)
            } if q == "auth"
        ));

        let sibling_null =
            sanitize_context_input(json!({"kind": "thread", "id": "t1", "silent": null})).unwrap();
        let parsed_sibling: ContextQuery = serde_json::from_value(sibling_null).unwrap();
        assert!(matches!(
            parsed_sibling,
            ContextQuery::Thread { ref id } if id == "t1"
        ));
    }

    #[test]
    fn threads_with_non_null_cursor_returns_actionable_error() {
        let err = sanitize_context_input(json!({"kind": "threads", "cursor": 42}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("thread_events"), "{err}");
        assert!(err.contains("`q`"), "{err}");
    }

    #[test]
    fn thread_events_keeps_cursor_and_rejects_unknown_null_fields() {
        let sanitized =
            sanitize_context_input(json!({"kind": "thread_events", "id": "t1", "cursor": 7}))
                .unwrap();
        let parsed: ContextQuery = serde_json::from_value(sanitized).unwrap();
        assert!(matches!(
            parsed,
            ContextQuery::ThreadEvents { ref id, cursor: Some(7) } if id == "t1"
        ));

        // Unknown fields must NOT be stripped even when null (deny_unknown_fields preserved).
        let forged = sanitize_context_input(json!({"kind": "threads", "actorId": null})).unwrap();
        assert!(serde_json::from_value::<ContextQuery>(forged).is_err());
    }
}
