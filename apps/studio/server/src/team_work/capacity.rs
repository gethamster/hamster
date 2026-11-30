//! The tenant's thread sandbox budget. Its sandbox namespace quota admits
//! `thread_sandbox_concurrency` running and `thread_sandbox_limit` retained (running or
//! stopped) thread sandboxes beside the team workspace; the hosting operator's tenant
//! provisioning sets both and hands them to Studio. Studio admits thread environments to that
//! budget, so the lifecycle owner is never asked to create or wake a sandbox the quota
//! would refuse: an environment beyond it stays queued until a slot frees.
//!
//! The quota leaves room for one team workspace. Each project has its own, the size of a
//! thread sandbox, so every workspace after the first takes one slot from the threads
//! (`Budget::beside`).
use super::*;
use sqlx::postgres::PgRow;
use std::collections::HashSet;

const RUNNING_VAR: &str = "STUDIO_THREAD_SANDBOX_CONCURRENCY";
const RETAINED_VAR: &str = "STUDIO_THREAD_SANDBOX_LIMIT";

/// Thread sandboxes the tenant may run at once, and keep in all.
#[derive(Clone, Copy, Debug)]
struct Budget {
    running: usize,
    retained: usize,
}

impl Budget {
    /// The budget left for threads beside `running` running and `kept` kept (running or
    /// stopped) project workspaces. The quota already has room for one of each.
    fn beside(self, (running, kept): (usize, usize)) -> Self {
        Self {
            running: self.running.saturating_sub(running.saturating_sub(1)),
            retained: self.retained.saturating_sub(kept.saturating_sub(1)),
        }
    }
}

/// Project workspaces whose sandbox runs or was asked to start or wake (as
/// `workspace::desired` asks the owner), and those that keep a sandbox, running or
/// stopped. A workspace that waits to wake holds its slot, so no new thread takes it.
async fn workspaces(executor: impl sqlx::PgExecutor<'_>) -> AppResult<(usize, usize)> {
    const RUNS: &str = "(w.phase IN ('starting','active','idle','stopping','lost') OR (p.archived_at IS NULL AND (w.phase='requested' OR (w.phase='suspended' AND w.wake_requested_at IS NOT NULL))))";
    let (running, kept): (i64, i64) = sqlx::query_as(&format!(
        "SELECT count(*) FILTER (WHERE {RUNS}), count(*) FILTER (WHERE {RUNS} OR w.sandbox_id IS NOT NULL)
         FROM team_workspaces w JOIN projects p ON p.id=w.project_id"
    ))
    .fetch_one(executor)
    .await?;
    Ok((running as usize, kept as usize))
}

/// Running sandboxes the quota still has room for: the budget's threads and one
/// workspace, less every thread and workspace sandbox that runs. None without a budget.
pub(super) async fn room(executor: impl sqlx::PgExecutor<'_>) -> AppResult<Option<usize>> {
    let Some(budget) = budget()? else {
        return Ok(None);
    };
    let running: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM team_delivery_environments WHERE phase=ANY($1))
              +(SELECT count(*) FROM team_workspaces WHERE phase IN ('starting','active','idle','stopping','lost'))",
    )
    .bind(&RUNNING[..])
    .fetch_one(executor)
    .await?;
    Ok(Some((budget.running + 1).saturating_sub(running as usize)))
}

