use super::{
    AppError, AppResult, ApprovalInput, Change, checks_wait,
    external::{self, Adopt, Host, Verified},
    stale,
};
use crate::{
    AppState,
    github::{GitHubApp, authority::SelectedRepository as Repository},
};
use chrono::{DateTime, Utc};
use futures::{StreamExt, stream};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// A linked external pull request row in `thread_external_changes`.
#[derive(Clone, Debug, sqlx::FromRow)]
pub(super) struct Link {
    pub thread_id: Uuid,
    pub external_repository_id: String,
    pub external_change_id: String,
    pub description: Option<String>,
    pub merged_at: Option<DateTime<Utc>>,
}

async fn thread_links(pool: &sqlx::PgPool, project: Uuid, thread: Uuid) -> AppResult<Vec<Link>> {
    Ok(sqlx::query_as(
        "SELECT thread_id,external_repository_id,external_change_id,description,merged_at
         FROM thread_external_changes
         WHERE project_id=$1 AND thread_id=$2 AND provider='github'
         ORDER BY created_at",
    )
    .bind(project)
    .bind(thread)
    .fetch_all(pool)
    .await?)
}

async fn change_link(
    pool: &sqlx::PgPool,
    project: Uuid,
    repository_id: i64,
    number: u64,
) -> AppResult<Option<Link>> {
    Ok(sqlx::query_as(
        "SELECT thread_id,external_repository_id,external_change_id,description,merged_at
         FROM thread_external_changes
         WHERE project_id=$1 AND provider='github' AND external_repository_id=$2 AND external_change_id=$3",
    )
    .bind(project)
    .bind(repository_id.to_string())
    .bind(number.to_string())
    .fetch_optional(pool)
    .await?)
}

async fn project_links(pool: &sqlx::PgPool, project: Uuid) -> AppResult<HashMap<(i64, u64), Link>> {
    let rows: Vec<Link> = sqlx::query_as(
        "SELECT thread_id,external_repository_id,external_change_id,description,merged_at
         FROM thread_external_changes
         WHERE project_id=$1 AND provider='github'",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|link| {
            let repo = link.external_repository_id.parse::<i64>().ok()?;
            let num = link.external_change_id.parse::<u64>().ok()?;
            Some(((repo, num), link))
        })
        .collect())
}

fn truncated_body(row: &Value) -> Option<String> {
    let body = row["body"].as_str()?.trim();
    if body.is_empty() {
        return None;
    }
    let truncated: String = body
        .chars()
        .take(crate::source::raise::DESCRIPTION_MAX)
        .collect();
    Some(truncated)
}

fn parsed_merged_at(row: &Value) -> DateTime<Utc> {
    row["merged_at"]
        .as_str()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(Utc::now)
}

fn apply_link(change: &mut Change, row: &Value, link: &Link) {
    change.thread_id = Some(link.thread_id);
    change.description = link.description.clone().or_else(|| truncated_body(row));
}

fn unavailable_stub(
    thread: Uuid,
    repository_id: &str,
    repository_name: &str,
    number: &str,
    url: Option<String>,
    reason: String,
) -> Change {
    Change {
        id: format!("github:{repository_id}:{number}"),
        provider: "github".into(),
        title: format!("Pull request #{number}"),
        thread_title: None,
        description: None,
        repository_id: repository_id.to_owned(),
        repository: repository_name.to_owned(),
        branch: String::new(),
        base_branch: String::new(),
        head_sha: String::new(),
        base_sha: None,
        thread_id: Some(thread),
        url,
        author: None,
        state: "unavailable".into(),
        reason: Some(reason),
        merge_sha: None,
        latest_change_id: None,
        held_reason: None,
        previous_heads: None,
        merge: None,
        blockers: Vec::new(),
        can_review: false,
        can_approve: false,
        can_reject: false,
        checks: Vec::new(),
        evidence_check: None,
        checks_wait: None,
        files: None,
        diff: None,
    }
}

pub(super) async fn repositories(
    state: &AppState,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<Repository>> {
    Repository::load(&state.pool, org, project, None).await
}

pub(super) async fn selected(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: i64,
) -> AppResult<Repository> {
    repositories(state, org, project)
        .await?
        .into_iter()
        .find(|r| r.binder.repository_id == id)
        .ok_or(AppError::NotFound)
}

/// The change a thread's pull request is, `(repositoryId, number)`, when its URL
/// (`https://github.com/<owner>/<repo>/pull/<n>`) names one of the project's selected
/// repositories.
pub(super) async fn pull_request(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    url: &str,
) -> AppResult<Option<(i64, u64)>> {
    let Some((full_name, number)) =
        crate::github::pull_request_number(url).filter(|(_, number)| *number > 0)
    else {
        return Ok(None);
    };
    Ok(repositories(state, org, project)
        .await?
        .into_iter()
        .find(|repository| repository.binder.full_name.eq_ignore_ascii_case(&full_name))
        .map(|repository| (repository.binder.repository_id, number)))
}

/// One GitHub request for `repository`, at `suffix` under its own API path. A repository
/// GitHub renamed answers under its current name ([`GitHubApp::repository_request`]).
async fn request(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    method: Method,
    suffix: &str,
    token: &str,
    body: Option<&Value>,
) -> AppResult<Value> {
    app.repository_request(
        pool,
        &repository.binder,
        method,
        |name| format!("/repos/{name}{suffix}"),
        token,
        body,
    )
    .await
}

#[cfg(test)]
pub(super) async fn list(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    allowed_repos: Option<&HashSet<i64>>,
) -> AppResult<(Vec<Change>, Vec<String>)> {
    let repositories: Vec<_> = repositories(state, org, project)
        .await?
        .into_iter()
        .filter(|repo| {
            allowed_repos.is_none_or(|allowed| allowed.contains(&repo.binder.repository_id))
        })
        .collect();
    list_selected(state, project, repositories).await
}

pub(super) async fn list_selected(
    state: &AppState,
    project: Uuid,
    repositories: Vec<Repository>,
) -> AppResult<(Vec<Change>, Vec<String>)> {
    if repositories.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let links = project_links(&state.pool, project).await?;
    let app = GitHubApp::configured().await?;
    let app = &*app;
    let results = stream::iter(repositories)
        .map(|repository| {
            let links = &links;
            async move {
                let result = list_repository(&state.pool, app, &repository, links).await;
                (repository.binder.full_name, result)
            }
        })
        .buffer_unordered(3)
        .collect::<Vec<_>>()
        .await;
    let mut changes = Vec::new();
    let mut errors = Vec::new();
    for (name, result) in results {
        match result {
            Ok(items) => changes.extend(items),
            Err(_) => errors.push(format!(
                "Changes for {name} could not be loaded. Check the GitHub connection and refresh."
            )),
        }
    }
    Ok((changes, errors))
}

/// A compact, read-only snapshot for the local agent. The member's MCP grant
/// stays in the client. Never return patches or the App's installation token.
pub(super) async fn open_files(
    state: &AppState,
    grant: &super::Grant,
    name: &str,
    states: &[String],
    limit: Option<usize>,
) -> AppResult<Value> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    let permissions = super::authorize(state, actor, org, project).await?;
    let repository = super::reachable_github_repositories(state, actor, org, project, permissions)
        .await?
        .into_iter()
        .find(|repo| repo.binder.full_name.eq_ignore_ascii_case(name))
        .ok_or(AppError::NotFound)?;
    let app = GitHubApp::configured().await?;
    let links = project_links(&state.pool, project).await?;
    let pulls = list_repository(&state.pool, &app, &repository, &links).await?;
    let pulls: Vec<_> = pulls
        .into_iter()
        .filter(|pr| matches!(pr.state.as_str(), "pending" | "draft"))
        .filter(|pr| states.is_empty() || states.contains(&pr.state))
        .collect();
    let threads = pulls.iter().filter_map(|pr| pr.thread_id).collect();
    let visible = state
        .authz
        .filter_visible(actor, org, threads, "read")
        .await?;
    let context: HashMap<Uuid, (String, Option<String>)> =
        sqlx::query_as::<_, (Uuid, String, Option<String>)>(
            "SELECT t.id,t.title,(SELECT left(split_part(a.body,chr(10),1),200)
            FROM thread_activity a WHERE a.thread_id=t.id AND a.org_id=$1
            AND a.kind='comment' AND a.subject_kind IS NULL AND a.data->>'kind' IS NULL
            AND a.body IS NOT NULL ORDER BY a.created_at DESC,a.id DESC LIMIT 1)
         FROM workspace_threads t JOIN resources r ON r.id=t.id
         WHERE r.org_id=$1 AND r.project_id=$2 AND t.id=ANY($3)",
        )
        .bind(org)
        .bind(project)
        .bind(visible)
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .map(|(id, title, line)| (id, (title, line)))
        .collect();
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let pulls = pulls
        .into_iter()
        .filter(|pr| pr.thread_id.is_none_or(|id| context.contains_key(&id)))
        .take(limit.unwrap_or(usize::MAX));
    let results = stream::iter(pulls).map(|pr| {
        let (app, repository, token, context) = (&app, &repository, &token, &context);
        async move {
            let super::ChangeId::Github(_, number) = super::ChangeId::parse(&pr.id)? else {
                return Err(AppError::NotFound);
            };
            let path = format!("/pulls/{number}/files?per_page=100");
            let value = request(&state.pool, app, repository, Method::GET, &path, token, None).await?;
            let files: Vec<_> = project_files(&value)?.into_iter().map(|mut file| file["path"].take()).collect();
            let thread = pr.thread_id.and_then(|id| context.get(&id));
            Ok(json!({"id":pr.id, "provider":"github", "repository":pr.repository,
                "state":pr.state, "threadId":pr.thread_id, "title":thread.map_or(&pr.title, |c| &c.0),
                "progress":thread.and_then(|c| c.1.as_ref()), "files":files}))
        }
    }).buffered(4).collect::<Vec<_>>().await;
    let mut changes = Vec::new();
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(pr) => changes.push(pr),
            Err(error) => errors.push(super::public_error(&error)),
        }
    }
    let permissions = super::authorize(state, actor, org, project).await?;
    super::external_access(
        state,
        actor,
        org,
        project,
        permissions,
        Host::Github,
        &repository.binder.repository_id.to_string(),
        false,
    )
    .await?;
    Ok(json!({"changes":changes,"errors":errors,"openFiles":repository.binder.full_name}))
}

async fn list_repository(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    links: &HashMap<(i64, u64), Link>,
) -> AppResult<Vec<Change>> {
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let write = app
        .can_review_and_merge(repository.binder.installation_id as u64)
        .await?;
    let mut seen = HashSet::new();
    let mut changes: Vec<Change> = list_pull_requests(pool, app, repository, &token)
        .await?
        .iter()
        .filter(|row| valid_pr(row, repository))
        .map(|row| {
            let mut change = project(row, repository, write);
            if let Some(number) = row["number"].as_u64() {
                seen.insert(number);
                if let Some(link) = links.get(&(repository.binder.repository_id, number)) {
                    apply_link(&mut change, row, link);
                }
            }
            change
        })
        .collect();
    // Open adopted stacked PRs target another branch in this repository, so they are absent from
    // `list_pull_requests` (which filters by `base=repository.branch`). Include the most recent
    // ones here, bounded so closed unmerged PRs cannot cause unbounded per-PR fan-out.
    let mut extra_links: Vec<(u64, Link)> = links
        .iter()
        .filter(|&((repo_id, number), link)| {
            *repo_id == repository.binder.repository_id
                && link.merged_at.is_none()
                && !seen.contains(number)
        })
        .map(|((_, number), link)| (*number, link.clone()))
        .collect();
    extra_links.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
    extra_links.truncate(20);
    if !extra_links.is_empty() {
        let fetched = stream::iter(extra_links)
            .map(|(number, link)| {
                let token = &token;
                async move {
                    let row = read_pr_raw(pool, app, repository, number, token)
                        .await
                        .ok()?;
                    if !valid_adopted_pr(&row, repository) {
                        return None;
                    }
                    let mut change = project(&row, repository, write);
                    apply_link(&mut change, &row, &link);
                    Some(change)
                }
            })
            .buffered(4)
            .collect::<Vec<_>>()
            .await;
        changes.extend(fetched.into_iter().flatten());
    }
    Ok(changes)
}

async fn list_pull_requests(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
) -> AppResult<Vec<Value>> {
    let path = format!(
        "/pulls?state=all&sort=updated&direction=desc&per_page=50&base={}",
        crate::github::app::urlencode(&repository.branch)
    );
    let rows = request(pool, app, repository, Method::GET, &path, token, None).await?;
    serde_json::from_value(rows).map_err(|_| {
        AppError::Unavailable(
            "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App."
                .into(),
        )
    })
}

async fn list_pull_requests_cached(
    pool: &sqlx::PgPool,
    project_id: Uuid,
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
) -> AppResult<Vec<Value>> {
    let epoch = super::cache::project_epoch(project_id);
    let key = super::cache::GithubRepoPrListKey {
        project: project_id,
        installation_id: repository.binder.installation_id,
        repository_id: repository.binder.repository_id,
        base_branch: repository.branch.clone(),
    };
    super::cache::get_or_fetch_github_repo_pr_list(key, epoch, || {
        list_pull_requests(pool, app, repository, token)
    })
    .await
}

