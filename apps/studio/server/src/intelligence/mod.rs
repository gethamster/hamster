//! Studio-owned intelligence records and the scoped native harness adapter.
mod ancestry;
pub mod broker;
pub mod budgets;
pub mod channels;
pub mod coordination;
pub mod events;
pub mod external_native;
pub mod goals;
pub mod guidance;
pub mod knowledge;
pub mod memory;
pub mod organization;
pub mod outbound_connections;
pub mod outreach;
pub mod presentation;
pub(crate) mod projects;
mod projects_records;
#[cfg(test)]
mod projects_records_smoke;
#[cfg(test)]
mod projects_smoke;
pub mod research;
pub(crate) mod runtime_affinity;
mod slow_call;
mod source;
pub(crate) mod sources;
#[cfg(test)]
mod telemetry_scope_smoke;
pub(crate) mod workspace;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionContext {
    pub organization_id: Uuid,
    pub actor_id: Uuid,
    pub initiating_actor_id: Uuid,
    pub conversation_id: Option<Uuid>,
    pub audience: Vec<Uuid>,
    pub project_id: Option<Uuid>,
    pub resource_id: Option<Uuid>,
    pub policy_revision: i64,
    pub external_grant_id: Option<Uuid>,
    pub capabilities: Vec<String>,
}

/// Contexts and outreach routes stored before automation was removed carry the retired
/// `automationGrantId` and `invocationId` keys. Null ones are dropped so those records keep
/// loading; a record that was bound to automation never loads as an ordinary context.
pub(crate) fn without_retired_automation(mut value: Value) -> AppResult<Value> {
    fn strip(map: &mut serde_json::Map<String, Value>, key: &str) -> AppResult<()> {
        match map.remove(key) {
            None | Some(Value::Null) => Ok(()),
            Some(_) => Err(AppError::Forbidden),
        }
    }
    let map = value.as_object_mut().ok_or(AppError::Forbidden)?;
    strip(map, "automationGrantId")?;
    strip(map, "invocationId")?;
    if let Some(context) = map.get_mut("context").and_then(Value::as_object_mut) {
        strip(context, "automationGrantId")?;
    }
    Ok(value)
}

