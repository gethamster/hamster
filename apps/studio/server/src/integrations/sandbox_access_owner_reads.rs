//! User reads of current owner placements, separate from owner lifecycle authority.
use super::{AppError, AppResult, AuthorizationRequest};
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// The current owner placement a member's request names.
pub(super) struct Owner {
    pub resource: Uuid,
    pub binding: Value,
    /// Whether the actor started the thread; always, for a team workspace.
    pub starter: bool,
    /// Whether the request's `forward_port` is one the thread's current generation
    /// declared; never, for a team workspace.
    pub forward_declared: bool,
}

pub(super) async fn active(
    tx: &mut Transaction<'_, Postgres>,
    input: &AuthorizationRequest,
    project: Option<Uuid>,
) -> AppResult<Option<Owner>> {
    if !matches!(input.action.as_str(), "read" | "execute") {
        return Ok(None);
    }
    let (row, template) = if input.sandbox_ref.starts_with("tw-") {
        // Only the actor's own Chief in this project admits its shared workspace.
        let row = sqlx::query("SELECT b.id,b.generation,b.sandbox_id,b.project_id AS resource_id,w.project_id,true AS starter,false AS forward_declared FROM team_workspace_bindings b JOIN team_workspaces w ON w.project_id=b.project_id AND w.generation=b.generation JOIN agent_conversations c ON c.project_id=w.project_id AND c.org_id=w.org_id WHERE c.id=$1 AND c.org_id=$2 AND c.creator_id=$3 AND c.application_id='system-agent' AND NOT EXISTS(SELECT 1 FROM team_work t WHERE t.conversation_id=c.id) AND b.project_id=$4 AND b.sandbox_name=$5 AND b.sandbox_id=w.sandbox_id AND b.sandbox_name=w.sandbox_name AND b.state='active' AND w.phase IN ('active','idle')")
            .bind(input.conversation_id).bind(input.organization_id).bind(input.actor_id).bind(project).bind(&input.sandbox_ref)
            .fetch_optional(&mut **tx).await?;
        (row, "team-workspace")
    } else if input.sandbox_ref.starts_with("tm-") {
        // Any member may ask; the caller decides what one who did not start the
        // thread gets. A preview's port must be one this generation's agent declared.
        let row = sqlx::query("SELECT b.id,b.generation,b.sandbox_id,b.thread_id AS resource_id,w.project_id,w.actor_id=$6 AS starter,COALESCE($7=ANY(b.preview_ports),false) AS forward_declared FROM team_delivery_bindings b JOIN team_delivery_environments e ON e.thread_id=b.thread_id AND e.generation=b.generation JOIN team_work w ON w.thread_id=e.thread_id WHERE w.conversation_id=$1 AND w.org_id=$2 AND w.project_id=$3 AND b.sandbox_name=$4 AND b.sandbox_id=e.sandbox_id AND b.sandbox_name=e.sandbox_name AND b.state='active' AND e.phase='active' AND ($5::bigint IS NULL OR $5=ANY(b.preview_ports))")
            .bind(input.conversation_id).bind(input.organization_id).bind(project).bind(&input.sandbox_ref).bind(input.port.map(i64::from)).bind(input.actor_id).bind(input.forward_port.map(i64::from))
            .fetch_optional(&mut **tx).await?;
        (row, "thread-minion")
    } else {
        return Ok(None);
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let sandbox: String = row.get("sandbox_id");
    let sandbox = Uuid::parse_str(&sandbox).map_err(|_| AppError::Forbidden)?;
    let generation: i64 = row.get("generation");
    if sandbox.is_nil() || generation <= 0 {
        return Err(AppError::Forbidden);
    }
    Ok(Some(Owner {
        resource: row.get("resource_id"),
        binding: json!({
            "binding_id":row.get::<Uuid,_>("id"), "generation":generation,
            "sandbox_id":sandbox, "workload_template":template,
            "project_id":row.get::<Uuid,_>("project_id")
        }),
        starter: row.get("starter"),
        forward_declared: row.get("forward_declared"),
    }))
}
