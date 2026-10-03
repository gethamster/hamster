//! Explicit abstract work completion. Native usage settlement and source proofs own the verdict.
use super::*;
use serde::Deserialize;
use sqlx::PgConnection;
#[path = "completion_closure.rs"]
mod closure;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Source {
    resource_id: Uuid,
    version: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Finish {
    invocation_id: Uuid,
    operation_id: String,
    summary: String,
    source_refs: Vec<Source>,
    #[serde(default)]
    receipt_refs: Vec<String>,
}
async fn evidence(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    request: &Value,
) -> AppResult<Value> {
    let sources: Vec<Source> = serde_json::from_value(request["sourceRefs"].clone())
        .map_err(|_| AppError::Invalid("Provide source references.".into()))?;
    let receipts: Vec<String> = serde_json::from_value(request["receiptRefs"].clone())
        .map_err(|_| AppError::Invalid("Provide receipt references.".into()))?;
    if sources.is_empty() || sources.len() > 64 || receipts.len() > 32 {
        return Err(AppError::Invalid(
            "Completion requires bounded source evidence.".into(),
        ));
    }
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    for source in sources {
        let version:Option<i64>=sqlx::query_scalar("SELECT r.version FROM resources r JOIN intelligence_context_sources s ON s.source_id=r.id AND s.org_id=r.org_id WHERE r.id=$1 AND r.org_id=$2 AND s.conversation_id=$3 AND s.source_version=$4 FOR SHARE OF r")
            .bind(source.resource_id).bind(ctx.organization_id).bind(conversation).bind(source.version).fetch_optional(&mut *conn).await?;
        if version != Some(source.version)
            || !crate::intelligence::knowledge::valid_source(state, conn, ctx, source.resource_id)
                .await?
        {
            return Err(AppError::Conflict(
                "Completion evidence changed or is inaccessible.".into(),
            ));
        }
    }
    let mut proven = Vec::new();
    for operation in receipts {
        crate::integrations::operations::validate_operation(&operation)?;
        let row=sqlx::query("SELECT resource_id,action,result FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND state='complete' FOR SHARE").bind(ctx.organization_id).bind(ctx.actor_id).bind(&operation).fetch_optional(&mut *conn).await?.ok_or(AppError::Conflict("An owning operation has not confirmed its receipt.".into()))?;
        let resource: Uuid = row.get("resource_id");
        if !crate::intelligence::knowledge::valid_source(state, conn, ctx, resource).await? {
            return Err(AppError::Forbidden);
        }
        // Retain the owning action and its confirmed receipt. It does not certify asynchronous Run completion.
        proven.push(json!({"operationId":operation,"resourceId":resource,"action":row.get::<String,_>("action"),"receipt":row.get::<Option<Value>,_>("result")}));
    }
    Ok(json!(proven))
}
pub(super) async fn request(
    state: &AppState,
    caller: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Finish =
        serde_json::from_value(args.clone()).map_err(|e| AppError::Invalid(e.to_string()))?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    if input.source_refs.is_empty()
        || input.source_refs.len() > 64
        || input.receipt_refs.len() > 32
        || input.summary.trim().is_empty()
        || input.summary.len() > 16000
    {
        return Err(AppError::Invalid(
            "Provide a bounded completion summary.".into(),
        ));
    }
    let (scoped, ctx, row) = invocations::context(state, input.invocation_id).await?;
    if caller.actor_id != ctx.actor_id
        || caller.organization_id != ctx.organization_id
        || caller.conversation_id != ctx.conversation_id
        || caller.automation_grant_id != ctx.automation_grant_id
        || caller.external_grant_id != ctx.external_grant_id
        || caller.audience != ctx.audience
        || !["agent.invoke", "agent.continue"].contains(&row.get::<String, _>("action").as_str())
        || row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
    {
        return Err(AppError::Forbidden);
    }
    let guard = match ctx.external_grant_id {
        Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
        None => None,
    };
    let mut tx = scoped.pool.begin().await?;
    c::signal_closure::lifecycle_authorized_in_tx(&scoped, &mut tx, &ctx, &row).await?;
    let frozen=sqlx::query("SELECT work_ref,target_version,target_id FROM intelligence_invocations WHERE id=$1 AND state='running' FOR UPDATE").bind(input.invocation_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Conflict("Work is no longer running.".into()))?;
    let mut request = args.clone();
    request["policyRevision"] = json!(ctx.policy_revision);
    request["audience"] = json!(ctx.audience);
    let previous = frozen.get::<Value, _>("work_ref")["completionRequest"].clone();
    if !previous.is_null() && previous != request {
        return Err(AppError::Conflict(
            "Retry the original completion request.".into(),
        ));
    }
    evidence(&scoped, &mut tx, &ctx, &request).await?;
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('completionRequest',$2::jsonb),updated_at=now() WHERE id=$1").bind(input.invocation_id).bind(request).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some(g) = guard {
        g.commit().await?;
    }
    Ok(
        json!({"invocationId":input.invocation_id,"state":"completion_pending","operationId":input.operation_id}),
    )
}
pub(super) async fn finalize(state: &AppState, id: Uuid) -> AppResult<Value> {
    let (mut scoped, mut ctx, mut row) = invocations::context(state, id).await?;
    if row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
    {
        return Err(AppError::Forbidden);
    }
    let request = row.get::<Value, _>("work_ref")["completionRequest"].clone();
    if request.is_null() {
        return Ok(json!({"invocationId":id,"state":"running"}));
    }
    let settled: bool=sqlx::query_scalar("SELECT count(*) FILTER(WHERE state='settled')>0 AND count(*) FILTER(WHERE state='reserved')=0 FROM intelligence_model_calls WHERE invocation_id=$1")
        .bind(id).fetch_one(&state.pool).await?;
    if !settled {
        return Ok(json!({"invocationId":id,"state":"completion_pending"}));
    }
    // Serialize with existing human delivery through its commit. This transaction
    // holds only the owning send mutex, never resource/grant/invocation row locks.
    let mut send_guard = scoped.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "agent-send:{}",
            ctx.conversation_id.ok_or(AppError::Forbidden)?
        ))
        .execute(&mut *send_guard)
        .await?;
    // Never hold authorization row locks across the native history request: the WORK history
    // route independently revalidates its recorded owner and current source authority.
    let history = crate::integrations::conversations::history_as(
        &scoped,
        ctx.actor_id,
        ctx.conversation_id.ok_or(AppError::Forbidden)?,
    )
    .await?;
    if history["agentSessionId"] != row.get::<Value, _>("work_ref")["sessionId"]
        || !closure::closed(
            &history,
            id,
            request["operationId"].as_str().ok_or(AppError::Forbidden)?,
            &[],
        )
    {
        return Ok(json!({"invocationId":id,"state":"completion_pending"}));
    }
    (scoped, ctx, row) = invocations::context(state, id).await?;
    if row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || row.get::<Value, _>("work_ref")["completionRequest"] != request
        || row.get::<Value, _>("work_ref")["sessionId"] != history["agentSessionId"]
    {
        return Err(AppError::Forbidden);
    }
    let guard = match ctx.external_grant_id {
        Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
        None => None,
    };
    let mut tx = scoped.pool.begin().await?;
    c::signal_closure::lifecycle_authorized_in_tx(&scoped, &mut tx, &ctx, &row).await?;
    let current = sqlx::query(
        "SELECT * FROM intelligence_invocations WHERE id=$1 AND state='running' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Conflict("Work changed before completion.".into()))?;
    let reference: Value = current.get("work_ref");
    if current.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || reference["sessionId"] != history["agentSessionId"]
        || reference["conversationId"]
            != ctx.conversation_id.ok_or(AppError::Forbidden)?.to_string()
        || reference["cancelConfirmed"] == true
        || !reference["nativeRuntimeTerminal"].is_null()
        || reference["completionRequest"] != request
    {
        return Err(AppError::Forbidden);
    }
    let fences:Vec<Value>=sqlx::query_scalar("SELECT request->'workContinuation' FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND resource_id=$3 AND request ? 'workContinuation' FOR SHARE")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(ctx.conversation_id).fetch_all(&mut *tx).await?;
    let mut required = Vec::new();
    for fence in fences {
        if fence["invocationId"] != id.to_string()
            || fence["grantId"]
                != ctx
                    .automation_grant_id
                    .ok_or(AppError::Forbidden)?
                    .to_string()
            || fence["sessionId"] != history["agentSessionId"]
            || fence["delivery"]["channelKind"] != "channel:work"
            || fence["delivery"]["channelName"] != "work"
            || fence["delivery"]["deliveryId"] != fence["deliveryId"]
        {
            return Err(AppError::Forbidden);
        }
        required.push(
            fence["deliveryId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or(AppError::Forbidden)?
                .to_owned(),
        );
    }
    if !closure::closed(
        &history,
        id,
        request["operationId"].as_str().ok_or(AppError::Forbidden)?,
        &required,
    ) {
        return Ok(json!({"invocationId":id,"state":"completion_pending"}));
    }
    // Reservation also locks this invocation, so no new provider call can slip between accounting and completion.
    let accounting=sqlx::query("SELECT coalesce(sum(input_actual),0)::bigint AS input,coalesce(sum(output_actual),0)::bigint AS output,count(*) FILTER(WHERE state='settled') AS settled,count(*) FILTER(WHERE state='reserved') AS pending FROM intelligence_model_calls WHERE invocation_id=$1").bind(id).fetch_one(&mut *tx).await?;
    let usage = json!({"inputTokens":accounting.get::<i64,_>("input"),"outputTokens":accounting.get::<i64,_>("output"),"settledCalls":accounting.get::<i64,_>("settled"),"pendingCalls":accounting.get::<i64,_>("pending")});
    if accounting.get::<i64, _>("pending") != 0 || accounting.get::<i64, _>("settled") == 0 {
        return Ok(json!({"invocationId":id,"state":"completion_pending"}));
    }
    let tokens = accounting
        .get::<i64, _>("input")
        .checked_add(accounting.get::<i64, _>("output"))
        .ok_or(AppError::Invalid("Invalid native usage.".into()))?;

    if request["policyRevision"] != ctx.policy_revision
        || request["audience"] != json!(ctx.audience)
        || current.get::<Value, _>("work_ref")["completionRequest"] != request
    {
        return Err(AppError::Conflict("Completion authority changed.".into()));
    }
    let version: Option<i64> =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(current.get::<Uuid, _>("target_id"))
            .bind(ctx.organization_id)
            .fetch_optional(&mut *tx)
            .await?;
    let expected = if crate::intelligence::routines::ceiling::finish_only(&ctx) {
        current.get::<Value, _>("work_ref")["signalClosure"]["afterVersion"]
            .as_i64()
            .ok_or(AppError::Forbidden)?
    } else {
        current.get("target_version")
    };
    if version != Some(expected) {
        return Err(AppError::Conflict("The work target changed.".into()));
    }
    let receipts = evidence(&scoped, &mut tx, &ctx, &request).await?;
    let exceeded = current.get::<String, _>("budget_kind") == "strict_tokens"
        && tokens > current.get::<i64, _>("max_tokens")
        || usage["settledCalls"].as_i64().unwrap_or(i64::MAX)
            > i64::from(current.get::<i32, _>("max_model_calls"));
    let state = if exceeded { "failed" } else { "complete" };
    let result = json!({"summary":request["summary"],"sourceRefs":request["sourceRefs"],"receipts":receipts,"usage":usage,"completionOperationId":request["operationId"],"budgetExceeded":exceeded});
    sqlx::query("UPDATE intelligence_invocations SET state=$2,result=$3,lease_id=NULL,lease_until=NULL,updated_at=now() WHERE id=$1").bind(id).bind(state).bind(&result).execute(&mut *tx).await?;
    events::emit_in_tx(&mut tx,ctx.organization_id,current.get("target_id"),"invocation.result",&format!("finish:{id}"),json!({"invocationId":id,"state":state,"tokensUsed":tokens,"completionOperationId":request["operationId"]})).await?;
    tx.commit().await?;
    send_guard.commit().await?;
    if let Some(g) = guard {
        g.commit().await?;
    }
    Ok(json!({"invocationId":id,"state":state,"result":result}))
}
pub(super) async fn pending(state: &AppState, args: &Value) -> AppResult<Value> {
    let (owner, legacy) = crate::intelligence::runtime_affinity::selection(args)?;
    let filter = crate::intelligence::runtime_affinity::selector("i", false, 1, 2);
    let rows=sqlx::query(&format!("SELECT i.id FROM intelligence_invocations i WHERE {filter} AND i.state='running' AND i.work_ref->'completionRequest' IS NOT NULL AND i.deadline>now() ORDER BY i.updated_at,i.id LIMIT 20")).bind(owner).bind(legacy).fetch_all(&state.pool).await?;
    let mut results = Vec::new();
    for row in rows {
        if !crate::intelligence::runtime_affinity::matches_invocation(state, args, row.get("id"))
            .await?
        {
            continue;
        }
        match finalize(state, row.get("id")).await {
            Ok(v) => results.push(v),
            Err(AppError::Forbidden | AppError::Conflict(_)) => {}
            Err(AppError::Unavailable(_)) => results.push(json!({"invocationId":row.get::<Uuid,_>("id"),"state":"completion_pending","reason":"closure_unavailable"})),
            Err(e) => return Err(e),
        }
    }
    Ok(json!({"completions":results}))
}
