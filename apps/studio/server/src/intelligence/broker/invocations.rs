//! Trusted queue dispatch. A native session binding is an admission receipt, not completed work.
use super::{
    AppError, AppResult, AppState, DateTime, ExecutionContext, Utc, Uuid, Value, c, channels, json,
};
use sqlx::Row;
use sqlx::postgres::PgRow;
#[path = "invocation_cancellation.rs"]
pub(super) mod cancellation;
#[path = "invocation_recovery.rs"]
mod recovery;

pub(super) async fn context(
    state: &AppState,
    id: Uuid,
) -> AppResult<(AppState, ExecutionContext, PgRow)> {
    context_mode(state, id, true).await
}
async fn context_mode(
    state: &AppState,
    id: Uuid,
    require_grant: bool,
) -> AppResult<(AppState, ExecutionContext, PgRow)> {
    let row=sqlx::query("SELECT i.*,g.issuer_id FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id AND g.org_id=i.org_id WHERE i.id=$1").bind(id).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let mut scoped = state.clone();
    let reference: Value = row.get("work_ref");
    let external = reference["externalGrantId"]
        .as_str()
        .map(str::parse::<Uuid>)
        .transpose()
        .map_err(|_| AppError::Forbidden)?;
    if let Some(external) = external {
        let grant = crate::agent_access::active_grant(state, external).await?;
        if grant.org_id != row.get::<Uuid, _>("org_id")
            || grant.actor_id != row.get::<Uuid, _>("actor_id")
        {
            return Err(AppError::Forbidden);
        }
        scoped.authz = std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        ));
    }
    let mut ctx = crate::intelligence::browser_context(
        &scoped,
        row.get("actor_id"),
        row.get("org_id"),
        Some(row.get("target_id")),
    )
    .await?;
    ctx.audience = row.get("audience");
    ctx.initiating_actor_id = row.get("issuer_id");
    ctx.automation_grant_id = Some(row.get("grant_id"));
    ctx.external_grant_id = external;
    ctx.conversation_id = reference["conversationId"]
        .as_str()
        .and_then(|s| s.parse().ok());
    if crate::intelligence::read_only::validate(
        &row.get::<String, _>("action"),
        &row.get::<Value, _>("arguments"),
    )? {
        if row
            .get::<Value, _>("arguments")
            .get("signalsDiagnosis")
            .is_some()
        {
            crate::intelligence::read_only::narrow_diagnosis(&mut ctx);
        } else {
            crate::intelligence::read_only::narrow(&mut ctx);
        }
    }
    let closing = if require_grant {
        crate::intelligence::routines::ceiling::apply(&scoped, &mut ctx).await?
    } else {
        false
    };
    // Applying the ceiling may reconcile a committed feedback receipt. Lifecycle
    // proofs must use that saved closure, rather than the pre-reconciliation row.
    let row = if closing {
        sqlx::query("SELECT i.*,g.issuer_id FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id AND g.org_id=i.org_id WHERE i.id=$1 AND i.org_id=$2 AND i.actor_id=$3 AND i.grant_id=$4")
            .bind(id)
            .bind(ctx.organization_id)
            .bind(ctx.actor_id)
            .bind(ctx.automation_grant_id.ok_or(AppError::Forbidden)?)
            .fetch_optional(&scoped.pool)
            .await?
            .ok_or(AppError::Forbidden)?
    } else {
        row
    };
    if require_grant {
        let mut tx = scoped.pool.begin().await?;
        c::signal_closure::lifecycle_authorized_in_tx(&scoped, &mut tx, &ctx, &row).await?;
        tx.commit().await?;
    }
    scoped.authz = std::sync::Arc::new(
        scoped
            .authz
            .within_resource(ctx.organization_id, row.get("target_id")),
    );
    if require_grant {
        let mut tx = scoped.pool.begin().await?;
        scoped = if closing {
            c::signal_closure::proof_state_in_tx(&scoped, &mut tx, &ctx, &row).await?
        } else {
            crate::intelligence::guidance::with_automation_read_sources_in_tx(
                &scoped,
                &mut tx,
                &ctx,
                row.get("grant_id"),
            )
            .await?
        };
        tx.commit().await?;
    }
    Ok((scoped, ctx, row))
}
pub(super) fn recovery_candidate(reference: &Value) -> bool {
    recovery::safe_stage(reference, reference["sessionId"].as_str(), false)
}

