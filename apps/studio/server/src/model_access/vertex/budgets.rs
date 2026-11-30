//! Direct native calls retain Studio selection, bounded admission and durable settlement.
use super::super::permits;
use super::*;
use crate::intelligence::budgets as native;

pub(super) async fn policy(
    state: &AppState,
    cfg: &Config,
    scope: &Value,
    pre_scoped: Option<(&AppState, &crate::intelligence::ExecutionContext)>,
) -> AppResult<Value> {
    let owned_scope;
    let (scoped, context) = if let Some((s, c)) = pre_scoped {
        (s, c)
    } else {
        owned_scope = native::scoped(state, scope).await?;
        (&owned_scope.0, &owned_scope.1)
    };
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    super::super::admission_pool::bound_waits(&mut tx).await?;
    scoped
        .authz
        .check_in_tx(
            &mut tx,
            context.actor_id,
            context.organization_id,
            conversation,
            "comment",
        )
        .await?;
    let connection = selected(&scoped, &mut tx, cfg, context.organization_id).await?;
    let (budget, input, output, calls, deadline) = {
        let row = permits::interactive_window(
            &mut tx,
            &cfg.admission,
            context.organization_id,
            conversation,
            "FOR SHARE",
        )
        .await?;
        (
            row.get::<Uuid, _>("id"),
            row.get::<i64, _>("max_input_bytes"),
            row.get::<i64, _>("max_output_bytes"),
            row.get::<i32, _>("max_calls"),
            row.get::<DateTime<Utc>, _>("deadline"),
        )
    };
    // Admission is charged to the current aggregate window; its end does not bound the
    // call (see `permits::call_deadline`).
    permits::aggregate(&mut tx, &cfg.admission, context.organization_id).await?;
    if deadline <= Utc::now() {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    Ok(json!({"kind":"bounded_calls","budgetId":budget,
        "connectionId":connection.get::<Uuid,_>("id"),"connectionRevision":connection.get::<i64,_>("revision"),
        "maxModelCalls":calls,"maxInputBytes":input.min(cfg.admission.policy.max_input_bytes).min(permits::MAX_CALL_INPUT_BYTES),
        "maxOutputBytes":output.min(cfg.admission.policy.max_output_bytes),"maxTokens":cfg.admission.policy.max_output_tokens,
        "deadlineUnixMs":deadline.timestamp_millis()}))
}

pub(super) async fn reserve(
    state: &AppState,
    cfg: &Config,
    args: &Value,
    pre_scoped: Option<(&AppState, &crate::intelligence::ExecutionContext)>,
) -> AppResult<Value> {
    if args["provider"] != PROVIDER
        || args["modelId"] != cfg.binding.model_id
        || if cfg.brokered {
            args["hostedBroker"] != true
        } else {
            args.get("hostedBroker").is_some()
        }
    {
        return Err(AppError::Forbidden);
    }
    let owned_scope;
    let resolved = if let Some(pair) = pre_scoped {
        pair
    } else {
        owned_scope = native::scoped(state, &args["scope"]).await?;
        (&owned_scope.0, &owned_scope.1)
    };
    let policy = super::super::admission_pool::when_unlocked(|| {
        policy(state, cfg, &args["scope"], Some(resolved))
    })
    .await?;
    let deadline = DateTime::from_timestamp_millis(number(&policy, "deadlineUnixMs")?)
        .ok_or(AppError::Forbidden)?;
    if cfg.brokered {
        // Preserve the selected native binding and finite policy, but let the
        // credential-owning broker claim and account for the actual wire request.
        return permits::reserve_vertex_scoped(state, &cfg.admission, args, Some(resolved)).await;
    }
    let permit =
        permits::reserve_native_scoped(state, &cfg.admission, args, deadline, Some(resolved))
            .await?;
    if permit["connectionId"] != policy["connectionId"]
        || permit["connectionRevision"] != policy["connectionRevision"]
    {
        return Err(AppError::Forbidden);
    }
    // The native sender is already authenticated. Bind its exact serialized
    // request now; neither an opaque permit nor a provider token leaves Studio.
    let claim = json!({"tenant_id":cfg.admission.tenant,"permit":permit["callPermit"],"route":PROVIDER,
        "model_id":cfg.binding.model_id,"wire_sha256":args["requestHash"],"input_bytes":args["inputBytes"],
        "max_output_tokens":permit["outputTokens"]});
    permits::claim_native(state, &cfg.admission, &claim).await?;
    Ok(
        json!({"callId":permit["callId"],"outputTokens":permit["outputTokens"],
        "outputBytes":permit["outputBytes"],"policy":policy}),
    )
}

fn call_scope(row: &PgRow, cfg: &Config, args: &Value) -> AppResult<()> {
    let scope = &args["scope"];
    if !row.get::<bool, _>("native_call")
        || row.get::<String, _>("tenant_id") != cfg.admission.tenant
        || row.get::<String, _>("provider") != PROVIDER
        || !supports_model(&row.get::<String, _>("model_id"))
        || row.get::<Uuid, _>("org_id") != id(scope, "organizationId")?
        || row.get::<Uuid, _>("actor_id") != id(scope, "actorId")?
        || row.get::<Uuid, _>("conversation_id") != id(scope, "conversationId")?
        || row.get::<String, _>("session_id") != text(scope, "sessionId", 256)?
        || row.get::<Value, _>("scope")["externalGrantId"] != scope["externalGrantId"]
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
pub(super) async fn settle(state: &AppState, cfg: &Config, args: &Value) -> AppResult<Value> {
    let call = id(args, "callId")?;
    let row = sqlx::query("SELECT * FROM model_call_permits WHERE call_id=$1")
        .bind(call)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Forbidden)?;
    call_scope(&row, cfg, args)?;
    let output = number(args, "outputBytes")?;
    let tokens = match (args.get("inputTokens"), args.get("outputTokens")) {
        (None, None) => None,
        (Some(_), Some(_)) => Some((number(args, "inputTokens")?, number(args, "outputTokens")?)),
        _ => return Err(AppError::Forbidden),
    };
    let violation = output > row.get::<i64, _>("output_reserved")
        || tokens.is_some_and(|(_, output)| output > row.get::<i64, _>("max_output_tokens"));
    let complete = json!({"tenant_id":cfg.admission.tenant,"call_id":call,
        "lease_id":row.get::<Option<Uuid>,_>("lease_id").ok_or(AppError::Forbidden)?,
        "connection_id":row.get::<Uuid,_>("connection_id"),"connection_revision":row.get::<i64,_>("connection_revision"),
        "outcome":if violation{"failed"}else{"completed"},"output_bytes":output,
        "input_tokens":tokens.map(|t|t.0),"output_tokens":tokens.map(|t|t.1)});
    permits::complete(state, &cfg.admission, &complete).await?;
    Ok(
        json!({"callId":call,"bytesSettled":!violation,"settled":!violation&&tokens.is_some(),"providerBudgetViolation":violation}),
    )
}
