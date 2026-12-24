//! MCP Apps cards. A connection of a card host (`CARD_KINDS`) sees ten card tools beside the
//! five path tools, and the MCP Apps view that renders all ten of them. A pinned card host
//! also gets the routing paragraph. Each card tool translates its arguments to one path call and runs it
//! through the same route, schema, grant, links and untrusted marking as the path tools, then
//! shapes the successful result for its card. The cards reach nothing the path tools don't;
//! which tools a connection sees is presentation, not access.
//!
//! A card call acts in the connection's home project unless it names another with `project`
//! (`PROJECT_ARGUMENT`), which is resolved as a `projects/<project>/` path prefix is: the
//! project must be one the connection covers and its member can read now.
//!
//! The card contract: a successful result's `structuredContent` has the fields its kind's
//! schema requires, and its widget-only `_meta["supabuild/card"]` names the kind and the tool's
//! title. A refusal is `isError` with `{error}`, as for the path tools.
use super::{links, tools, tools::Verb};
use crate::{
    AppState, agent_access,
    agent_access::Grant,
    knowledge_files::{self, acceptance::Decide},
};
use axum::{
    Router,
    http::{HeaderValue, header},
    middleware,
    response::Response,
};
use rmcp::model::{JsonObject, MetaObject, Resource, ResourceContents, Tool, ToolAnnotations};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::LazyLock, time::Duration};
use tower_http::services::ServeDir;
use uuid::Uuid;

/// The view's version, from `web/chatgpt-view-version`, which the view's build reads too. The
/// resource URI and the asset path both carry it: bump it for any breaking change to the
/// shell, the CSP or domain, the `_meta` the view reads, or the bridge protocol. Card result
/// shapes are additive within a version.
pub const VIEW_VERSION: &str = include_str!("../../../web/chatgpt-view-version").trim_ascii();
pub static VIEW_URI: LazyLock<String> =
    LazyLock::new(|| format!("ui://supabuild/view-{VIEW_VERSION}.html"));
/// Where Studio serves the view's `view.js` and `view.css`, built into `chatgpt/<version>`
/// under the web app's directory.
pub static ASSET_PATH: LazyLock<String> = LazyLock::new(|| format!("/chatgpt/{VIEW_VERSION}"));
pub const VIEW_MIME: &str = "text/html;profile=mcp-app";
/// The widget-only result `_meta` key naming a card's kind and title.
pub const CARD_META: &str = "supabuild/card";
/// The widget-only result `_meta` key of a thread card's media (`media_reads::with_images`):
/// each item as `{id, kind, caption, side, pair, by, source, changes, src?, preview?, video?}`,
/// `src` a JPEG `data:` URL of its preview or poster, sized for the model's budget, `preview`
/// that preview's member-scoped link, which the card draws instead once it loads, and `video`
/// a video's member-scoped link, which the card plays. Both links load from Studio's origin
/// (`view_meta`'s resource domains). Never model-visible.
pub const MEDIA_META: &str = "supabuild/media";
/// Host kinds that get the card tools and the view, by name, provider or redirect pin. Listing
/// them grants no authority: each card tool is one path call under the connection's own grant.
pub const CARD_KINDS: [&str; 5] = ["openai", "claude", "codex", "cursor", "grok"];
pub const DECIDE: &str = "decide_proposal";
/// Prefixes a card action's operation id in its receipt key, apart from Studio's own ids.
pub const CARD_KEY_PREFIX: &str = "mcp-app:";
/// The audit label of a card decision: an `agent.operation` audit row with this operation,
/// outside the `external_agents` catalogue.
pub const DECIDE_AUDIT: &str = "mcp_apps.decide";
/// The audit label of a decision the person asked their agent for in chat.
pub const DECIDE_ON_REQUEST_AUDIT: &str = "mcp.decide";

/// The argument every card tool and card action takes to act in a covered project other than
/// the connection's home project. A card called with it carries the project in its result and
/// in its widget `_meta`, and the view sends it back on every follow-up call.
pub const PROJECT_ARGUMENT: &str = "project";

fn project_input() -> Value {
    json!({"type":"string","minLength":1,"maxLength":200,"description":"The project to act in, by slug or id: a card's own project.slug, or one from read projects. Omit it for the home project."})
}

fn project_output() -> Value {
    json!({"type":"object","description":"Only when the call named a project: the project this result is from (id, slug, name, home, path). Pass its slug as project on follow-up card calls; put its path before the path of a path tool call."})
}

/// A schema with the optional `project` argument or result field added.
fn with_project(mut schema: Value, property: Value) -> Value {
    if let Some(properties) = schema["properties"].as_object_mut() {
        properties.insert(PROJECT_ARGUMENT.to_owned(), property);
    }
    schema
}

/// A card call's arguments without `project`, and the project they name. The rest then fits
/// the tool's own input, as the same call in the home project does.
pub fn project_argument(tool: &str, arguments: &Value) -> Result<(Option<String>, Value), Value> {
    let mut rest = arguments.clone();
    let Some(named) = rest
        .as_object_mut()
        .and_then(|rest| rest.remove(PROJECT_ARGUMENT))
    else {
        return Ok((None, rest));
    };
    match named.as_str() {
        Some(reference) if !reference.is_empty() && reference.len() <= 200 => {
            Ok((Some(reference.to_owned()), rest))
        }
        _ => Err(invalid(tool, "project must be a project's slug or id")),
    }
}

/// The refusal for a `project` the connection does not cover, or could not check.
pub fn project_refused(reference: &str, error: crate::error::AppError) -> Value {
    let unknown = matches!(error, crate::error::AppError::NotFound);
    let (status, message) = tools::failure(error);
    let (message, recovery) = if unknown {
        (
            format!("This connection covers no project {reference}."),
            concat!(
                "Call read with path projects for the projects this connection covers, and use one's slug. The person adds a project to this connection in ",
                studio_core::product_name!(),
                ", at Settings > Agents."
            ),
        )
    } else {
        (message, "Nothing changed. Call again shortly.")
    };
    tools::result(
        tools::error(tools::code(status), status, &message, recovery),
        true,
    )
}

/// A card result of a call that named its project: the project in the structured content,
/// for the model and for hosts that drop `_meta`, and in the card's widget `_meta`.
pub fn in_project(result: Value, project: &Value) -> Value {
    let mut result = tools::in_project(result, project);
    if result["_meta"][CARD_META].is_object() {
        result["_meta"][CARD_META][PROJECT_ARGUMENT] = project.clone();
    }
    result
}

/// A card action's refusal as its card shows it (`refusal`).
pub fn action_refusal(result: Value) -> Value {
    refusal(result)
}

/// How long `capture` holds the call for Chief: quick clarifications and fast
/// answers return in the same call, and anything longer returns `working` for the model to follow.
pub const CAPTURE_WAIT: Duration = Duration::from_secs(10);

/// Shown before the rest of the instructions. ChatGPT shows the model only their first 219
/// characters before it discovers the tools (`tests::PREVIEW_CHARS`), so the first sentence
/// routes every card tool; the last says why a short reply is enough.
const ROUTING: &str = concat!(
    studio_core::product_name!(),
    " cards: show_thread (thread), open_decisions/find_decisions/show_decision (decisions), get_guidance, capture, show_message, show_source, show_question, show_incident. Capture needs edit permission. Each card shows its details, so a short reply with the next step is enough. The five path tools cover everything else."
);

/// The server instructions a pinned card host receives (`managed` as in
/// `server::instructions`); other hosts get the plain ones.
pub fn instructions(managed: bool) -> String {
    format!("{ROUTING}\n\n{}", super::server::instructions(managed))
}

/// Which host this grant's connection is.
pub async fn classify(
    state: &AppState,
    grant: &Grant,
) -> crate::error::AppResult<Option<agent_access::Host>> {
    agent_access::host(state, &grant.client_id).await
}

/// [`classify`] for listings and the handshake: a failed lookup serves the plain surface.
pub async fn enabled(state: &AppState, grant: &Grant) -> Option<agent_access::Host> {
    match classify(state, grant).await {
        Ok(host) => host,
        Err(error) => {
            tracing::warn!(%error, client_id = %grant.client_id, "System MCP could not classify the OAuth client; serving the plain surface");
            None
        }
    }
}

/// Whether this host gets the card tools and the view.
pub fn cards(host: &agent_access::Host) -> bool {
    CARD_KINDS.contains(&host.kind)
}

/// Whether this host is ChatGPT, for what only ChatGPT reads.
pub fn chatgpt(host: &agent_access::Host) -> bool {
    host.pinned && host.kind == "openai"
}

/// Whether this card host is pinned, so its cards render and its model gets the routing
/// instructions. An unpinned card host may be any local process, which keeps the plain ones.
pub fn routed(host: &agent_access::Host) -> bool {
    host.pinned && cards(host)
}

/// Whether this host's cards may carry a person's own action: every pinned card host. The
/// guard is that the host is pinned and that the host keeps app-only tools (`decide_proposal`
/// and the change actions) from its model, showing them only to the person on the card.
/// Studio can't see who clicked: an agent on a host that ignored visibility could call them
/// with the member's authority. `decide_proposal` matches what the person can already ask
/// their agent for (`update knowledge/<documentId>/decision`), and submitting or approving a
/// change matches `update changes/<changeId>/submission` and `/approval`. The card's change
/// actions are the person's own click (and `ask_for_changes` a message Studio records as the
/// person's own), so each also needs the card's one-time approval (`approvals`), which only
/// the card sees.
pub fn decides(host: &agent_access::Host) -> bool {
    routed(host)
}

/// What a card call or the view's read returns when classifying the connection failed: the
/// card exists, so a retry can succeed.
pub const UNCLASSIFIED: &str = concat!(
    studio_core::product_name!(),
    " couldn't check this connection just now. Try again shortly."
);

