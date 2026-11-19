//! Canonical scope for an actual native MCP root; model input is never authority.
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
    integrations::{clients, conversations},
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

#[cfg(test)]
mod smoke;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Admission {
    grant_id: Uuid,
    session_id: String,
    application_id: String,
    application_revision: String,
}
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/agent/external-native/admit", post(admit))
        .route("/internal/agent/external-native/owner", post(owner))
        .route("/internal/agent/external-native/lifecycle", post(lifecycle))
}
/// The grant for a native session call: acting in the team workspace's own project when the
/// workspace calls (ADR 0006), which the connection must cover, and otherwise in the
/// connection's home project.
async fn session_grant(
    state: &AppState,
    workspace: &Option<crate::team_work::workspace::Binding>,
    id: Uuid,
) -> AppResult<agent_access::Grant> {
    match workspace {
        Some(binding) => {
            let grant = agent_access::active_grant(state, id, binding.project).await?;
            if grant.org_id != binding.org {
                return Err(AppError::Forbidden);
            }
            Ok(grant)
        }
        None => agent_access::home_grant(state, id).await,
    }
}
fn valid_session(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}
/// [`admit`] as a workspace or the host Agent calls it, for contract tests.
#[cfg(test)]
pub(crate) async fn admit_for_test(
    state: &AppState,
    headers: HeaderMap,
    input: Value,
) -> AppResult<Value> {
    let input = serde_json::from_value(input)
        .map_err(|_| AppError::Invalid("Provide a native admission.".into()))?;
    admit(State(state.clone()), headers, Json(input))
        .await
        .map(|Json(admitted)| admitted)
}
async fn admit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Admission>,
) -> AppResult<Json<Value>> {
    let workspace = crate::team_work::workspace::bearer(&state, &headers).await?;
    if workspace.is_none() {
        agent_access::service_auth(&state, &headers).await?;
    }
    if !valid_session(&input.session_id) || input.application_id != "system-agent" {
        return Err(AppError::Invalid(
            "Provide a native System root session.".into(),
        ));
    }
    let guard = agent_access::operation_guard(&state, input.grant_id).await?;
    let grant = session_grant(&state, &workspace, input.grant_id).await?;
    // A team workspace admits only its own project's members (ADR 0006).
    crate::team_work::workspace::require_project(&workspace, grant.org_id, grant.project_id)?;
    // Existing roots keep their qualified runtime when the organization's
    // default changes. The live grant is still revalidated on every admission.
    let booted_revision = workspace
        .as_ref()
        .and_then(|binding| binding.revision.clone());
    let existing = sqlx::query("SELECT b.conversation_id,c.runtime_url,c.application_id,c.application_revision,c.execution_tenant,c.execution_project FROM intelligence_external_native_sessions b JOIN agent_conversations c ON c.id=b.conversation_id WHERE b.external_grant_id=$1 AND b.root_session_id=$2")
        .bind(grant.id).bind(&input.session_id).fetch_optional(&state.pool).await?;
    let execution = if let Some(row) = existing.as_ref() {
        clients::OrganizationExecution {
            tenant_id: row
                .get::<Option<String>, _>("execution_tenant")
                .ok_or(AppError::Forbidden)?,
            project_id: row
                .get::<Option<String>, _>("execution_project")
                .ok_or(AppError::Forbidden)?,
            runtime_url: row
                .get::<Option<String>, _>("runtime_url")
                .ok_or(AppError::Forbidden)?,
            application_id: row.get("application_id"),
            revision: row
                .get::<Option<String>, _>("application_revision")
                .ok_or(AppError::Forbidden)?,
        }
    } else {
        let mut execution = clients::organization_execution(grant.org_id)?;
        // A workspace generation works under the revision it booted with (its binding
        // records it), which a later release leaves behind the organization's.
        if let Some(revision) = booted_revision.clone() {
            execution.revision = revision;
        }
        execution
    };
    if execution.application_id != input.application_id
        || execution.revision != input.application_revision
    {
        return Err(AppError::Forbidden);
    }
    let scoped = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        )),
        ..state.clone()
    };
    let operation = format!(
        "external-native-{}",
        hex::encode(Sha256::digest(format!("{}:{}", grant.id, input.session_id)))
    );
    let created = existing.is_none();
    let conversation = if let Some(row) = existing {
        row.get("conversation_id")
    } else {
        conversations::ensure_isolated(
            &scoped,
            grant.actor_id,
            grant.org_id,
            None,
            Some(grant.project_id),
            &operation,
        )
        .await?
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "external-native:{}:{}",
            execution.runtime_url, input.session_id
        ))
        .execute(&mut *tx)
        .await?;
    // A new root is created under the organization's revision; it belongs to its
    // workspace generation's.
    if let Some(revision) = booted_revision.filter(|_| created) {
        sqlx::query("UPDATE agent_conversations SET application_revision=$2 WHERE id=$1 AND harness_session_id IS NULL AND application_revision IS DISTINCT FROM $2")
            .bind(conversation)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
    }
    let row=sqlx::query("SELECT org_id,project_id,creator_id,application_id,application_revision,runtime_url,harness_session_id FROM agent_conversations WHERE id=$1 FOR UPDATE").bind(conversation).fetch_one(&mut *tx).await?;
    if row.get::<Uuid, _>("org_id") != grant.org_id
        || row.get::<Option<Uuid>, _>("project_id") != Some(grant.project_id)
        || row.get::<Uuid, _>("creator_id") != grant.actor_id
        || row.get::<String, _>("application_id") != input.application_id
        || row
            .get::<Option<String>, _>("application_revision")
            .as_deref()
            != Some(&input.application_revision)
        || row.get::<Option<String>, _>("runtime_url").as_deref() != Some(&execution.runtime_url)
        || row
            .get::<Option<String>, _>("harness_session_id")
            .is_some_and(|id| id != input.session_id)
    {
        return Err(AppError::Forbidden);
    }
    sqlx::query("INSERT INTO intelligence_external_native_sessions(conversation_id,external_grant_id,org_id,actor_id,project_id,root_session_id,runtime_url,application_revision) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING").bind(conversation).bind(grant.id).bind(grant.org_id).bind(grant.actor_id).bind(grant.project_id).bind(&input.session_id).bind(&execution.runtime_url).bind(&input.application_revision).execute(&mut *tx).await?;
    let exact:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_external_native_sessions WHERE conversation_id=$1 AND external_grant_id=$2 AND org_id=$3 AND actor_id=$4 AND project_id=$5 AND root_session_id=$6 AND runtime_url=$7 AND application_revision=$8)").bind(conversation).bind(grant.id).bind(grant.org_id).bind(grant.actor_id).bind(grant.project_id).bind(&input.session_id).bind(&execution.runtime_url).bind(&input.application_revision).fetch_one(&mut *tx).await?;
    if !exact {
        return Err(AppError::Conflict(
            "Native root already has a different owner or runtime.".into(),
        ));
    }
    sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1 AND (harness_session_id IS NULL OR harness_session_id=$2)").bind(conversation).bind(&input.session_id).execute(&mut *tx).await?;
    tx.commit().await?;
    let context = super::browser_context(
        &scoped,
        grant.actor_id,
        grant.org_id,
        Some(grant.project_id),
    )
    .await?;
    scoped
        .authz
        .check(grant.actor_id, grant.org_id, conversation, "comment")
        .await?;
    let principal = agent_access::local_principal()?.gateway_subject();
    let attributes = json!({"studio_actor_id":grant.actor_id,"studio_organization_id":grant.org_id,"studio_conversation_id":conversation,"studio_external_grant_id":grant.id,"studio_application_id":input.application_id,"studio_application_revision":input.application_revision,"browser_tenant_id":grant.org_id,"browser_project_id":grant.project_id});
    guard.commit().await?;
    Ok(Json(
        json!({"conversationId":conversation,"rootSessionId":input.session_id,"organizationId":grant.org_id,"actorId":grant.actor_id,"projectId":grant.project_id,"externalGrantId":grant.id,"policyRevision":context.policy_revision,"principalId":principal,"attributes":attributes}),
    ))
}