/// The ids of the project's GitHub repositories `thread` checked out.
async fn checkout_ids(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT source->>'repositoryId' FROM thread_source_bindings b JOIN resources t ON t.id=b.thread_id AND t.project_id=b.project_id CROSS JOIN LATERAL jsonb_array_elements(b.repositories) source WHERE t.id=$1 AND t.org_id=$2 AND t.project_id=$3 AND t.kind='thread' AND source->>'provider'='github'")
        .bind(thread).bind(org).bind(project).fetch_all(&state.pool).await?)
}

/// The addresses of the pull requests on `thread`'s own delivery branch in the repositories it
/// checked out, plus any adopted pull requests in `thread_external_changes` (built from
/// `project_repositories` with no GitHub call). Only the address: no title, files, checks or approval.
pub(super) async fn thread_pull_requests(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<String>> {
    let mut addresses = Vec::new();
    let all_repos = repositories(state, org, project).await?;
    let links = thread_links(&state.pool, project, thread).await?;
    if !links.is_empty() {
        let web = GitHubApp::configured()
            .await
            .ok()
            .map(|app| app.web().to_owned())
            .unwrap_or_else(|| crate::github::app::DEFAULT_WEB.to_owned());
        let web = web.trim_end_matches('/');
        for link in &links {
            if let Ok(repo_id) = link.external_repository_id.parse::<i64>()
                && let Some(repo) = all_repos.iter().find(|r| r.binder.repository_id == repo_id)
            {
                let url = format!(
                    "{web}/{}/pull/{}",
                    repo.binder.full_name, link.external_change_id
                );
                if !addresses.contains(&url) {
                    addresses.push(url);
                }
            }
        }
    }
    let checkouts = checkout_ids(state, org, project, thread).await?;
    let repositories: Vec<_> = all_repos
        .into_iter()
        .filter(|repository| checkouts.contains(&repository.binder.repository_id.to_string()))
        .collect();
    if repositories.is_empty() {
        return Ok(addresses);
    }
    let app = match GitHubApp::configured().await {
        Ok(app) => app,
        Err(_) if !addresses.is_empty() => return Ok(addresses),
        Err(error) => return Err(error),
    };
    let app = &*app;
    let results = stream::iter(repositories)
        .map(|repository| async move {
            let token = app.review_token(&repository.binder.grant()?, false).await?;
            thread_repository_pull_requests(&state.pool, project, app, &repository, &token, thread)
                .await
        })
        .buffered(4)
        .collect::<Vec<_>>()
        .await;
    for url in super::gather(thread, results, "A pull request address could not be read")? {
        if !addresses.contains(&url) {
            addresses.push(url);
        }
    }
    Ok(addresses)
}

async fn thread_repository_pull_requests(
    pool: &sqlx::PgPool,
    project_id: Uuid,
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
    thread: Uuid,
) -> AppResult<Vec<String>> {
    let rows = list_pull_requests_cached(pool, project_id, app, repository, token).await?;
    Ok(thread_rows(&rows, repository, thread)
        .filter_map(address)
        .collect())
}

pub(super) async fn thread_changes(
    state: &AppState,
    org: Uuid,
    project_id: Uuid,
    thread: Uuid,
    links: &[String],
    allowed_repos: Option<&HashSet<i64>>,
) -> AppResult<Vec<AppResult<Change>>> {
    let checkouts = checkout_ids(state, org, project_id, thread).await?;
    let linked_urls: Vec<_> = links
        .iter()
        .filter_map(|url| crate::github::pull_request_number(url))
        .collect();
    let external_links = thread_links(&state.pool, project_id, thread).await?;
    let all_repositories = repositories(state, org, project_id).await?;
    let selected_ids: HashSet<i64> = all_repositories
        .iter()
        .map(|r| r.binder.repository_id)
        .collect();

    let mut out: Vec<AppResult<Change>> = Vec::new();
    // Adopted PRs whose repository is no longer selected for the project: return unavailable stub
    // for admins or members with reach (for non-admins, deselected repos have no selected row so
    // `allowed_repos` will not contain them; admins have `allowed_repos == None`).
    // Wait: if a non-admin had reach on a deselected repo, we cannot check reach without a binder,
    // so check `allowed_repos.is_none_or(|set| set.contains(&repo_id))` — for admins it always
    // shows; for non-admins we pass reachable ids including any explicit test reach.
    let mut external_by_repo: HashMap<i64, HashMap<u64, Link>> = HashMap::new();
    for link in external_links {
        let Ok(repo_id) = link.external_repository_id.parse::<i64>() else {
            continue;
        };
        let Ok(number) = link.external_change_id.parse::<u64>() else {
            continue;
        };
        if !selected_ids.contains(&repo_id) {
            if allowed_repos.is_none_or(|allowed| allowed.contains(&repo_id)) {
                let full_name: Option<String> = sqlx::query_scalar(
                    "SELECT full_name FROM project_repositories WHERE project_id=$1 AND repository_id=$2 LIMIT 1",
                )
                .bind(project_id)
                .bind(repo_id)
                .fetch_optional(&state.pool)
                .await?;
                let label = full_name.as_deref().unwrap_or(&link.external_repository_id);
                let reason = format!("{label} is no longer one of this project's repositories.");
                out.push(Ok(unavailable_stub(
                    thread,
                    &link.external_repository_id,
                    label,
                    &link.external_change_id,
                    None,
                    reason,
                )));
            }
            continue;
        }
        if allowed_repos.is_some_and(|allowed| !allowed.contains(&repo_id)) {
            continue;
        }
        external_by_repo
            .entry(repo_id)
            .or_default()
            .insert(number, link);
    }

    let targets = all_repositories.into_iter().filter_map(|repository| {
        let repo_id = repository.binder.repository_id;
        if allowed_repos.is_some_and(|allowed| !allowed.contains(&repo_id)) {
            return None;
        }
        let checked_out = checkouts.contains(&repo_id.to_string());
        let mut numbers: std::collections::BTreeSet<u64> = linked_urls
            .iter()
            .filter(|(name, number)| {
                *number > 0 && repository.binder.full_name.eq_ignore_ascii_case(name)
            })
            .map(|(_, number)| *number)
            .collect();
        let repo_links = external_by_repo.remove(&repo_id).unwrap_or_default();
        numbers.extend(repo_links.keys().copied());
        (checked_out || !numbers.is_empty()).then_some((
            repository,
            checked_out,
            numbers,
            repo_links,
        ))
    });
    let fetched = stream::iter(targets)
        .map(
            |(repository, checked_out, numbers, repo_links)| async move {
                let result = thread_repository_changes(
                    state,
                    project_id,
                    &repository,
                    thread,
                    checked_out,
                    numbers,
                    &repo_links,
                )
                .await;
                match result {
                    Ok(changes) => changes,
                    Err(error) => {
                        if repo_links.is_empty() {
                            vec![Err(error)]
                        } else {
                            let reason = super::public_error(&error);
                            let web = crate::github::app::DEFAULT_WEB;
                            repo_links
                                .into_values()
                                .map(|link| {
                                    let url = format!(
                                        "{web}/{}/pull/{}",
                                        repository.binder.full_name, link.external_change_id
                                    );
                                    Ok(unavailable_stub(
                                        thread,
                                        &link.external_repository_id,
                                        &repository.binder.full_name,
                                        &link.external_change_id,
                                        Some(url),
                                        reason.clone(),
                                    ))
                                })
                                .collect()
                        }
                    }
                }
            },
        )
        .buffered(4)
        .collect::<Vec<_>>()
        .await;
    out.extend(fetched.into_iter().flatten());
    Ok(out)
}

async fn thread_repository_changes(
    state: &AppState,
    project_id: Uuid,
    repository: &Repository,
    thread: Uuid,
    checked_out: bool,
    mut numbers: std::collections::BTreeSet<u64>,
    repo_links: &HashMap<u64, Link>,
) -> AppResult<Vec<AppResult<Change>>> {
    let app = GitHubApp::configured().await?;
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let write = app
        .can_review_and_merge(repository.binder.installation_id as u64)
        .await?;
    let mut changes = Vec::new();
    if checked_out {
        match list_pull_requests_cached(&state.pool, project_id, &app, repository, &token).await {
            Ok(rows) => numbers.extend(
                thread_rows(&rows, repository, thread).filter_map(|row| row["number"].as_u64()),
            ),
            Err(error) => changes.push(Err(error)),
        }
    }
    type ReconcileItem = (String, DateTime<Utc>, String, String);
    let app_ref = &app;
    let token_ref = token.as_str();
    let per_pr: Vec<(AppResult<Change>, Option<ReconcileItem>)> = stream::iter(numbers)
        .map(move |number| async move {
            let link = repo_links.get(&number);
            let mut reconcile = None;
            let result = async {
                let row =
                    match read_pr_raw(&state.pool, app_ref, repository, number, token_ref).await {
                        Ok(row) => row,
                        Err(error) => {
                            if let Some(link) = link {
                                let url = format!(
                                    "{}/{}/pull/{}",
                                    app_ref.web().trim_end_matches('/'),
                                    repository.binder.full_name,
                                    link.external_change_id
                                );
                                return Ok(unavailable_stub(
                                    thread,
                                    &link.external_repository_id,
                                    &repository.binder.full_name,
                                    &link.external_change_id,
                                    Some(url),
                                    super::public_error(&error),
                                ));
                            }
                            return Err(error);
                        }
                    };
                let valid = if link.is_some() {
                    valid_adopted_pr(&row, repository)
                } else {
                    valid_pr(&row, repository)
                };
                if !valid {
                    if let Some(link) = link {
                        let url = address(&row).or_else(|| {
                            Some(format!(
                                "{}/{}/pull/{}",
                                app_ref.web().trim_end_matches('/'),
                                repository.binder.full_name,
                                link.external_change_id
                            ))
                        });
                        return Ok(unavailable_stub(
                            thread,
                            &link.external_repository_id,
                            &repository.binder.full_name,
                            &link.external_change_id,
                            url,
                            format!(
                                "This pull request is no longer between branches in {}.",
                                repository.binder.full_name
                            ),
                        ));
                    }
                    return Err(AppError::NotFound);
                }
                if link.is_none() && !is_thread_pr(&row, repository, thread) {
                    return Err(AppError::NotFound);
                }
                let mut change = project(&row, repository, write);
                if let Some(link) = link {
                    apply_link(&mut change, &row, link);
                    if change.state == "merged" && link.merged_at.is_none() {
                        reconcile = Some((
                            link.external_change_id.clone(),
                            parsed_merged_at(&row),
                            change.title.clone(),
                            change.head_sha.clone(),
                        ));
                    }
                }
                attach_details_cached(
                    &state.pool,
                    project_id,
                    app_ref,
                    repository,
                    number,
                    token_ref,
                    &mut change,
                    link.is_some(),
                )
                .await?;
                Ok(change)
            }
            .await;
            (result, reconcile)
        })
        .buffered(4)
        .collect()
        .await;
    let mut to_reconcile: Vec<ReconcileItem> = Vec::new();
    for (result, reconcile) in per_pr {
        if let Some(item) = reconcile {
            to_reconcile.push(item);
        }
        changes.push(result);
    }
    let repo_str = repository.binder.repository_id.to_string();
    for (num, merged_at, title, head) in to_reconcile {
        external::reconcile_merged(
            state,
            project_id,
            Host::Github,
            &repo_str,
            &num,
            merged_at,
            &title,
            &head,
        )
        .await;
    }
    Ok(changes)
}

/// The pull requests in `rows` on `thread`'s own delivery branch of `repository`.
fn thread_rows<'a>(
    rows: &'a [Value],
    repository: &'a Repository,
    thread: Uuid,
) -> impl Iterator<Item = &'a Value> {
    rows.iter()
        .filter(move |row| valid_pr(row, repository) && is_thread_pr(row, repository, thread))
}

