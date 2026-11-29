//! A stop never waits forever on an unfinished agent turn.
//!
//! When Studio asks a thread environment to stop or suspend (`minion::ask_stop`, `promote`),
//! it records when (`stop_requested_at`). The lifecycle owner then asks the sandbox to wind
//! down: it ends a running coding session, so the delivery agent's turn can finish and save
//! its code. Studio waits for that turn for at most [`GRACE_MINUTES`]. After that it cuts the
//! turn off: the environment becomes `quiesced`, so the owner stops the sandbox and keeps its
//! disk, the thread says so in plain words ([`CUT_OFF`]), and running work waits for a
//! message. A history that cannot be read, or a coding session that keeps writing, no longer
//! extends the wait (`minion::reconcile_one`, the owner's `acknowledge`).
//!
//! [`sweep`] is the backstop: an environment asked to stop more than [`SWEEP_MINUTES`] ago
//! that is still allocated is cut off at once, and every such environment is logged with why.
//! A member's stop and a merge already retire the sandbox without waiting (`end_in_tx`).
use super::*;

/// The longest a stop waits for the agent's turn to end on its own.
pub(super) const GRACE_MINUTES: i64 = 10;
/// An environment asked to stop longer ago than this and still allocated is swept.
pub(super) const SWEEP_MINUTES: i64 = 30;
/// The most environments one sweep handles.
const SWEEP_BATCH: i64 = 50;
/// How often the reconcile loop, which runs every second, sweeps.
const SWEEP_EVERY_SECONDS: i64 = 60;

/// What the thread reads when a stop cut its agent's turn off. People read it.
pub(super) const CUT_OFF: &str = "This sandbox stopped after waiting 10 minutes for the delivery agent to finish its turn, so the stop cut that turn off. The sandbox's files are kept. Send a message to continue the work.";

/// What the thread reads when its sandbox stopped serving while it was asked to stop: the
/// owner reported it lost, and it stays stopped instead of being restarted. People read it.
pub(super) const ENDED_BY_LOSS: &str = "This sandbox stopped serving while it was being stopped, so it stays stopped and the delivery agent's unfinished turn ended there. The sandbox's files are kept. Send a message to continue the work.";

/// Thread environment `e` was asked to stop at least [`GRACE_MINUTES`] ago. SQL.
pub(super) fn overdue() -> String {
    format!("COALESCE(e.stop_requested_at<now()-make_interval(mins=>{GRACE_MINUTES}),false)")
}

/// The next step for an environment asked to stop.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// The turn may still end on its own.
    Wait,
    /// Nothing runs: stop now.
    Quiesce,
    /// A turn still runs, hung or past the grace period: stop now and say it was cut off.
    CutOff,
}

/// The step for a stop asked `asked_seconds` ago. `lifecycle` is the turn's observed state,
/// or `None` when its history could not be read; `hung` says a running turn is hung
/// (`stall::hung`).
pub(super) fn step(lifecycle: Option<&str>, hung: bool, asked_seconds: i64) -> Step {
    let overdue = asked_seconds >= GRACE_MINUTES * 60;
    match lifecycle {
        Some("running") if hung || overdue => Step::CutOff,
        Some("running") => Step::Wait,
        Some(_) => Step::Quiesce,
        None if overdue => Step::CutOff,
        None => Step::Wait,
    }
}

/// Moves `thread`'s environment from `suspend_requested` to `quiesced` for `generation`, so
/// the owner stops it and keeps its disk. With a `notice` ([`CUT_OFF`], [`ENDED_BY_LOSS`]) a
/// turn was ended: running work then waits for a message, and the thread says so, once per
/// generation. `observed` is the turn's lifecycle that running work takes otherwise.
/// Returns whether this call moved the environment.
pub(super) async fn quiesce(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    generation: i64,
    observed: &str,
    notice: Option<&'static str>,
) -> AppResult<bool> {
    let changed = sqlx::query("UPDATE team_delivery_environments SET phase='quiesced',stop_requested_at=COALESCE(stop_requested_at,now()),updated_at=now() WHERE thread_id=$1 AND generation=$2 AND phase='suspend_requested'")
        .bind(thread)
        .bind(generation)
        .execute(&mut **tx)
        .await?;
    if changed.rows_affected() != 1 {
        return Ok(false);
    }
    let state = if notice.is_some() && observed == "running" {
        "ready"
    } else {
        observed
    };
    // Stored status must not keep reporting a stopped environment as running.
    let progress = notice;
    let moved = sqlx::query("UPDATE team_work SET state=$2,progress=CASE WHEN $3::text IS NULL THEN progress ELSE $3||CASE WHEN progress='' THEN '' ELSE ' Last progress: '||progress END END,updated_at=now() WHERE thread_id=$1 AND state='running'")
        .bind(thread)
        .bind(state)
        .bind(progress)
        .execute(&mut **tx)
        .await?;
    if state == "failed" && moved.rows_affected() == 1 {
        crate::thread_conversation::record_outcome(tx, thread, "failed", None, None).await?;
    }
    if let Some(notice) = notice {
        tell(tx, thread, generation, notice).await?;
    }
    Ok(true)
}

