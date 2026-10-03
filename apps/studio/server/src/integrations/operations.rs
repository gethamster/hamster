use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

pub fn validate_operation(operation: &str) -> AppResult<()> {
    if operation.is_empty()
        || operation.len() > 128
        || !operation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
    {
        return Err(AppError::Invalid(
            "A bounded operation ID is required.".into(),
        ));
    }
    Ok(())
}
pub async fn begin(
    state: &AppState,
    org: Uuid,
    resource: Uuid,
    actor: Uuid,
    operation: &str,
    action: &str,
    payload: &Value,
) -> AppResult<Option<Value>> {
    validate_operation(operation)?;
    let hash = hex::encode(Sha256::digest(
        serde_json::to_vec(&(resource, action, payload))
            .map_err(|e| AppError::Internal(e.into()))?,
    ));
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,$5,$6,$7,'pending') ON CONFLICT DO NOTHING")
  .bind(org).bind(resource).bind(actor).bind(operation).bind(action).bind(&hash).bind(payload).execute(&mut *tx).await?;
    let row=sqlx::query("SELECT request_hash,state,result,lease_until>now() AS leased FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 FOR UPDATE").bind(org).bind(actor).bind(operation).fetch_one(&mut *tx).await?;
    if row.get::<String, _>("request_hash") != hash {
        return Err(AppError::Conflict(
            "This operation ID already names a different request.".into(),
        ));
    }
    if row.get::<String, _>("state") == "complete" {
        let result = row.get("result");
        tx.commit().await?;
        return Ok(Some(result));
    }
    if row.get::<Option<bool>, _>("leased") == Some(true) {
        return Err(AppError::Unavailable(
            "This operation is still being reconciled. Retry with the same operation ID.".into(),
        ));
    }
    sqlx::query("UPDATE backend_operations SET state='dispatching',lease_until=now()+interval '80 seconds',updated_at=now() WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(org).bind(actor).bind(operation).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(None)
}
pub async fn finish(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    result: &AppResult<Value>,
) -> AppResult<()> {
    let (status, data) = match result {
        Ok(value) => ("complete", Some(value)),
        Err(AppError::Unavailable(_)) => ("unknown", None),
        Err(_) => ("rejected", None),
    };
    sqlx::query("UPDATE backend_operations SET state=$4,result=$5,lease_until=NULL,updated_at=now() WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(org).bind(actor).bind(operation).bind(status).bind(data).execute(&state.pool).await?;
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
