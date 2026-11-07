//! Recovery records of thread environments (migration 0077, ADR 0010).
//!
//! When a generation is replaced or restarted in place, System records what the
//! lost sandbox could have taken with it: the capture window between the last
//! code checkpoint and the loss while a coding session was writing, against the
//! agreed bound. Completion after a recovery must cite a validation run in the
//! recovered environment, which reconciles the record.
use super::*;

/// The agreed maximum time a lost sandbox's uncaptured work may span (RECOVER-01).
pub(super) const CAPTURE_BOUND_SECONDS: i64 = 120;

/// Coding attempt states whose session may still have been writing files.
pub(super) const WRITING: &str =
    "('running','uncertain_launch','exited_unobserved','cancel_failed')";

/// The measured window, or `None` when it cannot be measured: coding was
/// writing in the lost sandbox and no checkpoint of it exists.
fn capture_window(
    restarted: bool,
    writing: bool,
    lost_at: chrono::DateTime<chrono::Utc>,
    saved_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<i64> {
    if restarted || !writing {
        return Some(0);
    }
    saved_at.map(|saved| {
        let millis = (lost_at - saved).num_milliseconds().max(0);
        // Rounded up, so a window reported within the bound is within it.
        (millis + 999) / 1000
    })
}

/// What the continuation and status report about one recovery.
pub(super) struct Recovery {
    pub window: Option<i64>,
    pub within_bound: bool,
}

impl Recovery {
    /// The worst of several recoveries one continuation reports: unknown if any
    /// window is unknown, otherwise the longest.
    pub(super) fn worst(windows: &[Option<i64>]) -> Self {
        let window = windows
            .iter()
            .try_fold(0, |worst, window| window.map(|w| worst.max(w)));
        Self {
            window,
            within_bound: window.is_some_and(|w| w <= CAPTURE_BOUND_SECONDS),
        }
    }
    pub(super) fn describe(&self) -> String {
        match self.window {
            Some(window) => format!(
                "Capture window: {window}s of work could have been lost, {} the agreed {CAPTURE_BOUND_SECONDS}s bound.",
                if self.within_bound { "within" } else { "over" }
            ),
            None => format!(
                "Capture window: unknown, because coding ran in the lost sandbox and no code checkpoint was saved from it; that does not meet the agreed {CAPTURE_BOUND_SECONDS}s bound."
            ),
        }
    }
}

/// Inputs from the lifecycle owner's replacement of one generation.
pub(super) struct Replacement<'a> {
    pub thread: Uuid,
    pub lost_generation: i64,
    pub generation: i64,
    pub lost_sandbox: &'a str,
    pub sandbox: &'a str,
    pub restarted: bool,
    pub lost_reason: Option<&'a str>,
    pub lost_at: chrono::DateTime<chrono::Utc>,
    /// The checkpoint the new generation restores (`code_checkpoint::for_sandbox`).
    pub checkpoint: &'a Value,
}

/// Record a recovery inside the activation transaction.
pub(super) async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    replacement: &Replacement<'_>,
) -> AppResult<Recovery> {
    // A sandbox restarted in place keeps its files and restores nothing.
    let restored = (!replacement.restarted).then_some(replacement.checkpoint);
    let checkpoint_id: Option<Uuid> =
        restored.and_then(|c| serde_json::from_value(c["id"].clone()).ok());
    let saved_at: Option<chrono::DateTime<chrono::Utc>> =
        restored.and_then(|c| serde_json::from_value(c["savedAt"].clone()).ok());
    // Work was at risk if the lost generation last reported a session writing
    // (the runtime reports each one that ends, then saves), or coded at all
    // without any checkpoint.
    let writing: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM team_coding_attempts WHERE thread_id=$1 AND generation=$2 AND (state IN {WRITING} OR $3::timestamptz IS NULL))"
    ))
    .bind(replacement.thread)
    .bind(replacement.lost_generation)
    .bind(saved_at)
    .fetch_one(&mut **tx)
    .await?;
    let window = capture_window(
        replacement.restarted,
        writing,
        replacement.lost_at,
        saved_at,
    );
    let within_bound = window.is_some_and(|w| w <= CAPTURE_BOUND_SECONDS);
    sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,lost_sandbox_id,sandbox_id,restarted,lost_reason,lost_at,checkpoint_id,checkpoint_saved_at,capture_window_seconds,capture_bound_seconds,within_bound) VALUES($1,$2,$3,NULLIF($4,''),$5,$6,$7,$8,$9,$10,$11,$12,$13) ON CONFLICT (thread_id,generation) DO NOTHING")
        .bind(replacement.thread)
        .bind(replacement.generation)
        .bind(replacement.lost_generation)
        .bind(replacement.lost_sandbox)
        .bind(replacement.sandbox)
        .bind(replacement.restarted)
        .bind(replacement.lost_reason)
        .bind(replacement.lost_at)
        .bind(checkpoint_id)
        .bind(saved_at)
        .bind(window)
        .bind(CAPTURE_BOUND_SECONDS)
        .bind(within_bound)
        .execute(&mut **tx)
        .await?;
    Ok(Recovery {
        window,
        within_bound,
    })
}