pub fn unclassified() -> Value {
    tools::result(
        tools::error(
            "unavailable",
            503,
            UNCLASSIFIED,
            "Nothing changed. Retry this call shortly.",
        ),
        true,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Card {
    OpenDecisions,
    FindDecisions,
    ShowDecision,
    Capture,
    ShowThread,
    GetGuidance,
    ShowMessage,
    ShowSource,
    ShowQuestion,
    ShowIncident,
}

/// `decide_proposal`: the person's own Accept or Reject on a proposal's card. App-only, so
/// the host keeps it from the model; it is no `Card`, and no `openai/*` key names it,
/// because ChatGPT's entrypoints ignore visibility.
pub fn decide_definition() -> Tool {
    let string = || json!({"type":"string"});
    let output = json!({
        "type": "object",
        "anyOf": [
            {
                "type": "object",
                "properties": {
                    "documentId": string(), "action": string(), "reviewedRevision": string(),
                    "revision": {"type":["string","null"]}, "replayed": {"type":"boolean"},
                    "studioUrl": string(), "project": project_output(),
                },
                "required": ["documentId", "action", "reviewedRevision", "revision", "replayed", "studioUrl"],
            },
            refusal_schema(),
        ],
    });
    let meta = json!({"ui": {"resourceUri": *VIEW_URI, "visibility": ["app"]}});
    Tool::new(
        DECIDE,
        "Accept or reject one proposed document at an exact revision, as the person's own decision.",
        object(decide_input_schema()),
    )
    .with_title("Decide")
    .with_raw_output_schema(object(output).into())
    .with_annotations(
        ToolAnnotations::with_title("Decide")
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    )
    .with_meta(MetaObject(object(meta)))
}

/// `decide_proposal`'s input: the card's click carries no rationale.
fn decide_input_schema() -> Value {
    let uuid =
        |description: &str| json!({"type":"string","format":"uuid","description":description});
    with_project(
        json!({
            "type": "object",
            "properties": {
                "document_id": uuid("The proposed document's id"),
                "revision": uuid("The knowledge revision the person reviewed"),
                "action": {"type":"string","enum":["accept","reject"]},
                "operation_id": uuid("A new id for each click; the same id records one decision"),
            },
            "required": ["document_id", "revision", "action", "operation_id"],
            "additionalProperties": false,
        }),
        project_input(),
    )
}

/// The refusal every MCP Apps tool may return instead of its result.
fn refusal_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"error": {"type":"object","required":["code","message"]}},
        "required": ["error"],
    })
}

/// A tool's compiled input schema, formats included; `None` when it failed to compile.
pub(super) fn compile(tool: &str, schema: &Value) -> Option<jsonschema::Validator> {
    let validator = jsonschema::options()
        .should_validate_formats(true)
        .build(schema);
    if let Err(error) = &validator {
        tracing::error!(%error, tool, "MCP Apps input schema did not compile");
    }
    validator.ok()
}

