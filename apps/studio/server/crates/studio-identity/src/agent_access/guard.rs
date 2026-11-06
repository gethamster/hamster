//! Revocation ordering for agent calls, across Studio replicas.
//!
//! A running call holds its grant's shared advisory lock. Revoke and reconnect commit first,
//! so no new call is admitted, then take the exclusive lock to wait for admitted calls.
//! Nothing takes the exclusive lock before it commits, so a call never needs to queue behind
//! one: all running calls on a grant in this process share one PostgreSQL session.
use super::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

/// Dedicated sessions per process for grants with running calls. One grant uses one session
/// however many calls it runs, so one busy agent cannot take the capacity of the others.
const SHARED_SESSIONS: usize = 8;
/// Dedicated sessions per process for revocations that wait for running calls.
const EXCLUSIVE_SESSIONS: usize = 4;
/// A shared lock waits only for a drain, which ends within `REVOKE_DRAIN`.
const SHARED_WAIT: &str = "30s";
/// Under the load balancer's 30s backend timeout, so a slow drain never fails the request.
const REVOKE_DRAIN: &str = "10s";

/// A dedicated connection keeps grant locks out of the workspace pool.
struct Session {
    connection: sqlx::PgConnection,
    _permit: OwnedSemaphorePermit,
}

/// A grant's shared lock in this process, held while any of its calls runs.
#[derive(Default)]
struct Hold(OnceCell<Session>);

/// Hold through one admitted capability call, not through a background Run.
pub struct OperationGuard(Arc<Hold>);
impl OperationGuard {
    /// End this call. The last running call on the grant closes the shared session.
    pub async fn commit(self) -> AppResult<()> {
        use sqlx::Connection;
        if let Some(session) = Arc::into_inner(self.0).and_then(|hold| hold.0.into_inner()) {
            session.connection.close().await?;
        }
        Ok(())
    }
}

/// Admit one call on the grant. The caller then re-reads the grant with `active_grant`: a
/// revocation that committed first refuses it, even when it joined a running call's lock.
pub async fn operation_guard(state: &AppState, id: Uuid) -> AppResult<OperationGuard> {
    static HOLDS: OnceLock<Mutex<HashMap<Uuid, Weak<Hold>>>> = OnceLock::new();
    let hold = {
        let mut holds = HOLDS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match holds.get(&id).and_then(Weak::upgrade) {
            Some(hold) => hold,
            None => {
                holds.retain(|_, hold| hold.strong_count() > 0);
                let hold = Arc::new(Hold::default());
                holds.insert(id, Arc::downgrade(&hold));
                hold
            }
        }
    };
    hold.0
        .get_or_try_init(|| lock(state, id, true, SHARED_WAIT))
        .await?;
    Ok(OperationGuard(hold))
}

/// Wait for calls admitted before a committed revocation. A long-running call must not
/// block the revocation itself: it is already in effect for every new call.
pub(super) async fn drain_revoked(state: &AppState, id: Uuid) {
    let drained = async {
        use sqlx::Connection;
        lock(state, id, false, REVOKE_DRAIN)
            .await?
            .connection
            .close()
            .await
            .map_err(AppError::from)
    };
    if let Err(error) = drained.await {
        tracing::warn!(connection = %id, %error, "revoked agent connection still has calls in flight");
    }
}

async fn lock(state: &AppState, id: Uuid, shared: bool, timeout: &str) -> AppResult<Session> {
    use sqlx::Connection;
    static SHARED: OnceLock<Arc<Semaphore>> = OnceLock::new();
    static EXCLUSIVE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let (slots, size) = if shared {
        (&SHARED, SHARED_SESSIONS)
    } else {
        (&EXCLUSIVE, EXCLUSIVE_SESSIONS)
    };
    let permit = slots
        .get_or_init(|| Arc::new(Semaphore::new(size)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            AppError::Unavailable("Agent operations are busy. Try again shortly.".into())
        })?;
    let mut connection = sqlx::PgConnection::connect_with(&state.pool.connect_options()).await?;
    sqlx::query("SELECT set_config('statement_timeout',$1,false)")
        .bind(timeout)
        .execute(&mut connection)
        .await?;
    let query = if shared {
        "SELECT pg_advisory_lock_shared($1)"
    } else {
        "SELECT pg_advisory_lock($1)"
    };
    sqlx::query(query)
        .bind(grant_key(id))
        .execute(&mut connection)
        .await?;
    Ok(Session {
        connection,
        _permit: permit,
    })
}

fn grant_key(id: Uuid) -> i64 {
    i64::from_be_bytes(id.as_bytes()[..8].try_into().expect("UUID prefix")) ^ 0x4167656e74477261
}
