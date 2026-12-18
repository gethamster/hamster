//! Background jobs that hold the database for long: a lock that makes one Studio run a job
//! at a time, and a connection a job keeps for its whole life, both outside Studio's pool.
//!
//! A pass of such a job waits on agents, sandboxes or the network. Holding a pooled
//! connection, or a transaction, through that pass took Studio's pool from the requests that
//! needed it: on Foundry, 2026-11-25, the MCP Events sweep sat idle in its advisory-lock
//! transaction for 10-47 s at a time while model admission waited for a connection and
//! answered 503.
use crate::error::AppResult;
use sqlx::{Connection, PgConnection, PgPool};

/// A connection of its own, with the pool's settings and `name` as its `application_name`,
/// so it shows apart from the pool in `pg_stat_activity`.
pub async fn dedicated(pool: &PgPool, name: &str) -> AppResult<PgConnection> {
    let options = pool
        .connect_options()
        .as_ref()
        .clone()
        .application_name(name);
    Ok(PgConnection::connect_with(&options).await?)
}

/// The session advisory lock on `key`, held on its own connection until
/// [`Exclusive::release`] or until it is dropped, which closes the connection and so ends the
/// lock. It holds no transaction, so the job does its reads and writes on the pool in short
/// transactions of their own.
///
/// It takes the same lock as `pg_try_advisory_xact_lock(hashtextextended(key,0))`, so a
/// Studio that still takes the transaction lock excludes this one while a release replaces it.
pub struct Exclusive(PgConnection);

/// The longest [`Exclusive::take`] waits. Above a holder's worst case: one Slack call with
/// its 429 retries takes up to about two minutes.
pub const TAKE_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

impl Exclusive {
    /// The lock, or `None` when another Studio holds it: that one runs the job this pass.
    pub async fn try_take(pool: &PgPool, key: &str) -> AppResult<Option<Self>> {
        let mut connection = dedicated(pool, "studio-lock").await?;
        let owner: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1,0))")
            .bind(key)
            .fetch_one(&mut connection)
            .await?;
        if !owner {
            connection.close().await?;
            return Ok(None);
        }
        Ok(Some(Self(connection)))
    }

    /// The lock, waiting while another Studio holds it, for at most [`TAKE_WAIT`]; then an
    /// error, so a holder whose host vanished without closing its socket (its session lives
    /// until TCP keepalive ends it) cannot stall the caller for hours. Dropping the future
    /// while it waits closes the connection; its backend leaves once it gets the lock.
    pub async fn take(pool: &PgPool, key: &str) -> AppResult<Self> {
        let mut connection = dedicated(pool, "studio-lock").await?;
        sqlx::query(&format!("SET lock_timeout = '{}s'", TAKE_WAIT.as_secs()))
            .execute(&mut connection)
            .await?;
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1,0))")
            .bind(key)
            .execute(&mut connection)
            .await?;
        Ok(Self(connection))
    }

    /// End the lock. Closing the session releases every lock it holds.
    pub async fn release(self) -> AppResult<()> {
        Ok(self.0.close().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_one_holder_without_a_pooled_transaction() -> anyhow::Result<()> {
        studio_db::test_util::isolated("db_lock", exercise).await
    }

    /// Whether a Studio that takes the transaction-scoped lock gets `key` now.
    async fn xact_lock_free(pool: &PgPool, key: &str) -> anyhow::Result<bool> {
        let mut tx = pool.begin().await?;
        let free = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))")
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(free)
    }

    async fn exercise(pool: PgPool) -> anyhow::Result<()> {
        // Advisory locks are database-wide, so the key is this run's own.
        let key = format!("studio.db-lock-test:{}", uuid::Uuid::new_v4());
        let held = Exclusive::try_take(&pool, &key)
            .await?
            .expect("nobody holds the lock yet");
        assert!(Exclusive::try_take(&pool, &key).await?.is_none());
        assert!(
            !xact_lock_free(&pool, &key).await?,
            "an older Studio is excluded"
        );
        // The holder is a session of its own, outside any transaction.
        let in_transaction: Option<bool> = sqlx::query_scalar(
            "SELECT bool_or(a.xact_start IS NOT NULL) FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid \
             WHERE l.locktype='advisory' AND a.application_name='studio-lock' AND l.granted",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            in_transaction,
            Some(false),
            "one holder, outside a transaction"
        );
        held.release().await?;
        assert!(xact_lock_free(&pool, &key).await?);
        // A holder dropped without release, as by a cancelled pass, ends its lock too.
        drop(
            Exclusive::try_take(&pool, &key)
                .await?
                .expect("released above"),
        );
        let mut freed = false;
        for _ in 0..50 {
            if xact_lock_free(&pool, &key).await? {
                freed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(freed, "a dropped holder releases its lock");
        Ok(())
    }
}
