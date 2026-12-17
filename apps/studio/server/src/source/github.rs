//! GitHub repository selection owned by Source, independently of Releases.
use super::config::valid_branch as valid_base_branch;
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
    github::{
        GitHubApp,
        app::{GitHubAccount, Repository, RepositoryBranches},
        authority::{BinderRow, Binding, Grant, SelectedRepository, binder_columns, binder_join},
        cache::{BranchCacheKey, RepoCacheKey},
        repositories::{list_live, valid_repository_name},
        tokens,
    },
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use system_github_authority::Outcome;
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
    let saved = save(&state, user.user_id, org, project, input.repositories).await?;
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

/// `GET .../projects/{project}/repositories/{installation}/{repository}/branches`:
/// lazy-loaded branch list for one repository the caller reaches (or that is already
/// bound to the project), cached briefly in memory per `(app_scope, installation, repository)`.
pub(super) async fn branches(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, installation, repository)): Path<(Uuid, Uuid, i64, i64)>,
) -> AppResult<Json<RepositoryBranches>> {
    state
        .authz
        .check(user.user_id, org, project, "git_merge")
        .await?;
    let app = GitHubApp::configured().await?;
    let listed = list_branches_with(
        &state,
        &app,
        user.user_id,
        org,
        project,
        installation,
        repository,
    )
    .await?;
    Ok(Json(listed))
}

/// [`branches`] once `actor` passed the outer `git_merge` check, against `app`.
pub(crate) async fn list_branches_with(
    state: &AppState,
    app: &GitHubApp,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    installation: i64,
    repository: i64,
) -> AppResult<RepositoryBranches> {
    if installation <= 0 || repository <= 0 {
        return Err(AppError::NotFound);
    }
    let connected: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1 AND installation_id=$2)",
    )
    .bind(org)
    .bind(installation)
    .fetch_one(&state.pool)
    .await?;
    if !connected {
        return Err(AppError::NotFound);
    }
    let (app_api, app_slug) = app.cache_scope();
    let repo_cache_key = RepoCacheKey {
        app_api: app_api.clone(),
        app_slug: app_slug.clone(),
        org,
        installation: installation as u64,
        member: actor,
    };
    let authority = app.authority.clone();
    let pool = state.pool.clone();
    let reach_result = crate::github::cache::repositories(repo_cache_key, false, move || {
        let authority = authority.clone();
        let pool = pool.clone();
        async move { list_live(&authority, &pool, installation, actor).await }
    })
    .await;

    let (target_repo, grant) = match reach_result {
        Ok(repos) => {
            if let Some(repo) = repos.iter().find(|r| r.id as i64 == repository).cloned() {
                let account = linked_account(state, actor)
                    .await?
                    .ok_or_else(|| AppError::SourceGitHubReach(NOT_AUTHORIZED.into()))?;
                let grant = actor_grant(
                    actor,
                    &account,
                    installation,
                    std::iter::once(repository as u64),
                );
                (repo, grant)
            } else if let Some(bound) =
                load_bound_repository(&state.pool, org, project, installation, repository).await?
            {
                bound
            } else {
                return Err(AppError::SourceGitHubReach(NOT_REACHED.into()));
            }
        }
        Err(AppError::MustLinkGitHub) => {
            if let Some(bound) =
                load_bound_repository(&state.pool, org, project, installation, repository).await?
            {
                bound
            } else {
                return Err(AppError::SourceGitHubReach(NOT_AUTHORIZED.into()));
            }
        }
        Err(error) => return Err(error),
    };

    let branch_key = BranchCacheKey {
        app_api,
        app_slug,
        installation: installation as u64,
        repository: repository as u64,
    };
    let app_for_branches = app.clone();
    let cached = crate::github::cache::branches(branch_key, false, move || {
        let app = app_for_branches.clone();
        let repo = target_repo.clone();
        let grant = grant.clone();
        async move { app.list_branches(&grant, &repo).await }
    })
    .await?;
    Ok((*cached).clone())
}