/// Holds back each project workspace that waits to start or wake (`environments`, from
/// `workspace::desired`) while no running slot is free, earliest asked first: its `run`
/// becomes `stop`, so the owner is never asked for a sandbox the quota would refuse.
/// It starts when a thread sandbox stops or another workspace sleeps; threads leave it
/// that slot (`workspaces`).
// ponytail: the retained count (stopped sandboxes kept) is not held here; add it when an
// installation has more projects than the quota keeps sandboxes.
pub(super) async fn hold_workspaces(
    pool: &sqlx::PgPool,
    environments: &mut [Value],
) -> AppResult<()> {
    let Some(room) = room(pool).await? else {
        return Ok(());
    };
    // A wake request keeps its first time, so a retried message does not lose its turn.
    let admitted: HashSet<Uuid> = sqlx::query_scalar("SELECT project_id FROM team_workspaces WHERE phase='requested' OR (phase='suspended' AND wake_requested_at IS NOT NULL) ORDER BY CASE phase WHEN 'suspended' THEN wake_requested_at ELSE updated_at END,project_id LIMIT $1")
        .bind(room as i64)
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    for environment in environments.iter_mut().filter(|e| {
        e["want"] == "run" && matches!(e["phase"].as_str(), Some("requested" | "suspended"))
    }) {
        let project = environment["projectId"]
            .as_str()
            .and_then(|id| id.parse().ok());
        if !project.is_some_and(|project| admitted.contains(&project)) {
            environment["want"] = json!("stop");
        }
    }
    Ok(())
}

/// The installation's budget, or none where its sandbox namespace bounds no thread
/// sandboxes (a local stack). Both values or neither.
fn budget() -> anyhow::Result<Option<Budget>> {
    let read = |name| studio_core::env::var(name).ok().filter(|v| !v.is_empty());
    let count = |name: &str, value: String| {
        value
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| anyhow::anyhow!("{name} must be a positive whole number"))
    };
    match (read(RUNNING_VAR), read(RETAINED_VAR)) {
        (None, None) => Ok(None),
        (Some(running), Some(retained)) => {
            let budget = Budget {
                running: count(RUNNING_VAR, running)?,
                retained: count(RETAINED_VAR, retained)?,
            };
            anyhow::ensure!(
                budget.running <= budget.retained,
                "{RUNNING_VAR} must not exceed {RETAINED_VAR}"
            );
            Ok(Some(budget))
        }
        _ => anyhow::bail!("set both {RUNNING_VAR} and {RETAINED_VAR}, or neither"),
    }
}

/// Whether this installation bounds its sandboxes.
pub(super) fn budgeted() -> bool {
    matches!(budget(), Ok(Some(_)))
}

/// Checked at startup.
pub fn require() -> anyhow::Result<()> {
    budget().map(|_| ())
}

/// When thread environment `e` asked to run: its pending wake, else its creation (an
/// environment waiting for its first generation is not updated). Queue order.
pub(super) const SINCE: &str = "COALESCE(e.wake_requested_at,e.updated_at)";

/// Phases whose sandbox runs, holding a running slot until the owner reports it stopped
/// or retired; a lost one is recovered in place or replaced.
const RUNNING: [&str; 6] = [
    "starting",
    "active",
    "suspend_requested",
    "quiesced",
    "suspending",
    "lost",
];

/// A live thread environment as admission reads it.
struct Slot {
    thread: Uuid,
    phase: String,
    want: String,
    sandbox: bool,
    since: chrono::DateTime<chrono::Utc>,
}