// A routine recovery resumes its claimed occurrence; it never creates the next due run.
async fn routine_stage_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    conversation: Uuid,
) -> AppResult<Option<Uuid>> {
    let routine: Option<Uuid> = sqlx::query_scalar(
        "SELECT routine_id FROM intelligence_routine_occurrences WHERE invocation_id=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(routine) = routine else {
        return Ok(None);
    };
    let paused: bool =
        sqlx::query_scalar("SELECT paused FROM intelligence_routines WHERE id=$1 FOR UPDATE")
            .bind(routine)
            .fetch_one(&mut **tx)
            .await?;
    let occurrence = sqlx::query("SELECT * FROM intelligence_routine_occurrences WHERE invocation_id=$1 AND routine_id=$2 FOR UPDATE").bind(id).bind(routine).fetch_one(&mut **tx).await?;
    if paused
        || occurrence.get::<String, _>("state") != "claimed"
        || occurrence.get::<Option<Uuid>, _>("conversation_id") != Some(conversation)
    {
        return Err(AppError::Forbidden);
    }
    Ok(Some(occurrence.get("routine_id")))
}

fn dispatchable(row: &PgRow) -> AppResult<()> {
    if row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || row
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_none_or(|until| until <= Utc::now())
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
pub(super) async fn context_for_dispatch(
    state: &AppState,
    args: &Value,
) -> AppResult<ExecutionContext> {
    let (scoped, ctx, row) = context(state, c::id(args, "invocationId")?).await?;
    dispatchable(&row)?;
    super::valid_lease(&row, ctx.actor_id, c::id(args, "leaseId")?)?;
    if c::id(args, "actorId")? != ctx.actor_id
        || Some(c::id(args, "conversationId")?) != ctx.conversation_id
    {
        return Err(AppError::Forbidden);
    }
    if let Some(external) = ctx.external_grant_id {
        crate::agent_access::active_grant(&scoped, external).await?;
    }
    Ok(ctx)
}
async fn claim(state: &AppState, args: &Value) -> AppResult<Value> {
    channels::require_signer()?;
    let limit = args["limit"].as_i64().unwrap_or(10);
    let seconds = args["leaseSeconds"].as_i64().unwrap_or(120);
    if !(1..=20).contains(&limit) || !(1..=120).contains(&seconds) {
        return Err(AppError::Invalid(
            "Invalid invocation batch or lease.".into(),
        ));
    }
    // Routines own their occurrence claim path. Unknown outcomes only reconcile their original identity.
    let (owner, legacy) = crate::intelligence::runtime_affinity::selection(args)?;
    let filter = crate::intelligence::runtime_affinity::selector("i", false, 3, 4);
    let rows=sqlx::query(&format!("SELECT id FROM intelligence_invocations i WHERE {filter} AND state IN('queued','waiting','running','unknown') AND deadline>now() AND next_attempt_at<=now() AND (lease_until IS NULL OR lease_until<=now()) AND NOT EXISTS(SELECT 1 FROM intelligence_routine_occurrences o WHERE o.invocation_id=i.id) AND ($2 OR action NOT IN('agent.invoke','agent.continue')) ORDER BY created_at,id LIMIT $1")).bind(limit).bind(args["allowModel"].as_bool().unwrap_or(false)).bind(owner).bind(legacy).fetch_all(&state.pool).await?;
    let mut claims = Vec::new();
    for candidate in rows {
        let id: Uuid = candidate.get("id");
        crate::intelligence::runtime_affinity::require_invocation(state, args, id).await?;
        let (scoped, mut ctx, row) = match context(state, id).await {
            Ok(v) => v,
            Err(AppError::Forbidden | AppError::Conflict(_) | AppError::NotFound) => continue,
            Err(e) => return Err(e),
        };
        let action: String = row.get("action");
        let reference: Value = row.get("work_ref");
        if ["running", "unknown"].contains(&row.get::<String, _>("state").as_str())
            && ["agent.invoke", "agent.continue"].contains(&action.as_str())
            && ctx.conversation_id.is_none()
        {
            // A claim can commit before creating its isolated conversation. No
            // input can have been dispatched without that durable binding.
            if !recovery::safe_stage(&reference, None, false) {
                continue;
            }
            let used: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_model_calls WHERE invocation_id=$1) OR EXISTS(SELECT 1 FROM model_call_permits WHERE invocation_id=$1)")
                .bind(id).fetch_one(&state.pool).await?;
            if used {
                continue;
            }
            let guard = match ctx.external_grant_id {
                Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
                None => None,
            };
            prepare_conversation(&scoped, &mut ctx, &row).await?;
            if let Some(guard) = guard {
                guard.commit().await?;
            }
        }
        if ["running", "unknown"].contains(&row.get::<String, _>("state").as_str()) {
            // Accepted sessions still need terminal observation. Keep their live policy active
            // until that evidence arrives; a reconcile claim never sends input or renews an attempt.
            if reference["dispatchAccepted"] != true {
                sqlx::query("UPDATE intelligence_invocations SET state='unknown',updated_at=now() WHERE id=$1 AND state='running' AND (lease_until IS NULL OR lease_until<=now()) AND NOT COALESCE(work_ref->>'dispatchAccepted'='true',false)").bind(id).execute(&state.pool).await?;
            }
            let auth = match ctx.conversation_id {
                Some(v) => Some(channels::auth(&scoped, &ctx, v).await?),
                None => None,
            };
            let profile = crate::intelligence::runtime_affinity::invocation(state, id).await?;
            claims.push(json!({"invocationId":id,"action":action,"reconcileOnly":true,"conversationId":ctx.conversation_id,"sessionId":reference["sessionId"],"leaseId":row.get::<Option<Uuid>,_>("lease_id"),"auth":auth,"runtimeOwner":crate::intelligence::runtime_affinity::result(ctx.organization_id,&profile)?,"recoveryCandidate":recovery_candidate(&reference)}));
            continue;
        }
        let guard = match ctx.external_grant_id {
            Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
            None => None,
        };
        let receipt = match c::execute(
            &scoped,
            &ctx,
            "invocation.claim",
            json!({"id":id,"leaseSeconds":seconds}),
        )
        .await
        {
            Ok(v) => v,
            Err(AppError::Conflict(_) | AppError::Unavailable(_) | AppError::Forbidden) => continue,
            Err(e) => return Err(e),
        };
        if ["agent.invoke", "agent.continue"].contains(&action.as_str()) {
            prepare_conversation(&scoped, &mut ctx, &row).await?;
        }
        claims.push(dispatch_claim(&scoped, &ctx, &row, receipt).await?);
        if let Some(g) = guard {
            g.commit().await?;
        }
    }
    Ok(json!({"claims":claims}))
}

