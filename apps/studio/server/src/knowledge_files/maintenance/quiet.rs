//! Schedule knowledge dreaming on the dedicated background pool and back off only
//! when live work is actually contended (pool saturation or database lock waits).
use super::*;
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const DEFAULT_INTERVAL_SECS: u64 = 60;
const CONTENTION_RETRY_SECS: u64 = 5;

fn wake_signal() -> &'static Notify {
    static WAKE: OnceLock<Notify> = OnceLock::new();
    WAKE.get_or_init(Notify::new)
}

/// Wake the background scheduler immediately after an admin queues a manual review.
pub(super) fn wake() {
    wake_signal().notify_one();
}

fn sample_interval() -> Duration {
    std::env::var("STUDIO_KNOWLEDGE_DREAMING_INTERVAL_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|secs| (1..=300).contains(secs))
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_INTERVAL_SECS))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::knowledge_files) struct DecisionKey {
    decision: &'static str,
    reason: &'static str,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PoolStats {
    pub live_size: u32,
    pub live_idle: usize,
    pub live_max: u32,
    pub bg_size: u32,
    pub bg_idle: usize,
    pub bg_max: u32,
}

impl PoolStats {
    pub(super) fn capture(bg_pool: &sqlx::PgPool, live_pool: Option<&sqlx::PgPool>) -> Self {
        let (live_size, live_idle, live_max) = live_pool
            .map(|p| (p.size(), p.num_idle(), p.options().get_max_connections()))
            .unwrap_or((0, 0, 0));
        Self {
            live_size,
            live_idle,
            live_max,
            bg_size: bg_pool.size(),
            bg_idle: bg_pool.num_idle(),
            bg_max: bg_pool.options().get_max_connections(),
        }
    }
}

pub(super) fn pool_saturated(pool: &sqlx::PgPool) -> bool {
    let max = pool.options().get_max_connections();
    max > 0 && pool.size() >= max && pool.num_idle() == 0
}

/// Back off for a saturated pool or a waiter on knowledge maintenance writes.
/// Steady uncontended transaction throughput is not contention.
pub(super) async fn contention(
    bg_pool: &sqlx::PgPool,
    live_pool: Option<&sqlx::PgPool>,
) -> AppResult<Option<&'static str>> {
    if live_pool.is_some_and(pool_saturated) {
        return Ok(Some("live_pool_saturated"));
    }
    if pool_saturated(bg_pool) {
        return Ok(Some("background_pool_saturated"));
    }
    write_contention(bg_pool).await
}

// Relation OIDs resolve in this project's schema. A row waiter usually
// waits on a transaction ID, so require a write lock on the same relation
// from both participants. Ignore other tenants, advisory locks and LWLocks.
// Publication uses its existing transaction, not another pool connection.
pub(super) async fn write_contention<'a>(
    db: impl sqlx::PgExecutor<'a>,
) -> AppResult<Option<&'static str>> {
    let waiting: bool = sqlx::query_scalar(
        "WITH locks AS MATERIALIZED (
            SELECT pid,relation,granted,mode,transactionid FROM pg_locks
            WHERE pid <> pg_backend_pid() AND
              (locktype='transactionid' OR
               (database=(SELECT oid FROM pg_database WHERE datname=current_database())
                AND relation IN ('knowledge_file_heads'::regclass,
                    'knowledge_file_publications'::regclass,
                    'knowledge_maintenance_projects'::regclass,
                    'knowledge_maintenance_runs'::regclass,
                    'knowledge_maintenance_reviews'::regclass)))
         )
         SELECT EXISTS (
            SELECT FROM locks w WHERE NOT w.granted AND
                (w.relation IS NOT NULL OR EXISTS (
                    SELECT FROM locks own
                    JOIN locks holder ON holder.transactionid=w.transactionid AND holder.granted
                    JOIN locks other ON other.pid=holder.pid AND other.relation=own.relation
                    WHERE own.pid=w.pid AND own.mode IN ('RowShareLock','RowExclusiveLock')
                      AND other.mode IN ('RowShareLock','RowExclusiveLock')
                ))
         )",
    )
    .fetch_one(db)
    .await?;
    Ok(waiting.then_some("database_lock_contention"))
}

