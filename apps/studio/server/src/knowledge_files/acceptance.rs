//! Human decisions on exact published proposals (ADR 0007). The resulting state is
//! written into the decision's OKF frontmatter as a new revision; the database row
//! is only the authority receipt. Separate from release acceptance.
use super::graph::Graph;
use super::okf::{self, Status};
use super::*;
use serde_yaml::Value as Yaml;
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Decide {
    pub file_id: Uuid,
    /// The exact published revision the human reviewed; must still be the head.
    pub revision: Uuid,
    #[serde(default = "default_action")]
    pub action: String,
    #[serde(default)]
    pub rationale: String,
}
fn default_action() -> String {
    "accept".into()
}

fn text(value: String) -> Yaml {
    Yaml::String(value)
}

/// Where a decision was made: in Studio, on an MCP Apps card in the person's agent host, or by
/// System vocabulary. Migration 0099's CHECK and the web `Receipt.channel` spell the same values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Studio,
    McpApp,
    System,
}

impl Channel {
    #[cfg(test)]
    pub(crate) const ALL: [Channel; 3] = [Channel::Studio, Channel::McpApp, Channel::System];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Channel::Studio => "studio",
            Channel::McpApp => "mcp-app",
            Channel::System => "system",
        }
    }
}

/// The frontmatter keys only a decision writes. Importing text strips all of them
/// (`studio::document_file`), and an agent's publication all but `status`
/// (`strip_decision`), so neither can carry an approval or its channel.
pub(crate) const LIFECYCLE_KEYS: [&str; 11] = [
    "status",
    "decided_by",
    "decided_at",
    "decided_revision",
    "decided_via",
    "retired_by",
    "retired_at",
    "retired_revision",
    "superseded_by",
    "superseded_at",
    "decision_note",
];

/// Drops what only a decision writes from a document's `supabuild` block. `keep_status`
/// keeps `status` for a path that already lets only `proposed` through. Says whether
/// anything was dropped.
pub(crate) fn strip_lifecycle(metadata: &mut serde_yaml::Mapping, keep_status: bool) -> bool {
    let Some(Yaml::Mapping(extension)) = metadata.get_mut(okf::EXTENSION) else {
        return false;
    };
    let mut stripped = false;
    for key in LIFECYCLE_KEYS
        .iter()
        .filter(|key| !keep_status || **key != "status")
    {
        stripped |= extension.remove(*key).is_some();
    }
    stripped
}

/// What a requested decision does to a document in its current standing. A request never
/// fails for the standing: an accept promotes reference or historical text, a reject of
/// accepted guidance retires it, a retire of reference text retires it, and a request the
/// document already satisfies changes nothing.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    status: Status,
    /// How the standing was adapted, for the receipt; `None` for the plain decision.
    repair: Option<&'static str>,
}

impl Outcome {
    fn of(requested: Status, current: Option<Status>) -> Option<Self> {
        use Status::*;
        let (status, repair) = match (requested, current) {
            (Accepted, Some(Accepted)) => return None,
            (Accepted, Some(Proposed)) => (Accepted, None),
            (Accepted, None) => (Accepted, Some("promoted from reference")),
            (Accepted, Some(_)) => (Accepted, Some("promoted from historical")),
            (Rejected | Retired, Some(Accepted)) => (Retired, None),
            (Rejected | Retired, Some(Proposed)) => (Rejected, None),
            (Retired, None) => (Retired, Some("retired reference text")),
            (Rejected, None) => (Rejected, Some("rejected reference text")),
            (Rejected | Retired, Some(_)) => return None,
            (Proposed | Superseded, _) => return None,
        };
        Some(Self { status, repair })
    }
}

/// `content` without what an earlier decision wrote, so a new decision starts clean.
fn without_lifecycle(content: &str) -> AppResult<String> {
    let (mut metadata, body) = okf::split(content).map_err(invalid)?;
    strip_lifecycle(&mut metadata, false);
    okf::compose(&metadata, &body).map_err(invalid)
}

/// The decision a person's words name, as `accept`, `reject` or `retire`.
pub(crate) fn action_named(words: &str) -> Option<&'static str> {
    let word = words.trim().to_ascii_lowercase();
    let word = word.trim_end_matches(['.', '!']);
    match word {
        "accept" | "accepted" | "approve" | "approved" | "yes" | "ok" | "promote" => Some("accept"),
        "reject" | "rejected" | "decline" | "declined" | "no" => Some("reject"),
        "retire" | "retired" | "withdraw" | "remove" => Some("retire"),
        _ => None,
    }
}

/// The longest decision rationale, in UTF-8 bytes.
pub(crate) const RATIONALE_MAX_BYTES: usize = 4000;

/// The authority a decision runs under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Right {
    /// The person's approve permission: any decision.
    Approve,
    /// The person's edit permission: only a retire of reference text they wrote (`own`).
    OwnReference,
}

/// Accept or reject one proposal at the reviewed head, inside the caller's transaction.
/// Accepting supersedes every accepted record the proposal names in `supersedes`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn decide_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Option<Uuid>,
    operation: &str,
    input: Decide,
    channel: Channel,
) -> AppResult<Value> {
    let scope = Scope {
        actor,
        org,
        project,
        thread,
    };
    record_tx(state, tx, scope, operation, input, channel, Right::Approve).await
}

/// Who decides, where.
#[derive(Clone, Copy)]
struct Scope {
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Option<Uuid>,
}

