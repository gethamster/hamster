//! Hosted model calls in progress, which a stop of this service waits for.
//!
//! The lifecycle owner carries each hosted model response to its sandbox over a
//! ForwardTcp stream through this service. A call that loses that stream is final: the
//! provider may already have billed it, so it is never sent again. The owner therefore
//! holds `POST /v1/owner/model-calls` open from before it sends a call to the model
//! broker until the sandbox has the whole response.
//!
//! On a stop request (SIGTERM or an interrupt) this service keeps serving every caller,
//! takes no new hold, and exits when the last hold ends or after [`BOUND`]. A caller
//! refused a hold has sent nothing, so it answers its sandbox "not sent" and the agent
//! there waits and sends the call later.
use crate::{ApiError, App};
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// The environment variable with the time, in whole seconds, that this service waits for
/// hosted model calls in progress on a stop request before exiting.
pub const DRAIN_VARIABLE: &str = "SANDBOX_ACCESS_DRAIN_SECONDS";

/// The default longest a stop waits for hosted model calls in progress. The agent waits 60
/// seconds for a call that was not sent, so this plus the restart stays below that. The
/// platform's stop timeout must be longer: 120 seconds on Standalone (`TimeoutStopSec`),
/// 60 seconds on Kubernetes (`terminationGracePeriodSeconds`).
///
/// `sandbox-owner` also uses this constant directly because it restarts in-place and must
/// stay below the 60s permit claim floor.
pub const BOUND: Duration = Duration::from_secs(45);

/// Shortest configurable drain bound when [`DRAIN_VARIABLE`] is set.
pub const MIN_BOUND: Duration = Duration::from_secs(1);

/// Longest configurable drain bound when [`DRAIN_VARIABLE`] is set.
pub const MAX_BOUND: Duration = Duration::from_secs(600);

/// The configured drain bound: [`DRAIN_VARIABLE`] clamped to [`MIN_BOUND`]..=[`MAX_BOUND`],
/// or [`BOUND`] when unset or invalid.
pub fn bound() -> Duration {
    bound_from(std::env::var(DRAIN_VARIABLE).ok().as_deref())
}

fn bound_from(configured: Option<&str>) -> Duration {
    let Some(value) = configured.map(str::trim).filter(|value| !value.is_empty()) else {
        return BOUND;
    };
    value
        .parse::<u64>()
        .ok()
        .map(|secs| Duration::from_secs(secs.clamp(MIN_BOUND.as_secs(), MAX_BOUND.as_secs())))
        .unwrap_or(BOUND)
}

/// How often an open hold sends one byte, so a peer that vanished is noticed.
const KEEPALIVE: Duration = Duration::from_secs(15);

#[derive(Default)]
struct Calls {
    stopping: bool,
    open: usize,
}

/// The holds open on this process and whether it is stopping.
#[derive(Clone)]
pub struct Drain(Arc<watch::Sender<Calls>>);

impl Default for Drain {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(Calls::default())))
    }
}

/// One hosted model call in progress. Dropping it ends the hold.
pub struct Hold(Drain);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.0.send_modify(|calls| calls.open -= 1);
    }
}

impl Drain {
    /// A hold for one call, or `None` once this process is stopping.
    pub fn hold(&self) -> Option<Hold> {
        self.0
            .send_if_modified(|calls| {
                if !calls.stopping {
                    calls.open += 1;
                }
                !calls.stopping
            })
            .then(|| Hold(self.clone()))
    }

    /// The holds open now.
    pub fn open(&self) -> usize {
        self.0.borrow().open
    }

    /// Refuses new holds, then waits until none is open or `bound` has passed. Returns
    /// the holds still open: calls that end when the process exits.
    pub async fn finish(&self, bound: Duration) -> usize {
        self.0.send_modify(|calls| calls.stopping = true);
        let mut calls = self.0.subscribe();
        let _ = tokio::time::timeout(bound, calls.wait_for(|calls| calls.open == 0)).await;
        self.open()
    }
}

