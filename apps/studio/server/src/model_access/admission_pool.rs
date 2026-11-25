//! Model admission's own database connections.
//!
//! Every agent turn reserves, claims and settles its model calls here, and the broker waits
//! at most four seconds for a claim. On the shared pool, a burst of slow reads or a background
//! job that held its connections made every model call fail as "Hosted model broker is
//! unavailable" (Foundry, 2026-11-25: 37 claims answered 503 in 13 minutes). Admission
//! therefore reads and writes on a small pool of its own, authorization checks included. Its
//! queries are short, so a few connections serve every concurrent turn.
use crate::AppState;
use sqlx::PgPool;
use std::sync::{Arc, OnceLock};

/// Connections reserved for model admission, on top of Studio's shared pool.
pub const CONNECTIONS: u32 = 4;

static POOL: OnceLock<PgPool> = OnceLock::new();

/// Remember the admission pool at startup. The first call wins.
pub fn register(pool: PgPool) {
    let _ = POOL.set(pool);
}

/// Studio as model admission runs it: the same configuration and authorization scopes, over
/// the admission pool once one is registered, and over the shared pool before that.
pub(super) fn state(state: &AppState) -> AppState {
    match POOL.get() {
        Some(pool) => over(state, pool),
        None => state.clone(),
    }
}

/// `state` with its reads and authorization checks on `pool`.
pub(super) fn over(state: &AppState, pool: &PgPool) -> AppState {
    AppState {
        pool: pool.clone(),
        config: state.config.clone(),
        authz: Arc::new(state.authz.on_pool(pool.clone())),
    }
}