/// A tool's typed arguments, once they fit its compiled input schema.
pub(super) fn checked<T: DeserializeOwned>(
    tool: &str,
    validator: Option<&jsonschema::Validator>,
    arguments: &Value,
) -> Result<T, Value> {
    let Some(validator) = validator else {
        return Err(tools::result(
            tools::error(
                "internal",
                500,
                concat!(
                    studio_core::product_name!(),
                    " could not complete this request."
                ),
                "Nothing changed. Retry shortly.",
            ),
            true,
        ));
    };
    let issues: Vec<String> = validator
        .iter_errors(arguments)
        .map(|error| error.to_string())
        .collect();
    if !issues.is_empty() {
        return Err(invalid(tool, &issues.join("; ")));
    }
    serde_json::from_value(arguments.clone()).map_err(|error| invalid(tool, &error.to_string()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideInput {
    document_id: Uuid,
    revision: Uuid,
    action: String,
    operation_id: Uuid,
}

/// `decide_proposal`'s arguments as the decision and its operation id, or the refusal for
/// arguments that don't fit.
pub fn decide_request(arguments: &Value) -> Result<(Uuid, Decide), Value> {
    static INPUT: LazyLock<Option<jsonschema::Validator>> =
        LazyLock::new(|| compile(DECIDE, &decide_input_schema()));
    let input: DecideInput = checked(DECIDE, INPUT.as_ref(), arguments).map_err(refusal)?;
    Ok((
        input.operation_id,
        Decide {
            file_id: input.document_id,
            revision: input.revision,
            action: input.action,
            rationale: String::new(),
        },
    ))
}

/// A `decide_proposal` refusal is an outcome the card shows, not a failed call, so only a
/// server fault stays `isError`: ChatGPT hands the view an `isError` result as a bare JSON-RPC
/// error, without Studio's refusal in it. The tool is app-only, so no model reads either.
fn refusal(mut result: Value) -> Value {
    let status = result["structuredContent"]["error"]["status"].as_u64();
    result["isError"] = json!(status.is_none_or(|status| status >= 500));
    result
}

/// A decision's receipt, or its refusal with the codes, statuses and masking the path tools
/// use. Its `recovery` is the card's wording for the person; the card links Studio itself. The
/// view re-reads the card with `show_decision`, so the receipt carries no card `_meta`.
pub fn decided(outcome: crate::error::AppResult<Value>, studio_url: &str) -> Value {
    let error = match outcome {
        Ok(receipt) => {
            return tools::result(
                json!({
                    "documentId": receipt["fileId"],
                    "action": receipt["action"],
                    "reviewedRevision": receipt["reviewedRevision"],
                    "revision": receipt["revision"],
                    "replayed": receipt["replayed"],
                    "studioUrl": studio_url,
                }),
                false,
            );
        }
        Err(error) => error,
    };
    // A conflict that names the document's current state ("Edwin Chow already accepted…")
    // tells the person more than the general wording.
    let named = match &error {
        crate::error::AppError::ConflictWithRecovery { message, .. } => Some(message.clone()),
        _ => None,
    };
    let (status, message) = tools::failure(error);
    let code = tools::code(status);
    let recovery = match code {
        "conflict" if named.is_some() => named.as_deref().unwrap_or_default(),
        "forbidden" => "You need approve permission to decide.",
        "not_found" | "conflict" => "Already decided or changed.",
        "unavailable" | "internal" => "Nothing was decided. Try again.",
        _ => concat!(
            studio_core::product_name!(),
            " couldn't record that. Decide in ",
            studio_core::product_name!(),
            "."
        ),
    };
    refusal(tools::result(
        tools::error(code, status, &message, recovery),
        true,
    ))
}

/// A delivery thread's change, reviewed from its card by the person themselves: submitting
/// the change for approval, approving it, or asking the thread for changes. Each is app-only,
/// on every host that decides on cards, and runs on the member's own policy, as Studio does,
/// audited as an agent operation. Like `decide_proposal`, none is a `Card` and no `openai/*`
/// key names it. Each also spends the card's one-time approval (`approvals`), which only
/// the card sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeAction {
    Submit,
    Approve,
    AskForChanges,
}

/// A change action's checked arguments.
pub enum ChangeRequest {
    /// Submit or approve one change at its exact head; approving a pull request also names
    /// the exact base it was reviewed against. `approval` is the card's, for this action.
    Review {
        change_id: String,
        head_sha: String,
        base_sha: Option<String>,
        operation: Uuid,
        approval: String,
    },
    /// The person's message to the thread, as Studio's composer sends it.
    Ask {
        thread: Uuid,
        message: String,
        operation: Uuid,
        approval: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewInput {
    change_id: String,
    head_sha: String,
    base_sha: Option<String>,
    operation_id: Uuid,
    approval: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskInput {
    thread_id: Uuid,
    message: String,
    operation_id: Uuid,
    approval: String,
}

impl ChangeAction {
    pub const ALL: [ChangeAction; 3] = [
        ChangeAction::Submit,
        ChangeAction::Approve,
        ChangeAction::AskForChanges,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ChangeAction::Submit => "submit_change",
            ChangeAction::Approve => "approve_change",
            ChangeAction::AskForChanges => "ask_for_changes",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    /// The action's audit label: an `agent.operation` row with this operation, outside the
    /// `external_agents` catalogue.
    pub fn audit(self) -> &'static str {
        match self {
            ChangeAction::Submit => "mcp_apps.submit_change",
            ChangeAction::Approve => "mcp_apps.approve_change",
            ChangeAction::AskForChanges => "mcp_apps.ask_for_changes",
        }
    }

    fn title(self) -> &'static str {
        match self {
            ChangeAction::Submit => "Submit change",
            ChangeAction::Approve => "Approve change",
            ChangeAction::AskForChanges => "Ask for changes",
        }
    }

    fn description(self) -> &'static str {
        match self {
            ChangeAction::Submit => {
                "Submit a thread's change for approval at its exact commit, as the person's own review."
            }
            ChangeAction::Approve => {
                "Approve a submitted change at its exact commit for merging, as the person's own approval."
            }
            ChangeAction::AskForChanges => {
                concat!(
                    "Send the person's own message to a thread's delivery sandbox, as ",
                    studio_core::product_name!(),
                    "'s composer does."
                )
            }
        }
    }

    fn input_schema(self) -> Value {
        let uuid =
            |description: &str| json!({"type":"string","format":"uuid","description":description});
        let operation = uuid("A new id for each click; the same id records one action");
        let sha = |description: &str| json!({"type":"string","pattern":"^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$","description":description});
        let head = sha("The exact commit the person reviewed");
        // An empty one is from a card given none: spending refuses it as a conflict, so the
        // card re-reads and gets one.
        let approval = json!({"type":"string","maxLength":64,"description":"The card's one-time approval for this action, from its show_thread result"});
        let (properties, required) = match self {
            ChangeAction::Submit => (
                json!({
                    "change_id": {"type":"string","pattern":"^thread:[0-9a-fA-F-]{36}(:[0-9a-fA-F-]{36})?$","description":"The thread's live change, thread:<threadId>"},
                    "head_sha": head, "operation_id": operation, "approval": approval,
                }),
                &["change_id", "head_sha", "operation_id", "approval"][..],
            ),
            ChangeAction::Approve => (
                json!({
                    "change_id": {"type":"string","maxLength":200,"pattern":"^(submission:[0-9a-fA-F-]{36}|github:[1-9][0-9]*:[1-9][0-9]*)$","description":"The change to approve: submission:<submissionId>, or github:<repositoryId>:<number> for a pull request"},
                    "head_sha": head, "operation_id": operation, "approval": approval,
                    "base_sha": sha("A pull request's exact base, its sourceChange.baseSha; required for github: changes"),
                }),
                &["change_id", "head_sha", "operation_id", "approval"][..],
            ),
            ChangeAction::AskForChanges => (
                json!({
                    "thread_id": uuid("The thread's id"),
                    "message": {"type":"string","minLength":1,"maxLength":4000,"description":"The person's message, in their words"},
                    "operation_id": operation, "approval": approval,
                }),
                &["thread_id", "message", "operation_id", "approval"][..],
            ),
        };
        with_project(
            json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
            project_input(),
        )
    }

    fn receipt_schema(self) -> Value {
        let string = || json!({"type":"string"});
        match self {
            ChangeAction::Submit | ChangeAction::Approve => json!({
                "type": "object",
                "properties": {
                    "changeId": string(), "state": string(), "headSha": string(),
                    "mergeSha": {"type":["string","null"]}, "pullRequest": string(),
                    "studioUrl": string(),
                },
                "required": ["changeId", "state", "headSha", "mergeSha", "studioUrl"],
            }),
            ChangeAction::AskForChanges => json!({
                "type": "object",
                "properties": {"threadId": string(), "sent": {"type":"boolean"}, "studioUrl": string()},
                "required": ["threadId", "sent", "studioUrl"],
            }),
        }
    }

    pub fn definition(self) -> Tool {
        let receipt = with_project(self.receipt_schema(), project_output());
        let output = json!({"type":"object","anyOf":[receipt, refusal_schema()]});
        let meta = json!({"ui": {"resourceUri": *VIEW_URI, "visibility": ["app"]}});
        Tool::new(self.name(), self.description(), object(self.input_schema()))
            .with_title(self.title())
            .with_raw_output_schema(object(output).into())
            .with_annotations(
                ToolAnnotations::with_title(self.title())
                    .read_only(false)
                    .destructive(false)
                    .idempotent(true)
                    .open_world(false),
            )
            .with_meta(MetaObject(object(meta)))
    }

    /// The action's compiled input schema, keyed by action.
    fn validator(self) -> Option<&'static jsonschema::Validator> {
        type Compiled = Vec<(ChangeAction, Option<jsonschema::Validator>)>;
        static INPUTS: LazyLock<Compiled> = LazyLock::new(|| {
            ChangeAction::ALL
                .into_iter()
                .map(|action| (action, compile(action.name(), &action.input_schema())))
                .collect()
        });
        INPUTS
            .iter()
            .find(|(action, _)| *action == self)
            .and_then(|(_, validator)| validator.as_ref())
    }

    /// The action's checked arguments, or the refusal for arguments that don't fit.
    pub fn request(self, arguments: &Value) -> Result<ChangeRequest, Value> {
        let validator = self.validator();
        Ok(match self {
            ChangeAction::Submit | ChangeAction::Approve => {
                let input: ReviewInput =
                    checked(self.name(), validator, arguments).map_err(refusal)?;
                ChangeRequest::Review {
                    change_id: input.change_id,
                    head_sha: input.head_sha,
                    base_sha: input.base_sha,
                    operation: input.operation_id,
                    approval: input.approval,
                }
            }
            ChangeAction::AskForChanges => {
                let input: AskInput =
                    checked(self.name(), validator, arguments).map_err(refusal)?;
                ChangeRequest::Ask {
                    thread: input.thread_id,
                    message: input.message,
                    operation: input.operation_id,
                    approval: input.approval,
                }
            }
        })
    }

    /// The action's receipt, or its refusal with the path tools' codes, statuses and masking.
    /// Its `recovery` is the card's wording for the person; approving a `pull_request` also
    /// takes write access to the repository on GitHub, and an admin of this instance can do it.
    pub fn outcome(self, pull_request: bool, outcome: crate::error::AppResult<Value>) -> Value {
        let error = match outcome {
            Ok(receipt) => return tools::result(receipt, false),
            Err(error) => error,
        };
        let expired = matches!(&error, crate::error::AppError::Conflict(message) if message == approvals::EXPIRED);
        let message_permission = match &error {
            crate::error::AppError::ThreadMessagePermission {
                permission,
                message_committed,
            } => Some((*permission, *message_committed)),
            _ => None,
        };
        let (status, message) = tools::failure(error);
        let code = tools::code(status);
        let recovery = match (self, code) {
            _ if expired => "This card was open too long. Try again.",
            (ChangeAction::Submit, "forbidden") => {
                "You need write access to Git on this project to submit it."
            }
            (ChangeAction::Approve, "forbidden") if pull_request => {
                "Approving a pull request needs merge access to Git on this project and write access to the repository on GitHub. An admin of this instance can also approve it."
            }
            (ChangeAction::Approve, "forbidden") => {
                "You need merge access to Git on this project to approve it."
            }
            (ChangeAction::AskForChanges, "forbidden") => match message_permission {
                Some((Some("execute"), true)) => {
                    "Your message was posted on the thread as your comment. It was not sent to the running work because that needs execute access. Do not send it again."
                }
                Some((_, true)) => {
                    "Your message was posted on the thread as your comment. Access was refused after it was posted. Do not send it again."
                }
                Some((Some("comment"), false)) => "You need comment access on this thread.",
                Some((Some("execute"), false)) => "You need execute access on this thread.",
                _ => "You do not have access to send this message.",
            },
            (ChangeAction::AskForChanges, "conflict") => {
                "That message conflicts with an earlier one. Try again."
            }
            (_, "conflict") => "This change moved since you looked. Review it again.",
            (_, "not_found") => "This change is gone or already handled.",
            (_, "unavailable" | "internal") => {
                concat!(
                    studio_core::product_name!(),
                    " couldn't confirm this. Check the change before trying again."
                )
            }
            _ => concat!(
                studio_core::product_name!(),
                " couldn't do that. Review it in ",
                studio_core::product_name!(),
                "."
            ),
        };
        refusal(tools::result(
            tools::error(code, status, &message, recovery),
            true,
        ))
    }
}

/// What a successful card result is, for the view: one per card, and two for `show_thread`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Decisions,
    Decision,
    Capture,
    Thread,
    Threads,
    Guidance,
    Message,
    Source,
    Question,
    Incident,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Decisions => "decisions",
            Kind::Decision => "decision",
            Kind::Capture => "capture",
            Kind::Thread => "thread",
            Kind::Threads => "threads",
            Kind::Guidance => "guidance",
            Kind::Message => "message",
            Kind::Source => "source",
            Kind::Question => "question",
            Kind::Incident => "incident",
        }
    }

    /// The fields `find_decisions`'s result always has: a decision list's rows with the words
    /// searched.
    #[cfg(test)]
    fn found() -> Value {
        let mut schema = Kind::Decisions.schema();
        if let Some(properties) = schema["properties"].as_object_mut() {
            properties.remove("total");
            properties.insert(
                "query".into(),
                json!({"type":"string","description":"The words searched"}),
            );
        }
        schema["required"] = json!([
            "revision",
            "query",
            "decisions",
            "studioUrl",
            "untrusted",
            "canDecide"
        ]);
        schema
    }

    /// The fields a successful result of this kind always has. Values are nullable only where
    /// Studio can return null.
    #[cfg(test)]
    fn schema(self) -> Value {
        let string = || json!({"type":"string"});
        let nullable = |kind: &str| json!({"type":[kind,"null"]});
        let array = || json!({"type":"array"});
        let strings = || json!({"type":"array","items":{"type":"string"}});
        let page = || json!({"type":"string","description":concat!("The project's Knowledge page in ", studio_core::product_name!())});
        let standing =
            || json!({"type":"string","description":"accepted, proposed, historical or reference"});
        let object = |properties: Value, required: &[&str]| json!({"type":"object","properties":properties,"required":required});
        let summary = |extra: &[&str]| {
            let mut properties = json!({
                "id": string(), "path": string(), "type": nullable("string"),
                "title": nullable("string"), "standing": standing(), "snippet": string(),
                "rationale": nullable("string"),
                "proposedBy": {"type":["object","null"],"description":"Only on proposals from open_decisions: who published the current content"},
                "studioUrl": string(),
                "waitingOnYou": {"type":"boolean"},
                "project": {"type":"object","description":"For open_decisions, the row’s owning project (id, slug, name, home, path), even when the list covers all connected projects. Pass its slug when opening the decision."},
            });
            if extra.contains(&"score") {
                properties["score"] = json!({"type":"number"});
            }
            let mut required = vec![
                "id",
                "path",
                "type",
                "title",
                "standing",
                "snippet",
                "studioUrl",
            ];
            required.extend(extra);
            object(properties, &required)
        };
        match self {
            Kind::Decisions => object(
                json!({
                    "revision": nullable("string"),
                    "total": {"type":"integer","description":"Only from open_decisions: decisions before the card's limit"},
                    "waitingComplete": {"type":"boolean"},
                    "waitingTotal": {"type":"integer"},
                    "nextRead": {"type":["object","null"]},
                    "decisions": {"type":"array","items":summary(&[]),"description":"Sorted for display"},
                    "studioUrl": page(),
                    "untrusted": strings(),
                    "canDecide": {"type":"boolean","description":"Whether this connection can offer the person decision buttons on cards; false alone does not establish missing approval permission"},
                    "decisionGuidance": string(),
                }),
                &[
                    "revision",
                    "decisions",
                    "studioUrl",
                    "untrusted",
                    "canDecide",
                ],
            ),
            Kind::Decision => object(
                json!({
                    "revision": string(),
                    "document": object(
                        json!({
                            "id": string(), "path": string(), "type": nullable("string"),
                            "title": nullable("string"), "standing": standing(),
                            "content": string(), "rationale": nullable("string"),
                            "studioUrl": string(),
                        }),
                        &["id", "path", "title", "standing", "content", "rationale", "studioUrl"],
                    ),
                    "links": object(
                        json!({"outgoing": array(), "backlinks": array(), "unresolved": array()}),
                        &["outgoing", "backlinks"],
                    ),
                    "untrusted": strings(),
                    "canDecide": {"type":"boolean","description":"Whether this connection can offer the person decision buttons on this card; false alone does not establish missing approval permission"},
                    "decisionGuidance": string(),
                    "receipts": {"type":"array","description":"The people's decisions on this document, newest first"},
                    "proposedBy": {"type":["object","null"],"description":"Who published a proposal's current content"},
                }),
                &["revision", "document", "links", "untrusted"],
            ),
            Kind::Capture => object(
                json!({
                    "invocationId": string(),
                    "createdAt": string(),
                    "status": {"type":"string","description":"completed, failed, cancelled, input_required or working"},
                    "result": {},
                    "published": {"type":"array","description":"Documents the completed, failed or cancelled turn published, one per document at its latest revision: documentId, revision, studioUrl"},
                    "error": {},
                    "inputRequests": {"type":"object","description":"Open questions, keyed by requestId"},
                    "progress": {},
                    "pollAfterMs": {"type":"integer"},
                    "follow": {"type":"object","description":"For an ask still working: the read that follows it, which waits for the answer"},
                    "studioUrl": {"type":"string","description":"The document Chief saved, else the project's Knowledge page"},
                    "untrusted": strings(),
                }),
                &["invocationId", "createdAt", "status", "studioUrl"],
            ),
            Kind::Thread => object(
                json!({
                    "threadId": string(),
                    "title": nullable("string"),
                    "attention": nullable("object"),
                    "state": nullable("string"),
                    "questions": array(),
                    "deliveries": array(),
                    "recovery": {},
                    "sourceChanges": {"type":"array","items":{"type":"object"},"description":"Source changes across the Thread’s repositories."},
                    "verdictFocus": {"type":"object","description":"The selected change, obligation or contract on this thread."},
                    "sourceChange": {"type":["object","null"],"description":"The thread's source change: its Our Git branch or submission when the person can read Git here, or the GitHub pull request its delivery opened when they can also read its repository on GitHub, or are an admin of this instance. Its state, exact revision, changed files and what the person may do"},
                    "studioUrl": string(),
                    "untrusted": strings(),
                }),
                &[
                    "threadId",
                    "title",
                    "attention",
                    "questions",
                    "deliveries",
                    "studioUrl",
                ],
            ),
            Kind::Threads => object(
                json!({
                    "total": {"type":"integer","description":"Threads read before the card's limit"},
                    "threads": {"type":"array","items":{"type":"object"}},
                    "studioUrl": page(),
                    "untrusted": strings(),
                }),
                &["total", "threads", "studioUrl", "untrusted"],
            ),
            Kind::Guidance => object(
                json!({
                    "applicableDecisions": array(),
                    "method": array(),
                    "openProposals": array(),
                    "openQuestions": array(),
                    "selection": {"type":"object"},
                    "studioUrl": page(),
                    "untrusted": strings(),
                }),
                &[
                    "applicableDecisions",
                    "method",
                    "openProposals",
                    "openQuestions",
                    "selection",
                    "studioUrl",
                ],
            ),
            Kind::Message => object(
                json!({
                    "messageId": string(),
                    "from": {"type":"object","description":"The sender {memberId, name}"},
                    "to": {"type":"array","description":"Each recipient {memberId, name, state, respondedAt}"},
                    "body": string(),
                    "replyTo": nullable("string"),
                    "sentAt": string(),
                    "yourState": {"type":"string","description":"pending, replied or acknowledged; present when the person is a recipient"},
                    "replies": array(),
                    "untrusted": strings(),
                }),
                &["messageId", "from", "to", "body", "sentAt", "replies"],
            ),
            Kind::Source => object(
                json!({
                    "provider": {"type":"string","description":"github or our_git"},
                    "connected": {"type":"boolean","description":"Whether the project has connected source access"},
                    "ready": {"type":"boolean","description":"Whether delivery can run against the selected repositories"},
                    "statusLabel": string(),
                    "summary": string(),
                    "repositories": {
                        "type": "array",
                        "items": object(
                            json!({
                                "fullName": string(),
                                "baseBranch": nullable("string"),
                                "private": {"type":"boolean"},
                            }),
                            &["fullName"],
                        ),
                    },
                    "actionLabel": nullable("string"),
                    "connect": object(
                        json!({
                            "service": {"type":"string","enum":services()},
                            "connected": {"type":"boolean","description":"Whether that one is connected; the card offers Connect while it is not"},
                        }),
                        &["service", "connected"],
                    ),
                    "studioUrl": string(),
                    "untrusted": strings(),
                }),
                &["provider", "connected", "repositories", "studioUrl"],
            ),
            Kind::Question => object(
                json!({
                    "threadId": string(),
                    "threadTitle": nullable("string"),
                    "threadState": nullable("string"),
                    "questionId": string(),
                    "question": string(),
                    "answer": nullable("string"),
                    "options": {
                        "type": "array",
                        "items": object(
                            json!({
                                "id": string(),
                                "label": string(),
                            }),
                            &["id", "label"],
                        ),
                    },
                    "openCount": {"type": "integer"},
                    "studioUrl": string(),
                    "untrusted": strings(),
                }),
                &[
                    "threadId",
                    "questionId",
                    "question",
                    "options",
                    "openCount",
                    "studioUrl",
                ],
            ),
            Kind::Incident => object(
                json!({
                    "incidentId": string(),
                    "title": string(),
                    "severity": nullable("string"),
                    "status": string(),
                    "summary": string(),
                    "impact": nullable("string"),
                    "service": nullable("string"),
                    "environment": nullable("string"),
                    "openedAt": nullable("string"),
                    "threadId": nullable("string"),
                    "threadUrl": nullable("string"),
                    "workState": nullable("string"),
                    "studioUrl": string(),
                    "untrusted": strings(),
                }),
                &["incidentId", "title", "status", "summary", "studioUrl"],
            ),
        }
    }
}