/// A pull request's address on GitHub.
fn address(row: &Value) -> Option<String> {
    row["html_url"]
        .as_str()
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

fn is_thread_pr(row: &Value, repository: &Repository, thread: Uuid) -> bool {
    row["head"]["repo"]["id"].as_i64() == Some(repository.binder.repository_id)
        && row["head"]["ref"]
            .as_str()
            .is_some_and(|branch| crate::team_work::delivery_branch(branch, thread))
}

fn valid_pr(row: &Value, repository: &Repository) -> bool {
    row["base"]["repo"]["id"].as_i64() == Some(repository.binder.repository_id)
        && row["base"]["ref"].as_str() == Some(&repository.branch)
        && row["number"].as_u64().is_some_and(|number| number > 0)
        && oid(row["head"]["sha"].as_str().unwrap_or_default())
}

/// Validates a same-repository pull request for external adoption, including stacked PRs whose
/// `base.ref` is another branch in the same repository. Fork PRs, cross-repository bases,
/// invalid branch names, and self-targeting (`base.ref == head.ref`) are refused.
fn valid_adopted_pr(row: &Value, repository: &Repository) -> bool {
    let repo_id = repository.binder.repository_id;
    let Some(base_ref) = row["base"]["ref"]
        .as_str()
        .filter(|branch| crate::source::config::valid_branch(branch))
    else {
        return false;
    };
    let Some(head_ref) = row["head"]["ref"]
        .as_str()
        .filter(|branch| !branch.is_empty())
    else {
        return false;
    };
    row["base"]["repo"]["id"].as_i64() == Some(repo_id)
        && row["head"]["repo"]["id"].as_i64() == Some(repo_id)
        && base_ref != head_ref
        && row["number"].as_u64().is_some_and(|number| number > 0)
        && oid(row["head"]["sha"].as_str().unwrap_or_default())
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

const MERGE_CONFLICT: &str = "Resolve the merge conflict before approving this change.";

fn project(row: &Value, repository: &Repository, write: bool) -> Change {
    let merged = !row["merged_at"].is_null() || row["merged"] == true;
    let state = if merged {
        "merged"
    } else if row["state"] == "closed" {
        "closed"
    } else if row["draft"] == true {
        "draft"
    } else {
        "pending"
    };
    let mut blockers = Vec::new();
    if !write && state == "pending" {
        blockers.push("The connected GitHub App needs pull-request and contents write permission to approve and merge.".into());
    }
    if row["draft"] == true {
        blockers.push("This pull request is still a draft.".into());
    }
    if row["mergeable"] == false {
        blockers.push(MERGE_CONFLICT.into());
    }
    Change {
        id: format!(
            "github:{}:{}",
            repository.binder.repository_id,
            row["number"].as_u64().unwrap_or_default()
        ),
        provider: "github".into(),
        thread_title: None,
        description: None,
        title: row["title"].as_str().unwrap_or("Pull request").into(),
        repository_id: repository.binder.repository_id.to_string(),
        repository: repository.binder.full_name.clone(),
        branch: row["head"]["ref"].as_str().unwrap_or_default().into(),
        base_branch: row["base"]["ref"]
            .as_str()
            .filter(|branch| !branch.is_empty())
            .unwrap_or(&repository.branch)
            .into(),
        head_sha: row["head"]["sha"].as_str().unwrap_or_default().into(),
        base_sha: row["base"]["sha"].as_str().map(str::to_owned),
        thread_id: None,
        url: address(row),
        author: row["user"]["login"].as_str().map(str::to_owned),
        state: state.into(),
        reason: None,
        merge_sha: if merged {
            row["merge_commit_sha"].as_str().map(str::to_owned)
        } else {
            None
        },
        can_review: true,
        can_approve: write && state == "pending" && blockers.is_empty(),
        can_reject: false,
        blockers,
        latest_change_id: None,
        held_reason: None,
        previous_heads: None,
        merge: None,
        checks: Vec::new(),
        evidence_check: None,
        checks_wait: None,
        files: None,
        diff: None,
    }
}

async fn read_pr_raw(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
) -> AppResult<Value> {
    request(
        pool,
        app,
        repository,
        Method::GET,
        &format!("/pulls/{number}"),
        token,
        None,
    )
    .await
}

#[cfg(test)]
async fn read_pr(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
) -> AppResult<Value> {
    read_pr_for(pool, app, repository, number, token, false).await
}

async fn read_pr_for(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    adopted: bool,
) -> AppResult<Value> {
    let row = read_pr_raw(pool, app, repository, number, token).await?;
    let valid = if adopted {
        valid_adopted_pr(&row, repository)
    } else {
        valid_pr(&row, repository)
    };
    if !valid {
        return Err(AppError::NotFound);
    }
    Ok(row)
}

struct AdoptionCheck {
    number: u64,
    row: Value,
    /// When GitHub merged it; none while it is open.
    merged_at: Option<DateTime<Utc>>,
}

fn verify_adoption_row(
    row: Value,
    repository: &Repository,
    adopt: &Adopt,
    requested_number: Option<u64>,
) -> AppResult<AdoptionCheck> {
    let full_name = &repository.binder.full_name;
    let number = row["number"].as_u64().or(requested_number).unwrap_or(0);
    if !valid_adopted_pr(&row, repository) {
        return Err(AppError::ConflictWithRecovery {
            message: format!("Pull request {number} is not between branches in {full_name}."),
            recovery: format!(
                "Open the pull request between branches in {full_name}, then raise again."
            ),
        });
    }
    let merged = !row["merged_at"].is_null() || row["merged"] == true;
    if !merged && row["state"].as_str() != Some("open") {
        return Err(AppError::ConflictWithRecovery {
            message: format!("Pull request {number} is closed."),
            recovery: "Open a new pull request for the work, then raise that one.".into(),
        });
    }
    if row["head"]["ref"].as_str() != Some(adopt.branch.as_str()) {
        return Err(AppError::ConflictWithRecovery {
            message: format!(
                "Pull request {number} is not from branch {} in {full_name}.",
                adopt.branch
            ),
            recovery: format!(
                "Raise the pull request's head branch, or open a pull request from {} in {full_name} and raise again.",
                adopt.branch
            ),
        });
    }
    let current_sha = row["head"]["sha"].as_str().unwrap_or_default();
    if current_sha != adopt.head_sha {
        return Err(AppError::ConflictWithRecovery {
            message: format!(
                "{} is now at {current_sha}, not at the commit you named.",
                adopt.branch
            ),
            recovery: format!(
                "Read the head of {} again, and raise it at that commit.",
                adopt.branch
            ),
        });
    }
    let merged_at = merged.then(|| parsed_merged_at(&row));
    Ok(AdoptionCheck {
        number,
        row,
        merged_at,
    })
}

/// Build the GitHub pull request body with a concise 1-line `Thread: <studioUrl>` footer
/// when the thread link is not already present.
pub(super) fn pr_body_with_thread_link(description: Option<&str>, thread_url: &str) -> String {
    let body = description.map(str::trim).unwrap_or("");
    if body.contains(thread_url) {
        return body.to_owned();
    }
    if body.is_empty() {
        format!("Thread: {thread_url}")
    } else {
        format!("{body}\n\nThread: {thread_url}")
    }
}

fn no_open_pr_refusal(branch: &str, full_name: &str) -> AppError {
    AppError::ConflictWithRecovery {
        message: format!("{branch} has no open pull request in {full_name}."),
        recovery: format!(
            "Open a pull request for {branch} in {full_name} as yourself, for example with `gh pr create`, then raise again."
        ),
    }
}

async fn list_open_pulls_for_head(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
    branch: &str,
    base_filter: Option<&str>,
) -> AppResult<Vec<Value>> {
    // The head names its owner, which a transferred repository has a new one of.
    let path = |name: &str| {
        let owner = name.split('/').next().unwrap_or_default();
        let mut path = format!(
            "/repos/{name}/pulls?state=open&head={}&per_page=2",
            crate::github::app::urlencode(&format!("{owner}:{branch}")),
        );
        if let Some(base) = base_filter {
            path.push_str("&base=");
            path.push_str(&crate::github::app::urlencode(base));
        }
        path
    };
    let rows = app
        .repository_request(pool, &repository.binder, Method::GET, path, token, None)
        .await?;
    serde_json::from_value(rows).map_err(|_| {
        AppError::Unavailable(
            "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App."
                .into(),
        )
    })
}

/// Pre-flight `GET /repos/{full_name}/compare/{base}...{head}` before creating a PR:
/// verifies both branches exist, commits exist ahead of `base`, the branch head matches
/// `adopt.head_sha`, and returns the changed files so `evidence_check` runs before touching GitHub.
async fn compare_preflight(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
    target_base: &str,
    adopt: &Adopt,
) -> AppResult<Vec<Value>> {
    let full_name = &repository.binder.full_name;
    let compare_path = format!(
        "/compare/{}...{}",
        crate::github::app::urlencode(target_base),
        crate::github::app::urlencode(&adopt.branch),
    );
    let compare = match request(
        pool,
        app,
        repository,
        Method::GET,
        &compare_path,
        token,
        None,
    )
    .await
    {
        Ok(value) => value,
        Err(AppError::NotFound) => {
            return Err(AppError::ConflictWithRecovery {
                message: format!(
                    "{} or {target_base} was not found in {full_name}.",
                    adopt.branch
                ),
                recovery: format!(
                    "Push {} to {full_name} and verify base branch {target_base} exists, then raise again.",
                    adopt.branch
                ),
            });
        }
        Err(error) => return Err(error),
    };
    let ahead_by = compare["ahead_by"].as_u64().unwrap_or(0);
    if ahead_by == 0 {
        return Err(AppError::ConflictWithRecovery {
            message: format!(
                "{} has no commits ahead of {target_base} in {full_name}.",
                adopt.branch
            ),
            recovery: format!(
                "Commit and push your changes to {} before raising.",
                adopt.branch
            ),
        });
    }
    let commits = compare["commits"].as_array().ok_or_else(|| {
        AppError::Unavailable(
            "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App."
                .into(),
        )
    })?;
    let total_commits = compare["total_commits"].as_u64().unwrap_or(ahead_by);
    let observed_sha = if !commits.is_empty() && commits.len() as u64 == total_commits {
        commits
            .last()
            .and_then(|commit| commit["sha"].as_str())
            .map(str::to_owned)
    } else {
        let head_path = format!("/commits/{}", crate::github::app::urlencode(&adopt.branch),);
        request(pool, app, repository, Method::GET, &head_path, token, None).await?["sha"]
            .as_str()
            .map(str::to_owned)
    };
    let observed_sha = observed_sha.filter(|sha| oid(sha)).ok_or_else(|| {
        AppError::Unavailable(
            "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App."
                .into(),
        )
    })?;
    if observed_sha != adopt.head_sha {
        return Err(AppError::ConflictWithRecovery {
            message: format!(
                "{} is now at {observed_sha}, not at the commit you named.",
                adopt.branch
            ),
            recovery: format!(
                "Read the head of {} again, and raise it at that commit.",
                adopt.branch
            ),
        });
    }
    project_files(&compare["files"])
}

/// The repository's stored name now: a lookup since `repository` was read may have learned
/// a new one from GitHub. Without an answer, the name that was read stands.
async fn current_name(pool: &sqlx::PgPool, repository: &Repository) -> String {
    let stored = sqlx::query_scalar::<_, String>(
        "SELECT full_name FROM project_repositories WHERE installation_id=$1 AND repository_id=$2 LIMIT 1",
    )
    .bind(repository.binder.installation_id)
    .bind(repository.binder.repository_id)
    .fetch_optional(pool)
    .await;
    match stored {
        Ok(Some(full_name)) => full_name,
        Ok(None) => repository.binder.full_name.clone(),
        Err(error) => {
            tracing::warn!(%error, "a repository's current name could not be read");
            repository.binder.full_name.clone()
        }
    }
}

/// Outcome of [`verify_adoption`] for GitHub: either a verified pull request to adopt, or an
/// early delivery-sandbox response (`deferred` when evidence is short, or `openUnsupported` when
/// self-hosted Key mode cannot open PRs on Studio's side).
#[derive(Debug)]
pub(super) enum AdoptionOutcome {
    Verified(Verified),
    Deferred { evidence_check: Value },
    OpenUnsupported { evidence_check: Value },
}

/// Verifies a GitHub pull request before adopting it on a thread (open, or merged when a member
/// names its `number`), or opens one as `actor`
/// via sandbox access when none exists, no `number` was passed, and `title` was supplied.
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_adoption(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: i64,
    reach: crate::github::repositories::Reach,
    adopt: &Adopt,
    title: Option<&str>,
    description: Option<&str>,
    thread_url: &str,
    mode: external::AdoptMode,
) -> AppResult<AdoptionOutcome> {
    let repository = selected(state, org, project, id).await?;
    let app = GitHubApp::configured().await?;
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    match verify_adoption_with(
        &state.pool,
        &app,
        &repository,
        &token,
        actor,
        reach,
        adopt,
        title,
        description,
        thread_url,
        mode,
    )
    .await?
    {
        Ok(outcome) => Ok(outcome),
        Err((number, merged_at, title, head)) => {
            // A delivery's pull request that is already merged: reconcile its link, then refuse.
            if let Some(link) = change_link(&state.pool, project, id, number).await?
                && link.thread_id == adopt.thread_id
                && link.merged_at.is_none()
            {
                external::reconcile_merged(
                    state,
                    project,
                    Host::Github,
                    &id.to_string(),
                    &number.to_string(),
                    merged_at,
                    &title,
                    &head,
                )
                .await;
            }
            Err(AppError::ConflictWithRecovery {
                message: format!("Pull request {number} is already merged."),
                recovery: "Read the thread: it shows the merged change. Raise new commits as a new pull request.".into(),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn verify_adoption_with(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
    actor: Uuid,
    reach: crate::github::repositories::Reach,
    adopt: &Adopt,
    title: Option<&str>,
    description: Option<&str>,
    thread_url: &str,
    mode: external::AdoptMode,
) -> AppResult<Result<AdoptionOutcome, (u64, DateTime<Utc>, String, String)>> {
    let full_name = &repository.binder.full_name;
    let mut opened = false;
    let (requested_number, row) = if let Some(num_str) = adopt.number.as_deref() {
        let number = num_str
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| AppError::ConflictWithRecovery {
                message: format!("Pull request {num_str} was not found in {full_name}."),
                recovery: format!(
                    "Check the pull request number in {full_name}, then raise again."
                ),
            })?;
        let row = match read_pr_raw(pool, app, repository, number, token).await {
            Ok(row) => row,
            Err(AppError::NotFound) => {
                return Err(AppError::ConflictWithRecovery {
                    message: format!("Pull request {number} was not found in {full_name}."),
                    recovery: format!(
                        "Check the pull request number in {full_name}, then raise again."
                    ),
                });
            }
            Err(error) => return Err(error),
        };
        (Some(number), row)
    } else {
        let rows = list_open_pulls_for_head(
            pool,
            app,
            repository,
            token,
            &adopt.branch,
            adopt.base_branch.as_deref(),
        )
        .await?;
        match rows.len() {
            1 => (None, rows.into_iter().next().unwrap()),
            n if n > 1 => {
                return Err(AppError::ConflictWithRecovery {
                    message: format!("{} has more than one open pull request.", adopt.branch),
                    recovery: "Raise again with number=<n>.".into(),
                });
            }
            _ => {
                let title = match title {
                    Some(title) => title,
                    None if matches!(mode, external::AdoptMode::DeliverySandbox { .. }) => {
                        description
                            .and_then(|d| d.lines().next())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&adopt.branch)
                    }
                    None => return Err(no_open_pr_refusal(&adopt.branch, full_name)),
                };
                let target_base = adopt.base_branch.as_deref().unwrap_or(&repository.branch);
                if target_base == adopt.branch {
                    return Err(AppError::ConflictWithRecovery {
                        message: format!(
                            "{} cannot open a pull request into itself.",
                            adopt.branch
                        ),
                        recovery: format!(
                            "Push your work to a branch other than {target_base}, then raise again."
                        ),
                    });
                }
                if !app
                    .can_review_and_merge(repository.binder.installation_id as u64)
                    .await?
                {
                    return Err(AppError::ConflictWithRecovery {
                        message: format!(
                            "The connected GitHub App needs pull-request and contents write permission on {full_name}."
                        ),
                        recovery: "Ask an administrator to update the GitHub App permissions, or open the pull request on GitHub and raise again.".into(),
                    });
                }
                if reach < crate::github::repositories::Reach::Write {
                    return Err(AppError::ConflictWithRecovery {
                        message: format!(
                            "Your GitHub account does not have write access to {full_name}, so Studio cannot open a pull request as you."
                        ),
                        recovery: "Ask a repository admin for write access, or open the pull request on GitHub yourself and raise again.".into(),
                    });
                }
                let compare_files =
                    compare_preflight(pool, app, repository, token, target_base, adopt).await?;
                let compare_paths: Vec<&str> = compare_files
                    .iter()
                    .filter_map(|file| file["path"].as_str())
                    .collect();
                let pre_open_check = match mode {
                    external::AdoptMode::MemberMcp => {
                        crate::source::evidence_check::refusal(
                            &compare_paths,
                            adopt.media.len(),
                            0,
                            description,
                        )?;
                        None
                    }
                    external::AdoptMode::DeliverySandbox {
                        defer_if_short_of_evidence,
                    } => {
                        let check = crate::source::evidence_check::assess(
                            "pending",
                            &compare_paths,
                            adopt.media.len(),
                            description,
                        );
                        let short = match (check["attached"].as_u64(), check["required"].as_u64()) {
                            (Some(attached), Some(required)) => attached < required,
                            _ => false,
                        };
                        if defer_if_short_of_evidence && short {
                            return Ok(Ok(AdoptionOutcome::Deferred {
                                evidence_check: check,
                            }));
                        }
                        Some(check)
                    }
                };
                let pr_body = pr_body_with_thread_link(description, thread_url);
                let request = system_github_authority::wire::OpenPullRequest {
                    member: actor,
                    repository_id: repository.binder.repository_id as u64,
                    api: app.api().to_owned(),
                    full_name: current_name(pool, repository).await,
                    head: adopt.branch.clone(),
                    base: target_base.to_owned(),
                    title: title.to_owned(),
                    body: Some(pr_body),
                };
                use crate::github::access::OpenPullOutcome;
                match app.open_pull_request(&request).await? {
                    OpenPullOutcome::Opened(created) => {
                        opened = true;
                        let row = read_pr_raw(pool, app, repository, created.number, token).await?;
                        (Some(created.number), row)
                    }
                    OpenPullOutcome::AlreadyExists => {
                        let rows = list_open_pulls_for_head(
                            pool,
                            app,
                            repository,
                            token,
                            &adopt.branch,
                            Some(target_base),
                        )
                        .await?;
                        match rows.len() {
                            1 => (None, rows.into_iter().next().unwrap()),
                            n if n > 1 => {
                                return Err(AppError::ConflictWithRecovery {
                                    message: format!(
                                        "{} has more than one open pull request.",
                                        adopt.branch
                                    ),
                                    recovery: "Raise again with number=<n>.".into(),
                                });
                            }
                            _ => {
                                return Err(AppError::ConflictWithRecovery {
                                    message: format!(
                                        "A pull request for {} already existed on {full_name}, but is no longer open.",
                                        adopt.branch
                                    ),
                                    recovery: "Raise again to open or adopt the pull request."
                                        .into(),
                                });
                            }
                        }
                    }
                    OpenPullOutcome::Uncertain(error) => {
                        let rows = list_open_pulls_for_head(
                            pool,
                            app,
                            repository,
                            token,
                            &adopt.branch,
                            Some(target_base),
                        )
                        .await?;
                        match rows.len() {
                            1 => (None, rows.into_iter().next().unwrap()),
                            n if n > 1 => {
                                return Err(AppError::ConflictWithRecovery {
                                    message: format!(
                                        "{} has more than one open pull request.",
                                        adopt.branch
                                    ),
                                    recovery: "Raise again with number=<n>.".into(),
                                });
                            }
                            _ => return Err(error),
                        }
                    }
                    OpenPullOutcome::MustLinkGitHub => {
                        return Err(AppError::ConflictWithRecovery {
                            message: "Your GitHub sign-in is missing or expired, so Studio cannot open a pull request as you.".into(),
                            recovery: format!(
                                "Link your GitHub account again (read source for the link step), or open a pull request for {} in {full_name} yourself and raise again.",
                                adopt.branch
                            ),
                        });
                    }
                    OpenPullOutcome::Unsupported => {
                        if let Some(check) = pre_open_check {
                            return Ok(Ok(AdoptionOutcome::OpenUnsupported {
                                evidence_check: check,
                            }));
                        }
                        return Err(no_open_pr_refusal(&adopt.branch, full_name));
                    }
                    OpenPullOutcome::Refused => {
                        return Err(AppError::ConflictWithRecovery {
                            message: format!(
                                "GitHub refused to open a pull request from {} into {target_base} in {full_name}.",
                                adopt.branch
                            ),
                            recovery: format!(
                                "Check that {} is pushed with commits ahead of {target_base}, or open the pull request on GitHub and raise again.",
                                adopt.branch
                            ),
                        });
                    }
                    OpenPullOutcome::NotFound => {
                        return Err(AppError::ConflictWithRecovery {
                            message: format!(
                                "Your GitHub account cannot see {full_name} or branch {}.",
                                adopt.branch
                            ),
                            recovery: format!(
                                "Check your GitHub access to {full_name} and push {}, then raise again.",
                                adopt.branch
                            ),
                        });
                    }
                    OpenPullOutcome::Forbidden => {
                        return Err(AppError::ConflictWithRecovery {
                            message: format!(
                                "GitHub refused to open a pull request in {full_name} as your account."
                            ),
                            recovery: format!(
                                "Check your write access and GitHub App authorization for {full_name}, or open the pull request yourself and raise again."
                            ),
                        });
                    }
                }
            }
        }
    };

    let AdoptionCheck {
        number,
        row,
        merged_at,
    } = verify_adoption_row(row, repository, adopt, requested_number)?;
    // Only a member links work that is already merged; a delivery raises new work.
    if let Some(merged_at) = merged_at
        && matches!(mode, external::AdoptMode::DeliverySandbox { .. })
    {
        let title = row["title"].as_str().unwrap_or("Pull request").to_owned();
        return Ok(Err((number, merged_at, title, adopt.head_sha.clone())));
    }

    let files_path = format!("/pulls/{number}/files?per_page=100");
    let files = request(pool, app, repository, Method::GET, &files_path, token, None).await?;
    let files = project_files(&files)?;
    let projected = project(&row, repository, true);
    let url = projected.url.unwrap_or_else(|| {
        format!(
            "{}/{full_name}/pull/{number}",
            app.web().trim_end_matches('/')
        )
    });
    Ok(Ok(AdoptionOutcome::Verified(Verified {
        number: number.to_string(),
        url,
        title: projected.title,
        base_branch: projected.base_branch,
        body: truncated_body(&row),
        draft: row["draft"] == true,
        blockers: projected.blockers,
        files,
        opened,
        merged_at,
        merge_sha: projected.merge_sha,
    })))
}

/// Read the final commit of a merged pull request from this thread's bound branch or an adopted
/// pull request linked to this thread.
pub(crate) async fn thread_merge(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    url: &str,
) -> AppResult<Option<(String, String, String)>> {
    let Some((id, number)) = pull_request(state, org, project, url).await? else {
        return Ok(None);
    };
    let repository = selected(state, org, project, id).await?;
    let app = GitHubApp::configured().await?;
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let is_linked = change_link(&state.pool, project, id, number)
        .await?
        .is_some_and(|link| link.thread_id == thread);
    let pull = read_pr_for(&state.pool, &app, &repository, number, &token, is_linked).await?;
    let is_delivery = pull["head"]["ref"]
        .as_str()
        .is_some_and(|branch| crate::team_work::delivery_branch(branch, thread));
    if pull["number"].as_u64() != Some(number)
        || pull["merged_at"].as_str().is_none()
        || pull["head"]["repo"]["id"].as_i64() != Some(id)
        || (!is_delivery && !is_linked)
    {
        return Ok(None);
    }
    Ok(pull["merge_commit_sha"]
        .as_str()
        .filter(|commit| oid(commit))
        .map(|commit| {
            (
                id.to_string(),
                format!("github:{number}"),
                commit.to_owned(),
            )
        }))
}

pub(super) async fn detail(
    state: &AppState,
    org: Uuid,
    project_id: Uuid,
    id: i64,
    number: u64,
    details: bool,
) -> AppResult<Change> {
    let repository = selected(state, org, project_id, id).await?;
    let app = GitHubApp::configured().await?;
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let link = change_link(&state.pool, project_id, id, number).await?;
    let row = read_pr_for(
        &state.pool,
        &app,
        &repository,
        number,
        &token,
        link.is_some(),
    )
    .await?;
    let write = app
        .can_review_and_merge(repository.binder.installation_id as u64)
        .await?;
    let mut change = project(&row, &repository, write);
    if let Some(link) = &link {
        apply_link(&mut change, &row, link);
    }
    if details {
        attach_details_for(
            &state.pool,
            &app,
            &repository,
            number,
            &token,
            &mut change,
            link.is_some(),
        )
        .await?;
    }
    if let Some(link) = &link
        && change.state == "merged"
        && link.merged_at.is_none()
    {
        external::reconcile_merged(
            state,
            project_id,
            Host::Github,
            &id.to_string(),
            &number.to_string(),
            parsed_merged_at(&row),
            &change.title,
            &change.head_sha,
        )
        .await;
    }
    Ok(change)
}

pub(super) async fn accepted(
    state: &AppState,
    org: Uuid,
    project_id: Uuid,
    mut change: Change,
) -> AppResult<Change> {
    let id = change
        .repository_id
        .parse()
        .map_err(|_| AppError::NotFound)?;
    let repository = selected(state, org, project_id, id).await?;
    let app = GitHubApp::configured().await?;
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let value = request(
        &state.pool,
        &app,
        &repository,
        Method::GET,
        &format!("/commits/{}", change.head_sha),
        &token,
        None,
    )
    .await?;
    if value["sha"] != change.head_sha {
        return Err(stale());
    }
    if let Some(title) = value["commit"]["message"]
        .as_str()
        .and_then(|message| message.lines().next())
    {
        change.title = title.into();
    }
    change.files = Some(project_files(&value["files"])?);
    change.author = value["author"]["login"].as_str().map(str::to_owned);
    change.url = value["html_url"]
        .as_str()
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned);
    Ok(change)
}

fn project_files(files: &Value) -> AppResult<Vec<Value>> {
    Ok(files.as_array().ok_or_else(||AppError::Unavailable("GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App.".into()))?.iter().map(|file|json!({"path":file["filename"],"status":file["status"],"additions":file["additions"],"deletions":file["deletions"],"patch":file["patch"]})).collect())
}

#[cfg(test)]
async fn attach_details(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    change: &mut Change,
) -> AppResult<()> {
    attach_details_for(pool, app, repository, number, token, change, false).await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_pr_details(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    head_sha: &str,
    base_sha: Option<&str>,
    base_branch: &str,
    adopted: bool,
) -> AppResult<(super::cache::GithubPrDetails, bool)> {
    let files_path = format!("/pulls/{number}/files?per_page=100");
    let checks_path = format!("/commits/{head_sha}/check-runs?per_page=100");
    let statuses_path = format!("/commits/{head_sha}/status?per_page=100");
    let read = |suffix| request(pool, app, repository, Method::GET, suffix, token, None);
    let (files, checks, statuses) =
        tokio::join!(read(&files_path), read(&checks_path), read(&statuses_path));
    let files = project_files(&files?)?;
    let mut blockers = Vec::new();
    let mut blocks_approval = false;
    let check_result = match (checks, statuses) {
        (Ok(checks), Ok(statuses)) => evaluate_checks(
            &files,
            &checks,
            &statuses,
            &mut blockers,
            &mut blocks_approval,
        ),
        _ => Err(AppError::Unavailable(
            "GitHub check results are unavailable.".into(),
        )),
    };
    let (checks, checks_wait, degraded) = match check_result {
        Ok(projected) => {
            let wait = checks_wait::of(&projected);
            (projected, wait, false)
        }
        Err(_) => {
            blocks_approval = true;
            blockers.push(CHECKS_UNREADABLE.into());
            (
                vec![json!({"name":"GitHub checks","state":"pending"})],
                None,
                true,
            )
        }
    };
    // GitHub's file endpoint follows the PR head. Never return it beside a stale identity.
    let current = read_pr_for(pool, app, repository, number, token, adopted).await?;
    if current["head"]["sha"] != json!(head_sha)
        || current["base"]["sha"] != json!(base_sha)
        || current["base"]["ref"] != json!(base_branch)
    {
        return Err(stale());
    }
    Ok((
        super::cache::GithubPrDetails {
            files,
            checks,
            blockers,
            checks_wait,
            blocks_approval,
        },
        degraded,
    ))
}

const CHECKS_UNREADABLE: &str = "GitHub checks could not be verified. Check the connection's Checks and Commit statuses read permissions, then refresh.";

/// Reads the listed changes of one repository. Two calls to GitHub open it, so the changes of a
/// list share it.
pub(super) struct ListedReader {
    app: std::sync::Arc<GitHubApp>,
    repository: Repository,
    token: String,
}

impl ListedReader {
    pub(super) async fn open(
        state: &AppState,
        org: Uuid,
        project_id: Uuid,
        id: i64,
    ) -> AppResult<Self> {
        let repository = selected(state, org, project_id, id).await?;
        let app = GitHubApp::configured().await?;
        let token = app.review_token(&repository.binder.grant()?, false).await?;
        Ok(Self {
            app,
            repository,
            token,
        })
    }

    /// What stops one listed change at the head its list names: one round trip to GitHub, where
    /// `detail` makes several. Returns the checks it waits for and its other blockers.
    pub(super) async fn read(
        &self,
        pool: &sqlx::PgPool,
        number: u64,
        head_sha: &str,
    ) -> AppResult<(Option<checks_wait::ChecksWait>, Vec<String>)> {
        if !oid(head_sha) {
            return Err(stale());
        }
        let pr_path = format!("/pulls/{number}");
        let checks_path = format!("/commits/{head_sha}/check-runs?per_page=100");
        let statuses_path = format!("/commits/{head_sha}/status?per_page=100");
        let read = |suffix| {
            request(
                pool,
                &self.app,
                &self.repository,
                Method::GET,
                suffix,
                &self.token,
                None,
            )
        };
        let (pr, checks, statuses) =
            tokio::join!(read(&pr_path), read(&checks_path), read(&statuses_path));
        let pr = pr?;
        if pr["head"]["sha"] != json!(head_sha) {
            return Err(stale());
        }
        Ok(listed_stops(&pr, checks, statuses))
    }
}

/// The checks a listed change waits for, and the blockers only its own read shows.
fn listed_stops(
    pr: &Value,
    checks: AppResult<Value>,
    statuses: AppResult<Value>,
) -> (Option<checks_wait::ChecksWait>, Vec<String>) {
    let mut blockers = Vec::new();
    if pr["mergeable"] == false {
        blockers.push(MERGE_CONFLICT.into());
    }
    // `evaluate_checks` only counts the files; a page holds at most 100.
    let files = vec![Value::Null; pr["changed_files"].as_u64().unwrap_or(0).min(100) as usize];
    let read = checks.and_then(|checks| Ok((checks, statuses?)));
    let wait = read.and_then(|(checks, statuses)| {
        evaluate_checks(&files, &checks, &statuses, &mut blockers, &mut false)
    });
    match wait {
        Ok(checks) => (checks_wait::of(&checks), blockers),
        Err(_) => {
            blockers.push(CHECKS_UNREADABLE.into());
            (None, blockers)
        }
    }
}

fn apply_pr_details(change: &mut Change, details: super::cache::GithubPrDetails) {
    change.files = Some(details.files);
    change.checks = details.checks;
    change.blockers.extend(details.blockers);
    // The checks come last, so a more specific blocker leads. A closed or merged change waits for none.
    if let Some(wait) = details
        .checks_wait
        .filter(|_| matches!(change.state.as_str(), "pending" | "draft"))
    {
        let only = change.blockers.is_empty();
        change.blockers.push(wait.message.clone());
        change.checks_wait = (only && change.can_approve).then_some(wait);
    }
    if details.blocks_approval {
        change.can_approve = false;
    }
}

#[allow(clippy::too_many_arguments)]
async fn attach_details_for(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    change: &mut Change,
    adopted: bool,
) -> AppResult<()> {
    let (details, _) = fetch_pr_details(
        pool,
        app,
        repository,
        number,
        token,
        &change.head_sha,
        change.base_sha.as_deref(),
        &change.base_branch,
        adopted,
    )
    .await?;
    apply_pr_details(change, details);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn attach_details_cached(
    pool: &sqlx::PgPool,
    project_id: Uuid,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    change: &mut Change,
    adopted: bool,
) -> AppResult<()> {
    let epoch = super::cache::project_epoch(project_id);
    let key = super::cache::GithubPrDetailsKey {
        project: project_id,
        installation_id: repository.binder.installation_id,
        repository_id: repository.binder.repository_id,
        number,
        head_sha: change.head_sha.clone(),
        base_sha: change.base_sha.clone(),
        base_branch: change.base_branch.clone(),
    };
    let head_sha = change.head_sha.as_str();
    let base_sha = change.base_sha.as_deref();
    let base_branch = change.base_branch.as_str();
    let details = super::cache::get_or_fetch_github_pr_details(key, epoch, || {
        fetch_pr_details(
            pool,
            app,
            repository,
            number,
            token,
            head_sha,
            base_sha,
            base_branch,
            adopted,
        )
    })
    .await?;
    apply_pr_details(change, details);
    Ok(())
}

fn evaluate_checks(
    files: &[Value],
    checks: &Value,
    statuses: &Value,
    blockers: &mut Vec<String>,
    blocks_approval: &mut bool,
) -> AppResult<Vec<Value>> {
    let check_runs = checks["check_runs"].as_array().ok_or_else(|| {
        AppError::Unavailable(
            "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App."
                .into(),
        )
    })?;
    let commit_statuses = statuses["statuses"].as_array().ok_or_else(|| {
        AppError::Unavailable(
            "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App."
                .into(),
        )
    })?;
    let mut projected = check_runs
        .iter()
        .map(|check| {
            let state = if check["status"] != "completed" {
                "pending"
            } else if matches!(
                check["conclusion"].as_str(),
                Some("success" | "neutral" | "skipped")
            ) {
                "passed"
            } else {
                "failed"
            };
            let mut projected = json!({"name":check["name"],"state":state});
            if state == "failed"
                && let Some(reason) = checks_wait::run_reason(check)
            {
                projected["reason"] = json!(reason);
            }
            projected
        })
        .collect::<Vec<_>>();
    projected.extend(commit_statuses.iter().map(|status| {
        let state = match status["state"].as_str() {
            Some("success") => "passed",
            Some("failure" | "error") => "failed",
            _ => "pending",
        };
        let mut projected = json!({"name":status["context"],"state":state});
        if state == "failed"
            && let Some(reason) = checks_wait::status_reason(status)
        {
            projected["reason"] = json!(reason);
        }
        projected
    }));
    if projected.iter().any(|check| check["state"] != "passed") {
        // Named by `checks_wait`, after every more specific blocker.
        *blocks_approval = true;
    }
    if checks["total_count"].as_u64().unwrap_or(0) > 100
        || statuses["total_count"].as_u64().unwrap_or(0) > 100
        || files.len() == 100
    {
        blockers.push(
            "This change exceeds the review limit. Review all files and checks on GitHub.".into(),
        );
        *blocks_approval = true;
    }
    Ok(projected)
}

fn method(metadata: &Value, requested: Option<&str>) -> AppResult<String> {
    let options = [
        ("squash", "allow_squash_merge"),
        ("merge", "allow_merge_commit"),
        ("rebase", "allow_rebase_merge"),
    ];
    options
        .into_iter()
        .find(|(name, flag)| {
            requested.is_none_or(|value| value == *name) && metadata[*flag] == true
        })
        .map(|(name, _)| name.into())
        .ok_or_else(|| {
            AppError::Conflict("No permitted merge method is available for this repository.".into())
        })
}

pub(super) async fn approve(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project_id: Uuid,
    id: i64,
    number: u64,
    input: ApprovalInput,
) -> AppResult<Change> {
    let repository = selected(state, org, project_id, id).await?;
    // The approval names the App's bot, so the App is learned again.
    let app = GitHubApp::current().await?;
    let token = app.review_token(&repository.binder.grant()?, true).await?;
    approve_with(
        Review {
            state,
            actor,
            org,
            project_id,
            repository: &repository,
            number,
            app: &app,
            token: &token,
        },
        input,
    )
    .await
}

#[derive(Clone, Copy)]
struct Review<'a> {
    state: &'a AppState,
    actor: Uuid,
    org: Uuid,
    project_id: Uuid,
    repository: &'a Repository,
    number: u64,
    app: &'a GitHubApp,
    token: &'a str,
}

async fn approve_with(context: Review<'_>, input: ApprovalInput) -> AppResult<Change> {
    let Review {
        state,
        actor,
        project_id,
        repository,
        number,
        app,
        token,
        ..
    } = context;
    let id = repository.binder.repository_id;
    let base = input
        .base_sha
        .as_deref()
        .filter(|value| oid(value))
        .ok_or_else(stale)?;
    if !oid(&input.head_sha) {
        return Err(stale());
    }
    let metadata = request(&state.pool, app, repository, Method::GET, "", token, None).await?;
    let merge_method = method(&metadata, input.merge_method.as_deref())?;
    let change_id = format!("github:{id}:{number}");
    sqlx::query("INSERT INTO source_review_operations(id,project_id,actor_id,change_id,head_sha,base_sha,merge_method) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(id) DO NOTHING")
        .bind(input.operation_id).bind(project_id).bind(actor).bind(&change_id).bind(&input.head_sha).bind(base).bind(&merge_method).execute(&state.pool).await?;
    let reviewed = Reviewed {
        operation: input.operation_id,
        head: &input.head_sha,
        base,
        merge_method: &merge_method,
    };
    let claim = claim(&context, &change_id, &reviewed).await?;
    let result = approve_claimed(&context, &reviewed, claim).await;
    if result.is_err()
        && let Err(error) = release(state, input.operation_id, claim).await
    {
        tracing::warn!(%error, "Studio could not release an approval claim; it expires on its own");
    }
    result
}

/// How long a claim keeps other approvals of its change out. It is longer than all the
/// GitHub calls of one approval (each bounded at 20 s), so only a claim left by a Studio
/// that stopped mid-call expires; the next approval then reads GitHub again.
const CLAIM_LEASE_SECS: f64 = 300.0;

/// The inputs an approval operation was created with.
struct Reviewed<'a> {
    operation: Uuid,
    head: &'a str,
    base: &'a str,
    merge_method: &'a str,
}

/// Claims the change for this approval in one short transaction, with no GitHub call in it.
/// The per-change advisory lock makes the check and the claim one step against other
/// approvals; a fresh claim held by any operation of the change, this one included, makes
/// this approval lose at once.
async fn claim(context: &Review<'_>, change_id: &str, reviewed: &Reviewed<'_>) -> AppResult<Uuid> {
    let Review {
        state,
        actor,
        org,
        project_id,
        repository,
        ..
    } = *context;
    let mut tx = state.pool.begin().await?;
    match state
        .authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await
    {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => {
            state
                .authz
                .check_in_tx(&mut tx, actor, org, project_id, "git_merge")
                .await?;
        }
        Err(error) => return Err(error),
    }
    // The source must still be selected when the approval starts. Configuration changes
    // take an exclusive project lock before switching sources.
    let selected: Option<i64> = sqlx::query_scalar("SELECT r.repository_id FROM project_repositories r JOIN projects p ON p.id=r.project_id JOIN github_installations i ON i.org_id=r.org_id AND i.installation_id=r.installation_id WHERE r.project_id=$1 AND r.org_id=$2 AND r.repository_id=$3 AND r.installation_id=$4 AND p.archived_at IS NULL AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected) FOR SHARE OF p,r,i")
        .bind(project_id).bind(org).bind(repository.binder.repository_id).bind(repository.binder.installation_id).fetch_optional(&mut *tx).await?;
    if selected.is_none() {
        return Err(AppError::NotFound);
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("source-review:{project_id}:{change_id}"))
        .execute(&mut *tx)
        .await?;
    let operation = sqlx::query("SELECT * FROM source_review_operations WHERE id=$1 FOR UPDATE")
        .bind(reviewed.operation)
        .fetch_one(&mut *tx)
        .await?;
    if operation.get::<Uuid, _>("project_id") != project_id
        || operation.get::<Uuid, _>("actor_id") != actor
        || operation.get::<String, _>("change_id") != change_id
        || operation.get::<String, _>("head_sha") != reviewed.head
        || operation.get::<String, _>("base_sha") != reviewed.base
        || operation.get::<String, _>("merge_method") != reviewed.merge_method
    {
        return Err(AppError::Conflict(
            "The approval operation was already used for different inputs.".into(),
        ));
    }
    let busy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_review_operations WHERE project_id=$1 AND change_id=$2 AND claim IS NOT NULL AND claimed_at>now()-make_interval(secs=>$3))")
        .bind(project_id).bind(change_id).bind(CLAIM_LEASE_SECS).fetch_one(&mut *tx).await?;
    if busy {
        return Err(AppError::Conflict(
            "Another approval of this change is in progress. Refresh the change in a moment."
                .into(),
        ));
    }
    let claim = Uuid::new_v4();
    sqlx::query("UPDATE source_review_operations SET claim=$2,claimed_at=now() WHERE id=$1")
        .bind(reviewed.operation)
        .bind(claim)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(claim)
}

/// Clears this approval's claim, so a retry starts at once. A claim another approval took
/// over, or one the recorded merge cleared, is left as it is.
async fn release(state: &AppState, operation: Uuid, claim: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE source_review_operations SET claim=NULL,claimed_at=NULL WHERE id=$1 AND claim=$2",
    )
    .bind(operation)
    .bind(claim)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// The GitHub calls of a claimed approval, with no transaction open, then the merge
/// recorded in one short transaction.
async fn approve_claimed(
    context: &Review<'_>,
    reviewed: &Reviewed<'_>,
    claim: Uuid,
) -> AppResult<Change> {
    let Review {
        state,
        actor,
        project_id,
        repository,
        number,
        app,
        token,
        ..
    } = *context;
    let adopted = change_link(
        &state.pool,
        project_id,
        repository.binder.repository_id,
        number,
    )
    .await?
    .is_some();
    let current = read_pr_for(&state.pool, app, repository, number, token, adopted).await?;
    if current["merged"] == true {
        if current["head"]["sha"] != reviewed.head {
            return Err(stale());
        }
        let merged = Merged {
            sha: current["merge_commit_sha"].as_str(),
            head_ref: own_head_ref(&current, repository),
            title: current["title"].as_str().unwrap_or("Pull request"),
            merged_at: parsed_merged_at(&current),
            fresh: false,
        };
        record(context, reviewed, claim, merged).await?;
        record_merge(state, project_id, repository, app, token, &current).await?;
        return Ok(project(&current, repository, true));
    }
    if current["head"]["sha"] != reviewed.head || current["base"]["sha"] != reviewed.base {
        return Err(stale());
    }
    let mut change = project(&current, repository, true);
    attach_details_for(
        &state.pool,
        app,
        repository,
        number,
        token,
        &mut change,
        adopted,
    )
    .await?;
    if !change.can_approve {
        return Err(AppError::Conflict(change.blockers.join(" ")));
    }
    let marker = format!("Studio approval {} by {}", reviewed.operation, actor);
    ensure_review(
        &state.pool,
        app,
        repository,
        number,
        token,
        reviewed.head,
        &marker,
    )
    .await?;
    sqlx::query("UPDATE source_review_operations SET stage='reviewed',updated_at=now() WHERE id=$1 AND claim=$2 AND stage<>'merged'")
        .bind(reviewed.operation)
        .bind(claim)
        .execute(&state.pool)
        .await?;
    // Re-read immediately before the guarded merge. GitHub remains the branch-policy authority.
    let current = read_pr_for(&state.pool, app, repository, number, token, adopted).await?;
    if current["head"]["sha"] != reviewed.head
        || current["base"]["sha"] != reviewed.base
        || current["base"]["ref"] != json!(change.base_branch)
    {
        return Err(stale());
    }
    let merged = request(
        &state.pool,
        app,
        repository,
        Method::PUT,
        &format!("/pulls/{number}/merge"),
        token,
        Some(&json!({"sha":reviewed.head,"merge_method":reviewed.merge_method})),
    )
    .await?;
    if merged["merged"] != true {
        return Err(AppError::Conflict(
            "GitHub has not merged this change. Refresh its required reviews and checks.".into(),
        ));
    }
    let outcome = Merged {
        sha: merged["sha"].as_str(),
        head_ref: own_head_ref(&current, repository),
        title: current["title"].as_str().unwrap_or("Pull request"),
        merged_at: Utc::now(),
        fresh: true,
    };
    record(context, reviewed, claim, outcome).await?;
    let result = read_pr_for(&state.pool, app, repository, number, token, adopted).await?;
    record_merge(state, project_id, repository, app, token, &result).await?;
    Ok(project(&result, repository, true))
}

/// A merge GitHub reports for the claimed change.
struct Merged<'a> {
    sha: Option<&'a str>,
    head_ref: Option<&'a str>,
    title: &'a str,
    merged_at: DateTime<Utc>,
    /// This approval merged it, rather than reading an earlier merge.
    fresh: bool,
}

/// Records the merge and clears the claim in one short transaction. A merge on GitHub is
/// a fact, so it is recorded even if the claim expired and another approval took it over.
async fn record(
    context: &Review<'_>,
    reviewed: &Reviewed<'_>,
    claim: Uuid,
    merged: Merged<'_>,
) -> AppResult<()> {
    let Review {
        state,
        actor,
        org,
        project_id,
        repository,
        number,
        app,
        ..
    } = *context;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT 1 FROM source_review_operations WHERE id=$1 FOR UPDATE")
        .bind(reviewed.operation)
        .execute(&mut *tx)
        .await?;
    let merged_threads = finish(
        &mut tx,
        project_id,
        reviewed.operation,
        merged.sha,
        merged.head_ref,
        (
            repository.binder.repository_id,
            number,
            actor,
            merged.title,
            reviewed.head,
            merged.merged_at,
        ),
    )
    .await?;
    if merged.fresh {
        crate::authz::Authorization::audit_in_tx(&mut tx,org,actor,project_id,"source.approve",json!({"provider":"github","operationId":reviewed.operation,"headSha":reviewed.head,"actor":format!("{}[bot]",app.slug)})).await?;
    }
    sqlx::query(
        "UPDATE source_review_operations SET claim=NULL,claimed_at=NULL WHERE id=$1 AND claim=$2",
    )
    .bind(reviewed.operation)
    .bind(claim)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for thread_id in merged_threads {
        crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
    }
    Ok(())
}

async fn record_merge(
    state: &AppState,
    project_id: Uuid,
    repository: &Repository,
    app: &GitHubApp,
    token: &str,
    pull: &Value,
) -> AppResult<()> {
    let commit = pull["merge_commit_sha"]
        .as_str()
        .filter(|value| oid(value))
        .ok_or_else(stale)?;
    let merged_at = pull["merged_at"]
        .as_str()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .ok_or_else(stale)?
        .with_timezone(&chrono::Utc);
    let object = request(
        &state.pool,
        app,
        repository,
        Method::GET,
        &format!("/git/commits/{commit}"),
        token,
        None,
    )
    .await?;
    let tree = object["tree"]["sha"]
        .as_str()
        .filter(|value| oid(value))
        .ok_or_else(stale)?;
    if object["sha"] != commit {
        return Err(stale());
    }
    let base_branch = pull["base"]["ref"]
        .as_str()
        .filter(|branch| crate::source::config::valid_branch(branch))
        .unwrap_or(&repository.branch);
    let _ = crate::source::revisions::record(
        &state.pool,
        project_id,
        &crate::source::revisions::Observation {
            provider: crate::source::Provider::Github,
            repository_id: repository.binder.repository_id.to_string(),
            branch_ref: format!("refs/heads/{base_branch}"),
            commit_sha: commit.into(),
            tree_sha: tree.into(),
            approval_reference: format!("github:{}", pull["number"].as_u64().ok_or_else(stale)?),
            merged_at,
        },
    )
    .await?;
    Ok(())
}

/// The pull request's head branch when that branch is in `repository` itself. A fork's
/// branch name says nothing about a thread (`is_thread_pr`).
fn own_head_ref<'a>(pull: &'a Value, repository: &Repository) -> Option<&'a str> {
    (pull["head"]["repo"]["id"].as_i64() == Some(repository.binder.repository_id))
        .then(|| pull["head"]["ref"].as_str())
        .flatten()
        .filter(|branch| !branch.is_empty())
}

