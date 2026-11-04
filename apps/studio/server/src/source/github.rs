//! GitHub repository selection owned by Source, independently of Releases.
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
    github::{GitHubApp, app::Repository, tokens},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Most repositories a project's threads clone.
const MAX_PROJECT_REPOSITORIES: usize = 10;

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
