//! A Thread records repositories as they are checked out. Project Source is the live catalog.
use super::{Provider, RepositoryBinding, project_source::project_sources_in};
use crate::{
    AppState,
    error::{AppError, AppResult},
    github::GitHubApp,
};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use std::{collections::HashMap, sync::Arc};
use system_github_authority::Outcome;
use uuid::Uuid;

#[cfg(test)]
#[path = "bindings_rename_tests.rs"]
mod rename_tests;

type Repositories = Vec<RepositoryBinding>;

pub(super) async fn recorded(
    tx: &mut PgConnection,
    thread: Uuid,
) -> AppResult<(Repositories, Map<String, Value>)> {
    let row: Option<(Value, Value)> = sqlx::query_as(
        "SELECT repositories,checkout_paths FROM thread_source_bindings WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_optional(&mut *tx)
    .await?;
    match row {
        Some((repositories, paths)) => Ok((
            serde_json::from_value(repositories).map_err(anyhow::Error::from)?,
            serde_json::from_value(paths).map_err(anyhow::Error::from)?,
        )),
        None => Ok((Vec::new(), Map::new())),
    }
}

pub(crate) async fn thread_repositories(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    actor: Uuid,
) -> AppResult<(Value, Value)> {
    let (repositories, _) = recorded(tx, thread).await?;
    Ok((json!(repositories), git_author(tx, actor).await?))
}

pub(crate) async fn project_selection(
    tx: &mut PgConnection,
    project: Uuid,
    org: Uuid,
) -> AppResult<Repositories> {
    Ok(project_sources_in(tx, project, org)
        .await?
        .into_iter()
        .map(|source| source.binding)
        .collect())
}

/// The old project's grant is an additional requirement for a transferred repository.
/// Read the grant policy here, independently of whether that workspace still admits writes.
pub(crate) async fn require_repository_access_in(
    state: &AppState,
    tx: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    binding: &RepositoryBinding,
    action: &str,
) -> AppResult<()> {
    match binding.provider {
        Provider::Github => {
            state
                .authz
                .check_in_tx(tx, actor, org, project, action)
                .await
        }
        Provider::OurGit => {
            let id = Uuid::parse_str(&binding.repository_id).map_err(|_| AppError::NotFound)?;
            require_our_git_access_in(state, tx, actor, org, project, id, action).await
        }
    }
}

pub(crate) async fn require_our_git_access_in(
    state: &AppState,
    tx: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
    action: &str,
) -> AppResult<()> {
    state
        .authz
        .check_in_tx(tx, actor, org, project, action)
        .await?;
    let allowed: Option<bool> = sqlx::query_scalar(
        "SELECT r.access_project_id IS NULL OR authz_permission_valid($2,$3,r.access_project_id,$4,false,ARRAY[]::uuid[])
         FROM our_git_repositories r JOIN projects p ON p.id=r.project_id
         WHERE r.id=$1 AND p.org_id=$2 AND p.id=$5"
    ).bind(repository).bind(org).bind(actor).bind(action).bind(project).fetch_optional(&mut *tx).await?;
    if allowed != Some(true) {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

pub(crate) async fn require_our_git_access(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
    action: &str,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let state = &state.sharing_revision();
    require_our_git_access_in(state, &mut tx, actor, org, project, repository, action).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn require_repository_access(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    binding: &RepositoryBinding,
    action: &str,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let state = &state.sharing_revision();
    require_repository_access_in(state, &mut tx, actor, org, project, binding, action).await?;
    tx.commit().await?;
    Ok(())
}

fn basename(binding: &RepositoryBinding) -> &str {
    binding.full_name.rsplit('/').next().unwrap_or_default()
}

fn path<'a>(binding: &'a RepositoryBinding, paths: &'a Map<String, Value>) -> &'a str {
    paths
        .get(&binding.repository_id)
        .and_then(Value::as_str)
        .unwrap_or_else(|| basename(binding))
}

/// The thread's running environment generation, which alone may act for it: a thread
/// that is over, or a generation a newer one replaced, is refused.
pub(crate) async fn require_live_generation(
    tx: &mut PgConnection,
    thread: Uuid,
    generation: i64,
    project: Uuid,
) -> AppResult<()> {
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_delivery_environments e
         JOIN team_work w ON w.thread_id=e.thread_id
         WHERE e.thread_id=$1 AND e.generation=$2 AND w.project_id=$3
           AND e.phase IN ('starting','active','suspend_requested')
           AND w.state NOT IN ('failed','completed','stopped'))",
    )
    .bind(thread)
    .bind(generation)
    .bind(project)
    .fetch_one(&mut *tx)
    .await?;
    if live {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

/// Recheck the current checkout and its readers before the Git helper supplies
/// a credential, including while the owner is reconciling provider attachments.
pub(crate) async fn authorize_remote(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    generation: i64,
    thread: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let project = context.project_id.ok_or(AppError::Forbidden)?;
    let actor = context.actor_id;
    let org = context.organization_id;
    let remote = RemoteRequest::parse(args).ok_or(AppError::Forbidden)?;
    let state = &state.sharing_revision();
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, thread, "execute")
        .await?;
    require_live_generation(&mut tx, thread, generation, project).await?;
    let (recorded, _) = recorded(&mut tx, thread).await?;
    let selected = project_selection(&mut tx, project, org).await?;
    // A checkout keeps the remote it was cloned from, so after a rename GitHub's old name and
    // its current one both name the repository. A name another selected repository has now is
    // that repository's only.
    let holder = selected.iter().find(|current| remote.matches(current));
    let binding = recorded
        .iter()
        .find(|binding| match holder {
            Some(current) => same_repository(binding, current),
            None => {
                remote.matches(binding)
                    && selected
                        .iter()
                        .any(|current| same_repository(binding, current))
            }
        })
        .ok_or(AppError::Forbidden)?;
    if !allowed_to_attach(&mut tx, thread, project, org, actor, binding).await? {
        return Err(AppError::Forbidden);
    }
    let can_write = match require_repository_access_in(
        state,
        &mut tx,
        actor,
        org,
        project,
        binding,
        "git_write",
    )
    .await
    {
        Ok(()) => true,
        Err(AppError::Forbidden | AppError::NotFound) => false,
        Err(error) => return Err(error),
    };
    tx.commit().await?;
    Ok(json!({"canWrite":can_write}))
}

enum RemoteRequest<'a> {
    Github(&'a str),
    OurGit { remote: url::Url, repository: Uuid },
}

impl<'a> RemoteRequest<'a> {
    fn parse(args: &'a Value) -> Option<Self> {
        match (
            args["path"].as_str(),
            args["ourGitRemote"].as_str(),
            args["credentialId"].as_str(),
        ) {
            (Some(path), None, None) if path.len() <= 256 => {
                Some(Self::Github(path.strip_suffix(".git")?))
            }
            (None, Some(remote), Some(id)) if remote.len() <= 2048 && id.len() == 32 => {
                Some(Self::OurGit {
                    remote: url::Url::parse(remote).ok()?,
                    repository: Uuid::parse_str(id).ok()?,
                })
            }
            _ => None,
        }
    }

    fn matches(&self, binding: &RepositoryBinding) -> bool {
        match (self, binding.provider) {
            (Self::Github(name), Provider::Github) => binding.full_name.eq_ignore_ascii_case(name),
            (Self::OurGit { remote, repository }, Provider::OurGit) => {
                Uuid::parse_str(&binding.repository_id).ok().as_ref() == Some(repository)
                    && binding
                        .remote
                        .as_deref()
                        .and_then(|url| url::Url::parse(url).ok())
                        .as_ref()
                        == Some(remote)
            }
            _ => false,
        }
    }
}

/// Whether two bindings are one repository. GitHub's numeric id outlives a rename or a
/// transfer, so its name may differ; an Our Git name is part of its remote and may not.
pub(super) fn same_repository(left: &RepositoryBinding, right: &RepositoryBinding) -> bool {
    left.provider == right.provider
        && left.repository_id == right.repository_id
        && left.remote == right.remote
        && match left.provider {
            Provider::Github => true,
            Provider::OurGit => left.full_name == right.full_name,
        }
}

async fn available(
    state: &AppState,
    tx: &mut PgConnection,
    context: &crate::intelligence::ExecutionContext,
    project: Uuid,
) -> AppResult<Repositories> {
    let mut allowed = Vec::new();
    for binding in project_selection(tx, project, context.organization_id).await? {
        let mut readable = true;
        for actor in std::iter::once(&context.actor_id).chain(&context.audience) {
            match require_repository_access_in(
                state,
                tx,
                *actor,
                context.organization_id,
                project,
                &binding,
                "git_read",
            )
            .await
            {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound) => {
                    readable = false;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if readable {
            allowed.push(binding);
        }
    }
    Ok(allowed)
}

/// How long `team.source.list` waits for GitHub's push answers. The delivery agent gives up
/// on Studio after 75 seconds and does not repeat this call, the list may first wait 5
/// seconds for each thread row it locks, and one GitHub request alone may take 20.
pub(super) const PUSH_ANSWER_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// GitHub's own answer, by repository id, to whether the thread's starter can push to
/// each GitHub repository in `allowed`. Nothing is asked, and the App is not learned,
/// when none is on GitHub. Any error, or no answer within [`PUSH_ANSWER_LIMIT`], is logged
/// and answers nothing, so the list never fails because of the check.
pub(super) async fn starter_pushes<F, Learned>(
    state: &AppState,
    app: F,
    org: Uuid,
    project: Uuid,
    starter: Uuid,
    allowed: &[RepositoryBinding],
) -> HashMap<String, Outcome>
where
    F: FnOnce() -> Learned,
    Learned: Future<Output = AppResult<Arc<GitHubApp>>>,
{
    let on_github: Vec<u64> = allowed
        .iter()
        .filter(|binding| binding.provider == Provider::Github)
        .filter_map(|binding| binding.repository_id.parse().ok())
        .collect();
    if on_github.is_empty() {
        return HashMap::new();
    }
    let asked = super::github::pushes(state, app, org, project, starter, &on_github);
    let answered = tokio::time::timeout(PUSH_ANSWER_LIMIT, asked)
        .await
        .unwrap_or_else(|_| {
            Err(AppError::Unavailable(format!(
                "no answer within {} seconds",
                PUSH_ANSWER_LIMIT.as_secs()
            )))
        });
    answered.unwrap_or_else(|error| {
        tracing::warn!(%project, %error, "GitHub did not answer whether the thread's starter can push");
        HashMap::new()
    })
}

/// The repositories `team.source.list` offers, each GitHub one with the starter's
/// `push` answer when GitHub gave one, and each one this thread checked out (`checked_out`)
/// with the `directory` of its checkout, named as [`path`] names it.
pub(super) fn listed(
    allowed: &[RepositoryBinding],
    pushes: &HashMap<String, Outcome>,
    checked_out: &[RepositoryBinding],
    paths: &Map<String, Value>,
) -> Vec<Value> {
    allowed
        .iter()
        .map(|binding| {
            let mut entry = json!({
                "repositoryId":binding.repository_id,"fullName":binding.full_name,
                "provider":binding.provider,
                "baseBranch":binding.base_branch
            });
            let push = pushes.get(&binding.repository_id);
            if let (Provider::Github, Some(push)) = (&binding.provider, push) {
                entry["push"] = json!(push);
            }
            if let Some(recorded) = checked_out
                .iter()
                .find(|recorded| recorded.repository_id == binding.repository_id)
            {
                entry["directory"] = json!(path(recorded, paths));
            }
            entry
        })
        .collect()
}

pub(crate) async fn thread_source(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    generation: i64,
    thread: Uuid,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    thread_source_with(
        state,
        context,
        generation,
        thread,
        operation,
        args,
        GitHubApp::current,
    )
    .await
}

/// [`thread_source`], learning the GitHub App from `app` only when GitHub is asked.
pub(super) async fn thread_source_with<F, Learned>(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    generation: i64,
    thread: Uuid,
    operation: &str,
    args: &Value,
    app: F,
) -> AppResult<Value>
where
    F: FnOnce() -> Learned,
    Learned: Future<Output = AppResult<Arc<GitHubApp>>>,
{
    let Some(project) = context.project_id else {
        return Ok(json!({"repositories":[]}));
    };
    let org = context.organization_id;
    // A checkout is recorded under the lock of the thread's environment row.
    let sharing = state.sharing_revision();
    let mut tx = state.pool.begin().await?;
    sharing
        .authz
        .check_in_tx(&mut tx, context.actor_id, org, thread, "execute")
        .await?;
    crate::team_work::bound_waits(&mut tx).await?;
    let checkout_id = if operation == "team.source.checkout" {
        Some(
            args["repositoryId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 64)
                .ok_or_else(|| {
                    AppError::Invalid("Provide a repository ID from the Thread's project.".into())
                })?,
        )
    } else {
        None
    };
    if let Some(id) = checkout_id {
        let selected = available(&sharing, &mut tx, context, project)
            .await?
            .into_iter()
            .find(|binding| binding.repository_id == id)
            .ok_or(AppError::NotFound)?;
        // Profile reconciliation can call back into Studio. Do not keep the organization
        // lock while waiting, and recheck source authorization before recording checkout.
        if selected.provider == Provider::OurGit {
            tx.commit().await?;
            let repository = Uuid::parse_str(id).map_err(|_| AppError::NotFound)?;
            super::ensure_our_git_profile(state, org, project, repository).await?;
            tx = state.pool.begin().await?;
            sharing
                .authz
                .check_in_tx(&mut tx, context.actor_id, org, thread, "execute")
                .await?;
            crate::team_work::bound_waits(&mut tx).await?;
        }
    }
    // A follow-up can start before the previous turn requests suspension.
    // The owner keeps serving and reconciling providers until the turn quiesces.
    let environment = sqlx::query(
        "SELECT e.provider_revision,e.applied_provider_revision FROM team_delivery_environments e
         JOIN team_work w ON w.thread_id=e.thread_id
         WHERE e.thread_id=$1 AND e.generation=$2
           AND e.phase IN ('active','suspend_requested') AND w.project_id=$3
           AND w.state NOT IN ('failed','completed','stopped') FOR UPDATE OF e",
    )
    .bind(thread)
    .bind(generation)
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Forbidden)?;
    let allowed = available(&sharing, &mut tx, context, project).await?;
    let (mut repositories, mut paths) = recorded(&mut tx, thread).await?;
    let Some(id) = checkout_id else {
        tx.commit().await?;
        // GitHub is asked only after the organization lock is released.
        let pushes = starter_pushes(state, app, org, project, context.actor_id, &allowed).await;
        let listed = listed(&allowed, &pushes, &repositories, &paths);
        // `choose` (the work, as written) asks the decision model which repositories the work
        // changes, for a delivery whose project has more than it checks out by itself.
        if let Some(work) = args["choose"]
            .as_str()
            .filter(|work| !work.trim().is_empty())
        {
            let chosen =
                super::repository_choice::choose(state, org, project, thread, work, &listed).await;
            return Ok(json!({"repositories": listed, "chosen": chosen}));
        }
        return Ok(json!({"repositories": listed}));
    };
    let selected = allowed
        .into_iter()
        .find(|binding| binding.repository_id == id)
        .ok_or(AppError::NotFound)?;
    let previous = repositories.iter().find(|b| b.repository_id == id);
    if previous.is_some_and(|binding| !same_repository(binding, &selected)) {
        return Err(AppError::Conflict(
            "The repository remote changed after checkout.".into(),
        ));
    }
    let pending = if paths.contains_key(id) {
        environment.get::<i64, _>("provider_revision")
            != environment.get::<i64, _>("applied_provider_revision")
    } else {
        let directory = if let Some(previous) = previous {
            basename(previous).to_owned()
        } else {
            if repositories.len() >= 10 {
                return Err(AppError::Invalid(
                    "This Thread has reached the checkout limit.".into(),
                ));
            }
            let base = basename(&selected);
            let directory = if repositories
                .iter()
                .any(|b| path(b, &paths).eq_ignore_ascii_case(base))
            {
                format!(
                    "{}--{}",
                    base.get(..200).unwrap_or(base),
                    selected.repository_id
                )
            } else {
                base.to_owned()
            };
            if repositories
                .iter()
                .any(|b| path(b, &paths).eq_ignore_ascii_case(&directory))
            {
                return Err(AppError::Conflict(
                    "The checkout directory is already in use.".into(),
                ));
            }
            repositories.push(selected.clone());
            directory
        };
        paths.insert(id.to_owned(), json!(directory));
        sqlx::query(
            "INSERT INTO thread_source_bindings(thread_id,project_id,repositories,checkout_paths) VALUES($1,$2,$3,$4)
             ON CONFLICT(thread_id) DO UPDATE SET repositories=excluded.repositories,checkout_paths=excluded.checkout_paths"
        ).bind(thread).bind(project).bind(json!(repositories)).bind(json!(paths)).execute(&mut *tx).await?;
        sqlx::query("UPDATE team_delivery_environments SET provider_revision=provider_revision+1 WHERE thread_id=$1")
            .bind(thread).execute(&mut *tx).await?;
        true
    };
    let author = git_author(&mut tx, context.actor_id).await?;
    let directory = path(&selected, &paths);
    tx.commit().await?;
    Ok(json!({"repository":selected,"directory":directory,"pending":pending,"gitAuthor":author}))
}

/// Restore only recorded checkouts whose source and starter's grant still exist. Each is
/// cloned as the project has it now, into the directory it was first checked out in.
pub(crate) async fn restore_sources(
    tx: &mut PgConnection,
    thread: Uuid,
    project: Uuid,
    org: Uuid,
    actor: Uuid,
) -> AppResult<Value> {
    let (recorded, paths) = recorded(tx, thread).await?;
    if recorded.is_empty() {
        return Ok(json!([]));
    }
    let live = project_selection(tx, project, org).await?;
    let mut result = Vec::new();
    for binding in recorded {
        let Some(current) = live
            .iter()
            .find(|current| same_repository(&binding, current))
        else {
            continue;
        };
        if !allowed_to_attach(tx, thread, project, org, actor, current).await? {
            continue;
        }
        result.push(json!({"repository":current,"directory":path(&binding,&paths)}));
    }
    Ok(json!(result))
}

/// A follow-up may restore only repositories still connected and checked out at
/// the same paths in its own workspace, under its current readers' permissions.
pub(crate) async fn checkpoint_directories(
    state: &AppState,
    tx: &mut PgConnection,
    context: &crate::intelligence::ExecutionContext,
    source: Uuid,
    destination: Uuid,
    project: Uuid,
) -> AppResult<Vec<String>> {
    let (saved, saved_paths) = recorded(tx, source).await?;
    if saved.is_empty() {
        return Ok(vec!["app".to_owned()]);
    }
    let (checked_out, paths) = recorded(tx, destination).await?;
    let current = project_selection(tx, project, context.organization_id).await?;
    let mut directories = vec!["app".to_owned()];
    for repository in saved {
        let live = current
            .iter()
            .find(|r| same_repository(r, &repository))
            .ok_or(AppError::Forbidden)?;
        for actor in context.audience.iter().copied().chain([context.actor_id]) {
            require_repository_access_in(
                state,
                tx,
                actor,
                context.organization_id,
                project,
                live,
                "git_read",
            )
            .await?;
        }
        let directory = path(&repository, &saved_paths);
        if !checked_out
            .iter()
            .any(|r| same_repository(r, &repository) && path(r, &paths) == directory)
        {
            return Err(AppError::Conflict(format!(
                "Check out repository {} before restoring this checkpoint.",
                repository.repository_id
            )));
        }
        directories.push(format!("repos/{directory}"));
    }
    Ok(directories)
}

pub(super) async fn allowed_to_attach(
    tx: &mut PgConnection,
    thread: Uuid,
    project: Uuid,
    org: Uuid,
    actor: Uuid,
    binding: &RepositoryBinding,
) -> AppResult<bool> {
    let scope = if binding.provider == Provider::OurGit {
        let repository = Uuid::parse_str(&binding.repository_id).map_err(|_| AppError::NotFound)?;
        sqlx::query_scalar("SELECT COALESCE(access_project_id,project_id) FROM our_git_repositories WHERE id=$1 AND project_id=$2")
            .bind(repository).bind(project).fetch_optional(&mut *tx).await?
    } else {
        Some(project)
    };
    let Some(scope) = scope else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT authz_permission_valid($1,$2,$3,'git_read',false,ARRAY[]::uuid[])
          AND authz_permission_valid($1,$2,$4,'git_read',false,ARRAY[]::uuid[])
          AND NOT EXISTS (
              SELECT 1 FROM memberships m
              WHERE m.org_id=$1 AND m.active
                AND authz_permission_valid($1,m.user_id,$5,'read',false,ARRAY[]::uuid[])
                AND NOT (authz_permission_valid($1,m.user_id,$3,'git_read',false,ARRAY[]::uuid[])
                   AND authz_permission_valid($1,m.user_id,$4,'git_read',false,ARRAY[]::uuid[]))
          )",
    )
    .bind(org)
    .bind(actor)
    .bind(project)
    .bind(scope)
    .bind(thread)
    .fetch_one(&mut *tx)
    .await?)
}

/// Commits are authored as the member who started the thread, for every
/// provider. A linked GitHub account wins so commits mirrored from Our Git to
/// GitHub attribute to the same person; otherwise their Studio identity.
pub(crate) async fn git_author(tx: &mut PgConnection, actor: Uuid) -> AppResult<Value> {
    let github = crate::github::linked_account(&mut *tx, actor).await?;
    if let Some((id, login)) = github {
        return Ok(
            json!({"name": login, "email": format!("{id}+{login}@users.noreply.github.com")}),
        );
    }
    let member: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT name,email FROM users WHERE id=$1 AND active")
            .bind(actor)
            .fetch_optional(&mut *tx)
            .await?;
    Ok(match member {
        Some((name, Some(email))) if !name.trim().is_empty() && !email.is_empty() => {
            json!({"name": name.trim(), "email": email})
        }
        _ => Value::Null,
    })
}