async fn prepare_conversation(
    state: &AppState,
    ctx: &mut ExecutionContext,
    row: &PgRow,
) -> AppResult<()> {
    let id: Uuid = row.get("id");
    let action: String = row.get("action");
    let conversation = match ctx.conversation_id {
        Some(v) => v,
        None => {
            crate::integrations::conversations::ensure_isolated_on(
                state,
                ctx.actor_id,
                ctx.organization_id,
                ctx.resource_id,
                None,
                &format!("invocation:{id}"),
                &crate::intelligence::runtime_affinity::invocation(state, id).await?,
            )
            .await?
        }
    };
    let mut tx = state.pool.begin().await?;
    c::grant_authorized(
        state,
        &mut tx,
        ctx,
        row.get("grant_id"),
        row.get("target_id"),
        &action,
    )
    .await?;
    sqlx::query("UPDATE agent_conversations SET automation_grant_id=$2 WHERE id=$1 AND (automation_grant_id IS NULL OR automation_grant_id=$2)").bind(conversation).bind(row.get::<Uuid,_>("grant_id")).execute(&mut *tx).await?;
    crate::intelligence::guidance::capture_automation_sources_in_tx(
        state,
        &mut tx,
        ctx,
        row.get("grant_id"),
        conversation,
    )
    .await?;
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('conversationId',$2::text) WHERE id=$1").bind(id).bind(conversation.to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    ctx.conversation_id = Some(conversation);
    Ok(())
}
async fn dispatch_claim(
    state: &AppState,
    ctx: &ExecutionContext,
    row: &PgRow,
    receipt: Value,
) -> AppResult<Value> {
    let arguments: Value = row.get("arguments");
    let prompt = arguments["prompt"]
        .as_str()
        .or_else(|| arguments["task"].as_str())
        .unwrap_or("Perform the recorded authorized work using its bounded arguments.");
    if prompt.len() > 64000 {
        return Err(AppError::Invalid(
            "Invocation prompt exceeds bounds.".into(),
        ));
    }
    let auth = match ctx.conversation_id {
        Some(v) => Some(channels::auth(state, ctx, v).await?),
        None => None,
    };
    let owner =
        if crate::intelligence::runtime_affinity::native_action(&row.get::<String, _>("action")) {
            Some(crate::intelligence::runtime_affinity::result(
                ctx.organization_id,
                &crate::intelligence::runtime_affinity::invocation(state, row.get("id")).await?,
            )?)
        } else {
            None
        };
    Ok(
        json!({"invocationId":row.get::<Uuid,_>("id"),"leaseId":receipt["leaseId"],"operationId":row.get::<String,_>("operation_id"),"action":row.get::<String,_>("action"),"conversationId":ctx.conversation_id,"sessionId":row.get::<Value,_>("work_ref")["sessionId"],"auth":auth,"runtimeOwner":owner,"prompt":prompt,"maxTokens":row.get::<i64,_>("max_tokens"),"deadlineAt":row.get::<DateTime<Utc>,_>("deadline"),"maxAttempts":row.get::<i32,_>("max_attempts"),"attempts":receipt["attempt"],"context":{"provider":"invocation","execution":ctx,"invocation":receipt,"arguments":arguments},"reconcileOnly":false}),
    )
}

