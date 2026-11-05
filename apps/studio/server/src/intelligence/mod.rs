//! Studio-owned intelligence records and the scoped native harness adapter.
pub mod broker;
pub mod budgets;
pub mod channels;
pub mod coordination;
pub mod decisions;
pub mod delivery;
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
mod read_only;
pub mod research;
pub mod routines;
pub(crate) mod runtime_affinity;
pub(crate) mod sources;
pub(crate) mod upstream_maintenance;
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
    pub automation_grant_id: Option<Uuid>,
    pub external_grant_id: Option<Uuid>,
    pub capabilities: Vec<String>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(upstream_maintenance::router())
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
    external_grant_id: Option<Uuid>,
    #[serde(default)]
    root_session_id: Option<String>,
    #[serde(default)]
    parent_session_id: Option<String>,
    #[serde(default)]
    parent_call_id: Option<String>,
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
fn minion_permits(capability: &str) -> bool {
    matches!(
        capability,
        "context"
            | "model.selection"
            | "telemetry.inference"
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
            | "team.code_checkpoint"
            | "team.snapshot_trial"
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
    ] {
        assert!(minion_permits(allowed), "{allowed}");
    }
    for denied in [
        "knowledge.publish",
        "workspace.create_thread",
        "workspace.command",
        "decision.create",
        "outreach.prepare",
        "memory.remember",
    ] {
        assert!(!minion_permits(denied), "{denied}");
    }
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
    let key = system_identity::proof::SigningKey::derive(secret, "agent-to-system")
        .map_err(|_| AppError::Unauthorized)?;
    let claims: Claims =
        system_identity::proof::verify(token, &key.public_key(), principal, "studio-tools", now)
            .map_err(|_| AppError::Unauthorized)?;
    if claims.conversation_id != id {
        return Err(AppError::Unauthorized);
    }
    Ok(claims)
}

async fn native_context(
    state: &AppState,
    claims: &Claims,
    register: bool,
) -> AppResult<ExecutionContext> {
    let id = claims.conversation_id;
    let root = claims
        .root_session_id
        .as_deref()
        .unwrap_or(&claims.session_id);
    let row=sqlx::query("SELECT thread_id,project_id,creator_id,automation_grant_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND harness_session_id=$3 AND application_id='system-agent'").bind(id).bind(claims.organization_id).bind(root).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    external_native::validate_binding(
        state,
        id,
        root,
        claims.external_grant_id,
        claims.actor_id,
        claims.organization_id,
    )
    .await?;
    state
        .authz
        .check(claims.actor_id, claims.organization_id, id, "comment")
        .await?;
    let mut context = browser_context(
        state,
        claims.actor_id,
        claims.organization_id,
        row.get::<Option<Uuid>, _>("thread_id")
            .or(row.get::<Option<Uuid>, _>("project_id")),
    )
    .await?;
    context.conversation_id = Some(id);
    context.project_id = row.get("project_id");
    context.initiating_actor_id = row.get("creator_id");
    context.automation_grant_id = row.get("automation_grant_id");
    context.external_grant_id = claims.external_grant_id;
    if let Some(specialist) = claims.specialist.as_deref() {
        if claims.session_id == root
            || claims.parent_session_id.as_deref() != Some(root)
            || ![
                "researcher",
                "signals-investigator",
                "product-author",
                "architect",
                "planner",
                "delivery-steward",
                "knowledge-curator",
            ]
            .contains(&specialist)
        {
            return Err(AppError::Forbidden);
        }
        let call = claims
            .parent_call_id
            .as_deref()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or(AppError::Forbidden)?;
        let finishing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_invocations WHERE org_id=$1 AND grant_id=$2 AND work_ref->>'conversationId'=$3 AND (work_ref ? 'signalClosure' OR work_ref ? 'signalFeedbackIntent'))").bind(context.organization_id).bind(context.automation_grant_id).bind(id.to_string()).fetch_one(&state.pool).await?;
        if register && !finishing {
            sqlx::query("INSERT INTO intelligence_specialists(org_id,conversation_id,session_id,root_session_id,parent_call_id,specialist) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING").bind(context.organization_id).bind(id).bind(&claims.session_id).bind(root).bind(call).bind(specialist).execute(&state.pool).await?;
        }
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_specialists WHERE org_id=$1 AND conversation_id=$2 AND session_id=$3 AND root_session_id=$4 AND parent_call_id=$5 AND specialist=$6 AND state='active')").bind(context.organization_id).bind(id).bind(&claims.session_id).bind(root).bind(call).bind(specialist).fetch_one(&state.pool).await?;
        if !valid {
            return Err(AppError::Forbidden);
        }
        context
            .capabilities
            .retain(|capability| specialist_permits(specialist, capability));
    } else if claims.session_id != root
        || claims.parent_session_id.is_some()
        || claims.parent_call_id.is_some()
        || register
    {
        return Err(AppError::Forbidden);
    }
    if let Some(grant) = context.automation_grant_id {
        let grant=sqlx::query("SELECT target_id,action,policy_revision,audience FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2 AND executor_id=$3 AND revoked_at IS NULL AND expires_at>now()").bind(grant).bind(context.organization_id).bind(context.actor_id).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
        if grant.get::<Vec<Uuid>, _>("audience") != context.audience {
            return Err(AppError::Forbidden);
        }
        let target: Uuid = grant.get("target_id");
        state
            .authz
            .check(
                context.actor_id,
                context.organization_id,
                target,
                coordination::permission(&grant.get::<String, _>("action"))?,
            )
            .await?;
        let action: String = grant.get("action");
        context
            .capabilities
            .retain(|capability| automation_permits(&action, capability));
        read_only::apply(state, &mut context, root, &action).await?;
        workspace_action_descriptors(&mut context, claims.specialist.as_deref(), Some(&action));
    } else {
        workspace_action_descriptors(&mut context, claims.specialist.as_deref(), None);
    }
    let signal_closing = routines::ceiling::apply(state, &mut context).await?;
    if !signal_closing {
        coordination::validate_automation_context(state, &context).await?;
    }
    channels::validate_native_context(state, &context).await?;
    crate::team_work::scope(state, &mut context).await?;
    sources::revalidate(state, &context).await?;
    Ok(context)
}

