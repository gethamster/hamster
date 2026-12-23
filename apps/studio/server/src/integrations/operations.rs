use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;

pub use studio_core::operation_ids::validate_operation;
/// Proof that this caller holds the current `dispatching` reservation.
#[derive(Debug, PartialEq)]
pub struct Lease {
    until: DateTime<Utc>,
    was_pending: bool,
}
impl Lease {
    /// State observed under the same row lock that grants this dispatch lease.
    pub(super) fn was_pending(&self) -> bool {
        self.was_pending
    }
}
#[derive(Debug, PartialEq)]
pub enum Reservation {
    Complete(Value),
    Held(Lease),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dispatch {
    Direct,
    Queued,
}

pub async fn begin(
    state: &AppState,
    org: Uuid,
    resource: Uuid,
    actor: Uuid,
    operation: &str,
    action: &str,
    payload: &Value,
) -> AppResult<Reservation> {
    begin_for(
        state,
        org,
        resource,
        actor,
        operation,
        action,
        payload,
        Dispatch::Direct,
    )
    .await
}

pub(super) async fn begin_admission(
    state: &AppState,
    org: Uuid,
    resource: Uuid,
    actor: Uuid,
    operation: &str,
    payload: &Value,
) -> AppResult<Reservation> {
    begin_for(
        state,
        org,
        resource,
        actor,
        operation,
        "agent_message",
        payload,
        Dispatch::Queued,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn begin_for(
    state: &AppState,
    org: Uuid,
    resource: Uuid,
    actor: Uuid,
    operation: &str,
    action: &str,
    payload: &Value,
    dispatch: Dispatch,
) -> AppResult<Reservation> {
    validate_operation(operation)?;
    let mut tx = state.pool.begin().await?;
    let row = reserve_in_tx(&mut tx, org, resource, actor, operation, action, payload).await?;
    if row.get::<String, _>("state") == "complete" {
        let result = row.get("result");
        tx.commit().await?;
        return Ok(Reservation::Complete(result));
    }
    if dispatch == Dispatch::Direct && row.get::<Value, _>("request")["browserAdmission"] == true {
        return Err(AppError::Unavailable(
            "This message is queued for delivery. Retry with the same operation ID.".into(),
        ));
    }
    if row.get::<Option<bool>, _>("leased") == Some(true) {
        return Err(AppError::Unavailable(
            "This operation is still being reconciled. Retry with the same operation ID.".into(),
        ));
    }
    let was_pending = row.get::<&str, _>("state") == "pending";
    // Selection releases its lock before this claim. A queued withdrawal that won
    // that gap must remain rejected; direct operations retain their retry behavior.
    let until = sqlx::query_scalar("UPDATE backend_operations SET state='dispatching',lease_until=now()+interval '80 seconds',updated_at=now() WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND (state<>'rejected' OR $4) RETURNING lease_until")
        .bind(org).bind(actor).bind(operation).bind(dispatch == Dispatch::Direct)
        .fetch_optional(&mut *tx).await?
        .ok_or_else(|| AppError::Unavailable("This queued message is no longer waiting for delivery.".into()))?;
    tx.commit().await?;
    Ok(Reservation::Held(Lease { until, was_pending }))
}
/// Takes over a dispatch nobody works on any more: its caller left before an outcome, or the
/// outcome is unknown. `None` when somebody does, or when it is decided.
pub(crate) async fn take_over(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
) -> AppResult<Option<Lease>> {
    let until = sqlx::query_scalar("UPDATE backend_operations SET state='dispatching',lease_until=now()+interval '80 seconds',updated_at=now() WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND (state='unknown' OR (state='dispatching' AND lease_until<=now())) RETURNING lease_until")
        .bind(org).bind(actor).bind(operation)
        .fetch_optional(&state.pool).await?;
    Ok(until.map(|until| Lease {
        until,
        was_pending: false,
    }))
}
/// Reserves immutable input without claiming dispatch. The caller commits its admission.
pub(crate) async fn reserve_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    resource: Uuid,
    actor: Uuid,
    operation: &str,
    action: &str,
    payload: &Value,
) -> AppResult<PgRow> {
    validate_operation(operation)?;
    let hash = hex::encode(Sha256::digest(
        serde_json::to_vec(&(resource, action, payload))
            .map_err(|e| AppError::Internal(e.into()))?,
    ));
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,$5,$6,$7,'pending') ON CONFLICT DO NOTHING")
        .bind(org).bind(resource).bind(actor).bind(operation).bind(action).bind(&hash).bind(payload).execute(&mut **tx).await?;
    let row = sqlx::query("SELECT request_hash,request,state,result,lease_until>now() AS leased FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 FOR UPDATE")
        .bind(org).bind(actor).bind(operation).fetch_one(&mut **tx).await?;
    if row.get::<String, _>("request_hash") != hash {
        return Err(AppError::Conflict(
            "This operation ID already names a different request.".into(),
        ));
    }
    Ok(row)
}

fn outcome(result: &AppResult<Value>) -> (&'static str, Option<&Value>) {
    match result {
        Ok(value) => ("complete", Some(value)),
        Err(AppError::Unavailable(_)) => ("unknown", None),
        Err(_) => ("rejected", None),
    }
}
/// Records the outcome only while `lease` is still the current reservation.
pub async fn finish(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    lease: &Lease,
    result: &AppResult<Value>,
) -> AppResult<()> {
    let (status, data) = outcome(result);
    finish_as(state, org, actor, operation, lease, status, data).await
}

/// Records the agent connection an answer was given over (`None` for the web page), so that a
/// later send of it goes over the same one.
pub(crate) async fn record_connection(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    connection: Option<Uuid>,
) -> AppResult<()> {
    sqlx::query("UPDATE backend_operations SET request=jsonb_set(request,'{connection}',$4) WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(org).bind(actor).bind(operation).bind(json!(connection))
        .execute(&state.pool).await?;
    Ok(())
}

/// What [`record_connection`] recorded. The outer `None` is an answer without a record: an
/// older Studio took it.
pub(crate) async fn recorded_connection(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
) -> AppResult<Option<Option<Uuid>>> {
    let recorded = sqlx::query_scalar::<_, Option<Value>>("SELECT request->'connection' FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(org).bind(actor).bind(operation)
        .fetch_optional(&state.pool).await?.flatten();
    recorded
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| AppError::Internal(error.into()))
}

/// Publishes a queued dispatch outcome only while this worker owns its lease.
pub(super) async fn finish_as(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    lease: &Lease,
    status: &str,
    data: Option<&Value>,
) -> AppResult<()> {
    let updated=sqlx::query("UPDATE backend_operations SET state=$4,result=$5,lease_until=NULL,updated_at=now() WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND state='dispatching' AND lease_until=$6").bind(org).bind(actor).bind(operation).bind(status).bind(data).bind(lease.until).execute(&state.pool).await?;
    if updated.rows_affected() == 0 {
        tracing::warn!(
            operation,
            status,
            "a newer reservation superseded this operation outcome"
        );
    }
    Ok(())
}
/// Binds a queued message to the runtime event identity before its delivery begins.
pub(super) async fn record_event_delivery(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    lease: &Lease,
    delivery: &str,
) -> AppResult<()> {
    let updated = sqlx::query("UPDATE backend_operations SET request=jsonb_set(request,'{eventDeliveryId}',to_jsonb($5::text)) WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND state='dispatching' AND lease_until=$4")
        .bind(org).bind(actor).bind(operation).bind(lease.until).bind(delivery).execute(&state.pool).await?;
    if updated.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "The message dispatch lease changed.".into(),
        ));
    }
    Ok(())
}