// Native observation is made through the private signed route, never through a model tool.
async fn recover(state: &AppState, args: &Value) -> AppResult<Value> {
    let id = c::id(args, "invocationId")?;
    let (scoped, ctx, row) = context(state, id).await?;
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    if c::id(args, "conversationId")? != conversation || c::id(args, "operationId")? != id {
        return Err(AppError::Forbidden);
    }
    let observation = &args["observation"];
    let at = observation["observedAt"]
        .as_i64()
        .ok_or(AppError::Forbidden)?;
    let now = Utc::now().timestamp();
    if observation["conversationId"] != conversation.to_string()
        || observation["operationId"] != id.to_string()
        || at < now - 60
        || at > now + 5
        || observation["nativeInputObserved"].as_bool() != Some(false)
    {
        return Err(AppError::Forbidden);
    }
    let observed_session = match &observation["sessionId"] {
        Value::Null => None,
        Value::String(s) if !s.is_empty() && s.len() <= 256 => Some(s.as_str()),
        _ => return Err(AppError::Forbidden),
    };
    let guard = match ctx.external_grant_id {
        Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
        None => None,
    };
    let mut tx = scoped.pool.begin().await?;
    c::grant_authorized(
        &scoped,
        &mut tx,
        &ctx,
        row.get("grant_id"),
        row.get("target_id"),
        &row.get::<String, _>("action"),
    )
    .await?;
    let routine = routine_stage_in_tx(&mut tx, id, conversation).await?;
    let locked = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let target_version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
            .bind(row.get::<Uuid, _>("target_id"))
            .bind(ctx.organization_id)
            .fetch_one(&mut *tx)
            .await?;
    if !["agent.invoke", "agent.continue"].contains(&locked.get::<String, _>("action").as_str())
        || !["running", "unknown"].contains(&locked.get::<String, _>("state").as_str())
        || locked.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || locked
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_some_and(|until| until > Utc::now())
        || locked.get::<Option<Uuid>, _>("lease_id") != Some(c::id(args, "leaseId")?)
        || locked.get::<Option<Uuid>, _>("lease_owner") != Some(ctx.actor_id)
        || locked.get::<i64, _>("target_version") != target_version
        || !(1..=locked.get::<i32, _>("max_attempts")).contains(&locked.get::<i32, _>("attempts"))
        || locked.get::<Value, _>("work_ref")["conversationId"] != conversation.to_string()
        || !recovery::safe_stage(&locked.get::<Value, _>("work_ref"), observed_session, false)
    {
        return Err(AppError::Conflict(
            "Reconcile the original native dispatch; it cannot be resent.".into(),
        ));
    }
    let model_calls: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM intelligence_model_calls WHERE invocation_id=$1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if model_calls {
        return Err(AppError::Conflict(
            "Native work already consumed its original call budget.".into(),
        ));
    }
    if let Some(session) = observed_session {
        let changed = sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1 AND application_id='system-agent' AND (harness_session_id IS NULL OR harness_session_id=$2)").bind(conversation).bind(session).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(AppError::Conflict(
                "Native conversation owner changed.".into(),
            ));
        }
    }
    let lease = Uuid::new_v4();
    let until = (Utc::now() + chrono::Duration::seconds(120)).min(locked.get("deadline"));
    sqlx::query("UPDATE intelligence_invocations SET state='running',lease_id=$2,lease_until=$3,work_ref=work_ref || jsonb_build_object('dispatchRecovery',true) || CASE WHEN $4::text IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('sessionId',$4::text,'dispatchStage','prewarmed') END,updated_at=now() WHERE id=$1").bind(id).bind(lease).bind(until).bind(observed_session).execute(&mut *tx).await?;
    if let Some(routine) = routine {
        sqlx::query("UPDATE intelligence_routine_occurrences SET lease_id=$3,lease_owner=$4,lease_until=$5,session_id=COALESCE(session_id,$6::text) WHERE routine_id=$1 AND invocation_id=$2").bind(routine).bind(id).bind(lease).bind(ctx.actor_id).bind(until).bind(observed_session).execute(&mut *tx).await?;
    }
    let receipt = json!({"id":id,"leaseId":lease,"leaseUntil":until,"operationId":locked.get::<String,_>("operation_id"),"arguments":locked.get::<Value,_>("arguments"),"action":locked.get::<String,_>("action"),"attempt":locked.get::<i32,_>("attempts"),"maxTokens":locked.get::<i64,_>("max_tokens"),"targetVersion":target_version,"deadlineAt":locked.get::<DateTime<Utc>,_>("deadline"),"recoveredStage":true});
    tx.commit().await?;
    if let Some(g) = guard {
        g.commit().await?;
    }
    let mut claim = dispatch_claim(&scoped, &ctx, &locked, receipt).await?;
    if let Some(routine) = routine {
        claim["routineId"] = json!(routine);
    }
    Ok(claim)
}

