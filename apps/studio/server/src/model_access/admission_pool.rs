//! Model admission's own database connections.
//!
//! Every agent turn reserves, claims and settles its model calls here, and the broker waits
//! at most four seconds for a claim. On the shared pool, a burst of slow reads or a background
//! job that held its connections made every model call fail as "Hosted model broker is
//! unavailable" (Foundry, 2026-11-25: 37 claims answered 503 in 13 minutes). Admission
//! therefore reads and writes on a small pool of its own, authorization checks included. Its
//! queries are short, so a few connections serve every concurrent turn.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sqlx::{PgConnection, PgPool};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

/// Connections reserved for model admission, on top of Studio's shared pool.
pub const CONNECTIONS: u32 = 4;

static POOL: OnceLock<PgPool> = OnceLock::new();

/// Remember the admission pool at startup. The first call wins.
pub fn register(pool: PgPool) {
    let _ = POOL.set(pool);
}

/// Studio as model admission runs it: the same configuration and authorization scopes, over
/// the admission pool once one is registered, and over the shared pool before that.
/// Authorization takes a shared lock on the organization ([`share_reads`]).
pub(crate) fn state(state: &AppState) -> AppState {
    match POOL.get() {
        Some(pool) => over(state, pool),
        None => share_reads(state.clone()),
    }
}

/// `state` with its reads and authorization checks on `pool`.
pub(super) fn over(state: &AppState, pool: &PgPool) -> AppState {
    share_reads(AppState {
        pool: pool.clone(),
        config: state.config.clone(),
        authz: Arc::new(state.authz.on_pool(pool.clone())),
    })
}

/// Admission checks the caller, then writes its own budget rows. The check takes `FOR SHARE`
/// on the organization, not `FOR UPDATE`. A revocation still waits until the check commits, so
/// the check stays linearizable. A second admission and an audit insert's foreign-key
/// `FOR KEY SHARE` do not wait. `FOR UPDATE` held every other model call, and every insert into
/// `audit_events`, until that check committed (Foundry, 2026-11-26).
fn share_reads(mut state: AppState) -> AppState {
    state.authz = Arc::new(state.authz.for_callback_reads());
    state
}

/// How long one attempt of a reservation or a policy read waits for any one lock. Every
/// reservation queues on the instance's window for milliseconds, so 5 s is well above a
/// healthy wait. An unbounded wait behind a lock held elsewhere (a migration's
/// `ACCESS EXCLUSIVE`, a stalled transaction) kept the transaction, its admission connection
/// and the organization row it holds past the agent's 30 s callback cutoff, and the turn
/// failed as `model_call_not_started` (local stack, 2026-11-26).
const LOCK_WAIT: &str = "5s";
/// A reservation or policy read whose attempt ran out of [`LOCK_WAIT`] starts again until
/// this much time has passed, so with its last attempt it answers in about 25 s, inside the
/// agent's 30 s cutoff. The native path does not wait out a 503 from `budget.reserve`
/// (`client::waits_for_studio`), so a lock that clears within that time must not fail the
/// call. Each attempt rolls back and releases what it holds, so the organization's other
/// writes are not held up meanwhile.
const RETRY_FOR: Duration = Duration::from_secs(20);
const RETRY_PAUSE: Duration = Duration::from_millis(250);

/// Bound every lock wait of the transaction on `conn` to [`LOCK_WAIT`].
pub(super) async fn bound_waits(conn: &mut PgConnection) -> AppResult<()> {
    sqlx::query(&format!("SET LOCAL lock_timeout = '{LOCK_WAIT}'"))
        .execute(conn)
        .await?;
    Ok(())
}

/// Run one admission step whose transaction uses [`bound_waits`], again while its lock waits
/// run out, for at most [`RETRY_FOR`]. A wait that still runs out, or a deadlock, is a 503:
/// the hosted broker path waits that out and reserves again
/// (`model_broker::studio_unavailable`), as it does while Studio restarts.
pub(super) async fn when_unlocked<T, F, Fut>(mut attempt: F) -> AppResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = AppResult<T>>,
{
    let started = Instant::now();
    loop {
        match attempt().await {
            Err(error) if lock_wait(&error) == Some("55P03") && started.elapsed() < RETRY_FOR => {
                tokio::time::sleep(RETRY_PAUSE).await;
            }
            Err(error) if lock_wait(&error).is_some() => {
                tracing::warn!(%error, waited_ms = started.elapsed().as_millis() as u64, "hosted model admission waited too long for a lock");
                return Err(AppError::Unavailable(BUSY.into()));
            }
            other => return other,
        }
    }
}

/// The SQLSTATE of a lock wait that ran out (`55P03`) or a deadlock (`40P01`).
fn lock_wait(error: &AppError) -> Option<&'static str> {
    match error {
        AppError::Database(sqlx::Error::Database(db)) => match db.code().as_deref() {
            Some("55P03") => Some("55P03"),
            Some("40P01") => Some("40P01"),
            _ => None,
        },
        _ => None,
    }
}
const BUSY: &str = "Hamster is busy and did not start the model call. Try again in a few seconds.";
