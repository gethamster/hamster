//! What a request that could not get a database connection tells operators: how full the
//! pool was, inside the request's `http` span, which names the route.
use std::sync::OnceLock;

static POOL: OnceLock<sqlx::PgPool> = OnceLock::new();

/// Remember the server's pool, so a pool timeout can report its state. The first call wins.
pub fn register(pool: &sqlx::PgPool) {
    let _ = POOL.set(pool.clone());
}

/// Log that a connection could not be acquired in time, with the pool's size and idle count.
pub fn log_timed_out() {
    match POOL.get() {
        Some(pool) => tracing::error!(
            size = pool.size(),
            idle = pool.num_idle(),
            max = pool.options().get_max_connections(),
            "No database connection was free in time"
        ),
        None => tracing::error!("No database connection was free in time"),
    }
}