async fn record_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    operation: &str,
    input: Decide,
    channel: Channel,
    right: Right,
) -> AppResult<Value> {
    let Scope {
        actor,
        org,
        project,
        thread,
    } = scope;
    let permission = match right {
        Right::Approve => "approve",
        Right::OwnReference => "edit",
    };
    if state.authz.external_grant_id().is_some() {
        return Err(AppError::Forbidden);
    }
    let status = match input.action.as_str() {
        "accept" => Status::Accepted,
        "reject" => Status::Rejected,
        "retire" => Status::Retired,
        _ => return Err(invalid("Decide with accept, reject or retire.")),
    };
    if input.rationale.len() > RATIONALE_MAX_BYTES
        || input.rationale.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(invalid(&format!(
            "Keep the decision rationale under {RATIONALE_MAX_BYTES} bytes."
        )));
    }
    if right == Right::OwnReference && status != Status::Retired {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check_in_tx(tx, actor, org, project, permission)
        .await?;
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    authorize_file(state, &authority, input.file_id, permission).await?;
    // Serialize decisions with publications before checking receipts or standing. A stale
    // no-op is still stale, and simultaneous retries must observe the first receipt.
    let head: Option<Uuid> = sqlx::query_scalar(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    if let Some(prior) = sqlx::query("SELECT file_id,revision,action,result_revision FROM knowledge_file_acceptances WHERE project_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(project).bind(actor).bind(operation).fetch_optional(&mut **tx).await?
    {
        // The same document under one key is a retry, even when the head it reviewed has
        // since moved (often by this very decision) or the decision adapted its action.
        if prior.get::<Uuid, _>("file_id") != input.file_id {
            return Err(AppError::Conflict("This decision operation recorded another decision.".into()));
        }
        return Ok(json!({"fileId":input.file_id,"action":prior.get::<String, _>("action"),"reviewedRevision":prior.get::<Uuid, _>("revision"),"revision":prior.get::<Option<Uuid>,_>("result_revision"),"replayed":true}));
    }
    let storage = Storage::configured()?;
    // The head moves with every publication in the project. A decision on text that did not
    // change since review applies at the head; one on text that changed names what did.
    let reviewed = input.revision;
    let input = match head {
        Some(head) if head != input.revision => {
            unchanged_since(
                state,
                project,
                input.file_id,
                input.revision,
                head,
                &storage,
            )
            .await?;
            Decide {
                revision: head,
                ..input
            }
        }
        Some(_) => input,
        None => return Err(changed_since_review(input.file_id, None)),
    };
    let snapshot = load_unchecked(state, project, Some(input.revision), &storage).await?;
    let graph = Graph::build(
        snapshot.revision,
        snapshot
            .files
            .iter()
            .map(|f| (f.0, f.1.clone(), f.2.clone()))
            .collect(),
    );
    let node = graph.nodes.get(&input.file_id).ok_or(AppError::NotFound)?;
    let current = node.concept.as_ref().and_then(|c| c.status);
    if right == Right::OwnReference {
        // Anything but reference text needs approve, which this person lacks.
        if current.is_some() {
            return Err(AppError::Forbidden);
        }
        super::own::require_own_reference(
            state,
            project,
            actor,
            node.id,
            input.revision,
            &node.content,
            &storage,
        )
        .await?;
    }
    // A decision adapts to the document's standing instead of refusing it.
    let Some(outcome) = Outcome::of(status, current) else {
        return Ok(
            json!({"fileId":input.file_id,"action":input.action,"reviewedRevision":input.revision,"revision":input.revision,"superseded":[],"supersedes":null,"replayed":false,"unchanged":true}),
        );
    };
    let status = outcome.status;
    let action = match status {
        Status::Accepted => "accept",
        Status::Rejected => "reject",
        _ => "retire",
    };
    let original =
        normalize::repair(&node.path, &node.content).unwrap_or_else(|| node.content.clone());
    let original = match outcome.repair {
        Some(_) => without_lifecycle(&original)?,
        None => original,
    };
    let decided_at = chrono::Utc::now().to_rfc3339();
    let mut fields = if status == Status::Retired {
        vec![
            ("retired_by", text(actor.to_string())),
            ("retired_at", text(decided_at.clone())),
            ("retired_revision", text(input.revision.to_string())),
        ]
    } else {
        vec![
            ("decided_by", text(actor.to_string())),
            ("decided_at", text(decided_at.clone())),
            ("decided_revision", text(input.revision.to_string())),
            ("decided_via", text(channel.as_str().into())),
        ]
    };
    if !input.rationale.trim().is_empty() {
        fields.push(("decision_note", text(input.rationale.trim().to_owned())));
    }
    debug_assert!(
        fields.iter().all(|(key, _)| LIFECYCLE_KEYS.contains(key)),
        "an import must strip every key a decision writes"
    );
    let content = okf::with_lifecycle(&original, status, &fields).map_err(invalid)?;
    let applicability = okf::parse(&content)
        .map(|c| c.applies_to.join(","))
        .unwrap_or_default();
    let mut upserts = vec![(node.id, node.path.clone(), content)];
    let mut superseded = Vec::new();
    // Accepting a pending version writes it into the accepted document it revises: same id,
    // new version. The pending file itself ends superseded by that document.
    let revised = (status == Status::Accepted)
        .then(|| revision_target(&graph, node.id))
        .flatten();
    if status == Status::Accepted
        && revised.is_none()
        && node
            .concept
            .as_ref()
            .is_some_and(|c| c.links.iter().any(|link| link.rel == okf::REVISES))
    {
        return Err(AppError::Conflict("The record this proposal revises is no longer effective. Read the current guidance before accepting a replacement.".into()));
    }
    if let Some(target) = revised {
        let target = &graph.nodes[&target];
        authorize_file(state, &authority, target.id, "approve").await?;
        if reviewed != input.revision {
            unchanged_since(
                state,
                project,
                target.id,
                reviewed,
                input.revision,
                &storage,
            )
            .await?;
        }
        // A reference lesson (a topic proposal, `lesson_topics`) stays reference text.
        let folded = if graph.status(target.id).is_none() {
            without_lifecycle(&as_version_of(&original, target.id)?)?
        } else {
            okf::with_lifecycle(
                &as_version_of(&original, target.id)?,
                Status::Accepted,
                &fields,
            )
            .map_err(invalid)?
        };
        let pending = okf::with_lifecycle(
            &node.content,
            Status::Superseded,
            &[
                ("superseded_by", text(target.id.to_string())),
                ("superseded_at", text(decided_at.clone())),
            ],
        )
        .map_err(invalid)?;
        upserts = vec![
            (target.id, target.path.clone(), folded),
            (node.id, node.path.clone(), pending),
        ];
        // Its receipt also shows on the document it changed (`receipts`).
        superseded.push(target.id);
    }
    if status == Status::Accepted {
        let survivor = revised.unwrap_or(node.id);
        for edge in graph.outgoing(node.id).filter(|e| e.rel == "supersedes") {
            let target = &graph.nodes[&edge.to];
            if target.id == node.id || superseded.contains(&target.id) {
                continue;
            }
            if !matches!(graph.standing(target.id), "accepted" | "reference") {
                continue;
            }
            if revised.is_some_and(|id| graph.status(id).is_none())
                && graph.status(target.id) == Some(Status::Accepted)
            {
                return Err(invalid(
                    "An accepted record needs an accepted replacement. Keep its guidance effective until that replacement is accepted.",
                ));
            }
            authorize_file(state, &authority, target.id, "approve").await?;
            if reviewed != input.revision {
                unchanged_since(
                    state,
                    project,
                    target.id,
                    reviewed,
                    input.revision,
                    &storage,
                )
                .await?;
            }
            let content = okf::with_lifecycle(
                &target.content,
                Status::Superseded,
                &[
                    ("superseded_by", text(survivor.to_string())),
                    ("superseded_at", text(decided_at.clone())),
                ],
            )
            .map_err(invalid)?;
            upserts.push((target.id, target.path.clone(), content));
            superseded.push(target.id);
        }
    }
    let (result, _) = apply_system_tx(
        state,
        tx,
        project,
        actor,
        operation,
        Some(input.revision),
        upserts,
        &storage,
    )
    .await?;
    let previous: Option<Uuid> = superseded.first().copied();
    sqlx::query("INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,previous_revision,applicability,actor_id,operation_id,action,result_revision,rationale,superseded,channel) VALUES($1,$2,$3,$4,$5,NULL,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(Uuid::new_v4()).bind(project).bind(thread).bind(input.file_id).bind(input.revision)
        .bind(&applicability).bind(actor).bind(operation).bind(action).bind(result)
        .bind(input.rationale.trim()).bind(json!(superseded)).bind(channel.as_str()).execute(&mut **tx).await?;
    if let Some(thread) = thread {
        sqlx::query("DELETE FROM knowledge_file_proposals WHERE thread_id=$1 AND file_id=$2")
            .bind(thread)
            .bind(input.file_id)
            .execute(&mut **tx)
            .await?;
    }
    // A decision on a document on a thread shows there, and its followers hear of it: this is
    // how a participant without approve learns the outcome. The named deciders are addressed.
    let on = match thread {
        Some(thread) => Some(thread),
        None => crate::thread_conversation::document_thread(tx, input.file_id).await?,
    };
    if let Some(on) = on {
        let concept = node.concept.as_ref();
        crate::thread_conversation::record(
            tx,
            crate::thread_conversation::Entry {
                org,
                project: Some(project),
                thread: Some(on),
                actor: Some(actor),
                kind: "decision",
                subject: Some(crate::thread_conversation::Subject::Document(input.file_id)),
                addressed: concept
                    .map(|c| c.deciders.iter().filter_map(|id| Uuid::parse_str(id).ok()).collect())
                    .unwrap_or_default(),
                body: Some(input.rationale.trim()).filter(|note| !note.is_empty()),
                data: json!({"action": action, "title": concept.map(|c| c.title.clone()), "revision": result}),
                operation: format!("decision:{project}:{actor}:{operation}"),
            },
        )
        .await?;
        // Deciding is taking part: the decider is among the thread's people and follows it.
        crate::thread_conversation::take_part(
            tx,
            org,
            on,
            actor,
            crate::thread_conversation::Reason::Decided,
        )
        .await?;
    }
    Ok(
        json!({"fileId":input.file_id,"action":action,"reviewedRevision":input.revision,"revision":result,"superseded":superseded,"supersedes":previous,"replayed":false,"repaired":outcome.repair}),
    )
}

/// Refuses a decision when document `file` changed between the `reviewed` revision and the
/// `head`, with a refusal that names its current state: who decided it, or that it changed.
pub(super) async fn unchanged_since(
    state: &AppState,
    project: Uuid,
    file: Uuid,
    reviewed: Uuid,
    head: Uuid,
    storage: &Storage,
) -> AppResult<()> {
    let before = file_unchecked(state, project, reviewed, file, storage).await?;
    let now = file_unchecked(state, project, head, file, storage).await?;
    let (Some((_, before, _)), Some((_, now, _))) = (before, now) else {
        return Err(changed_since_review(file, None));
    };
    if before == now {
        return Ok(());
    }
    let decided = match okf::parse(&now).ok().and_then(|c| c.status) {
        Some(Status::Proposed) | None => None,
        Some(standing) => latest_decision(state, project, file, standing).await?,
    };
    Err(changed_since_review(file, decided))
}

/// Who decided a document, what that left it as, and when.
struct Decided {
    name: String,
    action: String,
    standing: Status,
    at: chrono::DateTime<chrono::Utc>,
}

/// Who last decided `file`, now in `standing`: its newest receipt.
async fn latest_decision(
    state: &AppState,
    project: Uuid,
    file: Uuid,
    standing: Status,
) -> AppResult<Option<Decided>> {
    let row = sqlx::query("SELECT a.action,a.accepted_at,u.name FROM knowledge_file_acceptances a JOIN users u ON u.id=a.actor_id WHERE a.project_id=$1 AND (a.file_id=$2 OR a.superseded ? $2::text) ORDER BY a.accepted_at DESC LIMIT 1")
        .bind(project)
        .bind(file)
        .fetch_optional(&state.pool)
        .await?;
    Ok(row.map(|r| Decided {
        name: r.get("name"),
        action: r.get("action"),
        standing,
        at: r.get("accepted_at"),
    }))
}

/// The refusal for a decision on text that changed after review. With who decided it, it says
/// that nothing more is needed; otherwise it asks for the current text first.
fn changed_since_review(file: Uuid, decided: Option<Decided>) -> AppError {
    let Some(Decided {
        name,
        action,
        standing,
        at,
    }) = decided
    else {
        return AppError::ConflictWithRecovery {
            message: "This document changed after you read it. Read the current version, then decide again.".into(),
            recovery: format!("Nothing changed. Read knowledge/{file} for its current text and revision, tell the person what changed, and decide again with that revision and a new key only if they still want to."),
        };
    };
    let did = match (standing, action.as_str()) {
        (Status::Superseded, _) => "replaced",
        (_, "accept") => "accepted",
        (_, "retire") => "archived",
        _ => "rejected",
    };
    let when = at.format("%-d %b %Y at %H:%M UTC");
    AppError::ConflictWithRecovery {
        message: format!("{name} already {did} this document on {when}. Nothing more is needed."),
        recovery: format!(
            "Nothing changed. Tell the person {name} already {did} this document on {when}, so no decision is needed. Only if they want to change that decision, read knowledge/{file} for its current revision and decide again with a new key."
        ),
    }
}

/// Which document will carry the accepted content in the delivery snapshot.
pub(super) fn revision_target(graph: &super::graph::Graph, file: Uuid) -> Option<Uuid> {
    graph
        .outgoing(file)
        .find(|e| e.rel == okf::REVISES && revisable(graph, e.to))
        .map(|e| e.to)
}

/// Whether a pending version folds into `target` when accepted: an accepted document, or a
/// lesson that is reference text.
fn revisable(graph: &super::graph::Graph, target: Uuid) -> bool {
    match graph.status(target) {
        Some(Status::Accepted) => true,
        None => graph.nodes.get(&target).is_some_and(|n| {
            n.concept
                .as_ref()
                .is_some_and(|c| okf::is_lesson(&okf::effective_kind(&n.path, &c.kind)))
        }),
        _ => false,
    }
}

/// A pending version's text as the next version of `target`: without `revises`, and with
/// `target`'s id where the frontmatter names one.
fn as_version_of(content: &str, target: Uuid) -> AppResult<String> {
    let (mut meta, body) = okf::split(content).map_err(invalid)?;
    if meta.contains_key("id") {
        meta.insert("id".into(), text(target.to_string()));
    }
    if let Some(Yaml::Mapping(ext)) = meta.get_mut(okf::EXTENSION) {
        ext.remove(okf::REVISES);
    }
    okf::compose(&meta, &body).map_err(invalid)
}

/// The member's own human authority for `action` in the grant's project, never the grant's:
/// their unscoped policy, when they hold the action. They are present for every caller but
/// a Signals incident's start (`team_work::start_in_thread`), which accepts its scope in the
/// hand-off member's name as the system's acceptance. Acceptance needs
/// `approve`; a capture needs `edit`, because Chief publishes its proposal as them
/// (`super::publish`). Returns the member's state to act in.
pub(crate) async fn member_may(
    state: &AppState,
    grant: &Grant,
    action: &str,
) -> AppResult<Option<AppState>> {
    let member = crate::member_state(state).await?;
    match member
        .authz
        .check(grant.actor_id, grant.org_id, grant.project_id, action)
        .await
    {
        Ok(()) => Ok(Some(member)),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// A member decides one proposal from their agent host, with their own approve authority, or
/// retires reference text they wrote with their own edit authority.
pub(crate) async fn decide_as_member(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    input: Decide,
    channel: Channel,
) -> AppResult<Value> {
    if let Some(member) = member_may(state, grant, "approve").await? {
        return decide_approved(&member, grant, operation, input, channel).await;
    }
    // Without approve, a person still retires reference text they wrote, under edit.
    if input.action != "retire" {
        return Err(AppError::Forbidden);
    }
    let member = member_may(state, grant, "edit")
        .await?
        .ok_or(AppError::Forbidden)?;
    let mut tx = member.pool.begin().await?;
    let scope = Scope {
        actor: grant.actor_id,
        org: grant.org_id,
        project: grant.project_id,
        thread: None,
    };
    let file_id = input.file_id;
    let action = input.action.clone();
    let rationale = input.rationale.clone();
    let result = record_tx(
        &member,
        &mut tx,
        scope,
        operation,
        input,
        channel,
        Right::OwnReference,
    )
    .await?;
    tx.commit().await?;
    crate::chat::unfurl::mark_dirty(&member.pool, "knowledge", file_id).await;
    crate::chat::alignment::on_proposal_decided(
        &member.pool,
        grant.org_id,
        grant.project_id,
        file_id,
        Some(grant.actor_id),
        &action,
        &rationale,
    )
    .await;
    Ok(result)
}

/// Discovery records an explicit decision by its requesting member, using the
/// same exact-revision and member-approval boundary as a client decision.
pub(super) async fn decide_native(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    authority: &Authority<'_>,
    args: &Value,
) -> AppResult<Value> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Request {
        operation_id: String,
        id: Uuid,
        revision: Uuid,
        action: String,
        rationale: String,
    }
    let request: Request = serde_json::from_value(args.clone())
        .map_err(|_| invalid("Provide operationId, id, revision, action and rationale."))?;
    if request.operation_id.trim().is_empty() || request.operation_id.len() > 200 {
        return Err(invalid(
            "Provide a stable operationId of at most 200 bytes.",
        ));
    }
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    if context.actor_id != context.initiating_actor_id
        || !context.audience.contains(&context.actor_id)
        || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM team_work WHERE conversation_id=$1)",
        )
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?
    {
        return Err(AppError::Forbidden);
    }
    // Keep the connection and whole-audience read boundaries before using the
    // person's own approval authority. A connection never grants approval.
    authorize(state, authority, "read").await?;
    authorize_file(state, authority, request.id, "read").await?;
    let member = crate::member_state(state).await?;
    let mut tx = member.pool.begin().await?;
    crate::intelligence::knowledge::guard(
        &member,
        &mut tx,
        context,
        authority.project_id,
        "approve",
        true,
    )
    .await?;
    let operation = format!("native-decision:{conversation}:{}", request.operation_id);
    let file_id = request.id;
    let action = request.action.clone();
    let rationale = request.rationale.clone();
    let result = decide_tx(
        &member,
        &mut tx,
        context.actor_id,
        context.organization_id,
        authority.project_id,
        None,
        &operation,
        Decide {
            file_id: request.id,
            revision: request.revision,
            action: request.action,
            rationale: request.rationale,
        },
        Channel::Studio,
    )
    .await?;
    tx.commit().await?;
    crate::chat::unfurl::mark_dirty(&member.pool, "knowledge", file_id).await;
    crate::chat::alignment::on_proposal_decided(
        &member.pool,
        context.organization_id,
        authority.project_id,
        file_id,
        Some(context.actor_id),
        &action,
        &rationale,
    )
    .await;
    Ok(result)
}

/// One decision in its own transaction by a member whose approve authority
/// [`member_may`] confirmed; `member` is the state it returned.
pub(crate) async fn decide_approved(
    member: &AppState,
    grant: &Grant,
    operation: &str,
    input: Decide,
    channel: Channel,
) -> AppResult<Value> {
    let file_id = input.file_id;
    let action = input.action.clone();
    let rationale = input.rationale.clone();
    let mut tx = member.pool.begin().await?;
    let result = decide_tx(
        member,
        &mut tx,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        None,
        operation,
        input,
        channel,
    )
    .await?;
    tx.commit().await?;
    crate::chat::unfurl::mark_dirty(&member.pool, "knowledge", file_id).await;
    crate::chat::alignment::on_proposal_decided(
        &member.pool,
        grant.org_id,
        grant.project_id,
        file_id,
        Some(grant.actor_id),
        &action,
        &rationale,
    )
    .await;
    Ok(result)
}

/// The principal on automatic vocabulary receipts. It cannot sign in.
pub(crate) const SYSTEM_VOCABULARY: Uuid = Uuid::from_u128(0x5b5f0000_0000_4000_8000_00000000000a);

/// System's acceptance of verified vocabulary changes (ADR 0012): the files are
/// published accepted (or retired) by System vocabulary, each with an acceptance
/// receipt, in the caller's transaction. Only `type: term` files are admitted, so rules
/// (decisions, methods, lessons) keep human acceptance. `expected` refuses the change
/// when the head moved since the change was verified.
pub(crate) async fn system_accept_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    operation: &str,
    expected: Option<Uuid>,
    upserts: Vec<(Uuid, String, String)>,
    note: &str,
) -> AppResult<Uuid> {
    let mut receipts = Vec::with_capacity(upserts.len());
    for (id, _, content) in &upserts {
        let concept = okf::parse(content).map_err(invalid)?;
        if !okf::is_term(&concept.kind) {
            return Err(AppError::Forbidden);
        }
        let action = match concept.status {
            Some(Status::Accepted) => "accept",
            Some(Status::Retired) => "retire",
            _ => {
                return Err(invalid(
                    "System vocabulary writes accepted or retired terms only.",
                ));
            }
        };
        receipts.push((*id, action, concept.applies_to.join(",")));
    }
    // The principal exists from the first automatic acceptance on. It is never created
    // by a migration: an installation with any user is no longer a fresh install.
    sqlx::query("INSERT INTO users(id,name,active) VALUES($1,'System vocabulary',false) ON CONFLICT(id) DO NOTHING")
        .bind(SYSTEM_VOCABULARY)
        .execute(&mut **tx)
        .await?;
    let storage = Storage::configured()?;
    let (result, replayed) = apply_system_tx(
        state,
        tx,
        project,
        SYSTEM_VOCABULARY,
        operation,
        expected,
        upserts,
        &storage,
    )
    .await?;
    if replayed {
        return Ok(result);
    }
    let reviewed = expected.unwrap_or(result);
    for (file, action, applicability) in receipts {
        sqlx::query("INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,previous_revision,applicability,actor_id,operation_id,action,result_revision,rationale,superseded,channel) VALUES($1,$2,NULL,$3,$4,$5,$6,$7,$8,$9,$10,$11,'[]',$12)")
            .bind(Uuid::new_v4()).bind(project).bind(file).bind(reviewed).bind(expected)
            .bind(&applicability).bind(SYSTEM_VOCABULARY).bind(format!("{operation}:{file}"))
            .bind(action).bind(result).bind(note).bind(Channel::System.as_str()).execute(&mut **tx).await?;
    }
    Ok(result)
}

async fn thread_project(
    conn: &mut Transaction<'_, Postgres>,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Uuid> {
    sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread'",
    )
    .bind(thread)
    .bind(org)
    .fetch_one(&mut **conn)
    .await?
    .ok_or_else(|| invalid("Knowledge decisions belong to a project thread."))
}

