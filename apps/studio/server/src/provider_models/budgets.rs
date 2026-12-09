//! Bounded interactive admission for direct and hosted provider calls.
use super::*;
use crate::intelligence::budgets as native;
use chrono::{DateTime, Utc};

fn id(value: &Value, key: &str) -> AppResult<Uuid> {
    value[key]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(AppError::Forbidden)
}
fn number(value: &Value, key: &str) -> AppResult<i64> {
    value[key]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or(AppError::Forbidden)
}
fn config() -> AppResult<studio_core::model_access_config::Config> {
    if let Ok(policy) = studio_core::env::var("STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON") {
        let policy = serde_json::from_str(&policy).map_err(|_| {
            AppError::Invalid(
                "This installation’s model limits are not valid, so Studio can’t start the model call. Ask the people who run this Studio installation.".into(),
            )
        })?;
        // Direct OpenShell calls use admission accounting without the hosted broker transport.
        return studio_core::model_access_config::Config::new(
            tenant()?,
            studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET").map_err(|_| {
                AppError::Unavailable(
                    "Model access is unavailable. Try again in a few minutes.".into(),
                )
            })?,
            policy,
        );
    }
    if let Some(config) = crate::model_access::vertex::from_env()? {
        return Ok(config.admission);
    }
    crate::model_access::config::from_env()?.ok_or_else(|| {
        AppError::Unavailable("A bounded model policy is required for this installation.".into())
    })
}
/// Hosted permits use the broker's admission namespace, independently of the
/// OpenShell workspace that owns provider connections and direct-call receipts.
pub(crate) fn hosted_config() -> AppResult<studio_core::model_access_config::Config> {
    if let Some(config) = crate::model_access::vertex::from_env()?.filter(|config| config.brokered)
    {
        return Ok(config.admission);
    }
    crate::model_access::config::from_env()?.ok_or_else(|| {
        AppError::Unavailable(
            "Hosted model access is unavailable. Try again in a few minutes.".into(),
        )
    })
}
/// Return None only for calls still owned by the installation's existing model path.
#[cfg(test)]
pub(crate) async fn try_execute(
    state: &AppState,
    capability: &str,
    args: &Value,
) -> AppResult<Option<Value>> {
    try_execute_scoped(state, capability, args, None).await
}

