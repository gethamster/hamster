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

/// Keeps a pooled connection only when it is outside a server transaction.
///
/// sqlx 0.8 leaves `BEGIN` open on the server when a `begin()` future is
/// dropped before it completes, and its rollback guard does nothing at that
/// depth. Reusing the connection would run later queries inside that stray
/// transaction, and the next `SET TRANSACTION ISOLATION LEVEL` would fail.
/// A bare string runs over the simple protocol, where `now()` equals
/// `statement_timestamp()` unless an earlier statement opened the transaction.
pub async fn outside_transaction(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    use sqlx::{Executor, Row};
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
            let pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .test_before_acquire(false)
                .before_acquire(|conn, _| Box::pin(super::outside_transaction(conn)))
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