/// A card call's one path call, and how its result becomes the card.
pub struct Translated {
    pub verb: Verb,
    pub arguments: Value,
    shape: Shape,
}

enum Shape {
    Open,
    Find { query: String },
    Decision,
    Capture,
    Thread(ThreadInput),
    Threads,
    Guidance,
    Message,
    Source { service: Option<String> },
    Question { question_id: Option<String> },
    Incident,
}

impl Shape {
    /// The card this result draws.
    fn kind(&self) -> Option<Kind> {
        match self {
            Shape::Open | Shape::Find { .. } => Some(Kind::Decisions),
            Shape::Decision => Some(Kind::Decision),
            Shape::Capture => Some(Kind::Capture),
            Shape::Thread(_) => Some(Kind::Thread),
            Shape::Threads => Some(Kind::Threads),
            Shape::Guidance => Some(Kind::Guidance),
            Shape::Message => Some(Kind::Message),
            Shape::Source { .. } => Some(Kind::Source),
            Shape::Question { .. } => Some(Kind::Question),
            Shape::Incident => Some(Kind::Incident),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoInput {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindInput {
    query: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionInput {
    document_id: Uuid,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Record {
    Decision,
    Intent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureInput {
    kind: Record,
    title: String,
    statement: String,
    rationale: Option<String>,
    context: Option<String>,
    key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadInput {
    thread_id: Option<Uuid>,
    change_id: Option<String>,
    obligation_id: Option<String>,
    #[serde(default)]
    contract: bool,
}

impl ThreadInput {
    fn focused(&self) -> bool {
        self.change_id.is_some() || self.obligation_id.is_some() || self.contract
    }

    /// Select only from this read. A focus never authorizes another change
    /// or promotes one repository to the thread's sole approvable change.
    fn focus(self, mut content: Value) -> Result<Value, Value> {
        if !self.focused() {
            return Ok(content);
        }
        let change = match self.change_id {
            Some(id) => content["sourceChanges"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(content.get("sourceChange"))
                .find(|change| change["id"] == id),
            None => content.get("sourceChange"),
        };
        let Some(change) = change.filter(|change| change["verdict"].is_object()) else {
            return Err(invalid(
                "show_thread",
                "Select a change with Verdict from this thread. For several repositories, include its change_id.",
            ));
        };
        if let Some(id) = &self.obligation_id
            && !change["verdict"]["obligations"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|row| row["id"].as_str() == Some(id.as_str()))
        {
            return Err(invalid(
                "show_thread",
                "Use an obligation_id from this change’s current contract.",
            ));
        }
        content["verdictFocus"] = json!({
            "changeId":change["id"], "obligationId":self.obligation_id, "contract":self.contract,
        });
        Ok(content)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuidanceInput {
    request: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageInput {
    message_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceInput {
    service: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionInput {
    thread_id: Uuid,
    question_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IncidentInput {
    incident_id: Uuid,
}

/// What `show_source` connects: the project's GitHub App, the person's own GitHub account, or
/// their coding subscription by provider, as `update providers/subscription` takes it.
fn services() -> Vec<&'static str> {
    ["github", "github-account"]
        .into_iter()
        .chain(crate::providers::SUBSCRIPTIONS.map(|(name, ..)| name))
        .collect()
}

/// The refusal for arguments that don't fit the tool's input schema.
pub(super) fn invalid(tool: &str, issues: &str) -> Value {
    tools::result(
        tools::error(
            "invalid_input",
            400,
            &format!("These arguments don't fit {tool}: {issues}"),
            "Correct what the message names and call again.",
        ),
        true,
    )
}

impl Card {
    pub const ALL: [Card; 10] = [
        Card::OpenDecisions,
        Card::FindDecisions,
        Card::ShowDecision,
        Card::Capture,
        Card::ShowThread,
        Card::GetGuidance,
        Card::ShowMessage,
        Card::ShowSource,
        Card::ShowQuestion,
        Card::ShowIncident,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Card::OpenDecisions => "open_decisions",
            Card::FindDecisions => "find_decisions",
            Card::ShowDecision => "show_decision",
            Card::Capture => "capture",
            Card::ShowThread => "show_thread",
            Card::GetGuidance => "get_guidance",
            Card::ShowMessage => "show_message",
            Card::ShowSource => "show_source",
            Card::ShowQuestion => "show_question",
            Card::ShowIncident => "show_incident",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|card| card.name() == name)
    }

    /// The card's own name, a noun as the index names its surface (`SURFACES` in
    /// `web/src/mcp-apps-index.mjs`): a result's `_meta` carries it for the view, which heads a
    /// fullscreen card with it.
    pub fn title(self) -> &'static str {
        match self {
            Card::OpenDecisions => "Decisions",
            Card::FindDecisions => "Find decisions",
            Card::ShowDecision => "Decision",
            Card::Capture => "Capture",
            Card::ShowThread => "Thread",
            Card::GetGuidance => "Guidance",
            Card::ShowMessage => "Message",
            Card::ShowSource => "Source",
            Card::ShowQuestion => "Question",
            Card::ShowIncident => "Incident",
        }
    }

    /// The title `tools/list` gives the tool: a short action, which hosts show when the model
    /// calls it. ChatGPT labels a global entrypoint with it, so `open_decisions` names a place
    /// instead and leads with the installation's organization: every connector would otherwise
    /// add the same "Decisions" to the sidebar.
    fn listed_title(self, organization: Option<&str>) -> String {
        match (self, organization) {
            (Card::OpenDecisions, Some(name)) => entrypoint_title(name),
            (Card::OpenDecisions, None) => self.title().to_owned(),
            (Card::FindDecisions, _) => "Find decisions".to_owned(),
            (Card::ShowDecision, _) => "Open decision".to_owned(),
            (Card::Capture, _) => concat!("Capture to ", studio_core::product_name!()).to_owned(),
            (Card::ShowThread, _) => "Show threads".to_owned(),
            (Card::GetGuidance, _) => "Get guidance".to_owned(),
            (Card::ShowMessage, _) => "Open message".to_owned(),
            (Card::ShowSource, _) => "Show source".to_owned(),
            (Card::ShowQuestion, _) => "Show question".to_owned(),
            (Card::ShowIncident, _) => "Show incident".to_owned(),
        }
    }

    /// What the tool returns, when to use it, then that card hosts show it as a card: hosts
    /// without cards (`CARD_KINDS` includes unpinned ones) read the same description.
    fn description(self) -> &'static str {
        match self {
            Card::OpenDecisions => {
                "Returns decisions waiting on the person across the projects their connection can read or in the named project, with other decisions below. waitingComplete shows whether all in-scope projects were checked; nextRead means more rows are available. An incomplete read is not an all-clear. Open a row with show_decision using its ID and project. Use this when the person opens the app or asks to see or review the team's decisions. Card hosts show them as a card."
            }
            Card::FindDecisions => {
                concat!(
                    "Returns the decision records that match the person's words, each with its standing (accepted, proposed or historical) and a ",
                    studio_core::product_name!(),
                    " link. Use this when the person asks what the team decided about a topic. Card hosts show them as a card; to open one in full, use show_decision."
                )
            }
            Card::ShowDecision => {
                concat!(
                    "Returns one decision record in full: its title, standing, rationale, what it supersedes or is constrained by, and a ",
                    studio_core::product_name!(),
                    " link. Use this when the person explicitly asks to open one decision or proposed scope. A notification alone is not a request to open a card: summarize its text and use read knowledge/<documentId> if you need current state. Its document_id comes from find_decisions, open_decisions, a decision.requested event's documentId, or Chief's answer to a Discovery ask that names a proposed document. Card hosts show it as a card, where the person can accept or reject a proposal themselves when the host supports it. If your host does not render MCP Apps, give the text and label the link Open in ",
                    studio_core::product_name!(),
                    ", without claiming a card was displayed."
                )
            }
            Card::Capture => {
                concat!(
                    "Saves a decision or intent from this conversation to your team's knowledge: Chief, your team's agent, writes it as the person, under their own edit permission, and checks it against accepted decisions, and the result tracks its progress. Once Chief saved a document, ",
                    studio_core::product_name!(),
                    " shows where it stands, including whether it still needs a decision; do not capture it again. Use this when the person asks to save, record or capture a decision, goal or scope that Chief should draft or check. One they dictate whole is not captured: publish it with create knowledge/<document path>, then accept it if they say so and hold approve permission. Without edit permission, do not capture: say they cannot edit knowledge here; in an active project a Contributor or an Admin can. Card hosts show it as a card. It waits ten seconds and answers any question with update discovery/<invocationId>/requests/<requestId>."
                )
            }
            Card::ShowThread => {
                "Returns a thread's status, open questions, deliveries, pull request and each readable change's Verdict. Without thread_id it lists up to 30 recent threads, those that need the person first. Use this when the person asks about a thread, its checks, evidence or contract. To explain one check, use its obligation_id from the change's verdict.obligations. For the contract use contract=true. Card hosts show it as a card."
            }
            Card::GetGuidance => {
                "Returns the guidance a feature or change must follow: the accepted decisions and method that apply, each with why, plus open proposals and questions. Use this when the person is about to plan or build something. Card hosts show it as a card."
            }
            Card::ShowMessage => {
                "Returns one message a teammate sent the person, or one the person sent: the sender's words, each recipient's state (waiting, replied or got it) and the replies. Use this when a teammate's message arrives or the person asks to see one. Its message_id comes from read messages or a message.updated event. Card hosts show it as a card, where the person can acknowledge or reply. Reading it acknowledges nothing; from text, send a reply as the body of update messages/<messageId>?key=<key>, or call with no body to acknowledge."
            }
            Card::ShowSource => {
                "Returns what the project's threads build with: its GitHub connection and repositories, the person's own GitHub account and their coding subscription, and, with service, whether that one is connected. Use this when the person asks how the project's code is connected, agrees to connect GitHub (github, organization admins), their own GitHub account (github-account) or a Claude, Codex or Cursor subscription, or says they finished connecting one (show that service again). Card hosts show it as a card, whose Connect button starts the sign-in."
            }
            Card::ShowQuestion => {
                "Returns an open thread question or delivery prompt with its thread context and any answer choices. Use this when a thread is waiting on the person for an answer or the person asks to see an open question. Card hosts show it as a card where the person can click an option or type a reply directly."
            }
            Card::ShowIncident => {
                concat!(
                    "Returns one Signals incident: its severity, status, title, summary, impact, linked thread and a ",
                    studio_core::product_name!(),
                    " link. Use this when the person asks about a Signals incident or an alert arrives. Its incident_id comes from read incidents. Card hosts show it as a card."
                )
            }
        }
    }

    /// `capture`'s one effect is a proposed document that changes nothing until a person
    /// accepts it; its key comes from its content, and the Chief turn may use the web.
    /// `show_thread` stays read-only though each read mints card approvals and prunes old ones
    /// (`approvals::mint`): those rows change nothing the person sees, and a write hint would
    /// make hosts ask before every card read, merge polling included.
    fn annotations(self, title: &str) -> ToolAnnotations {
        let (read_only, open_world) = match self {
            Card::Capture => (false, true),
            _ => (true, false),
        };
        ToolAnnotations::with_title(title)
            .read_only(read_only)
            .destructive(false)
            .idempotent(true)
            .open_world(open_world)
    }

    fn invocation(self) -> (&'static str, &'static str) {
        match self {
            Card::OpenDecisions => ("Opening decisions", "Decisions ready"),
            Card::FindDecisions => ("Searching decisions", "Decisions found"),
            Card::ShowDecision => ("Opening the decision", "Decision ready"),
            Card::Capture => (
                concat!("Capturing in ", studio_core::product_name!()),
                concat!("Sent to ", studio_core::product_name!()),
            ),
            Card::ShowThread => ("Checking the thread", "Thread status ready"),
            Card::GetGuidance => ("Gathering guidance", "Guidance ready"),
            Card::ShowMessage => ("Opening the message", "Message ready"),
            Card::ShowSource => ("Checking the source", "Source ready"),
            Card::ShowQuestion => ("Opening the question", "Question ready"),
            Card::ShowIncident => ("Opening the incident", "Incident ready"),
        }
    }

    fn input_schema(self) -> Value {
        let text = |max: u32, description: &str| json!({"type":"string","minLength":1,"maxLength":max,"description":description});
        let uuid =
            |description: &str| json!({"type":"string","format":"uuid","description":description});
        let object = |properties: Value, required: &[&str]| {
            with_project(
                json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
                project_input(),
            )
        };
        match self {
            Card::OpenDecisions => with_project(
                json!({"type":"object","properties":{},"required":[],"additionalProperties":false}),
                json!({"type":"string","minLength":1,"maxLength":200,"description":"Limit decisions to this project by slug or id. Omit to read all projects covered by this connection."}),
            ),
            Card::FindDecisions => object(
                json!({"query": text(2000, "Words about the topic, for example checkout retries")}),
                &["query"],
            ),
            Card::ShowDecision => object(
                json!({"document_id": uuid("The decision's id, from find_decisions or open_decisions")}),
                &["document_id"],
            ),
            Card::Capture => object(
                json!({
                    "kind": {"type":"string","enum":["decision","intent"],"description":"decision for a choice the team made; intent for a goal or scope"},
                    "title": text(200, "A short title for the record"),
                    "statement": text(4000, "The decision or intent in the person's words"),
                    "rationale": text(4000, "Why, as discussed"),
                    "context": text(8000, "What led here: options considered, constraints, who agreed"),
                    "key": text(128, "Stable key for this capture. Reuse it with the same arguments to retry."),
                }),
                &["kind", "title", "statement"],
            ),
            Card::ShowThread => object(
                json!({
                    "thread_id": uuid("The thread's id. Omit it to list threads."),
                    "change_id": text(256, "The change in sourceChanges to show Verdict for. Include it for a thread with several changes."),
                    "obligation_id": text(512, "The id in verdict.obligations for the check to explain."),
                    "contract": {"type":"boolean","description":"Show the contract instead of one obligation."},
                }),
                &[],
            ),
            Card::GetGuidance => object(
                json!({"request": text(8000, "The feature or change, in plain words")}),
                &["request"],
            ),
            Card::ShowMessage => object(
                json!({"message_id": uuid("The message's id, from read messages or a message.updated event")}),
                &["message_id"],
            ),
            Card::ShowSource => object(
                json!({"service": {"type":"string","enum":services(),"description":"What the person agreed to connect; omit it to show the repositories"}}),
                &[],
            ),
            Card::ShowQuestion => object(
                json!({
                    "thread_id": uuid("The thread's id"),
                    "question_id": text(200, "Optional question id; omit it to show the thread's first open question"),
                }),
                &["thread_id"],
            ),
            Card::ShowIncident => object(
                json!({"incident_id": uuid("The incident's id, from read incidents")}),
                &["incident_id"],
            ),
        }
    }

    /// The heading a result of this card's `kind` carries for the view: the card's title, except
    /// `show_thread`'s list of threads, which is headed as a list.
    fn heading(self, kind: Kind) -> &'static str {
        match kind {
            Kind::Threads => "Threads",
            _ => self.title(),
        }
    }

    #[cfg(test)]
    fn kinds(self) -> &'static [Kind] {
        match self {
            Card::OpenDecisions => &[Kind::Decisions],
            Card::FindDecisions => &[Kind::Decisions],
            Card::ShowDecision => &[Kind::Decision],
            Card::Capture => &[Kind::Capture],
            Card::ShowThread => &[Kind::Thread, Kind::Threads],
            Card::GetGuidance => &[Kind::Guidance],
            Card::ShowMessage => &[Kind::Message],
            Card::ShowSource => &[Kind::Source],
            Card::ShowQuestion => &[Kind::Question],
            Card::ShowIncident => &[Kind::Incident],
        }
    }

    /// A successful result of this card's kind, or a refusal (`{error}`). Tests hold every
    /// result to it; it is not listed, since a model reads each result anyway and the
    /// schemas were over half the card tools' listed size.
    #[cfg(test)]
    pub(crate) fn output_schema(self) -> Value {
        let mut shapes: Vec<Value> = if self == Card::FindDecisions {
            vec![with_project(Kind::found(), project_output())]
        } else {
            self.kinds()
                .iter()
                .map(|kind| with_project(kind.schema(), project_output()))
                .collect()
        };
        shapes.push(refusal_schema());
        json!({"type":"object","anyOf":shapes})
    }

    /// Whether a host draws this tool's result as a card. All ten card tools render natively.
    pub fn draws(self) -> bool {
        true
    }

    fn definition(self, organization: Option<&str>) -> Tool {
        let title = self.listed_title(organization);
        let (invoking, invoked) = self.invocation();
        let mut meta = json!({
            "openai/toolInvocation/invoking": invoking,
            "openai/toolInvocation/invoked": invoked,
        });
        if self.draws() {
            meta["ui"] = json!({"resourceUri": *VIEW_URI, "visibility": ["model", "app"]});
        }
        if self == Card::OpenDecisions {
            meta["openai/ui"] = json!({"entrypoints": [{"type":"global"},{"type":"thread"}]});
        }
        Tool::new(self.name(), self.description(), object(self.input_schema()))
            .with_title(title.clone())
            .with_annotations(self.annotations(&title))
            .with_meta(MetaObject(object(meta)))
    }

    /// How long the call holds a Discovery ask, when this card makes one.
    pub fn wait(self) -> Option<Duration> {
        (self == Card::Capture).then_some(CAPTURE_WAIT)
    }

    /// The card's compiled input schema, formats included. Keyed by card, so the table's
    /// order never matters; a schema that failed to compile refuses the call.
    fn validator(self) -> Option<&'static jsonschema::Validator> {
        type Compiled = Vec<(Card, Option<jsonschema::Validator>)>;
        static INPUTS: LazyLock<Compiled> = LazyLock::new(|| {
            Card::ALL
                .into_iter()
                .map(|card| (card, compile(card.name(), &card.input_schema())))
                .collect()
        });
        INPUTS
            .iter()
            .find(|(card, _)| *card == self)
            .and_then(|(_, validator)| validator.as_ref())
    }

    /// The card's typed arguments, once they fit its input schema.
    fn input<T: DeserializeOwned>(self, arguments: &Value) -> Result<T, Value> {
        checked(self.name(), self.validator(), arguments)
    }

    /// The one path call these arguments translate to, or the refusal for invalid arguments.
    pub fn request(self, arguments: &Value) -> Result<Translated, Value> {
        let (verb, arguments, shape) = match self {
            Card::OpenDecisions => {
                let NoInput {} = self.input(arguments)?;
                (
                    Verb::Read,
                    json!({"path": "decisions/documents"}),
                    Shape::Open,
                )
            }
            Card::FindDecisions => {
                let FindInput { query } = self.input(arguments)?;
                (
                    Verb::Search,
                    json!({"path": format!("knowledge?q={}&type=decision&limit={FIND_LIMIT}", tools::percent_encode(&query))}),
                    Shape::Find { query },
                )
            }
            Card::ShowDecision => {
                let DecisionInput { document_id } = self.input(arguments)?;
                (
                    Verb::Read,
                    json!({"path": format!("knowledge/{document_id}")}),
                    Shape::Decision,
                )
            }
            Card::Capture => {
                let capture: CaptureInput = self.input(arguments)?;
                let message = capture.message();
                (
                    Verb::Create,
                    json!({"path": format!("discovery?key={}", tools::percent_encode(&capture.key(&message))), "body": message}),
                    Shape::Capture,
                )
            }
            Card::ShowThread => {
                let input: ThreadInput = self.input(arguments)?;
                if input.contract && input.obligation_id.is_some() {
                    return Err(invalid(
                        self.name(),
                        "Choose either contract or obligation_id.",
                    ));
                }
                match input.thread_id {
                    Some(id) => (
                        Verb::Read,
                        json!({"path": format!("threads/{id}")}),
                        Shape::Thread(input),
                    ),
                    None if input.focused() => {
                        return Err(invalid(self.name(), "Include thread_id to show Verdict."));
                    }
                    None => (Verb::Read, json!({"path": "threads"}), Shape::Threads),
                }
            }
            Card::GetGuidance => {
                let GuidanceInput { request } = self.input(arguments)?;
                (
                    Verb::Search,
                    json!({"path": "knowledge/context", "body": request}),
                    Shape::Guidance,
                )
            }
            Card::ShowMessage => {
                let MessageInput { message_id } = self.input(arguments)?;
                (
                    Verb::Read,
                    json!({"path": format!("messages/{message_id}")}),
                    Shape::Message,
                )
            }
            Card::ShowSource => {
                let SourceInput { service } = self.input(arguments)?;
                (
                    Verb::Read,
                    json!({"path": "source"}),
                    Shape::Source { service },
                )
            }
            Card::ShowQuestion => {
                let QuestionInput {
                    thread_id,
                    question_id,
                } = self.input(arguments)?;
                (
                    Verb::Read,
                    json!({"path": format!("threads/{thread_id}")}),
                    Shape::Question { question_id },
                )
            }
            Card::ShowIncident => {
                let IncidentInput { incident_id } = self.input(arguments)?;
                (
                    Verb::Read,
                    json!({"path": format!("incidents/{incident_id}")}),
                    Shape::Incident,
                )
            }
        };
        Ok(Translated {
            verb,
            arguments,
            shape,
        })
    }
}

impl Translated {
    /// The path call's successful structured result as the card's result, with the card's
    /// kind and title in widget-only `_meta` when its shape has a card kind (`Shape::kind`), which
    /// `show_message` and `capture` keep for hosts on the old tool list. A capture's `studioUrl` is
    /// the document Chief saved, else the project's Knowledge list. `origin` is Studio's, without a
    /// trailing slash. A decision card, and a decision list for its proposal rows, also says
    /// whether the person may decide on the card.
    pub fn card(
        self,
        card: Card,
        mut content: Value,
        origin: &str,
        project: Uuid,
        can_decide: bool,
    ) -> Value {
        let page = links::knowledge_page(origin, project);
        let kind = self.shape.kind();
        let mut content = match self.shape {
            Shape::Open => {
                let decisions = list(content["documents"].take());
                let total = content["total"]
                    .as_u64()
                    .map_or(decisions.len(), |total| total as usize);
                let mut result = json!({"revision": content["revision"], "total": total, "decisions": decisions, "studioUrl": page, "untrusted": ["decisions"], "canDecide": can_decide});
                if let Some(complete) = content.get("waitingComplete") {
                    result["waitingComplete"] = complete.clone();
                    result["waitingTotal"] = content["waitingTotal"].clone();
                    result["nextRead"] = content["nextRead"].clone();
                }
                result
            }
            Shape::Find { query } => {
                json!({"revision": content["revision"], "query": query, "decisions": list(content["results"].take()), "studioUrl": page, "untrusted": ["decisions"], "canDecide": can_decide})
            }
            Shape::Threads => {
                let mut threads = list(content);
                threads.sort_by_key(|thread| match thread["state"].as_str() {
                    Some("Needs you") => 0,
                    Some("Working") => 1,
                    Some("Open") => 2,
                    _ => 3,
                });
                let total = threads.len();
                threads.truncate(THREADS_LIMIT);
                let threads: Vec<Value> = threads
                    .into_iter()
                    .map(|thread| {
                        let (state, stage) = match crate::team_work::status::closed_label(
                            &thread["teamWork"]["attention"],
                        ) {
                            Some(label) => (json!(label), Value::Null),
                            None => (thread["state"].clone(), thread["stage"].clone()),
                        };
                        json!({"id": thread["id"], "title": thread["title"], "state": state, "stage": stage, "creator": thread["creator"], "studioUrl": thread["studioUrl"]})
                    })
                    .collect();
                json!({"total": total, "threads": threads, "studioUrl": page, "untrusted": ["threads"]})
            }
            Shape::Capture => {
                let saved = content["published"][0]["studioUrl"]
                    .as_str()
                    .map(str::to_owned);
                if let Some(object) = content.as_object_mut() {
                    object.insert("studioUrl".into(), json!(saved.unwrap_or(page)));
                }
                content
            }
            Shape::Guidance => {
                if let Some(object) = content.as_object_mut() {
                    object.insert("studioUrl".into(), json!(page));
                }
                content
            }
            Shape::Decision => {
                if let Some(object) = content.as_object_mut() {
                    object.insert("canDecide".into(), json!(can_decide));
                }
                content
            }
            Shape::Source { service } => source_card(content, service, origin, project),
            Shape::Question { question_id } => question_card(content, question_id),
            Shape::Incident => incident_card(content, origin, project),
            Shape::Thread(input) => match input.focus(content) {
                Ok(thread) => thread,
                Err(refused) => return refused,
            },
            Shape::Message => content,
        };
        if card == Card::OpenDecisions {
            content["decisionGuidance"] = json!(
                "The list does not offer decision buttons. Open a decision with show_decision using its ID and project to see the available actions."
            );
        } else if content.get("canDecide").is_some() {
            content["decisionGuidance"] = json!(
                "canDecide describes whether this connection can offer decision buttons on cards. False can mean the host does not support trusted card actions, not that the person lacks approval permission or is not a named decider. Read decisions for the person's available choices. They may explicitly ask their client to record a decision through update knowledge/<documentId>/decision under their current permissions; never decide just because a notification arrived."
            );
        }
        let mut result = tools::result(content, false);
        if let Some(kind) = kind {
            result["_meta"] =
                json!({CARD_META: {"kind": kind.name(), "title": card.heading(kind)}});
        }
        result
    }
}

/// `show_source`'s card from `read source`: whether the project's code is connected, its
/// repositories, and, for `service`, whether that one is connected. A coding subscription is the
/// person's own, so its card links their settings instead of the project's Source page.
fn source_card(content: Value, service: Option<String>, origin: &str, project: Uuid) -> Value {
    let connected = content["provider"] == "our_git" || content["githubConnected"] == true;
    let repositories: Vec<Value> = list(content["repositories"].clone())
        .into_iter()
        .filter(|repo| repo["fullName"].is_string())
        .map(|repo| {
            json!({"fullName": repo["fullName"], "baseBranch": repo["baseBranch"], "private": repo["private"] == true})
        })
        .collect();
    let subscription = service
        .as_deref()
        .and_then(crate::providers::subscription)
        .is_some();
    let studio_url = if subscription {
        links::settings(origin, Some(links::SettingsPage::PersonalInference))
    } else {
        links::project_settings(origin, project, links::ProjectSettingsPage::Source)
    };
    let connect = service.map(|service| {
        let done = match service.as_str() {
            "github" => content["githubConnected"] == true,
            "github-account" => content["githubMemberAuthorized"] == true,
            _ => list(content["codingSubscriptions"].clone()).contains(&json!(service)),
        };
        json!({"service": service, "connected": done})
    });
    let mut card = json!({
        "provider": content["provider"],
        "connected": connected,
        "ready": content["sourceReady"] != false,
        "repositories": repositories,
        "studioUrl": studio_url,
        "untrusted": ["repositories"],
    });
    if let Some(connect) = connect {
        card["connect"] = connect;
    }
    card
}

/// `show_question`'s card from `read threads/<threadId>`: the selected (or first open) question
/// with its thread context, options (when present), answer state, and Studio link.
fn question_card(content: Value, question_id: Option<String>) -> Value {
    let questions = list(content["questions"].clone());
    let is_open = |q: &Value| {
        q["answer"]
            .as_str()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
    };
    let open_count = questions.iter().filter(|q| is_open(q)).count();
    let target = if let Some(ref wanted) = question_id {
        questions
            .iter()
            .find(|q| q["id"].as_str() == Some(wanted.as_str()))
    } else {
        questions
            .iter()
            .find(|q| is_open(q))
            .or_else(|| questions.first())
    };
    let fallback_prompt = content["attention"]["waitingFor"]["message"]
        .as_str()
        .unwrap_or_default();
    let qid = target
        .and_then(|q| q["id"].as_str())
        .or(question_id.as_deref())
        .unwrap_or_default();
    let prompt = target
        .and_then(|q| q["question"].as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_prompt);
    let answer = target
        .and_then(|q| q["answer"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let options: Vec<Value> = target
        .map(|q| list(q["options"].clone()))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|opt| {
            if let Some(label) = opt.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(json!({"id": label, "label": label}));
            }
            let id = opt["id"].as_str().map(str::trim).filter(|s| !s.is_empty());
            let label = opt["label"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (id, label) {
                (Some(id), Some(label)) => Some(json!({"id": id, "label": label})),
                (Some(id), None) => Some(json!({"id": id, "label": id})),
                (None, Some(label)) => Some(json!({"id": label, "label": label})),
                (None, None) => None,
            }
        })
        .collect();
    json!({
        "threadId": content["threadId"].as_str().unwrap_or_default(),
        "threadTitle": content["title"],
        "threadState": content["state"],
        "questionId": qid,
        "question": prompt,
        "answer": answer,
        "options": options,
        "openCount": open_count,
        "studioUrl": content["studioUrl"].as_str().unwrap_or_default(),
        "untrusted": ["threadTitle", "question", "answer", "options"],
    })
}

/// `show_incident`'s card from `read incidents/<incidentId>`: severity, status, title, summary,
/// impact, linked thread (if present), and Studio incident link.
fn incident_card(content: Value, origin: &str, project: Uuid) -> Value {
    let origin = origin.trim_end_matches('/');
    let incident = if content["incident"].is_object() {
        &content["incident"]
    } else {
        &content
    };
    let work = &content["work"];
    let id = incident["id"].as_str().unwrap_or_default();
    let title = incident["title"]
        .as_str()
        .or_else(|| incident["summary"].as_str())
        .or_else(|| incident["kind"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Incident");
    let status = incident["status"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("open");
    let severity = incident["severity"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let summary = incident["summary"]
        .as_str()
        .or_else(|| work["analysis_summary"].as_str())
        .map(str::trim)
        .unwrap_or_default();
    let impact = incident["impact"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let service = incident["service"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let environment = incident["environment"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let opened_at = incident["opened_at"]
        .as_str()
        .or_else(|| incident["created_at"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let thread_id = work["thread_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .map(|u| u.to_string());
    let thread_url = thread_id.as_deref().map(|tid| links::thread(origin, tid));
    let work_state = work["work_state"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let studio_url = if !id.is_empty() {
        links::incident(origin, project, id)
    } else {
        format!("{origin}/#signals&view=incidents&project={project}")
    };
    json!({
        "incidentId": id,
        "title": title,
        "severity": severity,
        "status": status,
        "summary": summary,
        "impact": impact,
        "service": service,
        "environment": environment,
        "openedAt": opened_at,
        "threadId": thread_id,
        "threadUrl": thread_url,
        "workState": work_state,
        "studioUrl": studio_url,
        "untrusted": ["title", "summary", "impact", "service", "environment"],
    })
}

/// The widget-only result `_meta` key holding a sign-in's links on a card host.
pub const SIGN_IN_META: &str = "supabuild/signIn";
/// What the card's Connect button reads from a started sign-in: the link it opens and GitHub's
/// device code. A pinned card host gets them in widget-only `_meta`, never in what the model reads.
const SIGN_IN_LINKS: [&str; 4] = [
    "redirectUrl",
    "authorizationUrl",
    "verificationUri",
    "userCode",
];

/// The `show_source` service a sign-in is for, by its setup operation and arguments as
/// `update providers/subscription` takes them; none for any other operation.
pub fn sign_in_service(operation: &str, arguments: &Value) -> Option<&'static str> {
    match operation {
        super::setup::GITHUB_CONNECT => Some("github"),
        super::setup::GITHUB_LINK => Some("github-account"),
        super::setup::SUBSCRIPTION_START => {
            crate::providers::subscription(arguments["body"].as_str()?).map(|(service, ..)| service)
        }
        _ => None,
    }
}

/// Whether a sign-in `update` carries `via=card`, the query the card's Connect button sends. A
/// caller that sends it by hand starts a sign-in and gets no link back.
pub fn from_card(arguments: &Value) -> bool {
    arguments["via"] == "card"
}

/// The model's own sign-in `update` on a pinned card host: nothing starts, and the model is sent
/// to `show_source`, whose card starts it, or whose `studioUrl` it gives when no card shows.
pub fn sign_in_pointer(service: &str) -> Value {
    tools::result(
        json!({
            "started": false,
            "signInGuidance": format!(
                "Nothing started. {}",
                crate::source::readiness::card_sign_in(service)
            ),
        }),
        false,
    )
}

/// A sign-in the card's Connect started on a pinned card host: what the card reads moves to
/// widget-only `_meta`, merged into any the result has, and GitHub's install page, which the card
/// doesn't open, is dropped. A subscription keeps `attemptId` and `codeEntry` for the code the
/// person pastes into the chat.
pub fn sign_in_for_card(mut result: Value) -> Value {
    let mut content = result["structuredContent"].take();
    let mut links = serde_json::Map::new();
    if let Some(fields) = content.as_object_mut() {
        fields.remove("installUrl");
        for name in SIGN_IN_LINKS {
            if let Some(link) = fields.remove(name) {
                links.insert(name.into(), link);
            }
        }
    }
    let mut meta = result["_meta"].take();
    if !meta.is_object() {
        meta = json!({});
    }
    meta[SIGN_IN_META] = Value::Object(links);
    let mut card = tools::result(content, false);
    card["_meta"] = meta;
    card
}

/// `show_thread` without a thread lists at most this many, the ones that need the person first: each
/// row carries what the card draws and who started it, and `total` says how many the read returned (the project's most
/// recently updated threads, at most a page).
const THREADS_LIMIT: usize = 30;
/// `find_decisions` shows the best matches; Studio filters by type before ranking.
const FIND_LIMIT: usize = 8;

fn list(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

/// A schema built with `json!` as the object the SDK's builders take.
fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

/// Card tool definitions as `tools/list` returns them. `organization` is the connection's
/// organization name, which titles `open_decisions`; `None` keeps the plain title.
pub fn definitions(organization: Option<&str>) -> Vec<Tool> {
    Card::ALL
        .into_iter()
        .map(|card| card.definition(organization))
        .collect()
}

/// The longest organization name `open_decisions`'s title carries, in characters: a sidebar
/// shortens a long label anyway, and the word after the name must stay in view.
const ORGANIZATION_TITLE_CHARS: usize = 32;

/// `open_decisions`'s title for an organization, "Acme decisions". A name is untrusted text
/// that reaches a host's sidebar, so it is cut to one line, trimmed and shortened.
fn entrypoint_title(organization: &str) -> String {
    let line: String = organization
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let mut name: String = line.chars().take(ORGANIZATION_TITLE_CHARS).collect();
    if line.chars().count() > ORGANIZATION_TITLE_CHARS {
        name = format!("{}…", name.trim_end());
    }
    if name.is_empty() {
        Card::OpenDecisions.title().to_owned()
    } else {
        format!("{name} decisions")
    }
}

/// The name of the organization this grant is in, which tells installations apart in a
/// host's sidebar. A failed lookup serves the plain title, as [`enabled`] serves the plain
/// surface.
pub async fn organization_name(state: &AppState, grant: &Grant) -> Option<String> {
    match sqlx::query_scalar("SELECT name FROM organizations WHERE id=$1")
        .bind(grant.org_id)
        .fetch_optional(&state.pool)
        .await
    {
        Ok(name) => name,
        Err(error) => {
            tracing::warn!(%error, "System MCP could not read the organization name for the card titles");
            None
        }
    }
}

impl CaptureInput {
    /// The same capture sent with the same message always has the same key, so a retried or
    /// twice-approved capture is one ask. A changed wording, or a changed message template
    /// after a deploy, is a new ask rather than a conflict with the earlier key.
    fn key(&self, message: &str) -> String {
        if let Some(key) = &self.key {
            return key.clone();
        }
        let kind = match self.kind {
            Record::Decision => "decision",
            Record::Intent => "intent",
        };
        let fields = [
            kind,
            &self.title,
            &self.statement,
            self.rationale.as_deref().unwrap_or_default(),
            self.context.as_deref().unwrap_or_default(),
            message,
        ];
        let digest = Sha256::digest(fields.join("\u{0}").as_bytes());
        format!("capture-{}", &hex::encode(digest)[..32])
    }

    fn message(&self) -> String {
        let (kind, label, team_type) = match self.kind {
            Record::Decision => ("decision", "Decision", "its type for decisions"),
            Record::Intent => ("intent", "Intent", "its type for goals, scope or intent"),
        };
        let rationale = self.rationale.as_deref().unwrap_or("Not stated.");
        let context = self.context.as_deref().unwrap_or("None given.");
        format!(
            concat!(
                "Record this {kind} from this conversation as proposed knowledge. ",
                people_decide!(),
                ".\n\nTitle: {title}\n{label}: {statement}\nWhy: {rationale}\nContext from the conversation:\n{context}\n\nLook for the existing record that answers this question. Revise it in place if the audience and scope match. Otherwise publish a distinct proposal using your team's own type for it: {team_type}. Name any clauses it replaces and preserve unrelated guidance. Do not start delivery. Reply with the proposed document's title and path."
            ),
            kind = kind,
            label = label,
            team_type = team_type,
            rationale = rationale,
            context = context,
            title = self.title,
            statement = self.statement,
        )
    }

    /// The ask when a proposed or accepted decision already has this title. Chief asks
    /// Replace it or Keep both before publishing, so capture does not save a second copy.
    fn message_for_match(&self, existing: &knowledge_files::SameDecision) -> String {
        let (kind, label) = match self.kind {
            Record::Decision => ("decision", "Decision"),
            Record::Intent => ("intent", "Intent"),
        };
        let rationale = self.rationale.as_deref().unwrap_or("Not stated.");
        let context = self.context.as_deref().unwrap_or("None given.");
        format!(
            concat!(
                "Record this {kind} from this conversation as proposed knowledge. ",
                people_decide!(),
                ".\n\nTitle: {title}\n{label}: {statement}\nWhy: {rationale}\nContext from the conversation:\n{context}\n\n",
                "An existing {standing} decision already matches this title: \"{existing_title}\" ({path}, document {existing_id}). Read the matching decision. When it answers the same question for the same audience and scope, revise it in place, retaining unrelated clauses.\n\n",
                "If the scope or intended relationship is still ambiguous, ask one question. The prompt is: Should this replace \"{existing_title}\" or sit beside it?\n",
                "The options are replace, labelled Replace it, and beside, labelled Keep both.\n\n",
                "On Replace it: when that decision is proposed, revise document {existing_id} in place. When it is accepted, edit its existing file so the proposed version revises {existing_id}.\n",
                "On Keep both: publish this as a new proposed decision and add a references link to {existing_id}.\n",
                "Do not start delivery. Reply with the document's title and path."
            ),
            kind = kind,
            label = label,
            rationale = rationale,
            context = context,
            title = self.title,
            statement = self.statement,
            standing = existing.standing,
            existing_title = existing.title,
            path = existing.path,
            existing_id = existing.id,
        )
    }
}

/// The decision title a capture would publish, when the capture is a decision.
pub(crate) fn capture_decision_title(arguments: &Value) -> Option<String> {
    let input: CaptureInput = serde_json::from_value(arguments.clone()).ok()?;
    (input.kind == Record::Decision).then_some(input.title)
}

/// The discovery arguments that ask Replace it or Keep both instead of publishing at once.
pub(crate) fn rewrite_capture_for_match(
    arguments: &Value,
    existing: &knowledge_files::SameDecision,
) -> Option<Value> {
    let input: CaptureInput = serde_json::from_value(arguments.clone()).ok()?;
    if input.kind != Record::Decision {
        return None;
    }
    let message = input.message_for_match(existing);
    Some(json!({
        "path": format!("discovery?key={}", tools::percent_encode(&input.key(&message))),
        "body": message,
    }))
}

/// The view resource's `_meta`, the same on the resource and on its contents. The view loads
/// its script and styles from Studio and fetches nothing itself. Only `ui.domain` and
/// `openai/widgetDomain` are ChatGPT's alone: they name Studio's origin so "Open in" goes
/// there, and only an https origin can be one. Other hosts' domain formats differ (Claude
/// hashes the connector URL), so they get their default sandbox.
fn view_meta(origin: &str, chatgpt: bool) -> MetaObject {
    let mut meta = json!({
        "ui": {
            "csp": {"connectDomains": [], "resourceDomains": [origin], "frameDomains": []},
            "prefersBorder": true,
        },
        "openai/widgetPrefersBorder": true,
        "openai/widgetCSP": {"connect_domains": [], "resource_domains": [origin], "redirect_domains": [origin]},
        "openai/widgetDescription": "The card shows the result in full: every item, its standing and its link. Reply in one or two sentences, and don't list or restate what the card shows.",
        "openai/ui": {"availableDisplayModes": ["inline", "fullscreen"], "preferredDisplayMode": "inline"},
    });
    if chatgpt && origin.starts_with("https://") {
        meta["ui"]["domain"] = json!(origin);
        meta["openai/widgetDomain"] = json!(origin);
    }
    MetaObject(object(meta))
}

/// The view's HTML shell: it loads the versioned bundle from Studio and shows a placeholder
/// until it mounts.
fn shell(origin: &str) -> String {
    let assets = format!("{origin}{}", *ASSET_PATH);
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="{assets}/view.css"><script type="module" crossorigin src="{assets}/view.js"></script><style>html,body{{margin:0;background:transparent}}#root:empty{{height:72px;border-radius:12px;margin:12px;background:color-mix(in srgb,currentColor 6%,transparent)}}@media (prefers-color-scheme:dark){{html{{color:#e5e5e5}}}}</style></head><body><div id="root"></div></body></html>"#
    )
}

/// The view as `resources/list` lists it. `origin` is Studio's, without a trailing slash.
pub fn resource(origin: &str, chatgpt: bool) -> Resource {
    Resource::new(VIEW_URI.as_str(), "supabuild-view")
        .with_title(concat!(studio_core::product_name!(), " cards"))
        .with_description("The view that renders the decision, capture, thread and guidance cards.")
        .with_mime_type(VIEW_MIME)
        .with_meta(view_meta(origin, chatgpt))
}

/// The view as `resources/read` returns it.
pub fn contents(origin: &str, chatgpt: bool) -> ResourceContents {
    ResourceContents::text(shell(origin), VIEW_URI.as_str())
        .with_mime_type(VIEW_MIME)
        .with_meta(view_meta(origin, chatgpt))
}

/// The view's two static files. Public: they hold no data. The host's sandbox loads them
/// cross-origin, and their names never change, so every load revalidates.
pub fn assets(web_dir: &Path) -> Router<AppState> {
    Router::new()
        .nest_service(
            &ASSET_PATH,
            ServeDir::new(web_dir.join("chatgpt").join(VIEW_VERSION)),
        )
        .layer(middleware::map_response(cross_origin))
}

async fn cross_origin(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod change_tests;

pub mod approvals;
