//! Conversations follow the organization's current Agent.
//!
//! An Agent update keeps the previous owner running only so its conversations can
//! continue. Once such a conversation is idle it moves to the current owner: its harness
//! session generation ends and the next message starts a new session on the current
//! Agent, seeded with the conversation's recent turns from Studio's transcript
//! (ADR 0008). Retained owners therefore drain, and the installation can retire them.
//!
//! A conversation in a team workspace needs no owner to finish it. Studio reaches it
//! through the workspace's binding and signs for the revision that generation booted
//! with (`Route::revision`), so it follows the current Agent at once and keeps its
//! session ([`follow_workspaces`]). Otherwise a workspace that stays up across releases
//! would name one retained owner after another, and a Standalone installation has only
//! a few ports for them.
use super::clients::OrganizationExecution;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

/// How often idle conversations are moved.
pub const INTERVAL_SECONDS: u64 = 300;
/// A conversation active more recently than this may still have a turn running.
const IDLE_MINUTES: i64 = 15;
/// An unreconciled delivery older than this is not in flight: its response was lost long
/// ago, and leaving it would pin the conversation to a retained owner indefinitely.
pub(crate) const UNCERTAIN_MINUTES: i32 = 60;
/// Recorded on the ended session generation.
const REASON: &str = "owner_retired";

/// The configured current owner of each organization.
fn current(raw: &str) -> AppResult<Vec<(Uuid, OrganizationExecution)>> {
    let mappings: HashMap<Uuid, OrganizationExecution> =
        serde_json::from_str(raw).map_err(|_| {
            crate::error::AppError::Unavailable(
                "Organization execution configuration is invalid.".into(),
            )
        })?;
    Ok(mappings
        .into_iter()
        .filter(|(_, route)| route.application_id == "system-agent" && !route.revision.is_empty())
        .collect())
}

/// Advances an unstarted Chief to the grant its shared workspace currently accepts.
/// The caller holds the conversation send lock and organization policy guard. Use a
/// separate connection because session creation commits its binding outside that guard.
pub(crate) async fn refresh_unstarted_workspace(
    state: &AppState,
    conversation: &mut super::conversations::Conversation,
) -> AppResult<()> {
    if conversation.thread.is_some()
        || conversation.project.is_none()
        || conversation.minion.is_none()
        || conversation.application_id != "system-agent"
    {
        return Ok(());
    }
    let current = super::clients::organization_execution(conversation.org)?;
    if current.tenant_id != conversation.tenant
        || current.project_id != conversation.backend_project
    {
        return Err(AppError::Conflict(
            "The workspace execution scope changed.".into(),
        ));
    }
    if conversation.runtime_url == current.runtime_url
        && conversation.application_revision.as_deref() == Some(current.revision.as_str())
    {
        return Ok(());
    }
    let updated = sqlx::query("UPDATE agent_conversations SET runtime_url=$3,application_revision=$4 WHERE id=$1 AND org_id=$2 AND harness_session_id IS NULL AND application_id='system-agent' AND thread_id IS NULL AND NOT isolated")
        .bind(conversation.id).bind(conversation.org).bind(&current.runtime_url).bind(&current.revision).execute(&state.pool).await?;
    if updated.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "The conversation session changed before dispatch.".into(),
        ));
    }
    conversation.runtime_url = current.runtime_url;
    conversation.application_revision = Some(current.revision);
    Ok(())
}

/// Stamps the conversations of serving team workspaces with the organization's current
/// owner, keeping their sessions. Returns how many changed.
///
/// Only a workspace whose current generation has a recorded revision counts: there the
/// conversation's own revision is not what Studio signs. An external agent's native
/// session stays bound to the owner of its root session.
pub(crate) async fn follow_workspaces(
    connection: &mut sqlx::PgConnection,
    org: Uuid,
    route: &OrganizationExecution,
) -> AppResult<u64> {
    Ok(sqlx::query(
        "UPDATE agent_conversations c SET runtime_url=$2,application_revision=$3
         WHERE c.org_id=$1 AND c.application_id='system-agent'
           AND (c.runtime_url IS DISTINCT FROM $2 OR c.application_revision IS DISTINCT FROM $3)
           AND c.project_id IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM team_work w WHERE w.conversation_id=c.id)
           AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions n WHERE n.conversation_id=c.id)
           AND EXISTS(SELECT 1 FROM team_workspaces w
                      JOIN team_workspace_bindings b ON b.project_id=w.project_id AND b.generation=w.generation AND b.state='active'
                      WHERE w.project_id=c.project_id AND w.phase IN ('starting','active','idle') AND b.application_revision IS NOT NULL)",
    )
    .bind(org)
    .bind(&route.runtime_url)
    .bind(&route.revision)
    .execute(connection)
    .await?
    .rows_affected())
}

