//! Project recipe threads: a member who may approve the project asks Delivery to
//! write, convert or commit one repository's sandbox recipe, as project work.
//!
//! The project's snapshot is shared by every thread in the project, so the work
//! that changes its recipe is too. This route drafts the fixed scope and delegates
//! it through the same path Chief's `team.delegate` uses (the member's own
//! connected-agent grant; the scope is accepted only with their approve
//! authority; the thread is bound to it at one revision). The only difference is
//! visibility: the thread is created under the project, so every project member
//! can read it, and the Settings page shows who started it from the delegation
//! record rather than from anyone's browser.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    project_recipes::{linked_repositories, validate_upload},
    project_snapshots::require_project,
    team_work::{Visibility, delegate_in},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

/// Delegation operation IDs of recipe threads: `snapshot-recipe:<repository>:<operation>`.
const OPERATION_PREFIX: &str = "snapshot-recipe:";
/// The longest Dockerfile attached to a request; the scope holds it, and a scope
/// request is at most 12,000 characters.
pub(crate) const MAX_ATTACHED_BYTES: usize = 10 * 1024;
const RECIPE_PATH: &str = ".system/sandbox.Dockerfile";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    /// Write a recipe from the repository's own manifests.
    Create,
    /// Rewrite an attached Dockerfile that the check refused.
    Convert,
    /// Commit an attached recipe that passed a trial build.
    Add,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartRequest {
    operation_id: String,
    kind: Kind,
    repository_id: String,
    #[serde(default)]
    recipe: Option<String>,
    #[serde(default)]
    trial_id: Option<Uuid>,
}

fn fence(text: &str) -> String {
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or(0)
        .max(2);
    let ticks = "`".repeat(longest + 1);
    let body = text.strip_suffix('\n').unwrap_or(text);
    format!("{ticks}dockerfile\n{body}\n{ticks}")
}

/// The scope title and request Delivery receives.
pub(crate) fn request(
    kind: Kind,
    repository: &str,
    recipe: Option<&str>,
    trial: Option<Uuid>,
) -> AppResult<(String, String)> {
    let title = format!("Add a sandbox recipe for {repository}");
    let mut message = format!(
        "Add {RECIPE_PATH} to the repository {repository}, for this project's shared sandbox \
         snapshot. Follow `system-agent recipe guide`, validate with `system-agent recipe \
         check`, prove it with a passing trial build (snapshot_trial) of the pushed \
         commit, and open a pull request."
    );
    let attached = |recipe: Option<&str>| -> AppResult<String> {
        let recipe = recipe.ok_or_else(|| AppError::Invalid("Attach the Dockerfile.".into()))?;
        validate_upload(recipe)?;
        if recipe.len() > MAX_ATTACHED_BYTES {
            return Err(AppError::Invalid(
                "The Dockerfile is too long to attach (10 KiB at most). Ask for a recipe written from the repository instead.".into(),
            ));
        }
        Ok(fence(recipe))
    };
    match kind {
        Kind::Create => {
            if recipe.is_some() || trial.is_some() {
                return Err(AppError::Invalid(
                    "A new recipe takes no attachment.".into(),
                ));
            }
            message.push_str(
                "\n\nWrite the recipe from the repository's own manifests, lockfiles and version pins.",
            );
        }
        Kind::Convert => {
            message.push_str(&format!(
                "\n\nStart from this Dockerfile. It is not a sandbox recipe yet (Studio's recipe \
                 check refused it, or its trial build failed): keep its toolchain and dependency \
                 steps and rewrite them to the recipe contract.\n\n{}",
                attached(recipe)?
            ));
        }
        Kind::Add => {
            let trial =
                trial.ok_or_else(|| AppError::Invalid("Name the passing trial build.".into()))?;
            message.push_str(&format!(
                "\n\nCommit this recipe unchanged; it passed Studio's recipe check and trial \
                 build {trial}.\n\n{}",
                attached(recipe)?
            ));
        }
    }
    Ok((title, message))
}

