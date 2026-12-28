//! A person begins to write to Chief. The project's workspace, when it sleeps, starts while they
//! type, so that it is awake when they send. This is the wake a message asks for, under the
//! message's own access check: it keeps nothing awake, and opening a page never asks for it.
use super::*;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/threads/{id}/wake", post(for_thread))
        .route("/api/v1/projects/{id}/wake", post(for_project))
}

/// Whoever may send a message in the thread.
async fn for_thread(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    wake(&state, user.user_id, id, "thread", "comment").await
}

/// Whoever may start a conversation with Chief in the project.
async fn for_project(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    wake(&state, user.user_id, id, "project", "read").await
}

async fn wake(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    kind: &str,
    permission: &str,
) -> AppResult<StatusCode> {
    let row = sqlx::query("SELECT org_id,project_id FROM resources WHERE id=$1 AND kind=$2")
        .bind(id)
        .bind(kind)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    state
        .authz
        .check(actor, row.get("org_id"), id, permission)
        .await?;
    if let Some(project) = row.get::<Option<Uuid>, _>("project_id") {
        crate::team_work::workspace::prewarm(state, project).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