/// Run the project knowledge schedule on Studio’s background pool. `sender` is Studio's own
/// state: its pool serves people, and reviews are sent on it.
pub async fn run(state: AppState, sender: AppState) {
    let live_pool = sender.pool.clone();
    let interval = sample_interval();
    let mut warmed = HashSet::new();
    let mut last_logged: Option<DecisionKey> = None;
    let mut clock = tokio::time::interval(interval);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // One claim per tick or wake. The unique active-run index still serializes
    // each project. Keep bounded parallelism and drop workers on shutdown.
    const MAX_IN_FLIGHT: usize = 4;
    let mut reviews = tokio::task::JoinSet::new();
    loop {
        let available = reviews.len() < MAX_IN_FLIGHT;
        tokio::select! {
            _ = clock.tick(), if available => {}
            _ = wake_signal().notified(), if available => {}
            Some(result) = reviews.join_next(), if !reviews.is_empty() => {
                match result {
                    Ok(Ok((outcome, stats, duration_ms))) => {
                        match finish_step(&state,Some(&live_pool), &mut warmed, &mut last_logged,
                            outcome, stats, duration_ms).await {
                            Ok(true) => clock.reset_after(Duration::from_secs(CONTENTION_RETRY_SECS)),
                            Ok(false) => {}
                            Err(error) => tracing::warn!(%error, "Knowledge cache warming deferred"),
                        }
                    }
                    Ok(Err(error)) => tracing::warn!(%error, "Knowledge dreaming deferred"),
                    Err(error) => tracing::error!(%error, "Knowledge review worker stopped"),
                }
                continue;
            }
        }
        let state = state.clone();
        let sender = sender.clone();
        reviews.spawn(studio_core::db_pool::part("knowledge review", async move {
            let stats = PoolStats::capture(&state.pool, Some(&sender.pool));
            let started = Instant::now();
            let outcome = super::tick_with_contention(&state, Some(&sender)).await?;
            Ok::<_, AppError>((outcome, stats, started.elapsed().as_millis() as u64))
        }));
    }
}

/// Record decisions and warm shared caches once per completed pass.
async fn finish_step(
    state: &AppState,
    live_pool: Option<&sqlx::PgPool>,
    warmed: &mut HashSet<(Uuid, Uuid)>,
    last_logged: &mut Option<DecisionKey>,
    outcome: TickOutcome,
    stats: PoolStats,
    duration_ms: u64,
) -> AppResult<bool> {
    let mut backed_off = false;
    match outcome {
        super::TickOutcome::Ran {
            project,
            run_id,
            trigger,
            compared,
            repaired,
            model_calls,
        } => {
            tracing::info!(
                decision = "run",
                reason = trigger,
                %project,
                %run_id,
                compared,
                repaired,
                model_calls,
                duration_ms,
                live_pool_size = stats.live_size,
                live_pool_idle = stats.live_idle,
                live_pool_max = stats.live_max,
                bg_pool_size = stats.bg_size,
                bg_pool_idle = stats.bg_idle,
                bg_pool_max = stats.bg_max,
                "Knowledge dreaming decision"
            );
            *last_logged = Some(DecisionKey {
                decision: "run",
                reason: trigger,
            });
        }
        super::TickOutcome::BackedOff { project, reason } => {
            backed_off = true;
            let key = DecisionKey {
                decision: "backoff",
                reason,
            };
            if *last_logged != Some(key) || reason == "publish_contention" {
                tracing::info!(
                    decision = "backoff",
                    reason,
                    project = project.map(tracing::field::display),
                    live_pool_size = stats.live_size,
                    live_pool_idle = stats.live_idle,
                    live_pool_max = stats.live_max,
                    bg_pool_size = stats.bg_size,
                    bg_pool_idle = stats.bg_idle,
                    bg_pool_max = stats.bg_max,
                    "Knowledge dreaming decision"
                );
                *last_logged = Some(key);
            } else {
                tracing::debug!(
                    decision = "backoff",
                    reason,
                    live_pool_size = stats.live_size,
                    live_pool_idle = stats.live_idle,
                    bg_pool_size = stats.bg_size,
                    bg_pool_idle = stats.bg_idle,
                    "Knowledge dreaming still backed off"
                );
            }
        }
        super::TickOutcome::NoDueProject => {
            *last_logged = None;
        }
    }
    if !backed_off {
        let reviewed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM knowledge_maintenance_projects WHERE last_review IS NOT NULL)",
        )
        .fetch_one(&state.pool)
        .await?;
        if reviewed {
            warm_peer(state, live_pool, warmed).await?;
        }
    }
    Ok(backed_off)
}

