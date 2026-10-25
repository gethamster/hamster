//! Scheduled occurrence admission and immutable native binding.
use super::*;
pub(super) async fn routine_context(
    state: &AppState,
    invocation: Uuid,
) -> AppResult<(ExecutionContext, sqlx::postgres::PgRow)> {
    let row=sqlx::query("SELECT i.*,g.issuer_id,r.paused FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id JOIN intelligence_routine_occurrences o ON o.invocation_id=i.id JOIN intelligence_routines r ON r.id=o.routine_id WHERE i.id=$1").bind(invocation).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    if row.get::<bool, _>("paused")
        || ["cancelled", "failed"].contains(&row.get::<String, _>("state").as_str())
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
    {
        return Err(AppError::Forbidden);
    }
    let mut context = crate::intelligence::browser_context(
        state,
        row.get("actor_id"),
        row.get("org_id"),
        Some(row.get("target_id")),
    )
    .await?;
    context.external_grant_id = state.authz.external_grant_id();
    context.audience = row.get("audience");
    context.initiating_actor_id = row.get("issuer_id");
    context.automation_grant_id = Some(row.get("grant_id"));
    context.conversation_id = row.get::<Value, _>("work_ref")["conversationId"]
        .as_str()
        .and_then(|s| s.parse().ok());
    let mut tx = state.pool.begin().await?;
    c::grant_authorized(
        state,
        &mut tx,
        &context,
        row.get("grant_id"),
        row.get("target_id"),
        &row.get::<String, _>("action"),
    )
    .await?;
    tx.commit().await?;
    Ok((context, row))
}
pub(super) async fn routine_claim(state: &AppState, args: &Value) -> AppResult<Value> {
    channels::require_signer()?;
    let limit = args["limit"].as_i64().unwrap_or(10);
    let seconds = args["leaseSeconds"].as_i64().unwrap_or(60);
    if !(1..=20).contains(&limit) || !(1..=120).contains(&seconds) {
        return Err(AppError::Invalid(
            "Routine batch or lease exceeds its bounds.".into(),
        ));
    }
    invocations::cancellation::reconcile_expired_routines(state, args).await?;
    let (owner, legacy) = crate::intelligence::runtime_affinity::selection(args)?;
    let filter = crate::intelligence::runtime_affinity::selector("r", true, 3, 4);
    let candidates=sqlx::query(&format!("SELECT r.*,g.issuer_id FROM intelligence_routines r JOIN intelligence_automation_grants g ON g.id=r.grant_id WHERE {filter} AND ($2 OR r.action NOT IN('agent.invoke','agent.continue')) AND NOT r.paused AND g.revoked_at IS NULL AND g.expires_at>now() AND ((r.trigger->>'kind'='calendar' AND r.next_due_at<=now()) OR EXISTS(SELECT 1 FROM intelligence_routine_occurrences o JOIN intelligence_invocations i ON i.id=o.invocation_id WHERE o.routine_id=r.id AND o.state='claimed' AND i.state IN('queued','waiting','running','unknown') AND (i.lease_until IS NULL OR i.lease_until<=now()) AND NOT(i.state='running' AND COALESCE(i.work_ref->>'dispatchAccepted'='true',false)))) ORDER BY r.next_due_at,r.id LIMIT $1")).bind(limit).bind(args["allowModel"].as_bool().unwrap_or(false)).bind(owner).bind(legacy).fetch_all(&state.pool).await?;
    let mut claims = Vec::new();
    for row in candidates {
        if !crate::intelligence::runtime_affinity::matches_routine(state, args, row.get("id"))
            .await?
        {
            continue;
        }
        let mut owner_tx = state.pool.begin().await?;
        let profile = if crate::intelligence::runtime_affinity::native_action(
            &row.get::<String, _>("action"),
        ) {
            Some(
                crate::intelligence::runtime_affinity::routine_in_tx(&mut owner_tx, row.get("id"))
                    .await?,
            )
        } else {
            None
        };
        owner_tx.commit().await?;
        let arguments: Value = row.get("arguments");
        let external = arguments["_foundryExternalGrantId"]
            .as_str()
            .map(str::parse::<Uuid>)
            .transpose()
            .map_err(|_| AppError::Forbidden)?;
        let mut effective = state.clone();
        let guard = if let Some(id) = external {
            let grant = match crate::agent_access::active_grant(state, id).await {
                Ok(v) => v,
                Err(AppError::Forbidden | AppError::Unauthorized) => continue,
                Err(e) => return Err(e),
            };
            if grant.org_id != row.get::<Uuid, _>("org_id")
                || grant.actor_id != row.get::<Uuid, _>("actor_id")
            {
                continue;
            }
            effective.authz = std::sync::Arc::new(state.authz.within_project(
                grant.org_id,
                grant.project_id,
                grant.id,
            ));
            Some(crate::agent_access::operation_guard(state, id).await?)
        } else {
            None
        };
        let state = &effective;
        let routine: Uuid = row.get("id");
        let mut context = match crate::intelligence::browser_context(
            state,
            row.get("actor_id"),
            row.get("org_id"),
            Some(row.get("target_id")),
        )
        .await
        {
            Ok(c) => c,
            Err(AppError::Forbidden) => continue,
            Err(e) => return Err(e),
        };
        context.external_grant_id = external;
        context.audience = row.get("audience");
        context.initiating_actor_id = row.get("issuer_id");
        context.automation_grant_id = Some(row.get("grant_id"));
        let mut check = state.pool.begin().await?;
        match c::grant_authorized(
            state,
            &mut check,
            &context,
            row.get("grant_id"),
            row.get("target_id"),
            &row.get::<String, _>("action"),
        )
        .await
        {
            Ok(_) => check.commit().await?,
            Err(AppError::Forbidden | AppError::Conflict(_)) => continue,
            Err(e) => return Err(e),
        };
        let mut mounted = state.clone();
        mounted.authz = std::sync::Arc::new(
            state
                .authz
                .within_resource(context.organization_id, row.get("target_id")),
        );
        let mut mount_tx = state.pool.begin().await?;
        mounted = crate::intelligence::guidance::with_automation_read_sources_in_tx(
            &mounted,
            &mut mount_tx,
            &context,
            row.get("grant_id"),
        )
        .await?;
        mount_tx.commit().await?;
        let state = &mounted;
        let prior=sqlx::query("SELECT o.*,i.state AS invocation_state FROM intelligence_routine_occurrences o JOIN intelligence_invocations i ON i.id=o.invocation_id WHERE o.routine_id=$1 AND o.state='claimed' AND i.state IN('queued','waiting','running','unknown') ORDER BY o.due_at LIMIT 1").bind(routine).fetch_optional(&state.pool).await?;
        let invocation = if let Some(prior) = prior {
            // The original occurrence survives a failed prewarm or uncertain input dispatch.
            if ["running", "unknown"].contains(&prior.get::<String, _>("invocation_state").as_str())
            {
                let invocation = prior
                    .get::<Option<Uuid>, _>("invocation_id")
                    .ok_or(AppError::Forbidden)?;
                let work = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1")
                    .bind(invocation)
                    .fetch_one(&state.pool)
                    .await?;
                if work.get::<Value, _>("work_ref")["dispatchAccepted"] == true {
                    continue;
                }
                if work
                    .get::<Option<DateTime<Utc>>, _>("lease_until")
                    .is_some_and(|until| until > Utc::now())
                {
                    continue;
                }
                sqlx::query("UPDATE intelligence_invocations SET state='unknown',updated_at=now() WHERE id=$1 AND state='running' AND (lease_until IS NULL OR lease_until<=now())").bind(invocation).execute(&state.pool).await?;
                let reference: Value = work.get("work_ref");
                let conversation = reference["conversationId"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .ok_or(AppError::Forbidden)?;
                context.conversation_id = Some(conversation);
                claims.push(json!({"routineId":routine,"invocationId":invocation,"leaseId":work.get::<Option<Uuid>,_>("lease_id"),"action":work.get::<String,_>("action"),"conversationId":conversation,"sessionId":reference["sessionId"],"auth":channels::auth(state,&context,conversation).await?,"runtimeOwner":profile.as_ref().map(|p| crate::intelligence::runtime_affinity::result(context.organization_id,p)).transpose()?,"reconcileOnly":true,"recoveryCandidate":invocations::recovery_candidate(&reference)}));
                if let Some(g) = guard {
                    g.commit().await?;
                }
                continue;
            }
            prior
                .get::<Option<Uuid>, _>("invocation_id")
                .ok_or(AppError::Forbidden)?
        } else {
            if row.get::<Value, _>("trigger")["kind"] != "calendar" {
                continue;
            }
            let due: DateTime<Utc> = row.get("next_due_at");
            let op = format!("schedule:{}:{}", routine, due.timestamp());
            let claim = match routines::execute(
                state,
                &context,
                "routine.claim",
                json!({"id":routine,"operationId":op}),
            )
            .await
            {
                Ok(v) => v,
                Err(AppError::Unavailable(_) | AppError::Conflict(_) | AppError::Forbidden) => {
                    continue;
                }
                Err(e) => return Err(e),
            };
            c::id(&claim, "invocationId")?
        };
        let conversation = if let Some(profile) = profile.as_ref() {
            crate::integrations::conversations::ensure_isolated_on(
                state,
                context.actor_id,
                context.organization_id,
                Some(row.get("target_id")),
                context.project_id,
                &format!("routine:{invocation}"),
                profile,
            )
            .await?
        } else {
            crate::integrations::conversations::ensure_isolated(
                state,
                context.actor_id,
                context.organization_id,
                Some(row.get("target_id")),
                context.project_id,
                &format!("routine:{invocation}"),
            )
            .await?
        };
        context.conversation_id = Some(conversation);
        let dispatched = match c::execute(
            state,
            &context,
            "invocation.claim",
            json!({"id":invocation,"leaseSeconds":seconds}),
        )
        .await
        {
            Ok(v) => v,
            Err(AppError::Unavailable(_) | AppError::Conflict(_) | AppError::Forbidden) => continue,
            Err(e) => return Err(e),
        };
        let lease = c::id(&dispatched, "leaseId")?;
        let mut tx = state.pool.begin().await?;
        c::grant_authorized(
            state,
            &mut tx,
            &context,
            row.get("grant_id"),
            row.get("target_id"),
            &row.get::<String, _>("action"),
        )
        .await?;
        sqlx::query("UPDATE agent_conversations SET automation_grant_id=$2 WHERE id=$1 AND (automation_grant_id IS NULL OR automation_grant_id=$2)").bind(conversation).bind(row.get::<Uuid,_>("grant_id")).execute(&mut *tx).await?;
        crate::intelligence::guidance::capture_automation_sources_in_tx(
            state,
            &mut tx,
            &context,
            row.get("grant_id"),
            conversation,
        )
        .await?;
        sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('conversationId',$2::text) WHERE id=$1").bind(invocation).bind(conversation.to_string()).execute(&mut *tx).await?;
        sqlx::query("UPDATE intelligence_routine_occurrences SET conversation_id=$3,lease_id=$4,lease_owner=$5,lease_until=$6 WHERE routine_id=$1 AND invocation_id=$2").bind(routine).bind(invocation).bind(conversation).bind(lease).bind(context.actor_id).bind(dispatched["leaseUntil"].as_str().and_then(|s|s.parse::<DateTime<Utc>>().ok()).ok_or(AppError::Forbidden)?).execute(&mut *tx).await?;
        tx.commit().await?;
        let arguments: Value = row.get("arguments");
        let prompt = arguments["prompt"]
            .as_str()
            .or_else(|| arguments["task"].as_str())
            .unwrap_or("Perform the authorized routine using its recorded action and arguments.");
        if prompt.len() > 32000 {
            return Err(AppError::Invalid(
                "Routine prompt exceeds its bounds.".into(),
            ));
        }
        if row.get::<Value, _>("trigger")["kind"] == "signals.finding.created.v1" {
            let trigger: crate::intelligence::routines::Trigger =
                serde_json::from_value(row.get("trigger")).map_err(|_| AppError::Forbidden)?;
            crate::intelligence::routines::ceiling::narrow(&mut context, &trigger);
        }
        let work_ref: Value =
            sqlx::query_scalar("SELECT work_ref FROM intelligence_invocations WHERE id=$1")
                .bind(invocation)
                .fetch_one(&state.pool)
                .await?;
        let mut dispatch_context = json!({"execution":context,"invocation":dispatched,"arguments":arguments,"signalEvent":work_ref["signalEvent"]});
        if let Some(maintenance) =
            crate::intelligence::upstream_maintenance::supervisor::bootstrap(state, &context)
                .await?
        {
            dispatch_context["maintenance"] = maintenance;
        }
        claims.push(json!({"routineId":routine,"invocationId":invocation,"leaseId":lease,"action":row.get::<String,_>("action"),"maxTokens":row.get::<i64,_>("max_tokens"),"deadlineAt":dispatched["deadlineAt"],"operationId":dispatched["operationId"],"auth":channels::auth(state,&context,conversation).await?,"runtimeOwner":profile.as_ref().map(|p| crate::intelligence::runtime_affinity::result(context.organization_id,p)).transpose()?,"conversationId":conversation,"prompt":prompt,"context":dispatch_context,"reconcileOnly":false}));
        if let Some(g) = guard {
            g.commit().await?;
        }
    }
    Ok(json!({"claims":claims}))
}
pub(super) async fn routine_receipt(
    state: &AppState,
    args: &Value,
    bind: bool,
) -> AppResult<Value> {
    let invocation = c::id(args, "invocationId")?;
    crate::intelligence::runtime_affinity::require_invocation(state, args, invocation).await?;
    let reference: Value =
        sqlx::query_scalar("SELECT work_ref FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::Forbidden)?;
    if let Some(id) = reference["externalGrantId"].as_str() {
        let id = id.parse().map_err(|_| AppError::Forbidden)?;
        let guard = crate::agent_access::operation_guard(state, id).await?;
        let grant = crate::agent_access::active_grant(state, id).await?;
        let scoped = AppState {
            authz: std::sync::Arc::new(state.authz.within_project(
                grant.org_id,
                grant.project_id,
                grant.id,
            )),
            ..state.clone()
        };
        let result = routine_receipt_scoped(&scoped, args, bind).await?;
        guard.commit().await?;
        Ok(result)
    } else {
        routine_receipt_scoped(state, args, bind).await
    }
}
async fn routine_receipt_scoped(state: &AppState, args: &Value, bind: bool) -> AppResult<Value> {
    let routine = c::id(args, "routineId")?;
    let invocation = c::id(args, "invocationId")?;
    let lease = c::id(args, "leaseId")?;
    let session = c::text(args, "sessionId", 256)?;
    let (context, work) = routine_context(state, invocation).await?;
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    if let Some(provided) = args["conversationId"].as_str() {
        if provided != conversation.to_string() {
            return Err(AppError::Forbidden);
        }
    }
    valid_lease(&work, context.actor_id, lease)?;
    let mut tx = state.pool.begin().await?;
    c::grant_authorized(
        state,
        &mut tx,
        &context,
        work.get("grant_id"),
        work.get("target_id"),
        &work.get::<String, _>("action"),
    )
    .await?;
    let routine_row =
        sqlx::query("SELECT paused FROM intelligence_routines WHERE id=$1 FOR UPDATE")
            .bind(routine)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::Forbidden)?;
    if routine_row.get::<bool, _>("paused") {
        return Err(AppError::Forbidden);
    }
    let occurrence=sqlx::query("SELECT * FROM intelligence_routine_occurrences WHERE routine_id=$1 AND invocation_id=$2 FOR UPDATE").bind(routine).bind(invocation).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    valid_lease(&occurrence, context.actor_id, lease)?;
    let locked = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(invocation)
        .fetch_one(&mut *tx)
        .await?;
    valid_lease(&locked, context.actor_id, lease)?;
    if locked.get::<String, _>("state") != "running"
        || locked.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || locked
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_none_or(|until| until <= Utc::now())
        || occurrence.get::<String, _>("state") != "claimed"
    {
        return Err(AppError::Conflict(
            "Routine stage lease expired or changed.".into(),
        ));
    }

    if occurrence
        .get::<Option<String>, _>("session_id")
        .is_some_and(|id| id != session)
    {
        return Err(AppError::Conflict(
            "Routine owns another native session; reconcile it.".into(),
        ));
    }
    if work
        .get::<Option<DateTime<Utc>>, _>("lease_until")
        .is_none_or(|t| t <= Utc::now())
        && occurrence.get::<Option<String>, _>("session_id").is_none()
    {
        return Err(AppError::Conflict(
            "Routine lease expired before native session binding.".into(),
        ));
    }
    let changed=sqlx::query("UPDATE agent_conversations SET adam_session_id=$2 WHERE id=$1 AND application_id='system-agent' AND (adam_session_id IS NULL OR adam_session_id=$2)").bind(conversation).bind(session).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "Routine owns another native session; reconcile it.".into(),
        ));
    }
    let receipt =
        json!({"sessionId":session,"conversationId":conversation,"dispatchAccepted":!bind});
    sqlx::query("UPDATE intelligence_routine_occurrences SET session_id=$3,result=$4 WHERE routine_id=$1 AND invocation_id=$2").bind(routine).bind(invocation).bind(session).bind(&receipt).execute(&mut *tx).await?;
    let stage = args["dispatchStage"]
        .as_str()
        .filter(|stage| *stage == "prewarmed");
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('sessionId',$2::text) || CASE WHEN $3::text IS NOT NULL AND NOT COALESCE((work_ref->>'dispatchStarted')::boolean,false) THEN jsonb_build_object('dispatchStage',$3::text) ELSE '{}'::jsonb END WHERE id=$1").bind(invocation).bind(session).bind(stage).execute(&mut *tx).await?;
    // This receipt certifies dispatch, never the completion of the requested action.
    if !bind {
        sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('dispatchAccepted',true),updated_at=now() WHERE id=$1 AND state='running'").bind(invocation).execute(&mut *tx).await?;
        events::emit_in_tx(
            &mut tx,
            context.organization_id,
            work.get("target_id"),
            "routine.dispatched",
            &invocation.to_string(),
            receipt.clone(),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(
        json!({"routineId":routine,"invocationId":invocation,"conversationId":conversation,"sessionId":session,"state":if bind{"bound"}else{"dispatched"}}),
    )
}
