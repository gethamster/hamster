//! Stop on SIGTERM or an interrupt, finish open requests, and stop anyway after a bound.
use std::{
    future::{Future, IntoFuture},
    time::Duration,
};
use tokio::sync::watch;

/// How long open requests get to finish after the stop signal, unless
/// `SYSTEM_SHUTDOWN_GRACE_SECONDS` says otherwise. Kubernetes kills a pod 30 seconds
/// after SIGTERM by default, so the process ends by itself before that.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(25);

/// The configured grace: `SYSTEM_SHUTDOWN_GRACE_SECONDS`, or [`DEFAULT_GRACE`].
pub fn grace() -> Duration {
    grace_from(
        std::env::var("SYSTEM_SHUTDOWN_GRACE_SECONDS")
            .ok()
            .as_deref(),
    )
}

fn grace_from(configured: Option<&str>) -> Duration {
    configured
        .and_then(|value| value.parse().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_GRACE)
}

/// The process's stop signal. Create it before the listener starts serving.
#[derive(Clone)]
pub struct Shutdown {
    requested: watch::Receiver<bool>,
}

impl Shutdown {
    /// Listens for SIGTERM and SIGINT (Ctrl-C only where there are no Unix signals).
    pub fn on_signal() -> std::io::Result<Self> {
        let stop = signal()?;
        let (send, requested) = watch::channel(false);
        tokio::spawn(async move {
            stop.await;
            let _ = send.send(true);
        });
        Ok(Self { requested })
    }

    /// A stop that `request` triggers, for tests and for a service with its own trigger.
    pub fn manual() -> (Self, impl FnOnce() + Send + 'static) {
        let (send, requested) = watch::channel(false);
        (Self { requested }, move || {
            let _ = send.send(true);
        })
    }

    /// Resolves when the stop is requested. Give it to the server's graceful shutdown.
    pub fn requested(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut requested = self.requested.clone();
        async move {
            // A closed channel means the signal task is gone: nothing more will arrive.
            if requested.wait_for(|stop| *stop).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Runs `server` (already told to shut down gracefully on [`Self::requested`]) and
    /// returns its output, or `None` when it was still draining `grace` after the stop
    /// was requested. A stream that never ends then no longer holds the process open.
    pub async fn bound<F: IntoFuture>(&self, grace: Duration, server: F) -> Option<F::Output> {
        let overdue = async {
            self.requested().await;
            tokio::time::sleep(grace).await;
        };
        tokio::select! {
            output = server.into_future() => Some(output),
            () = overdue => None,
        }
    }
}

#[cfg(unix)]
fn signal() -> std::io::Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
    })
}

#[cfg(not(unix))]
fn signal() -> std::io::Result<impl Future<Output = ()> + Send + 'static> {
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "interrupt signal unavailable");
            std::future::pending::<()>().await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_server_that_drains_in_time_returns_its_output() {
        let (shutdown, request) = Shutdown::manual();
        let requested = shutdown.requested();
        let server = async move {
            requested.await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            "drained"
        };
        request();
        assert_eq!(
            shutdown.bound(Duration::from_secs(5), server).await,
            Some("drained")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_keeps_draining_is_left_after_the_grace() {
        let (shutdown, request) = Shutdown::manual();
        let started = tokio::time::Instant::now();
        request();
        let output = shutdown
            .bound(Duration::from_secs(5), std::future::pending::<()>())
            .await;
        assert_eq!(output, None);
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn the_grace_starts_at_the_stop_not_at_the_start() {
        let (shutdown, request) = Shutdown::manual();
        let serving = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                shutdown
                    .bound(Duration::from_secs(5), std::future::pending::<()>())
                    .await
            }
        });
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(!serving.is_finished());
        request();
        assert_eq!(serving.await.unwrap(), None);
    }

    #[test]
    fn the_grace_is_configurable_in_whole_seconds() {
        assert_eq!(grace_from(None), DEFAULT_GRACE);
        assert_eq!(grace_from(Some("90")), Duration::from_secs(90));
        assert_eq!(grace_from(Some("soon")), DEFAULT_GRACE);
    }
}
