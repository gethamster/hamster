//! A committed, owning finding event reserves the existing invocation exactly once.
use super::*;
pub(crate) async fn admit_signal_event_in_tx(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    routine_id: Uuid,
    event_id: Uuid,
    owner_event_id: &str,
    event_hash: &str,
    reference: &Value,
) -> AppResult<Value> {
    Uuid::parse_str(owner_event_id).map_err(|_| AppError::Forbidden)?;
    if event_hash.len() != 64 || !event_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Forbidden);
    }
    let target: Uuid =
        sqlx::query_scalar("SELECT target_id FROM intelligence_routines WHERE id=$1 AND org_id=$2")
            .bind(routine_id)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
    c::authorize(state, conn, ctx, target, "execute").await?;
    let row =
        sqlx::query("SELECT * FROM intelligence_routines WHERE id=$1 AND org_id=$2 FOR UPDATE")
            .bind(routine_id)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
    let trigger: Trigger =
        serde_json::from_value(row.get("trigger")).map_err(|_| AppError::Forbidden)?;
    let arguments: Value = row.get("arguments");
    trigger.validate(ctx, row.get("target_id"), &arguments)?;
    let binding = trigger.binding()?;
    if row.get::<bool, _>("paused")
        || row.get::<Uuid, _>("actor_id") != ctx.actor_id
        || row.get::<Uuid, _>("grant_id") != ctx.automation_grant_id.ok_or(AppError::Forbidden)?
        || row.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || row.get::<String, _>("action") != "agent.invoke"
    {
        return Err(AppError::Forbidden);
    }
    let event =
        sqlx::query("SELECT * FROM intelligence_events WHERE id=$1 AND org_id=$2 FOR UPDATE")
            .bind(event_id)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
    let payload: Value = event.get("payload");
    let owner = &payload["event"];
    if event.get::<Uuid, _>("resource_id") != binding.target_id
        || event.get::<String, _>("producer") != "foundry:signals"
        || event.get::<String, _>("direction") != "inbox"
        || event.get::<String, _>("kind") != "signal.finding.created.v1"
        || event.get::<Option<Uuid>, _>("connection_id") != Some(routine_id)
        || event
            .get::<Option<String>, _>("provider_message_id")
            .as_deref()
            != Some(owner_event_id)
        || event.get::<Option<String>, _>("body_digest").as_deref() != Some(event_hash)
        || payload["triggerHash"] != c::digest(&json!(trigger))?
        || c::digest(owner)? != event_hash
        || owner["event_id"] != owner_event_id
        || reference["providerEventId"] != owner_event_id
        || reference["eventHash"] != event_hash
        || owner["payload"]["finding_id"] != reference["findingId"]
        || owner["event_type"] != "signal.finding.created.v1"
        || owner["schema_version"] != 1
    {
        return Err(AppError::Forbidden);
    }
    for (key, expected) in [
        ("tenantId", json!(binding.tenant_id)),
        ("backendProjectId", json!(binding.backend_project_id)),
        ("threadId", json!(binding.target_id)),
        ("runId", json!(binding.run_id)),
        ("validationId", json!(binding.accepted_validation_id)),
        ("acceptedCommit", json!(binding.accepted_commit)),
        ("artifactDigest", json!(binding.artifact_digest)),
        ("releaseOperationId", json!(binding.release_key)),
        ("artifactVersions", binding.artifact_versions.clone()),
        (
            "sourceRef",
            json!(format!(
                "foundry:{}:checkpoint:{}",
                binding.target_id, binding.accepted_validation_id
            )),
        ),
    ] {
        if reference[key] != expected {
            return Err(AppError::Forbidden);
        }
    }
    for (key, expected) in [
        ("tenant_id", json!(binding.tenant_id)),
        ("project_id", json!(binding.backend_project_id)),
        ("thread_id", json!(binding.target_id)),
        ("run_id", json!(binding.run_id)),
    ] {
        if owner[key] != expected {
            return Err(AppError::Forbidden);
        }
    }
    let creation = NewRoutine {
        grant_id: row.get("grant_id"),
        target_id: binding.target_id,
        action: row.get("action"),
        timezone: None,
        local_time: None,
        weekdays: None,
        trigger: Some(trigger.clone()),
        arguments: {
            let mut a = arguments.clone();
            a.as_object_mut()
                .ok_or(AppError::Forbidden)?
                .remove("_foundryExternalGrantId");
            a
        },
        max_tokens: row.get("max_tokens"),
        max_attempts: row.get("max_attempts"),
        operation_id: row.get("operation_id"),
    };
    approved_routine_in_tx(conn, ctx, &creation, None).await?;
    let approved:Value=sqlx::query_scalar("SELECT work_ref FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'").bind(ctx.organization_id).bind(row.get::<Uuid,_>("grant_id")).fetch_one(&mut *conn).await?;
    if approved["kind"] != "routine" || approved["id"] != routine_id.to_string() {
        return Err(AppError::Forbidden);
    }
    let grant = c::grant_authorized(
        state,
        conn,
        ctx,
        row.get("grant_id"),
        binding.target_id,
        "agent.invoke",
    )
    .await?;
    let key = format!("signals:{owner_event_id}");
    if let Some(prior)=sqlx::query("SELECT * FROM intelligence_routine_occurrences WHERE routine_id=$1 AND occurrence_key=$2 FOR UPDATE").bind(routine_id).bind(&key).fetch_optional(&mut *conn).await? {
        if prior.get::<Option<Uuid>,_>("source_event_id")!=Some(event_id)
            || prior.get::<Option<String>,_>("source_event_hash").as_deref()!=Some(event_hash)
            || prior.get::<Option<Value>,_>("source_ref").as_ref()!=Some(reference)
        {return Err(AppError::Forbidden);}
        return Ok(json!({"state":"replay","routineId":routine_id,"eventId":event_id,"occurrenceKey":key,"invocationId":prior.get::<Option<Uuid>,_>("invocation_id")}));
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(binding.target_id)
            .bind(ctx.organization_id)
            .fetch_one(&mut *conn)
            .await?;
    if version != binding.target_version {
        return Err(AppError::Conflict(
            "The approved finding baseline changed; request a new routine approval.".into(),
        ));
    }
    let evidence:Value=sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2 AND project_id=$3 AND run_id=$4 FOR SHARE")
        .bind(binding.target_id).bind(ctx.organization_id).bind(binding.project_id).bind(&binding.run_id).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    if evidence["artifactVersions"] != binding.artifact_versions
        || (!evidence["inputCheckpointValidationId"].is_null()
            && evidence["inputCheckpointValidationId"] != binding.accepted_validation_id)
    {
        return Err(AppError::Conflict(
            "The approved finding inputs changed.".into(),
        ));
    }
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_invocations WHERE org_id=$1 AND target_id=$2 AND state IN('queued','waiting','running','unknown'))")
        .bind(ctx.organization_id).bind(binding.target_id).fetch_one(&mut *conn).await?;
    if busy || !evidence["pendingInputs"].is_null() {
        return Ok(
            json!({"state":"deferred","routineId":routine_id,"eventId":event_id,"reason":"work_busy"}),
        );
    }
    let reservation = row
        .get::<i64, _>("max_tokens")
        .checked_mul(i64::from(row.get::<i32, _>("max_attempts")))
        .ok_or(AppError::Forbidden)?;
    if grant.get::<i32, _>("invocations_reserved") >= grant.get::<i32, _>("max_invocations")
        || grant
            .get::<i64, _>("tokens_reserved")
            .checked_add(reservation)
            .is_none_or(|n| n > grant.get::<i64, _>("token_budget"))
    {
        return Ok(
            json!({"state":"suppressed","routineId":routine_id,"eventId":event_id,"reason":"grant_budget_exhausted"}),
        );
    }
    let input = c::NewInvocation {
        grant_id: row.get("grant_id"),
        target_id: binding.target_id,
        target_version: binding.target_version,
        action: "agent.invoke".into(),
        operation_id: format!("signal:{routine_id}:{owner_event_id}"),
        arguments: arguments.clone(),
        work_ref: json!({"routineId":routine_id,"occurrenceKey":key,"signalEvent":reference,"signalTriggerHash":c::digest(&json!(trigger))?}),
        max_tokens: row.get("max_tokens"),
        max_attempts: row.get("max_attempts"),
        budget_kind: Some(grant.get("budget_kind")),
        max_model_calls: Some(grant.get("max_model_calls")),
        max_input_bytes: Some(grant.get("max_input_bytes")),
        max_output_bytes: Some(grant.get("max_output_bytes")),
        deadline: (Utc::now() + chrono::Duration::hours(1)).min(grant.get("expires_at")),
    };
    let owner = super::super::runtime_affinity::routine_in_tx(conn, routine_id).await?;
    let invocation = c::create_owned_in_tx(state, conn, ctx, &input, Some(owner)).await?;
    let invocation_id = c::id(&invocation, "id")?;
    sqlx::query("INSERT INTO intelligence_routine_occurrences(routine_id,occurrence_key,claim_operation_id,due_at,invocation_id,source_event_id,source_event_hash,source_ref) VALUES($1,$2,$3,now(),$4,$5,$6,$7)")
        .bind(routine_id).bind(&key).bind(&input.operation_id).bind(invocation_id).bind(event_id).bind(event_hash).bind(reference).execute(&mut *conn).await?;
    Ok(
        json!({"state":"admitted","routineId":routine_id,"eventId":event_id,"occurrenceKey":key,"invocationId":invocation_id}),
    )
}