/// Moves every idle conversation still stamped with another owner. Returns how many moved.
pub async fn move_idle(state: &AppState) -> AppResult<u64> {
    let Ok(raw) = studio_core::env::var("STUDIO_ORGANIZATION_EXECUTION_JSON") else {
        return Ok(0);
    };
    let mut moved = 0;
    for (org, route) in current(&raw)? {
        // On its own: a failure in the moves below must not undo it, and its rows must
        // not stay locked while they run.
        let followed = follow_workspaces(&mut *state.pool.acquire().await?, org, &route).await?;
        if followed > 0 {
            tracing::info!(followed, "workspace conversations follow the current Agent");
        }
        let mut tx = state.pool.begin().await?;
        // Idle: no message delivery in flight or recently unreconciled, no recent session activity,
        // not a native external session (bound to its root session's owner) and not a
        // delivery thread's conversation (its sandbox keeps the grant it booted with).
        // A Chief conversation moves here only when its workspace is not serving a
        // generation with a recorded revision; otherwise it followed above.
        let rows = sqlx::query(
            "SELECT c.id,c.harness_session_id FROM agent_conversations c
             WHERE c.org_id=$1 AND c.application_id='system-agent'
               AND (c.runtime_url<>$2 OR c.application_revision IS DISTINCT FROM $3)
               AND NOT EXISTS(SELECT 1 FROM backend_operations o WHERE o.resource_id=c.id AND o.action='agent_message' AND (o.state='dispatching' OR (o.state='pending' AND o.request->>'browserAdmission'='true') OR (o.state='unknown' AND (o.request->>'browserAdmission'='true' OR o.updated_at>now()-make_interval(mins=>$5)))))
               AND NOT EXISTS(SELECT 1 FROM conversation_sessions s WHERE s.conversation_id=c.id AND s.state='active' AND s.last_activity_at>now()-make_interval(mins=>$4))
               AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions n WHERE n.conversation_id=c.id)
               AND NOT EXISTS(SELECT 1 FROM team_work w WHERE w.conversation_id=c.id)
             ORDER BY c.created_at LIMIT 500
             FOR UPDATE OF c SKIP LOCKED",
        )
        .bind(org)
        .bind(&route.runtime_url)
        .bind(&route.revision)
        .bind(IDLE_MINUTES as i32)
        .bind(UNCERTAIN_MINUTES)
        .fetch_all(&mut *tx)
        .await?;
        for row in &rows {
            let id: Uuid = row.get("id");
            sqlx::query("UPDATE conversation_sessions SET state='ended',ended_reason=$2,ended_at=now() WHERE conversation_id=$1 AND state='active'")
                .bind(id)
                .bind(REASON)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE agent_conversations SET runtime_url=$2,application_revision=$3,harness_session_id=NULL WHERE id=$1")
                .bind(id)
                .bind(&route.runtime_url)
                .bind(&route.revision)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        moved += rows.len() as u64;
    }
    if moved > 0 {
        tracing::info!(moved, "conversations moved to the current Agent");
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::current;
    use serde_json::json;

    #[test]
    fn only_configured_system_agent_owners_are_current() {
        let org = uuid::Uuid::new_v4();
        let raw = json!({org.to_string(): {"tenantId":"t","projectId":"p","runtimeUrl":"http://127.0.0.1:17400/","applicationId":"system-agent","revision":"source:abc"}}).to_string();
        let owners = current(&raw).unwrap();
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].0, org);
        assert_eq!(owners[0].1.runtime_url, "http://127.0.0.1:17400/");
        assert!(current("{not json").is_err());
    }
}
