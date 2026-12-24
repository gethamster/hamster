//! A thread whose sandbox waits for a free machine says so, in place of a time a full cluster
//! cannot keep. Only the sandbox owner sees the wait. It tells Studio about once a minute
//! (`Owner::report_machine_wait` in the agent), so a report nobody repeats lapses by itself:
//! after an owner restart, or with an older owner, the thread reads as an ordinary start.
use super::*;

/// The wait a thread's environment `e` is in now, NULL when it waits for no machine.
pub(super) const CURRENT: &str = "CASE WHEN e.machine_wait_at>now()-interval '150 seconds' AND e.phase IN ('requested','suspended','lost') THEN e.machine_wait_kind END";

/// What waits for the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Waits {
    /// A sandbox that holds no files yet: a first start, or one that takes over for a lost one.
    New,
    /// The sandbox with the thread's files.
    Kept,
    /// The new sandbox of a move. The files stay in the old one until the move is done.
    Move,
}

impl Waits {
    /// A word this Studio does not know reads as `New`, which says nothing about files.
    pub(super) fn parse(word: &str) -> Self {
        match word {
            "kept" => Self::Kept,
            "move" => Self::Move,
            _ => Self::New,
        }
    }

    const fn word(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Kept => "kept",
            Self::Move => "move",
        }
    }
}

/// Records the owner's report: `waits` names what waits, null ends the wait. It counts only for
/// the generation and phase the owner saw. `updated_at` stays, because a loss is dated by it.
pub(super) async fn record(state: &AppState, input: &Value) -> AppResult<Value> {
    let generation = input["generation"]
        .as_i64()
        .filter(|generation| *generation >= 0)
        .ok_or_else(|| AppError::Invalid("Provide the provider generation.".into()))?;
    let waits = input["waits"]
        .as_str()
        .map(|word| Waits::parse(word).word());
    let recorded = sqlx::query("UPDATE team_delivery_environments SET machine_wait_at=CASE WHEN $4::text IS NOT NULL THEN now() END,machine_wait_kind=$4 WHERE thread_id=$1 AND generation=$2 AND phase=$3 AND phase IN ('requested','suspended','lost')")
        .bind(id(input, "threadId")?)
        .bind(generation)
        .bind(text(input, "phase", 32)?)
        .bind(waits)
        .execute(&state.pool)
        .await?
        .rows_affected()
        > 0;
    Ok(json!({ "recorded": recorded }))
}
