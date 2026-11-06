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
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
    action: &str,
) -> AppResult<bool> {
    match state.authz.check(actor, org, resource, action).await {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn authorize(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Permissions> {
    let permissions = Permissions {
        read: allowed(state, actor, org, project, "git_read").await?,
        write: allowed(state, actor, org, project, "git_write").await?,
        merge: allowed(state, actor, org, project, "git_merge").await?,
        github: allowed(state, actor, org, org, "manage_org").await?,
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
    let permissions = authorize(&state, user.user_id, org, project).await?;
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
    let current = authorize(&state, user.user_id, org, project).await?;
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
    require_change(&state, user.user_id, org, project, &id).await?;
    let value = load(&state, org, project, id, true).await?;
    let permissions = authorize(&state, user.user_id, org, project).await?;
    if !permissions.allows(&value.provider) {
        return Err(AppError::Forbidden);
    }
    Ok(Json(permissions.apply(value)))
}

async fn require_change(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &ChangeId,
) -> AppResult<Permissions> {
    let permissions = authorize(state, actor, org, project).await?;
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
    review_as(&state, user.user_id, org, project, &id, input)
        .await
        .map(Json)
}

/// Review one change at its exact revision as `actor`. A live thread change is submitted
/// (frozen) for approval; any other change is only checked against its current head.
async fn review_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &str,
    input: ReviewInput,
) -> AppResult<Change> {
    let id = ChangeId::parse(id)?;
    require_change(state, actor, org, project, &id).await?;
    match id {
        ChangeId::Thread(thread) => {
            submissions::submit_as(
                state,
                actor,
                org,
                project,
                submissions::Input {
                    operation_id: input.operation_id,
                    thread_id: thread,
                    head_sha: input.head_sha,
                },
            )
            .await?;
            let change = our_git::submission(state, org, project, input.operation_id, true).await?;
            let current = require_change(
                state,
                actor,
                org,
                project,
                &ChangeId::Submission(input.operation_id),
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
    approve_as(&state, user.user_id, org, project, &id, input)
        .await
        .map(Json)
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
    require_change(state, actor, org, project, &id).await?;
    match id {
        ChangeId::Submission(id) => {
            let current = our_git::submission(state, org, project, id, true).await?;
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
        ChangeId::Github(repository, number) => {
            let change =
                github::approve(state, actor, org, project, repository, number, input).await?;
            if change.state == "merged"
                && let Some(url) = &change.url
            {
                // The thread that opened it shows the merge: the events sweep re-reads threads
                // whose team work moved, and a pull request's merge is no team-work change.
                sqlx::query("UPDATE team_work SET updated_at=now() WHERE project_id=$1 AND progress ~* ($2 || '([^0-9]|$)')")
                    .bind(project)
                    .bind(regex::escape(url))
                    .execute(&state.pool)
                    .await?;
            }
            Ok(change)
        }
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

/// Whether a pull request's head branch is this thread's own: the delivery agent names it
/// `system/<short thread id>-<slug>` (apps/agent/delivery/instructions.md); a branch naming the
/// whole thread id is its own too. Another thread's pull request linked in its summary isn't.
fn delivery_branch(branch: &str, thread: Uuid) -> bool {
    let id = thread.to_string();
    branch.starts_with(&format!("system/{}-", &id[..8])) || branch.contains(&id)
}

/// The changed files a thread's change lists; `fileCount` counts them all.
const LISTED_FILES: usize = 50;

/// The change a delivery thread made, as its status shows it, read on the member's own
/// policy. On Our Git (needs their `git_read`): the frozen submission while it waits for
/// approval or merges, otherwise the live branch. Otherwise the pull request the thread's
/// delivery opened (`pull_request`), in one of the project's selected GitHub repositories
/// (needs their `manage_org`, as the Releases page does). `None` for a thread without either,
/// or still working with nothing submitted, which never reads Git. Never the diff itself.
pub(crate) async fn thread_change(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    pull_request: Option<&str>,
) -> AppResult<Option<Value>> {
    let member = crate::member_state(state).await?;
    let permissions = match authorize(&member, actor, org, project).await {
        Ok(permissions) => permissions,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let change = match submissions::repository(&member, org, project, thread).await {
        Ok(_) if permissions.read => our_git_change(&member, org, project, thread).await?,
        Ok(_) => None,
        Err(AppError::NotFound | AppError::Invalid(_) | AppError::Forbidden) => {
            match pull_request.filter(|_| permissions.github) {
                Some(url) => match github::pull_request(&member, org, project, url).await? {
                    Some((repository, number)) => {
                        let change =
                            github::detail(&member, org, project, repository, number, true).await?;
                        delivery_branch(&change.branch, thread).then_some(change)
                    }
                    None => None,
                },
                None => None,
            }
        }
        Err(error) => return Err(error),
    };
    let Some(change) = change else {
        return Ok(None);
    };
    let name: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project)
        .bind(org)
        .fetch_one(&member.pool)
        .await?;
    Ok(Some(summary(permissions.apply(change), permissions, &name)))
}

/// An Our Git thread's change: its latest submission while that is current (pending at the
/// branch's head, or approved), otherwise the live branch unless a merged or held submission
/// says more.
async fn our_git_change(
    member: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Option<Change>> {
    let (work, latest): (Option<String>, Option<Uuid>) = sqlx::query_as("SELECT (SELECT state FROM team_work WHERE thread_id=$1),(SELECT id FROM source_submissions WHERE thread_id=$1 AND project_id=$2 ORDER BY created_at DESC LIMIT 1)")
        .bind(thread).bind(project).fetch_one(&member.pool).await?;
    if latest.is_none() && matches!(work.as_deref(), Some("queued" | "running" | "waiting")) {
        return Ok(None);
    }
    let submission = match latest {
        Some(id) => Some(our_git::submission(member, org, project, id, true).await?),
        None => None,
    };
    Ok(match submission {
        Some(submission)
            if submission.state == "approved"
                || (submission.state == "pending" && submission.blockers.is_empty()) =>
        {
            Some(submission)
        }
        // A pending submission here is stale: the live branch moved past it.
        submission => {
            let live = match our_git::thread(member, org, project, thread, true).await {
                Ok(live) => Some(live),
                Err(AppError::NotFound) => None,
                Err(error) => return Err(error),
            };
            match (live, submission) {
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
/// step; approving it takes `manage_org`.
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
    let access = if change.provider == "github" {
        json!({"review": false, "approve": permissions.github})
    } else {
        json!({"review": permissions.write, "approve": permissions.merge})
    };
    json!({
        "id": change.id, "provider": change.provider, "state": change.state,
        "title": change.title, "repository": change.repository, "branch": change.branch,
        "baseBranch": change.base_branch, "headSha": change.head_sha,
        "baseSha": change.base_sha, "mergeSha": change.merge_sha, "blockers": change.blockers,
        "canReview": change.can_review, "canApprove": change.can_approve, "access": access,
        "files": listed, "fileCount": files.len(),
        "additions": total("additions"), "deletions": total("deletions"),
        "project": project,
    })
}

/// A member's review from a card in their agent host, on their own policy: the change's exact
/// commit submitted for approval as `operation`, which names the submission.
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
    Ok(receipt(&change))
}

/// A member's approval from a card in their agent host, on their own policy, at the exact
/// submitted commit, or a pull request's exact head and base (`operation` keys its review
/// operation).
pub(crate) async fn approve_as_member(
    state: &AppState,
    grant: &Grant,
    change: &str,
    head_sha: String,
    base_sha: Option<String>,
    operation: Uuid,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let input = ApprovalInput {
        operation_id: operation,
        head_sha,
        base_sha,
        merge_method: None,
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
    Ok(receipt(&change))
}

/// What a card's review or approval reports: the change it left, and where it now stands.
fn receipt(change: &Change) -> Value {
    json!({"changeId": change.id, "state": change.state, "headSha": change.head_sha, "mergeSha": change.merge_sha})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread's pull request is its own only on its delivery branch.
    #[test]
    fn a_pull_request_is_a_thread_change_only_on_its_delivery_branch() {
        let thread: Uuid = "1a2b3c4d-0000-4000-8000-00000000000a".parse().unwrap();
        for (branch, own) in [
            ("system/1a2b3c4d-csv-export", true),
            ("feature/1a2b3c4d-0000-4000-8000-00000000000a", true),
            ("system/1a2b3c4e-csv-export", false),
            ("system/1a2b3c4dx", false),
            ("main", false),
        ] {
            assert_eq!(delivery_branch(branch, thread), own, "{branch}");
        }
    }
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

    /// A thread's change carries line counts, never the diff, and what the member may do:
    /// on Our Git their own write and merge; on GitHub no submit step, and approval with
    /// `manage_org`.
    #[test]
    fn a_thread_change_summary_is_counts_and_access_without_the_diff() {
        let files: Vec<Value> = (0..60)
            .map(|n| json!({"path":format!("f{n}.rs"),"status":"modified","additions":2,"deletions":1}))
            .collect();
        let change = |provider: &str| Change {
            id: "github:9:7".into(),
            provider: provider.into(),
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
            merge_sha: None,
            blockers: Vec::new(),
            can_review: true,
            can_approve: true,
            checks: Vec::new(),
            files: Some(files.clone()),
            diff: Some("secret patch".into()),
        };
        let permissions = Permissions {
            read: true,
            write: true,
            merge: false,
            github: true,
        };
        let github = summary(permissions.apply(change("github")), permissions, "Shop");
        assert_eq!(github["access"], json!({"review": false, "approve": true}));
        assert_eq!(
            (&github["canReview"], &github["canApprove"]),
            (&json!(true), &json!(true))
        );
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
        let ours = summary(permissions.apply(change("our_git")), permissions, "Shop");
        assert_eq!(ours["access"], json!({"review": true, "approve": false}));
        assert_eq!(ours["canApprove"], false, "no git_merge, no approval");
    }
}

#[cfg(test)]
#[path = "permissions_tests.rs"]
mod permissions_tests;
