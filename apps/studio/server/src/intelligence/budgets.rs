//! Native-only model reservations. Unknown calls stay charged; models cannot grant themselves budget.
use super::{Claims, ExecutionContext, coordination};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

fn text<'a>(value: &'a Value, key: &str, max: usize) -> AppResult<&'a str> {
    value[key]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= max)
        .ok_or(AppError::Forbidden)
}
fn id(value: &Value, key: &str) -> AppResult<Uuid> {
    text(value, key, 64)?
        .parse()
        .map_err(|_| AppError::Forbidden)
}
fn nonnegative(value: &Value, key: &str) -> AppResult<i64> {
    value[key]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(|| AppError::Invalid(format!("Invalid {key}.")))
}

pub(crate) async fn scoped(
    state: &AppState,
    scope: &Value,
) -> AppResult<(AppState, ExecutionContext)> {
    let mut state = state.clone();
    let org = id(scope, "organizationId")?;
    let actor = id(scope, "actorId")?;
    let conversation = id(scope, "conversationId")?;
    let external = scope["externalGrantId"]
        .as_str()
        .map(str::parse::<Uuid>)
        .transpose()
        .map_err(|_| AppError::Forbidden)?;
    if let Some(g) = external {
        let grant = crate::agent_access::active_grant(&state, g).await?;
        if grant.org_id != org || grant.actor_id != actor {
            return Err(AppError::Forbidden);
        }
        state.authz = std::sync::Arc::new(state.authz.within_project(org, grant.project_id, g));
    }
    let claims = Claims {
        organization_id: org,
        conversation_id: conversation,
        actor_id: actor,
        session_id: text(scope, "sessionId", 256)?.into(),
        external_grant_id: external,
        root_session_id: scope["rootSessionId"].as_str().map(str::to_owned),
        parent_session_id: scope["parentSessionId"].as_str().map(str::to_owned),
        parent_call_id: scope["parentCallId"].as_str().map(str::to_owned),
        specialist: scope["specialist"].as_str().map(str::to_owned),
    };
    let context = super::native_context(&state, &claims, claims.specialist.is_some()).await?;
    if let Some(binding) = scope.get("sandboxBindingId") {
        let binding: Uuid = binding
            .as_str()
            .ok_or(AppError::Forbidden)?
            .parse()
            .map_err(|_| AppError::Forbidden)?;
        match crate::team_work::minion::active(&state, binding).await {
            Ok((binding, _))
                if binding.conversation == conversation
                    && binding.actor == actor
                    && binding.org == org
                    && external == Some(binding.grant) => {}
            Ok(_) => return Err(AppError::Forbidden),
            Err(AppError::Unauthorized) => {
                let (binding, _) = crate::team_work::workspace::active(&state, binding).await?;
                if binding.org != org
                    || !crate::team_work::workspace::admits(&state, &binding, conversation).await?
                {
                    return Err(AppError::Forbidden);
                }
            }
            Err(error) => return Err(error),
        }
    }

    Ok((state, context))
}

pub(crate) async fn active(
    state: &AppState,
    context: &ExecutionContext,
) -> AppResult<Option<PgRow>> {
    let Some(grant) = context.automation_grant_id else {
        return Ok(None);
    };
    let row=sqlx::query("SELECT * FROM intelligence_invocations WHERE org_id=$1 AND grant_id=$2 AND work_ref->>'conversationId'=$3 AND state='running' ORDER BY created_at DESC LIMIT 1")
        .bind(context.organization_id).bind(grant).bind(context.conversation_id.map(|v|v.to_string())).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    if row.get::<DateTime<Utc>, _>("deadline") <= Utc::now() {
        return Err(AppError::Forbidden);
    }
    Ok(Some(row))
}
fn policy(row: &PgRow) -> Value {
    json!({"kind":row.get::<String,_>("budget_kind"),"invocationId":row.get::<Uuid,_>("id"),"maxModelCalls":row.get::<i32,_>("max_model_calls"),"maxInputBytes":row.get::<i64,_>("max_input_bytes"),"maxOutputBytes":row.get::<i64,_>("max_output_bytes"),"maxTokens":row.get::<i64,_>("max_tokens"),"deadlineAt":row.get::<DateTime<Utc>,_>("deadline"),"deadlineUnixMs":row.get::<DateTime<Utc>,_>("deadline").timestamp_millis()})
}

