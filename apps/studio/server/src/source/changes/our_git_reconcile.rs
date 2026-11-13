//! Keep delivery thread branches current with their base branch.
//!
//! The Git host refuses force-pushes on every branch, so Studio never rewrites a thread's
//! commits. When the base moves underneath a thread and the two don't conflict, Studio
//! merges the base into the thread branch with a deterministic commit and fast-forwards
//! the branch to it under a lease. A real conflict leaves the change held.
use super::metadata;
use crate::{
    AppState,
    error::{AppError, AppResult},
    source::{RepositoryBinding, git::Checkout, submissions},
};
use chrono::DateTime;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use uuid::Uuid;

/// What bringing a thread up to date with its base would do.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::source::changes) enum Merge {
    /// The thread already contains the base.
    Current,
    /// The base already contains the thread.
    Merged,
    /// The deterministic commit that merges the base into the thread.
    Clean { commit: String, tree: String },
    /// The paths where the thread and the base conflict.
    Conflict(Vec<String>),
}

pub(in crate::source::changes) async fn is_ancestor(
    checkout: &Checkout,
    ancestor: &str,
    of: &str,
) -> AppResult<bool> {
    match checkout
        .exit(&["merge-base", "--is-ancestor", ancestor, of], None, None)
        .await?
    {
        (0, _) => Ok(true),
        (1, _) => Ok(false),
        _ => Err(unreadable()),
    }
}

fn unreadable() -> AppError {
    AppError::Unavailable("Our Git revision could not be read. Refresh to try again.".into())
}

/// Merge `base` into the thread at `head` without a working tree. The commit's parents are
/// the thread head then the base, its date is the later of theirs, and its author is
/// Studio's Source principal, so the same inputs always give the same commit.
pub(in crate::source::changes) async fn merge(
    checkout: &Checkout,
    base_branch: &str,
    thread: Uuid,
    base: &str,
    head: &str,
) -> AppResult<Merge> {
    if is_ancestor(checkout, base, head).await? {
        return Ok(Merge::Current);
    }
    if is_ancestor(checkout, head, base).await? {
        return Ok(Merge::Merged);
    }
    let (code, output) = checkout
        .exit(
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                head,
                base,
            ],
            None,
            None,
        )
        .await?;
    let mut lines = output.lines();
    let tree = lines.next().unwrap_or_default().to_owned();
    match code {
        0 if is_oid(&tree) => {}
        1 => {
            let mut paths: Vec<String> = lines
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect();
            paths.dedup();
            paths.truncate(50);
            return Ok(Merge::Conflict(paths));
        }
        _ => return Err(unreadable()),
    }
    let dates = checkout
        .run(&["show", "-s", "--format=%ct", head, base], None, None)
        .await?;
    let seconds = dates
        .lines()
        .filter_map(|line| line.trim().parse::<i64>().ok())
        .max()
        .ok_or_else(unreadable)?;
    let date = DateTime::from_timestamp(seconds, 0).ok_or_else(unreadable)?;
    let message = format!(
        "{}\n\nStudio brought this thread up to date with {base_branch} at {base}.\n",
        merge_subject(base_branch, thread)
    );
    let commit = checkout
        .run(
            &["commit-tree", &tree, "-p", head, "-p", base],
            Some(&message),
            Some(&date.to_rfc3339()),
        )
        .await?;
    Ok(Merge::Clean { commit, tree })
}

fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Thread heads already known to conflict with a base, so each pass doesn't fetch them
/// again until the thread or the base moves.
type Conflicts = HashMap<(String, Uuid), (String, String)>;
static CONFLICTS: LazyLock<Mutex<Conflicts>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn known_conflict(repository: &str, thread: Uuid, base: &str, head: &str) -> bool {
    CONFLICTS.lock().is_ok_and(|conflicts| {
        conflicts.get(&(repository.to_owned(), thread)) == Some(&(base.to_owned(), head.to_owned()))
    })
}