/// Records a committed receipt without holding a reservation; never overwrites `complete`.
pub async fn finish_observed(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    receipt: &Value,
) -> AppResult<()> {
    sqlx::query("UPDATE backend_operations SET state='complete',result=$4,lease_until=NULL,updated_at=now() WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND state<>'complete'").bind(org).bind(actor).bind(operation).bind(receipt).execute(&state.pool).await?;
    Ok(())
}
pub async fn frozen_request(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    proposed: Option<&Value>,
) -> AppResult<Option<Value>> {
    let stored:Option<Value>=sqlx::query_scalar("SELECT request->'upstreamRequest' FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(org).bind(actor).bind(operation).fetch_one(&state.pool).await?;
    if stored.is_some() {
        return Ok(stored);
    }
    if let Some(proposed) = proposed {
        sqlx::query("UPDATE backend_operations SET request=jsonb_set(request,'{upstreamRequest}',$4) WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND NOT(request ? 'upstreamRequest')").bind(org).bind(actor).bind(operation).bind(proposed).execute(&state.pool).await?;
        return Ok(Some(proposed.clone()));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_uncertain_delivery_blocks_the_next_message() {
        assert_eq!(
            outcome(&Err(AppError::Unavailable("lost".into()))).0,
            "unknown"
        );
        // A not-ready agent or route guarantees that nothing was delivered.
        assert_eq!(outcome(&Err(AppError::AgentSessionStarting)).0, "rejected");
    }
}
