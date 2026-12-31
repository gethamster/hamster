//! Trying a failed feedback investigation again, as a new job for the same report.
use super::{
    JOB_COLUMNS, Job, hold_handoff, insert_job, job_visible, projection_for, running_handoff,
    worker::feedback_job,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

/// The report a feedback job reads: its key is `feedback:<event>`, and a retry's adds
/// `:retry:<failed job>`, so each failed job has at most one retry.
fn report(source_key: &str) -> Option<Uuid> {
    source_key
        .strip_prefix("feedback:")?
        .split(':')
        .next()?
        .parse()
        .ok()
}

/// Which of these failed jobs the member can try again: feedback with no retry yet
/// whose report was not withdrawn.
pub(super) async fn retryable(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    jobs: &[Job],
) -> AppResult<Vec<Uuid>> {
    let failed: Vec<Uuid> = jobs
        .iter()
        .filter(|job| job.kind == "feedback" && job.state == "failed")
        .map(|job| job.id)
        .collect();
    if failed.is_empty() {
        return Ok(vec![]);
    }
    for action in ["create", "execute"] {
        match state.authz.check(actor, org, project, action).await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => return Ok(vec![]),
            Err(error) => return Err(error),
        }
    }
    Ok(sqlx::query_scalar(
        "SELECT job.id FROM signals_discovery_jobs job
         LEFT JOIN (
             SELECT DISTINCT ON (payload->>'feedbackId')
                 payload->>'feedbackId' AS feedback, payload->>'status' AS status
             FROM intelligence_events
             WHERE org_id=$3 AND resource_id=$2 AND producer='studio:feedback.entry'
               AND payload->>'status' IS NOT NULL
             ORDER BY payload->>'feedbackId',cursor DESC
         ) latest ON latest.feedback=job.reference->>'feedbackId'
         WHERE job.id=ANY($1) AND job.project_id=$2
         AND latest.status IS DISTINCT FROM 'withdrawn' AND NOT EXISTS (
             SELECT 1 FROM signals_discovery_jobs retry WHERE retry.project_id=$2
             AND retry.source_key='feedback:'||split_part(job.source_key,':',2)||':retry:'||job.id)",
    )
    .bind(&failed)
    .bind(project)
    .bind(org)
    .fetch_all(&state.pool)
    .await?)
}

/// Investigates the report of the failed job `failed` again. Asked again, it returns the same
/// retry. The report is read from its event: the failed job's own copy was deleted when it ended.
pub(crate) async fn retry_feedback(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    failed: Uuid,
) -> AppResult<Value> {
    for action in ["create", "execute"] {
        state.authz.check(actor, org, project, action).await?;
    }
    let job: Job = sqlx::query_as(&format!(
        "SELECT {JOB_COLUMNS} FROM signals_discovery_jobs
         WHERE id=$1 AND org_id=$2 AND project_id=$3 AND kind='feedback'"
    ))
    .bind(failed)
    .bind(org)
    .bind(project)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    if !job_visible(state, &job).await? {
        return Err(AppError::NotFound);
    }
    if job.state != "failed" {
        return Err(AppError::Conflict(
            "Only a failed investigation can be tried again.".into(),
        ));
    }
    let gone = || {
        AppError::Conflict(
            "The feedback report is no longer saved, so it cannot be investigated again.".into(),
        )
    };
    let key: String =
        sqlx::query_scalar("SELECT source_key FROM signals_discovery_jobs WHERE id=$1")
            .bind(failed)
            .fetch_one(&state.pool)
            .await?;
    let event = report(&key).ok_or_else(gone)?;
    let key = format!("feedback:{event}:retry:{failed}");
    let retried: Option<Job> = sqlx::query_as(&format!(
        "SELECT {JOB_COLUMNS} FROM signals_discovery_jobs
         WHERE project_id=$1 AND source_key=$2"
    ))
    .bind(project)
    .bind(&key)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(retried) = retried {
        return projection_for(state, actor, &retried, false).await;
    }

    let grant = running_handoff(state, org, project).await?;
    let mut tx = state.pool.begin().await?;
    for action in ["create", "execute"] {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, project, action)
            .await?;
    }
    let row = sqlx::query(
        "SELECT event.payload, (
             SELECT entry.payload->>'status' FROM intelligence_events entry
             WHERE entry.org_id=event.org_id AND entry.resource_id=event.resource_id
               AND entry.producer='studio:feedback.entry' AND entry.thread_key=event.thread_key
               AND entry.payload->>'feedbackId'=event.payload->'evidence'->>'feedbackId'
               AND entry.payload->>'status' IS NOT NULL
             ORDER BY entry.cursor DESC LIMIT 1) IS NOT DISTINCT FROM 'withdrawn' AS withdrawn
         FROM intelligence_events event WHERE event.id=$1 AND event.org_id=$2
           AND event.resource_id=$3 AND event.producer='studio:signals.feedback'",
    )
    .bind(event)
    .bind(org)
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(gone)?;
    if row.get("withdrawn") {
        return Err(AppError::Conflict(
            "This feedback report was withdrawn, so it cannot be investigated again.".into(),
        ));
    }
    hold_handoff(&mut tx, project, grant).await?;
    let request = feedback_job(org, project, key, &row.get("payload"));
    let job = insert_job(&mut tx, &request).await?;
    tx.commit().await?;
    projection_for(state, actor, &job, false).await
}