/// Says on the thread that the stop ended the agent's turn (`notice`), as the delivery sandbox's
/// comment for the member it acts for, once per generation. A stopped or closed thread
/// gets none: it is not continued.
async fn tell(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    generation: i64,
    notice: &str,
) -> AppResult<()> {
    let Some(work) = sqlx::query(
        "SELECT org_id,project_id,actor_id FROM team_work WHERE thread_id=$1 AND state<>'stopped'",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(());
    };
    if crate::workspace::lifecycle::closed_as(&mut **tx, thread)
        .await?
        .is_some()
    {
        return Ok(());
    }
    crate::thread_conversation::record(
        &mut **tx,
        crate::thread_conversation::Entry {
            org: work.get("org_id"),
            project: work.get("project_id"),
            thread: Some(thread),
            actor: Some(work.get("actor_id")),
            kind: "comment",
            subject: None,
            addressed: Vec::new(),
            body: Some(notice),
            data: json!({"agent": super::sandbox_writes::AGENT, "mediaIds": [], "stopCutOff": {"generation": generation, "graceMinutes": GRACE_MINUTES}}),
            operation: format!("sandbox-stop-cut-off:{thread}:{generation}"),
        },
    )
    .await?;
    Ok(())
}

/// One environment asked to stop longer ago than [`SWEEP_MINUTES`] and still allocated.
#[derive(sqlx::FromRow)]
struct Overdue {
    thread_id: Uuid,
    generation: i64,
    phase: String,
    asked_minutes: i64,
}

/// Cuts off every environment asked to stop more than [`SWEEP_MINUTES`] ago that still
/// waits for its turn, and logs each one still allocated with why. `quiesced` and
/// `suspending` ones wait for the owner, which retries its stop on every pass; they are
/// logged so a stop that keeps failing is seen. Runs at most once a minute; returns how
/// many it cut off.
pub(crate) async fn sweep(state: &AppState) -> AppResult<usize> {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp();
    if now - LAST.load(Ordering::Relaxed) < SWEEP_EVERY_SECONDS {
        return Ok(0);
    }
    LAST.store(now, Ordering::Relaxed);
    sweep_now(state).await
}

/// [`sweep`], now.
pub(super) async fn sweep_now(state: &AppState) -> AppResult<usize> {
    let rows: Vec<Overdue> = sqlx::query_as(&format!("SELECT e.thread_id,e.generation,e.phase,(EXTRACT(EPOCH FROM now()-e.stop_requested_at)/60)::bigint AS asked_minutes FROM team_delivery_environments e WHERE e.phase IN ('suspend_requested','quiesced','suspending') AND e.stop_requested_at<now()-make_interval(mins=>{SWEEP_MINUTES}) ORDER BY e.stop_requested_at LIMIT {SWEEP_BATCH}"))
        .fetch_all(&state.pool)
        .await?;
    let mut cut = 0;
    for row in rows {
        let thread = row.thread_id;
        if row.phase != "suspend_requested" {
            tracing::warn!(%thread, generation = row.generation, phase = row.phase, asked_minutes = row.asked_minutes,
                "A delivery sandbox asked to stop is still allocated: the lifecycle owner has not confirmed its stop yet");
            continue;
        }
        let mut tx = state.pool.begin().await?;
        // A delivery holding the row is moving it on; the next sweep looks again.
        let held = sqlx::query("SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 AND generation=$2 AND phase='suspend_requested' FOR UPDATE SKIP LOCKED")
            .bind(thread).bind(row.generation).fetch_optional(&mut *tx).await?;
        if held.is_none() {
            continue;
        }
        if quiesce(&mut tx, thread, row.generation, "running", Some(CUT_OFF)).await? {
            tracing::warn!(%thread, generation = row.generation, asked_minutes = row.asked_minutes,
                "Stopping a delivery sandbox that was asked to stop and still waited for its agent's turn; the turn is cut off and the sandbox's files are kept");
            cut += 1;
        }
        tx.commit().await?;
    }
    Ok(cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: i64 = GRACE_MINUTES * 60;

    #[test]
    fn a_turn_that_never_finishes_is_cut_off_at_the_grace_period() {
        assert_eq!(step(Some("running"), false, 0), Step::Wait);
        assert_eq!(step(Some("running"), false, GRACE - 1), Step::Wait);
        assert_eq!(step(Some("running"), false, GRACE), Step::CutOff);
        assert_eq!(step(Some("running"), false, GRACE * 500), Step::CutOff);
    }

    #[test]
    fn a_hung_turn_is_cut_off_at_once() {
        assert_eq!(step(Some("running"), true, 0), Step::CutOff);
    }

    #[test]
    fn a_finished_turn_stops_without_a_notice() {
        for lifecycle in ["ready", "completed", "failed", "blocked"] {
            assert_eq!(
                step(Some(lifecycle), false, 0),
                Step::Quiesce,
                "{lifecycle}"
            );
            assert_eq!(
                step(Some(lifecycle), false, GRACE),
                Step::Quiesce,
                "{lifecycle}"
            );
        }
    }

    #[test]
    fn an_unreadable_history_holds_a_stop_only_for_the_grace_period() {
        assert_eq!(step(None, false, GRACE - 1), Step::Wait);
        assert_eq!(step(None, false, GRACE), Step::CutOff);
    }

    #[test]
    fn the_notice_states_the_grace_period_it_waited() {
        assert!(CUT_OFF.contains(&format!("{GRACE_MINUTES} minutes")));
        assert!(CUT_OFF.chars().count() <= super::super::sandbox_writes::COMMENT_CHARS);
    }
}