/// The member's connected-agent grant in the project, which delegated work runs
/// under (as with Chief). Refused plainly when there is none.
async fn require_grant(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> AppResult<()> {
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND org_id=$2 AND project_id=$3 AND revoked_at IS NULL AND expires_at>now()")
        .bind(actor).bind(org).bind(project).fetch_one(&state.pool).await?;
    if grants == 0 {
        return Err(AppError::Conflict(
            "Delegated work runs under your connected agent. Connect one for this project in Settings, Agents, then try again.".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn start_route(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<StartRequest>,
) -> AppResult<Json<Value>> {
    // The recipe changes the project's shared snapshot: project approve.
    state
        .authz
        .check(user.user_id, org, project, "approve")
        .await?;
    require_project(&state.pool, org, project).await?;
    if input.operation_id.len() > 64 {
        return Err(AppError::Invalid(
            "A bounded operation ID is required.".into(),
        ));
    }
    let repositories = linked_repositories(&state.pool, project).await?;
    let repository = repositories
        .iter()
        .find(|r| r["repositoryId"] == input.repository_id.as_str())
        .ok_or_else(|| AppError::Invalid("Choose one of this project's repositories.".into()))?;
    let full_name = repository["fullName"].as_str().unwrap_or_default();
    let (title, message) = request(
        input.kind,
        full_name,
        input.recipe.as_deref(),
        input.trial_id,
    )?;
    if let (Kind::Add, Some(trial), Some(recipe)) =
        (input.kind, input.trial_id, input.recipe.as_deref())
    {
        crate::snapshot_trials::require_passed_upload(
            &state,
            project,
            trial,
            &input.repository_id,
            recipe,
        )
        .await?;
    }
    let operation = format!(
        "{OPERATION_PREFIX}{}:{}",
        input.repository_id, input.operation_id
    );
    crate::integrations::operations::validate_operation(&operation)?;
    require_grant(&state, user.user_id, org, project).await?;
    // The delegation's own record: an isolated conversation per member and
    // project, never shown as a chat.
    let conversation = crate::integrations::conversations::ensure_isolated(
        &state,
        user.user_id,
        org,
        None,
        Some(project),
        &format!("snapshot-recipe:{project}"),
    )
    .await?;
    let mut context = crate::intelligence::browser_context(&state, user.user_id, org, None).await?;
    context.conversation_id = Some(conversation);
    context.project_id = Some(project);
    let receipt = delegate_in(
        &state,
        &context,
        &json!({"operationId": operation, "title": title, "message": message}),
        Visibility::Project,
    )
    .await?;
    Ok(Json(json!({
        "threadId": receipt["threadId"],
        "state": receipt["state"],
        "replayed": receipt["replayed"],
    })))
}

/// The latest recipe thread per repository (by repository ID) that `reader` may
/// read: `{id, startedBy: {id, name}, startedAt, state}`.
pub(crate) async fn latest(
    state: &AppState,
    reader: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<HashMap<String, Value>> {
    let rows: Vec<(
        Uuid,
        String,
        Uuid,
        String,
        chrono::DateTime<chrono::Utc>,
        String,
    )> = sqlx::query_as(
        "SELECT d.thread_id, d.operation_id, w.actor_id, u.name, d.created_at, w.state
             FROM team_delegations d
             JOIN team_work w ON w.thread_id=d.thread_id
             JOIN users u ON u.id=w.actor_id
             WHERE w.project_id=$1 AND w.org_id=$2 AND d.operation_id LIKE 'snapshot-recipe:%'
             ORDER BY d.created_at DESC LIMIT 50",
    )
    .bind(project)
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    let mut latest = HashMap::new();
    for (thread, operation, actor, name, started, lifecycle) in rows {
        let Some(repository) = operation
            .strip_prefix(OPERATION_PREFIX)
            .and_then(|rest| rest.split_once(':'))
            .map(|(repository, _)| repository.to_owned())
        else {
            continue;
        };
        if latest.contains_key(&repository) {
            continue;
        }
        match state.authz.check(reader, org, thread, "read").await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(error) => return Err(error),
        }
        latest.insert(
            repository,
            json!({"id": thread, "startedBy": {"id": actor, "name": name}, "startedAt": started, "state": lifecycle}),
        );
    }
    Ok(latest)
}

#[cfg(test)]
#[path = "project_recipe_threads_tests.rs"]
mod db_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_name_the_repository_and_attach_only_what_the_kind_needs() {
        let (title, create) = request(Kind::Create, "acme/api", None, None).unwrap();
        assert_eq!(title, "Add a sandbox recipe for acme/api");
        assert!(create.contains("snapshot_trial") && create.contains("acme/api"));
        assert!(request(Kind::Create, "acme/api", Some("FROM x"), None).is_err());
        let convert = request(
            Kind::Convert,
            "acme/api",
            Some("FROM x\nRUN echo ```\n"),
            None,
        )
        .unwrap()
        .1;
        assert!(convert.ends_with("````dockerfile\nFROM x\nRUN echo ```\n````"));
        assert!(request(Kind::Convert, "acme/api", None, None).is_err());
        let trial = Uuid::new_v4();
        let add = request(Kind::Add, "acme/api", Some("ARG BASE\n"), Some(trial))
            .unwrap()
            .1;
        assert!(add.contains(&format!("trial build {trial}")));
        assert!(request(Kind::Add, "acme/api", Some("ARG BASE\n"), None).is_err());
        let long = "#".repeat(MAX_ATTACHED_BYTES + 1);
        assert!(request(Kind::Convert, "acme/api", Some(&long), None).is_err());
        let (_, largest) = request(
            Kind::Convert,
            "acme/api",
            Some(&"#".repeat(MAX_ATTACHED_BYTES)),
            None,
        )
        .unwrap();
        assert!(largest.chars().count() <= 12000, "fits a scope request");
    }
}