fn specialist_permits(name: &str, capability: &str) -> bool {
    if name == "signals-investigator" {
        return capability == "signals.investigate";
    }
    let read = matches!(
        capability,
        "workspace.orient"
            | "workspace.context"
            | "workspace.read_document"
            | "signals.inspect"
            | "goals.list"
            | "goals.get"
            | "organization.list"
            | "research.list"
            | "research.fetch"
            | "research.read"
            | "research.search"
            | "knowledge.accepted"
            | "knowledge.read"
            | "knowledge.search"
            | "knowledge.list"
            | "knowledge.get"
            | "knowledge.neighbors"
            | "knowledge.context"
            | "vocabulary.glossary"
            | "vocabulary.terms"
            | "vocabulary.term"
            | "vocabulary.coverage"
            | "vocabulary.status"
            | "memory.recall"
            | "memory.search"
            | "invocation.get"
            | "decision.get"
            | "routine.list"
            | "guidance.list"
            | "guidance.get"
            | "guidance.package"
            | "people.list"
            | "connection.get"
            | "automation.get"
    );
    if read {
        return true;
    }
    match name {
        "researcher" => false,
        "knowledge-curator" => {
            capability.starts_with("knowledge.")
                || capability.starts_with("guidance.")
                || capability == "memory.remember"
                || capability == "vocabulary.correct"
        }
        "delivery-steward" => matches!(
            capability,
            "workspace.command" | "decision.create" | "invocation.cancel"
        ),
        _ => matches!(
            capability,
            "workspace.command" | "workspace.create_thread" | "decision.create"
        ),
    }
}

fn automation_permits(action: &str, capability: &str) -> bool {
    let read = matches!(
        capability,
        "workspace.orient"
            | "workspace.context"
            | "workspace.read_document"
            | "signals.inspect"
            | "organization.list"
            | "research.list"
            | "research.fetch"
            | "research.read"
            | "research.search"
            | "knowledge.accepted"
            | "knowledge.read"
            | "knowledge.search"
            | "memory.recall"
            | "memory.search"
            | "knowledge.get"
            | "knowledge.neighbors"
            | "knowledge.list"
            | "knowledge.context"
            | "vocabulary.glossary"
            | "vocabulary.terms"
            | "vocabulary.term"
            | "vocabulary.coverage"
            | "vocabulary.status"
            | "goals.list"
            | "goals.get"
            | "invocation.get"
            | "decision.get"
            | "guidance.list"
            | "guidance.get"
            | "guidance.package"
            | "people.list"
            | "connection.get"
    );
    match action {
        "knowledge.read" | "signals.inspect" => read,
        "work.submit" | "work.feedback" | "signals.remediate" => {
            read || capability == "workspace.command" || capability == "decision.create"
        }
        "agent.invoke" | "agent.continue" => {
            read || capability == "signals.investigate"
                || matches!(
                    capability,
                    "workspace.create_thread"
                        | "workspace.command"
                        | "knowledge.publish"
                        | "decision.create"
                        | "invocation.finish"
                        | "outreach.prepare"
                        | "outreach.cancel"
                        | "outbound.list"
                        | "outbound.prepare"
                        | "outbound.resume"
                        | "outbound.guard"
                        | "outbound.challenge"
                        | "outbound.verified"
                )
        }
        _ => read,
    }
}

