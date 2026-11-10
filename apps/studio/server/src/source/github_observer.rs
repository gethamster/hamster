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
    let app = GitHubApp::configured().await?;
    let app = &*app;
    let selected =
        crate::github::authority::SelectedRepository::load(&state.pool, org, project, None).await?;
    let observations = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        stream::iter(selected)
            .map(|selected| async move {
                let repository = Repository {
                    id: selected.binder.repository_id as u64,
                    full_name: selected.binder.full_name.clone(),
                    default_branch: selected.branch.clone(),
                    private: true,
                };
                let result = match selected.binder.grant() {
                    Ok(grant) => {
                        app.merged_revision(&grant, &repository, &selected.branch)
                            .await
                    }
                    Err(error) => {
                        tracing::info!(repository = repository.id, %error, "a selected repository waits for its binder");
                        Err(error.into())
                    }
                };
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
