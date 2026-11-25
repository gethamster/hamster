//! Completed threads whose own branch holds commits nobody sent for review.
//!
//! Asking Our Git about every finished thread on every list load costs more as finished threads
//! pile up, so the answer is kept (`thread_branch_heads`) and read with one query. A background
//! task asks Git, in batches and one metadata request per repository, for each completed thread
//! with no kept answer (it just finished, or the table is new) or whose repository saw a push
//! since (`source_repository_refs`, moved by Studio's Git route). Whether a change was raised at
//! the branch's head is read from `source_submissions` on every read, so raising, rejecting or
//! merging a change never makes a kept answer stale.
use super::{AppResult, metadata};
use crate::{AppState, source::RepositoryBinding};
use serde_json::Value;
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

/// The most threads asked of one repository in one request.
const CHUNK: usize = 100;
/// The most completed threads one pass looks at.
const BATCH: i64 = 300;
const BUSY: std::time::Duration = std::time::Duration::from_secs(2);
const QUIET: std::time::Duration = std::time::Duration::from_secs(20);

/// Completed threads with an Our Git repository whose kept answer is missing or older than that
/// repository's last push, the most recently active first.
const STALE: &str = "SELECT w.thread_id,b.repositories FROM team_work w JOIN thread_source_bindings b ON b.thread_id=w.thread_id \
 WHERE w.state='completed' AND EXISTS (SELECT 1 FROM jsonb_array_elements(b.repositories) s WHERE s->>'provider'='our_git' AND NOT EXISTS ( \
   SELECT 1 FROM thread_branch_heads h WHERE h.thread_id=w.thread_id AND h.repository_id::text=s->>'repositoryId' \
   AND h.refs_version >= COALESCE((SELECT v.version FROM source_repository_refs v WHERE v.full_name=s->>'fullName'),0))) \
 ORDER BY w.updated_at DESC,w.thread_id LIMIT $1";

/// Keeps every completed thread's branch answer current, for as long as Studio runs.
pub(crate) async fn keep_branch_heads(state: AppState) {
    loop {
        let pause = match refresh(&state).await {
            Ok(0) => QUIET,
            Ok(_) => BUSY,
            Err(error) => {
                tracing::warn!(%error, "Thread branches could not be refreshed");
                QUIET
            }
        };
        tokio::time::sleep(pause).await;
    }
}

/// One pass: asks Git about the stale threads and keeps the answers. Returns how many threads
/// it looked at.
pub(crate) async fn refresh(state: &AppState) -> AppResult<usize> {
    let rows = sqlx::query(STALE)
        .bind(BATCH)
        .fetch_all(&state.pool)
        .await?;
    let mut by_repository: HashMap<String, (RepositoryBinding, Vec<Uuid>)> = HashMap::new();
    for row in &rows {
        let thread: Uuid = row.get("thread_id");
        let bindings: Vec<RepositoryBinding> =
            serde_json::from_value(row.get::<Value, _>("repositories")).unwrap_or_default();
        for binding in bindings
            .into_iter()
            .filter(|b| b.provider == crate::source::Provider::OurGit)
        {
            by_repository
                .entry(binding.repository_id.clone())
                .or_insert_with(|| (binding, Vec::new()))
                .1
                .push(thread);
        }
    }
    for (binding, threads) in by_repository.into_values() {
        for chunk in threads.chunks(CHUNK) {
            if let Err(error) = keep(state, &binding, chunk).await {
                tracing::warn!(repository = %binding.full_name, %error, "A repository's thread branches could not be read");
            }
        }
    }
    Ok(rows.len())
}

pub(crate) async fn keep(
    state: &AppState,
    binding: &RepositoryBinding,
    threads: &[Uuid],
) -> AppResult<()> {
    let repository: Uuid = binding
        .repository_id
        .parse()
        .map_err(|_| super::AppError::Forbidden)?;
    // Read before Git is asked: a push that lands meanwhile leaves the row stale.
    let version = metadata::refs_version(&state.pool, &binding.full_name)
        .await
        .ok_or_else(|| super::AppError::Unavailable("Refs version unreadable.".into()))?;
    let branches = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        metadata::branches_listed(&state.pool, binding, threads),
    )
    .await
    .map_err(|_| super::AppError::Unavailable("Source listing timed out.".into()))??;
    let (mut ids, mut heads, mut ahead) = (Vec::new(), Vec::new(), Vec::new());
    for thread in threads {
        ids.push(*thread);
        match branches.get(thread) {
            Some(b) => {
                heads.push(b.head.clone());
                ahead.push(b.state != metadata::State::Merged && b.head != b.base);
            }
            None => {
                heads.push(String::new());
                ahead.push(false);
            }
        }
    }
    sqlx::query(
        "INSERT INTO thread_branch_heads(thread_id,repository_id,full_name,head_sha,ahead,refs_version) \
         SELECT t,$2,$3,h,a,$4 FROM unnest($1::uuid[],$5::text[],$6::bool[]) AS x(t,h,a) \
         ON CONFLICT (thread_id,repository_id) DO UPDATE SET full_name=EXCLUDED.full_name,head_sha=EXCLUDED.head_sha,ahead=EXCLUDED.ahead,refs_version=EXCLUDED.refs_version,checked_at=now()",
    )
    .bind(&ids)
    .bind(repository)
    .bind(&binding.full_name)
    .bind(version)
    .bind(&heads)
    .bind(&ahead)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// The threads among `threads` whose kept branch answer says commits are ahead and for which no
/// change was ever recorded at that head (a rejected one counts: someone decided), with the
/// repository and head. One query, no Git. A thread with several repositories gives one of them.
pub(crate) async fn unraised(
    pool: &sqlx::PgPool,
    threads: &[Uuid],
) -> HashMap<Uuid, (Uuid, String)> {
    sqlx::query_as::<_, (Uuid, Uuid, String)>(
        "SELECT h.thread_id,h.repository_id,h.head_sha FROM thread_branch_heads h WHERE h.thread_id=ANY($1) AND h.ahead \
         AND NOT EXISTS (SELECT 1 FROM source_submissions s WHERE s.thread_id=h.thread_id AND s.head_sha=h.head_sha) \
         ORDER BY h.thread_id,h.repository_id",
    )
    .bind(threads)
    .fetch_all(pool)
    .await
    .inspect_err(|error| tracing::warn!(%error, "Kept thread branches could not be read"))
    .unwrap_or_default()
    .into_iter()
    .rev()
    .map(|(thread, repository, head)| (thread, (repository, head)))
    .collect()
}