/// A repository already selected on `(org, project)` under `installation` with a living binder.
async fn load_bound_repository(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    installation: i64,
    repository: i64,
) -> AppResult<Option<(Repository, Grant)>> {
    let row: Option<Current> = sqlx::query_as(concat!(
        "SELECT ",
        binder_columns!(),
        ",p.default_branch,COALESCE(p.base_branch,p.default_branch) AS branch FROM project_repositories p ",
        binder_join!(),
        " WHERE p.org_id=$1 AND p.project_id=$2 AND p.installation_id=$3 AND p.repository_id=$4"
    ))
    .bind(org)
    .bind(project)
    .bind(installation)
    .bind(repository)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let Ok(grant) = row.binder.grant() else {
        return Ok(None);
    };
    Ok(Some((existing(&row), grant)))
}

/// Set a project's repositories, as `actor` with `git_merge` on the project. Existing binders
/// stay unchanged; a new repository or one whose binder was deleted binds to the
/// actor, who must reach it and be able to push to it now. A repository left out
/// is removed. Every choice comes from one installation this organization connected.
pub(crate) async fn save(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repositories: Vec<Selected>,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "git_merge").await?;
    let app = GitHubApp::configured().await?;
    save_with(state, &app, actor, org, project, repositories).await
}

const NOT_AUTHORIZED: &str = "Your GitHub authorization is unavailable.";

/// A repository the project has now, with its binder.
#[derive(sqlx::FromRow)]
struct Current {
    #[sqlx(flatten)]
    binder: BinderRow,
    default_branch: String,
    branch: String,
}

/// A new or explicitly reclaimed repository, checked against the actor's authority.
struct Bind {
    repository: Repository,
    branch: Option<String>,
    takeover: bool,
    /// The row is under another installation: the App was installed again on the
    /// account, so GitHub gave it a new installation id for the same repository.
    moved: bool,
}

