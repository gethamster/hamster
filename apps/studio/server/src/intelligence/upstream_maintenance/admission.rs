use super::*;
use crate::{
    AppState,
    intelligence::{ExecutionContext, coordination as c},
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;

/// Derive Delivery authority from the original owning invocation, never a workspace payload.
pub(crate) async fn for_command(
    state: &AppState,
    ctx: &ExecutionContext,
    action: &str,
) -> AppResult<Option<Binding>> {
    if !["build", "feedback", "retry", "answer_question", "stop"].contains(&action)
        || ctx.automation_grant_id.is_none()
    {
        return Ok(None);
    }
    let grant = ctx.automation_grant_id.ok_or(AppError::Forbidden)?;
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    let proposal: Option<Value> = sqlx::query_scalar("SELECT proposal FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'")
        .bind(ctx.organization_id).bind(grant).fetch_optional(&state.pool).await?;
    let rows = sqlx::query("SELECT i.*,r.id AS routine_id,r.paused,r.arguments AS routine_arguments,o.occurrence_key,g.expires_at AS grant_expiry FROM intelligence_invocations i JOIN intelligence_routine_occurrences o ON o.invocation_id=i.id JOIN intelligence_routines r ON r.id=o.routine_id AND r.grant_id=i.grant_id JOIN intelligence_automation_grants g ON g.id=i.grant_id WHERE i.org_id=$1 AND i.grant_id=$2 AND i.actor_id=$3 AND i.work_ref->>'conversationId'=$4")
        .bind(ctx.organization_id).bind(grant).bind(ctx.actor_id).bind(conversation.to_string())
        .fetch_all(&state.pool).await?;
    // Ordinary calendar routines retain their existing submission behavior.
    let marked = proposal
        .as_ref()
        .is_some_and(|p| p["arguments"].get("upstreamMaintenance").is_some())
        || rows.iter().any(|row| {
            row.get::<Value, _>("arguments")
                .get("upstreamMaintenance")
                .is_some()
        });
    if !marked {
        return Ok(None);
    }
    if rows.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let row = &rows[0];
    let args: Value = row.get("arguments");
    let action: String = row.get("action");
    validate_arguments(&action, &args)?;
    let proposal = proposal.ok_or(AppError::Forbidden)?;
    let original = &args["upstreamMaintenance"];
    if row.get::<bool, _>("paused")
        || row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || row.get::<Value, _>("work_ref")["cancelConfirmed"] == true
        || !row.get::<Value, _>("work_ref")["nativeRuntimeTerminal"].is_null()
        || row.get::<Value, _>("routine_arguments")["upstreamMaintenance"] != *original
        || proposal["arguments"]["upstreamMaintenance"] != *original
        || proposal["action"] != action
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    c::grant_authorized(state, &mut tx, ctx, grant, row.get("target_id"), &action).await?;
    tx.commit().await?;
    let approved: ApprovedMaintenance =
        serde_json::from_value(original.clone()).map_err(|_| AppError::Forbidden)?;
    approved.validate()?;
    let snapshot =
        super::sources::freeze(state, row.get("id"), &approved.upstream_repositories).await?;
    let mut tx = state.pool.begin().await?;
    c::grant_authorized(state, &mut tx, ctx, grant, row.get("target_id"), &action).await?;
    // Discovery may block on upstream I/O; it cannot extend the supervisor's admission window.
    let still_running: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_invocations i JOIN intelligence_routines r ON r.id=$2 WHERE i.id=$1 AND i.state='running' AND i.deadline>clock_timestamp() AND COALESCE(i.work_ref->'cancelConfirmed','false'::jsonb)<>'true'::jsonb AND COALESCE(i.work_ref->'nativeRuntimeTerminal','null'::jsonb)='null'::jsonb AND NOT r.paused AND r.arguments->'upstreamMaintenance'=$3::jsonb)")
        .bind(row.get::<Uuid,_>("id")).bind(row.get::<Uuid,_>("routine_id")).bind(original)
        .fetch_one(&mut *tx).await?;
    if !still_running {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    let expires_at = row.get::<DateTime<Utc>, _>("grant_expiry").timestamp();
    if snapshot.collected_until > expires_at {
        return Err(AppError::Forbidden);
    }
    Ok(Some(Binding {
        schema_version: 1,
        policy_id: approved.policy_id,
        policy_revision: approved.policy_revision,
        automation_grant_id: grant,
        routine_id: row.get("routine_id"),
        occurrence_id: row.get("occurrence_key"),
        invocation_id: row.get("id"),
        // The worker grant survives the bounded supervisor window, never the owning grant.
        expires_at,
        collected_until: snapshot.collected_until,
        upstreams: snapshot.upstreams,
        budget: approved.budget,
    }))
}