async fn dispatching(state: &AppState, args: &Value) -> AppResult<Value> {
    let id = c::id(args, "invocationId")?;
    let (scoped, ctx, row) = context(state, id).await?;
    dispatchable(&row)?;
    super::valid_lease(&row, ctx.actor_id, c::id(args, "leaseId")?)?;
    if c::id(args, "operationId")? != id
        || Some(c::id(args, "conversationId")?) != ctx.conversation_id
    {
        return Err(AppError::Forbidden);
    }
    let session = c::text(args, "sessionId", 256)?;
    let guard = match ctx.external_grant_id {
        Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
        None => None,
    };
    let mut tx = scoped.pool.begin().await?;
    c::grant_authorized(
        &scoped,
        &mut tx,
        &ctx,
        row.get("grant_id"),
        row.get("target_id"),
        &row.get::<String, _>("action"),
    )
    .await?;
    routine_stage_in_tx(&mut tx, id, ctx.conversation_id.ok_or(AppError::Forbidden)?).await?;
    let locked = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    dispatchable(&locked)?;
    super::valid_lease(&locked, ctx.actor_id, c::id(args, "leaseId")?)?;
    let work: Value = locked.get("work_ref");
    if !["agent.invoke", "agent.continue"].contains(&locked.get::<String, _>("action").as_str())
        || work["sessionId"] != session
        || !recovery::safe_stage(&work, Some(session), false)
    {
        return Err(AppError::Conflict(
            "Observe the original native dispatch; its input fence is already committed.".into(),
        ));
    }
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('dispatchStarted',true,'dispatchStage','sending'),updated_at=now() WHERE id=$1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some(g) = guard {
        g.commit().await?;
    }
    Ok(json!({"invocationId":id,"sessionId":session,"dispatchStarted":true}))
}