/// The thread's latest recovery, for status; `null` when it never recovered.
pub(super) async fn latest(state: &AppState, thread: Uuid) -> AppResult<Value> {
    let row = sqlx::query("SELECT generation,lost_generation,lost_sandbox_id,sandbox_id,restarted,lost_reason,lost_at,recovered_at,checkpoint_id,checkpoint_saved_at,capture_window_seconds,capture_bound_seconds,within_bound,reconciled_at FROM team_delivery_recoveries WHERE thread_id=$1 ORDER BY generation DESC LIMIT 1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?;
    type At = chrono::DateTime<chrono::Utc>;
    Ok(row.map_or(Value::Null, |r| {
        json!({
            "generation": r.get::<i64, _>("generation"),
            "lostGeneration": r.get::<i64, _>("lost_generation"),
            "lostSandboxId": r.get::<Option<String>, _>("lost_sandbox_id"),
            "sandboxId": r.get::<String, _>("sandbox_id"),
            "restarted": r.get::<bool, _>("restarted"),
            "lostReason": r.get::<Option<String>, _>("lost_reason"),
            "lostAt": r.get::<At, _>("lost_at"),
            "recoveredAt": r.get::<At, _>("recovered_at"),
            "checkpointId": r.get::<Option<Uuid>, _>("checkpoint_id"),
            "checkpointSavedAt": r.get::<Option<At>, _>("checkpoint_saved_at"),
            "captureWindowSeconds": r.get::<Option<i64>, _>("capture_window_seconds"),
            "captureBoundSeconds": r.get::<i64, _>("capture_bound_seconds"),
            "withinBound": r.get::<bool, _>("within_bound"),
            "reconciledAt": r.get::<Option<At>, _>("reconciled_at"),
        })
    }))
}

/// After a recovery, a completion must cite at least one passing run recorded
/// in the recovered environment; earlier runs stay citable evidence alongside.
/// Marks the recovery reconciled inside the completion's transaction.
pub(super) async fn reconcile(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    runs: &[Value],
) -> AppResult<()> {
    let recovered: Option<i64> = sqlx::query_scalar(
        "SELECT generation FROM team_delivery_recoveries WHERE thread_id=$1 ORDER BY generation DESC LIMIT 1 FOR UPDATE",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(recovered) = recovered else {
        return Ok(());
    };
    // `validation::cited` already refused every failed or unrun citation.
    if !runs
        .iter()
        .any(|run| run["generation"].as_i64().is_some_and(|g| g >= recovered))
    {
        return Err(AppError::Conflict(format!(
            "This thread's environment was recovered as generation {recovered}; validation recorded before the recovery does not show the recovered code works. Rerun validation in the recovered environment and cite that run."
        )));
    }
    sqlx::query("UPDATE team_delivery_recoveries SET reconciled_at=COALESCE(reconciled_at,now()) WHERE thread_id=$1 AND generation<=$2")
        .bind(thread)
        .bind(recovered)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_window_is_zero_unknown_or_rounded_up() {
        let lost = chrono::Utc::now();
        let saved = lost - chrono::Duration::milliseconds(60_200);
        assert_eq!(capture_window(true, true, lost, None), Some(0));
        assert_eq!(capture_window(false, false, lost, None), Some(0));
        assert_eq!(capture_window(false, true, lost, None), None);
        assert_eq!(capture_window(false, true, lost, Some(saved)), Some(61));
        assert_eq!(
            capture_window(false, true, saved, Some(lost)),
            Some(0),
            "a checkpoint after the loss leaves nothing uncaptured"
        );
    }

    #[test]
    fn the_worst_recovery_is_unknown_or_the_longest() {
        let worst = Recovery::worst(&[Some(0), Some(35), Some(12)]);
        assert_eq!((worst.window, worst.within_bound), (Some(35), true));
        let over = Recovery::worst(&[Some(0), Some(600)]);
        assert_eq!((over.window, over.within_bound), (Some(600), false));
        let unknown = Recovery::worst(&[Some(600), None, Some(0)]);
        assert_eq!((unknown.window, unknown.within_bound), (None, false));
    }
}
