//! Studio's database pool limits, and a watcher that names long transactions.
//!
//! A request waits at most [`ACQUIRE_TIMEOUT`] for a connection. A pool timeout logs the
//! pool's size and idle count in the request's span (`studio_core::db_pool`). The watcher
//! reads `pg_stat_activity` over its own connection, so it still answers when the pool is
//! full, and logs every Studio transaction open longer than [`LONG_TRANSACTION`] with its
//! last statement and wait: the holder a full pool waits behind, and those waiting on its
//! locks. A waiter also names the sessions that block it, Studio's or not (a migration, a
//! person's `psql`), with their last statement.
use sqlx::{ConnectOptions, Connection, postgres::PgConnectOptions};
use std::{str::FromStr, time::Duration};

/// How long a request waits for a free connection. sqlx's default is 30 s, which let a full
/// pool show only as 30 s requests ending in 500s (Foundry, 2026-11-24). 10 s is well above
/// any healthy wait, so a short burst still gets served, and well below the browser's
/// patience and Cloudflare's 100 s, so a starved pool fails fast and shows in the logs.
pub const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections in Studio's pool. A larger pool does not cure a transaction held across a
/// network call; raise it only with the database's `max_connections` and the host's CPUs.
pub const MAX_CONNECTIONS: u32 = 12;
/// A transaction open longer than this is logged by the watcher.
const LONG_TRANSACTION: Duration = Duration::from_secs(10);
const WATCH_EVERY: Duration = Duration::from_secs(5);
/// The `application_name` Studio's pool connections carry, so the watcher finds them.
const APPLICATION: &str = "studio";
/// How long an idle connection may sit before [`check_before_acquire`] sends a wire-level ping.
/// Connections returned more recently were just verified in `after_release` and sqlx's own
/// release ping, so re-checking them on acquire only adds a round trip on the caller's path.
pub const IDLE_PING_AFTER: Duration = Duration::from_secs(30);

/// Connect options for Studio's pool, named so the watcher finds its connections.
pub fn connect_options(database_url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    let options = PgConnectOptions::from_str(database_url)?;
    let options = if options.get_application_name().is_none() {
        options.application_name(APPLICATION)
    } else {
        options
    };
    Ok(options)
}

/// Pool options shared by Studio's main and model-admission pools.
///
/// Transaction safety runs in `after_release` so a connection left inside an untracked or
/// aborted transaction is discarded immediately on drop (before it re-enters the idle queue),
/// instead of blocking every subsequent `acquire()` with a `SELECT now() = statement_timestamp()`
/// round trip. `before_acquire` only sends a wire-level `ping()` when a connection has sat idle
/// for at least [`IDLE_PING_AFTER`].
pub fn pool_options(max_connections: u32) -> sqlx::postgres::PgPoolOptions {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .test_before_acquire(false)
        .before_acquire(|conn, meta| Box::pin(check_before_acquire(conn, meta)))
        .after_release(|conn, _| Box::pin(outside_transaction(conn)))
}

/// Keeps recently-released idle connections at zero round trips on acquire, and sends a
/// wire-level `ping()` only after [`IDLE_PING_AFTER`] to catch sockets closed while idle.
pub async fn check_before_acquire(
    conn: &mut sqlx::PgConnection,
    meta: sqlx::pool::PoolConnectionMetadata,
) -> Result<bool, sqlx::Error> {
    if meta.idle_for >= IDLE_PING_AFTER {
        conn.ping().await?;
    }
    Ok(true)
}

