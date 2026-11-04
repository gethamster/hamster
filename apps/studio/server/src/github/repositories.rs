//! Organization GitHub settings: connected installations, the repositories they
//! grant, and each project's selected repositories.
use super::{GitHubApp, tokens};
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

async fn installations(state: &AppState, org: Uuid) -> AppResult<Vec<(i64, String, String)>> {
    Ok(sqlx::query_as(
        "SELECT installation_id,account_login,account_type FROM github_installations WHERE org_id=$1 ORDER BY account_login",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?)
}

pub(super) async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let app = GitHubApp::get();
    let connected = installations(&state, org).await?;
    let mut repositories = Vec::new();
    let mut unavailable = false;
    if let Some(app) = app {
        for (installation, _, _) in &connected {
            match app.repositories(*installation as u64).await {
                Ok(list) => repositories.extend(list.into_iter().map(|r| {
                    json!({"installationId": installation, "id": r.id, "fullName": r.full_name, "defaultBranch": r.default_branch, "private": r.private})
                })),
                Err(error) => {
                    tracing::warn!(%installation, %error, "GitHub installation repositories unavailable");
                    unavailable = true;
                }
            }
        }
    }
    let selected = sqlx::query(
        "SELECT project_id,installation_id,repository_id,full_name,default_branch,COALESCE(base_branch,default_branch) AS base_branch FROM project_repositories WHERE org_id=$1 ORDER BY full_name",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    let selected: Vec<Value> = selected
        .iter()
        .map(|row| {
            json!({
                "projectId": row.get::<Uuid, _>("project_id"),
                "installationId": row.get::<i64, _>("installation_id"),
                "id": row.get::<i64, _>("repository_id"),
                "fullName": row.get::<String, _>("full_name"),
                "defaultBranch": row.get::<String, _>("default_branch"),
                "baseBranch": row.get::<String, _>("base_branch"),
            })
        })
        .collect();
    let projects: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id,name FROM projects WHERE org_id=$1 ORDER BY name")
            .bind(org)
            .fetch_all(&state.pool)
            .await?;
    Ok(Json(json!({
        "configured": app.is_some(),
        "projects": projects.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "appSlug": app.map(|app| app.slug.clone()),
        "installUrl": app.map(|app| app.install_url()),
        "installations": connected.iter().map(|(id, login, kind)| json!({"id": id, "account": login, "accountType": kind})).collect::<Vec<_>>(),
        "repositories": repositories,
        "repositoriesUnavailable": unavailable,
        "projectRepositories": selected,
    })))
}

pub(super) async fn disconnect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, installation)): Path<(Uuid, i64)>,
) -> AppResult<StatusCode> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT project_id FROM project_repositories WHERE org_id=$1 AND installation_id=$2",
    )
    .bind(org)
    .bind(installation)
    .fetch_all(&mut *tx)
    .await?;
    let removed =
        sqlx::query("DELETE FROM github_installations WHERE org_id=$1 AND installation_id=$2")
            .bind(org)
            .bind(installation)
            .execute(&mut *tx)
            .await?;
    if removed.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Authorization::bump_in_tx(
        &mut tx,
        org,
        user.user_id,
        org,
        "github.installation.disconnect",
        json!({"installationId": installation}),
    )
    .await?;
    tx.commit().await?;
    for project in projects {
        if let Err(error) = tokens::rotate_project(&state, org, project).await {
            tracing::warn!(%project, %error, "removing a project's GitHub token is pending");
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
