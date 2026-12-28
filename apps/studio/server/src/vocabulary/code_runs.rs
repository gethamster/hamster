//! When runs may read a project's code, so that scans of the code never cause a surprise bill.
//! A first scan leaves one item per code folder, and one run reads each. Every later scan that
//! finds a new commit leaves one item; these wait and are read together, once a day or when they
//! fill a run. Beyond a daily limit all of it waits, in the same order and without being dropped.
//! People's words are learned meanwhile, on their own schedule.
use super::{
    dreaming::{BATCH, ready},
    evidence, settings,
};
use crate::error::AppResult;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

/// Runs a project may start in 24 hours that read its code.
pub const CODE_RUNS_PER_DAY: i64 = 100;

/// An item that a first scan left for one code folder; any other code item is a later commit's.
pub(super) const FOLDER: &str = "source='inventory' AND reference LIKE 'inventory:%#%'";

/// SQL condition: the commits of `project` that wait are read now, because the oldest has waited
/// for a day or because they fill a run.
fn commits_due(project: &str) -> String {
    let ready = ready();
    format!(
        "(SELECT COALESCE(min(captured_at)<=now()-interval '1 day',false) OR count(*)>={BATCH} \
         FROM vocabulary_evidence WHERE project_id={project} AND {ready} AND source='inventory' AND NOT ({FOLDER}))"
    )
}

/// `FROM` clause: the runs of `project` in the last 24 hours that read code.
fn recent(project: &str) -> String {
    format!(
        "FROM vocabulary_runs r WHERE r.project_id={project} AND r.created_at>now()-interval '1 day' \
         AND EXISTS(SELECT 1 FROM vocabulary_evidence c WHERE c.id=ANY(r.evidence_ids) AND c.source='inventory')"
    )
}

/// SQL condition on a settings row `s`: its project has text that a run may read now.
pub(super) fn waits() -> String {
    let (ready, recent) = (ready(), recent("s.project_id"));
    let commits_due = commits_due("s.project_id");
    let any =
        format!("SELECT 1 FROM vocabulary_evidence WHERE project_id=s.project_id AND {ready} AND ");
    format!(
        "(EXISTS({any} source<>'inventory') OR ((EXISTS({any} {FOLDER}) OR {commits_due}) AND (SELECT count(*) {recent})<{CODE_RUNS_PER_DAY}))"
    )
}

/// How many runs of the last 24 hours read the project's code.
pub(super) async fn started(tx: &mut Transaction<'_, Postgres>, project: Uuid) -> AppResult<i64> {
    Ok(
        sqlx::query_scalar(&format!("SELECT count(*) {}", recent("$1")))
            .bind(project)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// Whether the project's waiting commits are read now.
pub(super) async fn commits_are_due(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(&format!("SELECT {}", commits_due("$1")))
        .bind(project)
        .fetch_one(&mut **tx)
        .await?)
}

/// Whether a run over these items reads code.
pub(super) async fn reads(tx: &mut Transaction<'_, Postgres>, leased: &[Uuid]) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM vocabulary_evidence WHERE id=ANY($1) AND source='inventory')",
    )
    .bind(leased)
    .fetch_one(&mut **tx)
    .await?)
}

/// The project is at its limit: its code waits until the oldest of the counted runs is a day
/// old. The wait is ours, so the retention of that text starts again. Returns how many items
/// wait. Other text keeps its schedule.
pub(super) async fn hold(tx: &mut Transaction<'_, Postgres>, project: Uuid) -> AppResult<u64> {
    let ready = ready();
    let waiting = sqlx::query(&format!("UPDATE vocabulary_evidence SET expires_at=GREATEST(expires_at,now()+make_interval(days=>$2)) WHERE id IN (SELECT id FROM vocabulary_evidence WHERE project_id=$1 AND {ready} AND source='inventory' FOR UPDATE SKIP LOCKED)"))
        .bind(project).bind(evidence::RETENTION_DAYS).execute(&mut **tx).await?.rows_affected();
    let recent = recent("$1");
    sqlx::query(&format!("UPDATE vocabulary_settings SET due_reason='schedule',next_due_at=LEAST(now()+make_interval(hours=>$2),(SELECT r.created_at+interval '1 day' {recent} ORDER BY r.created_at DESC OFFSET $3 LIMIT 1)) WHERE project_id=$1"))
        .bind(project).bind(settings::CADENCE_HOURS).bind(CODE_RUNS_PER_DAY - 1).execute(&mut **tx).await?;
    Ok(waiting)
}
