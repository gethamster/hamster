//! The lock one message is sent under, and the one database connection its send uses.
//!
//! A send holds its conversation's lock while it reaches the agent, so it holds a connection
//! for that long. Taking a second one from the same pool meanwhile can wait for itself: with
//! as many sends at once as the pool has connections, each holds one and none is left. So
//! everything a send does under its lock runs on [`SendLock::connection`].
use crate::error::AppResult;
use sqlx::{
    Executor as _, PgConnection, PgPool, Postgres, TransactionManager as _,
    pool::{MaybePoolConnection, PoolConnection},
    postgres::PgTransactionManager,
};
use uuid::Uuid;

/// A conversation's send lock, held until [`release`](Self::release) or until it is dropped,
/// which also undoes what was written since the last [`renew`](Self::renew).
pub(crate) struct SendLock {
    connection: PoolConnection<Postgres>,
    key: String,
    /// Whether the connection is in a transaction that holds all there is to hold, so ending
    /// that transaction lets everything go. Otherwise the session may hold the lock itself.
    settled: bool,
}

impl SendLock {
    pub(crate) async fn take(pool: &PgPool, conversation: Uuid) -> AppResult<Self> {
        let mut lock = Self {
            connection: pool.acquire().await?,
            key: format!("agent-send:{conversation}"),
            settled: false,
        };
        PgTransactionManager::begin(&mut lock.connection, None).await?;
        lock.settled = true;
        let free: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))")
                .bind(&lock.key)
                .fetch_one(&mut *lock.connection)
                .await?;
        if !free {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                .bind(&lock.key)
                .execute(&mut *lock.connection)
                .await?;
            // `now()` is when the transaction began. Access is read after the wait, so a grant
            // that expired during it must not count.
            lock.renew().await?;
        }
        Ok(lock)
    }

    pub(crate) fn connection(&mut self) -> &mut PgConnection {
        &mut self.connection
    }

    /// Commits what was written and goes on in a new transaction, without letting the lock go.
    /// Call it after a write and before the agent is reached: the agent's own calls must see
    /// the write, and no row may stay locked for as long as the agent takes.
    ///
    /// The session holds the lock while no transaction does. All of it is one request, but a
    /// commit that is refused ends that request with the session still holding the lock. A
    /// second request to free it could be dropped before it is sent, and the pool would keep
    /// the connection with the lock on it. So unless this ends well, the connection is closed
    /// with the send, and the lock goes with it. After an error the send must end.
    pub(crate) async fn renew(&mut self) -> AppResult<()> {
        // The key holds only a UUID.
        let key = format!("hashtextextended('{}',0)", self.key);
        let turn = format!(
            "SELECT pg_advisory_lock({key}); COMMIT; BEGIN; \
             SELECT pg_advisory_xact_lock({key}); SELECT pg_advisory_unlock({key})"
        );
        self.settled = false;
        self.connection().execute(turn.as_str()).await?;
        self.settled = true;
        Ok(())
    }

    /// Commits what was written and lets the lock and the connection go.
    pub(crate) async fn release(mut self) -> AppResult<()> {
        Ok(PgTransactionManager::commit(&mut self.connection).await?)
    }
}

impl Drop for SendLock {
    fn drop(&mut self) {
        if self.settled {
            // Nothing is left to undo after a release.
            PgTransactionManager::start_rollback(&mut self.connection);
        } else {
            self.connection.close_on_drop();
        }
    }
}

/// Where code that a send shares with readers finds its connection: a reader takes one from the
/// pool for each statement, so it holds none while it waits for the agent.
pub(crate) enum Database<'a> {
    Pool(&'a PgPool),
    Send(&'a mut SendLock),
}

impl Database<'_> {
    pub(crate) async fn connection(
        &mut self,
    ) -> Result<MaybePoolConnection<'_, Postgres>, sqlx::Error> {
        Ok(match self {
            Self::Pool(pool) => MaybePoolConnection::PoolConnection(pool.acquire().await?),
            Self::Send(lock) => MaybePoolConnection::Connection(lock.connection()),
        })
    }

    /// [`SendLock::renew`]; a reader's statements are already committed.
    pub(crate) async fn renew(&mut self) -> AppResult<()> {
        match self {
            Self::Pool(_) => Ok(()),
            Self::Send(lock) => lock.renew().await,
        }
    }
}