/// Thread command `accept_knowledge`: the authenticated human decides from a thread.
pub(crate) async fn accept(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    operation: &str,
    args: &Value,
) -> AppResult<()> {
    let input: Decide = serde_json::from_value(args.clone())
        .map_err(|_| invalid("Provide fileId, the reviewed revision and accept or reject."))?;
    let project = thread_project(tx, org, thread).await?;
    decide_tx(
        state,
        tx,
        actor,
        org,
        project,
        Some(thread),
        operation,
        input,
        Channel::Studio,
    )
    .await?;
    Ok(())
}

/// Accepted records at a revision (head by default), derived from the files.
pub(crate) async fn current(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    applies_to: Option<&str>,
) -> AppResult<Value> {
    let Some(head) = head(state, project).await? else {
        return Ok(json!([]));
    };
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let graph = retrieval::graph_at(state, &authority, Some(head), &Storage::configured()?).await?;
    Ok(json!(
        graph
            .nodes
            .values()
            .filter(|n| graph.status(n.id) == Some(Status::Accepted))
            .filter(
                |n| applies_to.is_none_or(|a| n.concept.as_ref().is_some_and(|c| c
                    .applies_to
                    .iter()
                    .any(|x| super::selection::normalize(x) == super::selection::normalize(a))))
            )
            .map(|n| {
                let mut summary = graph.summary(n.id);
                summary["fileId"] = json!(n.id);
                summary
            })
            .collect::<Vec<_>>()
    ))
}