fn automation_workspace_action(grant_action: &str, action: &str) -> bool {
    match grant_action {
        "work.submit" => action == "build",
        "work.feedback" => action == "feedback",
        "signals.remediate" => ["retry", "finding", "resolve_finding"].contains(&action),
        "agent.invoke" | "agent.continue" => [
            "answer_question",
            "stop",
            "create_artifact",
            "link_artifact",
            "metadata",
            "request_review",
            "build",
            "feedback",
            "retry",
        ]
        .contains(&action),
        _ => false,
    }
}

fn specialist_workspace_action(role: &str, action: &str) -> bool {
    if role == "delivery-steward" {
        [
            "build",
            "feedback",
            "stop",
            "answer_question",
            "retry",
            "finding",
            "resolve_finding",
            "request_review",
        ]
        .contains(&action)
    } else {
        [
            "create_artifact",
            "link_artifact",
            "metadata",
            "request_review",
        ]
        .contains(&action)
    }
}

/// Discovery metadata only; commands still use their owning target authorization.
fn workspace_action_descriptors(
    context: &mut ExecutionContext,
    role: Option<&str>,
    grant_action: Option<&str>,
) {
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
    let action = "answer_question";
    if role.is_none_or(|role| specialist_workspace_action(role, action))
        && grant_action.is_none_or(|grant| automation_workspace_action(grant, action))
    {
        context
            .capabilities
            .push(format!("workspace.action.{action}"));
    }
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
        state.authz.check(actor, org, resource, "read").await?;
        project = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1 AND org_id=$2")
            .bind(resource)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
        let members:Vec<Uuid>=sqlx::query_scalar("SELECT m.user_id FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active AND authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]) ORDER BY m.user_id LIMIT 501").bind(org).bind(resource).fetch_all(&state.pool).await?;
        if members.len() > 500 {
            return Err(AppError::Invalid(
                "Select a conversation with a bounded audience.".into(),
            ));
        }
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
        automation_grant_id: None,
        external_grant_id: None,
        capabilities: capability_catalog(),
    };
    workspace_action_descriptors(&mut context, None, None);
    Ok(context)
}

