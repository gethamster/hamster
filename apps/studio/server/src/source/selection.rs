//! Selecting a source affects new threads; retained thread bindings stay fixed.
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[cfg(test)]
#[path = "selection_tests.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Selection {
    repository_id: Uuid,
}

pub(super) async fn select(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Selection>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let project_exists: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id=$1 AND org_id=$2 FOR UPDATE")
            .bind(project)
            .bind(org)
            .fetch_optional(&mut *tx)
            .await?;
    if project_exists.is_none() {
        return Err(AppError::NotFound);
    }
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
        .map_err(|_| AppError::Unavailable("Our Git needs sandbox access.".into()))?;
    let selected:Option<bool>=sqlx::query_scalar("SELECT r.selected FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.id=$1 AND r.project_id=$2 AND p.org_id=$3 AND p.tenant_id=$4 AND p.library_id='our-git' AND p.state='active'")
        .bind(input.repository_id).bind(project).bind(org).bind(tenant).fetch_optional(&mut *tx).await?;
    let selected = selected.ok_or(AppError::NotFound)?;
    if !selected {
        sqlx::query(
            "UPDATE our_git_repositories SET selected=false WHERE project_id=$1 AND selected",
        )
        .bind(project)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE our_git_repositories SET selected=true WHERE id=$1")
            .bind(input.repository_id)
            .execute(&mut *tx)
            .await?;
        Authorization::bump_in_tx(
            &mut tx,
            org,
            user.user_id,
            project,
            "source.select",
            json!({"provider":"our_git","repositoryId":input.repository_id}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(
        json!({"provider":"our_git","repositoryId":input.repository_id}),
    ))
}