impl Slot {
    fn of(row: &PgRow) -> Self {
        Self {
            thread: row.get("thread_id"),
            phase: row.get("phase"),
            want: row.get("want"),
            sandbox: row.get::<Option<String>, _>("sandbox_id").is_some(),
            since: row.get("since"),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Admission {
    /// Environments that want to run but stay stopped for now.
    queued: HashSet<Uuid>,
    /// A new environment that a running slot admits waits only for a retained one,
    /// and no retirement already under way frees it.
    evict: bool,
}

/// Admits, earliest asked first (`SINCE`), each environment that wants to run without a
/// running sandbox (a first generation, or a wake) while a running slot is free. One
/// with no sandbox yet also needs a retained slot, which a retirement under way will
/// free; while it waits for one, an environment that already has its sandbox may still
/// wake, so no stopped thread waits behind a slot only finished work can free.
fn admit_slots(budget: Budget, slots: &[Slot]) -> Admission {
    let mut running = slots
        .iter()
        .filter(|s| RUNNING.contains(&s.phase.as_str()))
        .count();
    let mut retained = slots.iter().filter(|s| s.sandbox).count();
    let mut freeing = slots
        .iter()
        .filter(|s| s.sandbox && s.want == "retire")
        .count();
    let mut waiting: Vec<&Slot> = slots
        .iter()
        .filter(|s| s.want == "run" && matches!(s.phase.as_str(), "requested" | "suspended"))
        .collect();
    waiting.sort_by_key(|s| (s.since, s.thread));
    let mut admission = Admission::default();
    for slot in waiting {
        if running >= budget.running {
            admission.queued.insert(slot.thread);
            continue;
        }
        if !slot.sandbox {
            if retained >= budget.retained {
                admission.queued.insert(slot.thread);
                if freeing > 0 {
                    freeing -= 1;
                } else {
                    admission.evict = true;
                }
                continue;
            }
            retained += 1;
        }
        running += 1;
    }
    admission
}

/// Holds back each of the owner's desired thread environments (`rows`, read with
/// `minion::want` and `SINCE`, and `environments`, in the same order) the budget has no
/// room for: its `run` becomes `stop`, so a new one is not created and a stopped one
/// stays stopped. When a new one needs a retained slot, the completed thread kept
/// longest is retired first (`evict`); the new one starts once its sandbox is gone.
pub(super) async fn admit(
    pool: &sqlx::PgPool,
    rows: &[PgRow],
    environments: &mut [Value],
) -> AppResult<()> {
    let Some(budget) = budget()? else {
        return Ok(());
    };
    let budget = budget.beside(workspaces(pool).await?);
    let slots: Vec<Slot> = rows.iter().map(Slot::of).collect();
    let admission = admit_slots(budget, &slots);
    let evicted = if admission.evict {
        evict(pool).await?
    } else {
        None
    };
    for (environment, slot) in environments.iter_mut().zip(&slots) {
        if admission.queued.contains(&slot.thread) {
            environment["want"] = json!("stop");
        } else if evicted == Some(slot.thread) {
            environment["want"] = json!("retire");
        }
    }
    Ok(())
}

/// Thread environments queued for the budget; none without one.
pub(super) async fn queued(conn: &mut sqlx::PgConnection) -> AppResult<HashSet<Uuid>> {
    let Some(budget) = budget()? else {
        return Ok(HashSet::new());
    };
    let budget = budget.beside(workspaces(&mut *conn).await?);
    let rows = sqlx::query(&format!("SELECT e.thread_id,e.phase,e.sandbox_id,{} AS want,{SINCE} AS since FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN projects p ON p.id=w.project_id WHERE e.phase<>'retired'", super::minion::want()))
        .fetch_all(&mut *conn)
        .await?;
    let slots: Vec<Slot> = rows.iter().map(Slot::of).collect();
    Ok(admit_slots(budget, &slots).queued)
}

/// Asks the owner to retire the stopped, retained completed thread whose retention runs
/// from longest ago (`preview::RETAINED_FROM`), as the end of its retention would: its
/// work is complete and its draft was checkpointed when it stopped. One with a wake
/// pending is not stopped for long, so it is passed over. Its previews then open none
/// (`retire_reason`).
async fn evict(pool: &sqlx::PgPool) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(&format!("UPDATE team_delivery_environments SET retire_reason='capacity',updated_at=now() WHERE thread_id=(SELECT e.thread_id FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE w.state='completed' AND e.phase='suspended' AND e.wake_requested_at IS NULL AND e.retire_reason IS NULL AND {} ORDER BY {},e.thread_id LIMIT 1 FOR UPDATE OF e SKIP LOCKED) RETURNING thread_id", super::preview::RETAINED, super::preview::RETAINED_FROM))
        .fetch_optional(pool)
        .await?)
}

#[cfg(test)]
#[path = "capacity_tests.rs"]
mod tests;