/// Authority receipts for one file, newest first.
pub(crate) async fn receipts(state: &AppState, project: Uuid, file: Uuid) -> AppResult<Value> {
    let rows = sqlx::query("SELECT a.id,a.action,a.revision,a.result_revision,a.rationale,a.superseded,a.accepted_at,a.actor_id,a.channel,u.name FROM knowledge_file_acceptances a JOIN users u ON u.id=a.actor_id WHERE a.project_id=$1 AND (a.file_id=$2 OR a.superseded ? $2::text) ORDER BY a.accepted_at DESC LIMIT 50")
        .bind(project).bind(file).fetch_all(&state.pool).await?;
    Ok(json!(rows.iter().map(|r| json!({"id":r.get::<Uuid,_>("id"),"action":r.get::<String,_>("action"),"reviewedRevision":r.get::<Uuid,_>("revision"),"revision":r.get::<Option<Uuid>,_>("result_revision"),"rationale":r.get::<String,_>("rationale"),"superseded":r.get::<Value,_>("superseded"),"at":r.get::<chrono::DateTime<chrono::Utc>,_>("accepted_at"),"actorId":r.get::<Uuid,_>("actor_id"),"actor":r.get::<String,_>("name"),"channel":r.get::<Option<String>,_>("channel")})).collect::<Vec<_>>()))
}

