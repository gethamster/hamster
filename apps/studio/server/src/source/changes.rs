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

#[derive(Clone, Copy)]
struct Permissions {
    read: bool,
    write: bool,
    merge: bool,
    github: bool,
}

impl Permissions {
    fn allows(self, provider: &str) -> bool {
        match provider {
            "our_git" => self.read,
            "github" => self.github,
            _ => false,
        }
    }

    fn apply(self, change: Change) -> Change {
        if change.provider != "our_git" {
            return change;
        }
        Change {
            can_review: change.can_review && self.write,
            can_approve: change.can_approve && self.merge,
            ..change
        }
    }
}

async fn allowed(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    resource: Uuid,
    action: &str,
) -> AppResult<bool> {
    match state.authz.check(user.user_id, org, resource, action).await {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn authorize(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
) -> AppResult<Permissions> {
    let permissions = Permissions {
        read: allowed(state, user, org, project, "git_read").await?,
        write: allowed(state, user, org, project, "git_write").await?,
        merge: allowed(state, user, org, project, "git_merge").await?,
        github: allowed(state, user, org, org, "manage_org").await?,
    };
    if !permissions.read && !permissions.github {
        return Err(AppError::Forbidden);
    }
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    Ok(permissions)
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let permissions = authorize(&state, &user, org, project).await?;
    let (our, github) = tokio::join!(
        async {
            if permissions.read {
                our_git::list(&state, org, project).await
            } else {
                Ok((vec![], vec![]))
            }
        },
        async {
            if permissions.github {
                github::list(&state, org, project).await
            } else {
                Ok((vec![], vec![]))
            }
        }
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
    changes.extend(
        accepted::list(&state, org, project)
            .await?
            .into_iter()
            .filter(|change| permissions.allows(&change.provider)),
    );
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
    let current = authorize(&state, &user, org, project).await?;
    if (permissions.read && !current.read) || (permissions.github && !current.github) {
        return Err(AppError::Forbidden);
    }
    let changes: Vec<_> = changes
        .into_iter()
        .map(|change| current.apply(change))
        .collect();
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
    let id = ChangeId::parse(&id)?;
    require_change(&state, &user, org, project, &id).await?;
    let value = load(&state, org, project, id, true).await?;
    let permissions = authorize(&state, &user, org, project).await?;
    if !permissions.allows(&value.provider) {
        return Err(AppError::Forbidden);
    }
    Ok(Json(permissions.apply(value)))
}

async fn require_change(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
    id: &ChangeId,
) -> AppResult<Permissions> {
    let permissions = authorize(state, user, org, project).await?;
    let provider = match id {
        ChangeId::Github(..) => "github".to_owned(),
        ChangeId::Thread(_) | ChangeId::Submission(_) => "our_git".to_owned(),
        ChangeId::Revision(id) => sqlx::query_scalar::<_, String>(
            "SELECT s.provider FROM source_merged_revisions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3",
        ).bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?,
    };
    if !permissions.allows(&provider) {
        return Err(AppError::Forbidden);
    }
    Ok(permissions)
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
    let id = ChangeId::parse(&id)?;
    require_change(&state, &user, org, project, &id).await?;
    match id {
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
            let change =
                our_git::submission(&state, org, project, input.operation_id, true).await?;
            let current = require_change(
                &state,
                &user,
                org,
                project,
                &ChangeId::Submission(input.operation_id),
            )
            .await?;
            Ok(Json(current.apply(change)))
        }
        id => {
            let change = load(&state, org, project, id, true).await?;
            if change.head_sha != input.head_sha {
                return Err(stale());
            }
            let current =
                require_change(&state, &user, org, project, &ChangeId::parse(&change.id)?).await?;
            Ok(Json(current.apply(change)))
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
    let id = ChangeId::parse(&id)?;
    require_change(&state, &user, org, project, &id).await?;
    match id {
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
            let change = our_git::submission(&state, org, project, id, true).await?;
            let current =
                require_change(&state, &user, org, project, &ChangeId::Submission(id)).await?;
            Ok(Json(current.apply(change)))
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

#[cfg(test)]
#[path = "permissions_tests.rs"]
mod permissions_tests;