/// [`save`] once `actor` passed the outer `git_merge` check, against `app`.
pub(crate) async fn save_with(
    state: &AppState,
    app: &GitHubApp,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repositories: Vec<Selected>,
) -> AppResult<Value> {
    let input = Selection { repositories };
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
    let current: Vec<Current> = sqlx::query_as(concat!(
        "SELECT ",
        binder_columns!(),
        ",p.default_branch,COALESCE(p.base_branch,p.default_branch) AS branch FROM project_repositories p ",
        binder_join!(),
        " WHERE p.org_id=$1 AND p.project_id=$2"
    ))
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    // Rows with a living binder keep it; deleted binders require fresh actor checks.
    let mut kept: Vec<(&Current, Option<String>)> = Vec::new();
    let mut bound: Vec<Bind> = Vec::new();
    let mut reach: Option<Vec<Repository>> = None;
    let mut ids: Vec<i64> = Vec::new();
    for selected in &input.repositories {
        if ids.contains(&selected.repository_id) {
            continue;
        }
        ids.push(selected.repository_id);
        let branch = selected.base_branch.clone();
        if branch
            .as_deref()
            .is_some_and(|branch| !valid_base_branch(branch))
        {
            return Err(AppError::Invalid(
                "Use a valid source base branch with letters, numbers, '.', '_', '-', or '/'."
                    .into(),
            ));
        }
        let row = current
            .iter()
            .find(|row| row.binder.repository_id == selected.repository_id);
        // A row under another installation is the same repository after the App was
        // installed again. It binds to the actor under the new installation, with the
        // same checks as a new choice.
        let moved = row.is_some_and(|row| row.binder.installation_id != selected.installation_id);
        match row {
            Some(row) if row.binder.added_by.is_some() && !moved => {
                let changed = branch.filter(|branch| *branch != row.branch);
                if let Some(branch) = &changed
                    && *branch != row.default_branch
                {
                    // Checked with the binder's own standing, which does not change.
                    let grant = row.binder.grant().map_err(|_| {
                        AppError::Invalid(format!(
                            "{} waits for the member who chose it. To change its base branch, remove it, save, and choose it again, which binds it to you.",
                            row.binder.full_name
                        ))
                    })?;
                    if !app.branch_exists(&grant, &existing(row), branch).await? {
                        return Err(AppError::Invalid(format!(
                            "Branch `{branch}` does not exist on `{}`.",
                            row.binder.full_name
                        )));
                    }
                }
                kept.push((row, changed));
            }
            row => {
                // Naming a deleted binder's row preserves its selected branch unless supplied.
                let branch = branch.or_else(|| row.map(|row| row.branch.clone()));
                if reach.is_none() {
                    let id = selected.installation_id;
                    let connected: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1 AND installation_id=$2)")
                        .bind(org).bind(id).fetch_one(&state.pool).await?;
                    if !connected {
                        return Err(AppError::NotFound);
                    }
                    // New choices and explicit claims come only from what the actor reaches:
                    // the listing the picker just read, cached as the overview caches it. The
                    // write check below still asks GitHub live before anything is bound.
                    let (app_api, app_slug) = app.cache_scope();
                    let key = RepoCacheKey {
                        app_api,
                        app_slug,
                        org,
                        installation: id as u64,
                        member: actor,
                    };
                    let authority = app.authority.clone();
                    let pool = state.pool.clone();
                    let listed = crate::github::cache::repositories(key, false, move || {
                        let authority = authority.clone();
                        let pool = pool.clone();
                        async move { list_live(&authority, &pool, id, actor).await }
                    })
                    .await
                    .map_err(|error| match error {
                        AppError::MustLinkGitHub => {
                            AppError::SourceGitHubReach(NOT_AUTHORIZED.into())
                        }
                        error => error,
                    })?;
                    reach = Some(listed.as_ref().clone());
                }
                let repository = reach
                    .iter()
                    .flatten()
                    .find(|r| r.id as i64 == selected.repository_id)
                    .cloned()
                    .ok_or_else(|| AppError::SourceGitHubReach(NOT_REACHED.into()))?;
                bound.push(Bind {
                    repository,
                    branch,
                    takeover: row.is_some(),
                    moved,
                });
            }
        }
    }
    if kept
        .iter()
        .any(|(row, _)| Some(row.binder.installation_id) != installation)
    {
        return Err(AppError::Invalid(
            "Choose repositories from one GitHub account per project.".into(),
        ));
    }
    if let (Some(installation), false) = (installation, bound.is_empty()) {
        // New choices and claims use the actor's own current push authority.
        let account = linked_account(state, actor)
            .await?
            .ok_or_else(|| AppError::SourceGitHubReach(NOT_AUTHORIZED.into()))?;
        let grant = actor_grant(
            actor,
            &account,
            installation,
            bound.iter().map(|b| b.repository.id),
        );
        let outcomes = app.authority.check(&grant).await?;
        for (bind, outcome) in bound.iter().zip(&outcomes) {
            let name = &bind.repository.full_name;
            match outcome {
                Outcome::Write => {}
                Outcome::Denied => {
                    return Err(AppError::Invalid(format!(
                        "You need write access to {name} on GitHub to add it."
                    )));
                }
                Outcome::NotCovered => {
                    return Err(AppError::Invalid(format!(
                        "{name} is no longer in the GitHub App's installation."
                    )));
                }
                Outcome::NotLinked => {
                    return Err(AppError::SourceGitHubReach(NOT_AUTHORIZED.into()));
                }
            }
            let one = Grant {
                installation: grant.installation,
                binders: grant
                    .binders
                    .iter()
                    .filter(|binding| binding.repository_id == bind.repository.id)
                    .cloned()
                    .collect(),
            };
            ensure_selected_branch(app, &one, &bind.repository, bind.branch.as_deref()).await?;
        }
    }
    // What GitHub listed for this choice, when a new choice needed the listing: a repository
    // that stays takes its current name too.
    let listed_now = |row: &Current| {
        reach.iter().flatten().find(|live| {
            live.id as i64 == row.binder.repository_id && valid_repository_name(&live.full_name)
        })
    };
    let name_now = |row: &Current| {
        listed_now(row).map_or_else(
            || row.binder.full_name.clone(),
            |live| live.full_name.clone(),
        )
    };
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "git_merge")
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
    let deselected_our_git: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE our_git_repositories SET selected=false WHERE project_id=$1 AND selected RETURNING id",
    )
    .bind(project)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM project_repositories WHERE org_id=$1 AND project_id=$2 AND NOT (repository_id = ANY($3))")
        .bind(org)
        .bind(project)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    for (row, branch) in &kept {
        let live = listed_now(row);
        if branch.is_some() || live.is_some() {
            sqlx::query("UPDATE project_repositories SET base_branch=COALESCE($4,base_branch),full_name=COALESCE($5,full_name),default_branch=COALESCE($6,default_branch) WHERE org_id=$1 AND project_id=$2 AND repository_id=$3")
                .bind(org)
                .bind(project)
                .bind(row.binder.repository_id)
                .bind(branch)
                .bind(live.map(|live| &live.full_name))
                .bind(
                    live.map(|live| &live.default_branch)
                        .filter(|branch| !branch.is_empty() && branch.len() <= 255),
                )
                .execute(&mut *tx)
                .await?;
        }
    }
    for bind in &bound {
        if bind.takeover {
            // Recheck ownership in the write itself: a concurrent claim must not be stolen.
            // A moved row keeps no binder standing: its installation no longer serves it.
            let claimed = sqlx::query("UPDATE project_repositories SET installation_id=$8,added_by=$4,full_name=$5,default_branch=$6,base_branch=$7 WHERE org_id=$1 AND project_id=$2 AND repository_id=$3 AND ((installation_id=$8 AND added_by IS NULL) OR ($9 AND installation_id<>$8))")
                .bind(org)
                .bind(project)
                .bind(bind.repository.id as i64)
                .bind(actor)
                .bind(&bind.repository.full_name)
                .bind(&bind.repository.default_branch)
                .bind(&bind.branch)
                .bind(installation)
                .bind(bind.moved)
                .execute(&mut *tx)
                .await?;
            if claimed.rows_affected() != 1 {
                return Err(AppError::Conflict(
                    "That repository's binder changed while saving. Read source/repositories and try again.".into(),
                ));
            }
            continue;
        }
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by,base_branch) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(project)
            .bind(org)
            .bind(installation)
            .bind(bind.repository.id as i64)
            .bind(&bind.repository.full_name)
            .bind(&bind.repository.default_branch)
            .bind(actor)
            .bind(&bind.branch)
            .execute(&mut *tx)
            .await?;
    }
    let names: Vec<String> = kept
        .iter()
        .map(|(row, _)| name_now(row))
        .chain(bound.iter().map(|bind| bind.repository.full_name.clone()))
        .collect();
    let base_branches: Vec<Value> = kept
        .iter()
        .map(|(row, changed)| {
            json!({"repository": name_now(row), "branch": changed.as_deref().unwrap_or(&row.branch)})
        })
        .chain(bound.iter().map(|bind| {
            json!({"repository": bind.repository.full_name, "branch": bind.branch.as_deref().unwrap_or(&bind.repository.default_branch)})
        }))
        .collect();
    Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        project,
        "project.repositories",
        json!({"repositories": names, "baseBranches": base_branches}),
    )
    .await?;
    tx.commit().await?;
    super::changes::cache::invalidate_project(project);
    // What the member reaches is unchanged by choosing among it: the cached listings stay,
    // so the picker reads again at once after a save.
    for id in deselected_our_git {
        super::export_cache::remove(id).await;
    }
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.source_connected",
        provider = "github",
        stage = "repo_bind",
        user_id = %actor,
        org_id = %org,
        project_id = %project,
        repo_count = names.len(),
        outcome = "ok",
        "GitHub project repositories saved"
    );
    // Minting and storing the project's token takes GitHub round trips the person need not
    // wait for; a failure is retried by the next rotation either way.
    let rotating = state.clone();
    tokio::spawn(async move {
        if let Err(error) = tokens::rotate_project(&rotating, org, project).await {
            tracing::warn!(%project, %error, "the project's GitHub token will be written on the next rotation");
        }
    });
    Ok(json!({"projectId": project, "repositories": names}))
}

