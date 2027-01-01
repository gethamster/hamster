//! Project change discovery and exact-revision review. Reading never submits work.
use super::submissions;
use crate::{
    AppState,
    agent_access::Grant,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use futures::stream::{self, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

mod accepted;
pub(crate) mod cache;
mod checks_wait;
pub(crate) mod external;
mod github;
mod verdict_list;
#[allow(dead_code)] // Wired to the review worker in the next implementation step.
pub(crate) mod verdict_refresh;
mod verdict_sources;
pub(crate) mod verdict_usage;
pub(crate) use checks_wait::read_listed as read_listed_checks;
pub(crate) use github::thread_merge as github_thread_merge;
#[cfg(test)]
mod merge_fixtures;
pub(super) mod our_git;
pub(crate) use our_git::backfill::keep_change_counts;
#[cfg(test)]
pub(crate) use our_git::heads::keep as keep_branch_head;
pub(crate) use our_git::heads::{keep_branch_heads, unraised};
#[cfg(test)]
pub(crate) use our_git::integration_tests as git_fixture;
mod rejection;
pub(super) use rejection::reject;

/// Record the open change `id` merged, as the Source worker does once its head is on its base.
#[cfg(test)]
pub(crate) async fn record_landed_for_test(pool: &sqlx::PgPool, id: Uuid) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let moved = our_git::landed::record(&mut tx, id).await?;
    tx.commit().await?;
    Ok(moved)
}

/// One pass of the Source worker that brings settled delivery threads up to date with their
/// base branch when they don't conflict.
pub(super) async fn reconcile_threads(state: &AppState) -> AppResult<()> {
    our_git::reconcile::pass(state).await
}

/// What merging a change's head into its base branch as it is now would do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MergeCheck {
    /// The base branch's commit the check read.
    base_sha: String,
    /// The head merges with no conflict.
    clean: bool,
    /// The files the head and the base both changed, when it does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    conflicts: Vec<String>,
}

impl MergeCheck {
    /// The check for a landing read at `base_sha`. A base that already holds the head has
    /// nothing to merge, which is clean.
    pub(super) fn read(base_sha: String, landing: crate::source::landing::Landing) -> Self {
        use crate::source::landing::Landing;
        match landing {
            Landing::Tree(_) | Landing::Merged => Self {
                base_sha,
                clean: true,
                conflicts: Vec::new(),
            },
            Landing::Conflict(conflicts) => Self {
                base_sha,
                clean: false,
                conflicts,
            },
        }
    }
}

/// Every state a change can have, from Our Git and GitHub. Chief's tool offers the same words:
/// a test in the agent (`list_filter_tests`) reads this list and fails when they differ.
pub(crate) const CHANGE_STATES: [&str; 8] = [
    "pending",
    "held",
    "draft",
    "available",
    "approved",
    "merged",
    "rejected",
    "closed",
];