#[cfg(test)]
#[test]
fn retired_automation_keys_load_only_when_null() {
    let stored =
        serde_json::json!({"invocationId":null,"context":{"automationGrantId":null,"actorId":"a"}});
    assert_eq!(
        without_retired_automation(stored).unwrap(),
        serde_json::json!({"context":{"actorId":"a"}})
    );
    for bound in [
        serde_json::json!({"automationGrantId":"00000000-0000-0000-0000-000000000001"}),
        serde_json::json!({"invocationId":"00000000-0000-0000-0000-000000000001"}),
        serde_json::json!({"context":{"automationGrantId":"00000000-0000-0000-0000-000000000001"}}),
    ] {
        assert!(without_retired_automation(bound).is_err());
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(broker::router())
        .merge(channels::email_confirmations::router())
        .merge(external_native::router())
        .merge(presentation::router())
        .merge(outbound_connections::router())
        .route(
            "/internal/agent/conversations/{id}/operations",
            post(native_operation),
        )
        .route("/api/v1/intelligence/operations", post(browser_operation))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Operation {
    capability: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrowserOperation {
    org_id: Uuid,
    resource_id: Option<Uuid>,
    capability: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Deserialize)]
struct Claims {
    organization_id: Uuid,
    conversation_id: Uuid,
    actor_id: Uuid,
    session_id: String,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    external_grant_id: Option<Uuid>,
    #[serde(default)]
    root_session_id: Option<String>,
    #[serde(default)]
    parent_session_id: Option<String>,
    #[serde(default)]
    parent_call_id: Option<String>,
    /// Another agent's identity. System has none, so a claim that carries one is refused
    /// (`native_context`); the field is read so that such a claim is not taken for Chief's.
    #[serde(default)]
    specialist: Option<String>,
}

/// Verify a native callback. A thread minion presents its binding and signs with
/// that generation's derived key; every other caller uses the service secret.
async fn native_claims(
    state: &AppState,
    headers: &HeaderMap,
    id: Uuid,
) -> AppResult<(Claims, Option<crate::team_work::minion::Binding>)> {
    let Some(binding) = crate::team_work::minion::requested_binding(headers)? else {
        let placed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE w.conversation_id=$1)")
            .bind(id).fetch_one(&state.pool).await?;
        if placed || crate::team_work::workspace::placed(state, id).await? {
            // Placed work accepts effects only from its current sandbox generation.
            return Err(AppError::Forbidden);
        }
        let principal = crate::agent_access::service_auth(state, headers).await?;
        let secret = studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
            .map_err(|_| AppError::Unauthorized)?;
        return Ok((native_assertion(headers, id, &secret, &principal)?, None));
    };
    let (_, principal) = crate::team_work::minion::authorize_binding(state, headers).await?;
    let (binding, key) = match crate::team_work::minion::active(state, binding).await {
        Ok(found) => found,
        Err(AppError::Unauthorized) => {
            // A team workspace binding serves its project's Chief conversations.
            let (workspace, key) = crate::team_work::workspace::active(state, binding).await?;
            let claims = native_assertion(headers, id, &key, &principal)?;
            if workspace.org != claims.organization_id
                || !crate::team_work::workspace::admits(state, &workspace, id).await?
            {
                return Err(AppError::Forbidden);
            }
            crate::team_work::workspace::touch(state, workspace.project).await?;
            return Ok((claims, None));
        }
        Err(error) => return Err(error),
    };
    let claims = native_assertion(headers, id, &key, &principal)?;
    if binding.conversation != id
        || binding.org != claims.organization_id
        || binding.actor != claims.actor_id
        || claims.external_grant_id != Some(binding.grant)
        || claims.specialist.is_some()
    {
        return Err(AppError::Forbidden);
    }
    Ok((claims, Some(binding)))
}

/// Callback verification seam for contract tests; returns the verified binding.
#[cfg(test)]
pub(crate) async fn verify_native(
    state: &AppState,
    headers: &HeaderMap,
    id: Uuid,
) -> AppResult<Option<Uuid>> {
    Ok(native_claims(state, headers, id).await?.1.map(|b| b.id))
}

/// Thread-scoped delivery authority (ADR 0006): no knowledge publication or
/// other Chief operations, independent of the broader conversation catalog.
/// `previews` is whether this installation offers `team.preview` (`preview::offered`).
fn minion_permits(capability: &str, previews: bool) -> bool {
    if capability == "team.preview" {
        return previews;
    }
    matches!(
        capability,
        "context"
            | "web.search"
            | "web.search.report"
            | "web.fetch"
            | "model.selection"
            | "telemetry.inference"
            | "telemetry.agent"
            | "budget.reserve"
            | "budget.policy"
            | "budget.settle"
            | "knowledge.read"
            | "knowledge.accepted"
            | "knowledge.get"
            | "team.progress"
            | "team.complete"
            | "team.question"
            | "team.get"
            | "team.workspace"
            | "team.suspend"
            | "team.coding"
            | "team.validation"
            | "team.verdict_refresh.claim"
            | "team.verdict_refresh.complete"
            | "team.code_checkpoint"
            | "team.code_checkpoint.read"
            | "team.source.list"
            | "team.source.checkout"
            | "team.source.authorize_remote"
            | "team.source.submit"
            | "team.delivery_screenshot"
            | "team.media"
            | "team.pickup"
            | "team.comment"
            | "team.knowledge"
            | "team.knowledge.used"
            | "team.knowledge.read"
            | "team.knowledge.search"
            | "terminology.check"
    )
}

#[cfg(test)]
#[test]
fn minion_authority_excludes_chief_operations() {
    for allowed in [
        "context",
        "budget.policy",
        "budget.reserve",
        "budget.settle",
        "knowledge.read",
        "knowledge.accepted",
        "team.get",
        "team.suspend",
        "team.source.list",
        "team.source.checkout",
        "team.source.authorize_remote",
        "team.source.submit",
        // The screenshots a delivery's coding session captured reach the thread through
        // `delivery_run`, whether or not its repository has pull requests.
        "team.delivery_screenshot",
        // Larger images and video in parts, and the thread's media for /sandbox/media.
        "team.media",
        // The coding session's comments, lessons and proposals on its own thread
        // (`team_work/sandbox_writes.rs`); never other knowledge.
        "team.comment",
        "team.knowledge",
        // The knowledge a delivery used, for the fetch log (`team_work/knowledge_fetches.rs`).
        "team.knowledge.used",
        // Knowledge on demand at the thread's bound revision.
        "team.knowledge.read",
        "team.knowledge.search",
    ] {
        assert!(minion_permits(allowed, false), "{allowed}");
    }
    for denied in [
        // Delivery has no walkthrough step: an agent of an earlier release that still
        // carries the screenshot tools must not be offered them.
        "team.screenshot",
        "knowledge.publish",
        "workspace.create_thread",
        "workspace.command",
        "workspace.setup_help",
        "outreach.prepare",
        "memory.remember",
        "source.readiness",
        "source.repositories.list",
        "source.repositories.select",
        "source.repositories.new",
        "source.changes.list",
        "source.changes.get",
        "source.changes.comment",
        "threads.handoff",
        "threads.close",
        "threads.reopen",
        "conversation.readers",
        "team.retry",
        "team.answer",
        "organization.list",
        "organization.directory",
        "organization.create_unit",
        "organization.create_project",
        "organization.update_unit",
        "organization.update_project",
        "goals.list",
        "goals.get",
        "incidents.list",
        "incidents.get",
    ] {
        assert!(!minion_permits(denied, true), "{denied}");
    }
}

#[cfg(test)]
#[test]
fn previews_are_offered_only_where_a_preview_runtime_serves_them() {
    // Passed in, not read from the environment: tests run in parallel threads.
    let offered = |previews| {
        (
            minion_permits("team.preview", previews),
            capability_catalog(previews)
                .iter()
                .any(|c| c == "team.preview"),
        )
    };
    assert_eq!(offered(false), (false, false));
    assert_eq!(offered(true), (true, true));
}

#[cfg(test)]
#[test]
fn only_offered_reads_retry_and_only_on_an_access_rule_change() {
    let catalog = capability_catalog(false);
    for read in RETRIED_READS {
        assert!(catalog.iter().any(|c| c == read), "{read} is not offered");
    }
    for write in [
        "knowledge.publish",
        "knowledge.decide",
        "memory.remember",
        "team.message",
        "team.retry",
        "team.answer",
        "threads.close",
        "threads.reopen",
        "source.changes.comment",
        "organization.create_unit",
        "organization.create_project",
        "organization.update_unit",
        "organization.update_project",
    ] {
        assert!(!RETRIED_READS.contains(&write), "{write} must not retry");
    }
    assert!(knowledge::access_rules_changed(&AppError::Conflict(
        knowledge::ACCESS_RULES_CHANGED.into()
    )));
    assert!(!knowledge::access_rules_changed(&AppError::Conflict(
        "The resource changed. Read its current version first.".into()
    )));
    assert!(!knowledge::access_rules_changed(&AppError::Forbidden));
}

fn native_assertion(
    headers: &HeaderMap,
    id: Uuid,
    secret: &str,
    principal: &system_identity::Principal,
) -> AppResult<Claims> {
    if secret.len() < 32 {
        return Err(AppError::Unauthorized);
    }
    let token = headers
        .get("x-adam-tool-assertion")
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.len() <= 4096)
        .ok_or(AppError::Unauthorized)?;
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    let key = system_identity::proof::SigningKey::derive_p384(secret, "agent-to-system")
        .map_err(|_| AppError::Unauthorized)?;
    let claims: Claims =
        system_identity::proof::verify(token, &key.public_key(), principal, "studio-tools", now)
            .map_err(|_| AppError::Unauthorized)?;
    if claims.conversation_id != id {
        return Err(AppError::Unauthorized);
    }
    Ok(claims)
}

