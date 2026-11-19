//! A thread's change as its status shows it: state and per-file line counts, without the
//! patch. The thread view reads it on every poll, so it asks Our Git only for branch heads
//! (`ls-remote`, which downloads nothing) and downloads a branch only for counts it has not
//! read before. Counts depend only on the two commits they are taken between, so they are
//! kept by those commits: on the submission row for a submission, in memory for a live
//! branch. A held change reads in full, since that read may bring its thread up to date,
//! except a live branch's conflict that nobody accepted: it stays until either commit moves.
use super::{
    AppError, AppResult, Change, metadata, project_thread_change, recorded_submission, submission,
    thread,
};
use crate::{
    AppState,
    source::{git::Checkout, submissions},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use uuid::Uuid;

/// A live branch's remote, base commit and head commit.
type LiveKey = (String, String, String);
/// Live branches whose state and counts were read, by `LiveKey`.
static LIVE: LazyLock<Mutex<HashMap<LiveKey, Live>>> = LazyLock::new(Default::default);
/// ponytail: cleared whole when full; an LRU only if open changes outgrow it.
const LIVE_LIMIT: usize = 2048;

#[derive(Clone)]
struct Live {
    state: metadata::State,
    files: Vec<Value>,
    /// The read itself, for a conflict nobody accepted.
    conflict: Option<Change>,
}

/// Submission `id` with its file counts, as `submission(.., true)` reads it without the patch.
pub(in crate::source::changes) async fn submission_status(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Change> {
    let mut change = recorded_submission(state, org, project, id).await?;
    match change.state.as_str() {
        "held" => return submission(state, org, project, id, true).await,
        // A rejected change's thread branch is retired; its record stands without a diff.
        "rejected" => return Ok(change),
        _ => {}
    }
    let repository = change
        .repository_id
        .parse()
        .map_err(|_| AppError::NotFound)?;
    let thread_id = change.thread_id.ok_or(AppError::NotFound)?;
    let binding =
        match submissions::repository(state, org, project, thread_id, Some(repository)).await {
            Ok(binding) => binding,
            Err(AppError::NotFound | AppError::Forbidden) => {
                change.can_review = false;
                change.can_approve = false;
                change
                    .blockers
                    .push("This repository is no longer connected to this project.".into());
                return Ok(change);
            }
            Err(error) => return Err(error),
        };
    let remote = binding.remote.as_deref().ok_or(AppError::Forbidden)?;
    let base = change.base_sha.clone().ok_or(AppError::NotFound)?;
    change.files = Some(
        kept_files(
            state,
            id,
            remote,
            &binding.base_branch,
            &change.branch,
            &base,
            &change.head_sha,
        )
        .await?,
    );
    if change.state == "pending" {
        let heads = Checkout::heads(remote, &[&binding.base_branch, &change.branch]).await?;
        if heads.get(&change.branch) != Some(&change.head_sha)
            || heads.get(&binding.base_branch) != Some(&base)
        {
            change.can_approve = false;
            change.can_review = false;
            change.latest_change_id = Some(format!("thread:{thread_id}:{}", change.repository_id));
            change.blockers.push(
                "Source changed since this review was submitted. Review the new revision.".into(),
            );
        }
    }
    Ok(change)
}

/// The counts kept on submission `id` for `base`..`head`, else read from Our Git once and kept.
async fn kept_files(
    state: &AppState,
    id: Uuid,
    remote: &str,
    base_branch: &str,
    branch: &str,
    base: &str,
    head: &str,
) -> AppResult<Vec<Value>> {
    let kept: Option<Value> = sqlx::query_scalar("SELECT file_stats->'files' FROM source_submissions WHERE id=$1 AND file_stats->>'base'=$2 AND file_stats->>'head'=$3")
        .bind(id).bind(base).bind(head).fetch_optional(&state.pool).await?.flatten();
    if let Some(Value::Array(files)) = kept {
        return Ok(files);
    }
    let checkout = Checkout::fetch(remote, base_branch, branch).await?;
    let files = super::file_stats(&checkout, base, head).await?;
    // Kept only while the row still names these commits; a reconciled row counts again.
    sqlx::query(
        "UPDATE source_submissions SET file_stats=$4 WHERE id=$1 AND base_sha=$2 AND head_sha=$3",
    )
    .bind(id)
    .bind(base)
    .bind(head)
    .bind(json!({"base": base, "head": head, "files": files}))
    .execute(&state.pool)
    .await?;
    Ok(files)
}

/// Thread `thread`'s live branch with its file counts, as `thread(.., true)` reads it
/// without the patch.
pub(in crate::source::changes) async fn thread_status(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread_id: Uuid,
    repository: Uuid,
) -> AppResult<Change> {
    let binding = submissions::repository(state, org, project, thread_id, Some(repository)).await?;
    let remote = binding.remote.clone().ok_or(AppError::Forbidden)?;
    let branch = format!("threads/{thread_id}");
    let heads = Checkout::heads(&remote, &[&binding.base_branch, &branch]).await?;
    // An untouched delivery thread has no branch yet; it is not a source error.
    let head = heads.get(&branch).ok_or(AppError::NotFound)?.clone();
    let base = heads
        .get(&binding.base_branch)
        .ok_or(AppError::NotFound)?
        .clone();
    let key = (remote, base.clone(), head.clone());
    let cached = LIVE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned();
    let live = match cached {
        Some(live) => live,
        None => {
            let change = Change {
                diff: None,
                ..thread(state, org, project, thread_id, Some(repository), true).await?
            };
            // A held read may have brought the thread up to date or asked it to resolve a
            // conflict, so it is not kept. A conflict nobody accepted is the same for as long
            // as both commits are: the read asks no thread, so it is kept.
            let conflict =
                change.state == "held" && change.held_reason.as_deref() == Some("conflict");
            if (change.state == "held" && !conflict)
                || change.head_sha != head
                || change.base_sha.as_deref() != Some(base.as_str())
            {
                return Ok(change);
            }
            let live = Live {
                state: if change.state == "merged" {
                    metadata::State::Merged
                } else {
                    metadata::State::Available
                },
                files: change.files.clone().unwrap_or_default(),
                conflict: conflict.then(|| change.clone()),
            };
            let mut cache = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if cache.len() >= LIVE_LIMIT {
                cache.clear();
            }
            cache.insert(key, live);
            return Ok(change);
        }
    };
    if let Some(conflict) = live.conflict {
        return Ok(conflict);
    }
    let title: String = sqlx::query_scalar("SELECT COALESCE(w.title,r.data->>'title',r.id::text) FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id WHERE r.id=$1 AND r.project_id=$2")
        .bind(thread_id).bind(project).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let mut change = project_thread_change(
        binding,
        thread_id,
        title,
        metadata::Branch {
            head,
            base,
            state: live.state,
        },
    );
    change.files = Some(live.files);
    Ok(change)
}

/// Whether thread `thread`'s live branch has moved past `head`, read with `ls-remote`. A
/// branch that is gone, or a repository the thread no longer reads, has not moved.
pub(in crate::source::changes) async fn moved_past(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread_id: Uuid,
    repository: Uuid,
    head: &str,
) -> AppResult<bool> {
    let binding =
        match submissions::repository(state, org, project, thread_id, Some(repository)).await {
            Ok(binding) => binding,
            Err(AppError::NotFound | AppError::Forbidden) => return Ok(false),
            Err(error) => return Err(error),
        };
    let remote = binding.remote.as_deref().ok_or(AppError::Forbidden)?;
    let branch = format!("threads/{thread_id}");
    Ok(Checkout::heads(remote, &[&branch])
        .await?
        .get(&branch)
        .is_some_and(|live| live != head))
}
