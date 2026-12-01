//! A thread's change as its status shows it: state and per-file line counts, without the
//! patch. The thread view reads it on every poll, so it asks Our Git only for branch heads
//! (through its API, which downloads nothing) and downloads a branch only for counts it has
//! not read before. Counts depend only on the two commits they are taken between, so they are
//! kept by those commits: on the submission row for a submission, in memory for a live
//! branch. A held change reads in full, since that read may bring its thread up to date,
//! except a live branch's conflict that nobody accepted: it stays until either commit or the
//! thread's work moves.
use super::{
    AppError, AppResult, Change, metadata, project_thread_change, recorded_submission, submission,
    thread,
};
use crate::{
    AppState,
    source::{RepositoryBinding, git::Checkout, submissions},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use uuid::Uuid;

/// A live branch's remote, thread, base commit and head commit. The thread is part of the
/// key because a read carries the thread's own identity, and two branches can share a head.
type LiveKey = (String, Uuid, String, String);
/// Live branches whose state and counts were read, by `LiveKey`.
static LIVE: LazyLock<Mutex<HashMap<LiveKey, Live>>> = LazyLock::new(Default::default);
/// ponytail: cleared whole when full; an LRU only if open changes outgrow it.
const LIVE_LIMIT: usize = 2048;

#[derive(Clone)]
struct Live {
    state: metadata::State,
    files: Vec<Value>,
    /// For a conflict nobody accepted: the read itself, and the state of the thread's work
    /// it was worded for. Whether accepting can start the thread depends on that state.
    conflict: Option<(Change, Option<String>)>,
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
        // A held change of the thread's own branch reads in full: that read may bring the
        // thread up to date. A held raised change waits for its member to merge the base and
        // push (the Source worker's pass then moves it to that head), so its record and kept
        // counts are all there is to read.
        "held" if !super::raised(&change) => {
            return submission(state, org, project, id, true).await;
        }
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
        let heads = heads(&binding, &[&binding.base_branch, &change.branch]).await?;
        let current_head = heads.get(&change.branch).map(String::as_str);
        let current_base = heads.get(&binding.base_branch).map(String::as_str);
        let head_moved = current_head != Some(change.head_sha.as_str());
        // A raised change follows its branch to the new head, and reads there.
        if head_moved
            && current_head.is_some()
            && super::raised(&change)
            && crate::source::follow::follow(state, org, project, id).await?
        {
            return Box::pin(submission_status(state, org, project, id)).await;
        }
        let base_moved = current_base != Some(base.as_str());
        // The change read settles a raised change from its merge (`against_base`). This
        // read does too, so a clean base move stays approvable and a conflict does not.
        if super::raised(&change) && !head_moved && base_moved {
            let landing = super::landing_without_download(
                state,
                &binding,
                repository,
                current_base.unwrap_or(base.as_str()),
                &change.head_sha,
            )
            .await;
            if landing.is_none() {
                return submission(state, org, project, id, true).await;
            }
            super::against_base(
                state,
                org,
                project,
                id,
                &mut change,
                head_moved,
                base_moved,
                landing,
            )
            .await?;
        } else if head_moved || base_moved {
            super::against_base(
                state,
                org,
                project,
                id,
                &mut change,
                head_moved,
                base_moved,
                None,
            )
            .await?;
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
    // Counts kept before the change's subject was kept are read once more, to keep it too.
    let kept: Option<Value> = sqlx::query_scalar("SELECT file_stats->'files' FROM source_submissions WHERE id=$1 AND file_stats->>'base'=$2 AND file_stats->>'head'=$3 AND file_stats ? 'subject'")
        .bind(id).bind(base).bind(head).fetch_optional(&state.pool).await?.flatten();
    if let Some(Value::Array(files)) = kept {
        return Ok(files);
    }
    let stats = keep_counts(state, id, remote, base_branch, branch, base, head).await?;
    Ok(stats["files"].as_array().cloned().unwrap_or_default())
}

/// Counts submission `id` between `base` and `head` from Our Git and keeps them on its row with
/// its subject: the title its member raised it with, else its own commits' (`kept_stats`).
/// Kept only while the row still names these commits; a reconciled row counts again.
pub(in crate::source::changes) async fn keep_counts(
    state: &AppState,
    id: Uuid,
    remote: &str,
    base_branch: &str,
    branch: &str,
    base: &str,
    head: &str,
) -> AppResult<Value> {
    let row: (Uuid, Uuid, Option<String>, Option<String>, Option<String>) = sqlx::query_as("SELECT thread_id,repository_id,source_branch,file_stats->>'subjectFrom',file_stats->>'subject' FROM source_submissions WHERE id=$1")
        .bind(id).fetch_one(&state.pool).await?;
    let (thread, repository, source_branch, from, subject) = row;
    let title = subject.filter(|_| from.as_deref() == Some(super::RAISER));
    let others = match source_branch {
        Some(source_branch) => super::others(state, thread, repository, &source_branch).await?,
        None => super::Others::default(),
    };
    let checkout = Checkout::fetch(remote, base_branch, branch).await?;
    let stats = super::kept_stats(&checkout, base, head, &others, title.as_deref()).await?;
    sqlx::query(
        "UPDATE source_submissions SET file_stats=$4 WHERE id=$1 AND base_sha=$2 AND head_sha=$3",
    )
    .bind(id)
    .bind(base)
    .bind(head)
    .bind(&stats)
    .execute(&state.pool)
    .await?;
    Ok(stats)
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
    let heads = heads(&binding, &[&binding.base_branch, &branch]).await?;
    // An untouched delivery thread has no branch yet; it is not a source error.
    let head = heads.get(&branch).ok_or(AppError::NotFound)?.clone();
    let base = heads
        .get(&binding.base_branch)
        .ok_or(AppError::NotFound)?
        .clone();
    let key = (remote.clone(), thread_id, base.clone(), head.clone());
    let cached = LIVE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned();
    let live = match cached {
        Some(Live {
            conflict: Some((_, ref worded)),
            ..
        }) if *worded != work_state(state, thread_id).await? => None,
        cached => cached,
    };
    let Some(live) = live else {
        let work = work_state(state, thread_id).await?;
        let change = Change {
            diff: None,
            ..thread(state, org, project, thread_id, Some(repository), true).await?
        };
        // A held read may have brought the thread up to date or asked it to resolve a
        // conflict, so it is not kept. A conflict nobody accepted is the same for as long
        // as both commits and the thread's work are: the read asks no thread, so it is kept.
        let conflict = change.state == "held" && change.held_reason.as_deref() == Some("conflict");
        let Some(read_base) = change.base_sha.clone() else {
            return Ok(change);
        };
        if (change.state == "held" && !conflict)
            || (conflict && work != work_state(state, thread_id).await?)
        {
            return Ok(change);
        }
        // Kept by the commits it was read at: a read that brought the thread up to date
        // names the merge commit it made, which the next poll's heads name too.
        let live = Live {
            state: if change.state == "merged" {
                metadata::State::Merged
            } else {
                metadata::State::Available
            },
            files: change.files.clone().unwrap_or_default(),
            conflict: conflict.then(|| (change.clone(), work)),
        };
        let mut cache = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.len() >= LIVE_LIMIT {
            cache.clear();
        }
        cache.insert(
            (remote, thread_id, read_base, change.head_sha.clone()),
            live,
        );
        return Ok(change);
    };
    let title: String = sqlx::query_scalar("SELECT COALESCE(w.title,r.data->>'title',r.id::text) FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id WHERE r.id=$1 AND r.project_id=$2")
        .bind(thread_id).bind(project).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    if let Some((conflict, _)) = live.conflict {
        return Ok(Change { title, ..conflict });
    }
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

/// The state of thread `thread`'s work, as a conflict's wording reads it.
async fn work_state(state: &AppState, thread: Uuid) -> AppResult<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?,
    )
}

/// Whether thread `thread`'s live branch has moved past `head`, read from Our Git. A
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
    binding.remote.as_deref().ok_or(AppError::Forbidden)?;
    let branch = format!("threads/{thread_id}");
    Ok(heads(&binding, &[&branch])
        .await?
        .get(&branch)
        .is_some_and(|live| live != head))
}

/// The commits `branches` point at on `binding`'s repository, from Our Git's API in one round
/// trip, or with `ls-remote` when the API can't answer for this binding.
pub(super) async fn heads(
    binding: &RepositoryBinding,
    branches: &[&str],
) -> AppResult<HashMap<String, String>> {
    match metadata::heads(binding, branches).await {
        Ok(heads) => Ok(heads),
        Err(_) => {
            Checkout::heads(
                binding.remote.as_deref().ok_or(AppError::Forbidden)?,
                branches,
            )
            .await
        }
    }
}
