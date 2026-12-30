//! Studio's database pool limits, and a watcher that names long transactions.
//!
//! A request waits at most [`ACQUIRE_TIMEOUT`] for a connection. A pool timeout logs the
//! pool's size and idle count in the request's span (`studio_core::db_pool`). The watcher
//! reads `pg_stat_activity` over its own connection, so it still answers when the pool is
//! full, and logs every Studio transaction open longer than [`LONG_TRANSACTION`] with its
//! last statement and wait: the holder a full pool waits behind, and those waiting on its
//! locks. A waiter also names the sessions that block it, Studio's or not (a migration, a
//! person's `psql`), with their last statement.
//!
//! When no connection is free the watcher does not wait for a transaction to be long: it logs
//! at once, and at most once in [`REPORT_EVERY`], every connection in use ([`holders`]), also
//! one held outside a transaction. No report shows a statement's values.
//!
//! The organization's row is looked at as often ([`organization_lock`]): a transaction that
//! holds it, or waits for it, longer than two seconds is named with its route or job and trace.
//!
//! When the pool hands out nothing for ten minutes, Studio reports it and stops, so that it is
//! started again ([`restart`]).
mod holders;
mod organization_lock;
mod restart;
pub use restart::Restart;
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
/// Connections reserved for background dreaming and vocabulary loops.
pub const BACKGROUND_MAX_CONNECTIONS: u32 = 2;
/// Default per-connection prepared-statement cache capacity.
pub const STATEMENT_CACHE_CAPACITY: usize = 100;
/// Default idle timeout before an unused pooled connection is closed.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// Default maximum lifetime of any pooled connection.
pub const MAX_LIFETIME: Duration = Duration::from_secs(1800);

/// Hard floor for the main pool: nested checkouts in `delivery.rs` and `workspace/commands.rs`
/// can deadlock if the main pool only allows a single connection.
const MIN_MAIN_CONNECTIONS: u32 = 2;
const MAX_MAIN_CONNECTIONS: u32 = 128;
const MIN_ADMISSION_CONNECTIONS: u32 = 1;
const MAX_ADMISSION_CONNECTIONS: u32 = 32;
const MIN_BACKGROUND_CONNECTIONS: u32 = 1;
const MAX_BACKGROUND_CONNECTIONS: u32 = 16;
const MIN_STATEMENT_CACHE_CAPACITY: usize = 0;
const MAX_STATEMENT_CACHE_CAPACITY: usize = 1000;
const MIN_IDLE_TIMEOUT_SECONDS: u64 = 10;
const MAX_IDLE_TIMEOUT_SECONDS: u64 = 3600;
const MIN_MAX_LIFETIME_SECONDS: u64 = 60;
const MAX_MAX_LIFETIME_SECONDS: u64 = 86_400;

/// Database pool sizing, statement-cache, and connection-recycling settings for Studio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolConfig {
    /// Maximum connections in Studio's main shared pool (`STUDIO_DB_MAX_CONNECTIONS`).
    pub max_connections: u32,
    /// Maximum connections in Studio's model-admission pool (`STUDIO_DB_ADMISSION_MAX_CONNECTIONS`).
    pub admission_max_connections: u32,
    /// Maximum connections in Studio's background-loop pool (`STUDIO_DB_BACKGROUND_MAX_CONNECTIONS`).
    pub background_max_connections: u32,
    /// Per-connection prepared-statement cache capacity (`STUDIO_DB_STATEMENT_CACHE_CAPACITY`).
    pub statement_cache_capacity: usize,
    /// Maximum idle duration before a pooled connection is closed (`STUDIO_DB_IDLE_TIMEOUT_SECONDS`).
    pub idle_timeout: Duration,
    /// Maximum lifetime of a pooled connection (`STUDIO_DB_MAX_LIFETIME_SECONDS`).
    pub max_lifetime: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_connections: MAX_CONNECTIONS,
            admission_max_connections: crate::model_access::admission_pool::CONNECTIONS,
            background_max_connections: BACKGROUND_MAX_CONNECTIONS,
            statement_cache_capacity: STATEMENT_CACHE_CAPACITY,
            idle_timeout: IDLE_TIMEOUT,
            max_lifetime: MAX_LIFETIME,
        }
    }
}

impl PoolConfig {
    /// Reads and validates Studio's database pool configuration from environment variables.
    ///
    /// Missing or empty values fall back to backward-compatible defaults.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|name| studio_core::env::var(name).ok())
    }

    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let defaults = Self::default();
        let max_connections = parse_env_range(
            &get,
            "STUDIO_DB_MAX_CONNECTIONS",
            defaults.max_connections,
            MIN_MAIN_CONNECTIONS,
            MAX_MAIN_CONNECTIONS,
        )?;
        let admission_max_connections = parse_env_range(
            &get,
            "STUDIO_DB_ADMISSION_MAX_CONNECTIONS",
            defaults.admission_max_connections,
            MIN_ADMISSION_CONNECTIONS,
            MAX_ADMISSION_CONNECTIONS,
        )?;
        let background_max_connections = parse_env_range(
            &get,
            "STUDIO_DB_BACKGROUND_MAX_CONNECTIONS",
            defaults.background_max_connections,
            MIN_BACKGROUND_CONNECTIONS,
            MAX_BACKGROUND_CONNECTIONS,
        )?;
        let statement_cache_capacity = parse_env_range(
            &get,
            "STUDIO_DB_STATEMENT_CACHE_CAPACITY",
            defaults.statement_cache_capacity,
            MIN_STATEMENT_CACHE_CAPACITY,
            MAX_STATEMENT_CACHE_CAPACITY,
        )?;
        let idle_timeout_secs = parse_env_range(
            &get,
            "STUDIO_DB_IDLE_TIMEOUT_SECONDS",
            defaults.idle_timeout.as_secs(),
            MIN_IDLE_TIMEOUT_SECONDS,
            MAX_IDLE_TIMEOUT_SECONDS,
        )?;
        let max_lifetime_secs = parse_env_range(
            &get,
            "STUDIO_DB_MAX_LIFETIME_SECONDS",
            defaults.max_lifetime.as_secs(),
            MIN_MAX_LIFETIME_SECONDS,
            MAX_MAX_LIFETIME_SECONDS,
        )?;

        let idle_timeout = Duration::from_secs(idle_timeout_secs);
        let max_lifetime = Duration::from_secs(max_lifetime_secs);
        if idle_timeout > max_lifetime {
            anyhow::bail!(
                "STUDIO_DB_IDLE_TIMEOUT_SECONDS ({idle_timeout_secs}) must not exceed \
                 STUDIO_DB_MAX_LIFETIME_SECONDS ({max_lifetime_secs})"
            );
        }

        Ok(Self {
            max_connections,
            admission_max_connections,
            background_max_connections,
            statement_cache_capacity,
            idle_timeout,
            max_lifetime,
        })
    }
}