/// Attempts a read gets when the access rules change while it runs.
const READ_ATTEMPTS: u32 = 3;
/// Agent capabilities that only read, so running one again changes nothing. A read whose
/// access check finds the rules changed since its context was built runs again with a
/// context built under the current rules. Writes are never retried this way.
const RETRIED_READS: &[&str] = &[
    "collaboration.decisions",
    "collaboration.feature",
    "knowledge.read",
    "knowledge.search",
    "knowledge.list",
    "knowledge.get",
    "knowledge.neighbors",
    "knowledge.context",
    "knowledge.accepted",
    "goals.list",
    "goals.get",
    "organization.list",
    "organization.directory",
    "projects.search",
    "projects.read",
    "research.list",
    "research.read",
    "research.search",
    "memory.recall",
    "memory.search",
    "guidance.list",
    "guidance.get",
    // Records what a turn works with, in the one statement after its check: a refused try has
    // recorded nothing.
    "guidance.package",
    "people.list",
    "vocabulary.glossary",
    "vocabulary.terms",
    "vocabulary.term",
    "vocabulary.coverage",
    "source.readiness",
    "source.repositories.list",
    "source.changes.list",
    "source.changes.get",
    "workspace.setup_help",
    "incidents.list",
    "incidents.get",
];

/// `runtime`: the call is for one of [`system_identity::RUNTIME_CAPABILITIES`]
/// and was verified against the binding key of its thread's current generation, so it
/// is admitted without the conversation's current harness session. The runtime makes
/// these calls outside any turn, after a wake has ended that session. Its boot client
/// signs with the binding id as its session, which is no harness session, so every other
/// capability from it is refused here. A turn's client signs with that turn's real
/// session, so Studio can't tell calls it makes after the turn from the turn's own; any
/// limit the agent puts on such a client is its own restraint, not a boundary, since its
/// key can sign any session.
async fn native_context(
    state: &AppState,
    claims: &Claims,
    runtime: bool,
    binding: Option<Uuid>,
) -> AppResult<ExecutionContext> {
    let id = claims.conversation_id;
    let root = claims
        .root_session_id
        .as_deref()
        .unwrap_or(&claims.session_id);
    let current = || {
        sqlx::query("SELECT thread_id,project_id,creator_id,isolated,creation_operation FROM agent_conversations WHERE id=$1 AND org_id=$2 AND (harness_session_id=$3 OR $4) AND application_id='system-agent'").bind(id).bind(claims.organization_id).bind(root).bind(runtime)
    };
    let mut row = current().fetch_optional(&state.pool).await?;
    // `binding`: the verified current thread binding. A replacement sandbox can resume the
    // session that a transcript read ended as `sandbox_replaced`; adopt it again.
    if row.is_none()
        && let Some(binding) = binding
        && crate::integrations::conversations::transcripts::adopt_resumed_session(
            &state.pool,
            id,
            root,
            binding,
        )
        .await?
    {
        row = current().fetch_optional(&state.pool).await?;
    }
    let row = row.ok_or(AppError::Forbidden)?;
    external_native::validate_binding(
        state,
        id,
        root,
        claims.external_grant_id,
        claims.actor_id,
        claims.organization_id,
    )
    .await?;
    let resource = row
        .get::<Option<Uuid>, _>("thread_id")
        .or(row.get::<Option<Uuid>, _>("project_id"));
    // A participant's turn in someone else's Chief conversation (`readers`) acts as them: one
    // participant check (their project access and the cached Slack thread membership),
    // whatever the conversation's length or its number of participants, then their own
    // context, not narrowed to the starter's.
    let participant = participant_turn(state, claims, &row).await?;
    // A call signed as the starter in a turn a participant sent comes from an agent that does
    // not act as the speaker: refuse it (`conversations::turns`).
    if !participant
        && row.get::<Option<Uuid>, _>("thread_id").is_none()
        && claims.actor_id == row.get::<Uuid, _>("creator_id")
    {
        crate::integrations::conversations::turns::refuse_starter_call_in_participant_turn(
            state,
            claims.organization_id,
            id,
            claims.actor_id,
            claims.turn_id.as_deref(),
        )
        .await?;
    }
    if !participant {
        state
            .authz
            .check(claims.actor_id, claims.organization_id, id, "comment")
            .await?;
        if let Some(resource) = resource {
            state
                .authz
                .check(claims.actor_id, claims.organization_id, resource, "read")
                .await?;
        }
    }
    // Context is disclosed to this conversation's readers, not everyone who
    // can read its project. Keep the project/thread as the work scope.
    let mut context = browser_context(
        state,
        claims.actor_id,
        claims.organization_id,
        (!participant).then_some(id),
    )
    .await?;
    context.resource_id = resource;
    context.conversation_id = Some(id);
    context.project_id = row.get("project_id");
    context.initiating_actor_id = row.get("creator_id");
    context.external_grant_id = claims.external_grant_id;
    if participant {
        participant_audience(
            state,
            &mut context,
            id,
            row.get("creator_id"),
            row.get("project_id"),
        )
        .await?;
    } else {
        chat_audience(state, &mut context, id).await?;
    }
    // System has two agents, Chief and a thread's delivery agent, and neither starts child
    // sessions. A claim that names another agent or a parent session is refused.
    if claims.specialist.is_some()
        || claims.session_id != root
        || claims.parent_session_id.is_some()
        || claims.parent_call_id.is_some()
    {
        return Err(AppError::Forbidden);
    }
    workspace_action_descriptors(&mut context);
    channels::validate_native_context(state, &context).await?;
    crate::team_work::scope(state, &mut context).await?;
    sources::revalidate(state, &context).await?;
    if crate::integrations::conversations::dream_run(
        row.get("isolated"),
        row.get("creation_operation"),
    ) == Some("knowledge")
    {
        context.capabilities = crate::knowledge_files::maintenance::CAPABILITIES
            .map(String::from)
            .to_vec();
    }
    Ok(context)
}

/// The context a tool call of `actor`'s turn in `conversation` acts with, as the agent's
/// signed call reaches it.
#[cfg(test)]
pub(crate) async fn turn_context(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
) -> AppResult<ExecutionContext> {
    turn_context_in(state, org, conversation, actor, None).await
}