/// Keeps a pooled connection only when it is outside a server transaction.
///
/// sqlx 0.8 leaves `BEGIN` open on the server when a `begin()` future is
/// dropped before it completes, and its rollback guard does nothing at that
/// depth. `sqlx-postgres` tracks PostgreSQL's `ReadyForQuery` transaction
/// status internally (`pub(crate)`), so `Connection::is_in_transaction()` only
/// reflects `transaction_depth` and misses a cancelled `begin()`. Running this
/// check in `after_release` discards any leaked or aborted transaction
/// immediately on drop (releasing locks and MVCC snapshots) while keeping clean
/// acquires free of per-acquire SQL probes.
///
/// A bare string runs over the simple protocol, where `now()` equals
/// `statement_timestamp()` unless an earlier statement opened the transaction.
/// An aborted transaction returns SQLSTATE `25P02`, which causes `after_release`
/// to hard-close and discard the connection.
pub async fn outside_transaction(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    use sqlx::{Executor, Row};
    if conn.is_in_transaction() {
        tracing::warn!(target: "studio", "Discarded a pooled connection left inside a transaction");
        return Ok(false);
    }
    let idle: bool = conn
        .fetch_one("SELECT now() = statement_timestamp()")
        .await?
        .try_get(0)?;
    if !idle {
        tracing::warn!(target: "studio", "Discarded a pooled connection left inside a transaction");
    }
    Ok(idle)
}

/// Watch for long transactions until Studio stops. A failed read is logged once per outage
/// and retried on the next tick.
pub fn start(options: PgConnectOptions, pool: sqlx::PgPool) {
    let application = options
        .get_application_name()
        .unwrap_or(APPLICATION)
        .to_owned();
    let options = options
        .application_name("studio-watch")
        .disable_statement_logging();
    tokio::spawn(async move {
        let mut connection: Option<sqlx::PgConnection> = None;
        let mut failing = false;
        let mut ticks = tokio::time::interval(WATCH_EVERY);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            match watch_once(&mut connection, &options, &application, &pool).await {
                Ok(()) => failing = false,
                Err(error) => {
                    connection = None;
                    if !failing {
                        tracing::warn!(%error, "Studio cannot read its long transactions");
                    }
                    failing = true;
                }
            }
        }
    });
}

async fn watch_once(
    connection: &mut Option<sqlx::PgConnection>,
    options: &PgConnectOptions,
    application: &str,
    pool: &sqlx::PgPool,
) -> Result<(), sqlx::Error> {
    if connection.is_none() {
        *connection = Some(sqlx::PgConnection::connect_with(options).await?);
    }
    let conn = connection.as_mut().expect("connected above");
    let long = long_transactions(conn, application, LONG_TRANSACTION).await?;
    if !long.is_empty() {
        tracing::warn!(
            size = pool.size(),
            idle = pool.num_idle(),
            open = long.len(),
            "Studio transactions are open longer than {} s",
            LONG_TRANSACTION.as_secs()
        );
    }
    for held in long {
        tracing::warn!(
            pid = held.pid,
            state = held.state.as_deref().unwrap_or(""),
            wait = held.wait.as_deref().unwrap_or(""),
            open_secs = held.open_secs,
            statement = held.statement.as_deref().unwrap_or(""),
            blocked_by = held.blocked_by.as_deref().unwrap_or(""),
            "A Studio transaction is held"
        );
    }
    Ok(())
}

/// A Studio backend whose transaction has been open longer than the threshold.
#[derive(Debug, sqlx::FromRow)]
pub struct Held {
    pub pid: i32,
    pub state: Option<String>,
    pub wait: Option<String>,
    pub open_secs: f64,
    pub statement: Option<String>,
    /// The sessions this one waits behind: pid, application, state and last statement.
    pub blocked_by: Option<String>,
}

