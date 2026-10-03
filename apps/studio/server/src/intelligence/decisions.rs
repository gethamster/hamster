//! Human replies release one exact continuation, never a global work queue.
mod origin;
#[cfg(test)]
mod origin_smoke;
mod read;
use super::{ExecutionContext, coordination as c, events};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub async fn consume_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    decision: Uuid,
    invocation: Uuid,
) -> AppResult<()> {
    let row=sqlx::query("SELECT d.*,i.action AS invocation_action,i.target_id AS invocation_target,i.target_version AS invocation_version,i.operation_id AS invocation_operation,i.audience AS invocation_audience,i.request_hash AS invocation_hash FROM intelligence_decisions d JOIN intelligence_invocations i ON i.id=d.invocation_id WHERE d.id=$1 AND d.org_id=$2 AND d.invocation_id=$3 FOR UPDATE OF d").bind(decision).bind(context.organization_id).bind(invocation).fetch_optional(&mut *conn).await?.ok_or(AppError::NotFound)?;
    let target: Uuid = row.get("target_id");
    let status: String = row.get("state");
    let kind: String = row.get("kind");
    let valid = if kind == "approval" {
        status == "approved" || status == "consumed"
    } else {
        status == "answered" || status == "approved" || status == "consumed"
    };
    if !valid
        || row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
        || row.get::<i64, _>("policy_revision") != context.policy_revision
        || target != row.get::<Uuid, _>("invocation_target")
        || row.get::<i64, _>("target_version") != row.get::<i64, _>("invocation_version")
        || row.get::<String, _>("action") != row.get::<String, _>("invocation_action")
        || row.get::<String, _>("action_operation_id")
            != row.get::<String, _>("invocation_operation")
        || row.get::<String, _>("request_hash") != row.get::<String, _>("invocation_hash")
        || row.get::<Vec<Uuid>, _>("audience") != row.get::<Vec<Uuid>, _>("invocation_audience")
    {
        return Err(AppError::Conflict(
            "This decision does not authorize the exact continuation.".into(),
        ));
    }
    if c::decision_required(&row.get::<String, _>("action")) && kind != "approval" {
        return Err(AppError::Forbidden);
    }
    let respondent: Uuid = row.get("respondent_id");
    state
        .authz
        .check_in_tx(
            conn,
            respondent,
            context.organization_id,
            target,
            if kind == "approval" {
                "approve"
            } else {
                "comment"
            },
        )
        .await?;
    for actor in row.get::<Vec<Uuid>, _>("audience") {
        state
            .authz
            .check_in_tx(conn, actor, context.organization_id, target, "read")
            .await?;
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2")
            .bind(context.organization_id)
            .bind(target)
            .fetch_one(&mut *conn)
            .await?;
    if version != row.get::<i64, _>("target_version") {
        return Err(AppError::Conflict(
            "The decision target changed after the question.".into(),
        ));
    }
    validate_sources(state, conn, context, &row).await?;
    sqlx::query("UPDATE intelligence_decisions SET state='consumed',consumed_at=coalesce(consumed_at,now()) WHERE id=$1").bind(decision).execute(&mut *conn).await?;
    Ok(())
}
async fn validate_sources(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    row: &sqlx::postgres::PgRow,
) -> AppResult<()> {
    let decision_context = ExecutionContext {
        audience: row.get("audience"),
        ..context.clone()
    };
    if !super::presentation::snapshot_valid(
        state,
        conn,
        &decision_context,
        &row.get::<Value, _>("source_snapshot"),
    )
    .await?
    {
        return Err(AppError::Conflict(
            "The decision's source evidence or audience changed.".into(),
        ));
    }
    Ok(())
}
fn projection(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"invocationId":row.get::<Uuid,_>("invocation_id"),"kind":row.get::<String,_>("kind"),"question":row.get::<String,_>("question"),"targetId":row.get::<Uuid,_>("target_id"),"targetVersion":row.get::<i64,_>("target_version"),"action":row.get::<String,_>("action"),"operationId":row.get::<String,_>("action_operation_id"),"audience":row.get::<Vec<Uuid>,_>("audience"),"respondentId":row.get::<Uuid,_>("respondent_id"),"policyRevision":row.get::<i64,_>("policy_revision"),"expiresAt":row.get::<DateTime<Utc>,_>("expires_at"),"state":row.get::<String,_>("state"),"answer":row.get::<Option<String>,_>("answer")})
}
pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let result = match operation {
        "decision.create" => {
            let invocation = c::id(&args, "invocationId")?;
            let work = c::load_guarded(state, &mut tx, context, invocation).await?;
            let target: Uuid = work.get("target_id");
            let action: String = work.get("action");
            let kind = c::text(&args, "kind", 30)?;
            if !["approval", "clarification", "connection", "scope", "budget"].contains(&kind) {
                return Err(AppError::Invalid("Unknown decision kind.".into()));
            }
            if c::decision_required(&action) && kind != "approval" {
                return Err(AppError::Invalid(
                    "This effect requires explicit approval.".into(),
                ));
            }
            origin::authorize(state, &mut tx, context, &work, kind).await?;
            if !["queued", "waiting"].contains(&work.get::<String, _>("state").as_str()) {
                return Err(AppError::Conflict(
                    "Only undispatched work can wait for a decision.".into(),
                ));
            }
            let respondent = c::id(&args, "respondentId")?;
            if !work.get::<Vec<Uuid>, _>("audience").contains(&respondent) {
                return Err(AppError::Forbidden);
            }
            state
                .authz
                .check_in_tx(
                    &mut tx,
                    respondent,
                    context.organization_id,
                    target,
                    if kind == "approval" {
                        "approve"
                    } else {
                        "comment"
                    },
                )
                .await?;
            let question = c::text(&args, "question", 16000)?;
            let op = c::operation(&args)?;
            let expiry: DateTime<Utc> = serde_json::from_value(args["expiresAt"].clone())
                .map_err(|_| AppError::Invalid("Provide a decision expiry.".into()))?;
            if expiry <= Utc::now() || expiry > work.get::<DateTime<Utc>, _>("deadline") {
                return Err(AppError::Invalid(
                    "Decision expiry exceeds the work deadline.".into(),
                ));
            }
            let request_hash: String = work.get("request_hash");
            if let Some(existing) =
                sqlx::query("SELECT * FROM intelligence_decisions WHERE invocation_id=$1")
                    .bind(invocation)
                    .fetch_optional(&mut *tx)
                    .await?
            {
                if existing.get::<String, _>("operation_id") != op
                    || existing.get::<String, _>("question") != question
                    || existing.get::<Uuid, _>("respondent_id") != respondent
                    || existing.get::<String, _>("kind") != kind
                    || existing.get::<DateTime<Utc>, _>("expires_at") != expiry
                {
                    return Err(AppError::Conflict(
                        "This continuation already has a different decision.".into(),
                    ));
                }
                validate_sources(state, &mut tx, context, &existing).await?;
                projection(&existing)
            } else {
                let snapshot = super::presentation::capture_source_snapshot(
                    state, &mut tx, context,
                    &json!({"targetId":target,"arguments":work.get::<Value,_>("arguments"),"workRef":work.get::<Value,_>("work_ref")}),
                ).await?;
                let decision = Uuid::new_v4();
                sqlx::query("INSERT INTO intelligence_decisions(id,org_id,invocation_id,requester_id,respondent_id,kind,question,target_id,target_version,action,audience,action_operation_id,policy_revision,request_hash,operation_id,expires_at,source_snapshot) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)").bind(decision).bind(context.organization_id).bind(invocation).bind(context.actor_id).bind(respondent).bind(kind).bind(question).bind(target).bind(work.get::<i64,_>("target_version")).bind(action).bind(work.get::<Vec<Uuid>,_>("audience")).bind(work.get::<String,_>("operation_id")).bind(context.policy_revision).bind(request_hash).bind(op).bind(expiry).bind(snapshot).execute(&mut *tx).await?;
                sqlx::query("UPDATE intelligence_invocations SET state='waiting',dependency_id=$2,updated_at=now() WHERE id=$1").bind(invocation).bind(decision).execute(&mut *tx).await?;
                events::emit_in_tx(&mut tx,context.organization_id,target,"decision.requested",&decision.to_string(),json!({"decisionId":decision,"invocationId":invocation,"respondentId":respondent})).await?;
                let row = sqlx::query("SELECT * FROM intelligence_decisions WHERE id=$1")
                    .bind(decision)
                    .fetch_one(&mut *tx)
                    .await?;
                projection(&row)
            }
        }
        "decision.get" | "decision.reply" | "decision.consume" => {
            let decision = c::id(&args, "id")?;
            let target: Uuid = sqlx::query_scalar(
                "SELECT target_id FROM intelligence_decisions WHERE id=$1 AND org_id=$2",
            )
            .bind(decision)
            .bind(context.organization_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
            c::authorize(state, &mut tx, context, target, "read").await?;
            let row = sqlx::query("SELECT * FROM intelligence_decisions WHERE id=$1 FOR UPDATE")
                .bind(decision)
                .fetch_one(&mut *tx)
                .await?;
            if matches!(operation, "decision.get" | "decision.reply") {
                read::authorize(state, &mut tx, context, &row).await?;
            }
            if operation == "decision.get" {
                projection(&row)
            } else if operation == "decision.consume" {
                let invocation = c::id(&args, "invocationId")?;
                let work = c::load_guarded(state, &mut tx, context, invocation).await?;
                c::grant_authorized(
                    state,
                    &mut tx,
                    context,
                    work.get("grant_id"),
                    target,
                    &work.get::<String, _>("action"),
                )
                .await?;
                consume_in_tx(state, &mut tx, context, decision, invocation).await?;
                json!({"id":decision,"consumed":true})
            } else {
                let connection_decision: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_connection_requests WHERE decision_id=$1)").bind(decision).fetch_one(&mut *tx).await?;
                if connection_decision {
                    return Err(AppError::Conflict(
                        "Authorize the verified connection through its owning request.".into(),
                    ));
                }
                validate_sources(state, &mut tx, context, &row).await?;
                let work = sqlx::query(
                    "SELECT * FROM intelligence_invocations WHERE id=$1 AND org_id=$2 FOR SHARE",
                )
                .bind(row.get::<Uuid, _>("invocation_id"))
                .bind(context.organization_id)
                .fetch_one(&mut *tx)
                .await?;
                if row.get::<Uuid, _>("target_id") != work.get::<Uuid, _>("target_id")
                    || row.get::<i64, _>("target_version") != work.get::<i64, _>("target_version")
                    || row.get::<String, _>("action") != work.get::<String, _>("action")
                    || row.get::<String, _>("action_operation_id")
                        != work.get::<String, _>("operation_id")
                    || row.get::<String, _>("request_hash") != work.get::<String, _>("request_hash")
                    || row.get::<Vec<Uuid>, _>("audience") != work.get::<Vec<Uuid>, _>("audience")
                    || work.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
                    || ["cancelled", "failed", "unknown", "complete"]
                        .contains(&work.get::<String, _>("state").as_str())
                {
                    return Err(AppError::Conflict(
                        "The exact continuation is no longer available.".into(),
                    ));
                }
                let executor_context = ExecutionContext {
                    actor_id: work.get("actor_id"),
                    audience: work.get("audience"),
                    conversation_id: None,
                    automation_grant_id: None,
                    ..context.clone()
                };
                c::grant_authorized(
                    state,
                    &mut tx,
                    &executor_context,
                    work.get("grant_id"),
                    target,
                    &work.get::<String, _>("action"),
                )
                .await?;
                if row.get::<Uuid, _>("respondent_id") != context.actor_id {
                    return Err(AppError::Forbidden);
                }
                let kind: String = row.get("kind");
                c::authorize(
                    state,
                    &mut tx,
                    context,
                    target,
                    if kind == "approval" {
                        "approve"
                    } else {
                        "comment"
                    },
                )
                .await?;
                if row.get::<i64, _>("policy_revision") != context.policy_revision
                    || row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
                {
                    return Err(AppError::Conflict(
                        "This question expired or its authority changed.".into(),
                    ));
                }
                let target_version: i64 =
                    sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2")
                        .bind(context.organization_id)
                        .bind(target)
                        .fetch_one(&mut *tx)
                        .await?;
                if target_version != row.get::<i64, _>("target_version") {
                    return Err(AppError::Conflict("The question's target changed.".into()));
                }
                let decision_value = c::text(&args, "decision", 20)?;
                if !["approve", "deny", "answer"].contains(&decision_value)
                    || kind == "approval" && decision_value == "answer"
                {
                    return Err(AppError::Invalid(
                        "Reply with the required typed decision.".into(),
                    ));
                }
                let answer = args["answer"].as_str().unwrap_or("");
                if answer.len() > 16000 || decision_value == "answer" && answer.trim().is_empty() {
                    return Err(AppError::Invalid("Provide a bounded answer.".into()));
                }
                let op = c::operation(&args)?;
                let next = match decision_value {
                    "approve" => "approved",
                    "deny" => "denied",
                    _ => "answered",
                };
                if row.get::<String, _>("state") != "pending" {
                    if row
                        .get::<Option<String>, _>("reply_operation_id")
                        .as_deref()
                        != Some(op)
                        || row.get::<Option<String>, _>("answer").as_deref() != Some(answer)
                        || ![next, "consumed"].contains(&row.get::<String, _>("state").as_str())
                    {
                        return Err(AppError::Conflict(
                            "This question already has a different reply.".into(),
                        ));
                    }
                    projection(&row)
                } else {
                    sqlx::query("UPDATE intelligence_decisions SET state=$2,answer=$3,reply_operation_id=$4,replied_by=$5,replied_at=now() WHERE id=$1").bind(decision).bind(next).bind(answer).bind(op).bind(context.actor_id).execute(&mut *tx).await?;
                    // A reply can resume only this exact waiting dependency. Dispatch still revalidates authority.
                    sqlx::query("UPDATE intelligence_invocations SET state=$3,next_attempt_at=now(),updated_at=now() WHERE id=$1 AND dependency_id=$2 AND state='waiting'").bind(row.get::<Uuid,_>("invocation_id")).bind(decision).bind(if next=="denied"{"cancelled"}else{"queued"}).execute(&mut *tx).await?;
                    events::emit_in_tx(&mut tx,context.organization_id,target,"decision.replied",&decision.to_string(),json!({"decisionId":decision,"invocationId":row.get::<Uuid,_>("invocation_id"),"state":next})).await?;
                    let row = sqlx::query("SELECT * FROM intelligence_decisions WHERE id=$1")
                        .bind(decision)
                        .fetch_one(&mut *tx)
                        .await?;
                    projection(&row)
                }
            }
        }
        _ => return Err(AppError::Invalid("Unknown decision capability.".into())),
    };
    tx.commit().await?;
    Ok(result)
}
