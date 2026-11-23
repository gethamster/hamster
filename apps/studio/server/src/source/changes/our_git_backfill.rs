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
/// raised change still shows on its thread and its branch stays, so it is named again. Oldest
/// first, as a series of changes was raised: each is named apart from those raised before it.
/// A change listed in `$2` failed in this run and waits for the next start.
const PENDING: &str = "SELECT s.id,s.thread_id,s.repository_id,s.base_sha,s.head_sha,s.source_branch,p.org_id,s.project_id FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE (s.state<>'rejected' OR s.source_branch IS NOT NULL) AND s.base_sha IS NOT NULL AND NOT (s.id=ANY($2)) AND (s.file_stats IS NULL OR NOT s.file_stats ? 'subject' OR (s.source_branch IS NOT NULL AND NOT s.file_stats ? 'subjectFrom')) ORDER BY s.created_at,s.id LIMIT $1";

/// Counts and names each change that needs it, once. A change whose branch can't be read
/// (gone, or its repository disconnected) is left for the next start.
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
        let mut counted = 0;
        for row in &rows {
            let id: Uuid = row.get("id");
            match count(&state, row).await {
                Ok(()) => counted += 1,
                Err(error) => {
                    tracing::warn!(submission = %id, %error, "A change recorded without its counts could not be counted");
                    failed.push(id);
                }
            }
        }
        tracing::info!(
            counted,
            failed = failed.len(),
            "Counted changes recorded without their counts"
        );
        tokio::time::sleep(PAUSE).await;
    }
}

async fn count(state: &AppState, row: &sqlx::postgres::PgRow) -> AppResult<()> {
    let (id, thread, repository): (Uuid, Uuid, Uuid) = (
        row.get("id"),
        row.get("thread_id"),
        row.get("repository_id"),
    );
    let (org, project): (Uuid, Uuid) = (row.get("org_id"), row.get("project_id"));
    let binding = submissions::repository(state, org, project, thread, Some(repository)).await?;
    let remote = binding
        .remote
        .as_deref()
        .ok_or(crate::error::AppError::Forbidden)?;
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
    Ok(())
}