/// Latest direct authority receipt for each file in `files` (excluding receipts that only
/// mention a file as superseded). Uses `knowledge_file_acceptances_file` in one query.
pub(crate) async fn latest_direct_receipts(
    state: &AppState,
    project: Uuid,
    files: &[Uuid],
) -> AppResult<HashMap<Uuid, Value>> {
    if files.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(
        "SELECT DISTINCT ON (a.file_id) a.file_id,a.id,a.action,a.revision,a.result_revision,a.rationale,a.superseded,a.accepted_at,a.actor_id,a.channel,u.name FROM knowledge_file_acceptances a JOIN users u ON u.id=a.actor_id WHERE a.project_id=$1 AND a.file_id=ANY($2) AND NOT (a.superseded ? a.file_id::text) ORDER BY a.file_id,a.accepted_at DESC",
    )
    .bind(project)
    .bind(files)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let file_id: Uuid = r.get("file_id");
            let receipt = json!({
                "id": r.get::<Uuid, _>("id"),
                "action": r.get::<String, _>("action"),
                "reviewedRevision": r.get::<Uuid, _>("revision"),
                "revision": r.get::<Option<Uuid>, _>("result_revision"),
                "rationale": r.get::<String, _>("rationale"),
                "superseded": r.get::<Value, _>("superseded"),
                "at": r.get::<chrono::DateTime<chrono::Utc>, _>("accepted_at"),
                "actorId": r.get::<Uuid, _>("actor_id"),
                "actor": r.get::<String, _>("name"),
                "channel": r.get::<Option<String>, _>("channel"),
            });
            (file_id, receipt)
        })
        .collect())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Propose {
    file_id: Uuid,
    revision: Uuid,
}

/// SQL over a `knowledge_file_proposals p` row: a person decided its file after it was
/// proposed. A decision made away from the thread (the Knowledge page, an agent's MCP decision)
/// keeps the row and is recorded at the revision the person read, which may be newer.
pub(crate) const PROPOSAL_DECIDED: &str = "EXISTS(SELECT 1 FROM knowledge_file_acceptances a WHERE a.project_id=p.project_id AND a.file_id=p.file_id AND a.accepted_at>=(SELECT min(f.created_at) FROM knowledge_file_publications f WHERE f.project_id=p.project_id AND f.revision=p.revision))";

/// An agent can bring an exact proposed file to a thread for human review.
pub(crate) async fn propose(
    state: &AppState,
    conn: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    args: &Value,
) -> AppResult<()> {
    let input: Propose = serde_json::from_value(args.clone())
        .map_err(|_| invalid("Provide the proposed fileId and its published revision."))?;
    let project = thread_project(conn, org, thread).await?;
    state
        .authz
        .check_in_tx(conn, actor, org, project, "read")
        .await?;
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    authorize_file(state, &authority, input.file_id, "read").await?;
    let snapshot = load_unchecked(
        state,
        project,
        Some(input.revision),
        &Storage::configured()?,
    )
    .await?;
    let file = snapshot
        .files
        .iter()
        .find(|f| f.0 == input.file_id)
        .ok_or(AppError::NotFound)?;
    let concept = okf::parse(&file.2).map_err(invalid)?;
    match concept.status {
        Some(Status::Proposed) => {
            insert_proposal(
                conn,
                &authority,
                thread,
                input.file_id,
                input.revision,
                &concept,
            )
            .await
        }
        // Reference knowledge (a lesson, a result, a note) has no decision to wait for: it goes
        // on the thread as one of its artifacts, as a member's published lesson does.
        None => {
            let first = super::thread::first_publication(state, project, input.file_id).await?;
            super::thread::put_on_thread(
                conn,
                &authority,
                thread,
                super::thread::Placed {
                    file: input.file_id,
                    path: &file.1,
                    head: input.revision,
                    concept: &concept,
                    sha256: file.3.sha256(),
                    first: first.as_ref(),
                    announce: true,
                },
            )
            .await
            .map(|_| ())
        }
        Some(_) => Err(AppError::Conflict(
            "Only a proposed record can be brought for review.".into(),
        )),
    }
}

