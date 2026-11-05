//! Shared argument parsing and target authorization for native operations.
use super::ExecutionContext;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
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