/// Event scope is a frozen human approval, never routine.create caller authority.
async fn proposal_matches(
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    input: &NewRoutine,
    approving: Option<Uuid>,
) -> AppResult<()> {
    let row=if let Some(id)=approving {
        sqlx::query("SELECT * FROM intelligence_automation_requests WHERE id=$1 AND org_id=$2 AND state='pending' FOR SHARE").bind(id).bind(ctx.organization_id).fetch_optional(&mut *conn).await?
    }else{
        sqlx::query("SELECT * FROM intelligence_automation_requests WHERE grant_id=$1 AND org_id=$2 AND state='authorized' FOR SHARE").bind(input.grant_id).bind(ctx.organization_id).fetch_optional(&mut *conn).await?
    }.ok_or(AppError::Forbidden)?;
    let proposal: Value = row.get("proposal");
    let grant = sqlx::query(
        "SELECT * FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2 FOR SHARE",
    )
    .bind(input.grant_id)
    .bind(ctx.organization_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::Forbidden)?;
    if row.get::<Uuid, _>("actor_id") != ctx.actor_id
        || row.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || row.get::<Option<Uuid>, _>("external_grant_id") != ctx.external_grant_id
        || row.get::<i64, _>("policy_revision") != ctx.policy_revision
        || row.get::<String, _>("request_hash") != c::digest(&proposal)?
        || grant.get::<String, _>("request_hash") != row.get::<String, _>("request_hash")
        || grant.get::<String, _>("operation_id")
            != format!("automation-approval:{}", row.get::<Uuid, _>("id"))
        || input.operation_id != format!("automation-work:{}", row.get::<Uuid, _>("id"))
        || proposal["intent"] != "routine"
        || proposal["action"] != input.action
        || proposal["targetId"] != input.target_id.to_string()
        || proposal["arguments"] != input.arguments
        || proposal["trigger"] != json!(input.trigger)
        || proposal["maxAttempts"] != input.max_attempts
        || proposal["expiresAt"] != json!(grant.get::<DateTime<Utc>, _>("expires_at"))
        || (approving.is_none() && row.get::<Option<Uuid>, _>("grant_id") != Some(input.grant_id))
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
pub(super) async fn approved_routine_in_tx(
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    input: &NewRoutine,
    approving: Option<Uuid>,
) -> AppResult<()> {
    proposal_matches(conn, ctx, input, approving).await
}