/// Studio's transactions open longer than `older_than`, longest first: the last statement
/// each ran (a holder idle in its transaction shows the statement that took its lock) and
/// what it waits on now, and who it waits behind. The blockers are read from every session,
/// not only Studio's: the holder is often outside the pool.
pub async fn long_transactions(
    conn: &mut sqlx::PgConnection,
    application: &str,
    older_than: Duration,
) -> Result<Vec<Held>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.pid,a.state,concat_ws(':',a.wait_event_type,a.wait_event) AS wait,\
         extract(epoch FROM now()-a.xact_start)::float8 AS open_secs,left(a.query,300) AS statement,\
         (SELECT string_agg(format('pid %s (%s, %s): %s',b.pid,b.application_name,b.state,left(b.query,300)),'; ') \
          FROM pg_stat_activity b WHERE b.pid=ANY(pg_blocking_pids(a.pid))) AS blocked_by \
         FROM pg_stat_activity a WHERE a.datname=current_database() AND a.application_name=$1 \
         AND a.pid<>pg_backend_pid() AND a.xact_start<now()-make_interval(secs=>$2) \
         ORDER BY a.xact_start LIMIT 20",
    )
    .bind(application)
    .bind(older_than.as_secs_f64())
    .fetch_all(conn)
    .await
}

#[cfg(test)]
mod tests {
    use sqlx::{Acquire, Executor};
    use std::time::Duration;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_pool_discards_untracked_transactions() -> anyhow::Result<()> {
        studio_db::test_util::isolated("db_pool_transaction", |schema_pool| async move {
            let pool = super::pool_options(1)
                .connect_with(schema_pool.connect_options().as_ref().clone())
                .await?;
            let mut leaked = pool.acquire().await?;
            let original: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *leaked)
                .await?;
            // A canceled begin leaves PostgreSQL in a transaction with sqlx's depth still zero.
            // Raw BEGIN reproduces that state without relying on a cancellation timing race.
            leaked.execute("BEGIN").await?;
            leaked.execute("SELECT 1").await?;
            drop(leaked);

            let mut fresh = pool.acquire().await?;
            let replacement: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *fresh)
                .await?;
            assert_ne!(
                original, replacement,
                "the untracked transaction was discarded"
            );
            let mut tx = fresh.begin().await?;
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT 1").execute(&mut *tx).await?;
            tx.commit().await?;
            drop(fresh);

            let reused: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&pool)
                .await?;
            assert_eq!(replacement, reused, "healthy connections remain reusable");
            pool.close().await;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_pool_discards_aborted_and_cancelled_transactions() -> anyhow::Result<()> {
        use std::task::{Context, Waker};

        studio_db::test_util::isolated("db_pool_aborted_cancelled", |schema_pool| async move {
            let pool = super::pool_options(1)
                .connect_with(schema_pool.connect_options().as_ref().clone())
                .await?;

            // 1. Aborted transaction (SQLSTATE 25P02) left on a released connection.
            let mut aborted = pool.acquire().await?;
            let aborted_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *aborted)
                .await?;
            aborted.execute("BEGIN").await?;
            let err = aborted
                .execute("SELECT 1 / 0")
                .await
                .expect_err("division by zero aborts the transaction");
            assert!(err.as_database_error().is_some(), "{err:?}");
            drop(aborted);

            let mut after_abort = pool.acquire().await?;
            let fresh_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *after_abort)
                .await?;
            assert_ne!(
                aborted_pid, fresh_pid,
                "aborted transaction connection must be discarded on release"
            );
            let mut tx = after_abort.begin().await?;
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT 1").execute(&mut *tx).await?;
            tx.commit().await?;
            drop(after_abort);

            // 2. Normal dropped sqlx::Transaction rolls back cleanly and reuses the connection.
            let mut dropped_tx_conn = pool.acquire().await?;
            let before_drop_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *dropped_tx_conn)
                .await?;
            assert_eq!(fresh_pid, before_drop_pid);
            let mut tx = dropped_tx_conn.begin().await?;
            sqlx::query("SELECT 1").execute(&mut *tx).await?;
            drop(tx);
            drop(dropped_tx_conn);

