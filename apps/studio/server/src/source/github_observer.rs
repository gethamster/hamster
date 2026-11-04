//! Observe approved GitHub merges without owning or changing GitHub refs.
use super::{
    Provider,
    revisions::{Observation, record},
};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    github::{GitHubApp, app::Repository},
};
use axum::{
    Json,
    extract::{Path, State},
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Selected {
    installation_id: i64,
    repository_id: i64,
    full_name: String,
    branch: String,
}

pub(super) async fn refresh(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    let app = GitHubApp::configured()?;
    let selected=sqlx::query_as::<_,Selected>("SELECT installation_id,repository_id,full_name,COALESCE(base_branch,default_branch) AS branch FROM project_repositories WHERE project_id=$1 AND org_id=$2 AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected) ORDER BY repository_id")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    let observations = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        stream::iter(selected)
            .map(|selected| async move {
                let repository = Repository {
                    id: selected.repository_id as u64,
                    full_name: selected.full_name,
                    default_branch: selected.branch.clone(),
                    private: true,
                };
                let result = app
                    .merged_revision(
                        selected.installation_id as u64,
                        &repository,
                        &selected.branch,
                    )
                    .await;
                (repository.id, selected.branch, result)
            })
            .buffer_unordered(4)
            .collect::<Vec<_>>(),
    )
    .await
    .map_err(|_| {
        AppError::Unavailable(
            "Source refresh timed out; retry to reconcile completed observations.".into(),
        )
    })?;
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let mut observed = Vec::new();
    let mut unavailable = Vec::new();
    for (repository, branch, result) in observations {
        match result {
            Ok(Some(merged)) => {
                let revision = Observation {
                    provider: Provider::Github,
                    repository_id: repository.to_string(),
                    branch_ref: format!("refs/heads/{branch}"),
                    commit_sha: merged.commit_sha,
                    tree_sha: merged.tree_sha,
                    approval_reference: format!("github:{}", merged.pull_request),
                    merged_at: merged.merged_at,
                };
                observed.push(record(&state.pool, project, &revision).await?);
            }
            Ok(None) => {}
            Err(_) => unavailable.push(repository.to_string()),
        }
    }
    Ok(Json(
        json!({"revisionIds":observed,"unavailableRepositories":unavailable}),
    ))
}