fn parse_env_range<T>(
    get: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: T,
    min: T,
    max: T,
) -> anyhow::Result<T>
where
    T: FromStr + Ord + std::fmt::Display,
    T::Err: std::fmt::Display,
{
    let Some(raw) = get(name) else {
        return Ok(default);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default);
    }
    let value = trimmed.parse::<T>().map_err(|error| {
        anyhow::anyhow!("{name} must be an integer between {min} and {max} (got {raw:?}): {error}")
    })?;
    if value < min || value > max {
        anyhow::bail!("{name} must be between {min} and {max} (got {value})");
    }
    Ok(value)
}
/// How long Postgres runs one statement of a pooled connection. A caller that gives up drops
/// its future, but Postgres works on, and the connection is not free until it is done. Longer
/// than any caller waits. Schema updates and startup repairs use a pool without it
/// ([`startup_pool_options`]).
pub const STATEMENT_LIMIT: Duration = Duration::from_secs(60);
/// How long Postgres leaves a transaction of a pooled connection idle before it ends it and
/// closes the connection. The watcher only names such a transaction; this frees what it locks,
/// also when what it waits for waits for those locks in turn, which Postgres cannot see. The
/// longest healthy one is a first message to an agent that is slow both to open its session
/// and to take the message: up to 95 seconds each (`conversations::send_upstream_once`).
/// Whoever held it gets an error and its caller tries again, as after a lost connection.
pub const IDLE_TRANSACTION_LIMIT: Duration = Duration::from_secs(5 * 60);
/// The least time between two reports of who holds the connections.
const REPORT_EVERY: Duration = Duration::from_secs(60);
/// How often the watcher looks whether a connection is free, which asks nothing of Postgres,
/// and who is at the organization's row, which is one short query.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// A transaction open longer than this is logged by the watcher.
pub(crate) const LONG_TRANSACTION: Duration = Duration::from_secs(10);
const WATCH_EVERY: Duration = Duration::from_secs(5);
/// How long the watcher waits for an answer before it opens another connection. A connection
/// that the network cut without a word would otherwise end the watch for good.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// The `application_name` Studio's pool connections carry, so the watcher finds them.
const APPLICATION: &str = "studio";
/// How long an idle connection may sit before [`check_before_acquire`] sends a wire-level ping.
/// Connections returned more recently were just verified in `after_release` and sqlx's own
/// release ping, so re-checking them on acquire only adds a round trip on the caller's path.
pub const IDLE_PING_AFTER: Duration = Duration::from_secs(30);

/// Connect options for Studio's pool, named so the watcher finds its connections.
pub fn connect_options(database_url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    connect_options_with(database_url, &PoolConfig::default())
}

/// Connect options for Studio's pool with configured statement-cache capacity.
pub fn connect_options_with(
    database_url: &str,
    config: &PoolConfig,
) -> Result<PgConnectOptions, sqlx::Error> {
    let options = PgConnectOptions::from_str(database_url)?;
    let options = if options.get_application_name().is_none() {
        options.application_name(APPLICATION)
    } else {
        options
    };
    Ok(options.statement_cache_capacity(config.statement_cache_capacity))
}

/// Pool options shared by Studio's main, model-admission, and background pools.
///
/// Transaction safety runs in `after_release` so a connection left inside an untracked or
/// aborted transaction is discarded immediately on drop (before it re-enters the idle queue),
/// instead of blocking every subsequent `acquire()` with a `SELECT now() = statement_timestamp()`
/// round trip. `before_acquire` only sends a wire-level `ping()` when a connection has sat idle
/// for at least [`IDLE_PING_AFTER`].
pub fn pool_options(max_connections: u32) -> sqlx::postgres::PgPoolOptions {
    pool_options_with(max_connections, &PoolConfig::default())
}

/// Pool options with configured idle timeout and maximum connection lifetime.
pub fn pool_options_with(
    max_connections: u32,
    config: &PoolConfig,
) -> sqlx::postgres::PgPoolOptions {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .idle_timeout(config.idle_timeout)
        .max_lifetime(config.max_lifetime)
        .test_before_acquire(false)
        .after_connect(|conn, _| Box::pin(opened(conn)))
        .before_acquire(|conn, meta| Box::pin(check_before_acquire(conn, meta)))
        .after_release(|conn, _| Box::pin(outside_transaction(conn)))
}

