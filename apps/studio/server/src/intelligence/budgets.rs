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

async fn scoped(state: &AppState, scope: &Value) -> AppResult<(AppState, ExecutionContext)> {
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
        exp: 0,
        iat: 0,
        sub: format!("foundry:{org}:{conversation}"),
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
    Ok((state, context))
}

async fn active(state: &AppState, context: &ExecutionContext) -> AppResult<Option<PgRow>> {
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
    let totals=sqlx::query("SELECT count(*) AS calls,coalesce(sum(CASE WHEN state='settled' THEN input_actual+output_actual ELSE input_reserved+output_reserved END),0)::bigint AS tokens FROM intelligence_model_calls WHERE invocation_id=$1").bind(row.get::<Uuid,_>("id")).fetch_one(&mut *tx).await?;
    let output = reservation(
        &locked,
        totals.get("calls"),
        totals.get("tokens"),
        bytes,
        exact,
        requested,
        provider,
    )?;
    sqlx::query("INSERT INTO intelligence_model_calls(id,invocation_id,session_id,request_hash,provider,model_id,input_bytes,input_reserved,output_reserved) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(call).bind(row.get::<Uuid,_>("id")).bind(session).bind(hash).bind(provider).bind(model).bind(bytes).bind(exact.unwrap_or(0)).bind(output).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"callId":call,"outputTokens":output,"policy":policy(&locked)}))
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
async fn settle(state: &AppState, args: &Value) -> AppResult<Value> {
    // Accounting may arrive after revocation; it can only settle the already-bound call.
    let scope = &args["scope"];
    let call = id(args, "callId")?;
    let input = nonnegative(args, "inputTokens")?;
    let output = nonnegative(args, "outputTokens")?;
    let mut tx = state.pool.begin().await?;
    let row=sqlx::query("SELECT c.*,i.org_id,i.actor_id,i.work_ref,i.budget_kind FROM intelligence_model_calls c JOIN intelligence_invocations i ON i.id=c.invocation_id WHERE c.id=$1 FOR UPDATE OF c").bind(call).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if row.get::<Uuid, _>("org_id") != id(scope, "organizationId")?
        || row.get::<Uuid, _>("actor_id") != id(scope, "actorId")?
        || row.get::<Value, _>("work_ref")["conversationId"] != scope["conversationId"]
        || row.get::<Value, _>("work_ref")["externalGrantId"] != scope["externalGrantId"]
        || row.get::<String, _>("session_id") != text(scope, "sessionId", 256)?
    {
        return Err(AppError::Forbidden);
    }
    if row.get::<String, _>("state") == "settled" {
        if row.get::<Option<i64>, _>("input_actual") != Some(input)
            || row.get::<Option<i64>, _>("output_actual") != Some(output)
        {
            return Err(AppError::Conflict("Model usage receipt changed.".into()));
        }
    } else {
        sqlx::query("UPDATE intelligence_model_calls SET state='settled',input_actual=$2,output_actual=$3,settled_at=now() WHERE id=$1").bind(call).bind(input).bind(output).execute(&mut *tx).await?;
    }
    let violated = row.get::<String, _>("budget_kind") == "strict_tokens"
        && (input > row.get::<i64, _>("input_reserved")
            || output > row.get::<i64, _>("output_reserved"));
    if violated {
        sqlx::query("UPDATE intelligence_invocations SET state='failed',result=jsonb_build_object('error','provider_budget_violation'),updated_at=now() WHERE id=$1").bind(row.get::<Uuid,_>("invocation_id")).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(json!({"callId":call,"settled":true,"providerBudgetViolation":violated}))
}

pub async fn usage_for_invocation(
    state: &AppState,
    context: &ExecutionContext,
    id: Uuid,
) -> AppResult<Value> {
    let row=sqlx::query("SELECT coalesce(sum(c.input_actual),0)::bigint AS input,coalesce(sum(c.output_actual),0)::bigint AS output,count(*) FILTER(WHERE c.state='settled') AS settled,count(*) FILTER(WHERE c.state='reserved') AS pending FROM intelligence_model_calls c JOIN intelligence_invocations i ON i.id=c.invocation_id WHERE i.id=$1 AND i.org_id=$2 AND i.actor_id=$3")
        .bind(id).bind(context.organization_id).bind(context.actor_id).fetch_one(&state.pool).await?;
    Ok(
        json!({"inputTokens":row.get::<i64,_>("input"),"outputTokens":row.get::<i64,_>("output"),"settledCalls":row.get::<i64,_>("settled"),"pendingCalls":row.get::<i64,_>("pending")}),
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
}

#[cfg(test)]
#[path = "budgets/smoke.rs"]
mod smoke;
