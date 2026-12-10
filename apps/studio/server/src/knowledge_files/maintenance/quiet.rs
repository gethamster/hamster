//! All Studio processes share the same database. Sample its transaction rate off the
//! request path, so an idle replica cannot mistake another replica's peak for quiet.
use super::*;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(60);
const QUIET_MINUTES: usize = 5;
const DAY: usize = 24 * 60;

#[derive(Default)]
pub(super) struct Demand {
    previous: Option<(Instant, i64)>,
    rates: VecDeque<f64>,
}

impl Demand {
    fn observe(&mut self, now: Instant, transactions: i64) -> bool {
        let Some((then, before)) = self.previous.replace((now, transactions)) else {
            return false;
        };
        let elapsed = now.duration_since(then);
        if transactions < before || elapsed < INTERVAL / 2 || elapsed > INTERVAL * 2 {
            self.rates.clear();
            return false;
        }
        let rate = (transactions - before) as f64 / elapsed.as_secs_f64();
        self.rates.push_back(rate);
        if self.rates.len() > DAY {
            self.rates.pop_front();
        }
        if self.rates.len() < QUIET_MINUTES {
            return false;
        }
        // Bootstrap only on a genuinely idle DB. Once a day's traffic is available,
        // a busier installation can use a sustained trough relative to its own peak.
        let mut ceiling: f64 = 1.0;
        if self.rates.len() == DAY {
            let mut history = self.rates.iter().copied().collect::<Vec<_>>();
            history.sort_unstable_by(f64::total_cmp);
            ceiling = ceiling.max(history[DAY / 4].min(history[DAY * 3 / 4] * 0.9));
        }
        self.rates
            .iter()
            .rev()
            .take(QUIET_MINUTES)
            .all(|r| *r <= ceiling)
    }
}

pub(super) async fn busy(pool: &sqlx::PgPool) -> AppResult<bool> {
    // A burst can start between minute samples. Do not compete with active clients
    // or with a transaction already waiting on a database lock.
    Ok(sqlx::query_scalar(
        "SELECT count(*) >= 2 OR coalesce(bool_or(wait_event_type='Lock'),false)
         FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid()
           AND backend_type='client backend' AND state='active'",
    )
    .fetch_one(pool)
    .await?)
}

pub(crate) async fn run(state: AppState) {
    let mut demand = Demand::default();
    let mut warmed = HashSet::new();
    let mut clock = tokio::time::interval(INTERVAL);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        clock.tick().await;
        if let Err(error) = step(&state, &mut demand, &mut warmed).await {
            tracing::warn!(%error, "Project knowledge review deferred");
        }
    }
}

async fn step(
    state: &AppState,
    demand: &mut Demand,
    warmed: &mut HashSet<(Uuid, Uuid)>,
) -> AppResult<()> {
    let sample: Option<(i64, bool, bool)> = sqlx::query_as(
        "SELECT xact_commit+xact_rollback,
                EXISTS (SELECT FROM knowledge_maintenance_projects WHERE enabled AND next_review<=now()),
                EXISTS (SELECT FROM knowledge_maintenance_projects WHERE last_review IS NOT NULL)
         FROM pg_stat_database WHERE datname=current_database() AND current_setting('track_counts')::boolean"
    ).fetch_optional(&state.pool).await?;
    let Some((transactions, due, reviewed)) = sample else {
        *demand = Demand::default();
        return Ok(());
    };
    let quiet = demand.observe(Instant::now(), transactions);
    if due {
        tracing::debug!(
            transactions,
            transactions_per_second = demand.rates.back(),
            samples = demand.rates.len(),
            quiet,
            "Sampled database demand for a due knowledge review"
        );
    }
    if quiet {
        if due {
            super::tick(state).await?;
        }
        if reviewed {
            warm_peer(state, warmed).await?;
        }
    }
    Ok(())
}

/// Each serving process owns its cache. Reconcile from committed heads, including
/// after a restart or a missed poll. Warm at most one per minute on each process.
pub(super) async fn warm_peer(
    state: &AppState,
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
        if !busy(&state.pool).await? {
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

    #[test]
    fn sustained_troughs_allow_reviews_and_bursts_reset_the_wait() {
        let mut d = Demand::default();
        let mut now = Instant::now();
        let mut total = 0;
        let mut sample = |rate: i64| {
            total += rate * 60;
            now += INTERVAL;
            d.observe(now, total)
        };
        for _ in 0..5 {
            assert!(!sample(1));
        }
        assert!(sample(1));
        assert!(!sample(100));
        for _ in 0..4 {
            assert!(!sample(1));
        }
        assert!(sample(1));
        for _ in 0..DAY {
            assert!(!sample(100));
        }
        for _ in 0..4 {
            assert!(!sample(10));
        }
        assert!(sample(10));
        assert!(!d.observe(now + INTERVAL, 0));
    }
}