fn remember_conflict(repository: &str, thread: Uuid, base: &str, head: &str) {
    if let Ok(mut conflicts) = CONFLICTS.lock() {
        if conflicts.len() >= 4096 {
            conflicts.clear();
        }
        conflicts.insert(
            (repository.to_owned(), thread),
            (base.to_owned(), head.to_owned()),
        );
    }
}

/// One pass of the Source worker over the most recent settled delivery threads of every
/// active project: each held one that merges cleanly is brought up to date.
pub(crate) async fn pass(state: &AppState) -> AppResult<()> {
    // A thread whose turn is still running keeps its branch to itself until it settles.
    let threads: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as("SELECT org_id,project_id,id FROM (SELECT p.org_id,r.project_id,r.id,row_number() OVER (PARTITION BY r.project_id ORDER BY r.updated_at DESC) AS n FROM resources r JOIN projects p ON p.id=r.project_id JOIN thread_source_bindings b ON b.thread_id=r.id LEFT JOIN team_work t ON t.thread_id=r.id WHERE r.kind='thread' AND p.archived_at IS NULL AND b.repositories @> '[{\"provider\":\"our_git\"}]'::jsonb AND (t.state IS NULL OR t.state NOT IN ('queued','running','waiting'))) recent WHERE n<=20")
        .fetch_all(&state.pool).await?;
    let mut groups: Vec<(Uuid, Uuid, RepositoryBinding, Vec<Uuid>)> = Vec::new();
    for (org, project, thread) in threads {
        let Ok(bindings) = submissions::repositories(state, org, project, thread).await else {
            continue;
        };
        for binding in bindings {
            let mut tx = state.pool.begin().await?;
            let live = submissions::require_live(&mut tx, org, project, &binding).await;
            tx.commit().await?;
            if live.is_err() {
                continue;
            }
            match groups
                .iter_mut()
                .find(|(_, p, repo, _)| *p == project && *repo == binding)
            {
                Some((_, _, _, threads)) => threads.push(thread),
                None => groups.push((org, project, binding, vec![thread])),
            }
        }
    }
    let mut failure = None;
    for (org, project, binding, threads) in groups {
        let branches = match metadata::branches(&binding, &threads).await {
            Ok(branches) => branches,
            Err(error) => {
                failure.get_or_insert(error);
                continue;
            }
        };
        for (thread, branch) in branches {
            if branch.state != metadata::State::Held
                || known_conflict(&binding.repository_id, thread, &branch.base, &branch.head)
            {
                continue;
            }
            if let Err(error) = bring_up_to_date(state, org, project, thread, &binding).await {
                tracing::warn!(%thread, %error, "A delivery thread could not be brought up to date");
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

/// What a reader's request to bring a held thread up to date came to.
pub(in crate::source::changes) enum Update {
    /// The thread's turn is still running, so its branch stays its own until it settles.
    Working,
    /// The merge was tried: see [`Merge`].
    Tried(Merge),
}

/// Bring a held thread up to date for a reader who waits on it, instead of leaving it to the
/// next pass: a held change can be neither reviewed nor submitted. `checkout` holds the base
/// and the thread, and comes back with the merge commit when one was made. The work runs on
/// its own task, so a reader who gives up cannot stop it between the push and the
/// submission's new revision.
pub(in crate::source::changes) async fn bring_up_to_date_now(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    checkout: Checkout,
) -> (Option<Checkout>, AppResult<Update>) {
    let (state, binding) = (state.clone(), binding.clone());
    let task = tokio::spawn(async move {
        let outcome = async {
            let working: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1 AND state IN ('queued','running','waiting'))")
                .bind(thread).fetch_one(&state.pool).await?;
            if working {
                return Ok(Update::Working);
            }
            bring_up_to_date_in(&state, org, project, thread, &binding, &checkout)
                .await
                .map(Update::Tried)
        }
        .await;
        (checkout, outcome)
    });
    match task.await {
        Ok((checkout, outcome)) => (Some(checkout), outcome),
        Err(error) => (None, Err(AppError::Internal(error.into()))),
    }
}

/// Bring one thread branch up to date with its base. A pending or held submission at the
/// thread's head is frozen again at the new base, head and tree, and waits for approval of
/// that exact revision; an approved one is left to the merge worker.
pub(in crate::source::changes) async fn bring_up_to_date(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
) -> AppResult<Merge> {
    let Some(checkout) = Checkout::fetch_if_exists(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &format!("threads/{thread}"),
    )
    .await?
    else {
        return Err(AppError::NotFound);
    };
    bring_up_to_date_in(state, org, project, thread, binding, &checkout).await
}

/// [`bring_up_to_date`] on a checkout that already holds the base and the thread.
async fn bring_up_to_date_in(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    checkout: &Checkout,
) -> AppResult<Merge> {
    let repository: Uuid = binding
        .repository_id
        .parse()
        .map_err(|_| AppError::NotFound)?;
    let branch = format!("threads/{thread}");
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/submission"], None, None)
        .await?;
    let outcome = merge(checkout, &binding.base_branch, thread, &base, &head).await?;
    let Merge::Clean { commit, tree } = &outcome else {
        if let Merge::Conflict(_) = outcome
            && !known_conflict(&binding.repository_id, thread, &base, &head)
        {
            remember_conflict(&binding.repository_id, thread, &base, &head);
            announce(state, thread).await;
        }
        return Ok(outcome);
    };
    let mut tx = state.pool.begin().await?;
    submissions::require_live(&mut tx, org, project, binding).await?;
    let latest: Option<(Uuid, String, String)> = sqlx::query_as("SELECT id,state,head_sha FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 ORDER BY created_at DESC,id DESC LIMIT 1 FOR UPDATE")
        .bind(thread).bind(project).bind(repository).fetch_optional(&mut *tx).await?;
    if let Some((_, state, submitted)) = &latest
        && (state == "approved" || (state == "rejected" && *submitted == head))
    {
        return Ok(Merge::Current);
    }
    // The lease makes this a compare-and-swap on the thread's head; the commit descends
    // from that head, so the host's fast-forward protection still applies.
    checkout
        .run(
            &[
                "push",
                "--porcelain",
                &format!("--force-with-lease=refs/heads/{branch}:{head}"),
                "origin",
                &format!("{commit}:refs/heads/{branch}"),
            ],
            None,
            None,
        )
        .await?;
    if let Some((id, state, submitted)) = latest
        && matches!(state.as_str(), "pending" | "held")
        && submitted == head
    {
        sqlx::query("UPDATE source_submissions SET base_sha=$2,head_sha=$3,tree_sha=$4,state='pending',merge_sha=NULL,approved_by=NULL,approved_at=NULL,updated_at=now() WHERE id=$1")
            .bind(id).bind(&base).bind(commit).bind(tree).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    tracing::info!(%thread, repository = %binding.repository_id, %commit, "Brought a delivery thread up to date with its base");
    // The thread's own work is current for the first time, so its change may now be ready
    // to submit. A later merge of the base onto Studio's own merge is no news.
    let merged_before = checkout
        .run(&["show", "-s", "--format=%s", &head], None, None)
        .await
        .is_ok_and(|subject| subject == merge_subject(&binding.base_branch, thread));
    if !merged_before {
        announce(state, thread).await;
    }
    Ok(outcome)
}

/// The first line of the commit Studio makes when it merges the base into a thread.
fn merge_subject(base_branch: &str, thread: Uuid) -> String {
    format!("Merge {base_branch} into threads/{thread}")
}

/// Mark the thread changed so the events sweep reads it again and tells its subscribers:
/// a conflict, or a change that became current, is Git's news and moves no team work.
async fn announce(state: &AppState, thread: Uuid) {
    if let Err(error) = sqlx::query("UPDATE team_work SET updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .execute(&state.pool)
        .await
    {
        tracing::warn!(%thread, %error, "A thread's change could not be marked for its subscribers");
    }
}