/// [`turn_context`] for a call the agent signs with its turn `turn`.
#[cfg(test)]
pub(crate) async fn turn_context_in(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    turn: Option<&str>,
) -> AppResult<ExecutionContext> {
    let claims = Claims {
        organization_id: org,
        conversation_id: conversation,
        actor_id: actor,
        session_id: "turn".into(),
        turn_id: turn.map(str::to_owned),
        external_grant_id: None,
        root_session_id: None,
        parent_session_id: None,
        parent_call_id: None,
        specialist: None,
    };
    native_context(state, &claims, true, None).await
}

/// Whether this call is a participant's turn in a Chief conversation someone else started,
/// and they may take it (`readers::steers`): `Ok(false)` for the starter or a team thread
/// conversation, which keep their grant checks; a refused participant is `Forbidden`.
async fn participant_turn(
    state: &AppState,
    claims: &Claims,
    row: &sqlx::postgres::PgRow,
) -> AppResult<bool> {
    if claims.actor_id == row.get::<Uuid, _>("creator_id")
        || row.get::<Option<Uuid>, _>("thread_id").is_some()
    {
        return Ok(false);
    }
    match crate::integrations::conversations::readers::steers(
        state,
        claims.actor_id,
        claims.organization_id,
        claims.conversation_id,
        row.get("project_id"),
    )
    .await?
    {
        Ok(()) => Ok(true),
        Err(_) => Err(AppError::Forbidden),
    }
}

/// A shared Chief turn runs as its speaker and discloses results to the session
/// owner and the channel. Questions and agent calls must agree on that audience.
async fn participant_audience(
    state: &AppState,
    context: &mut ExecutionContext,
    id: Uuid,
    creator: Uuid,
    project: Option<Uuid>,
) -> AppResult<()> {
    context.resource_id = project;
    context.project_id = project;
    context.initiating_actor_id = creator;
    context.conversation_id = Some(id);
    context.audience.push(creator);
    context.audience.sort_unstable();
    context.audience.dedup();
    chat_audience(state, context, id).await
}

/// An ask started from a shared chat conversation reads only what everyone there may read
/// (feature faee83e1 section 3.3): its stored audience joins `context.audience`, so every
/// audience check on a read covers them too. Other conversations are unchanged.
pub(crate) async fn chat_audience(
    state: &AppState,
    context: &mut ExecutionContext,
    conversation: Uuid,
) -> AppResult<()> {
    let chat: Option<Vec<Uuid>> = sqlx::query_scalar("SELECT a.audience FROM agent_conversations c JOIN chat_ask_audiences a ON a.org_id=c.org_id AND a.actor_id=c.creator_id AND a.creation_operation=c.creation_operation WHERE c.id=$1")
        .bind(conversation)
        .fetch_optional(&state.pool)
        .await?;
    if let Some(chat) = chat {
        context.audience.extend(chat);
        context.audience.sort_unstable();
        context.audience.dedup();
    }
    Ok(())
}

/// Discovery metadata only; commands still use their owning target authorization.
fn workspace_action_descriptors(context: &mut ExecutionContext) {
    context
        .capabilities
        .retain(|cap| !cap.starts_with("workspace.action."));
    if !context
        .capabilities
        .iter()
        .any(|cap| cap == "workspace.command")
    {
        return;
    }
    context
        .capabilities
        .push("workspace.action.answer_question".to_owned());
}

pub async fn browser_context(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    resource: Option<Uuid>,
) -> AppResult<ExecutionContext> {
    let revision:Option<i64>=sqlx::query_scalar("SELECT o.auth_revision FROM organizations o JOIN memberships m ON m.org_id=o.id JOIN users u ON u.id=m.user_id WHERE o.id=$1 AND m.user_id=$2 AND m.active AND u.active AND authz_member_valid(o.id,u.id)").bind(org).bind(actor).fetch_optional(&state.pool).await?;
    let revision = revision.ok_or(AppError::Forbidden)?;
    let mut project = None;
    let audience = if let Some(resource) = resource {
        // One audience statement, run beside the project lookup. A caller in the audience
        // passed the same read check, so the separate caller check runs only otherwise.
        let (members, resolved_project) = tokio::try_join!(
            async {
                sqlx::query_scalar::<_, Uuid>("SELECT m.user_id FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active AND authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]) ORDER BY m.user_id LIMIT 501")
                    .bind(org)
                    .bind(resource)
                    .fetch_all(&state.pool)
                    .await
                    .map_err(AppError::from)
            },
            async {
                sqlx::query_scalar::<_, Option<Uuid>>(
                    "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2",
                )
                .bind(resource)
                .bind(org)
                .fetch_optional(&state.pool)
                .await
                .map_err(AppError::from)
            }
        )?;
        if !members.contains(&actor) {
            state.authz.check(actor, org, resource, "read").await?;
        }
        if members.len() > 500 {
            return Err(AppError::Invalid(
                "Select a conversation with a bounded audience.".into(),
            ));
        }
        project = resolved_project.ok_or(AppError::NotFound)?;
        members
    } else {
        vec![actor]
    };
    let mut context = ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: None,
        audience,
        project_id: project,
        resource_id: resource,
        policy_revision: revision,
        external_grant_id: None,
        capabilities: capability_catalog(crate::team_work::preview::offered()),
    };
    workspace_action_descriptors(&mut context);
    Ok(context)
}

/// Capabilities offered only inside thread delivery environments, never to Chief Discovery.
pub(crate) const THREAD_ONLY_CAPABILITIES: &[&str] = &[
    "team.workspace",
    "team.suspend",
    "team.preview",
    "team.coding",
    "team.validation",
    "team.verdict_refresh.claim",
    "team.verdict_refresh.complete",
    "team.code_checkpoint",
    "team.code_checkpoint.read",
    "team.source.list",
    "team.source.checkout",
    "team.source.authorize_remote",
    "team.source.submit",
    "team.delivery_screenshot",
    "team.media",
    "team.comment",
    "team.knowledge",
    "team.knowledge.used",
    "team.knowledge.read",
    "team.knowledge.search",
    "terminology.check",
    "team.progress",
    "team.complete",
    "team.question",
];

/// Chief's Discovery capability catalog (the full catalog minus thread-only delivery operations).
pub(crate) fn discovery_capabilities() -> Vec<String> {
    let mut catalog = capability_catalog(false);
    catalog.retain(|c| !THREAD_ONLY_CAPABILITIES.contains(&c.as_str()));
    catalog
}

