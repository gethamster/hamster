//! Standalone external proposals. Deliberately unmounted until owner adapters are assembled.
mod admission;
pub mod contracts;
mod dispatch;
mod handlers;
mod owner;
mod store;
mod view;

// Owner contracts are exercised by delivery tests until the adapters are mounted.
#[cfg(test)]
pub(crate) use admission::{DecisionOwner, DispatchResult};
pub(crate) use handlers::{get, get_external, request, respond};
pub(crate) use owner::WorkspaceDecisionOwner;
#[cfg(test)]
pub(crate) use store::StoredChallenge;

#[cfg(test)]
mod smoke;

pub(crate) fn router() -> axum::Router<crate::AppState> {
    axum::Router::new()
        .route(
            "/api/v1/decision-requests/{id}",
            axum::routing::get(browser_get),
        )
        .route(
            "/api/v1/decision-requests/{id}/respond",
            axum::routing::post(browser_respond),
        )
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
}
async fn browser_get(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    human: crate::auth::CurrentUser,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> crate::error::AppResult<axum::Json<serde_json::Value>> {
    Ok(axum::Json(
        get(&state, human, id, &WorkspaceDecisionOwner).await?,
    ))
}
async fn browser_respond(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    human: crate::auth::CurrentUser,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
    axum::Json(response): axum::Json<contracts::HumanResponse>,
) -> crate::error::AppResult<axum::Json<serde_json::Value>> {
    Ok(axum::Json(
        respond(&state, human, id, response, &WorkspaceDecisionOwner).await?,
    ))
}

#[cfg(test)]
mod browser_fixture;