/// The actor's linked GitHub account; none while they have not linked one.
async fn linked_account(state: &AppState, actor: Uuid) -> AppResult<Option<GitHubAccount>> {
    let linked = crate::github::linked_account(&state.pool, actor).await?;
    Ok(linked.map(|(id, login)| GitHubAccount {
        github_user_id: id as u64,
        login,
    }))
}

/// A grant that stands each repository of `installation` on `actor`'s own linked
/// GitHub `account`, so checking it asks GitHub whether the actor can push to each.
/// Checking records nothing.
fn actor_grant(
    actor: Uuid,
    account: &GitHubAccount,
    installation: i64,
    repositories: impl Iterator<Item = u64>,
) -> Grant {
    Grant {
        installation: installation as u64,
        binders: repositories
            .map(|repository_id| Binding {
                repository_id,
                member: actor,
                account: account.clone(),
            })
            .collect(),
    }
}

/// GitHub's own answer, by repository id, to whether `actor` can push to each of
/// `repositories`, the project's GitHub repositories a list returns. An actor with no
/// linked account gets `notLinked` with no GitHub call and without learning the App.
pub(crate) async fn pushes<F, Learned>(
    state: &AppState,
    app: F,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    repositories: &[u64],
) -> AppResult<HashMap<String, Outcome>>
where
    F: FnOnce() -> Learned,
    Learned: Future<Output = AppResult<Arc<GitHubApp>>>,
{
    let Some(account) = linked_account(state, actor).await? else {
        let unlinked = repositories
            .iter()
            .map(|id| (id.to_string(), Outcome::NotLinked));
        return Ok(unlinked.collect());
    };
    let mut installations: BTreeMap<i64, Vec<u64>> = BTreeMap::new();
    for selected in SelectedRepository::load(&state.pool, org, project, None).await? {
        let row = selected.binder;
        let id = row.repository_id as u64;
        if repositories.contains(&id) {
            installations
                .entry(row.installation_id)
                .or_default()
                .push(id);
        }
    }
    if installations.is_empty() {
        return Ok(HashMap::new());
    }
    let app = app().await?;
    let mut answers = HashMap::new();
    for (installation, ids) in installations {
        let grant = actor_grant(actor, &account, installation, ids.iter().copied());
        let outcomes = app.authority.check(&grant).await?;
        answers.extend(ids.iter().map(u64::to_string).zip(outcomes));
    }
    Ok(answers)
}