/// Records the merge with the pull request's head branch, which names its delivery thread
/// (`team_work::delivery_branch`): a thread's attention reads it to tell that the thread's
/// pull request is merged (`team_work/attention.rs`), and the merge ends that thread's
/// work if it still runs (`team_work::end_merged_in_tx`). A replayed approval ends nothing:
/// its merge was recorded before, and the thread may since work on a follow-up. `updated_at`
/// stays the time of the merge when an approval is replayed, because attention compares it
/// with later retries.
async fn finish(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    id: Uuid,
    sha: Option<&str>,
    head_ref: Option<&str>,
    external_meta: (i64, u64, Uuid, &str, &str, DateTime<Utc>),
) -> AppResult<Vec<Uuid>> {
    let (repo_id, number, actor, title, head, merged_at) = external_meta;
    let stage: String =
        sqlx::query_scalar("SELECT stage FROM source_review_operations WHERE id=$1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    sqlx::query("UPDATE source_review_operations SET stage='merged',merge_sha=$2,head_ref=COALESCE($3,head_ref),updated_at=CASE WHEN stage='merged' THEN updated_at ELSE now() END WHERE id=$1").bind(id).bind(sha).bind(head_ref).execute(&mut **tx).await?;
    let mut dirty_threads = Vec::new();
    if stage != "merged"
        && let Some(branch) = head_ref
    {
        dirty_threads = crate::team_work::end_merged_in_tx(
            tx,
            project,
            crate::team_work::MergedChange::PullRequest(branch),
        )
        .await?;
    }
    if let Some(external_thread) = external::record_merged_in_tx(
        tx,
        project,
        Host::Github,
        &repo_id.to_string(),
        &number.to_string(),
        merged_at,
        Some(actor),
        Some(title),
        head,
    )
    .await?
        && !dirty_threads.contains(&external_thread)
    {
        dirty_threads.push(external_thread);
    }
    Ok(dirty_threads)
}

async fn ensure_review(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    head: &str,
    marker: &str,
) -> AppResult<()> {
    let path = format!("/pulls/{number}/reviews");
    // The stable marker reconciles a lost review response before another write.
    for page in 1..=10 {
        let reviews = request(
            pool,
            app,
            repository,
            Method::GET,
            &format!("{path}?per_page=100&page={page}"),
            token,
            None,
        )
        .await?;
        let reviews = reviews.as_array().ok_or_else(|| {
            AppError::Unavailable(
                "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App.".into(),
            )
        })?;
        if reviews.iter().any(|r| {
            r["commit_id"] == head
                && r["state"] == "APPROVED"
                && r["body"] == marker
                && r["user"]["login"] == format!("{}[bot]", app.slug)
        }) {
            return Ok(());
        }
        if reviews.len() < 100 {
            request(
                pool,
                app,
                repository,
                Method::POST,
                &path,
                token,
                Some(&json!({"commit_id":head,"event":"APPROVE","body":marker})),
            )
            .await?;
            return Ok(());
        }
    }
    Err(AppError::Conflict(
        "This pull request has too many reviews to safely reconcile. Review it on GitHub.".into(),
    ))
}

#[cfg(test)]
#[path = "github_tests.rs"]
mod integration_tests;

#[cfg(test)]
#[path = "github_claim_tests.rs"]
mod claim_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_merge_method_respects_repository_policy() {
        assert_eq!(
            method(
                &json!({"allow_squash_merge":true,"allow_merge_commit":true}),
                None
            )
            .unwrap(),
            "squash"
        );
        assert_eq!(
            method(&json!({"allow_rebase_merge":true}), None).unwrap(),
            "rebase"
        );
        assert!(method(&json!({"allow_rebase_merge":true}), Some("merge")).is_err());
    }
    #[test]
    fn source_identity_and_capability_guard_actions() {
        let repo = Repository {
            binder: crate::github::authority::BinderRow {
                repository_id: 9,
                installation_id: 1,
                full_name: "owner/repo".into(),
                added_by: None,
                github_user_id: None,
                login: None,
            },
            branch: "main".into(),
        };
        let row = json!({"number":7,"head":{"sha":"a".repeat(40),"ref":"change"},"base":{"repo":{"id":9},"ref":"main"},"state":"open","draft":false});
        assert!(valid_pr(&row, &repo));
        assert!(!project(&row, &repo, false).can_approve);
        assert!(project(&row, &repo, true).can_approve);
        // Only a branch in the repository itself is recorded as the pull request's head.
        assert_eq!(own_head_ref(&row, &repo), None);
        let mut own = row.clone();
        own["head"]["repo"]["id"] = json!(9);
        assert_eq!(own_head_ref(&own, &repo), Some("change"));
        own["head"]["repo"]["id"] = json!(10);
        assert_eq!(own_head_ref(&own, &repo), None);
        let mut other = row;
        other["base"]["repo"]["id"] = json!(10);
        assert!(!valid_pr(&other, &repo));
    }

    #[test]
    fn checks_block_after_every_more_specific_blocker_and_only_an_open_change() {
        let repo = Repository {
            binder: crate::github::authority::BinderRow {
                repository_id: 9,
                installation_id: 1,
                full_name: "owner/repo".into(),
                added_by: None,
                github_user_id: None,
                login: None,
            },
            branch: "main".into(),
        };
        // As GitHub answered for a blocked Vercel deployment.
        let checks = json!({"total_count":1,"check_runs":[{"name":"Vercel Preview Comments","status":"completed","conclusion":"success","output":{"title":"No unresolved feedback"}}]});
        let statuses = json!({"total_count":1,"statuses":[{"context":"Vercel – noodler","state":"failure","description":"Deployment was blocked"}]});
        let read = |row: Value, write: bool, files: usize| {
            let files = vec![json!({"path":"a"}); files];
            let (mut blockers, mut blocks_approval) = (Vec::new(), false);
            let checks = evaluate_checks(
                &files,
                &checks,
                &statuses,
                &mut blockers,
                &mut blocks_approval,
            )
            .unwrap();
            assert!(blocks_approval, "a failed check still blocks approval");
            let checks_wait = checks_wait::of(&checks);
            let mut change = project(&row, &repo, write);
            apply_pr_details(
                &mut change,
                super::super::cache::GithubPrDetails {
                    files,
                    checks,
                    blockers,
                    checks_wait,
                    blocks_approval,
                },
            );
            assert!(!change.can_approve);
            change
        };
        let row = |extra: Value| {
            let mut row = json!({"number":7,"head":{"sha":"a".repeat(40),"ref":"change"},"base":{"repo":{"id":9},"ref":"main"},"state":"open","draft":false,"mergeable":true});
            for (key, value) in extra.as_object().unwrap() {
                row[key] = value.clone();
            }
            row
        };
        const FAILED: &str = "Checks failed: Vercel – noodler (Deployment was blocked). The change can merge after all checks pass.";
        let failed = read(row(json!({})), true, 1);
        assert_eq!(failed.blockers, [FAILED]);
        assert!(failed.checks_wait.unwrap().can_approve);
        for (change, first) in [
            (read(row(json!({"draft":true})), true, 1), "still a draft"),
            (
                read(row(json!({"mergeable":false})), true, 1),
                "merge conflict",
            ),
            (read(row(json!({})), false, 1), "GitHub App needs"),
            (read(row(json!({})), true, 100), "review limit"),
        ] {
            assert!(change.blockers[0].contains(first), "{:?}", change.blockers);
            assert_eq!(change.blockers.last().unwrap(), FAILED);
            assert!(
                change.checks_wait.is_none(),
                "{first}: more than checks stop it"
            );
        }
        // Nothing waits on the checks of a change that already merged.
        let merged = read(row(json!({"state":"closed","merged":true})), true, 1);
        assert!(merged.blockers.is_empty() && merged.checks_wait.is_none());
    }

    #[test]
    fn a_listed_change_shows_the_blockers_its_own_read_shows() {
        let runs = || {
            Ok(
                json!({"total_count":1,"check_runs":[{"name":"build","status":"completed","conclusion":"failure"}]}),
            )
        };
        let none = || Ok(json!({"total_count":0,"statuses":[]}));
        let (wait, blockers) =
            listed_stops(&json!({"mergeable":true,"changed_files":3}), runs(), none());
        assert!(wait.unwrap().message.starts_with("Checks failed: build."));
        assert!(blockers.is_empty());
        let (_, blockers) = listed_stops(
            &json!({"mergeable":false,"changed_files":240}),
            runs(),
            none(),
        );
        assert_eq!(blockers[0], MERGE_CONFLICT);
        assert!(blockers[1].contains("review limit"));
        let (wait, blockers) = listed_stops(&json!({}), runs(), Err(AppError::Forbidden));
        assert!(wait.is_none());
        assert_eq!(blockers, [CHECKS_UNREADABLE]);
    }

    #[test]
    fn verify_adoption_row_enforces_guards_and_accepts_draft() {
        let repo = Repository {
            binder: crate::github::authority::BinderRow {
                repository_id: 9,
                installation_id: 1,
                full_name: "owner/repo".into(),
                added_by: None,
                github_user_id: None,
                login: None,
            },
            branch: "main".into(),
        };
        let head = "a".repeat(40);
        let adopt = Adopt {
            operation_id: Uuid::new_v4(),
            thread_id: Uuid::new_v4(),
            repository_id: "9".into(),
            number: Some("7".into()),
            branch: "edwin/topic".into(),
            base_branch: None,
            head_sha: head.clone(),
            title: None,
            description: None,
            media: Vec::new(),
        };
        let base_row = || {
            json!({
                "number": 7,
                "title": "Add widget",
                "state": "open",
                "draft": false,
                "merged": false,
                "merged_at": null,
                "head": {"sha": head, "ref": "edwin/topic", "repo": {"id": 9}},
                "base": {"ref": "main", "repo": {"id": 9}},
            })
        };

        // Draft is accepted.
        let mut draft = base_row();
        draft["draft"] = json!(true);
        assert!(matches!(
            verify_adoption_row(draft, &repo, &adopt, Some(7)),
            Ok(AdoptionCheck {
                number: 7,
                merged_at: None,
                ..
            })
        ));

        // Stacked same-repo PR (base.ref != repository.branch) is accepted for adoption,
        // surfaces its actual base.ref, and stays refused by non-adopted `valid_pr`.
        let mut stacked = base_row();
        stacked["base"]["ref"] = json!("feat/part-1");
        assert!(!valid_pr(&stacked, &repo));
        assert!(valid_adopted_pr(&stacked, &repo));
        assert_eq!(project(&stacked, &repo, true).base_branch, "feat/part-1");
        assert!(matches!(
            verify_adoption_row(stacked, &repo, &adopt, Some(7)),
            Ok(AdoptionCheck {
                number: 7,
                merged_at: None,
                ..
            })
        ));

        // Fork head is still strictly refused.
        let mut fork = base_row();
        fork["head"]["repo"]["id"] = json!(99);
        assert!(!valid_adopted_pr(&fork, &repo));
        assert!(matches!(
            verify_adoption_row(fork, &repo, &adopt, Some(7)),
            Err(AppError::ConflictWithRecovery { .. })
        ));

        // Cross-repo base is refused.
        let mut cross_base = base_row();
        cross_base["base"]["repo"]["id"] = json!(99);
        assert!(!valid_adopted_pr(&cross_base, &repo));
        assert!(matches!(
            verify_adoption_row(cross_base, &repo, &adopt, Some(7)),
            Err(AppError::ConflictWithRecovery { .. })
        ));

        // Self-targeting (base.ref == head.ref) is refused.
        let mut self_target = base_row();
        self_target["base"]["ref"] = json!("edwin/topic");
        assert!(!valid_adopted_pr(&self_target, &repo));
        assert!(matches!(
            verify_adoption_row(self_target, &repo, &adopt, Some(7)),
            Err(AppError::ConflictWithRecovery { .. })
        ));

        // Empty or invalid base.ref is refused.
        for bad_base in ["", "../escape", "-leading-dash"] {
            let mut bad = base_row();
            bad["base"]["ref"] = json!(bad_base);
            assert!(!valid_adopted_pr(&bad, &repo), "bad base: {bad_base}");
            assert!(matches!(
                verify_adoption_row(bad, &repo, &adopt, Some(7)),
                Err(AppError::ConflictWithRecovery { .. })
            ));
        }

        // Head moved is refused.
        let mut moved = base_row();
        moved["head"]["sha"] = json!("b".repeat(40));
        assert!(matches!(
            verify_adoption_row(moved, &repo, &adopt, Some(7)),
            Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("is now at")
        ));

        // Closed (not merged) is refused.
        let mut closed = base_row();
        closed["state"] = json!("closed");
        assert!(matches!(
            verify_adoption_row(closed, &repo, &adopt, Some(7)),
            Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("is closed")
        ));

        // Merged is accepted, with the merge time GitHub gives.
        let mut merged = base_row();
        merged["state"] = json!("closed");
        merged["merged"] = json!(true);
        merged["merged_at"] = json!("2026-12-07T00:00:00Z");
        assert!(matches!(
            verify_adoption_row(merged.clone(), &repo, &adopt, Some(7)),
            Ok(AdoptionCheck {
                number: 7,
                merged_at: Some(_),
                ..
            })
        ));

        // A merged one is still checked against the branch and head the caller named.
        for (field, value, says) in [
            ("sha", "b".repeat(40), "is now at"),
            ("ref", "edwin/other".to_owned(), "is not from branch"),
        ] {
            let mut other = merged.clone();
            other["head"][field] = json!(value);
            assert!(matches!(
                verify_adoption_row(other, &repo, &adopt, Some(7)),
                Err(AppError::ConflictWithRecovery { message, .. }) if message.contains(says)
            ));
        }
    }

    #[test]
    fn pr_body_with_thread_link_appends_once_and_handles_empty() {
        let url = "https://foundry.tryhamster.com/threads/a76f7ac3-1025-4564-9897-2c12454433da";
        assert_eq!(
            pr_body_with_thread_link(None, url),
            format!("Thread: {url}")
        );
        assert_eq!(
            pr_body_with_thread_link(Some("   "), url),
            format!("Thread: {url}")
        );
        assert_eq!(
            pr_body_with_thread_link(Some("Summary line."), url),
            format!("Summary line.\n\nThread: {url}")
        );
        let already = format!("Summary.\n\nThread: {url}");
        assert_eq!(pr_body_with_thread_link(Some(&already), url), already);
    }

    #[tokio::test]
    async fn phase3a_studio_opens_github_prs_end_to_end_http_runtime_verification() {
        use axum::{
            Json, Router,
            extract::{Path as AxumPath, Query as AxumQuery},
            http::StatusCode,
            response::IntoResponse,
            routing::{any, get, post},
        };
        use std::sync::{Arc, Mutex};
        use system_github_authority::wire::{self, Refusal};

        #[derive(Default)]
        struct MockState {
            pulls: Vec<Value>,
            compare_status: u16,
            ahead_by: u64,
            compare_head_sha: String,
            compare_files: Vec<Value>,
            open_mode: &'static str,
            open_calls: usize,
            last_open_request: Option<wire::OpenPullRequest>,
            compare_calls: usize,
            last_compare_path: Option<String>,
            pr_head_override: Option<String>,
        }

        let head = "a".repeat(40);
        let moved_head = "b".repeat(40);
        let state = Arc::new(Mutex::new(MockState {
            pulls: Vec::new(),
            compare_status: 200,
            ahead_by: 1,
            compare_head_sha: head.clone(),
            compare_files: vec![json!({
                "filename": "src/lib.rs",
                "status": "modified",
                "additions": 10,
                "deletions": 2,
                "patch": "@@ -1 +1 @@\n-old\n+new"
            })],
            open_mode: "create",
            ..Default::default()
        }));

        // 1. Mock GitHub REST API server (real HTTP over loopback)
        let gh_router = Router::new().route(
            "/{*path}",
            any({
                let state = state.clone();
                move |AxumPath(path): AxumPath<String>,
                      AxumQuery(query): AxumQuery<HashMap<String, String>>| async move {
                    let mut st = state.lock().unwrap();
                    if path.contains("/compare/") {
                        st.compare_calls += 1;
                        st.last_compare_path = Some(path.clone());
                        if st.compare_status == 404 {
                            return StatusCode::NOT_FOUND.into_response();
                        }
                        let commits = if st.ahead_by > 0 {
                            vec![json!({"sha": st.compare_head_sha})]
                        } else {
                            Vec::new()
                        };
                        return Json(json!({
                            "ahead_by": st.ahead_by,
                            "total_commits": st.ahead_by,
                            "commits": commits,
                            "files": st.compare_files,
                        }))
                        .into_response();
                    }
                    if path.ends_with("/pulls") {
                        let base_filter = query.get("base").map(String::as_str);
                        let matched: Vec<Value> = st
                            .pulls
                            .iter()
                            .filter(|pr| {
                                base_filter.is_none_or(|b| pr["base"]["ref"].as_str() == Some(b))
                            })
                            .cloned()
                            .collect();
                        return Json(matched).into_response();
                    }
                    if path.ends_with("/files") {
                        return Json(st.compare_files.clone()).into_response();
                    }
                    if let Some(num_str) = path.rsplit("/pulls/").next()
                        && let Ok(num) = num_str.parse::<u64>()
                    {
                        if let Some(mut pr) = st
                            .pulls
                            .iter()
                            .find(|p| p["number"].as_u64() == Some(num))
                            .cloned()
                        {
                            if let Some(override_sha) = &st.pr_head_override {
                                pr["head"]["sha"] = json!(override_sha);
                            }
                            return Json(pr).into_response();
                        }
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                }
            }),
        );
        let gh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_api = format!("http://{}", gh_listener.local_addr().unwrap());
        let gh_server =
            tokio::spawn(async move { axum::serve(gh_listener, gh_router).await.unwrap() });

        // 2. Mock sandbox-access server (real HTTP over loopback + real Zitadel bearer fixture)
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let sa_router = Router::new()
            .route(
                wire::route::INSTALLATION,
                get(|| async {
                    Json(json!({
                        "id": 1,
                        "app_id": 1,
                        "account": {"login": "owner", "type": "Organization"},
                        "permissions": {"contents": "write", "pull_requests": "write"}
                    }))
                }),
            )
            .route(
                wire::route::PULLS,
                post({
                    let state = state.clone();
                    let head = head.clone();
                    move |Json(req): Json<wire::OpenPullRequest>| async move {
                        let mut st = state.lock().unwrap();
                        st.open_calls += 1;
                        st.last_open_request = Some(req.clone());
                        let make_pr = |number: u64, req: &wire::OpenPullRequest| {
                            json!({
                                "number": number,
                                "title": req.title,
                                "body": req.body.clone().unwrap_or_default(),
                                "html_url": format!("https://github.com/{}/pull/{number}", req.full_name),
                                "state": "open",
                                "draft": false,
                                "merged": false,
                                "merged_at": null,
                                "head": {"sha": head, "ref": req.head, "repo": {"id": req.repository_id}},
                                "base": {"sha": "c".repeat(40), "ref": req.base, "repo": {"id": req.repository_id}},
                                "user": {"login": "edwin"}
                            })
                        };
                        match st.open_mode {
                            "create" => {
                                let num = 100 + st.open_calls as u64;
                                let pr = make_pr(num, &req);
                                st.pulls.push(pr);
                                Json(wire::OpenedPullRequest {
                                    number: num,
                                    url: format!("https://github.com/{}/pull/{num}", req.full_name),
                                    author_id: 42,
                                })
                                .into_response()
                            }
                            "race_422" => {
                                // Simulate another caller having just created PR #77 right before our POST.
                                let pr = make_pr(77, &req);
                                st.pulls.push(pr);
                                (
                                    Refusal::PullRequestExists.status(),
                                    Json(json!({"error": {"code": Refusal::PullRequestExists.code()}})),
                                )
                                    .into_response()
                            }
                            "timeout_503_created" => {
                                // Simulate GitHub creating PR #88 before sandbox-access timed out (503).
                                let pr = make_pr(88, &req);
                                st.pulls.push(pr);
                                (
                                    Refusal::GitHubUnavailable.status(),
                                    Json(json!({"error": {"code": Refusal::GitHubUnavailable.code()}})),
                                )
                                    .into_response()
                            }
                            "legacy_404" => StatusCode::NOT_FOUND.into_response(),
                            "unusable_token" => (
                                Refusal::MemberCredentialUnusable.status(),
                                Json(json!({"error": {"code": Refusal::MemberCredentialUnusable.code()}})),
                            )
                                .into_response(),
                            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                        }
                    }
                }),
            );
        let sa_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sa_endpoint = format!("http://{}", sa_listener.local_addr().unwrap());
        let sa_server =
            tokio::spawn(async move { axum::serve(sa_listener, sa_router).await.unwrap() });

        let sa_client =
            crate::github::access::Client::new(crate::sandbox_access::SandboxAccess::new(
                sa_endpoint,
                "tenant-test".into(),
                None,
                identity.path.clone(),
            ));
        let app = GitHubApp::with_authority(
            &gh_api,
            crate::github::authority::Authority::Access(sa_client),
        );
        let repo = Repository {
            binder: crate::github::authority::BinderRow {
                repository_id: 9,
                installation_id: 1,
                full_name: "owner/repo".into(),
                added_by: None,
                github_user_id: None,
                login: None,
            },
            branch: "main".into(),
        };
        // No database answers: nothing here is renamed, so the recorded name stands.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(20))
            .connect_lazy("postgres://127.0.0.1:1/none")
            .unwrap();
        let actor = Uuid::new_v4();
        let thread_id = Uuid::new_v4();
        let thread_url = format!("https://foundry.tryhamster.com/threads/{thread_id}");
        let make_adopt = |branch: &str, base: Option<&str>, number: Option<&str>| Adopt {
            operation_id: Uuid::new_v4(),
            thread_id,
            repository_id: "9".into(),
            number: number.map(str::to_owned),
            branch: branch.into(),
            base_branch: base.map(str::to_owned),
            head_sha: head.clone(),
            title: Some("Add Phase 3a PR creation".into()),
            description: Some("Opens PR as member.".into()),
            media: Vec::new(),
        };

        // Scenario (a): Raised branch with no PR + title -> compare pre-flight -> POST /v1/github/pulls with Thread: footer -> adopted!
        let adopt = make_adopt("chowed/feat-a", None, None);
        let AdoptionOutcome::Verified(verified) = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Add Phase 3a PR creation"),
            Some("Opens PR as member."),
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await
        .expect("open ok")
        .expect("not merged") else {
            panic!("expected Verified");
        };
        assert!(verified.opened, "should report opened=true");
        assert_eq!(verified.base_branch, "main");
        assert_eq!(verified.number, "101");
        {
            let st = state.lock().unwrap();
            assert_eq!(st.compare_calls, 1);
            assert_eq!(st.open_calls, 1);
            let req = st.last_open_request.as_ref().unwrap();
            assert_eq!(req.member, actor);
            assert_eq!(req.base, "main");
            assert_eq!(req.head, "chowed/feat-a");
            assert_eq!(
                req.body.as_deref(),
                Some(format!("Opens PR as member.\n\nThread: {thread_url}").as_str())
            );
        }

        // Scenario (a2): Stacked PR with explicit base -> targets stacked base branch!
        state.lock().unwrap().pulls.clear();
        let stacked = make_adopt("chowed/part-2", Some("chowed/part-1"), None);
        let AdoptionOutcome::Verified(verified_stacked) = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &stacked,
            Some("Part 2 stacked"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await
        .expect("stacked ok")
        .expect("not merged") else {
            panic!("expected Verified");
        };
        assert!(verified_stacked.opened);
        assert_eq!(verified_stacked.base_branch, "chowed/part-1");
        assert!(
            state
                .lock()
                .unwrap()
                .last_compare_path
                .as_deref()
                .unwrap()
                .contains("chowed/part-1...chowed/part-2")
        );

        // Scenario (b): Already-existing PR -> adopts immediately without calling POST /v1/github/pulls!
        let calls_before = state.lock().unwrap().open_calls;
        let AdoptionOutcome::Verified(adopted_existing) = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Read, // Read reach is sufficient to adopt!
            &stacked,
            Some("Part 2 stacked"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await
        .expect("adopt existing ok")
        .expect("not merged") else {
            panic!("expected Verified");
        };
        assert!(
            !adopted_existing.opened,
            "existing PR must be adopted, not opened"
        );
        assert_eq!(state.lock().unwrap().open_calls, calls_before);

        // Scenario (b2): 422 race (PullRequestExists) -> re-lists and adopts existing PR #77 idempotently!
        {
            let mut st = state.lock().unwrap();
            st.pulls.clear();
            st.open_mode = "race_422";
        }
        let AdoptionOutcome::Verified(raced) = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Race title"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await
        .expect("422 race adopted")
        .expect("not merged") else {
            panic!("expected Verified");
        };
        assert!(!raced.opened);
        assert_eq!(raced.number, "77");

        // Scenario (b3): 503 / timeout on POST after GitHub created PR #88 -> re-lists and adopts PR #88!
        {
            let mut st = state.lock().unwrap();
            st.pulls.clear();
            st.open_mode = "timeout_503_created";
        }
        let AdoptionOutcome::Verified(recovered) = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Timeout title"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await
        .expect("503 re-list adopted")
        .expect("not merged") else {
            panic!("expected Verified");
        };
        assert!(!recovered.opened);
        assert_eq!(recovered.number, "88");

        // Scenario (c1): Missing Reach::Write (Reach::Read) -> refused before compare or POST!
        {
            let mut st = state.lock().unwrap();
            st.pulls.clear();
            st.open_mode = "create";
        }
        let calls_before = state.lock().unwrap().open_calls;
        let read_only_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Read,
            &adopt,
            Some("Need write"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&read_only_err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("write access")),
            "{read_only_err:?}"
        );
        assert_eq!(state.lock().unwrap().open_calls, calls_before);

        // Scenario (c2): 0-commit branch -> refused at compare pre-flight before POST!
        state.lock().unwrap().ahead_by = 0;
        let zero_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Empty branch"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&zero_err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("no commits ahead")),
            "{zero_err:?}"
        );
        assert_eq!(state.lock().unwrap().open_calls, calls_before);
        state.lock().unwrap().ahead_by = 1;

        // Scenario (c3): Unpushed branch (404 on compare) -> refused before POST!
        state.lock().unwrap().compare_status = 404;
        let unpushed_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Unpushed"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&unpushed_err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("was not found")),
            "{unpushed_err:?}"
        );
        assert_eq!(state.lock().unwrap().open_calls, calls_before);
        state.lock().unwrap().compare_status = 200;

        // Scenario (c4): Screen file changed with no media and no "Not checked here:" -> evidence_check refuses before POST!
        state.lock().unwrap().compare_files = vec![json!({
            "filename": "apps/studio/web/src/App.tsx",
            "status": "modified",
            "additions": 3,
            "deletions": 1,
            "patch": "@@ -1 +1 @@\n-a\n+b"
        })];
        let evidence_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("UI change"),
            Some("Changed button."),
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&evidence_err, Err(AppError::ConflictWithRecovery { .. })),
            "screen change without media must fail before POST: {evidence_err:?}"
        );
        assert_eq!(state.lock().unwrap().open_calls, calls_before);
        state.lock().unwrap().compare_files = vec![json!({
            "filename": "src/lib.rs",
            "status": "modified",
            "additions": 10,
            "deletions": 2,
            "patch": "@@ -1 +1 @@\n-old\n+new"
        })];

        // Scenario (c5): No title -> keeps adopt-first refusal without calling POST!
        let no_title_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            None,
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&no_title_err, Err(AppError::ConflictWithRecovery { message, recovery }) if message.contains("no open pull request") && recovery.contains("gh pr create")),
            "{no_title_err:?}"
        );
        assert_eq!(state.lock().unwrap().open_calls, calls_before);

        // Scenario (c6): Older level-2 sandbox-access (empty-body 404) -> falls back gracefully to adopt-first refusal!
        state.lock().unwrap().open_mode = "legacy_404";
        let legacy_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Legacy fallback"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&legacy_err, Err(AppError::ConflictWithRecovery { message, recovery }) if message.contains("no open pull request") && recovery.contains("gh pr create")),
            "{legacy_err:?}"
        );

        // Scenario (c7): Expired / unusable member token -> clear link-GitHub recovery!
        state.lock().unwrap().open_mode = "unusable_token";
        let token_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Token expired"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&token_err, Err(AppError::ConflictWithRecovery { message, recovery }) if message.contains("sign-in is missing or expired") && recovery.contains("Link your GitHub account")),
            "{token_err:?}"
        );

        // Scenario (c8): Head moved between compare and POST -> verify_adoption_row refuses cleanly!
        {
            let mut st = state.lock().unwrap();
            st.pulls.clear();
            st.open_mode = "create";
            st.pr_head_override = Some(moved_head.clone());
        }
        let moved_err = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Moved head"),
            None,
            &thread_url,
            external::AdoptMode::MemberMcp,
        )
        .await;
        assert!(
            matches!(&moved_err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("is now at") && message.contains(&moved_head)),
            "{moved_err:?}"
        );

        // Scenario (d1): DeliverySandbox with defer_if_short_of_evidence=true + .tsx + 0 media -> Deferred without opening PR!
        {
            let mut st = state.lock().unwrap();
            st.pulls.clear();
            st.pr_head_override = None;
            st.open_mode = "create";
            st.compare_files = vec![json!({
                "filename": "apps/studio/web/src/Banner.tsx",
                "status": "modified",
                "additions": 4,
                "deletions": 1,
                "patch": "@@ -1 +1 @@\n-a\n+b"
            })];
        }
        let open_before = state.lock().unwrap().open_calls;
        let deferred = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Update banner"),
            Some("Updated banner copy."),
            &thread_url,
            external::AdoptMode::DeliverySandbox {
                defer_if_short_of_evidence: true,
            },
        )
        .await
        .expect("deferred ok")
        .expect("not merged");
        match deferred {
            AdoptionOutcome::Deferred { evidence_check } => {
                assert_eq!(evidence_check["state"], "missing");
                assert_eq!(evidence_check["required"], 2);
                assert_eq!(evidence_check["attached"], 0);
            }
            other => panic!("expected Deferred, got {other:?}"),
        }
        assert_eq!(
            state.lock().unwrap().open_calls,
            open_before,
            "must not open PR when deferred"
        );

        // Scenario (d2): DeliverySandbox with defer_if_short_of_evidence=false -> opens PR even with 0 media!
        let opened = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Update banner"),
            Some("Updated banner copy."),
            &thread_url,
            external::AdoptMode::DeliverySandbox {
                defer_if_short_of_evidence: false,
            },
        )
        .await
        .expect("delivery open ok")
        .expect("not merged");
        assert!(matches!(opened, AdoptionOutcome::Verified(v) if v.opened));
        assert_eq!(state.lock().unwrap().open_calls, open_before + 1);

        // Scenario (d3): DeliverySandbox + legacy_404 (OpenPullOutcome::Unsupported) -> OpenUnsupported!
        {
            let mut st = state.lock().unwrap();
            st.pulls.clear();
            st.open_mode = "legacy_404";
        }
        let unsupported = verify_adoption_with(
            &pool,
            &app,
            &repo,
            "tok",
            actor,
            crate::github::repositories::Reach::Write,
            &adopt,
            Some("Legacy delivery"),
            Some("Updated banner."),
            &thread_url,
            external::AdoptMode::DeliverySandbox {
                defer_if_short_of_evidence: false,
            },
        )
        .await
        .expect("unsupported ok")
        .expect("not merged");
        assert!(matches!(
            unsupported,
            AdoptionOutcome::OpenUnsupported { .. }
        ));

        gh_server.abort();
        sa_server.abort();
    }
}