/// Each serving process owns its cache. Reconcile from committed heads, including
/// after a restart or a missed poll. Warm at most one per minute on each process.
pub(super) async fn warm_peer(
    state: &AppState,
    live_pool: Option<&sqlx::PgPool>,
    warmed: &mut HashSet<(Uuid, Uuid)>,
) -> AppResult<()> {
    let heads: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT h.project_id,h.revision FROM knowledge_maintenance_projects g
         JOIN knowledge_file_heads h ON h.project_id=g.project_id
         JOIN knowledge_file_publications p ON p.project_id=h.project_id AND p.revision=h.revision
         WHERE p.actor_id=$1 ORDER BY g.last_review DESC NULLS LAST,h.project_id",
    )
    .bind(ACTOR)
    .fetch_all(&state.pool)
    .await?;
    let current: HashSet<_> = heads.iter().copied().collect();
    warmed.retain(|head| current.contains(head));
    for head in heads {
        if warmed.contains(&head) {
            continue;
        }
        let storage = Storage::configured()?;
        if graph::cached_graph(head.0, head.1, storage.identity()).is_some() {
            warmed.insert(head);
            continue;
        }
        if contention(&state.pool, live_pool).await?.is_none() {
            retrieval::published_graph(state, head.0, Some(head.1), &storage).await?;
            warmed.insert(head);
        }
        break;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL"]
    async fn only_knowledge_write_waits_defer_a_review() -> anyhow::Result<()> {
        studio_db::test_util::isolated("review_waits", |pool| async move {
            for (table, expected) in [
                ("conversation_events", false),
                ("knowledge_file_heads", true),
            ] {
                let mut holder = pool.begin().await?;
                sqlx::query(&format!("LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"))
                    .execute(&mut *holder)
                    .await?;
                let mut waiter = pool.begin().await?;
                let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                    .fetch_one(&mut *waiter)
                    .await?;
                let blocked = tokio::spawn(async move {
                    sqlx::query(&format!("LOCK TABLE {table} IN ROW EXCLUSIVE MODE"))
                        .execute(&mut *waiter)
                        .await?;
                    waiter.rollback().await
                });
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM pg_locks WHERE pid=$1 AND NOT granted)",
                    )
                    .bind(pid)
                    .fetch_one(&pool)
                    .await?
                    {
                        tokio::task::yield_now().await;
                    }
                    Ok::<_, sqlx::Error>(())
                })
                .await??;
                let deferred = write_contention(&pool).await?.is_some();
                holder.rollback().await?;
                blocked.await??;
                assert_eq!(deferred, expected, "{table}");
            }
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn pool_saturation_requires_full_pool_and_zero_idle() {
        let opts = sqlx::postgres::PgPoolOptions::new().max_connections(2);
        let pool = opts
            .connect_lazy("postgres://postgres:postgres@127.0.0.1:5432/postgres")
            .unwrap();
        // Lazy pool with 0 open connections is not saturated.
        assert!(!pool_saturated(&pool));
    }
}
