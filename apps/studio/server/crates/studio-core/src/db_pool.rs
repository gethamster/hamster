//! What a request that could not get a database connection tells operators: how full the
//! pool was, inside the request's `http` span, which names the route. It also asks Studio's
//! watcher who holds the connections, and names the part of Studio each one was taken by.
use std::{
    future::Future,
    sync::{Arc, OnceLock},
};
use tokio::sync::Notify;

static POOL: OnceLock<sqlx::PgPool> = OnceLock::new();
static SHORTAGE: Notify = Notify::const_new();

tokio::task_local! {
    static PART: Arc<str>;
}

/// Remember the server's pool, so a pool timeout can report its state. The first call wins.
pub fn register(pool: &sqlx::PgPool) {
    let _ = POOL.set(pool.clone());
}

/// Log that a connection could not be acquired in time, with the pool's size and idle count,
/// and wake whoever waits on [`shortage`].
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
    SHORTAGE.notify_one();
}

/// Completes after a request could not get a connection.
pub async fn shortage() {
    SHORTAGE.notified().await;
}

/// Runs `work` as `name`, the part of Studio its database connections are held by. A task it
/// spawns is not included.
pub fn part<F: Future>(name: impl Into<Arc<str>>, work: F) -> impl Future<Output = F::Output> {
    PART.scope(name.into(), work)
}

/// Starts `work` as a task of its own that runs as `name`, as [`part`] does. Long-running tasks
/// that use the database start with this, so a report names who holds each connection.
pub fn spawn<F>(name: impl Into<Arc<str>>, work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future<Output: Send + 'static> + Send + 'static,
{
    // Converted first, so that the task does not keep the type of `name`.
    let name: Arc<str> = name.into();
    tokio::spawn(part(name, work))
}

/// The part of Studio running now: the one [`part`] names, else the current span's.
pub fn current_part() -> Arc<str> {
    PART.try_with(Arc::clone).unwrap_or_else(|_| {
        tracing::Span::current().metadata().map_or_else(
            || "unnamed task".into(),
            |span| format!("{} in {}", span.name(), span.target()).into(),
        )
    })
}

/// A request's part: its method and path, with every segment that may name a person or a
/// record left out.
pub fn request_part(method: &str, path: &str) -> String {
    let route: Vec<&str> = path
        .split('/')
        .skip(1)
        .take(8)
        .map(|segment| {
            let plain = segment.len() <= 32
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || matches!(byte, b'-' | b'_'));
            if plain { segment } else { ":id" }
        })
        .collect();
    format!("{method} /{}", route.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_part_leaves_out_ids_and_names() {
        assert_eq!(
            request_part(
                "GET",
                "/api/orgs/6f0c2b1e-0000-4000-8000-000000000001/projects/Max.Notes/changes"
            ),
            "GET /api/orgs/:id/projects/:id/changes"
        );
        assert_eq!(request_part("POST", "/mcp"), "POST /mcp");
        assert_eq!(request_part("GET", "/"), "GET /");
    }

    #[tokio::test]
    async fn work_is_named_by_its_part_and_a_spawned_task_is_not() {
        let (own, spawned) = part("knowledge review", async {
            let spawned = tokio::spawn(async { current_part() }).await;
            (current_part(), spawned.expect("task"))
        })
        .await;
        assert_eq!(&*own, "knowledge review");
        assert_eq!(&*spawned, "unnamed task");
        let named = spawn("chat messages", async { current_part() }).await;
        assert_eq!(&*named.expect("task"), "chat messages");
    }
}
