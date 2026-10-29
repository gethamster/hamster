//! Studio's PostgreSQL schema (ADR 0008).
//!
//! `migrations/0001_baseline.sql` is the frozen squash of the original chain; every later
//! change is an additive, immutable migration. Production verifies instead of migrating on
//! startup; `studio migrate` is the explicit deploy step.

use std::collections::BTreeSet;
use std::str::FromStr;

use sqlx::migrate::{MigrateError, Migrator};
use sqlx::{Connection, PgConnection, PgPool};

#[cfg(feature = "test-util")]
pub mod test_util;

/// Every Studio migration, embedded at build time.
pub static MIGRATOR: Migrator = sqlx::migrate!();

/// Bounds how long a migration waits for a table lock before failing instead of queueing
/// behind live traffic.
const MIGRATION_LOCK_TIMEOUT: &str = "10s";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "database has migrations {0:?} that predate the Studio baseline; reset it with `studio db reset`"
    )]
    PredatesBaseline(Vec<i64>),
    #[error("database has pending migrations {0:?}; run `studio migrate` before starting")]
    Pending(Vec<i64>),
    #[error("STUDIO_MIGRATE must be `auto` or `verify`, not `{0}`")]
    InvalidMode(String),
    #[error("refusing to reset non-local database host `{0}`")]
    NotLocal(String),
    #[error("reset confirmation `{given}` does not match database `{expected}`")]
    Unconfirmed { expected: String, given: String },
    #[error(transparent)]
    Migrate(#[from] MigrateError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// What the server does with the schema at startup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MigrateMode {
    /// Apply pending migrations (local development).
    #[default]
    Auto,
    /// Refuse to start while migrations are pending (deployments run `studio migrate`).
    Verify,
}

impl FromStr for MigrateMode {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        match value {
            "auto" => Ok(Self::Auto),
            "verify" => Ok(Self::Verify),
            other => Err(Error::InvalidMode(other.to_owned())),
        }
    }
}

/// Applies pending migrations under a bounded lock timeout.
pub async fn migrate(pool: &PgPool) -> Result<(), Error> {
    reject_predating(pool).await?;
    let mut conn = pool.acquire().await?;
    sqlx::query(&format!("SET lock_timeout = '{MIGRATION_LOCK_TIMEOUT}'"))
        .execute(&mut *conn)
        .await?;
    // `run_direct` keeps the future `Send` for callers inside `tokio::spawn`; `run` with an
    // `Acquire` borrow does not.
    let result = MIGRATOR.run_direct(&mut *conn).await;
    sqlx::query("RESET lock_timeout")
        .execute(&mut *conn)
        .await?;
    Ok(result?)
}

/// Versions embedded in this build that the database has not applied.
pub async fn pending(pool: &PgPool) -> Result<Vec<i64>, Error> {
    let applied = applied(pool).await?;
    Ok(MIGRATOR
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .map(|migration| migration.version)
        .filter(|version| !applied.contains(version))
        .collect())
}

/// Brings the schema to this build according to `mode`.
pub async fn prepare(pool: &PgPool, mode: MigrateMode) -> Result<(), Error> {
    match mode {
        MigrateMode::Auto => migrate(pool).await,
        MigrateMode::Verify => {
            reject_predating(pool).await?;
            let pending = pending(pool).await?;
            if pending.is_empty() {
                Ok(())
            } else {
                Err(Error::Pending(pending))
            }
        }
    }
}

/// Drops and recreates the `public` schema of a loopback database, then migrates it.
///
/// `confirm` must name the database, so a reset is never implied by a stray command.
pub async fn reset_local(database_url: &str, confirm: &str) -> Result<(), Error> {
    let options = sqlx::postgres::PgConnectOptions::from_str(database_url)?;
    let host = options.get_host().to_owned();
    if !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") && !host.starts_with('/') {
        return Err(Error::NotLocal(host));
    }
    let expected = options.get_database().unwrap_or_default().to_owned();
    if expected.is_empty() || expected != confirm {
        return Err(Error::Unconfirmed {
            expected,
            given: confirm.to_owned(),
        });
    }
    let mut conn = PgConnection::connect_with(&options).await?;
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public;")
        .execute(&mut conn)
        .await?;
    conn.close().await?;
    let pool = PgPool::connect_with(options).await?;
    let result = migrate(&pool).await;
    pool.close().await;
    result
}

async fn applied(pool: &PgPool) -> Result<BTreeSet<i64>, Error> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !exists {
        return Ok(BTreeSet::new());
    }
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(pool)
            .await?;
    Ok(versions.into_iter().collect())
}

async fn reject_predating(pool: &PgPool) -> Result<(), Error> {
    let known: BTreeSet<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
    let unknown: Vec<i64> = applied(pool)
        .await?
        .into_iter()
        .filter(|version| !known.contains(version))
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        tracing::error!(?unknown, "database predates the Studio baseline");
        Err(Error::PredatesBaseline(unknown))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modes() {
        assert_eq!("auto".parse::<MigrateMode>().ok(), Some(MigrateMode::Auto));
        assert_eq!(
            "verify".parse::<MigrateMode>().ok(),
            Some(MigrateMode::Verify)
        );
        assert!(matches!(
            "apply".parse::<MigrateMode>(),
            Err(Error::InvalidMode(value)) if value == "apply"
        ));
    }

    #[test]
    fn baseline_is_first_and_versions_are_unique() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
        assert_eq!(
            versions.first(),
            Some(&1),
            "the baseline must stay version 1"
        );
        let unique: BTreeSet<i64> = versions.iter().copied().collect();
        assert_eq!(
            unique.len(),
            versions.len(),
            "duplicate migration versions: {versions:?}"
        );
    }

    #[tokio::test]
    async fn reset_refuses_remote_hosts_and_unconfirmed_names() {
        let remote = reset_local("postgres://u:p@db.example.com/studio", "studio").await;
        assert!(matches!(remote, Err(Error::NotLocal(host)) if host == "db.example.com"));
        let unconfirmed = reset_local("postgres://u:p@127.0.0.1/studio", "other").await;
        assert!(matches!(unconfirmed, Err(Error::Unconfirmed { .. })));
    }
}
