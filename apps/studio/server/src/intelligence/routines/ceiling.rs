//! A finding routine uses its exact owning occurrence, never the broad agent.invoke defaults.
use super::*;
pub(crate) const MARKER: &str = "execution.signal_finding";
pub(crate) fn finish_only(ctx: &ExecutionContext) -> bool {
    ctx.automation_grant_id.is_some()
        && ctx.capabilities.iter().any(|c| c == "invocation.finish")
        && ctx
            .capabilities
            .iter()
            .all(|c| matches!(c.as_str(), "invocation.finish" | "invocation.get"))
}
/// Returns the sole original occurrence for an approved Signals grant, or none for legacy work.
pub(crate) async fn original(
    state: &AppState,
    ctx: &ExecutionContext,
) -> AppResult<Option<sqlx::postgres::PgRow>> {
    let Some(grant) = ctx.automation_grant_id else {
        return Ok(None);
    };
    let proposal:Option<Value>=sqlx::query_scalar("SELECT proposal FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'").bind(ctx.organization_id).bind(grant).fetch_optional(&state.pool).await?;
    let Some(proposal) = proposal else {
        return Ok(None);
    };
    if proposal.get("trigger").is_none() {
        return Ok(None);
    }
    let rows=sqlx::query("SELECT i.*,r.trigger,o.source_ref,o.source_event_id,o.source_event_hash,r.paused FROM intelligence_invocations i JOIN intelligence_routine_occurrences o ON o.invocation_id=i.id JOIN intelligence_routines r ON r.id=o.routine_id AND r.org_id=i.org_id AND r.actor_id=i.actor_id AND r.grant_id=i.grant_id AND r.target_id=i.target_id JOIN agent_conversations ac ON ac.id::text=i.work_ref->>'conversationId' AND ac.org_id=i.org_id AND ac.automation_grant_id=i.grant_id AND ac.harness_session_id=i.work_ref->>'sessionId' AND ac.application_id='system-agent' WHERE i.org_id=$1 AND i.actor_id=$2 AND i.grant_id=$3 AND i.work_ref->>'conversationId'=$4")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(grant).bind(ctx.conversation_id.ok_or(AppError::Forbidden)?.to_string()).fetch_all(&state.pool).await?;
    if rows.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let row = rows.into_iter().next().unwrap();
    let trigger: Trigger =
        serde_json::from_value(row.get("trigger")).map_err(|_| AppError::Forbidden)?;
    trigger.validate(ctx, row.get("target_id"), &row.get::<Value, _>("arguments"))?;
    let reference: Value = row.get("work_ref");
    if row.get::<bool, _>("paused")
        || row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || reference["cancelConfirmed"] == true
        || !reference["nativeRuntimeTerminal"].is_null()
        || reference["signalTriggerHash"] != c::digest(&json!(trigger))?
        || reference["signalEvent"]
            != row
                .get::<Option<Value>, _>("source_ref")
                .ok_or(AppError::Forbidden)?
        || proposal["trigger"] != json!(trigger)
        || proposal["arguments"] != strip_internal(row.get("arguments"))
        || reference["externalGrantId"] != json!(ctx.external_grant_id)
        || !matches!(reference["sessionId"].as_str(),Some(s) if !s.is_empty())
    {
        return Err(AppError::Forbidden);
    }
    Ok(Some(row))
}
fn strip_internal(mut arguments: Value) -> Value {
    if let Some(map) = arguments.as_object_mut() {
        map.remove("_foundryExternalGrantId");
    }
    arguments
}
pub(crate) async fn apply(state: &AppState, ctx: &mut ExecutionContext) -> AppResult<bool> {
    let Some(mut row) = original(state, ctx).await? else {
        return Ok(false);
    };
    let mut reference: Value = row.get("work_ref");
    if reference["signalClosure"].is_null() && !reference["signalFeedbackIntent"].is_null() {
        let current: Option<i64> =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                .bind(row.get::<Uuid, _>("target_id"))
                .bind(ctx.organization_id)
                .fetch_optional(&state.pool)
                .await?;
        if current != Some(row.get("target_version")) {
            // Reconcile only original committed receipts. Never repeat the business command after a lost response.
            c::signal_closure::record(state, ctx, &reference["signalFeedbackIntent"]).await?;
            row = original(state, ctx).await?.ok_or(AppError::Forbidden)?;
            reference = row.get("work_ref");
        }
    }
    let closing = !reference["signalClosure"].is_null();
    if closing {
        let mut tx = state.pool.begin().await?;
        c::signal_closure::authorize_in_tx(state, &mut tx, ctx, &row).await?;
        tx.commit().await?;
        ctx.capabilities
            .retain(|cap| matches!(cap.as_str(), "invocation.finish" | "invocation.get"));
    } else {
        let mut tx = state.pool.begin().await?;
        c::grant_authorized(
            state,
            &mut tx,
            ctx,
            row.get("grant_id"),
            row.get("target_id"),
            "agent.invoke",
        )
        .await?;
        tx.commit().await?;
        let version: Option<i64> =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                .bind(row.get::<Uuid, _>("target_id"))
                .bind(ctx.organization_id)
                .fetch_optional(&state.pool)
                .await?;
        if version != Some(row.get("target_version")) {
            return Err(AppError::Forbidden);
        }
        let trigger: Trigger =
            serde_json::from_value(row.get("trigger")).map_err(|_| AppError::Forbidden)?;
        narrow(ctx, &trigger);
    }
    Ok(closing)
}
pub(crate) fn permits(ctx: &ExecutionContext, cap: &str, args: &Value) -> AppResult<()> {
    if finish_only(ctx) {
        if !matches!(cap, "context" | "invocation.get" | "invocation.finish") {
            return Err(AppError::Forbidden);
        }
    } else if ctx.capabilities.iter().any(|c| c == MARKER)
        && !(cap == "context"
            || super::super::automation_permits("knowledge.read", cap)
            || cap == "invocation.finish"
            || cap == "workspace.command" && args["action"] == "feedback")
    {
        return Err(AppError::Forbidden);
    }
    if ctx.capabilities.iter().any(|c| c == MARKER)
        && cap != "context"
        && !ctx.capabilities.iter().any(|c| c == cap)
    {
        return Err(AppError::Forbidden);
    }
    if cap.starts_with("execution.") {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
pub(crate) async fn own_get(
    state: &AppState,
    ctx: &ExecutionContext,
    cap: &str,
    args: &Value,
) -> AppResult<()> {
    if cap == "invocation.get" && (finish_only(ctx) || ctx.capabilities.iter().any(|c| c == MARKER))
    {
        let row = original(state, ctx).await?.ok_or(AppError::Forbidden)?;
        if c::id(args, "id")? != row.get::<Uuid, _>("id") {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}

pub(crate) fn narrow(ctx: &mut ExecutionContext, trigger: &Trigger) {
    let feedback =
        matches!(trigger,Trigger::Signals {actions:Some(a),..} if a==&vec!["feedback".to_string()]);
    ctx.capabilities.retain(|cap| {
        super::super::automation_permits("knowledge.read", cap)
            || cap == "invocation.finish"
            || (feedback && cap == "workspace.command")
    });
    ctx.capabilities.push(MARKER.into());
}