/// This entry point is only mounted on the authenticated native broker, never model tools.
pub async fn execute(state: &AppState, capability: &str, args: Value) -> AppResult<Value> {
    if let Some(result) =
        crate::provider_models::budgets::try_execute(state, capability, &args).await?
    {
        return Ok(result);
    }
    if let Some(config) = crate::model_access::vertex::from_env()? {
        return crate::model_access::vertex::execute(state, &config, capability, &args).await;
    }
    if capability == "budget.reserve" && crate::model_access::config::from_env()?.is_some() {
        return crate::model_access::reserve(state, &args).await;
    }
    execute_legacy(state, capability, args, false).await
}

pub(crate) async fn execute_legacy(
    state: &AppState,
    capability: &str,
    args: Value,
    hosted: bool,
) -> AppResult<Value> {
    if capability == "budget.settle" {
        return settle(state, &args).await;
    }
    let (state, context) = scoped(state, &args["scope"]).await?;
    let Some(row) = active(&state, &context).await? else {
        return if capability == "budget.policy" {
            Ok(json!({"kind":"unmetered"}))
        } else {
            Err(AppError::Forbidden)
        };
    };
    if capability == "budget.policy" {
        return Ok(policy(&row));
    }
    if capability != "budget.reserve" {
        return Err(AppError::Forbidden);
    }
    if hosted && row.get::<String, _>("budget_kind") != "bounded_calls" {
        return Err(AppError::Invalid(
            "Hosted strict token counting is not configured.".into(),
        ));
    }
    let call = id(&args, "callId")?;
    let hash = text(&args, "requestHash", 64)?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Invalid("Invalid model request digest.".into()));
    }
    let provider = text(&args, "provider", 128)?;
    let model = text(&args, "modelId", 256)?;
    let bytes = nonnegative(&args, "inputBytes")?;
    let exact = args["inputTokens"].as_i64().filter(|n| *n >= 0);
    let requested = nonnegative(&args, "requestedOutputTokens")?;
    let session = text(&args["scope"], "sessionId", 256)?;
    let mut tx = state.pool.begin().await?;
    coordination::signal_closure::lifecycle_authorized_in_tx(&state, &mut tx, &context, &row)
        .await?;
    let locked = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(row.get::<Uuid, _>("id"))
        .fetch_one(&mut *tx)
        .await?;
    if locked.get::<String, _>("state") != "running"
        || locked.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
    {
        return Err(AppError::Forbidden);
    }
    let grant=sqlx::query("SELECT budget_kind,max_model_calls,max_input_bytes,max_output_bytes FROM intelligence_automation_grants WHERE id=$1").bind(row.get::<Uuid,_>("grant_id")).fetch_one(&mut *tx).await?;
    if locked.get::<String, _>("budget_kind") != grant.get::<String, _>("budget_kind")
        || locked.get::<i32, _>("max_model_calls") > grant.get::<i32, _>("max_model_calls")
        || locked.get::<i64, _>("max_input_bytes") > grant.get::<i64, _>("max_input_bytes")
        || locked.get::<i64, _>("max_output_bytes") > grant.get::<i64, _>("max_output_bytes")
    {
        return Err(AppError::Forbidden);
    }
    // Retrying a reserve after a lost response must never grant a second send permission.
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM intelligence_model_calls WHERE id=$1)",
    )
    .bind(call)
    .fetch_one(&mut *tx)
    .await?
    {
        return Err(AppError::Conflict(
            "Reconcile the existing model call; replay is not a send permit.".into(),
        ));
    }
    let totals=sqlx::query("SELECT count(*) AS calls,coalesce(sum(CASE WHEN state='settled' THEN input_actual::numeric+output_actual ELSE input_reserved::numeric+output_reserved END),0)::bigint AS tokens,coalesce(sum(input_bytes),0)::bigint AS input_bytes,coalesce(sum(coalesce(output_bytes_actual,output_bytes_reserved,$2)),0)::bigint AS output_bytes FROM intelligence_model_calls WHERE invocation_id=$1").bind(row.get::<Uuid, _>("id")).bind(locked.get::<i64, _>("max_output_bytes")).fetch_one(&mut *tx).await?;
    let output_bytes = byte_allowance(
        locked.get("max_input_bytes"),
        locked.get("max_output_bytes"),
        totals.get("input_bytes"),
        totals.get("output_bytes"),
        bytes,
    )?;
    let output = reservation(
        &locked,
        totals.get("calls"),
        totals.get("tokens"),
        bytes,
        exact,
        requested,
        provider,
    )?;
    sqlx::query("INSERT INTO intelligence_model_calls(id,invocation_id,session_id,request_hash,provider,model_id,input_bytes,input_reserved,output_reserved,output_bytes_reserved,hosted_broker) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(call).bind(row.get::<Uuid,_>("id")).bind(session).bind(hash).bind(provider).bind(model).bind(bytes).bind(exact.unwrap_or(0)).bind(output).bind(output_bytes).bind(hosted).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(
        json!({"callId":call,"outputTokens":output,"outputBytes":output_bytes,"policy":policy(&locked)}),
    )
}

