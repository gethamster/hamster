//! A running turn that shows no sign of work is recovered, not waited on.
//!
//! The harness has no whole-turn deadline, and its history says `running` from
//! `turn.started` until the turn ends. A turn that hangs inside the sandbox (a tool that
//! never returns, an agent process that stopped making progress) therefore looked the same
//! as a working one for as long as the sandbox stayed up: the thread said it was running
//! and nothing moved.
//!
//! Studio now reads the signs of work it already stores. When a running thread has shown
//! none for [`SILENT_LIMIT_SECONDS`], Studio reports its generation lost, exactly as the lifecycle
//! owner does for a sandbox that stopped serving. The owner then restarts the same sandbox
//! with the installed agent, keeping its files, and the thread continues from a recovery
//! notice (`minion::replacement_continuation`). A thread that goes silent again after
//! [`RECOVERIES`] such restarts is handed to a person instead of being restarted forever.
//!
//! A hung turn does not hold a sandbox either, except while a live Cursor session runs:
//! each of its reports counts as progress, so its thread is never silent. A stop waits
//! for a turn to finish, but not for a silent turn of work that is not running
//! ([`hung`], used by `minion::reconcile_one`): the sandbox stops when it is idle, with
//! its files, and the next message wakes a new generation.

use super::*;

/// The longest a working turn can stay silent, with margin. Each wait inside a turn is
/// bounded at 30 minutes: a shell command and a validation run by the agent
/// (`apps/agent/src/command_journal.rs`, `validation.rs`), a model reply by the model
/// relay. A Claude or Codex session's output grows, or its saved code changes, while it
/// works; a session that only stays alive shows neither. Cursor prints only when its turn
/// ends, so each of its reports counts as progress.
pub(super) const SILENT_LIMIT_SECONDS: i64 = 45 * 60;

/// Restarts for silence inside [`RECOVERY_WINDOW_HOURS`] before a person is asked.
pub(super) const RECOVERIES: i64 = 3;
const RECOVERY_WINDOW_HOURS: i32 = 6;

/// Stored with the recovery and shown in the thread's recovery notice.
pub(super) const REASON: &str = "the delivery agent showed no progress for 45 minutes";

/// What a running thread's stored signs of work say.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Silence {
    /// It showed work within the limit, or it has no environment of its own.
    Working,
    /// Its generation was reported lost; the lifecycle owner restarts it.
    Recovering,
    /// It went silent again after every restart; the text is the thread's progress.
    Exhausted(String),
}

