//! Organization GitHub settings: connected installations, the repositories they
//! grant, and each project's selected repositories.
use super::{GitHubApp, app::Repository, tokens};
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
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// Most repositories a project's threads clone.
const MAX_PROJECT_REPOSITORIES: usize = 10;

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
        "SELECT project_id,installation_id,repository_id,full_name,default_branch FROM project_repositories WHERE org_id=$1 ORDER BY full_name",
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Selection {
    repositories: Vec<Selected>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Selected {
    installation_id: i64,
    repository_id: i64,
}

/// Replace a project's repositories. Every one must come from a single
/// installation this organization connected, and be granted to it right now.
pub(super) async fn select(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Selection>,
) -> AppResult<Json<Value>> {
    let app = GitHubApp::configured()?;
    if input.repositories.len() > MAX_PROJECT_REPOSITORIES {
        return Err(AppError::Invalid(format!(
            "A project can work on at most {MAX_PROJECT_REPOSITORIES} repositories."
        )));
    }
    let installation = input.repositories.first().map(|r| r.installation_id);
    if input
        .repositories
        .iter()
        .any(|r| Some(r.installation_id) != installation)
    {
        return Err(AppError::Invalid(
            "Choose repositories from one GitHub account per project.".into(),
        ));
    }
    let granted: Vec<Repository> = match installation {
        Some(id) => {
            let connected: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1 AND installation_id=$2)")
                .bind(org).bind(id).fetch_one(&state.pool).await?;
            if !connected {
                return Err(AppError::NotFound);
            }
            app.repositories(id as u64).await?
        }
        None => Vec::new(),
    };
    let mut chosen = Vec::new();
    for selected in &input.repositories {
        let repository = granted
            .iter()
            .find(|r| r.id as i64 == selected.repository_id)
            .ok_or_else(|| {
                AppError::Invalid("That repository isn't granted to the GitHub App.".into())
            })?;
        if !chosen.iter().any(|r: &&Repository| r.id == repository.id) {
            chosen.push(repository);
        }
    }
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE org_id=$1 AND id=$2)")
            .bind(org)
            .bind(project)
            .fetch_one(&mut *tx)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    sqlx::query("DELETE FROM project_repositories WHERE org_id=$1 AND project_id=$2")
        .bind(org)
        .bind(project)
        .execute(&mut *tx)
        .await?;
    for repository in &chosen {
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(project)
            .bind(org)
            .bind(installation)
            .bind(repository.id as i64)
            .bind(&repository.full_name)
            .bind(&repository.default_branch)
            .bind(user.user_id)
            .execute(&mut *tx)
            .await?;
    }
    let names: Vec<&str> = chosen.iter().map(|r| r.full_name.as_str()).collect();
    Authorization::bump_in_tx(
        &mut tx,
        org,
        user.user_id,
        project,
        "project.repositories",
        json!({"repositories": names}),
    )
    .await?;
    tx.commit().await?;
    if let Err(error) = tokens::rotate_project(&state, org, project).await {
        tracing::warn!(%project, %error, "the project's GitHub token will be written on the next rotation");
    }
    Ok(Json(json!({"projectId": project, "repositories": names})))
}