const NOT_REACHED: &str =
    "That repository isn't in your last recorded GitHub push-access snapshot.";

/// Confirm a selected repository's base branch, seeding an empty repository on its default branch.
///
/// GitHub's Contents API only seeds an empty repository on its default branch, so a custom
/// non-default branch on an empty repository is refused with an actionable message.
async fn ensure_selected_branch(
    app: &GitHubApp,
    grant: &Grant,
    repository: &Repository,
    branch: Option<&str>,
) -> AppResult<()> {
    match branch {
        Some(branch) if branch != repository.default_branch => {
            if app.branch_exists(grant, repository, branch).await? {
                return Ok(());
            }
            if !app
                .branch_exists(grant, repository, &repository.default_branch)
                .await?
            {
                return Err(AppError::Invalid(format!(
                    "{} is empty. Save it with its default branch ({}) first so its initial commit can be added.",
                    repository.full_name, repository.default_branch
                )));
            }
            Err(AppError::Invalid(format!(
                "Branch `{branch}` does not exist on `{}`.",
                repository.full_name
            )))
        }
        // A repository created empty on GitHub gets its first commit here.
        _ => {
            if app.ensure_first_commit(grant, repository).await? {
                crate::github::cache::invalidate_repository_branches(
                    grant.installation,
                    repository.id,
                );
            }
            Ok(())
        }
    }
}