/// Pool options for what Studio does to its database before it serves: a schema update may
/// build an index for minutes, so no statement is cut short.
pub fn startup_pool_options() -> sqlx::postgres::PgPoolOptions {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(ACQUIRE_TIMEOUT)
}

/// Bounds a new connection's statements ([`STATEMENT_LIMIT`]) and idle transactions
/// ([`IDLE_TRANSACTION_LIMIT`]), turns JIT off, and records who opened it.
///
/// Postgres compiles a statement whose estimated cost is high, for a second or more and again on
/// every run. The estimates of Studio's permission checks are far above what they do, so they
/// ran in milliseconds after seconds of compiling (2026-12-28).
async fn opened(conn: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM set_config('statement_timeout',$1,false) AS a,\
         set_config('idle_in_transaction_session_timeout',$2,false) AS b,\
         set_config('jit','off',false) AS c",
    )
    .bind(STATEMENT_LIMIT.as_millis().to_string())
    .bind(IDLE_TRANSACTION_LIMIT.as_millis().to_string())
    .fetch_one(conn)
    .await?;
    holders::LEDGER.opened(pid).await;
    Ok(())
}

/// Keeps recently-released idle connections at zero round trips on acquire, and sends a
/// wire-level `ping()` only after [`IDLE_PING_AFTER`] to catch sockets closed while idle. One that
/// fails it is refused with `Ok(false)`, for the reason [`outside_transaction`] gives; the caller
/// gets a new connection either way.
pub async fn check_before_acquire(
    conn: &mut sqlx::PgConnection,
    meta: sqlx::pool::PoolConnectionMetadata,
) -> Result<bool, sqlx::Error> {
    holders::LEDGER.acquired(meta.age);
    if meta.idle_for >= IDLE_PING_AFTER
        && let Err(error) = conn.ping().await
    {
        tracing::info!(target: "studio", %error, "Discarded a pooled connection that did not answer after it sat idle");
        return Ok(false);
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
/// An aborted transaction refuses it with SQLSTATE `25P02`.
///
/// A connection that fails the check is refused with `Ok(false)`, never with the error. The
/// error may be that of a statement whose caller gave up on it, so Postgres may be fine and idle.
/// For an error sqlx closes the connection without telling Postgres, and on an encrypted
/// connection that close first waits, without a limit, for Postgres to send something: the
/// connection's place in the pool was lost. For `false` it says goodbye, and Postgres hangs up.
pub async fn outside_transaction(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    if conn.is_in_transaction() {
        tracing::warn!(target: "studio", "Discarded a pooled connection left inside a transaction");
        return Ok(false);
    }
    let (idle, pid) = match transaction_state(conn).await {
        Ok(state) => state,
        Err(error) => {
            tracing::warn!(target: "studio", %error, "Discarded a pooled connection that failed its check");
            return Ok(false);
        }
    };
    holders::LEDGER.released(pid);
    if !idle {
        tracing::warn!(target: "studio", "Discarded a pooled connection left inside a transaction");
    }
    Ok(idle)
}

/// Whether the connection is outside a transaction, and its backend's process ID.
async fn transaction_state(conn: &mut sqlx::PgConnection) -> Result<(bool, i32), sqlx::Error> {
    use sqlx::{Executor, Row};
    let row = conn
        .fetch_one("SELECT now() = statement_timestamp(), pg_backend_pid()")
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

/// Watch for long transactions and for a pool without a free connection until Studio stops. A
/// failed read is logged once per outage and retried on the next tick.
pub fn start(options: PgConnectOptions, pool: sqlx::PgPool) {
    watch(options, pool, None);
}

/// As [`start`], and asks `restart` for a stop when the pool stands still.
pub fn start_with_restart(options: PgConnectOptions, pool: sqlx::PgPool, restart: Restart) {
    watch(options, pool, Some(restart));
}

fn watch(options: PgConnectOptions, pool: sqlx::PgPool, restart: Option<Restart>) {
    let application = options
        .get_application_name()
        .unwrap_or(APPLICATION)
        .to_owned();
    let options = options
        .application_name("studio-watch")
        .disable_statement_logging();
    tokio::spawn(async move {
        let mut watcher = Watcher {
            connection: None,
            options,
            application,
            pool,
        };
        let mut failing = false;
        let mut shortage = Shortage::default();
        let mut at_the_lock = organization_lock::Watch::default();
        let mut standstill = restart::Standstill::default();
        let mut ticks = tokio::time::interval(WATCH_EVERY);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut looks = tokio::time::interval(LOOK_EVERY);
        looks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut locks = tokio::time::interval(LOOK_EVERY);
        locks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let read = tokio::select! {
                _ = ticks.tick() => {
                    let mut read = answered(watcher.long()).await;
                    if read.is_ok() && let Some(restart) = &restart {
                        read = answered(watcher.standstill(&mut standstill, restart)).await;
                        if restart.is_asked() {
                            return;
                        }
                    }
                    read
                }
                _ = locks.tick() => answered(watcher.organization(&mut at_the_lock)).await,
                _ = looks.tick() => {
                    let full = none_free(&watcher.pool);
                    if !shortage.due(full, false, tokio::time::Instant::now()) {
                        continue;
                    }
                    answered(watcher.shortage()).await
                }
                () = studio_core::db_pool::shortage() => {
                    if !shortage.due(true, true, tokio::time::Instant::now()) {
                        continue;
                    }
                    answered(watcher.shortage()).await
                }
            };
            match read {
                Ok(()) => failing = false,
                Err(error) => {
                    watcher.connection = None;
                    standstill.unanswered();
                    if !failing {
                        tracing::warn!(%error, "Studio cannot read its long transactions and locks");
                    }
                    failing = true;
                }
            }
        }
    });
}

/// The answer to `read`, or an error when it does not come within [`ANSWER_LIMIT`].
async fn answered(read: impl Future<Output = Result<(), sqlx::Error>>) -> Result<(), sqlx::Error> {
    tokio::time::timeout(ANSWER_LIMIT, read)
        .await
        .unwrap_or_else(|_| Err(sqlx::Error::Io(std::io::ErrorKind::TimedOut.into())))
}

/// Whether every connection the pool may open is in use.
fn none_free(pool: &sqlx::PgPool) -> bool {
    pool.num_idle() == 0 && pool.size() >= pool.options().get_max_connections()
}

/// When a shortage is worth a report: on the second look in a row that finds no free
/// connection, so a burst served in between is not one, or as soon as a caller got none.
#[derive(Default)]
struct Shortage {
    full: bool,
    reported: Option<tokio::time::Instant>,
}

impl Shortage {
    fn due(&mut self, full: bool, refused: bool, now: tokio::time::Instant) -> bool {
        let lasting = full && (refused || self.full);
        self.full = full;
        let recent = self
            .reported
            .is_some_and(|at| now.duration_since(at) < REPORT_EVERY);
        if !lasting || recent {
            return false;
        }
        self.reported = Some(now);
        true
    }
}

/// The watcher's own connection, which stays open so a full database cannot refuse it.
struct Watcher {
    connection: Option<sqlx::PgConnection>,
    options: PgConnectOptions,
    application: String,
    pool: sqlx::PgPool,
}

impl Watcher {
    async fn connection(&mut self) -> Result<&mut sqlx::PgConnection, sqlx::Error> {
        if self.connection.is_none() {
            self.connection = Some(sqlx::PgConnection::connect_with(&self.options).await?);
        }
        Ok(self.connection.as_mut().expect("connected above"))
    }

    /// Logs who holds the connections of a pool that has none free.
    async fn shortage(&mut self) -> Result<(), sqlx::Error> {
        let application = self.application.clone();
        let holders = holders::read(self.connection().await?, &application).await?;
        holders::log(&self.pool, &holders);
        Ok(())
    }

    /// Reports a pool that stands still, and asks for a restart when Studio is old enough.
    async fn standstill(
        &mut self,
        standstill: &mut restart::Standstill,
        restart: &Restart,
    ) -> Result<(), sqlx::Error> {
        let now = tokio::time::Instant::now();
        let Some(due) = standstill.look(restart, none_free(&self.pool), now) else {
            return Ok(());
        };
        let application = self.application.clone();
        let holders = holders::read(self.connection().await?, &application).await?;
        standstill.report(&due, &self.pool, &holders, now);
        if due == restart::Due::End {
            restart.ask();
        }
        Ok(())
    }

    /// Logs who is long at the organization's row.
    async fn organization(
        &mut self,
        watch: &mut organization_lock::Watch,
    ) -> Result<(), sqlx::Error> {
        let application = self.application.clone();
        watch.look(self.connection().await?, &application).await
    }

    async fn long(&mut self) -> Result<(), sqlx::Error> {
        let application = self.application.clone();
        let long =
            long_transactions(self.connection().await?, &application, LONG_TRANSACTION).await?;
        if !long.is_empty() {
            tracing::warn!(
                size = self.pool.size(),
                idle = self.pool.num_idle(),
                open = long.len(),
                "Studio transactions are open longer than {} s",
                LONG_TRANSACTION.as_secs()
            );
        }
        for held in long {
            let hold = holders::LEDGER.hold(held.pid);
            tracing::warn!(
                pid = held.pid,
                part = hold.as_ref().map_or("unknown", |hold| &*hold.part),
                trace = hold.as_ref().map_or("", holders::Hold::trace),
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
}

/// A Studio backend whose transaction has been open longer than the threshold.
#[derive(Debug, sqlx::FromRow)]
pub struct Held {
    pub pid: i32,
    pub state: Option<String>,
    pub wait: Option<String>,
    pub open_secs: f64,
    /// The last statement, without its values.
    pub statement: Option<String>,
    blocking: Vec<i32>,
    /// The sessions this one waits behind: pid, application, state and last statement.
    #[sqlx(skip)]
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
    let long: Vec<Held> = sqlx::query_as(
        "SELECT a.pid,a.state,concat_ws(':',a.wait_event_type,a.wait_event) AS wait,\
         extract(epoch FROM now()-a.xact_start)::float8 AS open_secs,left(a.query,4000) AS statement,\
         pg_blocking_pids(a.pid) AS blocking \
         FROM pg_stat_activity a WHERE a.datname=current_database() AND a.application_name=$1 \
         AND a.pid<>pg_backend_pid() AND a.xact_start<now()-make_interval(secs=>$2) \
         ORDER BY a.xact_start LIMIT 20",
    )
    .bind(application)
    .bind(older_than.as_secs_f64())
    .fetch_all(&mut *conn)
    .await?;
    let mut named = Vec::with_capacity(long.len());
    for held in long {
        named.push(Held {
            statement: held.statement.as_deref().map(holders::without_values),
            blocked_by: holders::blockers(conn, &held.blocking).await?,
            ..held
        });
    }
    Ok(named)
}

#[cfg(test)]
mod tests {
    use sqlx::{Acquire, Executor};
    use std::{collections::HashMap, time::Duration};

    #[test]
    fn a_shortage_is_reported_at_once_and_at_most_once_a_minute() {
        let start = tokio::time::Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut shortage = super::Shortage::default();
        assert!(!shortage.due(true, false, at(0)), "one look may be a burst");
        assert!(shortage.due(true, false, at(1)));
        assert!(!shortage.due(true, true, at(30)), "within the minute");
        assert!(shortage.due(true, false, at(61)), "it goes on");
        assert!(!shortage.due(false, false, at(200)));
        assert!(!shortage.due(true, false, at(201)));
        assert!(shortage.due(true, true, at(202)), "a caller got none");
    }

    fn lookup_from<'a>(entries: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = entries.iter().copied().collect();
        move |name| map.get(name).map(|v| (*v).to_owned())
    }

    #[test]
    fn pool_config_defaults_match_backward_compatible_values() {
        let cfg = super::PoolConfig::default();
        assert_eq!(cfg.max_connections, super::MAX_CONNECTIONS);
        assert_eq!(cfg.max_connections, 12);
        assert_eq!(
            cfg.admission_max_connections,
            crate::model_access::admission_pool::CONNECTIONS
        );
        assert_eq!(cfg.admission_max_connections, 4);
        assert_eq!(
            cfg.background_max_connections,
            super::BACKGROUND_MAX_CONNECTIONS
        );
        assert_eq!(cfg.background_max_connections, 2);
        assert_eq!(
            cfg.statement_cache_capacity,
            super::STATEMENT_CACHE_CAPACITY
        );
        assert_eq!(cfg.statement_cache_capacity, 100);
        assert_eq!(cfg.idle_timeout, super::IDLE_TIMEOUT);
        assert_eq!(cfg.idle_timeout, Duration::from_secs(600));
        assert_eq!(cfg.max_lifetime, super::MAX_LIFETIME);
        assert_eq!(cfg.max_lifetime, Duration::from_secs(1800));

        let from_empty = super::PoolConfig::from_lookup(|_| None).expect("default lookup");
        assert_eq!(from_empty, cfg);
    }

    #[test]
    fn pool_config_parses_micro_overrides_and_treats_empty_strings_as_unset() {
        let micro = super::PoolConfig::from_lookup(lookup_from(&[
            ("STUDIO_DB_MAX_CONNECTIONS", "5"),
            ("STUDIO_DB_ADMISSION_MAX_CONNECTIONS", "2"),
            ("STUDIO_DB_BACKGROUND_MAX_CONNECTIONS", "1"),
            ("STUDIO_DB_STATEMENT_CACHE_CAPACITY", "16"),
            ("STUDIO_DB_IDLE_TIMEOUT_SECONDS", "120"),
            ("STUDIO_DB_MAX_LIFETIME_SECONDS", "900"),
        ]))
        .expect("valid micro overrides");
        assert_eq!(micro.max_connections, 5);
        assert_eq!(micro.admission_max_connections, 2);
        assert_eq!(micro.background_max_connections, 1);
        assert_eq!(micro.statement_cache_capacity, 16);
        assert_eq!(micro.idle_timeout, Duration::from_secs(120));
        assert_eq!(micro.max_lifetime, Duration::from_secs(900));

        let fallback = super::PoolConfig::from_lookup(lookup_from(&[
            ("STUDIO_DB_MAX_CONNECTIONS", ""),
            ("STUDIO_DB_ADMISSION_MAX_CONNECTIONS", ""),
            ("STUDIO_DB_BACKGROUND_MAX_CONNECTIONS", ""),
            ("STUDIO_DB_STATEMENT_CACHE_CAPACITY", ""),
            ("STUDIO_DB_IDLE_TIMEOUT_SECONDS", ""),
            ("STUDIO_DB_MAX_LIFETIME_SECONDS", ""),
        ]))
        .expect("empty strings fall back to defaults");
        assert_eq!(fallback, super::PoolConfig::default());
    }

    #[test]
    fn pool_config_rejects_out_of_range_and_non_numeric_values() {
        for bad in [
            vec![("STUDIO_DB_MAX_CONNECTIONS", "1")],
            vec![("STUDIO_DB_MAX_CONNECTIONS", "0")],
            vec![("STUDIO_DB_MAX_CONNECTIONS", "129")],
            vec![("STUDIO_DB_MAX_CONNECTIONS", "abc")],
            vec![("STUDIO_DB_ADMISSION_MAX_CONNECTIONS", "0")],
            vec![("STUDIO_DB_ADMISSION_MAX_CONNECTIONS", "33")],
            vec![("STUDIO_DB_BACKGROUND_MAX_CONNECTIONS", "0")],
            vec![("STUDIO_DB_BACKGROUND_MAX_CONNECTIONS", "17")],
            vec![("STUDIO_DB_STATEMENT_CACHE_CAPACITY", "1001")],
            vec![("STUDIO_DB_IDLE_TIMEOUT_SECONDS", "5")],
            vec![("STUDIO_DB_IDLE_TIMEOUT_SECONDS", "3601")],
            vec![("STUDIO_DB_MAX_LIFETIME_SECONDS", "30")],
            vec![("STUDIO_DB_MAX_LIFETIME_SECONDS", "86401")],
        ] {
            let err = super::PoolConfig::from_lookup(lookup_from(&bad))
                .expect_err(&format!("expected error for {bad:?}"));
            assert!(
                err.to_string().contains(bad[0].0),
                "error should name env var {}: {err}",
                bad[0].0
            );
        }

        let zero_cache = super::PoolConfig::from_lookup(lookup_from(&[(
            "STUDIO_DB_STATEMENT_CACHE_CAPACITY",
            "0",
        )]))
        .expect("0 statement cache capacity is valid");
        assert_eq!(zero_cache.statement_cache_capacity, 0);

        let cross_err = super::PoolConfig::from_lookup(lookup_from(&[
            ("STUDIO_DB_IDLE_TIMEOUT_SECONDS", "120"),
            ("STUDIO_DB_MAX_LIFETIME_SECONDS", "60"),
        ]))
        .expect_err("idle_timeout > max_lifetime must fail");
        let msg = cross_err.to_string();
        assert!(
            msg.contains("STUDIO_DB_IDLE_TIMEOUT_SECONDS")
                && msg.contains("STUDIO_DB_MAX_LIFETIME_SECONDS"),
            "cross-field error should name both env vars: {msg}"
        );

        let equal_bounds = super::PoolConfig::from_lookup(lookup_from(&[
            ("STUDIO_DB_IDLE_TIMEOUT_SECONDS", "60"),
            ("STUDIO_DB_MAX_LIFETIME_SECONDS", "60"),
        ]))
        .expect("idle_timeout == max_lifetime is valid");
        assert_eq!(equal_bounds.idle_timeout, Duration::from_secs(60));
        assert_eq!(equal_bounds.max_lifetime, Duration::from_secs(60));
    }

    #[test]
    fn connect_options_with_applies_statement_cache_capacity_and_app_name() {
        let cfg = super::PoolConfig {
            statement_cache_capacity: 16,
            ..super::PoolConfig::default()
        };
        let opts = super::connect_options_with("postgres://localhost/studio", &cfg)
            .expect("valid postgres url");
        let debug = format!("{opts:?}");
        assert!(
            debug.contains("statement_cache_capacity: 16"),
            "expected statement_cache_capacity: 16 in {debug}"
        );
        assert_eq!(opts.get_application_name(), Some(super::APPLICATION));

        let custom_app = super::connect_options_with(
            "postgres://localhost/studio?application_name=custom-studio",
            &cfg,
        )
        .expect("valid postgres url with custom app name");
        let custom_debug = format!("{custom_app:?}");
        assert!(
            custom_debug.contains("statement_cache_capacity: 16"),
            "expected statement_cache_capacity: 16 in {custom_debug}"
        );
        assert_eq!(custom_app.get_application_name(), Some("custom-studio"));

        let default_opts =
            super::connect_options("postgres://localhost/studio").expect("default connect options");
        let default_debug = format!("{default_opts:?}");
        assert!(
            default_debug.contains(&format!(
                "statement_cache_capacity: {}",
                super::STATEMENT_CACHE_CAPACITY
            )),
            "expected default statement_cache_capacity in {default_debug}"
        );
        assert_eq!(
            default_opts.get_application_name(),
            Some(super::APPLICATION)
        );
    }

    #[test]
    fn pool_options_with_applies_limits_and_timeouts() {
        let cfg = super::PoolConfig {
            max_connections: 5,
            idle_timeout: Duration::from_secs(120),
            max_lifetime: Duration::from_secs(900),
            ..super::PoolConfig::default()
        };
        let opts = super::pool_options_with(cfg.max_connections, &cfg);
        assert_eq!(opts.get_max_connections(), 5);
        assert_eq!(opts.get_acquire_timeout(), super::ACQUIRE_TIMEOUT);
        assert_eq!(opts.get_idle_timeout(), Some(Duration::from_secs(120)));
        assert_eq!(opts.get_max_lifetime(), Some(Duration::from_secs(900)));
        assert!(!opts.get_test_before_acquire());

        let default_opts = super::pool_options(super::MAX_CONNECTIONS);
        assert_eq!(default_opts.get_max_connections(), super::MAX_CONNECTIONS);
        assert_eq!(default_opts.get_idle_timeout(), Some(super::IDLE_TIMEOUT));
        assert_eq!(default_opts.get_max_lifetime(), Some(super::MAX_LIFETIME));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL"]
    async fn postgres_pool_options_with_recycles_idle_and_preserves_tx_safety() -> anyhow::Result<()>
    {
        let url = std::env::var("TEST_DATABASE_URL")?;
        let micro_cfg = super::PoolConfig {
            max_connections: 2,
            admission_max_connections: 1,
            background_max_connections: 1,
            statement_cache_capacity: 16,
            idle_timeout: Duration::from_millis(500),
            max_lifetime: Duration::from_secs(60),
        };
        let connect = super::connect_options_with(&url, &micro_cfg)?;
        let pool = super::pool_options_with(2, &micro_cfg)
            .connect_with(connect)
            .await?;

        // 1. Concurrent queries succeed across the 2-connection pool.
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let p = pool.clone();
            tasks.spawn(async move {
                let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&p).await?;
                assert_eq!(one, 1);
                anyhow::Ok(())
            });
        }
        while let Some(res) = tasks.join_next().await {
            res??;
        }

        // 2. Idle connections are recycled after short idle_timeout.
        let mut c1 = pool.acquire().await?;
        let mut c2 = pool.acquire().await?;
        let pid1: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *c1)
            .await?;
        let pid2: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *c2)
            .await?;
        assert_ne!(pid1, pid2, "pool serves 2 concurrent connections");
        drop(c1);
        drop(c2);

        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut after_idle = pool.acquire().await?;
        let recycled_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *after_idle)
            .await?;
        assert!(
            recycled_pid != pid1 && recycled_pid != pid2,
            "idle connections should be recycled after idle_timeout (old: {pid1}, {pid2}; new: {recycled_pid})"
        );

        // 3. after_release transaction safety is preserved.
        after_idle.execute("BEGIN").await?;
        after_idle.execute("SELECT 1").await?;
        drop(after_idle);

        let mut fresh = pool.acquire().await?;
        let fresh_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *fresh)
            .await?;
        assert_ne!(
            recycled_pid, fresh_pid,
            "connection left in untracked transaction must be discarded on release"
        );
        drop(fresh);

        pool.close().await;
        Ok(())
    }

    /// A transaction left idle is ended with its connection: what it locked is free, whoever
    /// held it gets an error, and the pool opens another connection.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_an_idle_transaction_is_ended_and_frees_its_locks() -> anyhow::Result<()> {
        studio_db::test_util::isolated("db_pool_idle", |schema_pool| async move {
            let pool = super::pool_options(1)
                .connect_with(schema_pool.connect_options().as_ref().clone())
                .await?;
            let settings: (String, String, String) = sqlx::query_as(
                "SELECT current_setting('statement_timeout'),\
                 current_setting('idle_in_transaction_session_timeout'),current_setting('jit')",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(settings, ("1min".into(), "5min".into(), "off".into()));

            let mut idle = pool.begin().await?;
            // The same limit, shortened for this transaction.
            sqlx::query("SET LOCAL idle_in_transaction_session_timeout = '1s'")
                .execute(&mut *idle)
                .await?;
            let ended: i32 =
                sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_advisory_xact_lock(7300223)")
                    .fetch_one(&mut *idle)
                    .await?;
            tokio::time::timeout(
                std::time::Duration::from_secs(20),
                sqlx::query("SELECT pg_advisory_lock(7300223)").execute(&schema_pool),
            )
            .await??;
            let late = sqlx::query("SELECT 1").execute(&mut *idle).await;
            assert!(late.is_err(), "its holder is told");
            drop(idle);
            let next: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&pool)
                .await?;
            assert_ne!(next, ended, "the pool goes on with a new connection");
            pool.close().await;
            Ok(())
        })
        .await
    }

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

    /// How a caller leaves a pooled connection behind.
    #[derive(Clone, Copy, Debug)]
    enum Left {
        /// It gives up on `begin()` right after `BEGIN` was sent.
        AtTheStart,
        /// It gives up on a statement, which Postgres then ends with an error.
        BeforeAnError,
        /// The same inside a transaction, whose rollback is sent before the error is read.
        BeforeAnErrorInATransaction,
        /// In a failed transaction that sqlx does not know of.
        InAFailedTransaction,
    }

    const SLEEPS: &str = "SELECT pg_sleep(30)";

    async fn leave(
        how: Left,
        mut conn: sqlx::pool::PoolConnection<sqlx::Postgres>,
        pid: i32,
        watch: &sqlx::PgPool,
    ) -> anyhow::Result<()> {
        use std::task::{Context, Waker};

        match how {
            Left::AtTheStart => {
                let mut begin = conn.begin();
                // Over a local connection the answer may already be there. Then this round shows
                // only that a transaction that is dropped rolls back.
                let _ = begin.as_mut().poll(&mut Context::from_waker(Waker::noop()));
            }
            Left::BeforeAnError => {
                conn.execute("SET statement_timeout='1s'").await?;
                tokio::select! {
                    ended = sqlx::query(SLEEPS).execute(&mut *conn) => {
                        anyhow::bail!("ended before the caller gave up: {ended:?}")
                    }
                    sleeping = until_asleep(watch, pid) => sleeping?,
                }
            }
            Left::BeforeAnErrorInATransaction => {
                let mut tx = conn.begin().await?;
                tx.execute("SET LOCAL statement_timeout='1s'").await?;
                tokio::select! {
                    ended = sqlx::query(SLEEPS).execute(&mut *tx) => {
                        anyhow::bail!("ended before the caller gave up: {ended:?}")
                    }
                    sleeping = until_asleep(watch, pid) => sleeping?,
                }
            }
            Left::InAFailedTransaction => {
                conn.execute("BEGIN").await?;
                let failed = conn.execute("SELECT 1 / 0").await;
                anyhow::ensure!(failed.is_err(), "division by zero fails");
            }
        }
        Ok(())
    }

    /// Waits until backend `pid` is in `pg_sleep`, so the statement was sent and runs.
    async fn until_asleep(watch: &sqlx::PgPool, pid: i32) -> anyhow::Result<()> {
        loop {
            let asleep: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity \
                 WHERE pid=$1 AND state='active' AND wait_event='PgSleep')",
            )
            .bind(pid)
            .fetch_one(watch)
            .await?;
            if asleep {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Each way runs on a pool of its own, so one that loses its connection does not hide the
    /// others. It proves the repair only on an encrypted connection: without encryption sqlx
    /// closes a connection without waiting.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_a_connection_left_behind_gives_its_place_back() -> anyhow::Result<()> {
        studio_db::test_util::isolated("db_pool_left_behind", |watch| async move {
            let mut lost = Vec::new();
            for how in [
                Left::AtTheStart,
                Left::BeforeAnError,
                Left::BeforeAnErrorInATransaction,
                Left::InAFailedTransaction,
            ] {
                let pool = super::pool_options(1)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_with(watch.connect_options().as_ref().clone())
                    .await?;
                let mut kept = true;
                for round in 1..=3 {
                    let mut conn = pool.acquire().await?;
                    let (pid, encrypted): (i32, bool) = sqlx::query_as(
                        "SELECT pid, ssl FROM pg_stat_ssl WHERE pid=pg_backend_pid()",
                    )
                    .fetch_one(&mut *conn)
                    .await?;
                    leave(how, conn, pid, &watch).await?;
                    let next = pool.acquire().await;
                    println!(
                        "{how:?}, round {round}, encrypted {encrypted}: {}",
                        next.is_ok()
                    );
                    match next {
                        Ok(mut next) => {
                            sqlx::query("SELECT 1").execute(&mut *next).await?;
                        }
                        Err(error) => {
                            // `idle` has no limit, so that place is lost until Studio restarts.
                            let session: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                                "SELECT state, query FROM pg_stat_activity WHERE pid=$1",
                            )
                            .bind(pid)
                            .fetch_optional(&watch)
                            .await?;
                            lost.push(format!("{how:?}: {error}; its session: {session:?}"));
                            kept = false;
                            break;
                        }
                    }
                }
                // Closing waits for every connection, so also for a lost one.
                if kept {
                    pool.close().await;
                }
            }
            anyhow::ensure!(lost.is_empty(), "lost connections: {lost:#?}");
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
            // A comment can hold a value, so the report leaves it out.
            sqlx::query("SELECT id FROM organizations FOR UPDATE /* for person@example.com */")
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
            assert_eq!(
                found[0].statement.as_deref(),
                Some("SELECT id FROM organizations FOR UPDATE")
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
            sqlx::query(
                "LOCK TABLE organizations IN ACCESS EXCLUSIVE MODE /* for person@example.com */",
            )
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
            // The whole line: who holds it, and what they ran, without the comment.
            let holder = format!(
                "pid {holder_pid} (outside-holder, idle in transaction): \
                 LOCK TABLE organizations IN ACCESS EXCLUSIVE MODE"
            );
            assert_eq!(found[0].blocked_by.as_deref(), Some(holder.as_str()));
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

    /// A connection whose backend went away while it sat idle is refused without an error, so
    /// sqlx says goodbye instead of waiting for a server that no longer answers.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL"]
    async fn postgres_a_connection_that_died_while_idle_is_refused_without_an_error()
    -> anyhow::Result<()> {
        use sqlx::Connection;
        use std::sync::{Arc, Mutex};
        let answers = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&answers);
        let connect = super::connect_options(&std::env::var("TEST_DATABASE_URL")?)?;
        let pool = super::pool_options(1)
            .before_acquire(move |conn, mut meta| {
                let seen = Arc::clone(&seen);
                Box::pin(async move {
                    // As if it had sat idle long enough to be asked.
                    meta.idle_for = super::IDLE_PING_AFTER;
                    let answer = super::check_before_acquire(conn, meta).await;
                    seen.lock()
                        .expect("answers")
                        .push(answer.as_ref().ok().copied());
                    answer
                })
            })
            .connect_with(connect.clone())
            .await?;
        let pid = "SELECT pg_backend_pid()";
        let first: i32 = sqlx::query_scalar(pid).fetch_one(&pool).await?;
        while pool.num_idle() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut other = sqlx::PgConnection::connect_with(&connect).await?;
        let ended: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 5000)")
            .bind(first)
            .fetch_one(&mut other)
            .await?;
        assert!(ended);
        let second: i32 = sqlx::query_scalar(pid).fetch_one(&pool).await?;
        assert_ne!(first, second, "a new connection takes its place");
        assert_eq!(pool.size(), 1);
        assert_eq!(answers.lock().expect("answers").last(), Some(&Some(false)));
        Ok(())
    }

    /// The watcher as Studio runs it, with shorter times. It looks every five seconds.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_a_pool_that_hands_out_nothing_ends_studio() -> anyhow::Result<()> {
        let captured = Captured::default();
        let writer = captured.clone();
        // The test's runtime has one thread, so the watchers log here too.
        let _log = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        );
        studio_db::test_util::isolated("db_pool_standstill", |schema_pool| async move {
            let short = Duration::from_secs(1);
            let hour = Duration::from_secs(3600);
            let connect = schema_pool.connect_options().as_ref().clone();
            let mut studios = Vec::new();
            for (name, served, answers) in [
                ("stuck", Duration::ZERO, true),
                ("young", hour, true),
                ("lending", Duration::ZERO, true),
                ("unanswered", Duration::ZERO, false),
            ] {
                let connect = connect.clone().application_name(name);
                let restart = super::Restart::after(short, served);
                let pool = restart
                    .count(super::pool_options(2))
                    .connect_with(connect.clone())
                    .await?;
                let mut in_transaction = pool.acquire().await?;
                in_transaction.execute("BEGIN").await?;
                in_transaction.execute("SELECT 'a private value'").await?;
                let idle = pool.acquire().await?;
                restart.serving();
                // Nothing listens on port 1.
                let watched = if answers { connect } else { connect.port(1) };
                super::start_with_restart(watched, pool.clone(), restart.clone());
                studios.push((name, restart, pool, in_transaction, Some(idle)));
            }
            // Two looks end the first Studio. Two more show that the others go on.
            for _ in 0..32 {
                tokio::time::sleep(Duration::from_millis(500)).await;
                for (name, _, pool, _, idle) in &mut studios {
                    if *name == "lending" {
                        drop(idle.take());
                        *idle = Some(pool.acquire().await?);
                    }
                }
            }
            for (name, restart, ..) in &studios {
                assert_eq!(restart.is_asked(), *name == "stuck", "{name}");
            }
            Ok(())
        })
        .await?;
        let log = String::from_utf8(captured.0.lock().expect("log buffer").clone())?;
        println!("{log}");
        let reports: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("No database connection was handed out"))
            .collect();
        assert_eq!(reports.len(), 2, "one each for the first two");
        let ended = reports
            .iter()
            .find(|line| line.contains("Studio stops"))
            .expect("the first one ends");
        for part in [
            "size=2",
            "idle=0",
            "max=2",
            "idle in transaction for",
            "waits for Client:ClientRead",
            "statement: SELECT ?",
        ] {
            assert!(ended.contains(part), "{part}: {ended}");
        }
        assert!(reports.iter().any(|line| line.contains("too recently")));
        assert!(!log.contains("private value"), "no values");
        Ok(())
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
