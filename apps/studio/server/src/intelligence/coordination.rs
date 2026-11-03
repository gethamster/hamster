//! Durable authority and bounded work reservations. A grant is not an ACL bypass.
pub(crate) mod signal_closure;
use super::{ExecutionContext, events};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub fn digest(value: &Value) -> AppResult<String> {
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(value).map_err(|e| AppError::Internal(e.into()))?,
    )))
}
pub fn id(args: &Value, key: &str) -> AppResult<Uuid> {
    args[key]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| AppError::Invalid(format!("Provide {key}.")))
}
pub fn text<'a>(args: &'a Value, key: &str, max: usize) -> AppResult<&'a str> {
    let s = args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= max)
        .ok_or_else(|| AppError::Invalid(format!("Provide bounded {key}.")))?;
    Ok(s)
}
pub fn operation(args: &Value) -> AppResult<&str> {
    let s = text(args, "operationId", 128)?;
    crate::integrations::operations::validate_operation(s)?;
    Ok(s)
}
pub fn permission(action: &str) -> AppResult<&'static str> {
    Ok(match action {
        "agent.invoke" | "agent.continue" | "work.submit" | "work.feedback"
        | "signals.remediate" | "connection.use" | "outbound.send" => "execute",
        "discussion.message" => "comment",
        "release.accept" => "approve",
        "release.promote" => "release",
        "signals.inspect" | "knowledge.read" => "read",
        _ => {
            return Err(AppError::Invalid(
                "This automation action is not registered.".into(),
            ));
        }
    })
}
pub fn decision_required(action: &str) -> bool {
    matches!(
        action,
        "outbound.send" | "release.accept" | "release.promote"
    )
}
pub async fn authorize(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    target: Uuid,
    action: &str,
) -> AppResult<i64> {
    state
        .authz
        .check_in_tx(
            conn,
            context.actor_id,
            context.organization_id,
            target,
            action,
        )
        .await?;
    for actor in &context.audience {
        state
            .authz
            .check_in_tx(conn, *actor, context.organization_id, target, "read")
            .await?;
    }
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(context.organization_id)
        .fetch_one(&mut *conn)
        .await?;
    if revision != context.policy_revision {
        return Err(AppError::Conflict(
            "Authorization changed. Refresh the execution context.".into(),
        ));
    }
    Ok(revision)
}
pub async fn grant_authorized(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    grant: Uuid,
    target: Uuid,
    action: &str,
) -> AppResult<sqlx::postgres::PgRow> {
    // Lock organization first, matching policy mutation lock ordering.
    authorize(state, conn, context, target, permission(action)?).await?;
    let row = sqlx::query(if state.authz.callback_reads() {
        "SELECT * FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2 FOR SHARE"
    } else {
        "SELECT * FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2 FOR UPDATE"
    })
    .bind(grant)
    .bind(context.organization_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    let audience: Vec<Uuid> = row.get("audience");
    if row.get::<Uuid, _>("executor_id") != context.actor_id
        || row.get::<Uuid, _>("target_id") != target
        || row.get::<String, _>("action") != action
        || row.get::<Option<DateTime<Utc>>, _>("revoked_at").is_some()
        || row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
        || audience != context.audience
    {
        return Err(AppError::Forbidden);
    }
    if context.conversation_id.is_some() && context.automation_grant_id != Some(grant) {
        return Err(AppError::Forbidden);
    }
    let issuer: Uuid = row.get("issuer_id");
    state
        .authz
        .require_delegation_in_tx(
            conn,
            issuer,
            context.organization_id,
            target,
            &[permission(action)?.into()],
        )
        .await?;
    super::guidance::validate_automation_sources_in_tx(state, conn, context, grant).await?;
    Ok(row)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewInvocation {
    pub grant_id: Uuid,
    pub target_id: Uuid,
    pub target_version: i64,
    pub action: String,
    pub operation_id: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub work_ref: Value,
    pub max_tokens: i64,
    #[serde(default)]
    pub budget_kind: Option<String>,
    #[serde(default)]
    pub max_model_calls: Option<i32>,
    #[serde(default)]
    pub max_input_bytes: Option<i64>,
    #[serde(default)]
    pub max_output_bytes: Option<i64>,
    pub max_attempts: i32,
    pub deadline: DateTime<Utc>,
}
fn validate_invocation(input: &NewInvocation) -> AppResult<()> {
    super::read_only::validate(&input.action, &input.arguments)?;
    super::upstream_maintenance::validate_arguments(&input.action, &input.arguments)?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    permission(&input.action)?;
    if !(1..=1_000_000).contains(&input.max_tokens)
        || !(1..=5).contains(&input.max_attempts)
        || input.deadline <= Utc::now()
        || input.deadline > Utc::now() + chrono::Duration::days(7)
        || serde_json::to_vec(&input.arguments).map_or(true, |v| v.len() > 128_000)
        || serde_json::to_vec(&input.work_ref).map_or(true, |v| v.len() > 16_000)
    {
        return Err(AppError::Invalid(
            "Invocation exceeds its bounded budget, deadline, or payload limit.".into(),
        ));
    }
    Ok(())
}
pub async fn create_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    input: &NewInvocation,
) -> AppResult<Value> {
    create_owned_in_tx(state, conn, context, input, None).await
}
pub(crate) async fn create_owned_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    input: &NewInvocation,
    owner: Option<super::runtime_affinity::Profile>,
) -> AppResult<Value> {
    validate_invocation(input)?;
    let grant = grant_authorized(
        state,
        conn,
        context,
        input.grant_id,
        input.target_id,
        &input.action,
    )
    .await?;
    super::read_only::validate_approved_in_tx(
        conn,
        context.organization_id,
        input.grant_id,
        &input.action,
        &input.arguments,
    )
    .await?;
    let hash = digest(&json!(input))?;
    if let Some(row)=sqlx::query("SELECT * FROM intelligence_invocations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(context.organization_id).bind(context.actor_id).bind(&input.operation_id).fetch_optional(&mut *conn).await?{
  if row.get::<String,_>("request_hash")!=hash{return Err(AppError::Conflict("This operation names different work.".into()))}return Ok(project(&row));
 }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2")
            .bind(context.organization_id)
            .bind(input.target_id)
            .fetch_one(&mut *conn)
            .await?;
    if version != input.target_version {
        return Err(AppError::Conflict("The work target changed.".into()));
    }
    if input.max_attempts > grant.get::<i32, _>("max_attempts")
        || input.deadline > grant.get::<DateTime<Utc>, _>("expires_at")
    {
        return Err(AppError::Forbidden);
    }
    let budget_kind = input
        .budget_kind
        .as_deref()
        .unwrap_or(grant.get::<String, _>("budget_kind").as_str())
        .to_owned();
    let model_calls = input
        .max_model_calls
        .unwrap_or(grant.get("max_model_calls"));
    let input_bytes = input
        .max_input_bytes
        .unwrap_or(grant.get("max_input_bytes"));
    let output_bytes = input
        .max_output_bytes
        .unwrap_or(grant.get("max_output_bytes"));
    if budget_kind != grant.get::<String, _>("budget_kind")
        || !(1..=100).contains(&model_calls)
        || model_calls > grant.get::<i32, _>("max_model_calls")
        || !(1024..=1048576).contains(&input_bytes)
        || input_bytes > grant.get::<i64, _>("max_input_bytes")
        || !(1024..=1048576).contains(&output_bytes)
        || output_bytes > grant.get::<i64, _>("max_output_bytes")
    {
        return Err(AppError::Forbidden);
    }
    let reservation = input
        .max_tokens
        .checked_mul(i64::from(input.max_attempts))
        .ok_or_else(|| AppError::Invalid("Token budget overflow.".into()))?;
    let reserved=sqlx::query("UPDATE intelligence_automation_grants SET invocations_reserved=invocations_reserved+1,tokens_reserved=tokens_reserved+$2 WHERE id=$1 AND invocations_reserved<max_invocations AND tokens_reserved+$2<=token_budget").bind(input.grant_id).bind(reservation).execute(&mut *conn).await?;
    if reserved.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "The automation budget is exhausted.".into(),
        ));
    }
    let runtime_owner = if super::runtime_affinity::native_action(&input.action) {
        Some(match owner {
            Some(owner) => owner.validate()?,
            None => super::runtime_affinity::freeze_in_tx(state, conn, context).await?,
        })
    } else {
        None
    };
    let invocation = Uuid::new_v4();
    let mut work_ref = input.work_ref.clone();
    if !work_ref.is_object() {
        work_ref = json!({});
    }
    // Provenance comes from authenticated server context, never caller/model claims.
    work_ref["externalGrantId"] = json!(context.external_grant_id);
    work_ref["originConversationId"] = json!(context.conversation_id);
    for key in [
        "conversationId",
        "sessionId",
        "completionRequest",
        "cancelConfirmed",
        "dispatchAccepted",
    ] {
        work_ref.as_object_mut().unwrap().remove(key);
    }
    sqlx::query("INSERT INTO intelligence_invocations(id,org_id,actor_id,grant_id,target_id,target_version,action,audience,policy_revision,operation_id,request_hash,arguments,work_ref,max_tokens,token_reservation,max_attempts,deadline,state,budget_kind,max_model_calls,max_input_bytes,max_output_bytes,runtime_owner) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23)").bind(invocation).bind(context.organization_id).bind(context.actor_id).bind(input.grant_id).bind(input.target_id).bind(input.target_version).bind(&input.action).bind(&context.audience).bind(context.policy_revision).bind(&input.operation_id).bind(hash).bind(&input.arguments).bind(&work_ref).bind(input.max_tokens).bind(reservation).bind(input.max_attempts).bind(input.deadline).bind(if decision_required(&input.action){"waiting"}else{"queued"}).bind(&budget_kind).bind(model_calls).bind(input_bytes).bind(output_bytes).bind(runtime_owner.map(|p|json!(p))).execute(&mut *conn).await?;
    events::emit_in_tx(
        conn,
        context.organization_id,
        input.target_id,
        "invocation.created",
        &invocation.to_string(),
        json!({"invocationId":invocation,"operationId":input.operation_id}),
    )
    .await?;
    let row = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1")
        .bind(invocation)
        .fetch_one(&mut *conn)
        .await?;
    Ok(project(&row))
}
pub fn project(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"orgId":row.get::<Uuid,_>("org_id"),"grantId":row.get::<Uuid,_>("grant_id"),"targetId":row.get::<Uuid,_>("target_id"),"targetVersion":row.get::<i64,_>("target_version"),"action":row.get::<String,_>("action"),"operationId":row.get::<String,_>("operation_id"),"state":row.get::<String,_>("state"),"workRef":row.get::<Value,_>("work_ref"),"arguments":row.get::<Value,_>("arguments"),"attempts":row.get::<i32,_>("attempts"),"maxAttempts":row.get::<i32,_>("max_attempts"),"maxTokens":row.get::<i64,_>("max_tokens"),"budgetKind":row.get::<String,_>("budget_kind"),"maxModelCalls":row.get::<i32,_>("max_model_calls"),"maxInputBytes":row.get::<i64,_>("max_input_bytes"),"maxOutputBytes":row.get::<i64,_>("max_output_bytes"),"deadline":row.get::<DateTime<Utc>,_>("deadline"),"leaseId":row.get::<Option<Uuid>,_>("lease_id"),"leaseUntil":row.get::<Option<DateTime<Utc>>,_>("lease_until"),"result":row.get::<Option<Value>,_>("result")})
}
pub async fn load_guarded(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    invocation: Uuid,
) -> AppResult<sqlx::postgres::PgRow> {
    let target: Uuid = sqlx::query_scalar(
        "SELECT target_id FROM intelligence_invocations WHERE id=$1 AND org_id=$2",
    )
    .bind(invocation)
    .bind(context.organization_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    authorize(state, conn, context, target, "read").await?;
    let row =
        sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 AND org_id=$2 FOR UPDATE")
            .bind(invocation)
            .bind(context.organization_id)
            .fetch_one(&mut *conn)
            .await?;
    if row.get::<Uuid, _>("actor_id") != context.actor_id {
        return Err(AppError::Forbidden);
    }
    Ok(row)
}
pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let result = match operation {
        "automation.grant.create" => {
            let target = id(&args, "targetId")?;
            let action = text(&args, "action", 80)?;
            let permission = permission(action)?;
            authorize(state, &mut tx, context, target, permission).await?;
            state
                .authz
                .require_delegation_in_tx(
                    &mut tx,
                    context.actor_id,
                    context.organization_id,
                    target,
                    &[permission.into()],
                )
                .await?;
            let executor = args["executorId"]
                .as_str()
                .map(|s| s.parse())
                .transpose()
                .map_err(|_| AppError::Invalid("Invalid executor.".into()))?
                .unwrap_or(context.actor_id);
            state
                .authz
                .check_in_tx(
                    &mut tx,
                    executor,
                    context.organization_id,
                    target,
                    permission,
                )
                .await?;
            let expiry: DateTime<Utc> = serde_json::from_value(args["expiresAt"].clone())
                .map_err(|_| AppError::Invalid("Provide expiry.".into()))?;
            let count = args["maxInvocations"].as_i64().unwrap_or(1);
            let budget = args["tokenBudget"].as_i64().unwrap_or(10000);
            let attempts = args["maxAttempts"].as_i64().unwrap_or(1);
            let budget_kind = args["budgetKind"].as_str().unwrap_or("strict_tokens");
            let model_calls = args["maxModelCalls"].as_i64().unwrap_or(8);
            let input_bytes = args["maxInputBytes"].as_i64().unwrap_or(262144);
            let output_bytes = args["maxOutputBytes"].as_i64().unwrap_or(65536);
            if !["strict_tokens", "bounded_calls"].contains(&budget_kind)
                || !(1..=100).contains(&model_calls)
                || !(1024..=1048576).contains(&input_bytes)
                || !(1024..=1048576).contains(&output_bytes)
            {
                return Err(AppError::Invalid("Invalid native budget policy.".into()));
            }
            if expiry <= Utc::now()
                || expiry > Utc::now() + chrono::Duration::days(30)
                || !(1..=1000).contains(&count)
                || !(1..=10_000_000).contains(&budget)
                || !(1..=5).contains(&attempts)
            {
                return Err(AppError::Invalid(
                    "Grant exceeds bounded expiry or budget.".into(),
                ));
            }
            let op = operation_id(&args)?;
            let hash = digest(&args)?;
            let grant = Uuid::new_v4();
            sqlx::query("INSERT INTO intelligence_automation_grants(id,org_id,issuer_id,executor_id,target_id,action,audience,policy_revision,expires_at,max_invocations,token_budget,max_attempts,operation_id,request_hash,budget_kind,max_model_calls,max_input_bytes,max_output_bytes) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18) ON CONFLICT(org_id,issuer_id,operation_id) DO NOTHING").bind(grant).bind(context.organization_id).bind(context.actor_id).bind(executor).bind(target).bind(action).bind(&context.audience).bind(context.policy_revision).bind(expiry).bind(count as i32).bind(budget).bind(attempts as i32).bind(op).bind(&hash).bind(budget_kind).bind(model_calls as i32).bind(input_bytes).bind(output_bytes).execute(&mut *tx).await?;
            let row=sqlx::query("SELECT id,request_hash,expires_at,policy_revision,audience FROM intelligence_automation_grants WHERE org_id=$1 AND issuer_id=$2 AND operation_id=$3").bind(context.organization_id).bind(context.actor_id).bind(op).fetch_one(&mut *tx).await?;
            if row.get::<String, _>("request_hash") != hash {
                return Err(AppError::Conflict(
                    "This operation names another grant.".into(),
                ));
            }
            let grant: Uuid = row.get("id");
            events::emit_in_tx(
                &mut tx,
                context.organization_id,
                target,
                "automation.grant.created",
                &grant.to_string(),
                json!({"grantId":grant}),
            )
            .await?;
            json!({"id":grant,"targetId":target,"action":action,"expiresAt":expiry,"policyRevision":row.get::<i64,_>("policy_revision"),"audience":row.get::<Vec<Uuid>,_>("audience")})
        }
        "automation.grant.revoke" => {
            let grant = id(&args, "id")?;
            let row=sqlx::query("SELECT target_id,issuer_id FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2").bind(grant).bind(context.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
            let target: Uuid = row.get("target_id");
            authorize(state, &mut tx, context, target, "read").await?;
            if row.get::<Uuid, _>("issuer_id") != context.actor_id {
                authorize(state, &mut tx, context, target, "manage_access").await?;
            }
            sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=coalesce(revoked_at,now()) WHERE id=$1").bind(grant).execute(&mut *tx).await?;
            sqlx::query("UPDATE intelligence_invocations SET state='cancelled',lease_id=NULL,lease_until=NULL,updated_at=now() WHERE grant_id=$1 AND state NOT IN('complete','failed','cancelled')").bind(grant).execute(&mut *tx).await?;
            events::emit_in_tx(
                &mut tx,
                context.organization_id,
                target,
                "automation.grant.revoked",
                &grant.to_string(),
                json!({"grantId":grant}),
            )
            .await?;
            json!({"id":grant,"revoked":true})
        }
        "invocation.create" => {
            let input: NewInvocation =
                serde_json::from_value(args).map_err(|e| AppError::Invalid(e.to_string()))?;
            create_in_tx(state, &mut tx, context, &input).await?
        }
        "invocation.get" | "invocation.cancel" | "invocation.claim" | "invocation.complete" => {
            let invocation = id(&args, "id")?;
            let row = load_guarded(state, &mut tx, context, invocation).await?;
            if operation == "invocation.get" {
                project(&row)
            } else if operation == "invocation.cancel" {
                sqlx::query("UPDATE intelligence_invocations SET state='cancelled',lease_id=NULL,lease_until=NULL,updated_at=now() WHERE id=$1 AND state NOT IN('complete','failed','cancelled')").bind(invocation).execute(&mut *tx).await?;
                events::emit_in_tx(
                    &mut tx,
                    context.organization_id,
                    row.get("target_id"),
                    "invocation.cancelled",
                    &invocation.to_string(),
                    json!({"invocationId":invocation}),
                )
                .await?;
                json!({"id":invocation,"cancelled":true})
            } else {
                let target: Uuid = row.get("target_id");
                let action: String = row.get("action");
                let grant: Uuid = row.get("grant_id");
                grant_authorized(state, &mut tx, context, grant, target, &action).await?;
                let current: i64 =
                    sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                        .bind(target)
                        .bind(context.organization_id)
                        .fetch_one(&mut *tx)
                        .await?;
                if current != row.get::<i64, _>("target_version")
                    || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
                {
                    return Err(AppError::Conflict(
                        "The invocation target or deadline is no longer valid.".into(),
                    ));
                }
                if operation == "invocation.claim" {
                    let status: String = row.get("state");
                    if matches!(
                        status.as_str(),
                        "complete" | "failed" | "cancelled" | "unknown"
                    ) {
                        return Err(AppError::Conflict(
                            "This invocation cannot be dispatched.".into(),
                        ));
                    }
                    if row
                        .get::<Option<DateTime<Utc>>, _>("lease_until")
                        .is_some_and(|t| t > Utc::now())
                    {
                        return Err(AppError::Unavailable(
                            "This invocation is already leased.".into(),
                        ));
                    }
                    if row.get::<i32, _>("attempts") >= row.get::<i32, _>("max_attempts")
                        || row.get::<DateTime<Utc>, _>("next_attempt_at") > Utc::now()
                    {
                        return Err(AppError::Conflict(
                            "The invocation retry budget or backoff prevents dispatch.".into(),
                        ));
                    }
                    if let Some(decision) = row.get::<Option<Uuid>, _>("dependency_id") {
                        super::decisions::consume_in_tx(
                            state, &mut tx, context, decision, invocation,
                        )
                        .await?;
                    } else if decision_required(&action) || status == "waiting" {
                        return Err(AppError::Conflict(
                            "Answer the exact dependent decision before dispatch.".into(),
                        ));
                    }
                    let lease = Uuid::new_v4();
                    let seconds = args["leaseSeconds"].as_i64().unwrap_or(60);
                    if !(1..=120).contains(&seconds) {
                        return Err(AppError::Invalid(
                            "Lease must be between 1 and 120 seconds.".into(),
                        ));
                    }
                    let until =
                        (Utc::now() + chrono::Duration::seconds(seconds)).min(row.get("deadline"));
                    sqlx::query("UPDATE intelligence_invocations SET state='running',attempts=attempts+1,lease_id=$2,lease_owner=$3,lease_until=$4,updated_at=now() WHERE id=$1").bind(invocation).bind(lease).bind(context.actor_id).bind(until).execute(&mut *tx).await?;
                    json!({"id":invocation,"leaseId":lease,"leaseUntil":until,"operationId":row.get::<String,_>("operation_id"),"arguments":row.get::<Value,_>("arguments"),"action":action,"attempt":row.get::<i32,_>("attempts")+1,"maxTokens":row.get::<i64,_>("max_tokens"),"targetVersion":current,"deadlineAt":row.get::<DateTime<Utc>,_>("deadline")})
                } else {
                    let lease = id(&args, "leaseId")?;
                    if row.get::<String, _>("state") != "running"
                        || row.get::<Option<Uuid>, _>("lease_id") != Some(lease)
                        || row.get::<Option<Uuid>, _>("lease_owner") != Some(context.actor_id)
                        || row
                            .get::<Option<DateTime<Utc>>, _>("lease_until")
                            .is_none_or(|t| t <= Utc::now())
                    {
                        return Err(AppError::Conflict("This work lease is stale.".into()));
                    }
                    let outcome = text(&args, "state", 20)?;
                    if !["complete", "failed", "unknown"].contains(&outcome) {
                        return Err(AppError::Invalid(
                            "Provide complete, failed, or unknown result.".into(),
                        ));
                    }
                    let tokens = args["tokensUsed"].as_i64().unwrap_or(0);
                    if tokens < 0 || tokens > row.get::<i64, _>("max_tokens") {
                        return Err(AppError::Invalid(
                            "Reported use exceeds the invocation budget.".into(),
                        ));
                    }
                    let result = args["result"].clone();
                    if serde_json::to_vec(&result).map_or(true, |v| v.len() > 128000) {
                        return Err(AppError::Invalid("Result is too large.".into()));
                    }
                    // Unknown external outcomes are never redispatched. A failed bounded attempt may retry.
                    let retry = outcome == "failed"
                        && args["retryable"].as_bool() == Some(true)
                        && row.get::<i32, _>("attempts") < row.get::<i32, _>("max_attempts");
                    sqlx::query("UPDATE intelligence_invocations SET state=$2,result=$3,lease_id=NULL,lease_until=NULL,next_attempt_at=now()+make_interval(secs=>$4),updated_at=now() WHERE id=$1").bind(invocation).bind(if retry{"queued"}else{outcome}).bind(result).bind(2f64.powi(row.get::<i32,_>("attempts")).min(60.0)).execute(&mut *tx).await?;
                    events::emit_in_tx(
                        &mut tx,
                        context.organization_id,
                        target,
                        "invocation.result",
                        &format!("{invocation}:{lease}"),
                        json!({"invocationId":invocation,"state":outcome,"tokensUsed":tokens}),
                    )
                    .await?;
                    json!({"id":invocation,"state":if retry{"queued"}else{outcome}})
                }
            }
        }
        _ => return Err(AppError::Invalid("Unknown coordination capability.".into())),
    };
    tx.commit().await?;
    crate::telemetry_http::operation(operation, context);
    Ok(result)
}
fn operation_id(args: &Value) -> AppResult<&str> {
    operation(args)
}

/// Native operation adapters use the same live issuer/executor/audience ceiling as reservations.
pub async fn validate_automation_context(
    state: &AppState,
    context: &ExecutionContext,
) -> AppResult<()> {
    let Some(grant) = context.automation_grant_id else {
        return Ok(());
    };
    let row = sqlx::query(
        "SELECT target_id,action FROM intelligence_automation_grants WHERE org_id=$1 AND id=$2",
    )
    .bind(context.organization_id)
    .bind(grant)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    grant_authorized(
        state,
        &mut tx,
        context,
        grant,
        row.get("target_id"),
        &row.get::<String, _>("action"),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