pub(crate) async fn try_execute_scoped(
    state: &AppState,
    capability: &str,
    args: &Value,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
) -> AppResult<Option<Value>> {
    if capability == "budget.settle" {
        let call = id(args, "callId")?;
        let direct: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_model_calls WHERE id=$1)")
                .bind(call)
                .fetch_one(&state.pool)
                .await?;
        return if direct {
            settle(state, args).await.map(Some)
        } else {
            Ok(None)
        };
    }
    // Built-in hosted coding uses the installation's packaged model, independently
    // of the Delivery agent's selection. The hosted path still verifies the model,
    // delivery scope, operator switch, connection and separate coding budget.
    if capability == "budget.reserve" && args["class"] == "coding" && args["hostedBroker"] == true {
        return Ok(None);
    }
    let owned_scope;
    let (state, context) = if let Some((s, c)) = pre_scoped {
        (s, c)
    } else {
        owned_scope = native::scoped(state, &args["scope"]).await?;
        (&owned_scope.0, &owned_scope.1)
    };
    let Some(selection) = selected(state, context).await? else {
        return Ok(None);
    };
    if args["provider"] != selection.wire_provider() || args["modelId"] != selection.model_id {
        return Err(AppError::Unavailable(
            "The model selection changed. Retry this turn.".into(),
        ));
    }
    match capability {
        "budget.policy" => policy(state, context, &selection).await.map(Some),
        "budget.reserve" if args["hostedBroker"] == true => {
            crate::model_access::reserve_selected_scoped(
                state,
                &hosted_config()?,
                args,
                &selection,
                Some((state, context)),
            )
            .await
            .map(Some)
        }
        "budget.reserve" => reserve(state, context, &selection, args).await.map(Some),
        _ => Err(AppError::Forbidden),
    }
}
async fn interactive(
    state: &AppState,
    ctx: &ExecutionContext,
    cfg: &studio_core::model_access_config::Config,
) -> AppResult<PgRow> {
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    let row = crate::model_access::interactive_window(
        &mut tx,
        cfg,
        ctx.organization_id,
        conversation,
        "FOR UPDATE",
    )
    .await?;
    tx.commit().await?;
    Ok(row)
}
fn projection(
    row: &PgRow,
    selection: &selection::Selection,
    cfg: &studio_core::model_access_config::Config,
) -> AppResult<Value> {
    let deadline: DateTime<Utc> = row.get("deadline");
    // An ended window is replaced by the next call (`interactive_window`).
    if deadline <= Utc::now() {
        return Err(ModelRefusal::ConversationModelBudgetUsed.into());
    }
    Ok(
        json!({"kind":"bounded_calls","budgetId":row.get::<Uuid,_>("id"),"connectionId":selection.connection_id,"connectionRevision":selection.connection_revision,
        "maxModelCalls":row.get::<i32,_>("max_calls"),"maxInputBytes":row.get::<i64,_>("max_input_bytes").min(cfg.policy.max_input_bytes),"maxOutputBytes":row.get::<i64,_>("max_output_bytes").min(cfg.policy.max_output_bytes),"maxTokens":row.get::<i64,_>("max_output_tokens").min(cfg.policy.max_output_tokens),"deadlineUnixMs":deadline.timestamp_millis()}),
    )
}
async fn policy(
    state: &AppState,
    ctx: &ExecutionContext,
    selection: &selection::Selection,
) -> AppResult<Value> {
    let cfg = config()?;
    let row = interactive(state, ctx, &cfg).await?;
    projection(&row, selection, &cfg)
}
async fn reserve(
    state: &AppState,
    ctx: &ExecutionContext,
    selection: &selection::Selection,
    args: &Value,
) -> AppResult<Value> {
    // The coding class needs the hosted transport, which this direct path is not.
    if crate::model_access::coding::BudgetClass::of(args)?
        != crate::model_access::coding::BudgetClass::Conversation
    {
        return Err(crate::model_access::denied(
            "reserve: coding class needs the hosted transport",
        ));
    }
    let cfg = config()?;
    let current = interactive(state, ctx, &cfg).await?;
    let call = id(args, "callId")?;
    let session = args["scope"]["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(AppError::Forbidden)?;
    let hash = args["requestHash"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(AppError::Forbidden)?;
    let input = number(args, "inputBytes")?;
    let mut tx = state.pool.begin().await?;
    let current_provider = sqlx::query(
        "SELECT state,selected,revision FROM provider_connections WHERE id=$1 FOR SHARE",
    )
    .bind(selection.connection_id)
    .fetch_one(&mut *tx)
    .await?;
    if current_provider.get::<String, _>("state") != "active"
        || !current_provider.get::<bool, _>("selected")
        || current_provider.get::<i64, _>("revision") != selection.connection_revision
    {
        return Err(AppError::Forbidden);
    }
    let row = sqlx::query("SELECT * FROM model_interactive_budgets WHERE id=$1 FOR UPDATE")
        .bind(current.get::<Uuid, _>("id"))
        .fetch_one(&mut *tx)
        .await?;
    let policy = projection(&row, selection, &cfg)?;
    let aggregate = crate::model_access::aggregate(&mut tx, &cfg, ctx.organization_id).await?;
    // These are the hosted path's windows, so they answer with the same refusals
    // (`model_access::permits`): first a request no window can ever hold, then a used window.
    if input > number(&policy, "maxInputBytes")?
        || input > aggregate.get::<i64, _>("max_input_bytes")
    {
        return Err(ModelRefusal::ModelRequestTooLarge.into());
    }
    // Shared admission windows include calls made before a model-default change, counted
    // by the same rule as hosted calls.
    let totals =
        crate::model_access::budget_usage(&mut tx, row.get::<Uuid, _>("id"), false).await?;
    if totals.get::<i64, _>("calls") >= i64::from(row.get::<i32, _>("max_calls"))
        || totals
            .get::<i64, _>("input")
            .checked_add(input)
            .is_none_or(|v| v > number(&policy, "maxInputBytes").unwrap_or(0))
    {
        return Err(ModelRefusal::ConversationModelBudgetUsed.into());
    }
    let output = number(&policy, "maxOutputBytes")?
        .checked_sub(totals.get("output"))
        .filter(|v| *v > 0)
        .ok_or(ModelRefusal::ConversationModelBudgetUsed)?;
    let aggregate_totals =
        crate::model_access::budget_usage(&mut tx, aggregate.get::<Uuid, _>("id"), true).await?;
    if aggregate_totals.get::<i64, _>("calls") >= aggregate.get::<i64, _>("max_calls")
        || aggregate_totals
            .get::<i64, _>("input")
            .checked_add(input)
            .is_none_or(|v| v > aggregate.get::<i64, _>("max_input_bytes"))
    {
        return Err(ModelRefusal::InstanceModelBudgetUsed.into());
    }
    let output = output.min(
        aggregate
            .get::<i64, _>("max_output_bytes")
            .checked_sub(aggregate_totals.get("output"))
            .filter(|v| *v > 0)
            .ok_or(ModelRefusal::InstanceModelBudgetUsed)?,
    );
    let max_tokens = number(&policy, "maxTokens")?;
    let requested = args["requestedOutputTokens"]
        .as_i64()
        .filter(|v| *v > 0)
        .unwrap_or(max_tokens)
        .min(max_tokens);
    let output = crate::model_access::reserve_output(output, requested);
    sqlx::query("INSERT INTO provider_model_calls(id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,connection_id,connection_revision,budget_id,aggregate_budget_id,provider,model_id,request_hash,input_bytes,output_reserved,max_output_tokens) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)")
        .bind(call).bind(tenant()?).bind(ctx.organization_id).bind(ctx.actor_id).bind(ctx.conversation_id).bind(session).bind(&args["scope"]).bind(selection.connection_id).bind(selection.connection_revision).bind(row.get::<Uuid,_>("id")).bind(aggregate.get::<Uuid,_>("id")).bind(selection.wire_provider()).bind(&selection.model_id).bind(hash).bind(input).bind(output).bind(requested).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"callId":call,"outputTokens":requested,"outputBytes":output,"policy":policy}))
}
async fn settle(state: &AppState, args: &Value) -> AppResult<Value> {
    let call = id(args, "callId")?;
    let row = sqlx::query("SELECT * FROM provider_model_calls WHERE id=$1")
        .bind(call)
        .fetch_one(&state.pool)
        .await?;
    let scope = &args["scope"];
    if row.get::<String, _>("tenant_id") != tenant()?
        || row.get::<Uuid, _>("org_id") != id(scope, "organizationId")?
        || row.get::<Uuid, _>("actor_id") != id(scope, "actorId")?
        || row.get::<Uuid, _>("conversation_id") != id(scope, "conversationId")?
        || row.get::<String, _>("session_id") != scope["sessionId"].as_str().unwrap_or("")
    {
        return Err(AppError::Forbidden);
    }
    if row.get::<Value, _>("scope")["externalGrantId"] != scope["externalGrantId"] {
        return Err(AppError::Forbidden);
    }
    let output = number(args, "outputBytes")?;
    let tokens = match (args.get("inputTokens"), args.get("outputTokens")) {
        (None, None) => None,
        (Some(_), Some(_)) => Some((number(args, "inputTokens")?, number(args, "outputTokens")?)),
        _ => return Err(AppError::Forbidden),
    };
    let receipt = json!({"outputBytes":output,"inputTokens":tokens.map(|v|v.0),"outputTokens":tokens.map(|v|v.1)});
    let changed =
        sqlx::query("UPDATE provider_model_calls SET receipt=$2 WHERE id=$1 AND receipt IS NULL")
            .bind(call)
            .bind(&receipt)
            .execute(&state.pool)
            .await?
            .rows_affected();
    if changed == 0 {
        let saved: Option<Value> =
            sqlx::query_scalar("SELECT receipt FROM provider_model_calls WHERE id=$1")
                .bind(call)
                .fetch_one(&state.pool)
                .await?;
        if saved != Some(receipt) {
            return Err(AppError::Conflict(
                "The model usage record changed. Send the message again.".into(),
            ));
        }
    }

    Ok(
        json!({"callId":call,"bytesSettled":true,"settled":tokens.is_some(),"providerBudgetViolation":output>row.get::<i64,_>("output_reserved") || tokens.is_some_and(|v|v.1>row.get::<i64,_>("max_output_tokens"))}),
    )
}