/// The decision for one thread, apart from the reads that feed it.
pub(super) fn decide(silent_seconds: i64, earlier_recoveries: i64) -> Decision {
    if silent_seconds < SILENT_LIMIT_SECONDS {
        Decision::Wait
    } else if earlier_recoveries >= RECOVERIES {
        Decision::Ask
    } else {
        Decision::Recover
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Wait,
    Recover,
    Ask,
}

/// One row per thread environment that serves: its generation, the seconds since its
/// last sign of work, and its earlier restarts for silence.
///
/// The signs of work are the newest copied event of the conversation, the newest change
/// of saved code, the newest coding session progress and the start of the current
/// generation. A coding report of a live process whose output did not grow, or a
/// re-commit of unchanged code, is not progress (`progressed_at`). While a coding
/// session of the generation runs, the conversation's events are not signs either: the
/// minion's turn then only waits on the session (`delivery_run` returns `running` every
/// 40 minutes), so the session's progress decides. All
/// are written by Studio when the sandbox reports them, so a Studio or owner restart
/// only delays them; it does not make a working thread look silent for 45 minutes.
///
/// The environment row's own `updated_at` counts only while the phase is `active`,
/// where it moves with a start, a readiness report and a delivered message. Under a
/// suspension request every quiescence look rewrites it (`minion::reconcile_one`), so
/// there it says nothing about work, and a thread hung for long is in that phase.
const SIGNS: &str = "SELECT e.generation,
        EXTRACT(EPOCH FROM now()-COALESCE(GREATEST(
            CASE WHEN e.phase='active' THEN e.updated_at END,
            (SELECT max(b.created_at) FROM team_delivery_bindings b WHERE b.thread_id=e.thread_id AND b.generation=e.generation),
            CASE WHEN NOT EXISTS(SELECT 1 FROM team_coding_attempts c WHERE c.thread_id=e.thread_id AND c.generation=e.generation AND c.state='running') THEN (SELECT recorded_at FROM conversation_events WHERE conversation_id=$2 ORDER BY generation DESC,harness_index DESC LIMIT 1) END,
            (SELECT max(progressed_at) FROM team_code_checkpoints WHERE thread_id=$1),
            (SELECT max(progressed_at) FROM team_coding_attempts WHERE thread_id=$1)),e.updated_at))::bigint AS silent_seconds,
        (SELECT count(*) FROM team_delivery_recoveries r WHERE r.thread_id=$1 AND r.lost_reason=$3 AND r.lost_at>now()-make_interval(hours=>$4)) AS earlier
    FROM team_delivery_environments e
    WHERE e.thread_id=$1 AND e.phase IN ('active','suspend_requested')";

async fn signs(
    state: &AppState,
    thread: Uuid,
    conversation: Uuid,
) -> AppResult<Option<(i64, i64, i64)>> {
    Ok(sqlx::query(SIGNS)
        .bind(thread)
        .bind(conversation)
        .bind(REASON)
        .bind(RECOVERY_WINDOW_HOURS)
        .fetch_optional(&state.pool)
        .await?
        .map(|row| {
            (
                row.get("generation"),
                row.get("silent_seconds"),
                row.get("earlier"),
            )
        }))
}

/// Whether a serving thread has shown no sign of work for the limit.
pub(super) async fn silent(state: &AppState, thread: Uuid, conversation: Uuid) -> AppResult<bool> {
    Ok(signs(state, thread, conversation)
        .await?
        .is_some_and(|(_, silent_seconds, _)| silent_seconds >= SILENT_LIMIT_SECONDS))
}

/// Whether a turn that still reads `running` is a hung turn that a stop need not wait
/// for: its thread's work is not running (it ended, failed, or is blocked for a
/// person) and the thread is silent. Running work is not stopped here; [`check`]
/// restarts it so that it continues.
pub(super) fn hung(lifecycle: &str, work: &str, silent: bool) -> bool {
    lifecycle == "running" && work != "running" && silent
}

/// Checks one thread whose history says its turn is running.
pub(super) async fn check(
    state: &AppState,
    thread: Uuid,
    conversation: Uuid,
) -> AppResult<Silence> {
    let Some((generation, silent_seconds, earlier)) = signs(state, thread, conversation).await?
    else {
        return Ok(Silence::Working);
    };
    match decide(silent_seconds, earlier) {
        Decision::Wait => Ok(Silence::Working),
        Decision::Ask => {
            tracing::warn!(%thread, silent_seconds, "silent delivery thread needs a person");
            Ok(Silence::Exhausted(exhausted()))
        }
        Decision::Recover => {
            // The owner's own report for this generation can arrive first; then the
            // thread is already recovering and this report is refused.
            match super::minion::lifecycle_action(
                state,
                &json!({"action":"lost","threadId":thread,"generation":generation,"reason":REASON}),
            )
            .await
            {
                Ok(_) => {
                    tracing::warn!(%thread, generation, silent_seconds, "silent delivery thread reported lost for recovery");
                    Ok(Silence::Recovering)
                }
                Err(AppError::Conflict(_)) => Ok(Silence::Working),
                Err(error) => Err(error),
            }
        }
    }
}

/// Written for the person who owns the thread: what happened and the one step to take.
pub(super) fn exhausted() -> String {
    format!(
        "The delivery agent stopped making progress {RECOVERIES} times. System restarted its \
         environment each time and it stopped again. Its saved work is kept. Start a new \
         thread to continue this work."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_silent_turn_of_work_that_is_not_running_is_hung() {
        for work in ["blocked", "failed", "completed", "waiting", "queued"] {
            assert!(hung("running", work, true), "{work}");
            assert!(!hung("running", work, false), "{work} shows work");
        }
        assert!(
            !hung("running", "running", true),
            "running work is restarted, not stopped"
        );
        assert!(
            !hung("ready", "blocked", true),
            "a finished turn needs no exception"
        );
    }

    #[test]
    fn a_turn_inside_the_limit_is_left_to_work() {
        assert_eq!(decide(0, 0), Decision::Wait);
        assert_eq!(decide(SILENT_LIMIT_SECONDS - 1, RECOVERIES), Decision::Wait);
    }

    #[test]
    fn a_silent_turn_is_recovered_until_restarts_are_used_up() {
        assert_eq!(decide(SILENT_LIMIT_SECONDS, 0), Decision::Recover);
        assert_eq!(
            decide(SILENT_LIMIT_SECONDS, RECOVERIES - 1),
            Decision::Recover
        );
        assert_eq!(decide(SILENT_LIMIT_SECONDS * 10, RECOVERIES), Decision::Ask);
    }
}
