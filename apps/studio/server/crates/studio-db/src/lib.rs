//! Studio's PostgreSQL schema (ADR 0008).
//!
//! Fresh installations use the canonical baseline. Existing installations retain the original
//! SQLx receipts and apply missing migrations. Production verifies instead of
//! migrating on startup; `studio migrate` is the explicit deploy step.

use std::borrow::Cow;
use std::str::FromStr;

use sqlx::migrate::{MigrateError, Migrator};
use sqlx::{Connection, PgConnection, PgPool};

mod revisions;

#[cfg(feature = "test-util")]
pub mod test_util;

/// Every Studio migration, embedded at build time.
pub static MIGRATOR: Migrator = sqlx::migrate!();

static LEGACY_MIGRATOR: Migrator = sqlx::migrate!("./legacy_migrations");
const LEGACY_LAST_VERSION: i64 = 52;
static HOSTED_MIGRATOR: Migrator = sqlx::migrate!("./hosted_migrations");
const HOSTED_LAST_VERSION: i64 = 53;

type Applied = (i64, bool, Vec<u8>);

/// The smallest timestamp version (`YYYYMMDDHHMMSS`). New migrations are named by their UTC
/// creation time, so a branch merged late can carry a version below this build's newest.
const FIRST_TIMESTAMP_VERSION: i64 = 10_000_000_000_000;

/// Bounds how long a migration waits for a table lock before failing instead of queueing
/// behind live traffic.
const MIGRATION_LOCK_TIMEOUT: &str = "10s";