/// `previews` is whether this installation offers `team.preview` (`preview::offered`).
fn capability_catalog(previews: bool) -> Vec<String> {
    let mut catalog: Vec<String> = [
        "web.search",
        "web.search.report",
        "web.fetch",
        "team.progress",
        "team.complete",
        "team.question",
        "team.get",
        "team.workspace",
        "team.suspend",
        "team.coding",
        "team.validation",
        "team.verdict_refresh.claim",
        "team.verdict_refresh.complete",
        "team.code_checkpoint",
        "team.code_checkpoint.read",
        "team.source.list",
        "team.source.checkout",
        "team.source.authorize_remote",
        "team.source.submit",
        "team.delivery_screenshot",
        "team.media",
        "team.pickup",
        "team.comment",
        "team.knowledge",
        "team.knowledge.used",
        "team.knowledge.read",
        "team.knowledge.search",
        "terminology.check",
        "knowledge.draft",
        "knowledge.decide",
        "team.delegate",
        "team.message",
        "team.stop",
        "team.retry",
        "team.answer",
        "threads.comment",
        "threads.handoff",
        "threads.close",
        "threads.reopen",
        "knowledge.read",
        "knowledge.accepted",
        "knowledge.publish",
        "workspace.orient",
        "workspace.context",
        "workspace.setup_help",
        "workspace.create_thread",
        "workspace.command",
        "workspace.read_document",
        "signals.inspect",
        "signals.investigate",
        "signals.lookup_error",
        "incidents.list",
        "incidents.get",
        "goals.list",
        "goals.get",
        "organization.list",
        "organization.directory",
        "organization.create_unit",
        "organization.create_project",
        "organization.update_unit",
        "organization.update_project",
        "projects.search",
        "projects.read",
        "research.list",
        "research.fetch",
        "research.read",
        "research.search",
        "knowledge.search",
        "knowledge.list",
        "knowledge.get",
        "knowledge.neighbors",
        "knowledge.context",
        "media.read",
        "media.create",
        "media.share",
        "collaboration.decisions",
        "collaboration.feature",
        "vocabulary.glossary",
        "vocabulary.terms",
        "vocabulary.term",
        "vocabulary.coverage",
        "vocabulary.status",
        "vocabulary.correct",
        "vocabulary.dream_snapshot",
        "vocabulary.dream_propose",
        "outreach.prepare",
        "outreach.cancel",
        "memory.recall",
        "memory.search",
        "memory.remember",
        "memory.forget",
        "memory.dreaming",
        "memory.dream_snapshot",
        "memory.dream_propose",
        "decision.create",
        "guidance.list",
        "guidance.get",
        "guidance.put",
        "guidance.delete",
        "guidance.package",
        "people.list",
        "conversation.readers",
        "connection.request",
        "connection.get",
        "outbound.list",
        "outbound.prepare",
        "outbound.resume",
        "outbound.guard",
        "outbound.challenge",
        "outbound.verified",
        "source.readiness",
        "source.repositories.list",
        "source.repositories.select",
        "source.repositories.new",
        "source.changes.list",
        "source.changes.get",
        "source.changes.comment",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    // A tenant without a preview runtime offers no preview, so no card links nowhere.
    if previews {
        catalog.push("team.preview".into());
    }
    catalog
}

fn model_budget_scope(claims: &Claims) -> Value {
    let mut scope = serde_json::json!({
        "organizationId":claims.organization_id,"conversationId":claims.conversation_id,
        "actorId":claims.actor_id,"sessionId":claims.session_id,
    });
    if let Some(grant) = claims.external_grant_id {
        scope["externalGrantId"] = serde_json::json!(grant);
    }
    scope
}

async fn native_operation(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(input): Json<Operation>,
) -> AppResult<Json<Value>> {
    let mut slow = slow_call::SlowCall::start(id, &input.capability, &input.arguments);
    let result = native_operation_inner(state, id, headers, input, &mut slow).await;
    slow.finished();
    if let Err(
        error @ (AppError::Unavailable(_)
        | AppError::IdentityUnanswered
        | AppError::AgentSessionStarting
        | AppError::AgentUnreachable),
    ) = &result
    {
        slow.unavailable(error);
    }
    result
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TelemetryScope {
    pub organization_id: Uuid,
    pub project_id: Option<Uuid>,
    pub conversation_id: Option<Uuid>,
}

/// Minimal authenticated scope for metadata-only native telemetry callbacks.
/// Skips `operation_guard` (dedicated PG advisory lock), `sources::revalidate`,
/// `browser_context`, `chat_audience`, and `team_work::scope` because telemetry
/// neither reads nor mutates domain records.
async fn native_telemetry_scope(
    state: &AppState,
    claims: &Claims,
    runtime: bool,
    binding: Option<Uuid>,
) -> AppResult<TelemetryScope> {
    let id = claims.conversation_id;
    let root = claims
        .root_session_id
        .as_deref()
        .unwrap_or(&claims.session_id);
    if claims.specialist.is_some()
        || claims.session_id != root
        || claims.parent_session_id.is_some()
        || claims.parent_call_id.is_some()
    {
        return Err(AppError::Forbidden);
    }
    if let Some(grant_id) = claims.external_grant_id {
        let grant =
            crate::agent_access::conversation_grant(state, grant_id, claims.organization_id, id)
                .await?;
        if grant.actor_id != claims.actor_id || grant.org_id != claims.organization_id {
            return Err(AppError::Forbidden);
        }
    }
    let current = || {
        sqlx::query(
            "SELECT project_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND (harness_session_id=$3 OR $4) AND application_id='system-agent'",
        )
        .bind(id)
        .bind(claims.organization_id)
        .bind(root)
        .bind(runtime)
    };
    let mut row = current().fetch_optional(&state.pool).await?;
    if row.is_none()
        && let Some(binding) = binding
        && crate::integrations::conversations::transcripts::adopt_resumed_session(
            &state.pool,
            id,
            root,
            binding,
        )
        .await?
    {
        row = current().fetch_optional(&state.pool).await?;
    }
    let row = row.ok_or(AppError::Forbidden)?;
    Ok(TelemetryScope {
        organization_id: claims.organization_id,
        project_id: row.get("project_id"),
        conversation_id: Some(id),
    })
}

async fn native_operation_inner(
    state: AppState,
    id: Uuid,
    headers: HeaderMap,
    input: Operation,
    slow: &mut slow_call::SlowCall,
) -> AppResult<Json<Value>> {
    let (claims, minion) = native_claims(&state, &headers, id).await?;
    if minion.is_some() && !minion_permits(&input.capability, crate::team_work::preview::offered())
    {
        return Err(AppError::Forbidden);
    }
    let runtime = minion.is_some()
        && system_identity::RUNTIME_CAPABILITIES.contains(&input.capability.as_str());
    if input.capability == "telemetry.agent" {
        let scope = native_telemetry_scope(
            &state,
            &claims,
            runtime,
            minion.as_ref().map(|binding| binding.id),
        )
        .await?;
        crate::telemetry_http::native_agent(
            &scope,
            &claims.session_id,
            crate::team_work::minion::requested_binding(&headers)?,
            minion.is_some(),
            input.arguments,
        )?;
        return Ok(Json(serde_json::json!({"accepted":true})));
    }
    if input.capability == "telemetry.inference" {
        let scope = native_telemetry_scope(
            &state,
            &claims,
            runtime,
            minion.as_ref().map(|binding| binding.id),
        )
        .await?;
        crate::telemetry_http::native_inference(
            &scope,
            &claims.session_id,
            crate::team_work::minion::requested_binding(&headers)?,
            input.arguments,
        )?;
        return Ok(Json(serde_json::json!({"accepted":true})));
    }
    slow.stage = "operation guard";
    let guard = match claims.external_grant_id {
        Some(grant) => Some(crate::agent_access::operation_guard(&state, grant).await?),
        None => None,
    };
    slow.stage = "conversation grant";
    let state = if let Some(id) = claims.external_grant_id {
        let grant = crate::agent_access::conversation_grant(
            &state,
            id,
            claims.organization_id,
            claims.conversation_id,
        )
        .await?;
        if grant.actor_id != claims.actor_id || grant.org_id != claims.organization_id {
            return Err(AppError::Forbidden);
        }
        AppState {
            authz: std::sync::Arc::new(state.authz.within_project(
                grant.org_id,
                grant.project_id,
                grant.id,
            )),
            ..state
        }
    } else {
        state
    };
    let state = if matches!(
        input.capability.as_str(),
        "budget.policy" | "budget.reserve" | "budget.settle"
    ) {
        crate::model_access::admission_pool::state(&state)
    } else {
        state
    };
    // The thread binding `native_claims` verified as current. Workspace sessions
    // keep `recover_workspace_session`, with its execution revision guard.
    let binding = minion.as_ref().map(|binding| binding.id);
    slow.stage = "conversation context";
    let mut context = native_context(&state, &claims, runtime, binding).await?;
    slow.stage = "capability";
    crate::signal_discovery::confine(&state, &mut context, &input.capability).await?;
    if input.capability == "model.selection" {
        return Ok(Json(
            crate::provider_models::native(&state, &context, &input.arguments).await?,
        ));
    }
    if matches!(
        input.capability.as_str(),
        "budget.policy" | "budget.reserve" | "budget.settle"
    ) {
        // Budget admission is runtime plumbing, never an advertised model tool.
        // Require the same current sandbox principal and signed conversation as
        // callbacks, and refuse a caller-selected funding or actor scope.
        if crate::team_work::minion::requested_binding(&headers)?.is_none()
            || input.arguments["scope"] != model_budget_scope(&claims)
        {
            return Err(AppError::Forbidden);
        }
        let mut arguments = input.arguments;
        arguments["scope"]["sandboxBindingId"] = serde_json::json!(
            crate::team_work::minion::requested_binding(&headers)?.ok_or(AppError::Forbidden)?
        );
        let result =
            budgets::execute_scoped(&state, &context, &input.capability, arguments).await?;
        if let Some(guard) = guard {
            guard.commit().await?;
        }
        return Ok(Json(result));
    }
    if input.capability != "context" && !context.capabilities.contains(&input.capability) {
        return Err(AppError::Forbidden);
    }
    if matches!(
        input.capability.as_str(),
        "web.search" | "web.search.report" | "web.fetch"
    ) {
        let ask = claims
            .turn_id
            .as_deref()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or(AppError::Forbidden)?;
        let result =
            crate::web_research::execute(&state, &context, ask, &input.capability, input.arguments)
                .await?;
        if let Some(guard) = guard {
            guard.commit().await?;
        }
        return Ok(Json(result));
    }
    let mut arguments = input.arguments;
    if let Some(arguments) = arguments.as_object_mut() {
        // Server-verified binding only; never accept it from tool or model input.
        arguments.remove("_minionBinding");
        // Only team operations consume it; other capabilities keep strict arguments.
        if let Some(binding) = minion.as_ref().filter(|_| {
            input.capability.starts_with("team.") || input.capability == "terminology.check"
        }) {
            arguments.insert("_minionBinding".into(), serde_json::json!(binding.id));
        }
    }
    if input.capability == "team.workspace" {
        arguments
            .as_object_mut()
            .ok_or_else(|| AppError::Invalid("Invalid workspace observation.".into()))?
            .insert(
                "_executionId".into(),
                Value::String(claims.session_id.clone()),
            );
    }
    if input.capability == "guidance.package" {
        arguments
            .as_object_mut()
            .ok_or_else(|| AppError::Invalid("Invalid guidance request.".into()))?
            .insert(
                "_executionId".into(),
                Value::String(claims.session_id.clone()),
            );
    }
    slow.prepared();
    let mut attempt = 1;
    let mut result = loop {
        // Boxed: a retry keeps this handler's own future the size it was before retries.
        match Box::pin(execute(
            &state,
            &context,
            &input.capability,
            arguments.clone(),
        ))
        .await
        {
            // A read that met an access-rule change runs again under the current rules, so
            // the agent does not spend a model round on it (decision 5915c1e7).
            Err(error)
                if attempt < READ_ATTEMPTS
                    && knowledge::access_rules_changed(&error)
                    && RETRIED_READS.contains(&input.capability.as_str()) =>
            {
                attempt += 1;
                tracing::info!(
                    capability = %input.capability,
                    conversation = %claims.conversation_id,
                    attempt,
                    "access rules changed during a read; reading again under the current rules"
                );
                context = Box::pin(native_context(&state, &claims, runtime, binding)).await?;
                crate::signal_discovery::confine(&state, &mut context, &input.capability).await?;
                if !context.capabilities.contains(&input.capability) {
                    return Err(AppError::Forbidden);
                }
            }
            result => break result?,
        }
    };
    // A delegation receipt references only the thread this call created. A vocabulary
    // run's snapshot lists knowledge file IDs, which a private thread may also hold as a
    // linked artifact; the isolated run conversation cites nothing, so it records no
    // context sources (ADR 0012). `knowledge.read` mirrors the whole readable knowledge
    // tree into the conversation's working copy; it cites nothing. Studio filters it to
    // files the caller can read on every call, and Chief reads the copy with file tools
    // that record no sources either. Counting each mirrored file as a source refused every
    // knowledge_files call once a project's tree passed the per-result source limit.
    if input.capability != "team.delegate"
        && input.capability != "knowledge.read"
        && !crate::knowledge_files::maintenance::CAPABILITIES.contains(&input.capability.as_str())
        && !crate::vocabulary::dreaming::is_run_capability(&input.capability)
    {
        sources::capture(&state, &context, &result).await?;
    }
    let silent_threads_lookup = suppresses_threads_card(&input.capability, &arguments);
    if input.capability == "workspace.context"
        && arguments.get("kind").and_then(Value::as_str) == Some("threads")
        && !silent_threads_lookup
        && result.is_array()
        && let Some(descriptor) = crate::cards::chief::descriptor_for_capability_for_actor(
            &input.capability,
            &result,
            state.config.origin(),
            context.project_id,
            None,
        )
        && let Ok(card) = serde_json::to_value(descriptor)
    {
        let threads = std::mem::replace(&mut result, Value::Null);
        result = serde_json::json!({ "threads": threads, "card": card });
    } else if !silent_threads_lookup
        && result.is_object()
        && result.get("card").is_none()
        && result.get("error").is_none()
    {
        let card_project_id = if input.capability == "projects.read" {
            result
                .get("project")
                .and_then(|p| p.get("id"))
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .or(context.project_id)
        } else {
            context.project_id
        };
        let can_decide = if matches!(input.capability.as_str(), "knowledge.get" | "projects.read")
            && result
                .get("document")
                .and_then(|doc| doc.get("standing"))
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("proposed"))
            && result.get("canDecide").is_none()
            && result
                .get("document")
                .and_then(|doc| doc.get("canDecide"))
                .is_none()
        {
            match card_project_id {
                Some(project_id) => {
                    let check_state = if Some(project_id) != context.project_id
                        && let Some(grant) = state.authz.external_grant_id()
                    {
                        AppState {
                            authz: std::sync::Arc::new(state.authz.within_project(
                                context.organization_id,
                                project_id,
                                grant,
                            )),
                            ..state.clone()
                        }
                    } else {
                        state.clone()
                    };
                    Some(
                        check_state
                            .authz
                            .check(
                                context.actor_id,
                                context.organization_id,
                                project_id,
                                "approve",
                            )
                            .await
                            .is_ok(),
                    )
                }
                None => Some(false),
            }
        } else {
            None
        };
        if let Some(descriptor) = crate::cards::chief::descriptor_for_capability_for_actor(
            &input.capability,
            &result,
            state.config.origin(),
            card_project_id,
            can_decide,
        ) && let Ok(card) = serde_json::to_value(descriptor)
        {
            result["card"] = card;
        }
    }
    if let Some(guard) = guard {
        guard.commit().await?;
    }
    Ok(Json(result))
}

async fn browser_operation(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<BrowserOperation>,
) -> AppResult<Json<Value>> {
    let context = browser_context(&state, user.user_id, input.org_id, input.resource_id).await?;
    Ok(Json(
        execute(&state, &context, &input.capability, input.arguments).await?,
    ))
}

pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    capability: &str,
    args: Value,
) -> AppResult<Value> {
    let mut fresh = context.clone();
    memory::dreaming::confine(state, &mut fresh, capability).await?;
    let context = &fresh;
    if capability.starts_with("workspace.action.") {
        return Err(AppError::Forbidden);
    }
    // A project named by its name is named: the guard asks for one, and routing takes its ID.
    let args = if capability == "team.delegate" {
        projects::with_project_id(state, context, args).await?
    } else {
        args
    };
    guard_fallback_home_write(state, context, capability, &args).await?;
    if capability == "team.delegate" {
        return crate::team_work::delegate(state, context, &args).await;
    }
    if capability == "team.stop" {
        return crate::team_work::stop_native(state, context, &args).await;
    }
    if capability == "team.message" {
        return crate::team_work::message_native(state, context, &args).await;
    }
    if capability == "team.retry" {
        return crate::team_work::retry_native(state, context, &args).await;
    }
    if capability == "team.answer" {
        return crate::team_work::answer_native(state, context, &args).await;
    }
    // Chief's comment on a thread, as a person's comment box posts it.
    if capability == "threads.comment" {
        return crate::thread_conversation::operations::native_comment(state, context, &args).await;
    }
    // Chief hands a thread to the member's own local agent, on their word.
    if capability == "threads.handoff" {
        return crate::thread_conversation::local_handoff::native(state, context, &args).await;
    }
    // The starter of a Chief conversation lets a named teammate open it, or asks why they cannot.
    if capability == "conversation.readers" {
        return crate::integrations::conversations::reader_tool::execute_native(
            state, context, args,
        )
        .await;
    }
    if capability == "threads.close" {
        return workspace::close_thread(state, context, args).await;
    }
    if capability == "threads.reopen" {
        return workspace::reopen_thread(state, context, args).await;
    }
    // Chief's and the delivery sandbox's word that they acted on a comment (`pickups`).
    if capability == "team.pickup" {
        return crate::thread_conversation::operations::native_pickup(state, context, &args).await;
    }
    if capability.starts_with("team.") || capability == "terminology.check" {
        return crate::team_work::native(state, context, capability, args).await;
    }
    if matches!(
        capability,
        "vocabulary.dream_snapshot"
            | "vocabulary.dream_propose"
            | "vocabulary.correct"
            | "vocabulary.status"
    ) {
        return crate::vocabulary::execute(state, context, capability, args).await;
    }
    if capability == "collaboration.feature" {
        return crate::integrations::external_agents::features::read_native(state, context, &args)
            .await;
    }
    if capability == "collaboration.decisions" {
        return crate::integrations::external_agents::decisions::read_native(state, context, &args)
            .await;
    }
    if crate::knowledge_files::maintenance::CAPABILITIES.contains(&capability) {
        let review: futures::future::BoxFuture<'_, AppResult<Value>> = Box::pin(
            crate::knowledge_files::maintenance::execute(state, context, capability, args),
        );
        return review.await;
    }
    if capability.starts_with("knowledge.")
        || matches!(
            capability,
            "vocabulary.glossary" | "vocabulary.terms" | "vocabulary.term" | "vocabulary.coverage"
        )
    {
        return crate::knowledge_files::execute_native(state, context, capability, &args).await;
    }
    match capability.split('.').next().unwrap_or("") {
        "context" => {
            // Negotiate in the ordinary context reply. Older agents reject extra
            // fields, and older Studios ignore the opt-in and return no marker.
            let mut result = serde_json::to_value(context).map_err(anyhow::Error::from)?;
            if args["projectFiles"] == 1 {
                result["projectFiles"] = serde_json::json!(1);
            }
            Ok(result)
        }
        "workspace" => workspace::execute(state, context, capability, args).await,
        "signals" if capability == "signals.investigate" => {
            crate::telemetry_investigation::execute(state, context, args).await
        }
        "signals" if capability == "signals.lookup_error" => {
            crate::failure_records::lookup_for_intelligence(state, context, args).await
        }
        "signals" if capability == "signals.inspect" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Inspect {
                thread_id: Uuid,
            }
            let input: Inspect = serde_json::from_value(args).map_err(|_| {
                AppError::Invalid("Choose an exact thread for Signals inspection.".into())
            })?;
            crate::integrations::inspect_signals(state, context, input.thread_id).await
        }
        "incidents" => {
            Box::pin(crate::telemetry::answer_incidents(
                state, context, capability, args,
            ))
            .await
        }
        "research" => research::execute(state, context, capability, args).await,
        "projects" => projects::execute(state, context, capability, args).await,
        "organization" => organization::execute(state, context, capability, args).await,
        "goals" => goals::execute(state, context, capability, args).await,
        "memory" => memory::execute(state, context, capability, args).await,
        "media" if capability == "media.read" => {
            crate::media::layout::execute_native(state, context, args).await
        }
        "media" if capability == "media.create" => {
            crate::media::chief::execute_native(state, context, args).await
        }
        "media" if capability == "media.share" => {
            crate::media::chief::execute_share_native(state, context, args).await
        }
        "outreach" => outreach::execute(state, context, capability, args).await,
        "outbound" => outbound_connections::execute(state, context, capability, args).await,
        "event" => events::execute(state, context, capability, args).await,
        "channelbinding" => channels::execute(state, context, capability, args).await,
        "guidance" | "people" | "connection" => {
            guidance::execute(state, context, capability, args).await
        }
        "source" => source::execute(state, context, capability, args).await,
        _ => Err(AppError::Invalid("Unknown intelligence capability.".into())),
    }
}