            let reused_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&pool)
                .await?;
            assert_eq!(
                before_drop_pid, reused_pid,
                "normal dropped Transaction rolls back cleanly and reuses the connection"
            );

            // 3. Deliberately cancelling a `begin()` future after its first poll (which flushes
            //    `BEGIN` onto the socket) never leaks an open transaction to the next caller.
            for _ in 0..5 {
                let mut conn = pool.acquire().await?;
                {
                    let mut begin_fut = conn.begin();
                    let waker = Waker::noop();
                    let mut cx = Context::from_waker(waker);
                    let _ = begin_fut.as_mut().poll(&mut cx);
                }
                drop(conn);

                let mut next = pool.acquire().await?;
                let mut tx = next.begin().await?;
                sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("SELECT 1").execute(&mut *tx).await?;
                tx.commit().await?;
                drop(next);
            }

            pool.close().await;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_pool_concurrent_burst_and_zero_before_acquire_probes() -> anyhow::Result<()> {
        use std::{
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            time::Instant,
        };

        studio_db::test_util::isolated("db_pool_concurrent_burst", |schema_pool| async move {
            let connect = schema_pool.connect_options().as_ref().clone();

            // Baseline ("before"): before_acquire runs outside_transaction on every acquire.
            let baseline_probes = Arc::new(AtomicUsize::new(0));
            let bp = Arc::clone(&baseline_probes);
            let baseline_pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(super::MAX_CONNECTIONS)
                .acquire_timeout(super::ACQUIRE_TIMEOUT)
                .test_before_acquire(false)
                .before_acquire(move |conn, _| {
                    let bp = Arc::clone(&bp);
                    Box::pin(async move {
                        bp.fetch_add(1, Ordering::Relaxed);
                        super::outside_transaction(conn).await
                    })
                })
                .connect_with(connect.clone())
                .await?;

            // New ("after"): stale-only before_acquire + after_release(outside_transaction).
            let after_probes = Arc::new(AtomicUsize::new(0));
            let ap = Arc::clone(&after_probes);
            let after_pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(super::MAX_CONNECTIONS)
                .acquire_timeout(super::ACQUIRE_TIMEOUT)
                .test_before_acquire(false)
                .before_acquire(move |conn, meta| {
                    let ap = Arc::clone(&ap);
                    Box::pin(async move {
                        if meta.idle_for >= super::IDLE_PING_AFTER {
                            ap.fetch_add(1, Ordering::Relaxed);
                        }
                        super::check_before_acquire(conn, meta).await
                    })
                })
                .after_release(|conn, _| Box::pin(super::outside_transaction(conn)))
                .connect_with(connect)
                .await?;

            // Warm both pools to MAX_CONNECTIONS idle connections.
            for pool in [&baseline_pool, &after_pool] {
                let mut warm = Vec::with_capacity(super::MAX_CONNECTIONS as usize);
                for _ in 0..super::MAX_CONNECTIONS {
                    warm.push(pool.acquire().await?);
                }
                drop(warm);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            baseline_probes.store(0, Ordering::Relaxed);
            after_probes.store(0, Ordering::Relaxed);

            // 1. 100 sequential clean acquires (acquire + SELECT 1).
            let t0 = Instant::now();
            for _ in 0..100 {
                let mut conn = baseline_pool.acquire().await?;
                let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&mut *conn).await?;
                assert_eq!(one, 1);
            }
            let baseline_seq_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let baseline_seq_probes = baseline_probes.swap(0, Ordering::Relaxed);

            let t1 = Instant::now();
            for _ in 0..100 {
                let mut conn = after_pool.acquire().await?;
                let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&mut *conn).await?;
                assert_eq!(one, 1);
            }
            let after_seq_ms = t1.elapsed().as_secs_f64() * 1000.0;
            let after_seq_probes = after_probes.swap(0, Ordering::Relaxed);

            assert_eq!(baseline_seq_probes, 100);
            assert_eq!(
                after_seq_probes, 0,
                "clean acquires within IDLE_PING_AFTER must not probe on acquire"
            );

            // 2. 100 sequential pure acquire+drop (isolating acquire overhead).
            let t2 = Instant::now();
            for _ in 0..100 {
                let conn = baseline_pool.acquire().await?;
                drop(conn);
            }
            let baseline_acq_ms = t2.elapsed().as_secs_f64() * 1000.0;
            let baseline_acq_probes = baseline_probes.swap(0, Ordering::Relaxed);

            let t3 = Instant::now();
            for _ in 0..100 {
                let conn = after_pool.acquire().await?;
                drop(conn);
            }
            let after_acq_ms = t3.elapsed().as_secs_f64() * 1000.0;
            let after_acq_probes = after_probes.swap(0, Ordering::Relaxed);

            assert_eq!(baseline_acq_probes, 100);
            assert_eq!(after_acq_probes, 0);

            // 3. 24 concurrent callers (> MAX_CONNECTIONS=12), 10 transactions each (240 total).
            let t4 = Instant::now();
            let mut tasks = tokio::task::JoinSet::new();
            for _ in 0..24 {
                let pool = baseline_pool.clone();
                tasks.spawn(async move {
                    for _ in 0..10 {
                        let mut tx = pool.begin().await?;
                        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                            .execute(&mut *tx)
                            .await?;
                        let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&mut *tx).await?;
                        assert_eq!(one, 1);
                        tx.commit().await?;
                    }
                    anyhow::Ok(())
                });
            }
            while let Some(res) = tasks.join_next().await {
                res??;
            }
            let baseline_burst_ms = t4.elapsed().as_secs_f64() * 1000.0;
            let baseline_burst_probes = baseline_probes.swap(0, Ordering::Relaxed);

            let t5 = Instant::now();
            let mut tasks = tokio::task::JoinSet::new();
            for _ in 0..24 {
                let pool = after_pool.clone();
                tasks.spawn(async move {
                    for _ in 0..10 {
                        let mut tx = pool.begin().await?;
                        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                            .execute(&mut *tx)
                            .await?;
                        let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&mut *tx).await?;
                        assert_eq!(one, 1);
                        tx.commit().await?;
                    }
                    anyhow::Ok(())
                });
            }
            while let Some(res) = tasks.join_next().await {
                res??;
            }
            let after_burst_ms = t5.elapsed().as_secs_f64() * 1000.0;
            let after_burst_probes = after_probes.swap(0, Ordering::Relaxed);

            assert_eq!(baseline_burst_probes, 240);
            assert_eq!(
                after_burst_probes, 0,
                "concurrent burst acquires within IDLE_PING_AFTER must not probe on acquire"
            );

            println!(
                "BENCHMARK_RESULTS seq_100_query_before_ms={baseline_seq_ms:.2} seq_100_query_after_ms={after_seq_ms:.2} \
                 seq_100_acq_before_ms={baseline_acq_ms:.2} seq_100_acq_after_ms={after_acq_ms:.2} \
                 burst_24x10_before_ms={baseline_burst_ms:.2} burst_24x10_after_ms={after_burst_ms:.2} \
                 seq_probes_before={baseline_seq_probes} seq_probes_after={after_seq_probes} \
                 burst_probes_before={baseline_burst_probes} burst_probes_after={after_burst_probes}"
            );

            baseline_pool.close().await;
            after_pool.close().await;
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_the_watcher_names_a_held_transaction_and_its_statement() -> anyhow::Result<()>
    {
        studio_db::test_util::isolated("db_watch_held", |pool| async move {
            let mut holder = pool.acquire().await?;
            holder
                .execute("SET application_name='studio-watch-test'")
                .await?;
            let mut held = holder.begin().await?;
            sqlx::query("SELECT id FROM organizations FOR UPDATE /* holder */")
                .execute(&mut *held)
                .await?;
            // A connection of the same name outside a transaction is not reported.
            let mut idle = pool.acquire().await?;
            idle.execute("SET application_name='studio-watch-test'")
                .await?;
            let mut watcher = pool.acquire().await?;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let found =
                super::long_transactions(&mut watcher, "studio-watch-test", Duration::from_secs(1))
                    .await?;
            assert_eq!(
                found.len(),
                1,
                "only the open transaction is held: {found:?}"
            );
            assert!(
                found[0]
                    .statement
                    .as_deref()
                    .unwrap_or("")
                    .contains("/* holder */")
            );
            assert_eq!(found[0].state.as_deref(), Some("idle in transaction"));
            assert!(found[0].open_secs >= 1.0);
            held.rollback().await?;
            assert!(
                super::long_transactions(&mut watcher, "studio-watch-test", Duration::from_secs(1))
                    .await?
                    .is_empty()
            );
            Ok(())
        })
        .await
    }

    /// A Studio transaction waiting on a lock names who holds it, also a session outside
    /// Studio's pool (local stack, 2026-11-26: a `psql` lock on `model_call_permits` showed
    /// only as Studio's waiters).
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_the_watcher_names_who_a_waiting_transaction_waits_behind()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("db_watch_blocker", |pool| async move {
            let mut holder = pool.acquire().await?;
            holder
                .execute("SET application_name='outside-holder'")
                .await?;
            let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *holder)
                .await?;
            let mut held = holder.begin().await?;
            sqlx::query("LOCK TABLE organizations IN ACCESS EXCLUSIVE MODE /* holder */")
                .execute(&mut *held)
                .await?;
            let mut waiter = pool.acquire().await?;
            waiter
                .execute("SET application_name='studio-watch-test'")
                .await?;
            let waiting = tokio::spawn(async move {
                let mut tx = waiter.begin().await?;
                sqlx::query("SELECT count(*) FROM organizations /* waiter */")
                    .execute(&mut *tx)
                    .await?;
                tx.rollback().await?;
                anyhow::Ok(())
            });
            let mut watcher = pool.acquire().await?;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let found =
                super::long_transactions(&mut watcher, "studio-watch-test", Duration::from_secs(1))
                    .await?;
            assert_eq!(found.len(), 1, "only Studio's waiter is listed: {found:?}");
            assert_eq!(found[0].wait.as_deref(), Some("Lock:relation"));
            let blocked_by = found[0].blocked_by.as_deref().unwrap_or("");
            assert!(
                blocked_by.contains(&format!("pid {holder_pid} (outside-holder"))
                    && blocked_by.contains("/* holder */"),
                "{blocked_by}"
            );
            held.rollback().await?;
            waiting.await??;
            Ok(())
        })
        .await
    }

    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log buffer").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL"]
    async fn postgres_a_pool_timeout_is_a_500_that_logs_the_pool_and_route() -> anyhow::Result<()> {
        use axum::response::IntoResponse;
        use studio_core::error::AppError;
        let url = std::env::var("TEST_DATABASE_URL")?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(300))
            .connect(&url)
            .await?;
        studio_core::db_pool::register(&pool);
        let _held = pool.acquire().await?;
        let error = pool
            .acquire()
            .await
            .expect_err("the only connection is held");
        assert!(matches!(error, sqlx::Error::PoolTimedOut), "{error:?}");
        let errors = [
            AppError::Database(error),
            AppError::Internal(anyhow::Error::new(sqlx::Error::PoolTimedOut).context("list")),
        ];
        for error in errors {
            let captured = Captured::default();
            let writer = captured.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            let status = tracing::subscriber::with_default(subscriber, || {
                let _span =
                    tracing::info_span!("http", method = "GET", path = "/api/releases").entered();
                error.into_response().status()
            });
            let log = String::from_utf8(captured.0.lock().expect("log buffer").clone())?;
            println!("{log}");
            assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
            assert!(
                log.contains("No database connection was free in time"),
                "{log}"
            );
            assert!(log.contains("path=\"/api/releases\""), "{log}");
            assert!(
                log.contains("size=1") && log.contains("idle=0") && log.contains("max=1"),
                "{log}"
            );
        }
        Ok(())
    }
}