/// Brings a scope drafted from `grant`'s member's own request to its thread for a decision,
/// naming `deciders`, who hear of it. They are named on the proposal only, not in the file, so
/// a replay of the request drafts the same content.
pub(crate) async fn propose_drafted(
    state: &AppState,
    grant: &Grant,
    thread: Uuid,
    file: Uuid,
    revision: Uuid,
    deciders: &[Uuid],
) -> AppResult<()> {
    let snapshot = load_unchecked(
        state,
        grant.project_id,
        Some(revision),
        &Storage::configured()?,
    )
    .await?;
    let content = snapshot
        .files
        .iter()
        .find(|f| f.0 == file)
        .ok_or(AppError::NotFound)?;
    let mut concept = okf::parse(&content.2).map_err(invalid)?;
    concept.deciders = deciders.iter().map(Uuid::to_string).collect();
    let mut tx = state.pool.begin().await?;
    insert_proposal(
        &mut tx,
        &Authority::from(grant),
        thread,
        file,
        revision,
        &concept,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Brings proposed file `file` at `revision` to `thread` for its decision, as `actor` in `org`.
pub(super) async fn insert_proposal(
    conn: &mut Transaction<'_, Postgres>,
    authority: &Authority<'_>,
    thread: Uuid,
    file: Uuid,
    revision: Uuid,
    concept: &okf::Concept,
) -> AppResult<()> {
    let (org, actor, project) = (authority.org_id, authority.actor_id, authority.project_id);
    let mut data =
        json!({"title": concept.title, "revision": revision, "deciders": concept.deciders});
    if let Some(connection) = authority.connection() {
        data["connection"] = json!(connection);
    }
    sqlx::query("INSERT INTO knowledge_file_proposals(thread_id,file_id,revision,project_id,expected_accepted_revision,applicability) VALUES($1,$2,$3,$4,NULL,$5) ON CONFLICT(thread_id,file_id) DO UPDATE SET revision=excluded.revision,applicability=excluded.applicability")
        .bind(thread).bind(file).bind(revision).bind(project).bind(concept.applies_to.join(",")).execute(&mut **conn).await?;
    // The proposal shows on the thread with who brought it and who it waits on; its named
    // deciders hear of it and follow the thread, whether or not they may approve.
    let deciders: Vec<Uuid> = concept
        .deciders
        .iter()
        .filter_map(|id| Uuid::parse_str(id).ok())
        .collect();
    use crate::thread_conversation::{self as conversation, Reason, Subject};
    conversation::record(
        conn,
        conversation::Entry {
            org,
            project: Some(project),
            thread: Some(thread),
            actor: Some(actor),
            kind: "proposal",
            subject: Some(Subject::Document(file)),
            addressed: deciders.clone(),
            body: None,
            data,
            operation: format!("proposal:{thread}:{file}"),
        },
    )
    .await?;
    conversation::subscribe(conn, org, thread, &deciders, Reason::Decider).await?;
    conversation::subscribe(conn, org, thread, &[actor], Reason::Posted).await?;
    Ok(())
}

pub(crate) async fn proposals(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Value> {
    use futures::stream::{self, StreamExt, TryStreamExt};
    use std::collections::{BTreeSet, HashSet};
    use std::sync::Arc;

    let rows = sqlx::query(
        "SELECT project_id,file_id,revision,applicability FROM knowledge_file_proposals WHERE thread_id=$1 ORDER BY file_id LIMIT 128",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    if rows.is_empty() {
        return Ok(json!([]));
    }

    struct ProposalRow {
        project: Uuid,
        file_id: Uuid,
        revision: Uuid,
        applicability: String,
    }

    let mut parsed_rows = Vec::with_capacity(rows.len());
    let mut project_order: Vec<Uuid> = Vec::new();
    let mut project_file_ids: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for row in rows {
        let project: Uuid = row.get("project_id");
        let file_id: Uuid = row.get("file_id");
        let revision: Uuid = row.get("revision");
        let applicability: String = row.get("applicability");
        if !project_file_ids.contains_key(&project) {
            project_order.push(project);
        }
        project_file_ids.entry(project).or_default().push(file_id);
        parsed_rows.push(ProposalRow {
            project,
            file_id,
            revision,
            applicability,
        });
    }

    // Check project-level read authority and batch governed file authz once per distinct project.
    let mut allowed_by_project: HashMap<Uuid, BTreeSet<Uuid>> =
        HashMap::with_capacity(project_order.len());
    for &project in &project_order {
        let ids = project_file_ids.remove(&project).unwrap_or_default();
        let authority = Authority {
            actor_id: actor,
            org_id: org,
            project_id: project,
            grant: None,
            native: None,
        };
        let allowed = authorized_files(state, &authority, ids, "read").await?;
        allowed_by_project.insert(project, allowed);
    }

    let surviving: Vec<ProposalRow> = parsed_rows
        .into_iter()
        .filter(|row| {
            allowed_by_project
                .get(&row.project)
                .is_some_and(|allowed| allowed.contains(&row.file_id))
        })
        .collect();
    if surviving.is_empty() {
        return Ok(json!([]));
    }

    let storage = Storage::configured()?;
    let mut surviving_projects: Vec<Uuid> = Vec::new();
    let mut seen_projects: HashSet<Uuid> = HashSet::new();
    for row in &surviving {
        if seen_projects.insert(row.project) {
            surviving_projects.push(row.project);
        }
    }

    let mut project_heads: HashMap<Uuid, Option<Uuid>> =
        HashMap::with_capacity(surviving_projects.len());
    let mut head_graphs: HashMap<Uuid, Arc<Graph>> =
        HashMap::with_capacity(surviving_projects.len());
    for &project in &surviving_projects {
        let project_head = head(state, project).await?;
        if let Some(head_rev) = project_head {
            let graph =
                retrieval::published_graph(state, project, Some(head_rev), &storage).await?;
            head_graphs.insert(project, graph);
        }
        project_heads.insert(project, project_head);
    }

    // Deduplicate historical (project, revision) manifests and fetch concurrently.
    let mut historical_revisions: Vec<(Uuid, Uuid)> = Vec::new();
    let mut seen_revisions: HashSet<(Uuid, Uuid)> = HashSet::new();
    for row in &surviving {
        let is_head = project_heads.get(&row.project).copied().flatten() == Some(row.revision);
        if !is_head && seen_revisions.insert((row.project, row.revision)) {
            historical_revisions.push((row.project, row.revision));
        }
    }

    let storage_ref = &storage;
    let manifests: HashMap<(Uuid, Uuid), Manifest> = stream::iter(historical_revisions)
        .map(|(project, revision)| async move {
            let (_, manifest) = manifest_at(state, project, Some(revision), storage_ref).await?;
            Ok::<_, AppError>(((project, revision), manifest))
        })
        .buffer_unordered(8)
        .try_collect()
        .await?;

    // Resolve historical object references and read their bodies concurrently.
    let mut historical_reads: Vec<(usize, String, ObjectRef)> = Vec::new();
    for (idx, row) in surviving.iter().enumerate() {
        let is_head = project_heads.get(&row.project).copied().flatten() == Some(row.revision);
        if !is_head
            && let Some(manifest) = manifests.get(&(row.project, row.revision))
            && let Some(found) = manifest.files.iter().find(|f| f.id == row.file_id)
        {
            historical_reads.push((idx, found.path.clone(), found.object.clone()));
        }
    }
    let historical_bodies: HashMap<usize, (String, String)> = stream::iter(historical_reads)
        .map(|(idx, path, object)| async move {
            let bytes = storage_ref.read(&object).await?;
            let content = String::from_utf8(bytes).map_err(anyhow::Error::from)?;
            Ok::<_, AppError>((idx, (path, content)))
        })
        .buffer_unordered(8)
        .try_collect()
        .await?;

    struct ResolvedProposal {
        project: Uuid,
        file_id: Uuid,
        revision: Uuid,
        applicability: String,
        path: String,
        content: String,
        head: Option<Uuid>,
        decidable: Option<Uuid>,
    }

    let mut resolved = Vec::with_capacity(surviving.len());
    let mut times_requests: HashMap<Uuid, (Vec<Uuid>, Vec<Uuid>)> = HashMap::new();
    for (idx, row) in surviving.into_iter().enumerate() {
        let project_head = project_heads.get(&row.project).copied().flatten();
        let is_head = project_head == Some(row.revision);
        let (path, content, decidable) = if is_head {
            let Some(node) = head_graphs
                .get(&row.project)
                .and_then(|graph| graph.nodes.get(&row.file_id))
            else {
                continue;
            };
            // Reference knowledge brought here has no decision to wait for: it is the thread's
            // artifact (`thread::place_reference_proposals` moves an older one there).
            if node
                .concept
                .as_ref()
                .is_some_and(|concept| concept.status.is_none())
            {
                continue;
            }
            (node.path.clone(), node.content.clone(), project_head)
        } else {
            let Some((path, content)) = historical_bodies.get(&idx).cloned() else {
                continue;
            };
            if okf::parse(&content).is_ok_and(|concept| concept.status.is_none()) {
                continue;
            }
            // Knowledge published after the proposal moves the head without touching its file, as a
            // local session's later lesson does: it is still decided here, at the head (a decision
            // is taken at the current head), and `proposedRevision` keeps where it was brought.
            let decidable = match (project_head, head_graphs.get(&row.project)) {
                (Some(head_rev), Some(graph)) => graph
                    .nodes
                    .get(&row.file_id)
                    .filter(|node| node.content == content)
                    .map(|_| head_rev),
                _ => None,
            };
            (path, content, decidable)
        };
        let entry = times_requests.entry(row.project).or_default();
        entry.0.push(row.file_id);
        entry.1.push(row.revision);
        resolved.push(ResolvedProposal {
            project: row.project,
            file_id: row.file_id,
            revision: row.revision,
            applicability: row.applicability,
            path,
            content,
            head: project_head,
            decidable,
        });
    }
    if resolved.is_empty() {
        return Ok(json!([]));
    }

    // When each proposal was published, and when and by whom it was accepted, batched per project.
    type At = Option<chrono::DateTime<chrono::Utc>>;
    #[derive(Clone, Default)]
    struct ProposalTimes {
        proposed_at: At,
        accepted_at: At,
        accepted_by: Option<String>,
    }
    let mut times_by_key: HashMap<(Uuid, Uuid, Uuid), ProposalTimes> =
        HashMap::with_capacity(resolved.len());
    for (project, (file_ids, revisions)) in times_requests {
        let time_rows = sqlx::query(
            "SELECT req.file_id,req.revision,(SELECT created_at FROM knowledge_file_publications WHERE project_id=$1 AND revision=req.revision ORDER BY created_at LIMIT 1) AS proposed_at,a.accepted_at,u.name AS accepted_by FROM unnest($2::uuid[], $3::uuid[]) AS req(file_id, revision) LEFT JOIN LATERAL (SELECT accepted_at,actor_id FROM knowledge_file_acceptances WHERE project_id=$1 AND file_id=req.file_id AND action='accept' AND (revision=req.revision OR accepted_at>=(SELECT min(created_at) FROM knowledge_file_publications WHERE project_id=$1 AND revision=req.revision)) ORDER BY accepted_at DESC LIMIT 1) a ON true LEFT JOIN users u ON u.id=a.actor_id",
        )
        .bind(project)
        .bind(&file_ids)
        .bind(&revisions)
        .fetch_all(&state.pool)
        .await?;
        for time_row in time_rows {
            let file_id: Uuid = time_row.get("file_id");
            let revision: Uuid = time_row.get("revision");
            times_by_key.insert(
                (project, file_id, revision),
                ProposalTimes {
                    proposed_at: time_row.get::<At, _>("proposed_at"),
                    accepted_at: time_row.get::<At, _>("accepted_at"),
                    accepted_by: time_row.get::<Option<String>, _>("accepted_by"),
                },
            );
        }
    }

    let proposals: Vec<Value> = resolved
        .into_iter()
        .map(|item| {
            let times = times_by_key
                .get(&(item.project, item.file_id, item.revision))
                .cloned()
                .unwrap_or_default();
            json!({
                "fileId": item.file_id,
                "revision": item.decidable.unwrap_or(item.revision),
                "proposedRevision": item.revision,
                "current": item.decidable.is_some(),
                "headRevision": item.head,
                "applicability": item.applicability,
                "file": {"id": item.file_id, "path": item.path, "content": item.content},
                "proposedAt": times.proposed_at,
                "acceptedAt": times.accepted_at,
                "acceptedBy": times.accepted_by,
            })
        })
        .collect();
    Ok(json!(proposals))
}

#[cfg(test)]
mod outcome_tests {
    use super::*;

    #[test]
    fn a_decision_adapts_to_the_documents_standing() {
        use Status::*;
        let of = |requested, current| {
            Outcome::of(requested, current).map(|o| (o.status, o.repair.is_some()))
        };
        assert_eq!(of(Accepted, Some(Proposed)), Some((Accepted, false)));
        assert_eq!(of(Accepted, None), Some((Accepted, true)));
        assert_eq!(of(Accepted, Some(Rejected)), Some((Accepted, true)));
        assert_eq!(of(Accepted, Some(Accepted)), None);
        assert_eq!(of(Rejected, Some(Accepted)), Some((Retired, false)));
        assert_eq!(of(Retired, Some(Proposed)), Some((Rejected, false)));
        assert_eq!(of(Rejected, Some(Rejected)), None);
        assert_eq!(of(Retired, None), Some((Retired, true)));
        assert_eq!(of(Rejected, None), Some((Rejected, true)));
        assert_eq!(
            Outcome::of(Retired, None).unwrap().repair,
            Some("retired reference text")
        );
    }

    #[test]
    fn names_a_decision_in_plain_words() {
        assert_eq!(action_named(" Accept."), Some("accept"));
        assert_eq!(action_named("approve"), Some("accept"));
        assert_eq!(action_named("decline"), Some("reject"));
        assert_eq!(action_named("withdraw"), Some("retire"));
        assert_eq!(action_named("maybe"), None);
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema (and in-process S3 mock if SYSTEM_KNOWLEDGE_S3_ENDPOINT is unset)"]
    async fn postgres_proposals_batching_filters_restricted_reference_and_preserves_order()
    -> anyhow::Result<()> {
        let _mock_s3 = if std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").is_err() {
            use axum::{
                Router,
                body::Bytes,
                extract::{Path, Query, State},
                http::{HeaderMap, StatusCode},
                routing::put,
            };
            use std::sync::{
                Arc, Mutex,
                atomic::{AtomicU64, Ordering},
            };

            type Store = Arc<(Mutex<HashMap<(String, String), Bytes>>, AtomicU64)>;
            let store: Store = Arc::new((Mutex::new(HashMap::new()), AtomicU64::new(1)));

            async fn put_obj(
                State(store): State<Store>,
                Path(key): Path<String>,
                body: Bytes,
            ) -> (StatusCode, HeaderMap) {
                let ver = format!("v{}", store.1.fetch_add(1, Ordering::SeqCst));
                store.0.lock().unwrap().insert((key, ver.clone()), body);
                let mut headers = HeaderMap::new();
                headers.insert("x-amz-version-id", ver.parse().unwrap());
                headers.insert("etag", "\"mock\"".parse().unwrap());
                (StatusCode::OK, headers)
            }

            async fn get_obj(
                State(store): State<Store>,
                Path(key): Path<String>,
                Query(q): Query<HashMap<String, String>>,
            ) -> Result<(StatusCode, HeaderMap, Bytes), StatusCode> {
                let ver = q.get("versionId").cloned().unwrap_or_default();
                let bytes = store
                    .0
                    .lock()
                    .unwrap()
                    .get(&(key, ver.clone()))
                    .cloned()
                    .ok_or(StatusCode::NOT_FOUND)?;
                let mut headers = HeaderMap::new();
                headers.insert("x-amz-version-id", ver.parse().unwrap());
                headers.insert("etag", "\"mock\"".parse().unwrap());
                Ok((StatusCode::OK, headers, bytes))
            }

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let app = Router::new()
                .route("/{*key}", put(put_obj).get(get_obj))
                .with_state(store);
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            // SAFETY: test-only single-test setup before `Storage::configured()`.
            unsafe {
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", format!("http://{addr}"));
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_REGION", "us-east-1");
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test");
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test");
            }
            Some(handle)
        } else {
            None
        };
        let result = studio_db::test_util::isolated("proposals_batching", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;

            let member = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'member-prop@test.local','Member Prop')")
                .bind(member)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
                .bind(org)
                .bind(member)
                .execute(&pool)
                .await?;

            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Proposals Batch','proposals-batch')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
            {
                let mut tx = pool.begin().await?;
                crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;
                sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
                    .bind(Uuid::new_v4())
                    .bind(org)
                    .bind(project)
                    .bind(member)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
            }

            let thread = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(thread)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Proposals Test','Brief','discovery')")
                .bind(thread)
                .execute(&pool)
                .await?;

            // Private thread for a restricted governed proposal document.
            let private_thread = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
                .bind(private_thread)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
            {
                let mut tx = pool.begin().await?;
                state
                    .authz
                    .grant_owner_in_tx(&mut tx, org, private_thread, owner)
                    .await?;
                tx.commit().await?;
            }

            let storage = Storage::configured()?;

            // Pick deterministic sorted UUIDs so we can assert exact `ORDER BY file_id`.
            let mut ids = [
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
            ];
            ids.sort();
            let [id_hist_unchanged, id_hist_changed, id_restricted, id_reference, id_head_match] =
                ids;

            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
                .bind(id_restricted)
                .bind(org)
                .bind(project)
                .bind(private_thread)
                .bind(owner)
                .bind(json!({"format":"okf","fileId":id_restricted,"projectId":project}))
                .execute(&pool)
                .await?;

            let body_hist_unchanged = "---\ntype: Decision\ntitle: \"Historical Unchanged\"\nsupabuild:\n  status: proposed\n---\nStill identical at head.\n";
            let body_hist_changed_v1 = "---\ntype: Decision\ntitle: \"Historical Changed\"\nsupabuild:\n  status: proposed\n---\nOld version v1.\n";
            let body_hist_changed_v2 = "---\ntype: Decision\ntitle: \"Historical Changed\"\nsupabuild:\n  status: proposed\n---\nUpdated version v2.\n";
            let body_restricted = "---\ntype: Decision\ntitle: \"Restricted Decision\"\nsupabuild:\n  status: proposed\n---\nPrivate decision body.\n";
            let body_reference = "---\ntype: Document\ntitle: \"Reference Artifact\"\n---\nNo status means reference.\n";
            let body_head_match = "---\ntype: Decision\ntitle: \"Head Matching\"\nsupabuild:\n  status: proposed\n---\nPublished at head.\n";

            // Revision 1: publishes the historical proposals + restricted + reference.
            let rev1 = apply_system(
                &state,
                project,
                owner,
                "prop-batch-rev1",
                vec![
                    (id_hist_unchanged, "decisions/hist-unchanged.md".into(), body_hist_unchanged.into()),
                    (id_hist_changed, "decisions/hist-changed.md".into(), body_hist_changed_v1.into()),
                    (id_restricted, "decisions/restricted.md".into(), body_restricted.into()),
                    (id_reference, "docs/reference.md".into(), body_reference.into()),
                ],
                &storage,
            )
            .await?;

            // Revision 2 (head): updates `id_hist_changed` and adds `id_head_match`, keeping `id_hist_unchanged` identical.
            let rev2 = apply_system(
                &state,
                project,
                owner,
                "prop-batch-rev2",
                vec![
                    (id_hist_changed, "decisions/hist-changed.md".into(), body_hist_changed_v2.into()),
                    (id_head_match, "decisions/head-match.md".into(), body_head_match.into()),
                ],
                &storage,
            )
            .await?;

            // Insert all 5 proposals on `thread` (plus one missing file_id to verify missing-file filtering).
            let id_missing = Uuid::new_v4();
            for (file_id, revision, applicability) in [
                (id_hist_unchanged, rev1, "project"),
                (id_hist_changed, rev1, "project"),
                (id_restricted, rev1, "project"),
                (id_reference, rev1, "project"),
                (id_head_match, rev2, "org"),
                (id_missing, rev2, "project"),
            ] {
                sqlx::query("INSERT INTO knowledge_file_proposals(project_id,thread_id,file_id,revision,applicability) VALUES($1,$2,$3,$4,$5)")
                    .bind(project)
                    .bind(thread)
                    .bind(file_id)
                    .bind(revision)
                    .bind(applicability)
                    .execute(&pool)
                    .await?;
            }

            // Record an acceptance receipt for `id_head_match` so `acceptedAt`/`acceptedBy` are populated.
            sqlx::query("INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,applicability,actor_id,operation_id,action,channel,rationale) VALUES($1,$2,$3,$4,$5,'org',$6,'op-accept-1','accept','studio','LGTM')")
                .bind(Uuid::new_v4())
                .bind(project)
                .bind(thread)
                .bind(id_head_match)
                .bind(rev2)
                .bind(owner)
                .execute(&pool)
                .await?;

            // Owner sees 4 proposals (excludes reference doc & missing file) in exact `ORDER BY file_id` order.
            let owner_val = proposals(&state, owner, org, thread).await?;
            let owner_arr = owner_val.as_array().expect("proposals array");
            let owner_ids: Vec<Uuid> = owner_arr
                .iter()
                .map(|p| serde_json::from_value(p["fileId"].clone()).unwrap())
                .collect();
            assert_eq!(
                owner_ids,
                vec![id_hist_unchanged, id_hist_changed, id_restricted, id_head_match]
            );

            // Historical unchanged: decidable at head (`current: true`, `revision == rev2`, `proposedRevision == rev1`).
            assert_eq!(owner_arr[0]["current"], json!(true));
            assert_eq!(owner_arr[0]["revision"], json!(rev2));
            assert_eq!(owner_arr[0]["proposedRevision"], json!(rev1));
            assert_eq!(owner_arr[0]["headRevision"], json!(rev2));
            assert!(owner_arr[0]["proposedAt"].is_string());

            // Historical changed: NOT decidable at head (`current: false`, `revision == rev1`).
            assert_eq!(owner_arr[1]["current"], json!(false));
            assert_eq!(owner_arr[1]["revision"], json!(rev1));
            assert_eq!(owner_arr[1]["proposedRevision"], json!(rev1));
            assert_eq!(owner_arr[1]["file"]["content"], json!(body_hist_changed_v1));

            // Head-matching proposal: `current: true`, `applicability: "org"`, has acceptance receipt.
            assert_eq!(owner_arr[3]["current"], json!(true));
            assert_eq!(owner_arr[3]["revision"], json!(rev2));
            assert_eq!(owner_arr[3]["applicability"], json!("org"));
            assert!(owner_arr[3]["acceptedAt"].is_string());
            assert!(owner_arr[3]["acceptedBy"].is_string());

            // Member sees 3 proposals: restricted doc is filtered out, order preserved.
            let member_val = proposals(&state, member, org, thread).await?;
            let member_arr = member_val.as_array().expect("member proposals array");
            let member_ids: Vec<Uuid> = member_arr
                .iter()
                .map(|p| serde_json::from_value(p["fileId"].clone()).unwrap())
                .collect();
            assert_eq!(
                member_ids,
                vec![id_hist_unchanged, id_hist_changed, id_head_match]
            );

            Ok(())
        })
        .await;
        if let Some(handle) = _mock_s3 {
            handle.abort();
        }
        result
    }
}
