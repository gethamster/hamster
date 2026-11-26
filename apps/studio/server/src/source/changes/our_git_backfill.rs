//! Changes recorded before Studio kept their counts and subject on the row, or named by an
//! older rule, are counted and named once in the background at start, so no thread read
//! downloads a branch for them. A change raised while its branch was behind its base kept
//! nothing, and its status then downloaded the branch on every read.
use super::{AppResult, status::keep_counts};
use crate::{AppState, source::submissions};
use sqlx::Row;
use uuid::Uuid;

/// How many changes one pass counts.
const BATCH: i64 = 50;
/// How long the task waits before a pass that found more to do.
const PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// The changes still to count: with no kept subject, or raised and named by an older rule.
/// A rejected change of a thread's own branch is left out (its branch is retired); a rejected
/// raised change still shows on its thread and its branch stays, so it is named again. A change
/// marked `skipped` (`SKIPPED`) is left out for good. The most recently active threads come
/// first, so the threads people open now are named first; within a thread its changes go
/// oldest first, as they were raised: each is named apart from those raised before it. A change
/// listed in `$2` failed in this run and waits for the next start.
pub(super) const PENDING: &str = "SELECT s.id,s.thread_id,s.repository_id,s.base_sha,s.head_sha,s.source_branch,p.org_id,s.project_id FROM (SELECT s.*,max(s.created_at) OVER (PARTITION BY s.thread_id) AS thread_at FROM source_submissions s) s JOIN projects p ON p.id=s.project_id WHERE (s.state<>'rejected' OR s.source_branch IS NOT NULL) AND s.base_sha IS NOT NULL AND NOT (s.id=ANY($2)) AND NOT COALESCE(s.file_stats ? 'skipped',false) AND (s.file_stats IS NULL OR NOT s.file_stats ? 'subject' OR (s.source_branch IS NOT NULL AND NOT s.file_stats ? 'subjectFrom')) ORDER BY s.thread_at DESC,s.thread_id,s.created_at,s.id LIMIT $1";

/// Why a change is left out of the count for good (`file_stats.skipped`): its repository is no
/// longer connected to its project as it was recorded, so no read can count it. A read that
/// finds the repository again counts it and drops the mark (`status::keep_counts`).
const SKIPPED: &str = "repository";

/// Counts and names each change that needs it, once. A change whose repository is no longer
/// connected as recorded is marked and left out for good; one whose branch can't be read now
/// is left for the next start.
pub(crate) async fn keep_change_counts(state: AppState) {
    let mut failed: Vec<Uuid> = Vec::new();
    loop {
        let rows = match sqlx::query(PENDING)
            .bind(BATCH)
            .bind(&failed)
            .fetch_all(&state.pool)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "Counting changes recorded without their counts is pending");
                return;
            }
        };
        if rows.is_empty() {
            return;
        }
        let (mut counted, mut skipped) = (0, 0);
        for row in &rows {
            let id: Uuid = row.get("id");
            match count(&state, row).await {
                Ok(Counted::Kept) => counted += 1,
                Ok(Counted::Unconnected) => {
                    if let Err(error) = skip(&state, id).await {
                        tracing::warn!(submission = %id, %error, "A change whose repository is gone could not be marked");
                        failed.push(id);
                    } else {
                        skipped += 1;
                    }
                }
                Err(error) => {
                    tracing::warn!(submission = %id, %error, "A change recorded without its counts could not be counted");
                    failed.push(id);
                }
            }
        }
        tracing::info!(
            counted,
            skipped,
            failed = failed.len(),
            "Counted changes recorded without their counts"
        );
        tokio::time::sleep(PAUSE).await;
    }
}

/// What became of one change.
enum Counted {
    Kept,
    /// Its repository is no longer connected to its project as recorded.
    Unconnected,
}

/// Marks change `id` as one the count leaves out for good.
async fn skip(state: &AppState, id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE source_submissions SET file_stats=COALESCE(file_stats,'{}'::jsonb)||jsonb_build_object('skipped',$2::text) WHERE id=$1")
        .bind(id)
        .bind(SKIPPED)
        .execute(&state.pool)
        .await?;
    Ok(())
}

async fn count(state: &AppState, row: &sqlx::postgres::PgRow) -> AppResult<Counted> {
    let (id, thread, repository): (Uuid, Uuid, Uuid) = (
        row.get("id"),
        row.get("thread_id"),
        row.get("repository_id"),
    );
    let (org, project): (Uuid, Uuid) = (row.get("org_id"), row.get("project_id"));
    let binding = match submissions::repository(state, org, project, thread, Some(repository)).await
    {
        Ok(binding) => binding,
        Err(crate::error::AppError::Forbidden | crate::error::AppError::NotFound) => {
            return Ok(Counted::Unconnected);
        }
        Err(error) => return Err(error),
    };
    let Some(remote) = binding.remote.as_deref() else {
        return Ok(Counted::Unconnected);
    };
    let branch = submissions::branch(thread, row.get("source_branch"));
    keep_counts(
        state,
        id,
        remote,
        &binding.base_branch,
        &branch,
        &row.get::<String, _>("base_sha"),
        &row.get::<String, _>("head_sha"),
    )
    .await?;
    Ok(Counted::Kept)
}