/// A selected repository as GitHub named it when it was chosen.
fn existing(row: &Current) -> Repository {
    Repository {
        id: row.binder.repository_id as u64,
        full_name: row.binder.full_name.clone(),
        default_branch: row.default_branch.clone(),
        private: true,
    }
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
        providers.push(system_github_authority::repo_provider(
            row.get("project_id"),
        ));
        if row.get::<bool, _>("linked") {
            providers.push(system_github_authority::user_provider(actor));
        }
    }
    Ok(providers)
}

#[cfg(test)]
#[path = "github_guard_tests.rs"]
pub(super) mod guard_tests;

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
    async fn empty_repo_custom_base_branch_returns_actionable_error_and_default_seeds() {
        use axum::{
            Json, Router,
            extract::{Path, State},
            http::StatusCode,
            response::{IntoResponse, Response},
            routing::{delete, get, post, put},
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::sync::RwLock;

        #[derive(Default)]
        struct FakeRepo {
            branches: RwLock<Vec<String>>,
            readme_puts: AtomicUsize,
        }

        async fn access_token() -> Response {
            (
                StatusCode::CREATED,
                Json(json!({
                    "token": "fixture-token",
                    "expires_at": "2099-01-01T00:00:00Z",
                    "repositories": [{
                        "id": 42,
                        "full_name": "acme/empty-app",
                        "default_branch": "main",
                        "private": true
                    }]
                })),
            )
                .into_response()
        }

        async fn get_installation() -> Response {
            Json(json!({
                "id": 1,
                "app_id": 1,
                "account": { "login": "acme", "type": "Organization" },
                "permissions": { "contents": "write", "metadata": "read", "pull_requests": "write", "checks": "read" }
            }))
            .into_response()
        }

        async fn installation_repositories() -> Response {
            Json(json!({
                "total_count": 1,
                "repositories": [{
                    "id": 42,
                    "full_name": "acme/empty-app",
                    "default_branch": "main",
                    "private": true
                }]
            }))
            .into_response()
        }

        async fn revoke_token() -> Response {
            StatusCode::NO_CONTENT.into_response()
        }

        async fn user_by_id() -> Response {
            Json(json!({ "id": 7, "login": "writer" })).into_response()
        }

        async fn collaborator_permission() -> Response {
            Json(json!({ "permission": "write", "user": { "id": 7, "login": "writer" } }))
                .into_response()
        }

        async fn get_branch(
            State(repo): State<Arc<FakeRepo>>,
            Path((_owner, _name, branch)): Path<(String, String, String)>,
        ) -> Response {
            if repo.branches.read().await.iter().any(|b| b == &branch) {
                Json(json!({ "name": branch })).into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }

        async fn put_readme(State(repo): State<Arc<FakeRepo>>) -> Response {
            repo.readme_puts.fetch_add(1, Ordering::SeqCst);
            let mut branches = repo.branches.write().await;
            if !branches.iter().any(|b| b == "main") {
                branches.push("main".into());
            }
            (
                StatusCode::CREATED,
                Json(json!({ "content": { "name": "README.md" } })),
            )
                .into_response()
        }

        let fake = Arc::new(FakeRepo::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/app/installations/{id}", get(get_installation))
            .route("/app/installations/{id}/access_tokens", post(access_token))
            .route("/installation/token", delete(revoke_token))
            .route("/installation/repositories", get(installation_repositories))
            .route("/user/{id}", get(user_by_id))
            .route(
                "/repos/{owner}/{name}/collaborators/{login}/permission",
                get(collaborator_permission),
            )
            .route("/repos/{owner}/{name}/branches/{branch}", get(get_branch))
            .route("/repos/{owner}/{name}/contents/README.md", put(put_readme))
            .with_state(fake.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let app = GitHubApp::fixture(&api);
        let grant = Grant {
            installation: 1,
            binders: vec![Binding {
                repository_id: 42,
                member: Uuid::new_v4(),
                account: GitHubAccount {
                    github_user_id: 7,
                    login: "writer".into(),
                },
            }],
        };
        let repository = Repository {
            id: 42,
            full_name: "acme/empty-app".into(),
            default_branch: "main".into(),
            private: true,
        };

        // 1. Empty repository + custom non-default branch -> actionable error naming default branch, no README put.
        let err = ensure_selected_branch(&app, &grant, &repository, Some("develop"))
            .await
            .expect_err("empty repo with custom branch should be refused");
        assert!(
            matches!(&err, AppError::Invalid(msg) if msg.contains("acme/empty-app is empty") && msg.contains("default branch (main)")),
            "unexpected error: {err:?}"
        );
        assert_eq!(fake.readme_puts.load(Ordering::SeqCst), 0);

        // 2. Empty repository + default branch -> seeds initial commit via README.md.
        ensure_selected_branch(&app, &grant, &repository, Some("main"))
            .await
            .expect("default branch should seed empty repo");
        assert_eq!(fake.readme_puts.load(Ordering::SeqCst), 1);

        // 3. Non-empty repository (main now exists) + missing custom branch -> standard missing-branch error.
        let missing = ensure_selected_branch(&app, &grant, &repository, Some("develop"))
            .await
            .expect_err("missing branch on non-empty repo should fail");
        assert!(
            matches!(&missing, AppError::Invalid(msg) if msg == "Branch `develop` does not exist on `acme/empty-app`."),
            "unexpected error: {missing:?}"
        );

        // 4. Non-empty repository + existing custom branch -> succeeds without seeding.
        fake.branches.write().await.push("develop".into());
        ensure_selected_branch(&app, &grant, &repository, Some("develop"))
            .await
            .expect("existing custom branch should succeed");
        assert_eq!(fake.readme_puts.load(Ordering::SeqCst), 1);

        server.abort();
    }

    #[tokio::test]
    async fn list_branches_sorts_default_first_handles_empty_and_errors_cleanly() {
        use axum::{
            Json, Router,
            extract::State,
            http::StatusCode,
            response::{IntoResponse, Response},
            routing::{delete, get, post},
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::sync::RwLock;

        #[derive(Clone)]
        enum Mode {
            Branches(Vec<String>),
            NotFound,
            Conflict,
            ServerError,
        }

        struct FakeGitHub {
            mode: RwLock<Mode>,
            branch_calls: AtomicUsize,
        }

        async fn access_token() -> Response {
            (
                StatusCode::CREATED,
                Json(json!({
                    "token": "fixture-token",
                    "expires_at": "2099-01-01T00:00:00Z",
                    "repositories": [{
                        "id": 99,
                        "full_name": "acme/demo",
                        "default_branch": "main",
                        "private": true
                    }]
                })),
            )
                .into_response()
        }

        async fn get_installation() -> Response {
            Json(json!({
                "id": 1,
                "app_id": 1,
                "account": { "login": "acme", "type": "Organization" },
                "permissions": { "contents": "write", "metadata": "read" }
            }))
            .into_response()
        }

        async fn installation_repositories() -> Response {
            Json(json!({
                "total_count": 1,
                "repositories": [{
                    "id": 99,
                    "full_name": "acme/demo",
                    "default_branch": "main",
                    "private": true
                }]
            }))
            .into_response()
        }

        async fn revoke_token() -> Response {
            StatusCode::NO_CONTENT.into_response()
        }

        async fn user_by_id() -> Response {
            Json(json!({ "id": 7, "login": "writer" })).into_response()
        }

        async fn collaborator_permission() -> Response {
            Json(json!({ "permission": "write", "user": { "id": 7, "login": "writer" } }))
                .into_response()
        }

        async fn list_branches_handler(State(fake): State<Arc<FakeGitHub>>) -> Response {
            fake.branch_calls.fetch_add(1, Ordering::SeqCst);
            match fake.mode.read().await.clone() {
                Mode::Branches(names) => Json(
                    names
                        .into_iter()
                        .map(|name| json!({ "name": name }))
                        .collect::<Vec<_>>(),
                )
                .into_response(),
                Mode::NotFound => StatusCode::NOT_FOUND.into_response(),
                Mode::Conflict => StatusCode::CONFLICT.into_response(),
                Mode::ServerError => StatusCode::BAD_GATEWAY.into_response(),
            }
        }

        async fn get_branch_502() -> Response {
            StatusCode::BAD_GATEWAY.into_response()
        }

        let fake = Arc::new(FakeGitHub {
            mode: RwLock::new(Mode::Branches(vec![
                "zebra".into(),
                "alpha".into(),
                "main".into(),
                "release/2026".into(),
                "alpha".into(),
            ])),
            branch_calls: AtomicUsize::new(0),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/app/installations/{id}", get(get_installation))
            .route("/app/installations/{id}/access_tokens", post(access_token))
            .route("/installation/token", delete(revoke_token))
            .route("/installation/repositories", get(installation_repositories))
            .route("/user/{id}", get(user_by_id))
            .route(
                "/repos/{owner}/{name}/collaborators/{login}/permission",
                get(collaborator_permission),
            )
            .route("/repos/{owner}/{name}/branches", get(list_branches_handler))
            .route(
                "/repos/{owner}/{name}/branches/{branch}",
                get(get_branch_502),
            )
            .with_state(fake.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let app = GitHubApp::fixture(&api);
        let grant = Grant {
            installation: 1,
            binders: vec![Binding {
                repository_id: 99,
                member: Uuid::new_v4(),
                account: GitHubAccount {
                    github_user_id: 7,
                    login: "writer".into(),
                },
            }],
        };
        let repository = Repository {
            id: 99,
            full_name: "acme/demo".into(),
            default_branch: "main".into(),
            private: true,
        };

        // 1. Default branch sorted first, then alphabetical and deduplicated.
        let listed = app.list_branches(&grant, &repository).await.unwrap();
        assert_eq!(
            listed,
            RepositoryBranches {
                branches: vec![
                    "main".into(),
                    "alpha".into(),
                    "release/2026".into(),
                    "zebra".into(),
                ],
                default_branch: "main".into(),
                empty: false,
            }
        );
        let wire = serde_json::to_value(&listed).unwrap();
        assert_eq!(wire["defaultBranch"], "main");
        assert_eq!(wire["empty"], false);

        // 2. Empty repo responses (0 branches, 404, 409) all return empty: true.
        for mode in [Mode::Branches(Vec::new()), Mode::NotFound, Mode::Conflict] {
            *fake.mode.write().await = mode;
            let empty = app.list_branches(&grant, &repository).await.unwrap();
            assert_eq!(
                empty,
                RepositoryBranches {
                    branches: Vec::new(),
                    default_branch: "main".into(),
                    empty: true,
                }
            );
        }

        // 3. GitHub 5xx returns clean retryable Unavailable error for both list_branches and ensure_selected_branch.
        *fake.mode.write().await = Mode::ServerError;
        let err = app
            .list_branches(&grant, &repository)
            .await
            .expect_err("502 should fail cleanly");
        assert!(
            matches!(err, AppError::Unavailable(_)),
            "unexpected: {err:?}"
        );

        let check_err = ensure_selected_branch(&app, &grant, &repository, Some("develop"))
            .await
            .expect_err("502 on branch_exists should fail cleanly");
        assert!(
            matches!(check_err, AppError::Unavailable(_)),
            "unexpected: {check_err:?}"
        );

        server.abort();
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
