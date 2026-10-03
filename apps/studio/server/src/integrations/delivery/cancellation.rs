//! Cancellation uses Horde's existing project-scoped operation. Its receipt
//! acknowledges cancellation; worker process cleanup remains owned by Horde.
use super::*;

pub(super) async fn stop(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    operation: &str,
) -> AppResult<Value> {
    let active = run(state, scope).await?;
    let request = operations::frozen_request(
        state,
        scope.org,
        actor,
        operation,
        Some(&json!({"task":active})),
    )
    .await?
    .ok_or_else(|| AppError::Unavailable("Cancellation identity could not be reserved.".into()))?;
    if request["task"].as_str() != Some(active.as_str()) {
        return Err(AppError::Conflict(
            "This cancellation belongs to an earlier Run. Reconcile its original operation.".into(),
        ));
    }
    let current = summary(state, scope, clients).await?;
    // The preflight must identify the exact owning Run, even when no checkpoint
    // exists. A generic or absent summary cannot establish cancellation scope.
    if current["task"].as_str() != Some(active.as_str()) || current["run"].is_null() {
        return Err(AppError::Unavailable(
            "Cancellation requires the exact owning Run evidence.".into(),
        ));
    }
    let receipt = match current["status"].as_str() {
        Some("cancelled") => {
            return Ok(
                json!({"runId":active,"backend":{"stop":current,"cancellationRequested":true,"reconciled":true}}),
            );
        }
        Some("succeeded" | "failed" | "completed") => {
            return Err(AppError::Conflict("This Run has already finished.".into()));
        }
        Some(_) => {
            clients
                .horde(&scope.backend_project, &scope.tenant, "cancel", &request)
                .await?
        }
        None => {
            return Err(AppError::Unavailable("Run status is unavailable.".into()));
        }
    };
    if receipt["cancelled"] != true {
        return Err(AppError::Unavailable(
            "Delivery returned no cancellation acknowledgment. Reconcile the same operation."
                .into(),
        ));
    }
    Ok(json!({"runId":active,"backend":{"stop":receipt,"cancellationRequested":true}}))
}
