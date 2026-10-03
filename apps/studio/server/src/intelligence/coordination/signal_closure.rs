//! One confirmed feedback effect permits only the original invocation's closing rounds.
use super::super::{knowledge, routines::ceiling};
use super::*;

pub(crate) async fn prepare(
    state: &AppState,
    ctx: &ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    let row = ceiling::original(state, ctx)
        .await?
        .ok_or(AppError::Forbidden)?;
    let reference: Value = row.get("work_ref");
    let target: Uuid = row.get("target_id");
    let version: i64 = row.get("target_version");
    if args["action"] != "feedback"
        || id(args, "threadId")? != target
        || args["expectedVersion"] != version
        || args["payload"]["findingIds"] != json!([reference["signalEvent"]["findingId"]])
        || args["payload"]["commit"] != reference["signalEvent"]["acceptedCommit"]
        || args["payload"]
            .get("runId")
            .is_some_and(|v| *v != reference["signalEvent"]["runId"])
        || !reference["signalClosure"].is_null()
    {
        return Err(AppError::Forbidden);
    }
    let op = operation(args)?;
    let mut tx = state.pool.begin().await?;
    grant_authorized(
        state,
        &mut tx,
        ctx,
        row.get("grant_id"),
        target,
        "agent.invoke",
    )
    .await?;
    let routine=sqlx::query("SELECT r.paused,r.trigger FROM intelligence_routines r JOIN intelligence_routine_occurrences o ON o.routine_id=r.id WHERE o.invocation_id=$1 FOR SHARE OF r").bind(row.get::<Uuid,_>("id")).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    if routine.get::<bool, _>("paused")
        || routine.get::<Value, _>("trigger") != row.get::<Value, _>("trigger")
    {
        return Err(AppError::Forbidden);
    }
    let current = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(row.get::<Uuid, _>("id"))
        .fetch_one(&mut *tx)
        .await?;
    let live: Value = current.get("work_ref");
    let current_version: Option<i64> =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(target)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *tx)
            .await?;
    if current.get::<String, _>("state") != "running"
        || current.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || live["cancelConfirmed"] == true
        || !live["nativeRuntimeTerminal"].is_null()
        || live["conversationId"] != reference["conversationId"]
        || live["sessionId"] != reference["sessionId"]
        || live["signalEvent"] != reference["signalEvent"]
        || live["signalTriggerHash"] != reference["signalTriggerHash"]
        || current_version != Some(version)
    {
        return Err(AppError::Forbidden);
    }
    let used: i64 =
        sqlx::query_scalar("SELECT count(*) FROM intelligence_model_calls WHERE invocation_id=$1")
            .bind(row.get::<Uuid, _>("id"))
            .fetch_one(&mut *tx)
            .await?;
    if i64::from(current.get::<i32, _>("max_model_calls")) - used < 2 {
        return Err(AppError::Conflict("Insufficient approved rounds remain to confirm feedback and finish. Request a new reviewed scope.".into()));
    }
    let intent = json!({"invocationId":row.get::<Uuid,_>("id"),"operationId":op,"arguments":args,"argumentsHash":digest(args)?,"beforeVersion":version,"signalTriggerHash":reference["signalTriggerHash"],"signalEvent":reference["signalEvent"]});
    let old = current.get::<Value, _>("work_ref")["signalFeedbackIntent"].clone();
    if !old.is_null() && old != intent {
        return Err(AppError::Conflict(
            "Reconcile the original feedback operation.".into(),
        ));
    }
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref||jsonb_build_object('signalFeedbackIntent',$2::jsonb) WHERE id=$1").bind(row.get::<Uuid,_>("id")).bind(&intent).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(intent)
}
pub(crate) async fn record(
    state: &AppState,
    ctx: &ExecutionContext,
    intent: &Value,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    authorize(
        state,
        &mut tx,
        ctx,
        id(&intent["arguments"], "threadId")?,
        "read",
    )
    .await?;
    let row = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(id(intent, "invocationId")?)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<Value, _>("work_ref")["signalFeedbackIntent"] != *intent {
        return Err(AppError::Forbidden);
    }
    let mut reference: Value = row.get("work_ref");
    reference["signalClosure"] = receipt_in_tx(&mut tx, ctx, &row, intent).await?;
    validate_in_tx(state, &mut tx, ctx, &row, &reference).await?;
    let captured=sqlx::query("UPDATE intelligence_context_sources SET source_version=$5,observed_at=now() WHERE org_id=$1 AND conversation_id=$2 AND source_id=$3 AND actor_id=$6 AND policy_revision=$7 AND source_version IN($4,$5)")
        .bind(ctx.organization_id).bind(ctx.conversation_id.ok_or(AppError::Forbidden)?).bind(row.get::<Uuid,_>("target_id"))
        .bind(row.get::<i64,_>("target_version")).bind(reference["signalClosure"]["afterVersion"].as_i64().ok_or(AppError::Forbidden)?)
        .bind(ctx.actor_id).bind(ctx.policy_revision).execute(&mut *tx).await?;
    if captured.rows_affected() != 1 {
        return Err(AppError::Forbidden);
    }
    sqlx::query("UPDATE intelligence_invocations SET work_ref=$2,updated_at=now() WHERE id=$1")
        .bind(row.get::<Uuid, _>("id"))
        .bind(reference)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
async fn receipt_in_tx(
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    row: &sqlx::postgres::PgRow,
    intent: &Value,
) -> AppResult<Value> {
    let op = operation(intent)?;
    let command=sqlx::query("SELECT kind,request,state,result FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 FOR SHARE")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(op).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    let args = &intent["arguments"];
    let expected = json!({"threadId":args["threadId"],"action":"feedback","payload":args["payload"],"expectedVersion":args["expectedVersion"]});
    let owner=sqlx::query("SELECT resource_id,action,request,state,result FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 FOR SHARE")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(op).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    let target: Uuid = row.get("target_id");
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(target)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::Forbidden)?;
    if command.get::<String, _>("kind") != "external:feedback"
        || command.get::<String, _>("state") != "complete"
        || command.get::<Value, _>("request") != expected
        || command.get::<Option<Value>, _>("result").is_none()
        || owner.get::<Uuid, _>("resource_id") != target
        || owner.get::<String, _>("action") != "feedback"
        || owner.get::<String, _>("state") != "complete"
        || owner.get::<Option<Value>, _>("result") != command.get::<Option<Value>, _>("result")
        || owning_payload(owner.get("request")) != args["payload"]
        || intent["beforeVersion"] != row.get::<i64, _>("target_version")
        || version
            != row
                .get::<i64, _>("target_version")
                .checked_add(1)
                .ok_or(AppError::Forbidden)?
    {
        return Err(AppError::Forbidden);
    }
    Ok(
        json!({"operationId":op,"invocationId":row.get::<Uuid,_>("id"),"targetId":target,"beforeVersion":intent["beforeVersion"],"afterVersion":version,"argumentsHash":intent["argumentsHash"],"receiptHash":digest(&json!(owner.get::<Option<Value>,_>("result")))?,"signalTriggerHash":intent["signalTriggerHash"],"signalEvent":intent["signalEvent"]}),
    )
}
pub(crate) async fn authorize_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    row: &sqlx::postgres::PgRow,
) -> AppResult<()> {
    validate_in_tx(state, conn, ctx, row, &row.get::<Value, _>("work_ref")).await
}
async fn validate_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    row: &sqlx::postgres::PgRow,
    reference: &Value,
) -> AppResult<()> {
    let target: Uuid = row.get("target_id");
    authorize(state, conn, ctx, target, "read").await?;
    let grant = sqlx::query(
        "SELECT * FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2 FOR UPDATE",
    )
    .bind(row.get::<Uuid, _>("grant_id"))
    .bind(ctx.organization_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::Forbidden)?;
    if grant
        .get::<Option<DateTime<Utc>>, _>("revoked_at")
        .is_some()
        || grant.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
        || grant.get::<Uuid, _>("executor_id") != ctx.actor_id
        || grant.get::<Uuid, _>("issuer_id") != ctx.initiating_actor_id
        || grant.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || grant.get::<Uuid, _>("target_id") != target
        || grant.get::<String, _>("action") != "agent.invoke"
        || ctx.automation_grant_id != Some(row.get("grant_id"))
        || row.get::<Uuid, _>("org_id") != ctx.organization_id
        || row.get::<Uuid, _>("actor_id") != ctx.actor_id
        || row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || reference["conversationId"] != json!(ctx.conversation_id)
        || reference["externalGrantId"] != json!(ctx.external_grant_id)
        || reference["cancelConfirmed"] == true
        || !reference["nativeRuntimeTerminal"].is_null()
        || reference["signalClosure"].is_null()
        || reference["signalFeedbackIntent"].is_null()
    {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .require_delegation_in_tx(
            conn,
            grant.get("issuer_id"),
            ctx.organization_id,
            target,
            &["execute".into()],
        )
        .await?;
    let request=sqlx::query("SELECT * FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized' FOR SHARE").bind(ctx.organization_id).bind(row.get::<Uuid,_>("grant_id")).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    let proposal: Value = request.get("proposal");
    let trigger: super::super::routines::Trigger =
        serde_json::from_value(proposal["trigger"].clone()).map_err(|_| AppError::Forbidden)?;
    trigger.validate(ctx, target, &row.get::<Value, _>("arguments"))?;
    if reference["signalTriggerHash"] != digest(&json!(trigger))?
        || reference["signalClosure"]["signalTriggerHash"] != reference["signalTriggerHash"]
        || reference["signalClosure"]["signalEvent"] != reference["signalEvent"]
        || request.get::<Uuid, _>("actor_id") != ctx.actor_id
        || request.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || request.get::<Option<Uuid>, _>("external_grant_id") != ctx.external_grant_id
        || request.get::<String, _>("request_hash") != grant.get::<String, _>("request_hash")
        || digest(&proposal)? != request.get::<String, _>("request_hash")
        || receipt_in_tx(conn, ctx, row, &reference["signalFeedbackIntent"]).await?
            != reference["signalClosure"]
    {
        return Err(AppError::Forbidden);
    }
    for source in request
        .get::<Value, _>("source_refs")
        .as_array()
        .ok_or(AppError::Forbidden)?
    {
        let source_id = id(source, "id")?;
        authorize(state, conn, ctx, source_id, "read").await?;
        let actual: Option<i64> =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
                .bind(source_id)
                .bind(ctx.organization_id)
                .fetch_optional(&mut *conn)
                .await?;
        let expected = if source_id == target {
            reference["signalClosure"]["afterVersion"].as_i64()
        } else {
            source["version"].as_i64()
        };
        if actual != expected
            || (source["closureOnly"] != true
                && !knowledge::valid_source(state, conn, ctx, source_id).await?)
        {
            return Err(AppError::Forbidden);
        }
    }
    let fresh = sqlx::query(
        "SELECT work_ref,state,deadline FROM intelligence_invocations WHERE id=$1 FOR SHARE",
    )
    .bind(row.get::<Uuid, _>("id"))
    .fetch_one(&mut *conn)
    .await?;
    let live: Value = fresh.get("work_ref");
    if live["cancelConfirmed"] == true
        || !live["nativeRuntimeTerminal"].is_null()
        || live["conversationId"] != reference["conversationId"]
        || live["sessionId"] != reference["sessionId"]
        || live["signalEvent"] != reference["signalEvent"]
        || live["signalTriggerHash"] != reference["signalTriggerHash"]
        || fresh.get::<Value, _>("work_ref")["signalFeedbackIntent"]
            != reference["signalFeedbackIntent"]
        || fresh.get::<String, _>("state") != "running"
        || fresh.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

fn owning_payload(mut request: Value) -> Value {
    if let Some(map) = request.as_object_mut() {
        map.remove("upstreamRequest");
    }
    request
}
/// Mount only the already-approved records for internal completion proof, never model reads.
pub(crate) async fn proof_state_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    row: &sqlx::postgres::PgRow,
) -> AppResult<AppState> {
    let refs:Value=sqlx::query_scalar("SELECT source_refs FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'").bind(ctx.organization_id).bind(row.get::<Uuid,_>("grant_id")).fetch_one(&mut *conn).await?;
    let target: Uuid = row.get("target_id");
    let post = row.get::<Value, _>("work_ref")["signalClosure"]["afterVersion"]
        .as_i64()
        .ok_or(AppError::Forbidden)?;
    let mut sources = Vec::new();
    for source in refs.as_array().ok_or(AppError::Forbidden)? {
        let resource = id(source, "id")?;
        sources.push((
            resource,
            if resource == target {
                post
            } else {
                source["version"].as_i64().ok_or(AppError::Forbidden)?
            },
        ));
    }
    Ok(AppState {
        authz: std::sync::Arc::new(
            state
                .authz
                .within_resource(ctx.organization_id, target)
                .within_approved_read_sources(ctx.organization_id, sources)?,
        ),
        ..state.clone()
    })
}
pub(crate) async fn lifecycle_authorized_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    row: &sqlx::postgres::PgRow,
) -> AppResult<()> {
    if ceiling::finish_only(ctx) {
        authorize_in_tx(state, conn, ctx, row).await
    } else {
        grant_authorized(
            state,
            conn,
            ctx,
            row.get("grant_id"),
            row.get("target_id"),
            &row.get::<String, _>("action"),
        )
        .await?;
        Ok(())
    }
}
