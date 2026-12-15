//! Stop on SIGTERM or an interrupt, finish open requests, and stop anyway after a bound.
//!
//! A platform that starts the next instance beside this one (a Kubernetes rolling
//! update) asks this instance to stop while it still sends it new connections. An
//! instance that was told a handover time ([`HANDOVER_VARIABLE`]) therefore answers a
//! stop request in two steps: it accepts and serves exactly as before for that time,
//! then it stops as every instance does. Without the variable there is no first step.
//! A platform that already serves from the next instance when it asks this one to stop
//! (the Standalone handoff), or that stops one instance before it starts the next, must
//! not set it: the time would only delay the stop.
use std::{
    future::{Future, IntoFuture},
    time::Duration,
};
use tokio::sync::watch;

/// The environment variable with the time, in whole seconds, that a service serves
/// after a stop request before its shutdown begins. One name for every service that
/// uses [`Shutdown::on_signal`].
pub const HANDOVER_VARIABLE: &str = "SYSTEM_SHUTDOWN_HANDOVER_SECONDS";

/// The longest handover time. With [`DEFAULT_GRACE`] a stop then takes at most 85
/// seconds, which stays inside a stop timeout of two minutes. The platform's stop
/// timeout (`terminationGracePeriodSeconds` on Kubernetes) must be longer than the
/// configured handover time plus the grace, or the platform kills the process first.
pub const LONGEST_HANDOVER: Duration = Duration::from_secs(60);

/// The environment variable with the time, in whole seconds, that open requests get to
/// finish after the stop signal begins shutdown.
pub const GRACE_VARIABLE: &str = "SYSTEM_SHUTDOWN_GRACE_SECONDS";

/// How long open requests get to finish after the stop signal, unless
/// [`GRACE_VARIABLE`] says otherwise. Kubernetes kills a pod 30 seconds
/// after SIGTERM by default, so the process ends by itself before that.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(25);

/// Shortest configurable grace when [`GRACE_VARIABLE`] is set.
pub const MIN_GRACE: Duration = Duration::from_secs(1);

/// Longest configurable grace when [`GRACE_VARIABLE`] is set.
pub const MAX_GRACE: Duration = Duration::from_secs(600);

/// The configured grace: [`GRACE_VARIABLE`] clamped to [`MIN_GRACE`]..=[`MAX_GRACE`],
/// or [`DEFAULT_GRACE`] when unset or invalid.
pub fn grace() -> Duration {
    grace_from(std::env::var(GRACE_VARIABLE).ok().as_deref())
}

fn grace_from(configured: Option<&str>) -> Duration {
    let Some(value) = configured.map(str::trim).filter(|value| !value.is_empty()) else {
        return DEFAULT_GRACE;
    };
    value
        .parse::<u64>()
        .ok()
        .map(|secs| Duration::from_secs(secs.clamp(MIN_GRACE.as_secs(), MAX_GRACE.as_secs())))
        .unwrap_or(DEFAULT_GRACE)
}

/// [`HANDOVER_VARIABLE`] holds something other than a whole number of seconds up to
/// [`LONGEST_HANDOVER`].
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidHandover;

impl std::fmt::Display for InvalidHandover {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{HANDOVER_VARIABLE} must be a whole number of seconds, at most {}",
            LONGEST_HANDOVER.as_secs()
        )
    }
}

impl std::error::Error for InvalidHandover {}

/// The configured handover time: [`HANDOVER_VARIABLE`]. No value is no handover time.
pub fn handover() -> Result<Duration, InvalidHandover> {
    handover_from(std::env::var(HANDOVER_VARIABLE).ok().as_deref())
}

fn handover_from(configured: Option<&str>) -> Result<Duration, InvalidHandover> {
    let Some(value) = configured.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(Duration::ZERO);
    };
    let time = value
        .parse()
        .map(Duration::from_secs)
        .map_err(|_| InvalidHandover)?;
    if time > LONGEST_HANDOVER {
        return Err(InvalidHandover);
    }
    Ok(time)
}

/// The process's stop signal. Create it before the listener starts serving.
#[derive(Clone)]
pub struct Shutdown {
    requested: watch::Receiver<bool>,
}

impl Shutdown {
    /// Listens for SIGTERM and SIGINT (Ctrl-C only where there are no Unix signals).
    /// The shutdown begins the configured handover time ([`handover`]) after the signal;
    /// a value that is not valid is an error, so the service does not start with a time
    /// nobody asked for.
    pub fn on_signal() -> std::io::Result<Self> {
        let handover = handover()
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        Ok(Self::after(signal()?, handover))
    }

    /// A stop that `request` triggers, for tests and for a service with its own trigger.
    pub fn manual() -> (Self, impl FnOnce() + Send + 'static) {
        let (send, requested) = watch::channel(false);
        (Self { requested }, move || {
            let _ = send.send(true);
        })
    }

