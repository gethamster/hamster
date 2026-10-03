//! A historical decision remains private to its recorded audience and readable sources.
use super::*;
use sqlx::{Postgres, Transaction};

pub(super) async fn authorize(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    row: &sqlx::postgres::PgRow,
) -> AppResult<()> {
    let audience: Vec<Uuid> = row.get("audience");
    // Browser replies stay private to the actor; native results enter the conversation.
    if !audience.contains(&ctx.actor_id)
        || (ctx.conversation_id.is_some()
            && ctx.audience.iter().any(|actor| !audience.contains(actor)))
    {
        return Err(AppError::Forbidden);
    }
    let destination = ExecutionContext {
        audience,
        ..ctx.clone()
    };
    if !super::super::presentation::snapshot_readable(
        state,
        tx,
        &destination,
        &row.get::<Value, _>("source_snapshot"),
    )
    .await?
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
