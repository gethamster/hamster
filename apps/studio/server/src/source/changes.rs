//! Project change discovery and exact-revision review. Reading never submits work.
use super::submissions;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

mod accepted;
mod github;
mod our_git;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Change {
    id: String,
    provider: String,
    title: String,
    repository_id: String,
    repository: String,
    branch: String,
    base_branch: String,
    head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    merge_sha: Option<String>,
    blockers: Vec<String>,
    can_review: bool,
    can_approve: bool,
    checks: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<String>,
}

enum ChangeId {
    Thread(Uuid),
    Submission(Uuid),
    Revision(Uuid),
    Github(i64, u64),
}

impl ChangeId {
    fn parse(id: &str) -> AppResult<Self> {
        let parts = id.split(':').collect::<Vec<_>>();
        match parts.as_slice() {
            ["thread", id] => id.parse().map(Self::Thread).map_err(|_| AppError::NotFound),
            ["submission", id] => id
                .parse()
                .map(Self::Submission)
                .map_err(|_| AppError::NotFound),
            ["revision", id] => id
                .parse()
                .map(Self::Revision)
                .map_err(|_| AppError::NotFound),
            ["github", repository, number] => {
                let repository = repository.parse::<i64>().map_err(|_| AppError::NotFound)?;
                let number = number.parse::<u64>().map_err(|_| AppError::NotFound)?;
                if repository <= 0 || number == 0 {
                    return Err(AppError::NotFound);
                }
                Ok(Self::Github(repository, number))
            }
            _ => Err(AppError::NotFound),
        }
    }
}

async fn authorize(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
) -> AppResult<()> {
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
    Ok(())
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    authorize(&state, &user, org, project).await?;
    let (our, github) = tokio::join!(
        our_git::list(&state, org, project),
        github::list(&state, org, project)
    );
    let mut changes = Vec::new();
    let mut errors = Vec::new();
    for result in [our, github] {
        match result {
            Ok((items, notices)) => {
                changes.extend(items);
                errors.extend(notices);
            }
            Err(error) => errors.push(public_error(&error)),
        }
    }
    changes.extend(accepted::list(&state, org, project).await?);
    let represented = changes
        .iter()
        .filter(|change| !change.id.starts_with("revision:"))
        .filter_map(|change| {
            change
                .merge_sha
                .as_ref()
                .map(|sha| (change.repository_id.clone(), sha.clone()))
        })
        .collect::<std::collections::HashSet<_>>();
    changes.retain(|change| {
        !change.id.starts_with("revision:")
            || !represented.contains(&(change.repository_id.clone(), change.head_sha.clone()))
    });
    // An authorization change while providers are being read must not leak a result.
    authorize(&state, &user, org, project).await?;
    Ok(Json(json!({"changes":changes,"errors":errors})))
}

fn public_error(error: &AppError) -> String {
    match error {
        AppError::Unavailable(message)
        | AppError::Conflict(message)
        | AppError::Invalid(message) => message.clone(),
        _ => "Some source changes could not be loaded. Refresh to try again.".into(),
    }
}

pub(super) async fn detail(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, String)>,
) -> AppResult<Json<Change>> {
    authorize(&state, &user, org, project).await?;
    let value = load(&state, org, project, ChangeId::parse(&id)?, true).await?;
    authorize(&state, &user, org, project).await?;
    Ok(Json(value))
}

async fn load(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: ChangeId,
    detail: bool,
) -> AppResult<Change> {
    match id {
        ChangeId::Thread(id) => our_git::thread(state, org, project, id, detail).await,
        ChangeId::Submission(id) => our_git::submission(state, org, project, id, detail).await,
        ChangeId::Revision(id) => accepted::detail(state, org, project, id, detail).await,
        ChangeId::Github(repository, number) => {
            github::detail(state, org, project, repository, number, detail).await
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ReviewInput {
    operation_id: Uuid,
    head_sha: String,
}

pub(super) async fn review(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, String)>,
    Json(input): Json<ReviewInput>,
) -> AppResult<Json<Change>> {
    authorize(&state, &user, org, project).await?;
    match ChangeId::parse(&id)? {
        ChangeId::Thread(thread) => {
            let _ = submissions::submit(
                State(state.clone()),
                user,
                Path((org, project)),
                Json(submissions::Input {
                    operation_id: input.operation_id,
                    thread_id: thread,
                    head_sha: input.head_sha,
                }),
            )
            .await?;
            Ok(Json(
                our_git::submission(&state, org, project, input.operation_id, true).await?,
            ))
        }
        id => {
            let change = load(&state, org, project, id, true).await?;
            if change.head_sha != input.head_sha {
                return Err(stale());
            }
            Ok(Json(change))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ApprovalInput {
    operation_id: Uuid,
    head_sha: String,
    base_sha: Option<String>,
    merge_method: Option<String>,
}

pub(super) async fn approve(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, String)>,
    Json(input): Json<ApprovalInput>,
) -> AppResult<Json<Change>> {
    authorize(&state, &user, org, project).await?;
    match ChangeId::parse(&id)? {
        ChangeId::Submission(id) => {
            let current = our_git::submission(&state, org, project, id, true).await?;
            if current.state == "pending" && !current.can_approve {
                return Err(stale());
            }
            let _ = submissions::approve(
                State(state.clone()),
                user,
                Path((org, project, id)),
                Json(submissions::Approval {
                    head_sha: input.head_sha,
                }),
            )
            .await?;
            Ok(Json(
                our_git::submission(&state, org, project, id, true).await?,
            ))
        }
        ChangeId::Github(repository, number) => Ok(Json(
            github::approve(&state, user, org, project, repository, number, input).await?,
        )),
        ChangeId::Thread(_) => Err(AppError::Conflict(
            "Review the exact change before approving it.".into(),
        )),
        ChangeId::Revision(_) => Err(AppError::Conflict(
            "This source revision is already approved.".into(),
        )),
    }
}

fn stale() -> AppError {
    AppError::Conflict("Source changed. Review the current revision before approving it.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn change_ids_are_bounded_provider_identities() {
        assert!(matches!(
            ChangeId::parse("github:123:4"),
            Ok(ChangeId::Github(123, 4))
        ));
        for invalid in [
            "github:0:4",
            "github:1:0",
            "github:-1:2",
            "github:1:2:3",
            "thread:../../x",
            "submission:none",
        ] {
            assert!(ChangeId::parse(invalid).is_err());
        }
    }
}