async fn bind(state: &AppState, args: &Value) -> AppResult<Value> {
    let id = c::id(args, "invocationId")?;
    let (scoped, ctx, row) = context(state, id).await?;
    dispatchable(&row)?;
    super::valid_lease(&row, ctx.actor_id, c::id(args, "leaseId")?)?;
    if !["agent.invoke", "agent.continue"].contains(&row.get::<String, _>("action").as_str()) {
        return Err(AppError::Forbidden);
    }
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    if c::id(args, "conversationId")? != conversation {
        return Err(AppError::Forbidden);
    }
    let session = c::text(args, "sessionId", 256)?;
    let guard = match ctx.external_grant_id {
        Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
        None => None,
    };
    let mut tx = scoped.pool.begin().await?;
    c::grant_authorized(
        &scoped,
        &mut tx,
        &ctx,
        row.get("grant_id"),
        row.get("target_id"),
        &row.get::<String, _>("action"),
    )
    .await?;
    let locked = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if locked.get::<Option<Uuid>, _>("lease_id") != row.get::<Option<Uuid>, _>("lease_id")
        || locked.get::<String, _>("state") != "running"
    {
        return Err(AppError::Conflict("Invocation lease changed.".into()));
    }
    if locked.get::<Value, _>("work_ref")["sessionId"]
        .as_str()
        .is_some_and(|s| s != session)
    {
        return Err(AppError::Conflict(
            "Reconcile the original native session.".into(),
        ));
    }
    let changed=sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1 AND application_id='system-agent' AND (harness_session_id IS NULL OR harness_session_id=$2)").bind(conversation).bind(session).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::Conflict("Native session binding changed.".into()));
    }
    dispatchable(&locked)?;
    let stage = args["dispatchStage"]
        .as_str()
        .filter(|stage| *stage == "prewarmed");
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('sessionId',$2::text) || CASE WHEN $3::text IS NOT NULL AND NOT COALESCE((work_ref->>'dispatchStarted')::boolean,false) THEN jsonb_build_object('dispatchStage',$3::text) ELSE '{}'::jsonb END,updated_at=now() WHERE id=$1").bind(id).bind(session).bind(stage).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some(g) = guard {
        g.commit().await?;
    }
    Ok(json!({"invocationId":id,"conversationId":conversation,"sessionId":session,"state":"bound"}))
}
async fn observe(state: &AppState, args: &Value) -> AppResult<Value> {
    let id = c::id(args, "invocationId")?;
    let (scoped, ctx, row) = context(state, id).await?;
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    let session = c::text(args, "sessionId", 256)?;
    if row.get::<Value, _>("work_ref")["sessionId"] != session {
        return Err(AppError::Forbidden);
    }
    let observation = &args["observation"];
    // SDK command idempotency and channel stream delivery IDs are distinct. A retained
    // terminal owner's status can settle only an already-confirmed original dispatch.
    let owner_terminal = observation["nativeOwnerVerified"] == true;
    if observation["nativeDeliveryAccepted"] == true || owner_terminal {
        if owner_terminal
            && (row.get::<Value, _>("work_ref")["dispatchAccepted"] != true
                || !matches!(
                    observation["nativeTerminal"].as_str(),
                    Some("failed" | "completed")
                ))
        {
            return Err(AppError::Forbidden);
        }
        let at = observation["observedAt"]
            .as_i64()
            .ok_or(AppError::Forbidden)?;
        let now = Utc::now().timestamp();
        if observation["nativeInputObserved"] != true
            || observation["conversationId"] != conversation.to_string()
            || observation["operationId"] != id.to_string()
            || observation["sessionId"] != session
            || at < now - 60
            || at > now + 5
        {
            return Err(AppError::Forbidden);
        }
        let guard = match ctx.external_grant_id {
            Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
            None => None,
        };
        let mut tx = scoped.pool.begin().await?;
        c::grant_authorized(
            &scoped,
            &mut tx,
            &ctx,
            row.get("grant_id"),
            row.get("target_id"),
            &row.get::<String, _>("action"),
        )
        .await?;
        routine_stage_in_tx(&mut tx, id, conversation).await?;
        let locked = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let target_version: i64 =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                .bind(row.get::<Uuid, _>("target_id"))
                .bind(ctx.organization_id)
                .fetch_one(&mut *tx)
                .await?;
        if !["running", "unknown"].contains(&locked.get::<String, _>("state").as_str())
            || locked.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
            || locked.get::<Value, _>("work_ref")["sessionId"] != session
            || locked.get::<Value, _>("work_ref")["conversationId"] != conversation.to_string()
            || locked.get::<i64, _>("target_version") != target_version
            || (owner_terminal && locked.get::<Value, _>("work_ref")["dispatchAccepted"] != true)
        {
            return Err(AppError::Conflict(
                "Original native execution is no longer active.".into(),
            ));
        }
        // Terminal runtime evidence remains uncertain abstract work unless invocation.finish committed.
        // Retain an earlier terminal witness even if a later observer reads an older event snapshot.
        let work: Value = locked.get("work_ref");
        let prior_terminal = work["nativeRuntimeTerminal"].clone();
        let terminal = match observation["nativeTerminal"].as_str() {
            Some("failed" | "completed") => Some(observation["nativeTerminal"].as_str().unwrap()),
            None if observation["nativeTerminal"].is_null() => None,
            _ => return Err(AppError::Forbidden),
        };
        let terminal_receipt = if prior_terminal["state"]
            .as_str()
            .is_some_and(|state| ["failed", "completed"].contains(&state))
        {
            prior_terminal
        } else if let Some(terminal) = terminal {
            let tail = observation["tailIndex"]
                .as_i64()
                .filter(|tail| *tail >= 0)
                .ok_or(AppError::Forbidden)?;
            json!({"state":terminal,"observedAt":at,"tailIndex":tail})
        } else {
            Value::Null
        };
        let outcome = if terminal_receipt.is_null() {
            "running"
        } else {
            "unknown"
        };
        // This settles the original admission receipt; it never renews an attempt or sends input.
        sqlx::query("UPDATE intelligence_invocations SET state=$2,work_ref=work_ref || jsonb_build_object('dispatchAccepted',true,'dispatchStage','observed') || CASE WHEN $3::jsonb IS NULL OR $3::jsonb='null'::jsonb THEN '{}'::jsonb ELSE jsonb_build_object('nativeRuntimeTerminal',$3::jsonb) END,updated_at=now() WHERE id=$1").bind(id).bind(outcome).bind(&terminal_receipt).execute(&mut *tx).await?;
        tx.commit().await?;
        if let Some(g) = guard {
            g.commit().await?;
        }
        return Ok(
            json!({"invocationId":id,"sessionId":session,"state":outcome,"dispatchAccepted":true,"nativeRuntimeTerminal":terminal_receipt}),
        );
    }
    // Assistant termination alone is never work success.
    let history =
        crate::integrations::conversations::history_as(&scoped, ctx.actor_id, conversation).await?;
    Ok(
        json!({"invocationId":id,"state":row.get::<String,_>("state"),"observedEvents":history["events"].as_array().map_or(0,Vec::len),"complete":row.get::<String,_>("state")=="complete"}),
    )
}

