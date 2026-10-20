//! Daily local-time occurrences have one durable identity across DST folds and retries.
use super::{ExecutionContext, coordination as c, events};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Datelike, LocalResult, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
mod trigger;
pub(crate) use trigger::{SignalBinding, Trigger};
pub(crate) mod ceiling;
mod signals;
#[cfg(test)]
pub(crate) mod signals_smoke;
pub(crate) use signals::admit_signal_event_in_tx;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NewRoutine {
    grant_id: Uuid,
    target_id: Uuid,
    action: String,
    timezone: Option<String>,
    local_time: Option<String>,
    weekdays: Option<Vec<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trigger: Option<Trigger>,
    arguments: Value,
    max_tokens: i64,
    max_attempts: i32,
    operation_id: String,
}
fn schedule(zone: &str, time: &str, weekdays: &[i32]) -> AppResult<(Tz, NaiveTime)> {
    let timezone: Tz = zone
        .parse()
        .map_err(|_| AppError::Invalid("Use an IANA timezone.".into()))?;
    let local_time = NaiveTime::parse_from_str(time, "%H:%M")
        .map_err(|_| AppError::Invalid("Use local time HH:MM.".into()))?;
    if weekdays.is_empty()
        || weekdays.len() > 7
        || weekdays.iter().any(|day| !(1..=7).contains(day))
    {
        return Err(AppError::Invalid(
            "Weekdays must use Monday=1 through Sunday=7.".into(),
        ));
    }
    Ok((timezone, local_time))
}
/// A nonexistent spring-forward time is skipped; an ambiguous fold runs once at its first occurrence.
pub fn next_occurrence(
    after: DateTime<Utc>,
    zone: &str,
    time: &str,
    weekdays: &[i32],
) -> AppResult<DateTime<Utc>> {
    let (timezone, local_time) = schedule(zone, time, weekdays)?;
    let local = after.with_timezone(&timezone).date_naive();
    for offset in 0..15 {
        let date = local + chrono::Duration::days(offset);
        if !weekdays.contains(&(date.weekday().number_from_monday() as i32)) {
            continue;
        }
        let candidate = match timezone.from_local_datetime(&date.and_time(local_time)) {
            LocalResult::Single(value) => Some(value),
            LocalResult::Ambiguous(first, second) => Some(first.min(second)),
            LocalResult::None => None,
        };
        if let Some(candidate) = candidate {
            let candidate = candidate.with_timezone(&Utc);
            if candidate > after {
                return Ok(candidate);
            }
        }
    }
    Err(AppError::Invalid(
        "No routine occurrence could be calculated.".into(),
    ))
}
fn occurrence_key(due: DateTime<Utc>, timezone: &str) -> AppResult<String> {
    let tz: Tz = timezone
        .parse()
        .map_err(|_| AppError::Invalid("Invalid stored timezone.".into()))?;
    Ok(format!(
        "{}:{}",
        timezone,
        due.with_timezone(&tz).format("%Y-%m-%dT%H:%M")
    ))
}
pub(super) fn project(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"targetId":row.get::<Uuid,_>("target_id"),"grantId":row.get::<Uuid,_>("grant_id"),"action":row.get::<String,_>("action"),"timezone":row.get::<Option<String>,_>("timezone"),"localTime":row.get::<Option<String>,_>("local_time"),"weekdays":row.get::<Option<Vec<i32>>,_>("weekdays"),"paused":row.get::<bool,_>("paused"),"nextDueAt":row.get::<Option<DateTime<Utc>>,_>("next_due_at"),"trigger":row.get::<Value,_>("trigger"),"arguments":row.get::<Value,_>("arguments"),"maxTokens":row.get::<i64,_>("max_tokens"),"maxAttempts":row.get::<i32,_>("max_attempts")})
}
pub async fn create_in_tx(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    create_bound_in_tx(state, conn, context, args, None).await
}
/// Only the human approval owner may create from its still-pending frozen proposal.
pub(crate) async fn create_approved_in_tx(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    args: Value,
    request: Uuid,
) -> AppResult<Value> {
    create_bound_in_tx(state, conn, context, args, Some(request)).await
}
async fn create_bound_in_tx(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    args: Value,
    approving: Option<Uuid>,
) -> AppResult<Value> {
    let input: NewRoutine =
        serde_json::from_value(args.clone()).map_err(|e| AppError::Invalid(e.to_string()))?;
    super::upstream_maintenance::validate_arguments(&input.action, &input.arguments)?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let grant = c::grant_authorized(
        state,
        conn,
        context,
        input.grant_id,
        input.target_id,
        &input.action,
    )
    .await?;
    let trigger = input.trigger.clone().unwrap_or(Trigger::Calendar);
    let (due, cursor) = match &trigger {
        Trigger::Calendar => (
            Some(next_occurrence(
                Utc::now(),
                input.timezone.as_deref().ok_or(AppError::Forbidden)?,
                input.local_time.as_deref().ok_or(AppError::Forbidden)?,
                input.weekdays.as_deref().ok_or(AppError::Forbidden)?,
            )?),
            None,
        ),
        Trigger::Signals { .. } => {
            if input.action != "agent.invoke"
                || input.timezone.is_some()
                || input.local_time.is_some()
                || input.weekdays.is_some()
            {
                return Err(AppError::Forbidden);
            }
            trigger.validate(context, input.target_id, &input.arguments)?;
            signals::approved_routine_in_tx(conn, context, &input, approving).await?;
            (
                None,
                trigger.binding()?.start_cursor.map(|id| id.to_string()),
            )
        }
    };
    if input.max_tokens <= 0
        || input.max_tokens > 1_000_000
        || !(1..=5).contains(&input.max_attempts)
        || input.max_attempts > grant.get::<i32, _>("max_attempts")
        || due.is_some_and(|due| due >= grant.get::<DateTime<Utc>, _>("expires_at"))
        || serde_json::to_vec(&input.arguments).map_or(true, |v| v.len() > 128000)
    {
        return Err(AppError::Invalid(
            "Routine exceeds its grant budget or expiry.".into(),
        ));
    }
    let hash = c::digest(&args)?;
    let runtime_owner = if super::runtime_affinity::native_action(&input.action) {
        Some(super::runtime_affinity::freeze_in_tx(state, conn, context).await?)
    } else {
        None
    };
    let routine = Uuid::new_v4();
    let mut stored_arguments = input.arguments.clone();
    if !stored_arguments.is_object() {
        return Err(AppError::Invalid(
            "Provide routine arguments as an object.".into(),
        ));
    }
    stored_arguments["_foundryExternalGrantId"] = json!(context.external_grant_id);
    sqlx::query("INSERT INTO intelligence_routines(id,org_id,actor_id,grant_id,target_id,action,timezone,local_time,weekdays,arguments,audience,max_tokens,max_attempts,policy_revision,operation_id,request_hash,next_due_at,trigger,source_cursor,runtime_owner) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20) ON CONFLICT(org_id,actor_id,operation_id) DO NOTHING").bind(routine).bind(context.organization_id).bind(context.actor_id).bind(input.grant_id).bind(input.target_id).bind(&input.action).bind(&input.timezone).bind(&input.local_time).bind(&input.weekdays).bind(&stored_arguments).bind(&context.audience).bind(input.max_tokens).bind(input.max_attempts).bind(context.policy_revision).bind(&input.operation_id).bind(&hash).bind(due).bind(json!(trigger)).bind(cursor).bind(runtime_owner.map(|p|json!(p))).execute(&mut *conn).await?;
    let row = sqlx::query(
        "SELECT * FROM intelligence_routines WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3",
    )
    .bind(context.organization_id)
    .bind(context.actor_id)
    .bind(&input.operation_id)
    .fetch_one(&mut *conn)
    .await?;
    if row.get::<String, _>("request_hash") != hash {
        return Err(AppError::Conflict(
            "This operation names a different routine.".into(),
        ));
    }
    let routine: Uuid = row.get("id");
    events::emit_in_tx(
        conn,
        context.organization_id,
        input.target_id,
        "routine.created",
        &routine.to_string(),
        json!({"routineId":routine}),
    )
    .await?;
    Ok(project(&row))
}
pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let result = match operation {
        "routine.create" => create_in_tx(state, &mut tx, context, args).await?,
        "routine.list" => {
            let target = c::id(&args, "resourceId")?;
            c::authorize(state, &mut tx, context, target, "read").await?;
            let rows=sqlx::query("SELECT * FROM intelligence_routines WHERE org_id=$1 AND target_id=$2 AND actor_id=$3 ORDER BY created_at DESC LIMIT 100").bind(context.organization_id).bind(target).bind(context.actor_id).fetch_all(&mut *tx).await?;
            json!({"routines":rows.iter().map(project).collect::<Vec<_>>()})
        }
        "routine.pause" | "routine.claim" | "routine.complete" => {
            let routine = c::id(&args, "id")?;
            let target: Uuid = sqlx::query_scalar(
                "SELECT target_id FROM intelligence_routines WHERE id=$1 AND org_id=$2",
            )
            .bind(routine)
            .bind(context.organization_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
            c::authorize(state, &mut tx, context, target, "read").await?;
            let row = sqlx::query("SELECT * FROM intelligence_routines WHERE id=$1 FOR UPDATE")
                .bind(routine)
                .fetch_one(&mut *tx)
                .await?;
            if row.get::<Uuid, _>("actor_id") != context.actor_id {
                return Err(AppError::Forbidden);
            }
            if operation == "routine.pause" {
                let paused = args["paused"]
                    .as_bool()
                    .ok_or_else(|| AppError::Invalid("Provide paused.".into()))?;
                if !paused {
                    c::grant_authorized(
                        state,
                        &mut tx,
                        context,
                        row.get("grant_id"),
                        target,
                        &row.get::<String, _>("action"),
                    )
                    .await?;
                }
                sqlx::query("UPDATE intelligence_routines SET paused=$2 WHERE id=$1")
                    .bind(routine)
                    .bind(paused)
                    .execute(&mut *tx)
                    .await?;
                if paused {
                    sqlx::query("UPDATE intelligence_invocations SET state='cancelled',lease_id=NULL,lease_until=NULL,updated_at=now() WHERE id IN(SELECT invocation_id FROM intelligence_routine_occurrences WHERE routine_id=$1) AND state NOT IN('complete','failed','cancelled')").bind(routine).execute(&mut *tx).await?;
                }
                json!({"id":routine,"paused":paused})
            } else if operation == "routine.claim" {
                if row.get::<bool, _>("paused") {
                    return Err(AppError::Conflict("This routine is paused.".into()));
                }
                if row.get::<Value, _>("trigger")["kind"] != "calendar" {
                    return Err(AppError::Forbidden);
                }
                let grant = c::grant_authorized(
                    state,
                    &mut tx,
                    context,
                    row.get("grant_id"),
                    target,
                    &row.get::<String, _>("action"),
                )
                .await?;
                let claim_op = c::operation(&args)?;
                let prior=sqlx::query("SELECT * FROM intelligence_routine_occurrences WHERE routine_id=$1 AND claim_operation_id=$2 FOR UPDATE").bind(routine).bind(claim_op).fetch_optional(&mut *tx).await?;
                let due: DateTime<Utc> = prior
                    .as_ref()
                    .map(|record| record.get("due_at"))
                    .unwrap_or_else(|| row.get("next_due_at"));
                if due > Utc::now() {
                    return Err(AppError::Conflict("This occurrence is not due.".into()));
                }
                let timezone: String = row.get("timezone");
                let key = occurrence_key(due, &timezone)?;
                let lease = Uuid::new_v4();
                let until = Utc::now() + chrono::Duration::seconds(60);
                sqlx::query("INSERT INTO intelligence_routine_occurrences(routine_id,occurrence_key,due_at,lease_id,lease_owner,lease_until,claim_operation_id) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING").bind(routine).bind(&key).bind(due).bind(lease).bind(context.actor_id).bind(until).bind(claim_op).execute(&mut *tx).await?;
                let occurrence=sqlx::query("SELECT * FROM intelligence_routine_occurrences WHERE routine_id=$1 AND occurrence_key=$2 FOR UPDATE").bind(routine).bind(&key).fetch_one(&mut *tx).await?;
                let existing_lease: Option<Uuid> = occurrence.get("lease_id");
                if existing_lease != Some(lease)
                    && occurrence
                        .get::<Option<DateTime<Utc>>, _>("lease_until")
                        .is_some_and(|t| t > Utc::now())
                {
                    if occurrence.get::<String, _>("claim_operation_id") == claim_op
                        && occurrence.get::<Option<Uuid>, _>("lease_owner")
                            == Some(context.actor_id)
                    {
                        let invocation: Option<Uuid> = occurrence.get("invocation_id");
                        tx.commit().await?;
                        return Ok(
                            json!({"id":routine,"occurrenceKey":key,"invocationId":invocation,"leaseId":existing_lease,"leaseUntil":occurrence.get::<Option<DateTime<Utc>>,_>("lease_until")}),
                        );
                    }
                    return Err(AppError::Unavailable(
                        "This occurrence is already claimed.".into(),
                    ));
                }
                let invocation =
                    if let Some(invocation) = occurrence.get::<Option<Uuid>, _>("invocation_id") {
                        invocation
                    } else {
                        let target_version: i64 = sqlx::query_scalar(
                            "SELECT version FROM resources WHERE id=$1 AND org_id=$2",
                        )
                        .bind(target)
                        .bind(context.organization_id)
                        .fetch_one(&mut *tx)
                        .await?;
                        let deadline =
                            (Utc::now() + chrono::Duration::hours(1)).min(grant.get("expires_at"));
                        let input = c::NewInvocation {
                            grant_id: row.get("grant_id"),
                            target_id: target,
                            target_version,
                            action: row.get("action"),
                            operation_id: format!(
                                "routine:{}:{}",
                                routine,
                                c::digest(&json!(key))?[..32].to_string()
                            ),
                            arguments: row.get("arguments"),
                            work_ref: json!({"routineId":routine,"occurrenceKey":key}),
                            max_tokens: row.get("max_tokens"),
                            budget_kind: Some(grant.get("budget_kind")),
                            max_model_calls: Some(grant.get("max_model_calls")),
                            max_input_bytes: Some(grant.get("max_input_bytes")),
                            max_output_bytes: Some(grant.get("max_output_bytes")),
                            max_attempts: row.get("max_attempts"),
                            deadline,
                        };
                        let owner = if super::runtime_affinity::native_action(&input.action) {
                            Some(super::runtime_affinity::routine_in_tx(&mut tx, routine).await?)
                        } else {
                            None
                        };
                        let created =
                            c::create_owned_in_tx(state, &mut tx, context, &input, owner).await?;
                        c::id(&created, "id")?
                    };
                sqlx::query("UPDATE intelligence_routine_occurrences SET invocation_id=$3,lease_id=$4,lease_owner=$5,lease_until=$6 WHERE routine_id=$1 AND occurrence_key=$2").bind(routine).bind(&key).bind(invocation).bind(lease).bind(context.actor_id).bind(until).execute(&mut *tx).await?;
                // Collapse missed occurrences into one bounded catch-up; do not replay an unbounded backlog.
                let next = next_occurrence(
                    Utc::now(),
                    &timezone,
                    &row.get::<String, _>("local_time"),
                    &row.get::<Vec<i32>, _>("weekdays"),
                )?;
                sqlx::query("UPDATE intelligence_routines SET next_due_at=$2 WHERE id=$1")
                    .bind(routine)
                    .bind(next)
                    .execute(&mut *tx)
                    .await?;
                json!({"id":routine,"occurrenceKey":key,"invocationId":invocation,"leaseId":lease,"leaseUntil":until,"nextDueAt":next})
            } else {
                let key = c::text(&args, "occurrenceKey", 160)?;
                let lease = c::id(&args, "leaseId")?;
                let occurrence=sqlx::query("SELECT * FROM intelligence_routine_occurrences WHERE routine_id=$1 AND occurrence_key=$2 FOR UPDATE").bind(routine).bind(key).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
                if occurrence.get::<Option<Uuid>, _>("lease_id") != Some(lease)
                    || occurrence.get::<Option<Uuid>, _>("lease_owner") != Some(context.actor_id)
                {
                    return Err(AppError::Conflict("The occurrence lease is stale.".into()));
                }
                let invocation: Uuid = occurrence
                    .get::<Option<Uuid>, _>("invocation_id")
                    .ok_or_else(|| AppError::Conflict("The occurrence has no work.".into()))?;
                let work = c::load_guarded(state, &mut tx, context, invocation).await?;
                let status: String = work.get("state");
                if !["complete", "failed", "cancelled"].contains(&status.as_str()) {
                    return Err(AppError::Conflict(
                        "The dependent invocation is not terminal.".into(),
                    ));
                }
                // Work result, not a caller's claim, certifies completion.
                sqlx::query("UPDATE intelligence_routine_occurrences SET state=$3,result=$4,lease_until=NULL WHERE routine_id=$1 AND occurrence_key=$2").bind(routine).bind(key).bind(status.as_str()).bind(work.get::<Option<Value>,_>("result")).execute(&mut *tx).await?;
                json!({"id":routine,"occurrenceKey":key,"invocationId":invocation,"state":status})
            }
        }
        _ => return Err(AppError::Invalid("Unknown routine capability.".into())),
    };
    tx.commit().await?;
    Ok(result)
}