#[derive(Debug, thiserror::Error)]
pub enum Error {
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
///
/// A database a newer Studio already migrated is accepted when this build has nothing of
/// its own to apply: a rolled-back installation then starts its previous Studio over the
/// newer, additive schema, as verify mode does. This build never migrates under a schema
/// it does not know, so it refuses when it has migrations pending as well.
pub async fn migrate(pool: &PgPool) -> Result<(), Error> {
    let history = applied(pool).await?;
    let migrator = migrator(&history)?;
    let ahead = validate(&history, &migrator, Newer::Accepted)?;
    if !ahead.is_empty() {
        let pending = unapplied(&history, &migrator);
        if pending.is_empty() {
            tracing::warn!(
                versions = ?ahead,
                "The database has migrations newer than this build; a newer Studio applied them"
            );
            return Ok(());
        }
        validate(&history, &migrator, Newer::Refused)?;
    }
    let mut conn = pool.acquire().await?;
    // A cancelled migration must not return a connection with an advisory lock or a
    // partially executed transaction to the pool.
    conn.close_on_drop();
    sqlx::query(&format!("SET lock_timeout = '{MIGRATION_LOCK_TIMEOUT}'"))
        .execute(&mut *conn)
        .await?;
    // `run_direct` keeps the future `Send` for callers inside `tokio::spawn`; `run` with an
    // `Acquire` borrow does not.
    let result = migrator.run_direct(&mut *conn).await;
    if let Err(error) = result {
        // SQLx returns early on failure while holding its session advisory lock. Closing
        // this connection releases the lock before another attempt uses the pool.
        conn.close().await?;
        return Err(error.into());
    }
    sqlx::query("RESET lock_timeout")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Versions embedded in this build that the database has not applied.
pub async fn pending(pool: &PgPool) -> Result<Vec<i64>, Error> {
    pending_with(pool, Newer::Refused).await
}

async fn pending_with(pool: &PgPool, newer: Newer) -> Result<Vec<i64>, Error> {
    let applied = applied(pool).await?;
    let migrator = migrator(&applied)?;
    let ahead = validate(&applied, &migrator, newer)?;
    if !ahead.is_empty() {
        tracing::warn!(
            versions = ?ahead,
            "The database has migrations newer than this build; a newer Studio applied them"
        );
    }
    Ok(unapplied(&applied, &migrator))
}

/// This build's migrations the database has not applied.
fn unapplied(applied: &[Applied], migrator: &Migrator) -> Vec<i64> {
    migrator
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .map(|migration| migration.version)
        .filter(|version| !applied.iter().any(|row| row.0 == *version))
        .collect()
}

/// Brings the schema to this build according to `mode`.
pub async fn prepare(pool: &PgPool, mode: MigrateMode) -> Result<(), Error> {
    match mode {
        MigrateMode::Auto => migrate(pool).await,
        // A release migrates the database before it replaces Studio, and holds when a
        // later step fails. The Studio it has not replaced yet must still be able to
        // restart: a schema change keeps the previous release working, so migrations
        // this build does not know are accepted here. `migrate` never applies under them.
        MigrateMode::Verify => {
            let pending = pending_with(pool, Newer::Accepted).await?;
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

async fn applied(pool: &PgPool) -> Result<Vec<Applied>, Error> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !exists {
        return Ok(Vec::new());
    }
    let versions =
        sqlx::query_as("SELECT version,success,checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await?;
    Ok(versions)
}

fn migrator(applied: &[Applied]) -> Result<Migrator, Error> {
    let checksum = applied
        .iter()
        .find(|row| row.0 == 1)
        .map(|row| row.2.as_slice());
    // The deployed hosted history shares versions 1 and 2 with the original
    // local history. Its unchanged version-3 receipt identifies the distinct chain.
    let hosted = applied.iter().any(|(version, _, checksum)| {
        *version == 3
            && HOSTED_MIGRATOR
                .iter()
                .find(|migration| migration.version == 3)
                .is_some_and(|migration| {
                    revisions::accepts("hosted_migrations", migration, checksum)
                })
    });
    let prefix = match checksum {
        None => &MIGRATOR,
        Some(_) if hosted => &HOSTED_MIGRATOR,
        Some(checksum) => [
            (&MIGRATOR, "migrations"),
            (&LEGACY_MIGRATOR, "legacy_migrations"),
        ]
        .into_iter()
        .find(|(candidate, history)| {
            candidate
                .iter()
                .next()
                .is_some_and(|first| revisions::accepts(history, first, checksum))
        })
        .map(|(candidate, _)| candidate)
        .ok_or(MigrateError::VersionMismatch(1))?,
    };
    let mut migrations: Vec<_> = prefix.iter().cloned().collect();
    if !std::ptr::eq(prefix, &MIGRATOR) {
        // Only the historical prefix differs. New migrations have one common source
        // and use versions above both released histories.
        migrations.extend(
            MIGRATOR
                .iter()
                .filter(|m| {
                    m.version
                        > if hosted {
                            HOSTED_LAST_VERSION
                        } else {
                            LEGACY_LAST_VERSION
                        }
                        && !prefix.iter().any(|existing| existing.version == m.version)
                })
                .cloned(),
        );
    }
    migrations.sort_by_key(|migration| migration.version);
    for migration in &mut migrations {
        let history = if std::ptr::eq(prefix, &MIGRATOR)
            || migration.version
                > if hosted {
                    HOSTED_LAST_VERSION
                } else {
                    LEGACY_LAST_VERSION
                } {
            "migrations"
        } else if hosted {
            "hosted_migrations"
        } else {
            "legacy_migrations"
        };
        if let Some((_, _, checksum)) = applied.iter().find(|row| row.0 == migration.version)
            && revisions::accepts(history, migration, checksum)
        {
            migration.checksum = Cow::Owned(checksum.clone());
        }
    }
    Ok(Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    })
}

/// What [`validate`] does with applied migrations above this build's newest version.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Newer {
    /// This build is about to change the schema, so it must know all of it.
    Refused,
    /// This build only reads the schema a newer build left.
    Accepted,
}

/// Checks the applied history against this build. Returns the applied versions a newer
/// build added, which [`Newer::Accepted`] lets through unchecked: those above this build's
/// newest, and timestamp versions this build does not have (a newer build's migration whose
/// branch merged late, so its timestamp is older than this build's newest).
fn validate(applied: &[Applied], migrator: &Migrator, newer: Newer) -> Result<Vec<i64>, Error> {
    let newest = migrator
        .iter()
        .map(|migration| migration.version)
        .max()
        .unwrap_or(0);
    let known = |version: i64| {
        migrator
            .iter()
            .any(|migration| migration.version == version)
    };
    let mut ahead = Vec::new();
    for (version, success, checksum) in applied {
        if newer == Newer::Accepted
            && (*version > newest || (*version >= FIRST_TIMESTAMP_VERSION && !known(*version)))
        {
            ahead.push(*version);
            continue;
        }
        if !success {
            return Err(MigrateError::Dirty(*version).into());
        }
        let migration = migrator
            .iter()
            .find(|migration| migration.version == *version)
            .ok_or(MigrateError::VersionMissing(*version))?;
        if migration.checksum.as_ref() != checksum {
            return Err(MigrateError::VersionMismatch(*version).into());
        }
    }
    Ok(ahead)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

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

    #[test]
    fn existing_installations_receive_every_post_baseline_change() {
        let versions: BTreeSet<_> = LEGACY_MIGRATOR.iter().map(|m| m.version).collect();
        assert_eq!(versions.len(), LEGACY_MIGRATOR.iter().len());
        for current in MIGRATOR
            .iter()
            .filter(|m| m.version <= 7 && ![1, 4].contains(&m.version))
        {
            let legacy = LEGACY_MIGRATOR
                .iter()
                .find(|m| m.version == current.version + 45)
                .expect("every common migration must also extend the historical chain");
            assert_eq!(
                legacy.sql, current.sql,
                "different SQL for migration {}",
                current.version
            );
            assert_eq!(legacy.checksum, current.checksum);
        }
    }

    #[test]
    fn known_previous_baseline_receipt_remains_valid_without_rewriting_history() {
        let row = include_str!("../migration_revisions.csv")
            .lines()
            .find(|line| line.starts_with("migrations/0001_baseline.sql,"))
            .unwrap();
        let previous = row.split(',').nth(1).unwrap();
        let checksum: Vec<_> = previous
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        let history = vec![(1, true, checksum.clone())];
        let selected = migrator(&history).unwrap();
        validate(&history, &selected, Newer::Refused).unwrap();
        assert_eq!(selected.iter().next().unwrap().checksum.as_ref(), checksum);
        assert!(selected.iter().any(|migration| migration.version == 64));
        let unknown = vec![(1, true, vec![0; 48])];
        assert!(matches!(
            migrator(&unknown),
            Err(Error::Migrate(MigrateError::VersionMismatch(1)))
        ));
    }

    /// A held release has migrated the database and not yet replaced Studio. The old
    /// build may restart in verify mode, and may never migrate under the newer schema.
    #[test]
    fn verify_accepts_migrations_newer_than_this_build_and_migrate_does_not() {
        let mut history: Vec<Applied> = MIGRATOR
            .iter()
            .map(|migration| (migration.version, true, migration.checksum.to_vec()))
            .collect();
        let selected = migrator(&history).unwrap();
        let newest = history.iter().map(|row| row.0).max().unwrap();
        // The newer build's migrations, one of them still running.
        history.push((newest + 1, true, vec![1; 48]));
        history.push((newest + 2, false, vec![2; 48]));
        assert_eq!(
            validate(&history, &selected, Newer::Accepted).unwrap(),
            [newest + 1, newest + 2]
        );
        assert!(matches!(
            validate(&history, &selected, Newer::Refused),
            Err(Error::Migrate(MigrateError::VersionMissing(version))) if version == newest + 1
        ));

        // History this build does know is still checked in both modes.
        let mut changed = history.clone();
        changed[1].2 = vec![0; 48];
        assert!(matches!(
            validate(&changed, &selected, Newer::Accepted),
            Err(Error::Migrate(MigrateError::VersionMismatch(_)))
        ));
    }

    /// A newer build can apply a timestamped migration whose branch merged late, so its
    /// version sits below this build's newest. Verify mode still lets this build restart.
    #[test]
    fn verify_accepts_a_late_timestamped_migration_from_a_newer_build() {
        // This build's newest migration is timestamped.
        let mut migrations: Vec<_> = MIGRATOR.iter().cloned().collect();
        let mut newest = migrations.last().unwrap().clone();
        newest.version = 20_261_202_000_000;
        migrations.push(newest);
        let build = Migrator {
            migrations: Cow::Owned(migrations),
            ..Migrator::DEFAULT
        };
        let mut history: Vec<Applied> = build
            .iter()
            .map(|migration| (migration.version, true, migration.checksum.to_vec()))
            .collect();
        // A newer build applied a migration created before this build's newest.
        let late = 20_261_201_093_000;
        history.push((late, true, vec![1; 48]));
        assert_eq!(validate(&history, &build, Newer::Accepted).unwrap(), [late]);
        assert!(matches!(
            validate(&history, &build, Newer::Refused),
            Err(Error::Migrate(MigrateError::VersionMissing(version))) if version == late
        ));
        // An unknown hand-numbered version is still refused: no build adds one any more.
        history.push((9_999, true, vec![2; 48]));
        assert!(matches!(
            validate(&history, &build, Newer::Accepted),
            Err(Error::Migrate(MigrateError::VersionMissing(9_999)))
        ));
    }

    /// A rolled-back installation starts its previous Studio over the schema the newer
    /// Studio migrated; a build with its own migrations pending still refuses to migrate
    /// under it.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_migrate_starts_over_a_newer_schema_and_never_migrates_under_it() {
        test_util::isolated("newer_schema", |pool| async move {
            let newest: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
                .fetch_one(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES($1,'newer studio',true,'\\x01',0)",
            )
            .bind(newest + 1)
            .execute(&pool)
            .await?;
            migrate(&pool).await?;
            // With one of its own migrations not yet applied, it refuses.
            sqlx::query("DELETE FROM _sqlx_migrations WHERE version=$1")
                .bind(newest)
                .execute(&pool)
                .await?;
            assert!(matches!(
                migrate(&pool).await,
                Err(Error::Migrate(MigrateError::VersionMissing(version))) if version == newest + 1
            ));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reset_refuses_remote_hosts_and_unconfirmed_names() {
        let remote = reset_local("postgres://u:p@db.example.com/studio", "studio").await;
        assert!(matches!(remote, Err(Error::NotLocal(host)) if host == "db.example.com"));
        let unconfirmed = reset_local("postgres://u:p@127.0.0.1/studio", "other").await;
        assert!(matches!(unconfirmed, Err(Error::Unconfirmed { .. })));
    }
}