    /// As [`Self::manual`], with a handover time between `request` and the shutdown.
    pub fn manual_after(handover: Duration) -> (Self, impl FnOnce() + Send + 'static) {
        let (request, stop) = tokio::sync::oneshot::channel::<()>();
        let stop = async move {
            // A dropped trigger never asks for a stop.
            if stop.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        (Self::after(stop, handover), move || {
            let _ = request.send(());
        })
    }

    /// The shutdown begins `handover` after `stop` resolves. Until then nothing that
    /// waits on [`Self::requested`] sees the stop, so the service serves as before.
    fn after(stop: impl Future<Output = ()> + Send + 'static, handover: Duration) -> Self {
        let (send, requested) = watch::channel(false);
        tokio::spawn(async move {
            stop.await;
            if !handover.is_zero() {
                tracing::warn!(
                    handover_seconds = handover.as_secs(),
                    "stop requested: serving for the handover time before the shutdown begins"
                );
                tokio::time::sleep(handover).await;
            }
            let _ = send.send(true);
        });
        Self { requested }
    }

    /// Resolves when the shutdown begins: at the stop request, or the handover time
    /// after it. Give it to the server's graceful shutdown.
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
    /// returns its output, or `None` when it was still draining `grace` after the
    /// shutdown began. A stream that never ends then no longer holds the process open.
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

    #[tokio::test(start_paused = true)]
    async fn the_shutdown_begins_after_the_handover_time() {
        let (shutdown, request) = Shutdown::manual_after(Duration::from_secs(20));
        let mut requested = tokio::spawn(shutdown.requested());
        request();
        tokio::time::sleep(Duration::from_secs(19)).await;
        assert!(!requested.is_finished(), "the service still serves");
        tokio::time::sleep(Duration::from_secs(1)).await;
        (&mut requested).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_serves_during_the_handover_and_is_left_after_the_grace() {
        let (shutdown, request) = Shutdown::manual_after(Duration::from_secs(20));
        let served = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        // A server that answers once a second until its shutdown begins, then never
        // finishes draining.
        let server = {
            let requested = shutdown.requested();
            let served = served.clone();
            async move {
                let serving = async {
                    loop {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                };
                tokio::select! {
                    () = serving => {},
                    () = requested => {},
                }
                std::future::pending::<()>().await
            }
        };
        let started = tokio::time::Instant::now();
        request();
        assert_eq!(shutdown.bound(Duration::from_secs(5), server).await, None);
        assert_eq!(started.elapsed(), Duration::from_secs(25));
        assert!(
            served.load(std::sync::atomic::Ordering::SeqCst) >= 19,
            "it answered for the whole handover time"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn no_handover_time_begins_the_shutdown_at_the_stop() {
        let (shutdown, request) = Shutdown::manual_after(Duration::ZERO);
        let started = tokio::time::Instant::now();
        request();
        shutdown.requested().await;
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_trigger_is_not_a_stop() {
        let (shutdown, request) = Shutdown::manual_after(Duration::from_secs(1));
        drop(request);
        let requested = tokio::spawn(shutdown.requested());
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(!requested.is_finished());
    }

    #[test]
    fn the_handover_time_is_a_bounded_number_of_seconds_and_no_value_is_no_time() {
        assert_eq!(handover_from(None), Ok(Duration::ZERO));
        assert_eq!(handover_from(Some(" ")), Ok(Duration::ZERO));
        assert_eq!(handover_from(Some("20")), Ok(Duration::from_secs(20)));
        assert_eq!(handover_from(Some("60")), Ok(LONGEST_HANDOVER));
        for invalid in ["61", "20s", "-1", "1.5"] {
            assert_eq!(handover_from(Some(invalid)), Err(InvalidHandover));
        }
        assert_eq!(
            InvalidHandover.to_string(),
            "SYSTEM_SHUTDOWN_HANDOVER_SECONDS must be a whole number of seconds, at most 60"
        );
    }

    #[test]
    fn the_grace_is_configurable_clamped_and_ignores_invalid_values() {
        // Default when unset or blank.
        assert_eq!(grace_from(None), DEFAULT_GRACE);
        assert_eq!(grace_from(Some("")), DEFAULT_GRACE);
        assert_eq!(grace_from(Some("   ")), DEFAULT_GRACE);

        // Valid custom values (including boundaries and surrounding whitespace).
        assert_eq!(grace_from(Some("1")), MIN_GRACE);
        assert_eq!(grace_from(Some("90")), Duration::from_secs(90));
        assert_eq!(grace_from(Some(" 120 ")), Duration::from_secs(120));
        assert_eq!(grace_from(Some("600")), MAX_GRACE);

        // Out-of-range values clamp into 1..=600 seconds.
        assert_eq!(grace_from(Some("0")), MIN_GRACE);
        assert_eq!(grace_from(Some("601")), MAX_GRACE);
        assert_eq!(grace_from(Some("99999")), MAX_GRACE);

        // Invalid values fall back to the default 25s grace.
        for invalid in ["soon", "-1", "25s", "1.5"] {
            assert_eq!(
                grace_from(Some(invalid)),
                DEFAULT_GRACE,
                "invalid input: {invalid}"
            );
        }
    }
}
