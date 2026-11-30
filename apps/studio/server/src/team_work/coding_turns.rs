//! One record per coding-session turn and sandbox generation (`team_coding_turns`), so
//! activity and billing can count coding minutes per sandbox start. The attempt row in
//! `team_coding_attempts` keeps only the latest turn and generation; this keeps each.

use crate::error::AppResult;
use uuid::Uuid;

/// Attempt states that end a turn. `exited_unobserved` ends it too, but a later report
/// of the same turn may still say how it really ended (the attempt row allows that).
const ENDING: &str = "('idle','failed','cancelled','interrupted','exited_unobserved')";

/// One applied `team.coding` report.
pub(super) struct Report<'a> {
    pub thread: Uuid,
    pub attempt: &'a str,
    pub turn: i32,
    pub generation: i64,
    pub harness: &'a str,
    pub state: &'a str,
}

/// Records `report` in the caller's transaction. Call it only for a report the attempt
/// row accepted: a delayed one for an older turn must not open a turn again.
pub(super) async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    report: &Report<'_>,
) -> AppResult<()> {
    // The attempt moved on to this turn and generation, so any other turn of it that
    // never reported an end is over. It ended when it was last seen.
    sqlx::query("UPDATE team_coding_turns SET ended_at=last_seen_at,final_state='exited_unobserved' WHERE thread_id=$1 AND attempt_id=$2 AND ended_at IS NULL AND NOT (turn=$3 AND generation=$4)")
        .bind(report.thread).bind(report.attempt).bind(i64::from(report.turn)).bind(report.generation)
        .execute(&mut **tx).await?;
    // A turn that ended stays ended, except one that exited unobserved: a later report
    // of it says how it ended, or that it still runs.
    sqlx::query(&format!("INSERT INTO team_coding_turns AS t(thread_id,attempt_id,turn,generation,harness,ended_at,final_state) VALUES($1,$2,$3,$4,$5,CASE WHEN $6::text IN {ENDING} THEN now() END,CASE WHEN $6::text IN {ENDING} THEN $6::text END) ON CONFLICT(thread_id,attempt_id,turn,generation) DO UPDATE SET last_seen_at=now(),ended_at=excluded.ended_at,final_state=excluded.final_state WHERE t.final_state IS NULL OR t.final_state='exited_unobserved'"))
        .bind(report.thread).bind(report.attempt).bind(i64::from(report.turn)).bind(report.generation)
        .bind(report.harness).bind(report.state)
        .execute(&mut **tx).await?;
    Ok(())
}

/// The sandbox generations a stop or replacement ended.
#[derive(Clone, Copy)]
pub(super) enum Ended {
    /// The one generation that stopped.
    Generation(i64),
    /// Every generation before this one, which replaced them.
    Before(i64),
    /// Every generation: the thread's work stopped.
    All,
}

/// Ends the open turns of the generations in `ended`, at now, as `interrupted`. Call it
/// with the update that marks their attempts interrupted.
pub(super) async fn interrupt<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    thread: Uuid,
    ended: Ended,
) -> AppResult<()> {
    let (from, to) = match ended {
        Ended::Generation(g) => (Some(g), Some(g)),
        Ended::Before(g) => (None, Some(g - 1)),
        Ended::All => (None, None),
    };
    sqlx::query("UPDATE team_coding_turns SET ended_at=GREATEST(now(),last_seen_at),final_state='interrupted' WHERE thread_id=$1 AND ended_at IS NULL AND ($2::bigint IS NULL OR generation>=$2) AND ($3::bigint IS NULL OR generation<=$3)")
        .bind(thread).bind(from).bind(to)
        .execute(executor).await?;
    Ok(())
}
