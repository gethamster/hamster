use super::{AppError, AppResult, ApprovalInput, Change, stale};
use crate::{
    AppState,
    github::{GitHubApp, authority::SelectedRepository as Repository},
};
use futures::{StreamExt, stream};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

async fn repositories(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Repository>> {
    Repository::load(&state.pool, org, project, None).await
}

async fn selected(state: &AppState, org: Uuid, project: Uuid, id: i64) -> AppResult<Repository> {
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

fn repo_path(repository: &Repository) -> String {
    format!("/repos/{}", repository.binder.full_name)
}

pub(super) async fn list(
    state: &AppState,
    org: Uuid,
    project: Uuid,
) -> AppResult<(Vec<Change>, Vec<String>)> {
    let repositories = repositories(state, org, project).await?;
    if repositories.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let app = GitHubApp::configured().await?;
    let app = &*app;
    let results = stream::iter(repositories)
        .map(|repository| async move {
            let result = list_repository(app, &repository).await;
            (repository.binder.full_name, result)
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

async fn list_repository(app: &GitHubApp, repository: &Repository) -> AppResult<Vec<Change>> {
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let write = app
        .can_review_and_merge(repository.binder.installation_id as u64)
        .await?;
    Ok(list_pull_requests(app, repository, &token)
        .await?
        .iter()
        .filter(|row| valid_pr(row, repository))
        .map(|row| project(row, repository, write))
        .collect())
}

async fn list_pull_requests(
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
) -> AppResult<Vec<Value>> {
    let path = format!(
        "{}/pulls?state=all&sort=updated&direction=desc&per_page=50&base={}",
        repo_path(repository),
        crate::github::app::urlencode(&repository.branch)
    );
    let rows = app.review_request(Method::GET, &path, token, None).await?;
    serde_json::from_value(rows).map_err(|_| {
        AppError::Unavailable(
            "GitHub sent data Studio cannot read. Ask an administrator to check the GitHub App."
                .into(),
        )
    })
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
/// checked out, read as the GitHub App. Only the address: no title, files, checks or approval.
pub(super) async fn thread_pull_requests(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<String>> {
    let checkouts = checkout_ids(state, org, project, thread).await?;
    let repositories: Vec<_> = repositories(state, org, project)
        .await?
        .into_iter()
        .filter(|repository| checkouts.contains(&repository.binder.repository_id.to_string()))
        .collect();
    if repositories.is_empty() {
        return Ok(Vec::new());
    }
    let app = GitHubApp::configured().await?;
    let app = &*app;
    let results = stream::iter(repositories)
        .map(|repository| async move {
            let token = app.review_token(&repository.binder.grant()?, false).await?;
            thread_repository_pull_requests(app, &repository, &token, thread).await
        })
        .buffered(4)
        .collect::<Vec<_>>()
        .await;
    super::gather(thread, results, "A pull request address could not be read")
}

async fn thread_repository_pull_requests(
    app: &GitHubApp,
    repository: &Repository,
    token: &str,
    thread: Uuid,
) -> AppResult<Vec<String>> {
    let rows = list_pull_requests(app, repository, token).await?;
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
) -> AppResult<Vec<AppResult<Change>>> {
    let checkouts = checkout_ids(state, org, project_id, thread).await?;
    let linked: Vec<_> = links
        .iter()
        .filter_map(|url| crate::github::pull_request_number(url))
        .collect();
    let repositories = repositories(state, org, project_id).await?;
    let targets = repositories.into_iter().filter_map(|repository| {
        let checked_out = checkouts.contains(&repository.binder.repository_id.to_string());
        let numbers: std::collections::BTreeSet<_> = linked
            .iter()
            .filter(|(name, number)| {
                *number > 0 && repository.binder.full_name.eq_ignore_ascii_case(name)
            })
            .map(|(_, number)| *number)
            .collect();
        (checked_out || !numbers.is_empty()).then_some((repository, checked_out, numbers))
    });
    Ok(stream::iter(targets)
        .map(|(repository, checked_out, numbers)| async move {
            let result = thread_repository_changes(&repository, thread, checked_out, numbers).await;
            match result {
                Ok(changes) => changes,
                Err(error) => vec![Err(error)],
            }
        })
        .buffered(4)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .collect())
}

async fn thread_repository_changes(
    repository: &Repository,
    thread: Uuid,
    checked_out: bool,
    mut numbers: std::collections::BTreeSet<u64>,
) -> AppResult<Vec<AppResult<Change>>> {
    let app = GitHubApp::configured().await?;
    let token = app.review_token(&repository.binder.grant()?, false).await?;
    let write = app
        .can_review_and_merge(repository.binder.installation_id as u64)
        .await?;
    let mut changes = Vec::new();
    if checked_out {
        match list_pull_requests(&app, repository, &token).await {
            Ok(rows) => numbers.extend(
                thread_rows(&rows, repository, thread).filter_map(|row| row["number"].as_u64()),
            ),
            Err(error) => changes.push(Err(error)),
        }
    }
    for number in numbers {
        let result = async {
            let row = read_pr(&app, repository, number, &token).await?;
            if !is_thread_pr(&row, repository, thread) {
                return Err(AppError::NotFound);
            }
            let mut change = project(&row, repository, write);
            attach_details(&app, repository, number, &token, &mut change).await?;
            Ok(change)
        }
        .await;
        changes.push(result);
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

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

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
        blockers.push("Resolve the merge conflict before approving this change.".into());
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
        base_branch: repository.branch.clone(),
        head_sha: row["head"]["sha"].as_str().unwrap_or_default().into(),
        base_sha: row["base"]["sha"].as_str().map(str::to_owned),
        thread_id: None,
        url: address(row),
        author: row["user"]["login"].as_str().map(str::to_owned),
        state: state.into(),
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
        files: None,
        diff: None,
    }
}

async fn read_pr(
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
) -> AppResult<Value> {
    let row = app
        .review_request(
            Method::GET,
            &format!("{}/pulls/{number}", repo_path(repository)),
            token,
            None,
        )
        .await?;
    if !valid_pr(&row, repository) {
        return Err(AppError::NotFound);
    }
    Ok(row)
}

/// Read the final commit of a merged pull request from this thread's bound branch.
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
    let pull = read_pr(&app, &repository, number, &token).await?;
    if pull["number"].as_u64() != Some(number)
        || pull["merged_at"].as_str().is_none()
        || pull["head"]["repo"]["id"].as_i64() != Some(id)
        || !pull["head"]["ref"]
            .as_str()
            .is_some_and(|branch| crate::team_work::delivery_branch(branch, thread))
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
    let row = read_pr(&app, &repository, number, &token).await?;
    let write = app
        .can_review_and_merge(repository.binder.installation_id as u64)
        .await?;
    let mut change = project(&row, &repository, write);
    if details {
        attach_details(&app, &repository, number, &token, &mut change).await?;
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
    let value = app
        .review_request(
            Method::GET,
            &format!("{}/commits/{}", repo_path(&repository), change.head_sha),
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

async fn attach_details(
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    change: &mut Change,
) -> AppResult<()> {
    let path = repo_path(repository);
    let files_path = format!("{path}/pulls/{number}/files?per_page=100");
    let checks_path = format!("{path}/commits/{}/check-runs?per_page=100", change.head_sha);
    let statuses_path = format!("{path}/commits/{}/status?per_page=100", change.head_sha);
    let (files, checks, statuses) = tokio::join!(
        app.review_request(Method::GET, &files_path, token, None),
        app.review_request(Method::GET, &checks_path, token, None),
        app.review_request(Method::GET, &statuses_path, token, None)
    );
    change.files = Some(project_files(&files?)?);
    let check_result = match (checks, statuses) {
        (Ok(checks), Ok(statuses)) => apply_checks(change, &checks, &statuses),
        _ => Err(AppError::Unavailable(
            "GitHub check results are unavailable.".into(),
        )),
    };
    if check_result.is_err() {
        change.can_approve = false;
        change.blockers.push("GitHub checks could not be verified. Check the connection's Checks and Commit statuses read permissions, then refresh.".into());
        change.checks = vec![json!({"name":"GitHub checks","state":"pending"})];
    }
    // GitHub's file endpoint follows the PR head. Never return it beside a stale identity.
    let current = read_pr(app, repository, number, token).await?;
    if current["head"]["sha"] != json!(change.head_sha)
        || current["base"]["sha"] != json!(change.base_sha)
    {
        return Err(stale());
    }
    Ok(())
}

fn apply_checks(change: &mut Change, checks: &Value, statuses: &Value) -> AppResult<()> {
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
            json!({"name":check["name"],"state":state})
        })
        .collect::<Vec<_>>();
    projected.extend(commit_statuses.iter().map(|status|json!({"name":status["context"],"state":match status["state"].as_str(){Some("success")=>"passed",Some("failure"|"error")=>"failed",_=>"pending"}})));
    change.checks = projected;
    if change.checks.iter().any(|check| check["state"] != "passed") {
        change
            .blockers
            .push("Wait for the current revision's checks to pass.".into());
        change.can_approve = false;
    }
    if checks["total_count"].as_u64().unwrap_or(0) > 100
        || statuses["total_count"].as_u64().unwrap_or(0) > 100
        || change.files.as_ref().is_some_and(|f| f.len() == 100)
    {
        change.blockers.push(
            "This change exceeds the review limit. Review all files and checks on GitHub.".into(),
        );
        change.can_approve = false;
    }
    Ok(())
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
    let metadata = app
        .review_request(Method::GET, &repo_path(repository), token, None)
        .await?;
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
    state
        .authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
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
    let current = read_pr(app, repository, number, token).await?;
    if current["merged"] == true {
        if current["head"]["sha"] != reviewed.head {
            return Err(stale());
        }
        let merged = Merged {
            sha: current["merge_commit_sha"].as_str(),
            head_ref: own_head_ref(&current, repository),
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
    attach_details(app, repository, number, token, &mut change).await?;
    if !change.can_approve {
        return Err(AppError::Conflict(change.blockers.join(" ")));
    }
    let marker = format!("Studio approval {} by {}", reviewed.operation, actor);
    ensure_review(app, repository, number, token, reviewed.head, &marker).await?;
    sqlx::query("UPDATE source_review_operations SET stage='reviewed',updated_at=now() WHERE id=$1 AND claim=$2 AND stage<>'merged'")
        .bind(reviewed.operation)
        .bind(claim)
        .execute(&state.pool)
        .await?;
    // Re-read immediately before the guarded merge. GitHub remains the branch-policy authority.
    let current = read_pr(app, repository, number, token).await?;
    if current["head"]["sha"] != reviewed.head || current["base"]["sha"] != reviewed.base {
        return Err(stale());
    }
    let merged = app
        .review_request(
            Method::PUT,
            &format!("{}/pulls/{number}/merge", repo_path(repository)),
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
        fresh: true,
    };
    record(context, reviewed, claim, outcome).await?;
    let result = read_pr(app, repository, number, token).await?;
    record_merge(state, project_id, repository, app, token, &result).await?;
    Ok(project(&result, repository, true))
}

/// A merge GitHub reports for the claimed change.
struct Merged<'a> {
    sha: Option<&'a str>,
    head_ref: Option<&'a str>,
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
        app,
        ..
    } = *context;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT 1 FROM source_review_operations WHERE id=$1 FOR UPDATE")
        .bind(reviewed.operation)
        .execute(&mut *tx)
        .await?;
    finish(
        &mut tx,
        project_id,
        reviewed.operation,
        merged.sha,
        merged.head_ref,
    )
    .await?;
    if merged.fresh {
        crate::authz::Authorization::bump_in_tx(&mut tx,org,actor,project_id,"source.approve",json!({"provider":"github","operationId":reviewed.operation,"headSha":reviewed.head,"actor":format!("{}[bot]",app.slug)})).await?;
    }
    sqlx::query(
        "UPDATE source_review_operations SET claim=NULL,claimed_at=NULL WHERE id=$1 AND claim=$2",
    )
    .bind(reviewed.operation)
    .bind(claim)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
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
    let object = app
        .review_request(
            Method::GET,
            &format!("{}/git/commits/{commit}", repo_path(repository)),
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
    let _ = crate::source::revisions::record(
        &state.pool,
        project_id,
        &crate::source::revisions::Observation {
            provider: crate::source::Provider::Github,
            repository_id: repository.binder.repository_id.to_string(),
            branch_ref: format!("refs/heads/{}", repository.branch),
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
) -> AppResult<()> {
    let stage: String =
        sqlx::query_scalar("SELECT stage FROM source_review_operations WHERE id=$1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    sqlx::query("UPDATE source_review_operations SET stage='merged',merge_sha=$2,head_ref=COALESCE($3,head_ref),updated_at=CASE WHEN stage='merged' THEN updated_at ELSE now() END WHERE id=$1").bind(id).bind(sha).bind(head_ref).execute(&mut **tx).await?;
    if stage != "merged"
        && let Some(branch) = head_ref
    {
        crate::team_work::end_merged_in_tx(
            tx,
            project,
            crate::team_work::MergedChange::PullRequest(branch),
        )
        .await?;
    }
    Ok(())
}

async fn ensure_review(
    app: &GitHubApp,
    repository: &Repository,
    number: u64,
    token: &str,
    head: &str,
    marker: &str,
) -> AppResult<()> {
    let path = format!("{}/pulls/{number}/reviews", repo_path(repository));
    // The stable marker reconciles a lost review response before another write.
    for page in 1..=10 {
        let reviews = app
            .review_request(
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
            app.review_request(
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
}
