//! Direct native calls retain Studio selection, bounded admission and durable settlement.
use super::super::permits;
use super::*;
use crate::intelligence::{budgets as native, coordination};

pub(super) async fn policy(state: &AppState, cfg: &Config, scope: &Value) -> AppResult<Value> {
    let (scoped, context) = native::scoped(state, scope).await?;
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    let invocation = native::active(&scoped, &context).await?;
    let mut tx = state.pool.begin().await?;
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
    let (invocation_id, budget, input, output, calls, deadline) = if let Some(row) = invocation {
        coordination::signal_closure::lifecycle_authorized_in_tx(&scoped, &mut tx, &context, &row)
            .await?;
        if row.get::<String, _>("budget_kind") != "bounded_calls" {
            return Err(AppError::Invalid(
                "Vertex cannot enforce strict total-token counting.".into(),
            ));
        }
        let id = row.get::<Uuid, _>("id");
        (
            Some(id),
            id,
            row.get::<i64, _>("max_input_bytes"),
            row.get::<i64, _>("max_output_bytes"),
            row.get::<i32, _>("max_model_calls"),
            row.get::<DateTime<Utc>, _>("deadline"),
        )
    } else {
        let id = Uuid::new_v4();
        let p = &cfg.admission.policy;
        sqlx::query("INSERT INTO model_interactive_budgets(id,org_id,conversation_id,max_calls,max_input_bytes,max_output_bytes,max_output_tokens,deadline) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(org_id,conversation_id) DO NOTHING")
            .bind(id).bind(context.organization_id).bind(conversation).bind(p.max_calls).bind(p.max_input_bytes).bind(p.max_output_bytes).bind(p.max_output_tokens).bind(Utc::now()+Duration::seconds(p.duration_seconds)).execute(&mut *tx).await?;
        let row=sqlx::query("SELECT * FROM model_interactive_budgets WHERE org_id=$1 AND conversation_id=$2 FOR SHARE")
            .bind(context.organization_id).bind(conversation).fetch_one(&mut *tx).await?;
        (
            None,
            row.get("id"),
            row.get("max_input_bytes"),
            row.get("max_output_bytes"),
            row.get("max_calls"),
            row.get("deadline"),
        )
    };
    // Admission is charged to the current aggregate window; its end does not bound the
    // invocation (see `permits::call_deadline`).
    permits::aggregate(&mut tx, &cfg.admission, context.organization_id).await?;
    if deadline <= Utc::now() {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    Ok(
        json!({"kind":"bounded_calls","invocationId":invocation_id,"budgetId":budget,
        "connectionId":connection.get::<Uuid,_>("id"),"connectionRevision":connection.get::<i64,_>("revision"),
        "maxModelCalls":calls,"maxInputBytes":input.min(cfg.admission.policy.max_input_bytes).min(2_097_152),
        "maxOutputBytes":output.min(cfg.admission.policy.max_output_bytes),"maxTokens":cfg.admission.policy.max_output_tokens,
        "deadlineUnixMs":deadline.timestamp_millis()}),
    )
}

pub(super) async fn reserve(state: &AppState, cfg: &Config, args: &Value) -> AppResult<Value> {
    if args["provider"] != PROVIDER
        || args["modelId"] != MODEL
        || if cfg.brokered {
            args["hostedBroker"] != true
        } else {
            args.get("hostedBroker").is_some()
        }
    {
        return Err(AppError::Forbidden);
    }
    let policy = policy(state, cfg, &args["scope"]).await?;
    let deadline = DateTime::from_timestamp_millis(number(&policy, "deadlineUnixMs")?)
        .ok_or(AppError::Forbidden)?;
    if cfg.brokered {
        // Preserve the selected native binding and finite policy, but let the
        // credential-owning broker claim and account for the actual wire request.
        return permits::reserve(state, &cfg.admission, args).await;
    }
    let permit = permits::reserve_native(state, &cfg.admission, args, deadline).await?;
    if permit["connectionId"] != policy["connectionId"]
        || permit["connectionRevision"] != policy["connectionRevision"]
    {
        return Err(AppError::Forbidden);
    }
    // The native sender is already authenticated. Bind its exact serialized
    // request now; neither an opaque permit nor a provider token leaves Studio.
    let claim = json!({"tenant_id":cfg.admission.tenant,"permit":permit["callPermit"],"route":PROVIDER,
        "model_id":MODEL,"wire_sha256":args["requestHash"],"input_bytes":args["inputBytes"],
        "max_output_tokens":permit["outputTokens"]});
    permits::claim(state, &cfg.admission, &claim).await?;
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
        || row.get::<String, _>("model_id") != MODEL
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
    if violation && let Some(invocation) = row.get::<Option<Uuid>, _>("invocation_id") {
        sqlx::query("UPDATE intelligence_invocations SET state='failed',result=jsonb_build_object('error','provider_budget_violation'),updated_at=now() WHERE id=$1")
            .bind(invocation).execute(&state.pool).await?;
    }
    Ok(
        json!({"callId":call,"bytesSettled":!violation,"settled":!violation&&tokens.is_some(),"providerBudgetViolation":violation}),
    )
}
