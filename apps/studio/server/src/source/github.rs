//! GitHub repository selection owned by Source, independently of Releases.
use super::config::valid_branch as valid_base_branch;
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
use sqlx::Row;
use uuid::Uuid;

/// Most repositories a GitHub project can link.
pub(crate) const MAX_PROJECT_REPOSITORIES: usize = 10;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Selection {
    repositories: Vec<Selected>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Selected {
    pub(crate) installation_id: i64,
    pub(crate) repository_id: i64,
    pub(crate) base_branch: Option<String>,
}

/// `PUT .../projects/{project}/repositories`: [`replace`] as the signed-in member. A choice
/// made here, outside the chat, tells the member's agent through `setup.updated`.
pub(super) async fn select(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Selection>,
) -> AppResult<Json<Value>> {
    let saved = replace(&state, user.user_id, org, project, input.repositories).await?;
    let detail = saved["repositories"]
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let member = user.user_id;
    tokio::spawn(async move {
        crate::system_mcp::setup::notify(&state, member, "repositories", true, &detail).await;
    });
    Ok(Json(saved))
}

/// Replace a project's repositories, as `actor` with `manage_org`. Every one must come
/// from a single installation this organization connected, and be granted to it right now.
pub(crate) async fn replace(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repositories: Vec<Selected>,
) -> AppResult<Value> {
    let input = Selection { repositories };
    state.authz.check(actor, org, org, "manage_org").await?;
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
        let branch = selected.base_branch.as_deref();
        if let Some(branch) = branch {
            if !valid_base_branch(branch) {
                return Err(AppError::Invalid(
                    "Use a valid source base branch with letters, numbers, '.', '_', '-', or '/'."
                        .into(),
                ));
            }
            if branch != repository.default_branch
                && !app
                    .branch_exists(selected.installation_id as u64, repository, branch)
                    .await?
            {
                return Err(AppError::Invalid(
                    "That source base branch does not exist in the selected repository.".into(),
                ));
            }
        }
        if !chosen
            .iter()
            .any(|(r, _): &(&Repository, Option<&str>)| r.id == repository.id)
        {
            chosen.push((repository, branch));
        }
    }
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let exists: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects WHERE org_id=$1 AND id=$2 AND archived_at IS NULL FOR UPDATE",
    )
    .bind(org)
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?;
    if exists.is_none() {
        return Err(AppError::NotFound);
    }
    sqlx::query("UPDATE our_git_repositories SET selected=false WHERE project_id=$1 AND selected")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM project_repositories WHERE org_id=$1 AND project_id=$2")
        .bind(org)
        .bind(project)
        .execute(&mut *tx)
        .await?;
    for (repository, branch) in &chosen {
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by,base_branch) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(project)
            .bind(org)
            .bind(installation)
            .bind(repository.id as i64)
            .bind(&repository.full_name)
            .bind(&repository.default_branch)
            .bind(actor)
            .bind(branch)
            .execute(&mut *tx)
            .await?;
    }
    let names: Vec<&str> = chosen.iter().map(|(r, _)| r.full_name.as_str()).collect();
    Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        project,
        "project.repositories",
        json!({"repositories": names, "baseBranches":chosen.iter().map(|(repository,branch)|json!({"repository":repository.full_name,"branch":branch.unwrap_or(&repository.default_branch)})).collect::<Vec<_>>()}),
    )
    .await?;
    tx.commit().await?;
    if let Err(error) = tokens::rotate_project(state, org, project).await {
        tracing::warn!(%project, %error, "the project's GitHub token will be written on the next rotation");
    }
    Ok(json!({"projectId": project, "repositories": names}))
}

/// The GitHub providers a thread's environment attaches: its project's
/// installation token while the project has repositories, and the starter's
/// own GitHub token once they linked their account.
pub(crate) async fn github_providers_in(
    pool: &sqlx::PgPool,
    thread: Uuid,
    actor: Uuid,
) -> AppResult<Vec<String>> {
    let row = sqlx::query("SELECT r.project_id,EXISTS(SELECT 1 FROM project_repositories p WHERE p.project_id=r.project_id) AS repositories,EXISTS(SELECT 1 FROM member_github_accounts g WHERE g.user_id=$2) AS linked FROM resources r WHERE r.id=$1")
        .bind(thread)
        .bind(actor)
        .fetch_optional(pool)
        .await?;
    let Some(row) = row else {
        return Ok(Vec::new());
    };
    let mut providers = Vec::new();
    if row.get::<bool, _>("repositories") {
        providers.push(crate::github::tokens::repo_provider(row.get("project_id")));
        if row.get::<bool, _>("linked") {
            providers.push(crate::github::tokens::user_provider(actor));
        }
    }
    Ok(providers)
}

#[cfg(test)]
mod branch_tests {
    use super::*;
    use crate::source::project_source::project_sources_in;
    #[test]
    fn source_base_branches_are_supported_by_thread_boot() {
        for valid in ["main", "release/2026.11", "feature_a/part-b"] {
            assert!(valid_base_branch(valid));
        }
        for invalid in [
            "",
            "-main",
            "refs//main",
            "a..b",
            "a.lock",
            ".hidden",
            "a/",
            "x;env",
            "main\n",
        ] {
            assert!(!valid_base_branch(invalid));
        }
        let selection: Selected =
            serde_json::from_value(json!({"installationId":1,"repositoryId":2})).unwrap();
        assert!(selection.base_branch.is_none());
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; run alone"]
    async fn postgres_project_source_uses_the_current_selected_branch() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("source_branches", 4).await?;
        let result = async {
            let org = Uuid::new_v4();
            let project = Uuid::new_v4();
            let mut tx = scratch.pool().begin().await?;
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Source fixture','source-fixture')").bind(org).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'First','first')").bind(project).bind(org).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,1,2,'fixture/repo','main')").bind(project).bind(org).execute(&mut *tx).await?;
            let sources = project_sources_in(&mut tx, project, org).await?;
            assert_eq!(sources[0].binding.base_branch, "main");
            assert_eq!(sources[0].binding.provider, crate::source::Provider::Github);
            assert_eq!(sources[0].binding.repository_id, "2");
            sqlx::query("UPDATE project_repositories SET base_branch='release/2026' WHERE project_id=$1").bind(project).execute(&mut *tx).await?;
            assert_eq!(project_sources_in(&mut tx, project, org).await?[0].binding.base_branch, "release/2026");
            sqlx::query("DELETE FROM project_repositories WHERE project_id=$1").bind(project).execute(&mut *tx).await?;
            assert!(project_sources_in(&mut tx, project, org).await?.is_empty());
            tx.rollback().await?;
            Ok::<(), anyhow::Error>(())
        }.await;
        scratch.drop().await?;
        result
    }
}