/// Refuses a filter on a state no change has. It would match nothing, and an empty list reads
/// as "nothing is waiting".
pub(crate) fn known_states(states: &[String]) -> AppResult<()> {
    match states
        .iter()
        .find(|state| !CHANGE_STATES.contains(&state.as_str()))
    {
        None => Ok(()),
        Some(unknown) => Err(AppError::Invalid(format!(
            "Nothing was listed: no change has the state \"{}\". Use {}. `pending` waits for approval.",
            unknown.chars().take(40).collect::<String>(),
            CHANGE_STATES.join(", "),
        ))),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Change {
    id: String,
    provider: String,
    /// The change's own title: the title it was raised with, else its first own commit's
    /// subject. A change with neither is named by its delivery or thread.
    title: String,
    /// The name of the thread the change is on, shown as context beside its own title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_title: Option<String>,
    /// The change's short Markdown description: what changed, why and how it was checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    merge_sha: Option<String>,
    /// The live branch to open when this frozen submission is no longer current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_change_id: Option<String>,
    /// Why a held change is still held after Studio tried to bring it up to date:
    /// `conflict` (the thread and its base conflict, and nobody accepted the change yet),
    /// `resolving` (Studio asked the thread to resolve that conflict), `unresolved` (the
    /// thread did not resolve it, or can't be asked), `working` (the thread's turn is still
    /// running) or `unavailable` (the update could not run). Absent when it was not tried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held_reason: Option<String>,
    /// The heads a change raised from a member's branch was at before its current one, oldest
    /// first: it follows its branch, so each push moves it (`source::follow`). Each says
    /// whether the push that moved it on rewrote the branch's history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_heads: Option<Vec<Value>>,
    /// Whether the change's head merges with its base branch as the base is now: read with
    /// the change's detail while it can still merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merge: Option<MergeCheck>,
    blockers: Vec<String>,
    can_review: bool,
    can_approve: bool,
    #[serde(default)]
    can_reject: bool,
    checks: Vec<Value>,
    /// The change's evidence against the two-axis rule (`evidence_check`): read with its
    /// detail, for a change that takes media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evidence_check: Option<Value>,
    /// What an open GitHub change waits for when only its checks stop the merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checks_wait: Option<checks_wait::ChecksWait>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<String>,
}

enum ChangeId {
    Thread(Uuid, Option<Uuid>),
    Submission(Uuid),
    Revision(Uuid),
    Github(i64, u64),
}

impl ChangeId {
    fn parse(id: &str) -> AppResult<Self> {
        let parts = id.split(':').collect::<Vec<_>>();
        match parts.as_slice() {
            ["thread", id] => id
                .parse()
                .map(|thread| Self::Thread(thread, None))
                .map_err(|_| AppError::NotFound),
            ["thread", id, repository] => Ok(Self::Thread(
                id.parse().map_err(|_| AppError::NotFound)?,
                Some(repository.parse().map_err(|_| AppError::NotFound)?),
            )),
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
    archived: bool,
}

impl Permissions {
    fn allows(self, provider: &str) -> bool {
        match provider {
            "our_git" => self.read,
            "github" => self.github,
            _ => false,
        }
    }

    fn apply(self, mut change: Change) -> Change {
        if let Some(wait) = &mut change.checks_wait {
            wait.can_approve &= self.merge && !self.archived;
        }
        if self.archived {
            return Change {
                can_review: false,
                can_approve: false,
                can_reject: false,
                ..change
            };
        }
        if change.provider != "our_git" {
            return Change {
                can_approve: change.can_approve && self.merge,
                ..change
            };
        }
        Change {
            can_review: change.can_review && self.write,
            can_approve: change.can_approve && self.merge,
            can_reject: change.can_reject && self.write,
            ..change
        }
    }
}

async fn authorize(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Permissions> {
    let (git, organization) = tokio::try_join!(
        state
            .authz
            .permissions(actor, org, project, &["git_read", "git_write", "git_merge"]),
        state.authz.permissions(actor, org, org, &["manage_org"]),
    )?;
    let archived: Option<bool> = sqlx::query_scalar(
        "SELECT archived_at IS NOT NULL FROM projects WHERE id=$1 AND org_id=$2",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let permissions = Permissions {
        read: git.allows("git_read"),
        write: git.allows("git_write"),
        merge: git.allows("git_merge"),
        github: organization.allows("manage_org"),
        archived: archived.unwrap_or(false),
    };
    if !permissions.read && !permissions.github {
        return Err(AppError::Forbidden);
    }
    if archived.is_none() {
        return Err(AppError::NotFound);
    }
    Ok(permissions)
}

async fn repository_permissions(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
    permissions: Permissions,
) -> AppResult<Permissions> {
    if permissions.archived {
        return Ok(permissions);
    }
    super::require_our_git_access(state, actor, org, project, repository, "git_read").await?;
    let allowed = |action| async move {
        match super::require_our_git_access(state, actor, org, project, repository, action).await {
            Ok(()) => Ok(true),
            Err(AppError::Forbidden) => Ok(false),
            Err(error) => Err(error),
        }
    };
    let (write, merge) = tokio::try_join!(
        async {
            if permissions.write {
                allowed("git_write").await
            } else {
                Ok(false)
            }
        },
        async {
            if permissions.merge {
                allowed("git_merge").await
            } else {
                Ok(false)
            }
        }
    )?;
    Ok(Permissions {
        write,
        merge,
        ..permissions
    })
}

/// What `actor` may do with the changes of one external repository.
async fn external_access(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    permissions: Permissions,
    host: external::Host,
    repository: &str,
    fresh: bool,
) -> AppResult<Permissions> {
    if permissions.github {
        return Ok(Permissions {
            merge: true,
            ..permissions
        });
    }
    if !permissions.read {
        return Err(AppError::Forbidden);
    }
    match host {
        external::Host::Github => {
            let repo_id: i64 = repository.parse().map_err(|_| AppError::NotFound)?;
            let row = github::selected(state, org, project, repo_id).await?;
            let reach = cache::reach(state, actor, &row.binder, fresh).await?;
            if reach < crate::github::repositories::Reach::Read {
                return Err(AppError::Forbidden);
            }
            Ok(Permissions {
                github: true,
                merge: permissions.merge && reach == crate::github::repositories::Reach::Write,
                ..permissions
            })
        }
    }
}

/// Selected GitHub repositories in `project` that `actor` may read.
/// Admins (`permissions.github`) reach all selected repositories; other readers are filtered
/// by their cached GitHub repository reach.
async fn reachable_github_repositories(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    permissions: Permissions,
) -> AppResult<Vec<crate::github::authority::SelectedRepository>> {
    if !permissions.github && !permissions.read {
        return Ok(Vec::new());
    }
    let repos = github::repositories(state, org, project).await?;
    if permissions.github {
        return Ok(repos);
    }
    let allowed = stream::iter(repos)
        .map(|repo| async move {
            let reach = cache::reach(state, actor, &repo.binder, false).await?;
            Ok::<_, AppError>((reach >= crate::github::repositories::Reach::Read).then_some(repo))
        })
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .flatten()
        .collect();
    Ok(allowed)
}

/// Repositories on GitHub that `actor` reaches for reads in `project`.
/// Returns `None` for admins (all repositories allowed, no reach check).
async fn reachable_github_repos(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    permissions: Permissions,
) -> AppResult<Option<std::collections::HashSet<i64>>> {
    if permissions.github {
        return Ok(None);
    }
    let repos = reachable_github_repositories(state, actor, org, project, permissions).await?;
    Ok(Some(
        repos
            .into_iter()
            .map(|repo| repo.binder.repository_id)
            .collect(),
    ))
}

async fn visible_change(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    change: &Change,
    permissions: Permissions,
) -> AppResult<Permissions> {
    if change.provider == "github" {
        if change.state == "unavailable" && permissions.github {
            return Ok(Permissions {
                merge: true,
                ..permissions
            });
        }
        return external_access(
            state,
            actor,
            org,
            project,
            permissions,
            external::Host::Github,
            &change.repository_id,
            false,
        )
        .await;
    }
    if !permissions.allows(&change.provider) {
        return Err(AppError::Forbidden);
    }
    if change.provider != "our_git" {
        return Ok(permissions);
    }
    let repository = change
        .repository_id
        .parse()
        .map_err(|_| AppError::NotFound)?;
    repository_permissions(state, actor, org, project, repository, permissions).await
}

#[derive(Default, Deserialize)]
pub(super) struct ChangeListQuery {
    #[serde(default)]
    pub(super) recorded: bool,
}

pub(super) async fn list_http(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<ChangeListQuery>,
) -> AppResult<Response> {
    let (bytes, etag) = list_serialized(&state, user.user_id, org, project, query.recorded).await?;
    Ok(crate::http_etag::conditional_bytes_response(
        &headers, bytes, etag,
    ))
}

#[cfg(test)]
pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<ChangeListQuery>,
) -> AppResult<Json<Value>> {
    let (bytes, _) = list_serialized(&state, user.user_id, org, project, query.recorded).await?;
    let value: Value = serde_json::from_slice(&bytes).map_err(anyhow::Error::from)?;
    Ok(Json(value))
}

/// Authorizes `actor`, checks the DB-validated short TTL cache when safe, and returns the
/// serialized JSON bytes plus viewer-scoped weak ETag.
async fn list_serialized(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    recorded: bool,
) -> AppResult<(Vec<u8>, String)> {
    // Always run authz.check before consulting any cache or ETag.
    let permissions = authorize(state, actor, org, project).await?;
    let perm_key = cache::PermissionsKey::from(permissions);
    let epoch = cache::project_epoch(project);
    let cache_key = (actor, org, project, recorded);

    let watermark = cache::list_watermark(&state.pool, org, project).await?;
    let has_github_repos = watermark.has_github_repos();
    let mode = project_verdict_mode(state, project).await?;
    let cacheable = mode == "off"
        && (recorded
            || (watermark.thread_bindings == 0 && !permissions.github && !has_github_repos));

    if cacheable
        && let Some(hit) = cache::get_list(&cache_key)
        && hit.epoch == epoch
        && hit.permissions == perm_key
        && hit.watermark == watermark
    {
        // Re-verify per-repository permissions on every cache hit so repository-level
        // access removal or role changes take effect immediately.
        let mut repos_match = true;
        for (repo_id, cached_repo_perm) in &hit.repo_permissions {
            match repository_permissions(state, actor, org, project, *repo_id, permissions).await {
                Ok(current_repo_perm)
                    if cache::PermissionsKey::from(current_repo_perm) == *cached_repo_perm => {}
                Ok(_) | Err(AppError::Forbidden | AppError::NotFound) => {
                    repos_match = false;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if repos_match {
            return Ok((hit.json_bytes, hit.etag));
        }
    }

    let (mut changes, errors, repo_permissions) = list_as_with_permissions(
        state,
        actor,
        org,
        project,
        recorded,
        permissions,
        epoch,
        &watermark,
    )
    .await?;
    if mode != "off" {
        verdict_list::attach(state, &mut changes, mode).await?;
    }
    let payload = json!({"changes": changes, "errors": errors});
    let (bytes, etag) = crate::http_etag::serialize_and_etag(actor, &payload)?;

    if cacheable && errors.is_empty() && cache::project_epoch(project) == epoch {
        cache::put_list(
            cache_key,
            cache::CachedListEntry {
                expires_at: cache::next_expiry(),
                epoch,
                permissions: perm_key,
                watermark,
                repo_permissions,
                json_bytes: bytes.clone(),
                etag: etag.clone(),
            },
        );
    }
    Ok((bytes, etag))
}

/// The project's changes `actor` may see, each with what they may do to it, and the
/// notices of sources that could not be read.
#[allow(clippy::too_many_arguments)]
async fn list_as_with_permissions(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    recorded: bool,
    permissions: Permissions,
    epoch: u64,
    watermark: &cache::ListWatermark,
) -> AppResult<(Vec<Change>, Vec<String>, Vec<(Uuid, cache::PermissionsKey)>)> {
    let (our, github, accepted) = tokio::join!(
        async {
            if !permissions.read {
                Ok((vec![], vec![]))
            } else if recorded {
                our_git::recorded(state, org, project)
                    .await
                    .map(|changes| (changes, vec![]))
            } else {
                our_git::list(state, actor, org, project).await
            }
        },
        async {
            if (permissions.github || permissions.read) && !recorded {
                let selected =
                    reachable_github_repositories(state, actor, org, project, permissions).await?;
                if selected.is_empty() {
                    return Ok((vec![], vec![]));
                }
                let mut reachable_repo_ids: Vec<i64> = selected
                    .iter()
                    .map(|repo| repo.binder.repository_id)
                    .collect();
                reachable_repo_ids.sort_unstable();
                reachable_repo_ids.dedup();
                let key = cache::GithubListCacheKey {
                    org,
                    project,
                    reachable_repo_ids,
                    watermark: watermark.clone(),
                };
                cache::get_or_fetch_github_list(key, epoch, || {
                    github::list_selected(state, project, selected)
                })
                .await
            } else {
                Ok((vec![], vec![]))
            }
        },
        accepted::list(state, org, project),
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
    changes.extend(accepted?.into_iter().filter(|change| {
        if recorded && change.provider == "github" {
            return false;
        }
        permissions.allows(&change.provider) || (change.provider == "github" && permissions.read)
    }));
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
    // An authorization change while the list is being read must not leak a result.
    let current = authorize(state, actor, org, project).await?;
    if (permissions.read && !current.read) || (permissions.github && !current.github) {
        return Err(AppError::Forbidden);
    }
    // What a member may do to a change depends on its repository alone, so each repository
    // is checked once per list: each check is a database transaction.
    let mut by_repository: HashMap<(String, String), Option<Permissions>> = HashMap::new();
    let mut visible = Vec::new();
    for change in changes {
        let key = (change.provider.clone(), change.repository_id.clone());
        let access = match by_repository.get(&key) {
            Some(access) => *access,
            None => {
                let access =
                    match visible_change(state, actor, org, project, &change, current).await {
                        Ok(access) => Some(access),
                        Err(AppError::Forbidden | AppError::NotFound) => None,
                        Err(error) => return Err(error),
                    };
                by_repository.insert(key, access);
                access
            }
        };
        if let Some(access) = access {
            visible.push(access.apply(change));
        }
    }
    let repo_permissions: Vec<(Uuid, cache::PermissionsKey)> = by_repository
        .into_iter()
        .filter_map(|((provider, repo_id), access)| {
            if provider != "our_git" {
                return None;
            }
            let repo_uuid = repo_id.parse::<Uuid>().ok()?;
            Some((repo_uuid, cache::PermissionsKey::from(access?)))
        })
        .collect();
    Ok((visible, errors, repo_permissions))
}

async fn list_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    recorded: bool,
) -> AppResult<(Vec<Change>, Vec<String>)> {
    let permissions = authorize(state, actor, org, project).await?;
    let epoch = cache::project_epoch(project);
    let watermark = cache::list_watermark(&state.pool, org, project).await?;
    let (changes, errors, _) = list_as_with_permissions(
        state,
        actor,
        org,
        project,
        recorded,
        permissions,
        epoch,
        &watermark,
    )
    .await?;
    Ok((changes, errors))
}

fn public_error(error: &AppError) -> String {
    match error {
        AppError::Unavailable(message)
        | AppError::Conflict(message)
        | AppError::Invalid(message) => message.clone(),
        AppError::BinderWaiting(_) | AppError::MustLinkGitHub => error.to_string(),
        _ => "Some source changes could not be loaded. Refresh to try again.".into(),
    }
}

pub(super) async fn detail_http(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path((org, project, id)): Path<(Uuid, Uuid, String)>,
) -> AppResult<Response> {
    let (bytes, etag) = detail_serialized(&state, user.user_id, org, project, &id).await?;
    Ok(crate::http_etag::conditional_bytes_response(
        &headers, bytes, etag,
    ))
}

#[cfg(test)]
pub(super) async fn detail(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, String)>,
) -> AppResult<Json<Change>> {
    let (bytes, _) = detail_serialized(&state, user.user_id, org, project, &id).await?;
    let change: Change = serde_json::from_slice(&bytes).map_err(anyhow::Error::from)?;
    Ok(Json(change))
}

/// Authorizes `actor` (project + repository `authz.check`), checks the DB-validated short
/// TTL cache when safe, and returns the serialized JSON bytes plus viewer-scoped weak ETag.
async fn detail_serialized(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    raw_id: &str,
) -> AppResult<(Vec<u8>, String)> {
    let parsed = ChangeId::parse(raw_id)?;
    // Always run full project + repository authz.check before consulting any cache or ETag.
    let access = require_change(state, actor, org, project, &parsed).await?;
    let perm_key = cache::PermissionsKey::from(access);
    let epoch = cache::project_epoch(project);
    let cache_key = (actor, org, project, raw_id.to_owned());

    let watermark = cache::detail_watermark(&state.pool, org, project, &parsed, raw_id).await?;
    if watermark.cacheable
        && let Some(hit) = cache::get_detail(&cache_key)
        && hit.epoch == epoch
        && hit.permissions == perm_key
        && hit.watermark == watermark.token
    {
        return Ok((hit.json_bytes, hit.etag));
    }

    let change = detail_as(state, actor, org, project, raw_id).await?;
    let has_verdict = change
        .checks
        .iter()
        .any(|check| check["reportOnly"] == true);
    let verdict =
        verdict_sources::project_status(state, actor, org, project, &change, "release").await;
    let mut body = serde_json::to_value(&change).map_err(|error| anyhow::anyhow!(error))?;
    if let Some(verdict) = verdict {
        body["verdict"] = verdict;
    }
    let (bytes, etag) = crate::http_etag::serialize_and_etag(actor, &body)?;
    // Citations have independent document permissions. Reauthorize them on every read.
    if !has_verdict && watermark.cacheable && cache::project_epoch(project) == epoch {
        cache::put_detail(
            cache_key,
            cache::CachedDetailEntry {
                expires_at: cache::next_expiry(),
                epoch,
                permissions: perm_key,
                watermark: watermark.token,
                json_bytes: bytes.clone(),
                etag: etag.clone(),
            },
        );
    }
    Ok((bytes, etag))
}

/// One change with its files and patch, as `actor` may see and act on it.
async fn detail_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &str,
) -> AppResult<Change> {
    let id = ChangeId::parse(id)?;
    require_change(state, actor, org, project, &id).await?;
    let mut value = load(state, org, project, id, true).await?;
    attach_verdict(state, actor, org, project, &mut value).await?;
    let permissions = authorize(state, actor, org, project).await?;
    let access = visible_change(state, actor, org, project, &value, permissions).await?;
    let mut value = access.apply(value);
    value.evidence_check = evidence_of(state, &value).await;
    Ok(value)
}

/// The evidence check of `change` from its files, media and description.
async fn evidence_of(state: &AppState, change: &Change) -> Option<Value> {
    let files = change.files.as_deref().unwrap_or_default();
    super::evidence_check::of_change(state, &change.id, files, change.description.as_deref()).await
}

/// Effective verdict mode for a project from `project_variables` (`VERDICT_MODE`).
/// Absence means `"off"`, matching `team_work::validation::VerdictMode::default()`.
fn parse_verdict_mode(value: Option<&str>) -> &'static str {
    match value {
        Some("report") => "report",
        Some("enforce") => "enforce",
        _ => "off",
    }
}

pub(crate) async fn project_verdict_mode(
    state: &AppState,
    project: Uuid,
) -> AppResult<&'static str> {
    let value: Option<String> = sqlx::query_scalar(
        "SELECT value FROM project_variables WHERE project_id=$1 AND name='VERDICT_MODE' AND environment='' AND kind='variable'",
    )
    .bind(project)
    .fetch_optional(&state.pool)
    .await?;
    Ok(parse_verdict_mode(value.as_deref()))
}

/// Project a recorded verdict only when it ran in this checkout at this exact clean head.
/// Validation records hold an output tail, not a complete transcript.
pub(crate) fn verdict_check(
    runs: &[Value],
    checkout: &str,
    head: &str,
    scope: Option<&str>,
) -> Value {
    let mut check = json!({"name":"oss-verdict", "state":"pending", "reportOnly":true});
    // Newest first. An old result is useful for explaining staleness but must
    // never supply the obligations or evidence of the current change.
    let mut older = None;
    let mut rejected = serde_json::Map::new();
    let mut sources = serde_json::Map::new();
    for run in runs {
        let env = &run["environment"];
        let source = if env["verdictTrusted"] == true {
            "trusted_receipt"
        } else {
            "other"
        };
        let count = sources.get(source).and_then(Value::as_u64).unwrap_or(0);
        sources.insert(source.to_owned(), json!(count + 1));
        let directory = env["workingDirectory"].as_str().unwrap_or("");
        let revision = &run["revisions"][directory];
        let reason = if checkout.is_empty() || directory.is_empty() {
            Some("missing_checkout")
        } else if directory.rsplit('/').next() != Some(checkout) {
            Some("different_checkout")
        } else if revision["dirty"].is_null() || revision["commit"].as_str().is_none() {
            Some("missing_revision")
        } else if revision["dirty"] != false {
            Some("unclean_tree")
        } else if !run["command"].as_array().is_some_and(|args| {
            ((args.len() == 3 && args[2] == "--all")
                || (args.len() == 4
                    && args[2] == "--contract"
                    && args[0] == "/sandbox/.system-agent/bin/oss-verdict"))
                && args[1] == "run"
                && args[0].as_str().and_then(|s| s.rsplit('/').next()) == Some("oss-verdict")
        }) {
            Some("different_command")
        } else {
            None
        };
        if let Some(reason) = reason {
            let count = rejected.get(reason).and_then(Value::as_u64).unwrap_or(0);
            rejected.insert(reason.to_owned(), json!(count + 1));
            continue;
        }
        if revision["commit"] != head {
            older = older.or_else(|| revision["commit"].as_str());
            let count = rejected
                .get("older_revision")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            rejected.insert("older_revision".into(), json!(count + 1));
            continue;
        }
        let payload = &env["verdictPayload"];
        let has_verdict = run["hasVerdict"] == true
            || payload["verdicts"]
                .as_array()
                .is_some_and(|v| !v.is_empty());
        let code = run["exitCode"].as_i64();
        let changed_scope = env
            .get("verdictScope")
            .is_some_and(|saved| saved.as_str() != scope);
        let task = run["command"][2] == "--contract";
        let untrusted = (env["verdictMode"] == "enforce" && env["verdictTrusted"] != true)
            || (task
                && (scope.is_none()
                    || env["verdictScope"].as_str() != scope
                    || env["verdictFreeze"].as_str()
                        != scope.map(|pin| format!("scope-freeze:{pin}")).as_deref()
                    || env["verdictTrusted"] != true));
        if task && !untrusted {
            for key in [
                "verdictSource",
                "verdictScope",
                "verdictRevision",
                "verdictFreeze",
            ] {
                check[key] = env[key].clone();
            }
        }
        check["verdictStatus"] = match code {
            _ if !run["missingToolchain"].is_null() => json!("not_installed"),
            _ if env["verdictStatus"] == "no_contract" => json!("no_contract"),
            _ if changed_scope || (untrusted && has_verdict) => json!("stale_contract"),
            Some(4) => json!("unavailable"),
            Some(0..=2) if has_verdict => {
                check["state"] = match code {
                    Some(0) => json!("passed"),
                    Some(1) => json!("failed"),
                    _ => json!("pending"),
                };
                check["verdictPayload"] = payload.clone();
                if code == Some(2) {
                    json!("insufficient_evidence")
                } else {
                    Value::Null
                }
            }
            _ => json!("error"),
        };
        if check["verdictStatus"] != "stale_contract" {
            check["output"] = run["outputTail"].clone();
        }
        check["missingToolchain"] = run["missingToolchain"].clone();
        check["model"] = env["model"].clone();
        check["harness"] = env["harness"].clone();
        check["checkedAt"] = run["finishedAt"].clone();
        return check;
    }
    check["coverageReason"] = json!({"runsSeen": runs.len(), "runsRejected": runs.len(), "reasons": rejected, "sources": sources});
    if let Some(commit) = older {
        // Re-check just that revision before using its *labels* for a dimmed history.
        // Never carry its verdict, outputs or links forward onto this revision.
        let prior = verdict_check(runs, checkout, commit, scope);
        if let Some(reports) = prior["verdictPayload"]["reports"].as_array() {
            let labels = studio_core::verdict::checks(reports)
                .into_iter()
                .filter(|c| c["explanation"].is_string())
                .map(|c| {
                    json!({
                        "name":c["name"], "displayName":c["explanation"],
                        "state":c["state"], "obligationState":c["obligationState"],
                        "mandatory":c["mandatory"], "decision":c["decision"],
                        "contractHash":c["contractHash"], "verdictId":c["verdictId"],
                        "requirementId": c["contractHash"].as_str().zip(prior["verdictRevision"].as_str()).zip(c["name"].as_str()).map(|((contract,revision),id)| studio_core::verdict::requirement_id(contract,revision,id)).map(Value::String).unwrap_or_else(|| c["requirementId"].clone()),
                        "explanation":c["explanation"], "reportOnly":true,
                        "verdictRevision":prior["verdictRevision"], "verdictFreeze":prior["verdictFreeze"]
                    })
                })
                .collect();
            check["previousObligations"] = Value::Array(labels);
        }
        check["previousDecision"] = prior["state"].clone();
        check["verdictStatus"] = json!("stale_head");
        check["previousHead"] = json!(commit);
    }
    check
}

fn checkout<'a>(change: &'a Change, repositories: &Value, paths: &'a Value) -> Option<&'a str> {
    paths
        .get(&change.repository_id)
        .and_then(Value::as_str)
        .or_else(|| {
            // Older single-repository bindings predate recorded checkout paths.
            (repositories.as_array()?.len() == 1)
                .then(|| change.repository.rsplit('/').next())
                .flatten()
        })
}

async fn attach_verdict(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    change: &mut Change,
) -> AppResult<()> {
    if change.provider != "our_git" {
        return Ok(());
    }
    let mode = project_verdict_mode(state, project).await?;
    if mode == "off" {
        return Ok(());
    }
    let Some(thread) = change.thread_id else {
        return Ok(());
    };
    let binding: Option<(Value, Value)> = sqlx::query_as(
        "SELECT repositories,checkout_paths FROM thread_source_bindings WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let checkout = binding
        .as_ref()
        .and_then(|(repositories, paths)| checkout(change, repositories, paths));
    let runs: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('command',command,'exitCode',exit_code,'missingToolchain',missing_toolchain,'revisions',revisions,'environment',environment,'outputTail',output_tail,'finishedAt',finished_at) FROM team_validation_runs WHERE thread_id=$1 AND command->>1='run' AND (command->>0='oss-verdict' OR command->>0 LIKE '%/oss-verdict') ORDER BY recorded_at DESC,operation_id DESC")
        .bind(thread).fetch_all(&state.pool).await?;
    let bound: Option<Value> =
        sqlx::query_scalar("SELECT scope_binding FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?
            .flatten();
    let bound = bound.unwrap_or(Value::Null);
    let scope = bound["scope"]["contentSha256"]
        .as_str()
        .filter(|pin| !pin.is_empty());
    let first = change.checks.len();
    let (tasks, suites): (Vec<_>, Vec<_>) = runs
        .into_iter()
        .partition(|r| r["command"][2] == "--contract");
    let checkout = checkout.unwrap_or("");
    // Keep repository failures visible alongside the task's obligations.
    let mut task = verdict_check(&tasks, checkout, &change.head_sha, scope);
    task["name"] = json!("Task verdict");
    if let Ok(ChangeId::Submission(submission)) = ChangeId::parse(&change.id) {
        let job: Option<(Option<String>,)> = sqlx::query_as("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1 AND desired_head=$2 AND ($3::text IS NULL OR freeze_id=$3)")
            .bind(submission).bind(&change.head_sha).bind(scope.map(|pin| format!("scope-freeze:{pin}")))
            .fetch_optional(&state.pool).await?;
        if let Some((failure,)) = job {
            verdict_refresh::apply_job(&mut task, failure.as_deref());
        }
    }
    let mut suite = verdict_check(&suites, checkout, &change.head_sha, scope);
    if task.get("verdictStatus").is_none() && suite.get("verdictStatus").is_none() {
        let all: Vec<_> = tasks.iter().chain(&suites).cloned().collect();
        suite = verdict_check(&all, checkout, &change.head_sha, scope);
    }
    suite["name"] = json!("Project verdict");
    let has_task = task.get("verdictStatus").is_some();
    if !has_task
        && bound["verdictContract"]["obligations"].is_array()
        && !checkout.is_empty()
        && let Some(pin) = scope.filter(|pin| !pin.is_empty())
    {
        let freeze: Option<Value> = sqlx::query_scalar(
            "SELECT environment FROM team_validation_runs
              WHERE thread_id=$1 AND operation_id=$2 AND command->>1='freeze'
                AND exit_code=0 AND environment->'verdictTrusted'='true'::jsonb",
        )
        .bind(thread)
        .bind(format!("scope-freeze:{pin}"))
        .fetch_optional(&state.pool)
        .await?;
        if let Some(receipt) = freeze {
            let mut pending = verdict_sources::pending(&bound, &receipt, checkout, mode);
            for row in &mut pending {
                row["coverageReason"] = task["coverageReason"].clone();
            }
            change.checks.extend(pending);
        }
    }
    if has_task {
        append_verdict(org, project, thread, change, mode, task);
    }
    if change.checks.len() == first
        || (suite.get("verdictStatus").is_some() && suite["verdictStatus"] != "no_contract")
    {
        append_verdict(org, project, thread, change, mode, suite);
    }
    verdict_sources::attach(
        state,
        actor,
        org,
        project,
        &bound,
        &mut change.checks[first..],
    )
    .await
}

/// Whether the project enforces Verdict and the recorded Verdict of submission `id` does not
/// allow `head` to merge, as its review shows it. A submission now at another head has no
/// Verdict for `head`.
pub(super) async fn verdict_blocks_merge(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    head: &str,
) -> AppResult<bool> {
    if project_verdict_mode(state, project).await? != "enforce" {
        return Ok(false);
    }
    let mut change = our_git::submission(state, org, project, id, false).await?;
    if change.head_sha != head {
        return Ok(true);
    }
    attach_verdict(state, actor, org, project, &mut change).await?;
    let verdict =
        verdict_sources::project_status(state, actor, org, project, &change, "release").await;
    Ok(verdict.is_none_or(|verdict| verdict["merge"]["allowed"] == false))
}

fn append_verdict(
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    change: &mut Change,
    mode: &str,
    mut check: Value,
) {
    check["verdictMode"] = json!(mode);
    let reports = check["verdictPayload"]["reports"].as_array();
    if let Some(reports) = reports.filter(|reports| !reports.is_empty()) {
        let mut checks = studio_core::verdict::checks(reports);
        if (check["verdictStatus"].is_null() || check["verdictStatus"] == "insufficient_evidence")
            && let Some(base) = change.base_sha.as_deref()
            && let Some(comparison) = studio_core::verdict::comparison(
                &check["verdictPayload"]["behavior"],
                base,
                &change.head_sha,
            )
            && let Some(first) = checks.first_mut()
        {
            first["behavior"] = comparison;
        }
        for obligation in &mut checks {
            for key in [
                "verdictSource",
                "verdictScope",
                "verdictRevision",
                "verdictFreeze",
            ] {
                if let Some(value) = check.get(key) {
                    obligation[key] = value.clone();
                }
            }
            obligation["resultKind"] = check["name"].clone();
            if let (Some(contract), Some(revision), Some(id)) = (
                obligation["contractHash"].as_str(),
                obligation["verdictRevision"].as_str(),
                obligation["name"].as_str(),
            ) {
                obligation["requirementId"] =
                    json!(studio_core::verdict::requirement_id(contract, revision, id));
            }
            obligation["displayName"] = obligation["explanation"].clone();
            obligation["model"] = check["model"].clone();
            obligation["harness"] = check["harness"].clone();
            obligation["threadId"] = json!(thread);
            obligation["verdictMode"] = json!(mode);
            obligation["checkedAt"] = check["checkedAt"].clone();
            if obligation["state"] == "pending"
                && obligation["evidence"].as_array().is_some_and(|items| {
                    items
                        .iter()
                        .any(|e| e["observation"]["reason_code"] == "evidence_unavailable")
                })
            {
                obligation["verdictStatus"] = json!("insufficient_evidence");
            }
        }
        let id: String = url::form_urlencoded::byte_serialize(change.id.as_bytes()).collect();
        let detail =
            format!("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes/{id}");
        studio_core::verdict::link_evidence(&mut checks, &detail, change.checks.len());
        change.checks.extend(checks);
    } else {
        change.checks.push(check);
    }
}

/// Whether `actor` may see change `id` of `project`, as its detail requires. Media attached
/// to a change is served on this answer. An unknown or malformed id is not readable.
pub(crate) async fn readable(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &str,
) -> AppResult<bool> {
    let Ok(id) = ChangeId::parse(id) else {
        return Ok(false);
    };
    match require_change(state, actor, org, project, &id).await {
        Ok(_) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// The project of this organization that change `id` belongs to, when `actor` may read it
/// there: a link that names the wrong project still finds its change. Says nothing of a change
/// the member cannot read, nor of a pull request, which no single project owns.
pub(crate) async fn owning_project(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: &str,
) -> AppResult<Option<Uuid>> {
    let Ok(parsed) = ChangeId::parse(id) else {
        return Ok(None);
    };
    let project: Option<Uuid> = match parsed {
        ChangeId::Github(..) => None,
        ChangeId::Thread(thread, _) => sqlx::query_scalar(
            "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread'",
        )
        .bind(thread)
        .bind(org)
        .fetch_optional(&state.pool)
        .await?,
        ChangeId::Submission(submission) => sqlx::query_scalar(
            "SELECT s.project_id FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND p.org_id=$2",
        )
        .bind(submission)
        .bind(org)
        .fetch_optional(&state.pool)
        .await?,
        ChangeId::Revision(revision) => sqlx::query_scalar(
            "SELECT s.project_id FROM source_merged_revisions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND p.org_id=$2",
        )
        .bind(revision)
        .bind(org)
        .fetch_optional(&state.pool)
        .await?,
    };
    match project {
        Some(project) if readable(state, actor, org, project, id).await? => Ok(Some(project)),
        _ => Ok(None),
    }
}

/// `GET .../organizations/{org}/releases/changes/{id}/project`: where a change link that
/// named the wrong project should go. Not found unless the member may read the change.
pub(super) async fn project_of(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, id)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let project = owning_project(&state, user.user_id, org, &id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(json!({"projectId": project})))
}

/// Which of `change_ids` `actor` may read in `project`, checking project permissions once
/// and resolving submission repositories in a single query instead of per-change N+1 checks.
pub(crate) async fn readable_batch(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    change_ids: &[String],
) -> AppResult<std::collections::BTreeSet<String>> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut allowed = BTreeSet::new();
    if change_ids.is_empty() {
        return Ok(allowed);
    }
    let permissions = match authorize(state, actor, org, project).await {
        Ok(permissions) => permissions,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(allowed),
        Err(error) => return Err(error),
    };
    let mut submissions: Vec<(Uuid, &str)> = Vec::new();
    let mut github_changes: Vec<(i64, &str)> = Vec::new();
    let mut fallback: Vec<&str> = Vec::new();
    for raw in change_ids {
        let Ok(parsed) = ChangeId::parse(raw) else {
            continue;
        };
        match parsed {
            ChangeId::Github(repo_id, _) => {
                if permissions.github {
                    allowed.insert(raw.clone());
                } else if permissions.read {
                    github_changes.push((repo_id, raw.as_str()));
                }
            }
            ChangeId::Submission(id) => {
                if permissions.allows("our_git") {
                    submissions.push((id, raw.as_str()));
                }
            }
            ChangeId::Thread(..) | ChangeId::Revision(..) => {
                fallback.push(raw.as_str());
            }
        }
    }
    if !github_changes.is_empty() {
        let mut github_allowed: BTreeMap<i64, bool> = BTreeMap::new();
        for (repo_id, raw) in github_changes {
            let ok = if let Some(&cached) = github_allowed.get(&repo_id) {
                cached
            } else {
                let ok = match external_access(
                    state,
                    actor,
                    org,
                    project,
                    permissions,
                    external::Host::Github,
                    &repo_id.to_string(),
                    false,
                )
                .await
                {
                    Ok(_) => true,
                    Err(AppError::Forbidden | AppError::NotFound) => false,
                    Err(error) => return Err(error),
                };
                github_allowed.insert(repo_id, ok);
                ok
            };
            if ok {
                allowed.insert(raw.to_owned());
            }
        }
    }
    if !submissions.is_empty() {
        let ids: Vec<Uuid> = submissions.iter().map(|(id, _)| *id).collect();
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT id,repository_id FROM source_submissions WHERE id=ANY($1) AND project_id=$2",
        )
        .bind(&ids)
        .bind(project)
        .fetch_all(&state.pool)
        .await?;
        let repo_by_sub: BTreeMap<Uuid, Uuid> = rows.into_iter().collect();
        let mut repo_allowed: BTreeMap<Uuid, bool> = BTreeMap::new();
        for (sub_id, raw) in submissions {
            let Some(&repo_id) = repo_by_sub.get(&sub_id) else {
                continue;
            };
            let ok = if permissions.archived {
                true
            } else if let Some(&cached) = repo_allowed.get(&repo_id) {
                cached
            } else {
                let ok = match super::require_our_git_access(
                    state, actor, org, project, repo_id, "git_read",
                )
                .await
                {
                    Ok(()) => true,
                    Err(AppError::Forbidden | AppError::NotFound) => false,
                    Err(error) => return Err(error),
                };
                repo_allowed.insert(repo_id, ok);
                ok
            };
            if ok {
                allowed.insert(raw.to_owned());
            }
        }
    }
    for raw in fallback {
        if readable(state, actor, org, project, raw).await? {
            allowed.insert(raw.to_owned());
        }
    }
    Ok(allowed)
}

async fn require_change(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &ChangeId,
) -> AppResult<Permissions> {
    let permissions = authorize(state, actor, org, project).await?;
    let (provider, repository): (String, Option<String>) = match id {
        ChangeId::Github(repository, _) => {
            return external_access(
                state,
                actor,
                org,
                project,
                permissions,
                external::Host::Github,
                &repository.to_string(),
                false,
            )
            .await;
        }
        ChangeId::Thread(thread, repository) => {
            if !permissions.read {
                return Err(AppError::Forbidden);
            }
            let binding = submissions::recorded_repository(state, org, project, *thread, *repository).await?;
            ("our_git".into(), Some(binding.repository_id))
        }
        ChangeId::Submission(id) => (
            "our_git".into(),
            sqlx::query_scalar("SELECT repository_id::text FROM source_submissions WHERE id=$1 AND project_id=$2")
                .bind(id).bind(project).fetch_optional(&state.pool).await?,
        ),
        ChangeId::Revision(id) => sqlx::query_as(
            "SELECT s.provider,s.repository_id FROM source_merged_revisions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3",
        ).bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?,
    };
    if provider == "github" {
        let repository = repository.ok_or(AppError::NotFound)?;
        return external_access(
            state,
            actor,
            org,
            project,
            permissions,
            external::Host::Github,
            &repository,
            false,
        )
        .await;
    }
    if !permissions.allows(&provider) {
        return Err(AppError::Forbidden);
    }
    if provider == "our_git" {
        let repository = repository
            .ok_or(AppError::NotFound)?
            .parse()
            .map_err(|_| AppError::NotFound)?;
        return repository_permissions(state, actor, org, project, repository, permissions).await;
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
        ChangeId::Thread(thread, repository) => {
            our_git::thread(state, org, project, thread, repository, detail).await
        }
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
    /// What a thread change is raised with, as the member worded it (`submissions::Input`).
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

pub(super) async fn review(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, String)>,
    Json(input): Json<ReviewInput>,
) -> AppResult<Json<Change>> {
    let result = review_as(&state, user.user_id, org, project, &id, input).await;
    cache::invalidate_project(project);
    result.map(Json)
}

/// Request checks on the current review head without restarting the coding session.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RefreshInput {
    head_sha: String,
}

pub(super) async fn refresh_verdict(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, raw_id)): Path<(Uuid, Uuid, String)>,
    Json(input): Json<RefreshInput>,
) -> AppResult<Json<Value>> {
    let change = ChangeId::parse(&raw_id)?;
    let access = require_change(&state, user.user_id, org, project, &change).await?;
    if access.archived {
        return Err(AppError::Forbidden);
    }
    let ChangeId::Submission(submission) = change else {
        return Err(AppError::Conflict(
            "Only a pending review can be checked again.".into(),
        ));
    };
    let mut tx = state.pool.begin().await?;
    let row: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT thread_id,head_sha,state FROM source_submissions WHERE id=$1 AND project_id=$2 FOR UPDATE",
    ).bind(submission).bind(project).fetch_optional(&mut *tx).await?;
    let (thread, head, status) = row.ok_or(AppError::NotFound)?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, thread, "execute")
        .await?;
    // Completed work takes no message, but Studio can start it again for a conflict with its
    // base just after this read. A message then being sent holds the environment and needs the
    // organization row held here, so the wait for the environment is bounded.
    crate::team_work::bound_waits(&mut tx).await?;
    if status != "pending" {
        return Err(AppError::Conflict(
            "This change is no longer in review.".into(),
        ));
    }
    if head != input.head_sha {
        return Err(AppError::Conflict(
            "The change has a newer revision. Refresh and try again.".into(),
        ));
    }
    let queued = verdict_refresh::queue_current(&mut tx, submission, true)
        .await
        .map_err(|error| crate::team_work::busy(error.into()))?;
    // Also when the check cannot run: the change then shows why.
    tx.commit().await?;
    match queued {
        verdict_refresh::Queued::Waits => Ok(Json(json!({"headSha":head,"queued":true}))),
        verdict_refresh::Queued::NoSandbox => {
            Err(AppError::Conflict(verdict_refresh::NO_SANDBOX.into()))
        }
        // A person's own request never rests.
        verdict_refresh::Queued::Refused | verdict_refresh::Queued::Rests => Err(AppError::Conflict("Verdict cannot run: the original trusted contract or an enabled Verdict setting is unavailable.".into())),
    }
}

/// Review one change at its exact revision as `actor`. A live thread change is submitted
/// (frozen) for approval; any other change is only checked against its current head. A
/// thread its base branch has moved past is accepted as it is: Studio brings it up to date
/// (it merges the base, or asks the thread to resolve conflicts) before it can be approved.
async fn review_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &str,
    input: ReviewInput,
) -> AppResult<Change> {
    let id = ChangeId::parse(id)?;
    let access = require_change(state, actor, org, project, &id).await?;
    if access.archived {
        return Err(AppError::Forbidden);
    }
    match id {
        ChangeId::Thread(thread, repository_id) => {
            let submitted = submissions::submit_as(
                state,
                actor,
                org,
                project,
                submissions::Input {
                    operation_id: input.operation_id,
                    thread_id: thread,
                    repository_id,
                    head_sha: input.head_sha,
                    title: input.title,
                    description: input.description,
                },
            )
            .await?;
            let submission_id = submitted["id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .unwrap_or(input.operation_id);
            let change = our_git::submission(state, org, project, submission_id, true).await?;
            let current = require_change(
                state,
                actor,
                org,
                project,
                &ChangeId::Submission(submission_id),
            )
            .await?;
            Ok(current.apply(change))
        }
        id => {
            let change = load(state, org, project, id, true).await?;
            if change.head_sha != input.head_sha {
                return Err(stale());
            }
            let current =
                require_change(state, actor, org, project, &ChangeId::parse(&change.id)?).await?;
            Ok(current.apply(change))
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
    let result = approve_as(&state, user.user_id, org, project, &id, input).await;
    cache::invalidate_project(project);
    result.map(Json)
}

/// Approve one change at its exact revision as `actor`: a submission that is still current,
/// or a GitHub pull request.
async fn approve_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &str,
    input: ApprovalInput,
) -> AppResult<Change> {
    let id = ChangeId::parse(id)?;
    if let ChangeId::Github(repository, number) = id {
        let permissions = authorize(state, actor, org, project).await?;
        let access = external_access(
            state,
            actor,
            org,
            project,
            permissions,
            external::Host::Github,
            &repository.to_string(),
            true,
        )
        .await?;
        if access.archived || !access.merge {
            return Err(AppError::Forbidden);
        }
        let change = github::approve(state, actor, org, project, repository, number, input).await?;
        cache::invalidate_project(project);
        if change.state == "merged"
            && let Some(url) = &change.url
        {
            crate::team_work::touch_linking(state, project, url).await?;
        }
        return Ok(change);
    }
    let access = require_change(state, actor, org, project, &id).await?;
    if access.archived {
        return Err(AppError::Forbidden);
    }
    match id {
        ChangeId::Submission(id) => {
            let current = our_git::submission(state, org, project, id, true).await?;
            // A raised change follows its branch, so the head this approval names may be one
            // it has moved past: refuse it with the head to approve now.
            if our_git::raised(&current) && current.head_sha != input.head_sha {
                return Err(crate::source::follow::moved_on(
                    id,
                    &current.branch,
                    &current.head_sha,
                ));
            }
            // A member's raised branch whose base moved is held, not refused: Studio records
            // the hold and never writes to the branch (decision ee25dd77, rule 3.5).
            if current.state == "held" && our_git::raised(&current) {
                submissions::hold_raised(state, org, project, id, &[]).await?;
                let change = our_git::submission(state, org, project, id, true).await?;
                let current =
                    require_change(state, actor, org, project, &ChangeId::Submission(id)).await?;
                return Ok(current.apply(change));
            }
            if current.state == "pending" && !current.can_approve {
                return Err(stale());
            }
            submissions::approve_as(
                state,
                actor,
                org,
                project,
                id,
                submissions::Approval {
                    head_sha: input.head_sha,
                },
            )
            .await?;
            let change = our_git::submission(state, org, project, id, true).await?;
            let current =
                require_change(state, actor, org, project, &ChangeId::Submission(id)).await?;
            Ok(current.apply(change))
        }
        ChangeId::Github(..) => unreachable!(),
        ChangeId::Thread(..) => Err(AppError::Conflict(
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

/// The changed files a thread's change lists; `fileCount` counts them all.
const LISTED_FILES: usize = 50;

/// A thread's change as its status shows it, and the address of its pull request when it
/// is one on GitHub.
pub(crate) struct ThreadChange {
    pub(crate) summary: Value,
    pub(crate) pull_request: Option<String>,
}

/// The changes made by this thread, on the member's current Source permissions, and the
/// addresses of the pull requests on its own delivery branch. Only a member who administers
/// the organization reads a change on GitHub, which carries its address; any other member
/// gets the address alone, which the thread's progress already shows its readers when its
/// agent writes it down. One reading of the member's permissions decides which, so no pull
/// request comes back as both. The caller checks that the member reads the thread.
pub(crate) async fn thread_changes(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    pull_requests: &[String],
) -> AppResult<(AppResult<Vec<ThreadChange>>, AppResult<Vec<String>>)> {
    let member = crate::member_state(state).await?;
    let permissions = authorize(&member, actor, org, project).await;
    // Without an answer, or for a project that is gone, no address is looked up, unless the
    // member holds no permission there: `authorize` refuses that first.
    let addressed = matches!(
        permissions,
        Ok(Permissions { github: false, .. }) | Err(AppError::Forbidden)
    );
    let addresses = async {
        match addressed {
            true => github::thread_pull_requests(&member, org, project, thread).await,
            false => Ok(Vec::new()),
        }
    };
    let changes = read_changes(
        &member,
        actor,
        org,
        project,
        thread,
        pull_requests,
        permissions,
    );
    let (changes, mut addresses) = tokio::join!(changes, addresses);
    if let (Ok(visible), Ok(urls)) = (&changes, &mut addresses) {
        let shown: std::collections::HashSet<&str> = visible
            .iter()
            .filter_map(|change| change.pull_request.as_deref())
            .collect();
        urls.retain(|url| !shown.contains(url.as_str()));
    }
    Ok((changes, addresses))
}

/// The changes made by this thread on `permissions`: none for an Our Git repository while the
/// thread still works with nothing submitted there, which never reads Git.
async fn read_changes(
    member: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    pull_requests: &[String],
    permissions: AppResult<Permissions>,
) -> AppResult<Vec<ThreadChange>> {
    use futures::{StreamExt, stream};

    let permissions = match permissions {
        Ok(permissions) => permissions,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut results = Vec::new();
    if permissions.read {
        let repositories = submissions::repositories(member, org, project, thread).await?;
        results.extend(
            stream::iter(repositories)
                .map(|binding| async move {
                    let repository = binding
                        .repository_id
                        .parse()
                        .map_err(|_| AppError::NotFound)?;
                    if !permissions.archived {
                        super::require_our_git_access(
                            member, actor, org, project, repository, "git_read",
                        )
                        .await?;
                    }
                    our_git_change(member, org, project, thread, repository).await
                })
                .buffered(4)
                .collect::<Vec<_>>()
                .await,
        );
        // Changes members raised on this thread from their own branches: the latest of each.
        let raised: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT DISTINCT ON (repository_id,source_branch) id,repository_id FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND source_branch IS NOT NULL ORDER BY repository_id,source_branch,created_at DESC,id DESC")
            .bind(thread).bind(project).fetch_all(&member.pool).await?;
        results.extend(
            stream::iter(raised)
                .map(|(id, repository)| async move {
                    if !permissions.archived {
                        super::require_our_git_access(
                            member, actor, org, project, repository, "git_read",
                        )
                        .await?;
                    }
                    our_git::status::submission_status(member, org, project, id)
                        .await
                        .map(Some)
                })
                .buffered(4)
                .collect::<Vec<_>>()
                .await,
        );
    }
    if permissions.github || permissions.read {
        let allowed = reachable_github_repos(member, actor, org, project, permissions).await?;
        results.extend(
            github::thread_changes(
                member,
                org,
                project,
                thread,
                pull_requests,
                allowed.as_ref(),
            )
            .await?
            .into_iter()
            .map(|result| result.map(Some)),
        );
    }
    let changes = gather(thread, results, "A repository change could not be read")?;
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let permissions = authorize(member, actor, org, project).await?;
    let name: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project)
        .bind(org)
        .fetch_one(&member.pool)
        .await?;
    let name_ref = &name;
    let visible = stream::iter(changes)
        .map(move |change| async move {
            match visible_change(member, actor, org, project, &change, permissions).await {
                Ok(access) => {
                    let mut change = access.apply(change);
                    let pull_request = change.url.clone().filter(|_| change.provider == "github");
                    // The summary never carries raw logs, patches or unrelated validation runs.
                    let verdict = match attach_verdict(member, actor, org, project, &mut change)
                        .await
                    {
                        Ok(()) => {
                            verdict_sources::project_status(
                                member, actor, org, project, &change, "thread",
                            )
                            .await
                        }
                        Err(error) => {
                            tracing::warn!(%thread,%error,"The thread's verdict could not be read");
                            None
                        }
                    };
                    change.evidence_check = evidence_of(member, &change).await;
                    let mut summary = summary(change, access, name_ref);
                    if let Some(verdict) = verdict {
                        summary["verdict"] = verdict;
                    }
                    Ok(Some(ThreadChange {
                        pull_request,
                        summary,
                    }))
                }
                Err(AppError::Forbidden | AppError::NotFound) => Ok(None),
                Err(error) => Err(error),
            }
        })
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .flatten()
        .collect();
    Ok(visible)
}

/// What each repository's read found. A repository that is gone or forbidden finds nothing;
/// another failure is logged as `unread`, and the first one fails the read only when no
/// repository found anything.
fn gather<T>(
    thread: Uuid,
    results: impl IntoIterator<Item = AppResult<impl IntoIterator<Item = T>>>,
    unread: &str,
) -> AppResult<Vec<T>> {
    let mut found = Vec::new();
    let mut failure = None;
    for result in results {
        match result {
            Ok(items) => found.extend(items),
            Err(AppError::NotFound | AppError::Forbidden) => {}
            Err(error) => {
                tracing::warn!(%thread, %error, "{unread}");
                failure.get_or_insert(error);
            }
        }
    }
    match failure {
        Some(error) if found.is_empty() => Err(error),
        _ => Ok(found),
    }
}

#[cfg(test)]
pub(crate) async fn thread_change(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    pull_request: Option<&str>,
) -> AppResult<Option<Value>> {
    let pull_requests: Vec<_> = pull_request.into_iter().map(str::to_owned).collect();
    Ok(
        thread_changes(state, actor, org, project, thread, &pull_requests)
            .await?
            .0?
            .pop()
            .map(|change| change.summary),
    )
}

/// An Our Git thread's change: its latest submission while that is current (pending at the
/// branch's head, approved, or held while Studio brings its thread up to date), otherwise
/// the live branch unless a merged submission says more.
async fn our_git_change(
    member: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
) -> AppResult<Option<Change>> {
    // Work whose sandbox the owner gave up on is not mid-turn: its branch is read.
    let (work, latest): (Option<String>, Option<Uuid>) = sqlx::query_as(&format!("SELECT (SELECT CASE WHEN {} THEN 'stalled' ELSE state END FROM team_work WHERE thread_id=$1),(SELECT id FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch IS NULL ORDER BY created_at DESC,id DESC LIMIT 1)", crate::team_work::minion::given_up_sql("$1")))
        .bind(thread).bind(project).bind(repository).fetch_one(&member.pool).await?;
    // Still working with nothing submitted in this repository: its branch is mid-turn, so Git isn't read.
    if latest.is_none() && matches!(work.as_deref(), Some("queued" | "running" | "waiting")) {
        return Ok(None);
    }
    // The status reads skip the patch and download a branch only for counts not read before
    // (`our_git_status.rs`); the thread view polls this.
    let submission = match latest {
        Some(id) => Some(our_git::status::submission_status(member, org, project, id).await?),
        None => None,
    };
    Ok(match submission {
        Some(submission)
            if matches!(submission.state.as_str(), "approved" | "held")
                || (submission.state == "pending" && submission.blockers.is_empty()) =>
        {
            Some(submission)
        }
        // A merged submission whose thread branch has not moved since stands for the thread:
        // its live branch would read as merged too.
        Some(submission)
            if submission.state == "merged"
                && !our_git::status::moved_past(
                    member,
                    org,
                    project,
                    thread,
                    repository,
                    &submission.head_sha,
                )
                .await? =>
        {
            Some(submission)
        }
        // A pending submission here is stale: the live branch moved past it.
        submission => {
            let live = match our_git::status::thread_status(
                member, org, project, thread, repository,
            )
            .await
            {
                Ok(live) => Some(live),
                Err(AppError::NotFound | AppError::Forbidden) => None,
                Err(error) => return Err(error),
            };
            // A live branch whose own changes are empty has nothing to offer: its work is
            // already on the base, however it got there.
            let live = live.filter(|live| {
                live.state != "available"
                    || live.files.as_ref().is_none_or(|files| !files.is_empty())
            });
            match (live, submission) {
                // The Git host may keep a rejected branch: its head stays rejected.
                (Some(live), Some(submission))
                    if submission.state == "rejected" && live.head_sha == submission.head_sha =>
                {
                    Some(submission)
                }
                (Some(live), None) => Some(live),
                (Some(live), Some(submission))
                    if live.state == "available" || submission.state == "pending" =>
                {
                    Some(live)
                }
                (_, submission) => submission,
            }
        }
    })
}

/// A change as a thread's status carries it: its identity, state and what the member may
/// do, with per-file line counts in place of the diff. A GitHub pull request has no submit
/// step; approving it takes `git_merge` and write access to the repository on GitHub, or
/// `manage_org`.
fn summary(change: Change, permissions: Permissions, project: &str) -> Value {
    let files = change.files.unwrap_or_default();
    let total = |key: &str| {
        files
            .iter()
            .filter_map(|file| file[key].as_u64())
            .sum::<u64>()
    };
    let listed: Vec<Value> = files
        .iter()
        .take(LISTED_FILES)
        .map(|file| json!({"path": file["path"], "additions": file["additions"], "deletions": file["deletions"]}))
        .collect();
    let access = if permissions.archived {
        json!({"review": false, "approve": false})
    } else if change.provider == "github" {
        json!({"review": false, "approve": permissions.merge})
    } else {
        json!({"review": permissions.write, "approve": permissions.merge})
    };
    let mut out = json!({
        "id": change.id, "provider": change.provider, "state": change.state,
        "title": change.title, "threadTitle": change.thread_title,
        "description": change.description, "repositoryId": change.repository_id,
        "repository": change.repository, "branch": change.branch,
        "baseBranch": change.base_branch, "headSha": change.head_sha,
        "baseSha": change.base_sha, "mergeSha": change.merge_sha, "blockers": change.blockers,
        "canReview": change.can_review, "canApprove": change.can_approve, "access": access,
        "latestChangeId": change.latest_change_id, "heldReason": change.held_reason,
        "previousHeads": change.previous_heads, "files": listed, "fileCount": files.len(),
        "additions": total("additions"), "deletions": total("deletions"),
        "project": project,
    });
    if let Some(reason) = change.reason {
        out["reason"] = json!(reason);
    }
    if let Some(url) = change.url {
        out["url"] = json!(url);
    }
    if let Some(wait) = change.checks_wait {
        out["checksWait"] = json!(wait);
    }
    // The evidence check is recomputed from what the change holds on every read, so each
    // thread event carries the current head's check. `headSha` only records the head it was read at.
    if let Some(check) = change.evidence_check {
        out["evidenceCheck"] =
            json!({"state": check["state"], "label": check["label"], "headSha": change.head_sha});
    }
    out
}

/// The project's changes as `actor` sees them on their own policy: open and recent changes
/// with what the member may do to each, without files or patches. A non-empty `states` keeps
/// only changes in one of those states, and `limit` keeps the first that many.
pub(crate) async fn changes_for_actor(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    states: &[String],
    limit: Option<usize>,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let (changes, errors) = list_as(&member, actor, org, project, false).await?;
    let changes: Vec<Change> = changes
        .into_iter()
        .filter(|change| states.is_empty() || states.contains(&change.state))
        .take(limit.unwrap_or(usize::MAX))
        .map(|change| Change {
            files: None,
            diff: None,
            ..change
        })
        .collect();
    Ok(json!({"changes": changes, "errors": errors}))
}

/// The project's changes as the grant's member sees them from their agent, on their own
/// policy: open and recent changes with what the member may do to each, without files or
/// patches. A non-empty `states` keeps only changes in one of those states, and `limit`
/// keeps the first that many.
pub(crate) async fn changes_as_member(
    state: &AppState,
    grant: &Grant,
    states: &[String],
    limit: Option<usize>,
    open_files: Option<&str>,
) -> AppResult<Value> {
    if let Some(repository) = open_files {
        let member = crate::member_state(state).await?;
        return github::open_files(&member, grant, repository, states, limit).await;
    }
    changes_for_actor(
        state,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        states,
        limit,
    )
    .await
}

/// One change as `actor` sees it on their own policy, with its files and patch.
pub(crate) async fn change_for_actor(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    change: &str,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let change = detail_as(&member, actor, org, project, change).await?;
    let verdict =
        verdict_sources::project_status(&member, actor, org, project, &change, "release").await;
    let mut value = serde_json::to_value(change).map_err(|error| anyhow::anyhow!(error))?;
    if let Some(verdict) = verdict {
        value["verdict"] = verdict;
    }
    Ok(value)
}

/// One change as the grant's member sees it from their agent, on their own policy, with its
/// files and patch.
pub(crate) async fn change_as_member(
    state: &AppState,
    grant: &Grant,
    change: &str,
) -> AppResult<Value> {
    change_for_actor(
        state,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        change,
    )
    .await
}

/// The submission a thread's head names: the same thread, repository and head always give
/// the same operation, and a head pushed since gives another.
fn head_operation(thread: Uuid, repository: Option<&str>, head_sha: &str) -> Uuid {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [
        "thread-head-submission",
        &thread.to_string(),
        repository.unwrap_or_default(),
        &head_sha.to_ascii_lowercase(),
    ] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hash.finalize()[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadSubmission {
    head_sha: String,
    repository_id: Option<String>,
    operation_id: Option<Uuid>,
    /// The change's own title and short description, from the delivery's report
    /// (studio-agent-api level 17). Left out, the change keeps what it has.
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    /// The delivery's screenshots and media on the thread, shown on the change as its evidence.
    #[serde(default)]
    media_ids: Vec<Uuid>,
    /// GitHub delivery branch (`system/<8-char thread id>-<slug>`), base branch, existing PR URL,
    /// and pre-open evidence deferral flag.
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    base_branch: Option<String>,
    #[serde(default)]
    pull_request: Option<String>,
    #[serde(default)]
    defer_if_short_of_evidence: bool,
    // The intelligence relay inserts this field; team_work verifies it before dispatch.
    #[serde(rename = "_minionBinding")]
    _minion_binding: Option<Uuid>,
}

/// The title and description of the thread's change in review when an earlier delivery already
/// reported it: a later one updates that change, so its own words don't replace them.
async fn in_review(
    state: &AppState,
    project: Uuid,
    thread: Uuid,
    repository: Option<Uuid>,
) -> AppResult<Option<(Option<String>, Option<String>)>> {
    type Row = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let mut conn = state.pool.acquire().await?;
    if !crate::team_work::completion::delivered_before(&mut conn, thread).await? {
        return Ok(None);
    }
    let row: Option<Row> = sqlx::query_as(&format!("SELECT {},s.description FROM source_submissions s WHERE s.thread_id=$1 AND s.project_id=$2 AND ($3::uuid IS NULL OR s.repository_id=$3) AND s.source_branch IS NULL AND (s.state IN ('pending','held') OR (s.state='approved' AND s.merge_sha IS NULL)) ORDER BY s.created_at DESC,s.id DESC LIMIT 1", super::change_title::PARTS))
        .bind(thread)
        .bind(project)
        .bind(repository)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|(subject, from, delivered, description)| {
        let title = super::change_title::own_title(
            subject.as_deref(),
            from.as_deref(),
            delivered.as_deref(),
        );
        (title, description)
    }))
}

/// A delivery thread's own pushed head, submitted for review from its sandbox. The change is
/// always the calling thread's (it names no other), the actor is the thread's own owner
/// with their `git_write` check, and only the thread's running generation may ask. Without
/// an `operationId` the submission is named by the thread, repository and head, so a retry
/// replays it. A new head moves the thread's open change to it, with no approval kept, and is a
/// new submission once that change is merging, merged or rejected.
pub(crate) async fn submit_thread_head(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    generation: i64,
    thread: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let input: ThreadSubmission = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Provide the exact thread commit.".into()))?;
    let project = context.project_id.ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    super::bindings::require_live_generation(&mut tx, thread, generation, project).await?;
    tx.commit().await?;
    let provider = match input.repository_id.as_deref() {
        Some(repo_id) => super::project_sources(&state.pool, project)
            .await?
            .into_iter()
            .find(|source| source.binding.repository_id == repo_id)
            .map(|source| source.binding.provider),
        None => None,
    };
    if provider == Some(super::Provider::Github) {
        let repo_id = input
            .repository_id
            .as_deref()
            .ok_or_else(|| AppError::Invalid("Provide the repository id.".into()))?;
        let branch = input
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| AppError::Invalid("Provide the delivery branch name.".into()))?;
        if !crate::team_work::delivery_branch(branch, thread) {
            return Err(AppError::Invalid(
                "The branch name must be this thread's delivery branch.".into(),
            ));
        }
        let number = input
            .pull_request
            .as_deref()
            .and_then(crate::github::pull_request_number)
            .filter(|(_, n)| *n > 0)
            .map(|(_, n)| n.to_string());
        let operation = input
            .operation_id
            .unwrap_or_else(|| head_operation(thread, Some(repo_id), &input.head_sha));
        return external::adopt_as_delivery(
            state,
            context.actor_id,
            context.organization_id,
            project,
            external::Adopt {
                operation_id: operation,
                thread_id: thread,
                repository_id: repo_id.to_owned(),
                number,
                branch: branch.to_owned(),
                base_branch: input.base_branch,
                head_sha: input.head_sha,
                title: input.title,
                description: input.description,
                media: input.media_ids,
            },
            input.defer_if_short_of_evidence,
        )
        .await;
    }
    let repository_uuid = match input.repository_id.as_deref() {
        Some(repo_id) => Some(
            repo_id
                .parse::<Uuid>()
                .map_err(|_| AppError::Invalid("Provide the exact thread commit.".into()))?,
        ),
        None => None,
    };
    let (title, description) = match in_review(state, project, thread, repository_uuid).await? {
        Some((title, Some(description))) => (
            title.or(input.title),
            Some(crate::team_work::completion::updated_description(
                &description,
                input.description.as_deref().unwrap_or_default(),
            )),
        ),
        Some((title, None)) => (title.or(input.title), input.description),
        None => (input.title, input.description),
    };
    let operation = input
        .operation_id
        .unwrap_or_else(|| head_operation(thread, input.repository_id.as_deref(), &input.head_sha));
    let id = match repository_uuid {
        Some(repository) => format!("thread:{thread}:{repository}"),
        None => format!("thread:{thread}"),
    };
    let change = review_as(
        state,
        context.actor_id,
        context.organization_id,
        project,
        &id,
        ReviewInput {
            operation_id: operation,
            head_sha: input.head_sha,
            title,
            description,
        },
    )
    .await?;
    cache::invalidate_project(project);
    let mut receipt = receipt(&change);
    receipt["evidence"] =
        json!(evidence(state, context.actor_id, &change.id, &input.media_ids).await);
    // A delivery's raise is never refused for evidence: its close-out reads this and sends the
    // coding session back once for screenshots (`delivery_run`).
    if let Some(id) = submission_id(&change.id)
        && let Some(check) = raised_evidence(state, &change.id, id).await
    {
        receipt["evidenceCheck"] = check;
    }
    if let Some(id) = submission_id(&change.id)
        && let Some(scope) = crate::workspace::scope::on_raise(
            state,
            context.actor_id,
            context.organization_id,
            project,
            thread,
            id,
        )
        .await
    {
        receipt["scope"] = scope;
    }
    if change.state == "held" {
        receipt["baseBranch"] = json!(change.base_branch);
        if let Some(merge) = &change.merge {
            receipt["merge"] = json!(merge);
        }
    }
    Ok(receipt)
}

/// Shows each of `media` on `change`, as the thread's owner. Returns how many it shows; an item
/// that cannot be shown is logged and never refuses the submission, which already happened.
async fn evidence(state: &AppState, actor: Uuid, change: &str, media: &[Uuid]) -> usize {
    let mut shown = 0;
    for item in media.iter().take(16) {
        let target = crate::media::Target::new(
            crate::media::TargetRef::Change(change.to_owned()),
            crate::media::Source::Walkthrough,
        );
        match crate::media::attach(state, actor, *item, target).await {
            Ok(_) => shown += 1,
            Err(error) => {
                tracing::warn!(%change, media = %item, %error, "A delivery's evidence could not be shown on its change");
            }
        }
    }
    shown
}

/// A member's review from their agent host, on their own policy: the change's exact commit
/// submitted for approval as `operation`, which names the submission.
pub(crate) async fn submit_as_member(
    state: &AppState,
    grant: &Grant,
    change: &str,
    head_sha: String,
    operation: Uuid,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let input = ReviewInput {
        operation_id: operation,
        head_sha,
        title: None,
        description: None,
    };
    let change = review_as(
        &member,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        change,
        input,
    )
    .await?;
    cache::invalidate_project(grant.project_id);
    // The repository lets the agent's host offer a copy of an Our Git repository elsewhere.
    let mut receipt = receipt(&change);
    receipt["provider"] = json!(change.provider);
    receipt["repositoryId"] = json!(change.repository_id);
    // A delivery's change submitted inside another active thread's scope, as a raise
    // (`workspace/scope.rs`).
    if let (Some(id), Some(thread)) = (submission_id(&change.id), change.thread_id)
        && let Some(scope) = crate::workspace::scope::on_raise(
            &member,
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            thread,
            id,
        )
        .await
    {
        receipt["scope"] = scope;
    }
    Ok(receipt)
}

/// A member's raise of a branch they pushed to Our Git as a change on `thread`, from their
/// agent host, on their own policy, at its exact head (`raise.rs`). `operation` names the
/// raise. The receipt also names the branch the change came from.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn raise_as_member(
    state: &AppState,
    grant: &Grant,
    thread: Uuid,
    repository: String,
    branch: String,
    base_branch: Option<String>,
    head_sha: String,
    title: Option<String>,
    change_number: Option<String>,
    description: Option<String>,
    media: Vec<Uuid>,
    operation: Uuid,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let (org, project) = (grant.org_id, grant.project_id);
    member
        .authz
        .check(grant.actor_id, org, project, "git_write")
        .await?;
    member
        .authz
        .check(grant.actor_id, org, thread, "read")
        .await?;
    let source = super::project_sources(&member.pool, project)
        .await?
        .into_iter()
        .find(|source| source.binding.repository_id == repository);
    let repository_uuid = match source.map(|source| source.binding.provider) {
        Some(super::Provider::Github) => {
            return external::adopt_as(
                &member,
                grant.actor_id,
                org,
                project,
                external::Adopt {
                    operation_id: operation,
                    thread_id: thread,
                    repository_id: repository,
                    number: change_number,
                    branch,
                    base_branch,
                    head_sha,
                    title,
                    description,
                    media,
                },
            )
            .await;
        }
        Some(super::Provider::OurGit) | None => match repository.parse::<Uuid>() {
            Ok(id) => id,
            Err(_) => {
                return Err(AppError::ConflictWithRecovery {
                    message: "This project has no repository with that id.".into(),
                    recovery: "Read source for the project's repositories, and raise with the repositoryId of the one you pushed to.".into(),
                });
            }
        },
    };
    let id = super::raise::raise_as(
        &member,
        grant.actor_id,
        org,
        project,
        super::raise::Raise {
            operation_id: operation,
            thread_id: thread,
            repository_id: repository_uuid,
            branch,
            head_sha,
            title,
            description,
            media,
        },
    )
    .await?;
    let change = our_git::submission(&member, org, project, id, false).await?;
    let access = require_change(
        &member,
        grant.actor_id,
        org,
        project,
        &ChangeId::Submission(id),
    )
    .await?;
    let change = access.apply(change);
    let mut receipt = receipt(&change);
    receipt["branch"] = json!(change.branch);
    receipt["threadId"] = json!(thread);
    receipt["blockers"] = json!(change.blockers);
    if let Some(check) = raised_evidence(&member, &change.id, id).await {
        receipt["evidenceCheck"] = check;
    }
    // A change raised inside another active thread's scope links the two threads and reads
    // the other's progress, help and holds (`workspace/scope.rs`). Nothing is refused.
    if let Some(scope) =
        crate::workspace::scope::on_raise(&member, grant.actor_id, org, project, thread, id).await
    {
        receipt["scope"] = scope;
    }
    Ok(receipt)
}

/// The submission a change id names, when it is one.
fn submission_id(change: &str) -> Option<Uuid> {
    change.strip_prefix("submission:")?.parse().ok()
}

/// The evidence check of the submission `id` just raised or submitted, from the files it
/// was frozen with.
async fn raised_evidence(state: &AppState, change: &str, id: Uuid) -> Option<Value> {
    let row: Option<(Option<Value>, Option<String>)> = sqlx::query_as(
        "SELECT file_stats->'files',description FROM source_submissions WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .ok()?;
    let (files, description) = row?;
    let files: Vec<Value> = files
        .and_then(|files| serde_json::from_value(files).ok())
        .unwrap_or_default();
    super::evidence_check::of_change(state, change, &files, description.as_deref()).await
}

/// A member's approval from their agent host, on their own policy, at the exact submitted
/// commit, or a pull request's exact head and base with the merge method they chose
/// (`operation` keys its review operation).
pub(crate) async fn approve_as_member(
    state: &AppState,
    grant: &Grant,
    change: &str,
    head_sha: String,
    base_sha: Option<String>,
    merge_method: Option<String>,
    operation: Uuid,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let input = ApprovalInput {
        operation_id: operation,
        head_sha,
        base_sha,
        merge_method,
    };
    let change = approve_as(
        &member,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        change,
        input,
    )
    .await?;
    cache::invalidate_project(grant.project_id);
    Ok(receipt(&change))
}

/// A member's rejection of a thread's change from their agent host, on their own policy, at
/// its exact head. `operation` names the rejection, so retrying it returns the same record.
pub(crate) async fn reject_as_member(
    state: &AppState,
    grant: &Grant,
    change: &str,
    head_sha: String,
    operation: Uuid,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let input = rejection::RejectInput {
        operation_id: operation,
        head_sha,
    };
    let change = rejection::reject_as(
        &member,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        change,
        input,
    )
    .await?;
    cache::invalidate_project(grant.project_id);
    Ok(receipt(&change))
}

/// What a review, approval or rejection from an agent host reports: the change it left, and
/// where it now stands, with its pull request's address when it is one on GitHub.
fn receipt(change: &Change) -> Value {
    let mut receipt = json!({"changeId": change.id, "state": change.state, "headSha": change.head_sha, "mergeSha": change.merge_sha});
    if let Some(url) = change.url.as_ref().filter(|_| change.provider == "github") {
        receipt["pullRequest"] = json!(url);
    }
    receipt
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The states Our Git records, as the database allows them.
    #[test]
    fn the_listed_states_are_the_ones_changes_have() {
        let schema = include_str!("../../crates/studio-db/schema.sql");
        let (_, rule) = schema
            .split_once("ADD CONSTRAINT source_submissions_state_check CHECK")
            .unwrap();
        let recorded: Vec<&str> = rule
            .lines()
            .next()
            .unwrap()
            .split('\'')
            .skip(1)
            .step_by(2)
            .collect();
        assert!(recorded.len() >= 5, "{recorded:?}");
        // A thread branch nobody raised yet, and what GitHub adds (`github::project`).
        let mut emitted = [recorded, vec!["available", "draft", "closed"]].concat();
        let mut listed = CHANGE_STATES.to_vec();
        emitted.sort_unstable();
        listed.sort_unstable();
        assert_eq!(listed, emitted);
    }

    #[test]
    fn a_state_no_change_has_is_refused_with_the_ones_there_are() {
        let states = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert!(known_states(&[]).is_ok());
        assert!(known_states(&states(&CHANGE_STATES)).is_ok());
        let refusal = known_states(&states(&["pending", "awaiting_review"]))
            .unwrap_err()
            .to_string();
        assert!(refusal.contains("\"awaiting_review\""), "{refusal}");
        for state in CHANGE_STATES {
            assert!(refusal.contains(state), "{state}: {refusal}");
        }
    }

    #[test]
    fn thread_submission_accepts_verified_relay_metadata() {
        let head = "d1705b233cc16578a39da53e0598871c66c5931b";
        let mut args = json!({"headSha": head, "_minionBinding": Uuid::new_v4()});
        let input: ThreadSubmission = serde_json::from_value(args.clone()).unwrap();
        assert_eq!(input.head_sha, head);
        assert!(input.repository_id.is_none());
        assert!(input.operation_id.is_none());

        // Transport metadata must not turn off strict validation of model arguments.
        args["threadId"] = json!(Uuid::new_v4());
        assert!(serde_json::from_value::<ThreadSubmission>(args).is_err());
    }

    /// A thread that pushed again (it merged the base branch to resolve conflicts) resubmits
    /// the new head as its own submission; a retry of one head is the same submission.
    #[test]
    fn a_thread_resubmits_a_head_pushed_after_its_first_submission() {
        let (thread, other) = (Uuid::new_v4(), Uuid::new_v4());
        let first = "1".repeat(40);
        let merged = "2".repeat(40);
        let id = |thread, head: &str| head_operation(thread, None, head);
        assert_eq!(id(thread, &first), id(thread, &first.to_uppercase()));
        assert_ne!(id(thread, &first), id(thread, &merged));
        assert_ne!(id(thread, &merged), id(other, &merged));
        assert_ne!(
            id(thread, &merged),
            head_operation(thread, Some(&Uuid::new_v4().to_string()), &merged)
        );
    }
    /// Grok Run, 13 November 2026: a bot approved and merged a thread's pull request, got
    /// back its id, state and commits with no address, and told the person there was no pull
    /// request. An approval of a GitHub change names the pull request it merged.
    #[test]
    fn an_approved_pull_request_names_its_address() {
        let change = |provider: &str, url: Option<&str>| Change {
            id: "github:9:109".into(),
            provider: provider.into(),
            thread_title: None,
            description: None,
            title: "Add a line to the README".into(),
            repository_id: "9".into(),
            repository: "owner/repo".into(),
            branch: "system/8117cb86-hello".into(),
            base_branch: "main".into(),
            head_sha: "a".repeat(40),
            base_sha: Some("b".repeat(40)),
            thread_id: None,
            url: url.map(str::to_owned),
            author: None,
            state: "merged".into(),
            reason: None,
            merge_sha: Some("c".repeat(40)),
            latest_change_id: None,
            held_reason: None,
            previous_heads: None,
            merge: None,
            blockers: Vec::new(),
            can_review: true,
            can_approve: false,
            can_reject: false,
            checks: Vec::new(),
            evidence_check: None,
            checks_wait: None,
            files: None,
            diff: None,
        };
        let pull = "https://github.com/owner/repo/pull/109";
        let merged = receipt(&change("github", Some(pull)));
        assert_eq!(merged["pullRequest"], pull, "{merged}");
        assert_eq!(merged["mergeSha"], "c".repeat(40));
        // An Our Git change has no pull request to name.
        let ours = receipt(&change("our_git", None));
        assert!(ours.get("pullRequest").is_none(), "{ours}");
    }
    #[test]
    fn change_ids_are_bounded_provider_identities() {
        assert!(matches!(
            ChangeId::parse("github:123:4"),
            Ok(ChangeId::Github(123, 4))
        ));
        let thread = Uuid::new_v4();
        let repository = Uuid::new_v4();
        assert!(
            matches!(ChangeId::parse(&format!("thread:{thread}")), Ok(ChangeId::Thread(id, None)) if id == thread)
        );
        assert!(
            matches!(ChangeId::parse(&format!("thread:{thread}:{repository}")), Ok(ChangeId::Thread(id, Some(repo))) if id == thread && repo == repository)
        );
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

    /// A thread's change carries line counts, never the diff, and what the member may do:
    /// on Our Git their own write and merge; on GitHub no submit step, and approval with
    /// `git_merge` and write access to the repository there, or `manage_org`.
    #[test]
    fn a_thread_change_summary_is_counts_and_access_without_the_diff() {
        let files: Vec<Value> = (0..60)
            .map(|n| json!({"path":format!("f{n}.rs"),"status":"modified","additions":2,"deletions":1}))
            .collect();
        let change = |provider: &str| Change {
            id: "github:9:7".into(),
            provider: provider.into(),
            thread_title: None,
            description: None,
            title: "Fix login".into(),
            repository_id: "9".into(),
            repository: "owner/repo".into(),
            branch: "fix-login".into(),
            base_branch: "main".into(),
            head_sha: "a".repeat(40),
            base_sha: Some("b".repeat(40)),
            thread_id: None,
            url: None,
            author: None,
            state: "pending".into(),
            reason: None,
            merge_sha: None,
            latest_change_id: None,
            held_reason: None,
            previous_heads: None,
            merge: None,
            blockers: Vec::new(),
            can_review: true,
            can_approve: true,
            can_reject: false,
            checks: Vec::new(),
            evidence_check: None,
            checks_wait: None,
            files: Some(files.clone()),
            diff: Some("secret patch".into()),
        };
        let read_only_github = Permissions {
            read: true,
            write: true,
            merge: false,
            github: true,
            archived: false,
        };
        let github_read = summary(
            read_only_github.apply(change("github")),
            read_only_github,
            "Shop",
        );
        assert_eq!(
            github_read["access"],
            json!({"review": false, "approve": false})
        );
        assert_eq!(
            (&github_read["canReview"], &github_read["canApprove"]),
            (&json!(true), &json!(false)),
            "git_read with reach must not see canApprove: true"
        );
        let merge_github = Permissions {
            merge: true,
            ..read_only_github
        };
        let github = summary(merge_github.apply(change("github")), merge_github, "Shop");
        assert_eq!(github["access"], json!({"review": false, "approve": true}));
        assert_eq!(
            (&github["canReview"], &github["canApprove"]),
            (&json!(true), &json!(true))
        );
        // Only a member who can merge is told that they can once the checks pass.
        for (permissions, able) in [
            (merge_github, true),
            (read_only_github, false),
            (
                Permissions {
                    archived: true,
                    ..merge_github
                },
                false,
            ),
        ] {
            let mut waits = change("github");
            waits.checks_wait = checks_wait::of(&[json!({"name":"ci","state":"failed"})]);
            let waits = summary(permissions.apply(waits), permissions, "Shop");
            assert_eq!(waits["checksWait"]["canApprove"], able);
            assert_eq!(waits["checksWait"]["label"], "Checks failed");
        }
        assert_eq!(github["files"].as_array().unwrap().len(), LISTED_FILES);
        assert_eq!(
            github["files"][0],
            json!({"path":"f0.rs","additions":2,"deletions":1})
        );
        assert_eq!(
            (
                &github["fileCount"],
                &github["additions"],
                &github["deletions"]
            ),
            (&json!(60), &json!(120), &json!(60))
        );
        assert_eq!(github["project"], "Shop");
        assert!(!github.to_string().contains("secret patch"));
        let ours = summary(
            read_only_github.apply(change("our_git")),
            read_only_github,
            "Shop",
        );
        assert_eq!(ours["access"], json!({"review": true, "approve": false}));
        assert_eq!(ours["canApprove"], false, "no git_merge, no approval");
        assert!(ours.get("evidenceCheck").is_none(), "{ours}");
        // The evidence check for the current head travels with the summary, so a thread's
        // change event can show it; its per-file detail stays on `read changes`.
        let mut checked = change("our_git");
        checked.evidence_check = Some(json!({"state":"attached","label":"Evidence attached",
            "needs":["runtime"],"required":1,"attached":1,"runtime":"slack.rs"}));
        let checked = summary(read_only_github.apply(checked), read_only_github, "Shop");
        assert_eq!(
            checked["evidenceCheck"],
            json!({"state":"attached","label":"Evidence attached","headSha":"a".repeat(40)})
        );
    }
}

#[cfg(test)]
#[path = "permissions_tests.rs"]
mod permissions_tests;

#[cfg(test)]
mod verdict_tests {
    use super::*;

    #[test]
    fn task_judgment_requires_the_pinned_freeze_even_in_report_mode() {
        let mut run = json!({"command":["/sandbox/.system-agent/bin/oss-verdict","run","--contract","/sandbox/knowledge/scope.md"],
            "exitCode":0,"environment":{"workingDirectory":"/sandbox/repos/repo","verdictPayload":{"verdicts":[{"decision":"accept"}]},
            "verdictSource":"chief_request","verdictMode":"report","verdictTrusted":true,"verdictScope":"pin","verdictFreeze":"scope-freeze:pin"},
            "revisions":{"/sandbox/repos/repo":{"commit":"abc","dirty":false}}});
        let check =
            |run: &Value, scope| verdict_check(std::slice::from_ref(run), "repo", "abc", scope);
        assert_eq!(check(&run, Some("pin"))["verdictSource"], "chief_request");
        assert_eq!(check(&run, Some("pin"))["state"], "passed");
        assert_eq!(
            check(&run, Some("other"))["verdictStatus"],
            "stale_contract"
        );
        run["environment"]["verdictFreeze"] = Value::Null;
        assert!(check(&run, Some("pin"))["verdictPayload"].is_null());
        run["command"][1] = json!("freeze");
        assert_eq!(check(&run, Some("pin"))["state"], "pending");
    }

    #[test]
    fn verdict_matches_only_the_clean_head_and_checkout() {
        let run = json!({"command":["/sandbox/.system-agent/bin/oss-verdict","run","--all"],
            "exitCode":1,"environment":{"workingDirectory":"/sandbox/repos/repo","verdictPayload":{"verdicts":[{"decision":"reject"}]}},
            "revisions":{"/sandbox/repos/repo":{"commit":"abc","dirty":false}},
            "outputTail":"first line\n  failure\n"});
        let check = verdict_check(std::slice::from_ref(&run), "repo", "abc", None);
        assert_eq!(check["state"], "failed");
        assert_eq!(check["output"], "first line\n  failure\n");
        assert_eq!(check["reportOnly"], true);
        assert_eq!(check["verdictPayload"]["verdicts"][0]["decision"], "reject");
        assert_eq!(
            verdict_check(std::slice::from_ref(&run), "other", "abc", None)["state"],
            "pending"
        );
        assert_eq!(
            verdict_check(std::slice::from_ref(&run), "repo", "new", None)["state"],
            "pending"
        );
        let mut dirty = run.clone();
        dirty["revisions"]["/sandbox/repos/repo"]["dirty"] = json!(true);
        assert_eq!(
            verdict_check(&[dirty], "repo", "abc", None)["state"],
            "pending"
        );
        let mut passed = run.clone();
        passed["exitCode"] = json!(0);
        assert_eq!(
            verdict_check(&[passed], "repo", "abc", None)["state"],
            "passed"
        );
        let mut error = run.clone();
        error["exitCode"] = json!(3);
        error["environment"]["verdictPayload"] = Value::Null;
        assert_eq!(
            verdict_check(&[error], "repo", "abc", None)["verdictStatus"],
            "error"
        );
        let mut unavailable = run.clone();
        unavailable["exitCode"] = json!(4);
        unavailable["environment"]["verdictPayload"] = Value::Null;
        assert_eq!(
            verdict_check(&[unavailable], "repo", "abc", None)["verdictStatus"],
            "unavailable"
        );
        let mut missing = run.clone();
        missing["exitCode"] = Value::Null;
        missing["missingToolchain"] = json!("oss-verdict");
        missing["environment"]["verdictPayload"] = Value::Null;
        let check = verdict_check(&[missing], "repo", "abc", None);
        assert_eq!(check["state"], "pending");
        assert_eq!(check["missingToolchain"], "oss-verdict");
    }

    #[test]
    fn stale_and_operational_results_never_supply_passing_reports() {
        let mut run = json!({"command":["oss-verdict", "run", "--all"],"exitCode":2,
            "environment":{"workingDirectory":"/repo","verdictScope":"old",
                "verdictPayload":{"verdicts":[{"decision":"gather_evidence"}],"reports":[{}]}},
            "revisions":{"/repo":{"commit":"abc","dirty":false}}});
        let read = |run: &Value, head, scope| {
            verdict_check(std::slice::from_ref(run), "repo", head, Some(scope))
        };
        assert_eq!(
            read(&run, "abc", "old")["verdictStatus"],
            "insufficient_evidence"
        );
        for (head, scope, status) in [
            ("new", "old", "stale_head"),
            ("abc", "new", "stale_contract"),
        ] {
            let stale = read(&run, head, scope);
            assert_eq!(stale["verdictStatus"], status);
            assert!(stale["verdictPayload"].is_null());
        }
        run["exitCode"] = json!(3);
        let error = read(&run, "abc", "old");
        assert_eq!(error["verdictStatus"], "error");
        assert!(error["verdictPayload"].is_null());
        run["environment"]["verdictStatus"] = json!("no_contract");
        assert_eq!(read(&run, "abc", "old")["verdictStatus"], "no_contract");
    }

    #[test]
    fn prior_obligations_are_only_labels_and_never_evidence_for_another_head() {
        let run = json!({"command":["oss-verdict","run","--all"],"exitCode":0,
            "revisions":{"/repo":{"commit":"old","dirty":false}},
            "environment":{"workingDirectory":"/repo","verdictScope":"pin","verdictPayload":{
                "verdicts":[{"decision":"accept"}],
                "reports":[{"contract":{"obligations":[{"id":"one","claim":"One test"}]},
                  "verdict":{"obligations":[{"obligation_id":"one","state":"supported","evidence_ids":[1]}]},
                  "evidence":[{"id":1,"observation":{"output_tail":"sensitive"}}]}]}}});
        let read = |scope| verdict_check(std::slice::from_ref(&run), "repo", "latest", Some(scope));
        let stale = read("pin");
        assert_eq!(stale["state"], "pending");
        assert_eq!(stale["previousObligations"][0]["displayName"], "One test");
        assert!(!stale.to_string().contains("sensitive"));
        assert!(read("other")["previousObligations"].is_null());
    }

    #[test]
    fn verdict_refresh_modes_head_contract() {
        let mut run = json!({"command":["/sandbox/.system-agent/bin/oss-verdict","run","--contract","/sandbox/knowledge/scope.md"],
            "exitCode":0,"environment":{"workingDirectory":"/sandbox/repos/repo","verdictPayload":{"verdicts":[{"decision":"accept"}]},
              "verdictMode":"enforce","verdictTrusted":true,"verdictScope":"pin","verdictFreeze":"scope-freeze:pin"},
            "revisions":{"/sandbox/repos/repo":{"commit":"head","dirty":false}}});
        let read = |r: &Value, head: &str, pin: &str| {
            verdict_check(std::slice::from_ref(r), "repo", head, Some(pin))
        };
        assert_eq!(parse_verdict_mode(None), "off");
        let mut check = read(&run, "head", "pin");
        assert_eq!(check["state"], "passed");
        check["verdictMode"] = json!("enforce");
        let projected = |check: &Value| {
            studio_core::verdict::status(
                &json!({"threadId":"t","state":"pending","headSha":"head","checks":[check]}),
                "release",
            )
            .unwrap()
        };
        assert_eq!(projected(&check)["merge"]["allowed"], true);
        let mut stale = read(&run, "new-head", "pin");
        stale["verdictMode"] = json!("enforce");
        assert_eq!(projected(&stale)["merge"]["allowed"], false);
        stale["verdictMode"] = json!("report");
        assert_eq!(projected(&stale)["merge"]["allowed"], true);
        run["environment"]["verdictFreeze"] = json!("scope-freeze:other");
        assert_eq!(read(&run, "head", "pin")["verdictStatus"], "stale_contract");
        run["environment"]["verdictFreeze"] = json!("scope-freeze:pin");
        run["revisions"]["/sandbox/repos/repo"]["dirty"] = json!(true);
        assert_ne!(read(&run, "head", "pin")["state"], "passed");
    }

    #[test]
    fn source_verdict_mode_defaults_off_and_opts_in_per_project() {
        assert_eq!(parse_verdict_mode(None), "off");
        assert_eq!(parse_verdict_mode(Some("off")), "off");
        assert_eq!(parse_verdict_mode(Some("invalid")), "off");
        assert_eq!(parse_verdict_mode(Some("report")), "report");
        assert_eq!(parse_verdict_mode(Some("enforce")), "enforce");
    }
}

#[cfg(test)]
mod verdict_coverage_tests {
    use super::*;
    fn run() -> Value {
        json!({"command":["oss-verdict","run","--all"],"exitCode":0,
            "environment":{"workingDirectory":"/repo","verdictPayload":{"verdicts":[{}],"reports":[{"contract":{"obligations":[{"id":"one","claim":"One test"}]},"verdict":{"obligations":[{"obligation_id":"one","state":"supported"}]}}]}},
            "revisions":{"/repo":{"commit":"old","dirty":false}}})
    }
    #[test]
    fn verdict_coverage_no_run_reports_no_stored_run() {
        let check = verdict_check(&[], "repo", "head", None);
        assert_eq!(check["coverageReason"]["runsSeen"], 0);
        let status = studio_core::verdict::status(&json!({"checks":[check]}), "thread").unwrap();
        assert_eq!(status["verdict"], "not_run");
        assert!(
            status["summary"]
                .as_str()
                .unwrap()
                .contains("No run is recorded")
        );
    }
    #[test]
    fn verdict_coverage_recorded_but_unmatched_names_the_mismatch() {
        let mut dirty = run();
        dirty["revisions"]["/repo"]["dirty"] = json!(true);
        let mut command = run();
        command["command"][2] = json!("--other");
        let check = verdict_check(&[dirty, command], "repo", "head", None);
        assert_eq!(check["coverageReason"]["runsRejected"], 2);
        assert_eq!(check["coverageReason"]["reasons"]["unclean_tree"], 1);
        assert_eq!(check["coverageReason"]["reasons"]["different_command"], 1);
    }
    #[test]
    fn verdict_coverage_older_head_keeps_previous_context() {
        let check = verdict_check(&[run()], "repo", "new", None);
        assert_eq!(check["previousHead"], "old");
        assert_eq!(check["coverageReason"]["reasons"]["older_revision"], 1);
        assert_eq!(check["previousObligations"][0]["displayName"], "One test");
    }
}