/// Starts listening for the platform's stop request, SIGTERM (systemd, Kubernetes) or an
/// interrupt, and returns a future that resolves when one arrives. Call it first thing
/// at startup: a SIGTERM that arrives before this is not seen (the first process of a
/// container ignores it, any other process is killed by it).
pub fn stop_requests() -> impl Future<Output = ()> + Send {
    use tokio::signal::unix::{SignalKind, signal};
    let terminate = signal(SignalKind::terminate());
    async move {
        match terminate {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = terminate.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
}

/// Waits for the stop request, then for the hosted model calls in progress (see
/// [`Drain::finish`]). The caller keeps serving while this is pending and exits when it
/// resolves.
pub async fn stopped(drain: &Drain, stop: impl Future<Output = ()>) {
    stop.await;
    let started = std::time::Instant::now();
    let limit = bound();
    tracing::warn!(
        model_calls = drain.open(),
        bound_seconds = limit.as_secs(),
        "stop requested: waiting for hosted model calls in progress"
    );
    let unfinished = drain.finish(limit).await;
    tracing::warn!(
        unfinished_model_calls = unfinished,
        waited_ms = started.elapsed().as_millis() as u64,
        "stopping"
    );
}

/// `POST /v1/owner/model-calls`: an enrolled caller holds this open while one hosted
/// model call is in progress. The answer is 200 with a body that stays open until the
/// caller closes it, or 503 `stopping` when this process takes no new call.
pub async fn hold(State(app): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    let principal = app
        .identity
        .authenticate(&app.store, &headers, "drain")
        .await?;
    app.store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    let hold = app
        .drain
        .hold()
        .ok_or(ApiError(StatusCode::SERVICE_UNAVAILABLE, "stopping"))?;
    // The stream owns the hold: it ends when the caller closes the request or its
    // connection goes away.
    let body = futures::stream::unfold(hold, |hold| async move {
        tokio::time::sleep(KEEPALIVE).await;
        Some((Ok::<_, std::io::Error>(Bytes::from_static(b"\n")), hold))
    });
    Ok(Response::new(Body::from_stream(body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_stop_waits_for_the_open_holds_and_takes_no_new_one() {
        let drain = Drain::default();
        let first = drain.hold().expect("a serving process gives a hold");
        let second = drain.hold().expect("a serving process gives a hold");
        let started = tokio::time::Instant::now();
        let finishing = tokio::spawn({
            let drain = drain.clone();
            async move { drain.finish(Duration::from_secs(45)).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(drain.hold().is_none(), "a stopping process gives no hold");
        drop(first);
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(!finishing.is_finished(), "one call is still in progress");
        drop(second);
        assert_eq!(finishing.await.expect("the stop ends"), 0);
        assert_eq!(started.elapsed(), Duration::from_secs(11));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_at_the_bound_and_reports_the_calls_it_cut() {
        let drain = Drain::default();
        let _held = drain.hold().expect("a serving process gives a hold");
        let started = tokio::time::Instant::now();
        assert_eq!(drain.finish(Duration::from_secs(45)).await, 1);
        assert_eq!(started.elapsed(), Duration::from_secs(45));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_with_no_call_in_progress_does_not_wait() {
        let started = tokio::time::Instant::now();
        assert_eq!(Drain::default().finish(Duration::from_secs(45)).await, 0);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[test]
    fn drain_bound_defaults_clamps_and_ignores_invalid_values() {
        // Default when unset or blank.
        assert_eq!(bound_from(None), BOUND);
        assert_eq!(bound_from(Some("")), BOUND);
        assert_eq!(bound_from(Some("   ")), BOUND);

        // Valid custom values (including boundaries and surrounding whitespace).
        assert_eq!(bound_from(Some("1")), MIN_BOUND);
        assert_eq!(bound_from(Some("120")), Duration::from_secs(120));
        assert_eq!(bound_from(Some(" 90 ")), Duration::from_secs(90));
        assert_eq!(bound_from(Some("600")), MAX_BOUND);

        // Out-of-range values clamp into 1..=600 seconds.
        assert_eq!(bound_from(Some("0")), MIN_BOUND);
        assert_eq!(bound_from(Some("601")), MAX_BOUND);
        assert_eq!(bound_from(Some("99999")), MAX_BOUND);

        // Invalid values fall back to the default 45s bound.
        for invalid in ["-1", "-45", "soon", "45s", "1.5"] {
            assert_eq!(bound_from(Some(invalid)), BOUND, "invalid input: {invalid}");
        }
    }
}