fn byte_allowance(
    input_limit: i64,
    output_limit: i64,
    input_used: i64,
    output_used: i64,
    input: i64,
) -> AppResult<i64> {
    let remaining = output_limit.checked_sub(output_used).filter(|n| *n > 0);
    if input < 0
        || input_used < 0
        || output_used < 0
        || input_used
            .checked_add(input)
            .is_none_or(|n| n > input_limit)
        || remaining.is_none()
    {
        return Err(AppError::Conflict(
            "The aggregate model byte budget is exhausted.".into(),
        ));
    }
    // A pending/unknown send owns all remaining output; concurrent callers cannot
    // borrow its allowance until a trustworthy terminal receipt settles it.
    Ok(remaining.unwrap())
}
fn reservation(
    row: &PgRow,
    calls: i64,
    tokens: i64,
    bytes: i64,
    exact: Option<i64>,
    requested: i64,
    provider: &str,
) -> AppResult<i64> {
    if calls >= i64::from(row.get::<i32, _>("max_model_calls"))
        || bytes > row.get::<i64, _>("max_input_bytes")
    {
        return Err(AppError::Conflict(
            "The model call or input byte budget is exhausted.".into(),
        ));
    }
    if row.get::<String, _>("budget_kind") == "bounded_calls" {
        return Ok(0);
    }
    if provider != "openai.responses" {
        return Err(AppError::Invalid(
            "This provider cannot enforce a strict token budget.".into(),
        ));
    }
    strict_output(row.get("max_tokens"), tokens, exact, requested)
}
fn strict_output(total: i64, used: i64, input: Option<i64>, requested: i64) -> AppResult<i64> {
    let input = input
        .ok_or_else(|| AppError::Invalid("An exact provider input count is required.".into()))?;
    let remaining = total
        .checked_sub(used)
        .and_then(|n| n.checked_sub(input))
        .unwrap_or(-1);
    if remaining <= 0 || requested <= 0 {
        return Err(AppError::Conflict(format!(
            "The exact input needs {input} tokens; no output allowance remains."
        )));
    }
    Ok(remaining.min(requested))
}
/// Provider token usage from a native settlement receipt. `inputTokens` is the total input
/// charged against the budget; `cacheReadTokens` and `cacheWriteTokens` (absent from receipts
/// that predate them) say how much of it the provider read from or wrote to its prompt cache.
/// Studio meters token counts, not prices, so cached input is charged like any other input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TokenReceipt {
    input: i64,
    cache_read: i64,
    cache_write: i64,
    output: i64,
}
fn token_receipt(args: &Value) -> AppResult<Option<TokenReceipt>> {
    if [
        "inputTokens",
        "cacheReadTokens",
        "cacheWriteTokens",
        "outputTokens",
    ]
    .iter()
    .all(|key| args.get(*key).is_none())
    {
        return Ok(None);
    }
    let cached = |key: &str| args.get(key).map_or(Ok(0), |_| nonnegative(args, key));
    let receipt = TokenReceipt {
        input: nonnegative(args, "inputTokens")?,
        cache_read: cached("cacheReadTokens")?,
        cache_write: cached("cacheWriteTokens")?,
        output: nonnegative(args, "outputTokens")?,
    };
    if receipt
        .cache_read
        .checked_add(receipt.cache_write)
        .is_none_or(|cached| cached > receipt.input)
    {
        return Err(AppError::Invalid(
            "Cached input cannot exceed inputTokens.".into(),
        ));
    }
    Ok(Some(receipt))
}
async fn settle(state: &AppState, args: &Value) -> AppResult<Value> {
    // Accounting may arrive after revocation; it only settles the already-bound call.
    let scope = &args["scope"];
    let call = id(args, "callId")?;
    let tokens = token_receipt(args)?;
    let bytes = args
        .get("outputBytes")
        .map(|_| nonnegative(args, "outputBytes"))
        .transpose()?;
    if tokens.is_none() && bytes.is_none() {
        return Err(AppError::Invalid(
            "A model accounting receipt is required.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    // Use the same invocation-before-call lock order as reservations. A byte
    // completion and a descendant reservation must never spend the same allowance.
    let invocation: Uuid =
        sqlx::query_scalar("SELECT invocation_id FROM intelligence_model_calls WHERE id=$1")
            .bind(call)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    sqlx::query("SELECT id FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(invocation)
        .fetch_one(&mut *tx)
        .await?;
    let row=sqlx::query("SELECT c.*,i.org_id,i.actor_id,i.work_ref,i.budget_kind FROM intelligence_model_calls c JOIN intelligence_invocations i ON i.id=c.invocation_id WHERE c.id=$1 FOR UPDATE OF c").bind(call).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if row.get::<Uuid, _>("org_id") != id(scope, "organizationId")?
        || row.get::<Uuid, _>("actor_id") != id(scope, "actorId")?
        || row.get::<Value, _>("work_ref")["conversationId"] != scope["conversationId"]
        || row.get::<Value, _>("work_ref")["externalGrantId"] != scope["externalGrantId"]
        || row.get::<String, _>("session_id") != text(scope, "sessionId", 256)?
    {
        return Err(AppError::Forbidden);
    }
    if row.get::<bool, _>("hosted_broker") {
        return Err(AppError::Forbidden);
    }
    let strict = row.get::<String, _>("budget_kind") == "strict_tokens";
    if strict && tokens.is_none() {
        return Err(AppError::Invalid(
            "Strict calls require verified token usage.".into(),
        ));
    }
    let previously_settled = row.get::<String, _>("state") == "settled";
    if let Some(usage) = tokens {
        if previously_settled {
            let split = (
                row.get::<i64, _>("cache_read_actual"),
                row.get::<i64, _>("cache_write_actual"),
            );
            if row.get::<Option<i64>, _>("input_actual") != Some(usage.input)
                || row.get::<Option<i64>, _>("output_actual") != Some(usage.output)
                || (split != (0, 0) && split != (usage.cache_read, usage.cache_write))
            {
                return Err(AppError::Conflict("Model usage receipt changed.".into()));
            }
            // A permit completion may have recorded the same totals without the cache split.
            sqlx::query("UPDATE intelligence_model_calls SET cache_read_actual=$2,cache_write_actual=$3 WHERE id=$1").bind(call).bind(usage.cache_read).bind(usage.cache_write).execute(&mut *tx).await?;
        } else {
            sqlx::query("UPDATE intelligence_model_calls SET state='settled',input_actual=$2,cache_read_actual=$3,cache_write_actual=$4,output_actual=$5,settled_at=now() WHERE id=$1").bind(call).bind(usage.input).bind(usage.cache_read).bind(usage.cache_write).bind(usage.output).execute(&mut *tx).await?;
        }
    }
    let byte_reserve = row.get::<Option<i64>, _>("output_bytes_reserved");
    let byte_actual = row.get::<Option<i64>, _>("output_bytes_actual");
    if let Some(bytes) = bytes {
        if byte_reserve.is_none() {
            return Err(AppError::Conflict(
                "Legacy model output remains unknown.".into(),
            ));
        }
        if let Some(actual) = byte_actual {
            if actual != bytes {
                return Err(AppError::Conflict("Model byte receipt changed.".into()));
            }
        } else {
            sqlx::query("UPDATE intelligence_model_calls SET output_bytes_actual=$2,bytes_settled_at=now() WHERE id=$1").bind(call).bind(bytes).execute(&mut *tx).await?;
        }
    }
    let violated = tokens.is_some_and(|usage| {
        strict
            && (usage.input > row.get::<i64, _>("input_reserved")
                || usage.output > row.get::<i64, _>("output_reserved"))
    }) || bytes
        .zip(byte_reserve)
        .is_some_and(|(actual, reserved)| actual > reserved);
    if violated {
        sqlx::query("UPDATE intelligence_invocations SET state='failed',result=jsonb_build_object('error','provider_budget_violation'),updated_at=now() WHERE id=$1 AND state IN('queued','waiting','running','unknown')").bind(invocation).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(
        json!({"callId":call,"settled":previously_settled || tokens.is_some(),"bytesSettled":byte_actual.is_some() || bytes.is_some(),"providerBudgetViolation":violated}),
    )
}

/// Settled usage for one invocation. `inputTokens` is uncached input; the budget charged
/// `inputTokens + cacheReadTokens + cacheWriteTokens` input tokens. (Settlement receipts
/// carry the charged total in `inputTokens` instead.)
pub async fn usage_for_invocation(
    state: &AppState,
    context: &ExecutionContext,
    id: Uuid,
) -> AppResult<Value> {
    let row=sqlx::query("SELECT coalesce(sum(greatest(c.input_actual-c.cache_read_actual-c.cache_write_actual,0)),0)::bigint AS input,coalesce(sum(c.cache_read_actual),0)::bigint AS cache_read,coalesce(sum(c.cache_write_actual),0)::bigint AS cache_write,coalesce(sum(c.output_actual),0)::bigint AS output,count(*) FILTER(WHERE c.state='settled') AS settled,count(*) FILTER(WHERE c.state='reserved') AS pending,coalesce(sum(c.input_bytes),0)::bigint AS input_bytes,coalesce(sum(c.output_bytes_actual),0)::bigint AS output_bytes,coalesce(sum(CASE WHEN c.output_bytes_actual IS NULL THEN coalesce(c.output_bytes_reserved,i.max_output_bytes) ELSE 0 END),0)::bigint AS reserved_output_bytes,count(*) FILTER(WHERE c.output_bytes_actual IS NULL) AS pending_byte_calls FROM intelligence_model_calls c JOIN intelligence_invocations i ON i.id=c.invocation_id WHERE i.id=$1 AND i.org_id=$2 AND i.actor_id=$3")
        .bind(id).bind(context.organization_id).bind(context.actor_id).fetch_one(&state.pool).await?;
    Ok(
        json!({"inputTokens":row.get::<i64,_>("input"),"cacheReadTokens":row.get::<i64,_>("cache_read"),"cacheWriteTokens":row.get::<i64,_>("cache_write"),"outputTokens":row.get::<i64,_>("output"),"settledCalls":row.get::<i64,_>("settled"),"pendingCalls":row.get::<i64,_>("pending"),"inputBytes":row.get::<i64,_>("input_bytes"),"outputBytes":row.get::<i64,_>("output_bytes"),"reservedOutputBytes":row.get::<i64,_>("reserved_output_bytes"),"pendingByteCalls":row.get::<i64,_>("pending_byte_calls")}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_call_reserves_input_before_any_output() {
        assert!(strict_output(100, 0, Some(100), 1).is_err());
        assert_eq!(strict_output(100, 20, Some(50), 100).unwrap(), 30);
        assert!(strict_output(100, 0, None, 1).is_err());
    }
    #[test]
    fn cache_tokens_are_stored_apart_and_charged_with_input() {
        let receipt = |args: Value| token_receipt(&args);
        assert_eq!(
            receipt(json!({"inputTokens":1025,"cacheReadTokens":900,"cacheWriteTokens":120,"outputTokens":7}))
                .unwrap(),
            Some(TokenReceipt { input: 1025, cache_read: 900, cache_write: 120, output: 7 })
        );
        // Receipts from agents that predate the split keep their meaning.
        assert_eq!(
            receipt(json!({"inputTokens":42,"outputTokens":8})).unwrap(),
            Some(TokenReceipt {
                input: 42,
                cache_read: 0,
                cache_write: 0,
                output: 8
            })
        );
        assert_eq!(receipt(json!({"outputBytes":3})).unwrap(), None);
        for args in [
            json!({"cacheReadTokens":1}),
            json!({"inputTokens":1,"cacheReadTokens":-1,"outputTokens":1}),
            json!({"inputTokens":1,"cacheWriteTokens":"1","outputTokens":1}),
            // The cached share can never shrink what is charged.
            json!({"inputTokens":10,"cacheReadTokens":8,"cacheWriteTokens":3,"outputTokens":1}),
            json!({"inputTokens":i64::MAX,"cacheReadTokens":i64::MAX,"cacheWriteTokens":1,"outputTokens":1}),
        ] {
            assert!(receipt(args).is_err());
        }
    }
    #[test]
    fn aggregate_bytes_reject_overflow_and_keep_every_context_charged() {
        assert_eq!(byte_allowance(1024, 1024, 200, 600, 824).unwrap(), 424);
        for (input_used, output_used, input) in [
            (200, 600, 825),
            (0, 1024, 1),
            (i64::MAX, 0, 1),
            (0, i64::MAX, 1),
            (-1, 0, 1),
            (0, -1, 1),
            (0, 0, -1),
        ] {
            assert!(byte_allowance(1024, 1024, input_used, output_used, input).is_err());
        }
    }
}

#[cfg(test)]
#[path = "budgets/smoke.rs"]
pub(crate) mod smoke;