async fn status(state: &AppState, id: Uuid) -> AppResult<Value> {
    let row = sqlx::query(
        "SELECT state,deadline,work_ref,lease_id FROM intelligence_invocations WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let live = context(state, id).await;
    let active = live.is_ok()
        && ["running", "unknown"].contains(&row.get::<String, _>("state").as_str())
        && row.get::<DateTime<Utc>, _>("deadline") > Utc::now();
    if let Err(e) = live
        && !matches!(
            e,
            AppError::Forbidden | AppError::Conflict(_) | AppError::NotFound
        )
    {
        return Err(e);
    }
    let work: Value = row.get("work_ref");
    Ok(
        json!({"invocationId":id,"active":active,"state":row.get::<String,_>("state"),"deadlineAt":row.get::<DateTime<Utc>,_>("deadline"),"conversationId":work["conversationId"],"sessionId":work["sessionId"],"leaseId":row.get::<Option<Uuid>,_>("lease_id")}),
    )
}
pub(super) async fn execute(state: &AppState, operation: &str, args: Value) -> AppResult<Value> {
    if !matches!(operation, "invocation.claim" | "invocation.cancellations") {
        crate::intelligence::runtime_affinity::require_invocation(
            state,
            &args,
            c::id(&args, "invocationId")?,
        )
        .await?;
    }
    match operation {
        "invocation.claim" => claim(state, &args).await,
        "invocation.bind" => bind(state, &args).await,
        "invocation.recover" => recover(state, &args).await,
        "invocation.dispatching" => dispatching(state, &args).await,
        "invocation.dispatched" => {
            let receipt = bind(state, &args).await?;
            let id = c::id(&args, "invocationId")?;
            sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('dispatchAccepted',true),updated_at=now() WHERE id=$1 AND state='running' AND work_ref->>'sessionId'=$2").bind(id).bind(c::text(&args,"sessionId",256)?).execute(&state.pool).await?;
            Ok(receipt)
        }
        "invocation.status" => {
            let id = c::id(&args, "invocationId")?;
            let mut result = status(state, id).await?;
            let action: String =
                sqlx::query_scalar("SELECT action FROM intelligence_invocations WHERE id=$1")
                    .bind(id)
                    .fetch_one(&state.pool)
                    .await?;
            if crate::intelligence::runtime_affinity::native_action(&action) {
                result["runtimeOwner"] = crate::intelligence::runtime_affinity::result(
                    sqlx::query_scalar("SELECT org_id FROM intelligence_invocations WHERE id=$1")
                        .bind(id)
                        .fetch_one(&state.pool)
                        .await?,
                    &crate::intelligence::runtime_affinity::invocation(state, id).await?,
                )?;
            }
            Ok(result)
        }
        "invocation.cancelled" => cancellation::acknowledge(state, &args).await,
        "invocation.cancellations" => {
            let after = args["afterId"]
                .as_str()
                .map(str::parse::<Uuid>)
                .transpose()
                .map_err(|_| AppError::Invalid("Invalid cancellation cursor.".into()))?;
            let (owner, legacy) = crate::intelligence::runtime_affinity::selection(&args)?;
            let filter = crate::intelligence::runtime_affinity::selector("i", false, 2, 3);
            let rows=sqlx::query(&format!("SELECT i.*,g.issuer_id FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id WHERE {filter} AND i.work_ref->>'sessionId' IS NOT NULL AND i.state<>'complete' AND coalesce((i.work_ref->>'cancelConfirmed')::boolean,false)=false AND ($1::uuid IS NULL OR i.id>$1) ORDER BY i.id LIMIT 100")).bind(after).bind(owner).bind(legacy).fetch_all(&state.pool).await?;
            let next = rows.last().map(|r| r.get::<Uuid, _>("id"));
            let full = rows.len() == 100;
            let mut items = Vec::new();
            for row in rows {
                if !crate::intelligence::runtime_affinity::matches_invocation(
                    state,
                    &args,
                    row.get("id"),
                )
                .await?
                {
                    continue;
                }
                let mut item = status(state, row.get("id")).await?;
                item["runtimeOwner"] = crate::intelligence::runtime_affinity::result(
                    row.get("org_id"),
                    &crate::intelligence::runtime_affinity::invocation(state, row.get("id"))
                        .await?,
                )?;
                if item["active"] == false {
                    let work: Value = row.get("work_ref");
                    let conversation = work["conversationId"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or(AppError::Forbidden)?;
                    let ctx = ExecutionContext {
                        organization_id: row.get("org_id"),
                        actor_id: row.get("actor_id"),
                        initiating_actor_id: row.get("issuer_id"),
                        conversation_id: Some(conversation),
                        audience: row.get("audience"),
                        project_id: None,
                        resource_id: Some(row.get("target_id")),
                        policy_revision: row.get("policy_revision"),
                        automation_grant_id: Some(row.get("grant_id")),
                        external_grant_id: work["externalGrantId"]
                            .as_str()
                            .and_then(|s| s.parse().ok()),
                        capabilities: vec![],
                    };
                    item["auth"] = channels::auth(state, &ctx, conversation).await?;
                    items.push(item)
                }
            }
            Ok(json!({"cancellations":items,"nextCursor":if full{next}else{None}}))
        }
        "invocation.reconcile" => {
            let (scoped, ctx, row) =
                context_mode(state, c::id(&args, "invocationId")?, false).await?;
            if ["agent.invoke", "agent.continue"].contains(&row.get::<String, _>("action").as_str())
            {
                return Ok(
                    json!({"invocationId":row.get::<Uuid,_>("id"),"state":row.get::<String,_>("state"),"reconcileOnly":true}),
                );
            }
            let guard = match ctx.external_grant_id {
                Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
                None => None,
            };
            let result =
                crate::intelligence::delivery::reconcile_invocation(&scoped, &ctx, row.get("id"))
                    .await?;
            if let Some(g) = guard {
                g.commit().await?;
            }
            Ok(result)
        }
        "invocation.execute" => {
            let (scoped, ctx, row) = context(state, c::id(&args, "invocationId")?).await?;
            if ["agent.invoke", "agent.continue"].contains(&row.get::<String, _>("action").as_str())
            {
                return Err(AppError::Forbidden);
            }
            let guard = match ctx.external_grant_id {
                Some(g) => Some(crate::agent_access::operation_guard(&scoped, g).await?),
                None => None,
            };
            let result = crate::intelligence::delivery::execute_invocation(
                &scoped,
                &ctx,
                row.get("id"),
                c::id(&args, "leaseId")?,
            )
            .await?;
            if let Some(g) = guard {
                g.commit().await?;
            }
            Ok(result)
        }
        "invocation.observe" => observe(state, &args).await,
        _ => Err(AppError::Forbidden),
    }
}

/// Host dispatch reaches the conversation's current owned workspace through Studio.
pub(super) async fn transport(state: &AppState, mut args: Value) -> AppResult<Value> {
    let action = c::text(&args, "action", 16)?;
    let operation_id = c::text(&args, "operationId", 128)?;
    let id: Uuid = if action == "cancel" {
        operation_id.strip_prefix("cancel:").unwrap_or(operation_id)
    } else {
        operation_id
    }
    .parse()
    .map_err(|_| AppError::Forbidden)?;
    crate::intelligence::runtime_affinity::require_invocation(state, &args, id).await?;
    if !["prewarm", "dispatch", "observe", "cancel"].contains(&action) || args["channel"] != "work"
    {
        return Err(AppError::Forbidden);
    }
    let (scoped, ctx, row) =
        context_mode(state, id, !matches!(action, "observe" | "cancel")).await?;
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    if args["address"] != conversation.to_string() {
        return Err(AppError::Forbidden);
    }
    if matches!(action, "prewarm" | "dispatch") {
        dispatchable(&row)?;
        super::valid_lease(&row, ctx.actor_id, c::id(&args["binding"], "leaseId")?)?;
        if args["binding"]["invocationId"] != id.to_string() {
            return Err(AppError::Forbidden);
        }
    }
    if let Some(session) = args["sessionId"].as_str()
        && row.get::<Value, _>("work_ref")["sessionId"] != session
    {
        return Err(AppError::Forbidden);
    }
    let conversation =
        crate::integrations::conversations::load(&scoped, ctx.actor_id, conversation, "read")
            .await?;
    if conversation.minion.is_none() {
        return Err(AppError::Unavailable(
            "The project workspace is not ready.".into(),
        ));
    }
    args.as_object_mut()
        .ok_or(AppError::Forbidden)?
        .remove("_runtimeOwner");
    args["auth"] = channels::auth(&scoped, &ctx, conversation.id).await?;
    let attributes = json!({"automationGrantId":row.get::<Uuid,_>("grant_id"),"invocationId":id,"initiatingActorId":ctx.initiating_actor_id});
    let request = crate::integrations::clients::Clients::configured(ctx.organization_id)?
        .conversation_request_with_attributes(
            reqwest::Method::POST,
            &["internal", "channels", "work", "session", "transport"],
            &conversation,
            ctx.actor_id,
            ctx.external_grant_id,
            Some(&attributes),
        )?;
    crate::integrations::clients::json_response(request.json(&args).send().await).await
}

/// A generation-bound runtime may bind/fence only its own recorded invocation.
pub(super) async fn callback(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    conversation: Uuid,
    session: &str,
    args: Value,
) -> AppResult<Value> {
    let operation = c::text(&args, "operation", 64)?;
    if operation == "conversation.work" {
        let input = args["arguments"].clone();
        if input["organizationId"] != org.to_string()
            || input["actorId"] != actor.to_string()
            || input["conversationId"] != conversation.to_string()
            || input["sessionId"] != session
        {
            return Err(AppError::Forbidden);
        }
        return crate::integrations::conversations::work::broker(state, input).await;
    }
    if !["invocation.bind", "invocation.dispatching", "routine.bind"].contains(&operation) {
        return Err(AppError::Forbidden);
    }
    let mut input = args["arguments"].clone();
    let id = c::id(&input, "invocationId")?;
    let (_, ctx, row) = context(state, id).await?;
    if ctx.organization_id != org
        || ctx.actor_id != actor
        || ctx.conversation_id != Some(conversation)
        || input["sessionId"] != session
        || input["conversationId"] != conversation.to_string()
    {
        return Err(AppError::Forbidden);
    }
    dispatchable(&row)?;
    super::valid_lease(&row, actor, c::id(&input, "leaseId")?)?;
    let profile = crate::intelligence::runtime_affinity::invocation(state, id).await?;
    input["_runtimeOwner"] = serde_json::to_value(profile.owner()?).map_err(anyhow::Error::from)?;
    super::execute(state, operation, input).await
}
