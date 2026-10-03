//! Instructions-only organization skills and human connection authorization requests.
mod automation;
mod automation_sources;
mod connections;
mod skills;
#[cfg(test)]
mod smoke;
use super::ExecutionContext;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
pub use automation_sources::{
    capture_automation_sources_in_tx, validate_automation_sources_in_tx,
    with_automation_read_sources_in_tx,
};
pub use connections::verified_connection_decision_in_tx;
use serde_json::Value;

pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "automation.request" => automation::request(state, ctx, args).await,
        "automation.get" | "automation.authorize" => {
            automation::operation(state, ctx, operation, args).await
        }
        "guidance.put" => skills::put(state, ctx, args).await,
        "guidance.get" => skills::get(state, ctx, args).await,
        "guidance.list" => skills::list(state, ctx, false, args).await,
        "guidance.package" => skills::list(state, ctx, true, args).await,
        "guidance.delete" => skills::disable(state, ctx, args).await,
        "people.list" => skills::people(state, ctx).await,
        "connection.request" => connections::request_connection(state, ctx, args).await,
        "connection.get" | "connection.authorize" => {
            connections::connection(state, ctx, operation, args).await
        }
        _ => Err(AppError::Invalid("Unsupported guidance operation.".into())),
    }
}