fn capability_catalog() -> Vec<String> {
    [
        "team.progress",
        "team.complete",
        "team.question",
        "team.get",
        "team.workspace",
        "team.suspend",
        "team.coding",
        "team.validation",
        "team.code_checkpoint",
        "team.snapshot_trial",
        "terminology.check",
        "knowledge.draft",
        "team.delegate",
        "knowledge.read",
        "knowledge.accepted",
        "knowledge.publish",
        "workspace.orient",
        "workspace.context",
        "workspace.create_thread",
        "workspace.command",
        "workspace.read_document",
        "signals.inspect",
        "signals.investigate",
        "goals.list",
        "goals.get",
        "organization.list",
        "organization.directory",
        "organization.create_unit",
        "organization.create_project",
        "organization.update_unit",
        "organization.update_project",
        "research.list",
        "research.fetch",
        "research.read",
        "research.search",
        "knowledge.search",
        "knowledge.list",
        "knowledge.get",
        "knowledge.neighbors",
        "knowledge.context",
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
        "automation.request",
        "automation.get",
        "invocation.create",
        "invocation.get",
        "invocation.cancel",
        "invocation.finish",
        "decision.create",
        "decision.get",
        "routine.create",
        "routine.pause",
        "routine.list",
        "guidance.list",
        "guidance.get",
        "guidance.put",
        "guidance.delete",
        "guidance.package",
        "people.list",
        "connection.request",
        "connection.get",
        "outbound.list",
        "outbound.prepare",
        "outbound.resume",
        "outbound.guard",
        "outbound.challenge",
        "outbound.verified",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

fn model_budget_scope(claims: &Claims) -> Value {
    let mut scope = serde_json::json!({
        "organizationId":claims.organization_id,"conversationId":claims.conversation_id,
        "actorId":claims.actor_id,"sessionId":claims.session_id,
    });
    if let Some(grant) = claims.external_grant_id {
        scope["externalGrantId"] = serde_json::json!(grant);
    }
    if claims.specialist.is_some() {
        scope["rootSessionId"] = serde_json::json!(claims.root_session_id);
        scope["parentSessionId"] = serde_json::json!(claims.parent_session_id);
        scope["parentCallId"] = serde_json::json!(claims.parent_call_id);
        scope["specialist"] = serde_json::json!(claims.specialist);
    }
    scope
}

async fn native_operation(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(input): Json<Operation>,
) -> AppResult<Json<Value>> {
    let (claims, minion) = native_claims(&state, &headers, id).await?;
    if minion.is_some() && !minion_permits(&input.capability) {
        return Err(AppError::Forbidden);
    }
    if input.capability == "runtime.work" {
        if crate::team_work::minion::requested_binding(&headers)?.is_none()
            || claims.specialist.is_some()
        {
            return Err(AppError::Forbidden);
        }
        return Ok(Json(
            broker::work_callback(
                &state,
                claims.organization_id,
                claims.actor_id,
                claims.conversation_id,
                &claims.session_id,
                input.arguments,
            )
            .await?,
        ));
    }
    let guard = match claims.external_grant_id {
        Some(grant) => Some(crate::agent_access::operation_guard(&state, grant).await?),
        None => None,
    };
    let mut state = if let Some(id) = claims.external_grant_id {
        let grant = crate::agent_access::active_grant(&state, id).await?;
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
    let context =
        native_context(&state, &claims, input.capability == "specialist.register").await?;
    if let Some(grant) = context.automation_grant_id {
        let row = sqlx::query(
            "SELECT target_id,action FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2",
        )
        .bind(grant)
        .bind(context.organization_id)
        .fetch_one(&state.pool)
        .await?;
        let target: Uuid = row.get("target_id");
        state.authz =
            std::sync::Arc::new(state.authz.within_resource(context.organization_id, target));
        let mut tx = state.pool.begin().await?;
        if !routines::ceiling::finish_only(&context) {
            state = guidance::with_automation_read_sources_in_tx(&state, &mut tx, &context, grant)
                .await?;
        }
        tx.commit().await?;
        if input.capability == "workspace.command" {
            let action = input.arguments["action"].as_str().unwrap_or("");
            let grant_action: String = row.get("action");
            let allowed = automation_workspace_action(&grant_action, action);
            if !allowed {
                return Err(AppError::Forbidden);
            }
        }
    }
    if input.capability == "model.selection" {
        return Ok(Json(
            crate::provider_models::native(
                &state,
                &context,
                &input.arguments,
                claims.specialist.as_deref(),
            )
            .await?,
        ));
    }
    if input.capability == "specialist.register" {
        if let Some(guard) = guard {
            guard.commit().await?;
        }
        return Ok(Json(
            serde_json::to_value(context).map_err(anyhow::Error::from)?,
        ));
    }
    if input.capability == "telemetry.inference" {
        let invocation = budgets::active(&state, &context)
            .await?
            .map(|row| row.get::<Uuid, _>("id"));
        crate::telemetry_http::native_inference(
            &context,
            &claims.session_id,
            invocation,
            crate::team_work::minion::requested_binding(&headers)?,
            input.arguments,
        )?;
        if let Some(guard) = guard {
            guard.commit().await?;
        }
        return Ok(Json(serde_json::json!({"accepted":true})));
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
        let result = if input.capability == "budget.reserve" && arguments["hostedBroker"] == true {
            crate::model_access::reserve(&state, &arguments).await?
        } else {
            // Direct development providers use the same signed scope and durable budgets.
            budgets::execute(&state, &input.capability, arguments).await?
        };
        if let Some(guard) = guard {
            guard.commit().await?;
        }
        return Ok(Json(result));
    }
    if input.capability != "context" && !context.capabilities.contains(&input.capability) {
        return Err(AppError::Forbidden);
    }
    if input.capability == "workspace.command"
        && let Some(role) = claims.specialist.as_deref()
    {
        let action = input.arguments["action"].as_str().unwrap_or("");
        let allowed = specialist_workspace_action(role, action);
        if !allowed {
            return Err(AppError::Forbidden);
        }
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
        arguments
            .as_object_mut()
            .ok_or_else(|| AppError::Invalid("Invalid guidance request.".into()))?
            .insert(
                "_specialist".into(),
                Value::String(claims.specialist.as_deref().unwrap_or("chief").into()),
            );
    }
    let result = execute(&state, &context, &input.capability, arguments).await?;
    // A delegation receipt references only the thread this call created. A vocabulary
    // run's snapshot lists knowledge file IDs, which a private thread may also hold as a
    // linked artifact; the isolated run conversation cites nothing, so it records no
    // context sources (ADR 0012).
    if !routines::ceiling::finish_only(&context)
        && input.capability != "team.delegate"
        && !crate::vocabulary::dreaming::is_run_capability(&input.capability)
    {
        sources::capture(&state, &context, &result).await?;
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
    if fresh.automation_grant_id.is_some() && fresh.conversation_id.is_some() {
        routines::ceiling::apply(state, &mut fresh).await?;
    }
    memory::dreaming::confine(state, &mut fresh, capability).await?;
    let context = &fresh;
    if context
        .capabilities
        .iter()
        .any(|cap| cap == read_only::MARKER)
        && !read_only::permits(capability)
    {
        return Err(AppError::Forbidden);
    }
    if context
        .capabilities
        .iter()
        .any(|cap| cap == read_only::DIAGNOSIS_MARKER)
        && !matches!(
            capability,
            "context" | "signals.investigate" | "invocation.finish" | "invocation.get"
        )
    {
        return Err(AppError::Forbidden);
    }
    if capability.starts_with("workspace.action.") {
        return Err(AppError::Forbidden);
    }
    routines::ceiling::permits(context, capability, &args)?;
    routines::ceiling::own_get(state, context, capability, &args).await?;
    read_only::own_lifecycle(state, context, capability, &args).await?;
    if matches!(
        capability,
        "automation.request" | "automation.get" | "automation.authorize"
    ) {
        return guidance::execute(state, context, capability, args).await;
    }
    if capability == "invocation.finish" {
        return broker::finish(state, context, args).await;
    }
    if capability == "team.delegate" {
        return crate::team_work::delegate(state, context, &args).await;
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
    if capability.starts_with("knowledge.")
        || matches!(
            capability,
            "vocabulary.glossary" | "vocabulary.terms" | "vocabulary.term" | "vocabulary.coverage"
        )
    {
        return crate::knowledge_files::execute_native(state, context, capability, &args).await;
    }
    match capability.split('.').next().unwrap_or("") {
        "context" => Ok(serde_json::to_value(
            upstream_maintenance::supervisor::context(state, context).await?,
        )
        .map_err(anyhow::Error::from)?),
        "workspace" => {
            let intent = if capability == "workspace.command"
                && context
                    .capabilities
                    .iter()
                    .any(|cap| cap == routines::ceiling::MARKER)
            {
                Some(coordination::signal_closure::prepare(state, context, &args).await?)
            } else {
                None
            };
            let result = workspace::execute(state, context, capability, args).await?;
            if let Some(intent) = intent {
                coordination::signal_closure::record(state, context, &intent).await?;
            }
            Ok(result)
        }
        "signals" if capability == "signals.investigate" => {
            crate::telemetry_investigation::execute(state, context, args).await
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
        "research" => research::execute(state, context, capability, args).await,
        "organization" => organization::execute(state, context, capability, args).await,
        "goals" => goals::execute(state, context, capability, args).await,
        "memory" => memory::execute(state, context, capability, args).await,
        "outreach" => outreach::execute(state, context, capability, args).await,
        "outbound" => outbound_connections::execute(state, context, capability, args).await,
        "automation" | "invocation" => {
            coordination::execute(state, context, capability, args).await
        }
        "decision" => decisions::execute(state, context, capability, args).await,
        "routine" => routines::execute(state, context, capability, args).await,
        "event" => events::execute(state, context, capability, args).await,
        "channelbinding" => channels::execute(state, context, capability, args).await,
        "guidance" | "people" | "connection" => {
            guidance::execute(state, context, capability, args).await
        }
        _ => Err(AppError::Invalid("Unknown intelligence capability.".into())),
    }
}