/// Enforce durable grant affinity in every native context lookup. Non-MCP
/// conversations retain their existing service/channel admission contracts.
pub async fn validate_binding(
    state: &AppState,
    conversation: Uuid,
    root: &str,
    grant: Option<Uuid>,
    actor: Uuid,
    org: Uuid,
) -> AppResult<()> {
    let row=sqlx::query("SELECT external_grant_id,root_session_id,actor_id,org_id,project_id FROM intelligence_external_native_sessions WHERE conversation_id=$1").bind(conversation).fetch_optional(&state.pool).await?;
    if let Some(row) = row {
        if grant != Some(row.get("external_grant_id"))
            || root != row.get::<String, _>("root_session_id")
            || actor != row.get::<Uuid, _>("actor_id")
            || org != row.get::<Uuid, _>("org_id")
        {
            return Err(AppError::Forbidden);
        }
        let active = agent_access::active_grant(
            state,
            grant.ok_or(AppError::Forbidden)?,
            row.get("project_id"),
        )
        .await?;
        if active.actor_id != actor
            || active.org_id != org
            || active.project_id != row.get::<Uuid, _>("project_id")
        {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_rejects_authority_and_invalid_roots() {
        assert!(!valid_session(""));
        assert!(!valid_session("root\n"));
        assert!(!valid_session(&"x".repeat(257)));
        assert!(serde_json::from_value::<Admission>(json!({"grantId":Uuid::new_v4(),"sessionId":"root","applicationId":"system-agent","applicationRevision":"real","actorId":Uuid::new_v4()})).is_err());
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Owner {
    conversation_id: Uuid,
    root_session_id: String,
    grant_id: Uuid,
}
/// Return only the live original native owner. No browser credential is accepted.
async fn owner(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Owner>,
) -> AppResult<Json<Value>> {
    let workspace = crate::team_work::workspace::bearer(&state, &headers).await?;
    if workspace.is_none() {
        agent_access::service_auth(&state, &headers).await?;
    }
    let guard = agent_access::operation_guard(&state, input.grant_id).await?;
    let grant = session_grant(&state, &workspace, input.grant_id).await?;
    // A team workspace admits only its own project's members (ADR 0006).
    crate::team_work::workspace::require_project(&workspace, grant.org_id, grant.project_id)?;
    validate_binding(
        &state,
        input.conversation_id,
        &input.root_session_id,
        Some(grant.id),
        grant.actor_id,
        grant.org_id,
    )
    .await?;
    let exact:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_external_native_sessions b JOIN agent_conversations c ON c.id=b.conversation_id WHERE b.conversation_id=$1 AND b.external_grant_id=$2 AND b.root_session_id=$3 AND c.harness_session_id=b.root_session_id AND c.application_id='system-agent' AND c.runtime_url=b.runtime_url AND c.application_revision=b.application_revision AND c.org_id=b.org_id AND c.project_id=b.project_id AND c.creator_id=b.actor_id)").bind(input.conversation_id).bind(grant.id).bind(&input.root_session_id).fetch_one(&state.pool).await?;
    if !exact {
        return Err(AppError::Forbidden);
    }
    let scoped = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        )),
        ..state.clone()
    };
    let conversation =
        conversations::load(&scoped, grant.actor_id, input.conversation_id, "read").await?;
    super::sources::revalidate_conversation(&scoped, grant.actor_id, input.conversation_id).await?;
    guard.commit().await?;
    Ok(Json(
        json!({"grant":grant,"conversationId":input.conversation_id,"rootSessionId":input.root_session_id,"applicationRevision":conversation.application_revision}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lifecycle {
    grant_id: Uuid,
    root_session_id: String,
}

/// Resolve by the exact original grant and root before generic MCP execution
/// can retrieve persisted events or return values. No transcript is returned.
async fn lifecycle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Lifecycle>,
) -> AppResult<Json<Value>> {
    let workspace = crate::team_work::workspace::bearer(&state, &headers).await?;
    if workspace.is_none() {
        agent_access::service_auth(&state, &headers).await?;
    }
    if !valid_session(&input.root_session_id) {
        return Err(AppError::Invalid("Provide the exact native root.".into()));
    }
    let grant = session_grant(&state, &workspace, input.grant_id).await?;
    crate::team_work::workspace::require_project(&workspace, grant.org_id, grant.project_id)?;
    let conversation: Uuid = sqlx::query_scalar("SELECT conversation_id FROM intelligence_external_native_sessions WHERE external_grant_id=$1 AND root_session_id=$2")
        .bind(input.grant_id).bind(&input.root_session_id).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    owner(
        State(state),
        headers,
        Json(Owner {
            conversation_id: conversation,
            root_session_id: input.root_session_id,
            grant_id: input.grant_id,
        }),
    )
    .await
}