/// Returns `true` when a `workspace.context(kind: "threads")` call explicitly opted out of
/// emitting an inline `threads` card (for example, silent pre-flight overlap checks before
/// `create_thread`). Explicit thread list lookups omit `silent` or pass `silent: false`.
pub(crate) fn suppresses_threads_card(capability: &str, arguments: &Value) -> bool {
    capability == "workspace.context"
        && arguments.get("kind").and_then(Value::as_str) == Some("threads")
        && arguments.get("silent").and_then(Value::as_bool) == Some(true)
}

#[cfg(test)]
mod threads_card_suppression_tests {
    use super::suppresses_threads_card;
    use serde_json::json;

    #[test]
    fn silent_threads_context_suppresses_card_while_explicit_lookups_keep_it() {
        assert!(suppresses_threads_card(
            "workspace.context",
            &json!({"kind": "threads", "silent": true})
        ));
        assert!(suppresses_threads_card(
            "workspace.context",
            &json!({"kind": "threads", "q": "dark mode", "silent": true})
        ));
        assert!(!suppresses_threads_card(
            "workspace.context",
            &json!({"kind": "threads"})
        ));
        assert!(!suppresses_threads_card(
            "workspace.context",
            &json!({"kind": "threads", "silent": false})
        ));
        assert!(!suppresses_threads_card(
            "workspace.context",
            &json!({"kind": "thread", "id": "t1", "silent": true})
        ));
        assert!(!suppresses_threads_card(
            "team.status",
            &json!({"silent": true})
        ));
    }
}

async fn guard_fallback_home_write(
    state: &AppState,
    context: &ExecutionContext,
    capability: &str,
    args: &Value,
) -> AppResult<()> {
    let Some(conversation) = context.conversation_id else {
        return Ok(());
    };
    use crate::integrations::conversations::host_context;
    if (host_context::fallback_home_write(capability, args)
        || matches!(capability, "team.message" | "team.retry"))
        && host_context::repeats_question(&state.pool, context.organization_id, conversation)
            .await?
    {
        return Err(AppError::Invalid(
            "Studio answers this message with the telemetry setup guide, so start no work. A later message that asks for the code change can start it.".into(),
        ));
    }
    if !host_context::fallback_home_guards_write(true, capability, args) {
        return Ok(());
    }
    if host_context::conversation_home_fallback(&state.pool, context.organization_id, conversation)
        .await?
    {
        return Err(AppError::InvalidCode {
            code: "project_unclear",
            message: "This Slack thread has no clear project. If the request points to a project, call again naming it. If nothing points to one and several readable projects fit, ask one question in the thread: \"This would start work. <best guess> looks most likely (<short reason>).\" with at most three options worded \"Start in <project>\", best guess first. Then call again naming the chosen project.".into(),
        });
    }
    Ok(())
}
