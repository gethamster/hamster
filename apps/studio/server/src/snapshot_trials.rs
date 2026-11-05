//! Trial builds of a repository's sandbox recipe: build and verify one commit (or
//! an uploaded recipe) without changing the snapshot threads use.
//!
//! This module is the seam between the recipe entry points and the snapshot
//! builder. Delivery reaches it through the thread operation `team.snapshot_trial`
//! ([`thread_operation`]); members reach the builder's own trial routes
//! (`POST/GET …/projects/{project}/snapshots/trials`). [`start`] and [`get`] are
//! the builder's trial functions; until the builder records trials, they answer
//! that trial builds are not available.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

/// A trial to start. Exactly one of a commit (Delivery) or uploaded recipe bytes
/// (a member) usually applies; with neither, the builder uses the default head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrialRequest {
    pub project: Uuid,
    pub runtime: String,
    pub repository_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipe: Option<String>,
    pub requested_by: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<Uuid>,
}

const UNAVAILABLE: &str = "Trial builds are not available in this installation yet.";

/// Start a trial; returns `{"trial": {...}}`.
pub(crate) async fn start(_state: &AppState, _request: TrialRequest) -> AppResult<Value> {
    Err(AppError::Unavailable(UNAVAILABLE.into()))
}

/// Read a trial of `project`; returns `{"trial": {...}}`.
pub(crate) async fn get(_state: &AppState, _project: Uuid, _trial: Uuid) -> AppResult<Value> {
    Err(AppError::Unavailable(UNAVAILABLE.into()))
}

/// The linked repository of `repositories` (a thread's source binding) whose
/// clone directory under /sandbox/repos is `name`: the last part of its full name.
pub(crate) fn repository_named<'a>(repositories: &'a Value, name: &str) -> Option<&'a Value> {
    repositories.as_array()?.iter().find(|repository| {
        repository["fullName"]
            .as_str()
            .and_then(|full| full.rsplit('/').next())
            == Some(name)
    })
}

fn commit(value: &Value) -> AppResult<String> {
    value
        .as_str()
        .filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| AppError::Invalid("commit must be a 40-character commit ID.".into()))
}

/// The request a Delivery `team.snapshot_trial` start describes, for the thread's
/// project and its retained repositories.
pub(crate) fn thread_request(
    project: Uuid,
    thread: Uuid,
    actor: Uuid,
    repositories: &Value,
    args: &Value,
) -> AppResult<TrialRequest> {
    let name = args["repository"].as_str().unwrap_or_default();
    let repository = repository_named(repositories, name).ok_or_else(|| {
        AppError::Invalid(format!(
            "`{name}` is not a repository of this thread; use its directory name under /sandbox/repos."
        ))
    })?;
    let runtime = match args["runtime"].as_str().unwrap_or("standard") {
        runtime @ ("standard" | "docker") => runtime.to_owned(),
        _ => {
            return Err(AppError::Invalid(
                "runtime must be standard or docker.".into(),
            ));
        }
    };
    Ok(TrialRequest {
        project,
        runtime,
        repository_id: repository["repositoryId"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        commit: Some(commit(&args["commit"])?),
        recipe: None,
        requested_by: actor,
        thread: Some(thread),
    })
}

/// `team.snapshot_trial` for the delivery minion of `thread`.
pub(crate) async fn thread_operation(
    state: &AppState,
    thread: Uuid,
    actor: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&state.pool)
        .await?;
    match args["operation"].as_str() {
        Some("start") => {
            let mut tx = state.pool.begin().await?;
            let (repositories, _) =
                crate::source::thread_repositories(&mut tx, thread, actor).await?;
            tx.commit().await?;
            let request = thread_request(project, thread, actor, &repositories, args)?;
            start(state, request).await
        }
        Some("inspect") => {
            let id = args["trialId"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or_else(|| AppError::Invalid("trialId must be a trial ID.".into()))?;
            get(state, project, id).await
        }
        _ => Err(AppError::Invalid(
            "operation must be start or inspect.".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_thread_trial_names_one_of_its_repositories_and_a_commit() {
        let (project, thread, actor) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let repositories = json!([
            {"provider":"github","repositoryId":"42","fullName":"acme/web","defaultBranch":"main"},
            {"provider":"github","repositoryId":"43","fullName":"acme/api","defaultBranch":"main"},
        ]);
        let commit = "A".repeat(40);
        let request = thread_request(
            project,
            thread,
            actor,
            &repositories,
            &json!({"repository":"api","commit":commit}),
        )
        .unwrap();
        assert_eq!(request.repository_id, "43");
        assert_eq!(request.commit.as_deref(), Some("a".repeat(40).as_str()));
        assert_eq!(request.runtime, "standard");
        for bad in [
            json!({"repository":"other","commit":"a".repeat(40)}),
            json!({"repository":"api","commit":"abc"}),
            json!({"repository":"api"}),
            json!({"repository":"api","commit":"a".repeat(40),"runtime":"kata"}),
        ] {
            assert!(
                thread_request(project, thread, actor, &repositories, &bad).is_err(),
                "{bad}"
            );
        }
    }
}
