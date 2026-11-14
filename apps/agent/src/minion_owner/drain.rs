//! Hosted model calls this owner relays, and boots in progress, which a stop of the
//! owner waits for.
//!
//! A relayed call is final: the provider may already have billed it, so a call the
//! owner drops is never sent again. A boot cut by the exit costs its thread a loss,
//! a reboot and a new generation. On a stop request (SIGTERM or an interrupt) the
//! owner keeps its tunnels, callbacks and convergence running, takes no new model
//! call from any sandbox, starts no generation, and exits when the calls in progress
//! have reached their sandboxes and the boots in progress have ended, or after
//! [`BOUND`]. A call a sandbox queues meanwhile waits in its guest relay for the next
//! owner process.
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// The longest a stop waits for hosted model calls in progress. Studio accepts a
/// model permit for 60 seconds, and a call queued during the stop keeps its permit,
/// so this plus the restart stays below that: a later owner would be refused the
/// call. The platform's stop timeout must be longer: 120 seconds on Standalone
/// (`TimeoutStopSec`), 60 seconds on Kubernetes (`terminationGracePeriodSeconds`).
pub(super) const BOUND: Duration = Duration::from_secs(45);

#[derive(Default)]
struct Workers {
    stopping: bool,
    running: usize,
    boots: usize,
}

/// The model relay workers running in this process and whether it is stopping.
#[derive(Clone)]
pub(super) struct Drain(Arc<watch::Sender<Workers>>);

impl Default for Drain {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(Workers::default())))
    }
}

/// One running model relay worker. A stop waits until it is dropped: an idle worker
/// drops it at once (see [`Drain::stopping`]), a worker with a call in hand when the
/// call's response has reached the sandbox.
pub(super) struct Worker(Drain);

impl Drop for Worker {
    fn drop(&mut self) {
        self.0.0.send_modify(|workers| workers.running -= 1);
    }
}

/// One boot in progress, from before its activation until its readiness wait ends.
/// A stop waits until it is dropped.
pub(super) struct BootHold(Drain);

impl Drop for BootHold {
    fn drop(&mut self) {
        self.0.0.send_modify(|workers| workers.boots -= 1);
    }
}

/// What a stop left when it exited: model calls and boots still in progress.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Unfinished {
    pub model_calls: usize,
    pub boots: usize,
}

impl Drain {
    /// Registers a worker, or `None` once this process is stopping.
    pub(super) fn worker(&self) -> Option<Worker> {
        self.0
            .send_if_modified(|workers| {
                if !workers.stopping {
                    workers.running += 1;
                }
                !workers.stopping
            })
            .then(|| Worker(self.clone()))
    }

    /// Resolves once this process is stopping. A worker waiting for a request stops
    /// waiting then; a worker that has a request finishes it first.
    pub(super) async fn stopping(&self) {
        let mut workers = self.0.subscribe();
        let _ = workers.wait_for(|workers| workers.stopping).await;
    }

    /// Registers a boot in progress. It registers while stopping too: a boot already
    /// under way (a promotion's, or a refused boot placed again) is still finished
    /// while the stop waits.
    pub(super) fn hold_boot(&self) -> BootHold {
        self.0.send_modify(|workers| workers.boots += 1);
        BootHold(self.clone())
    }

    /// Whether this process is stopping: it starts no generation then.
    pub(super) fn is_stopping(&self) -> bool {
        self.0.borrow().stopping
    }

    /// Stops the workers from taking new calls, then waits until no worker is running
    /// and no boot is in progress, or `bound` has passed. Returns the calls and boots
    /// still in progress: they end when the process exits.
    pub(super) async fn finish(&self, bound: Duration) -> Unfinished {
        self.0.send_modify(|workers| workers.stopping = true);
        let mut workers = self.0.subscribe();
        let _ = tokio::time::timeout(
            bound,
            workers.wait_for(|workers| workers.running == 0 && workers.boots == 0),
        )
        .await;
        let workers = self.0.borrow();
        Unfinished {
            model_calls: workers.running,
            boots: workers.boots,
        }
    }
}

/// Starts listening for the platform's stop request, SIGTERM (systemd, Kubernetes) or an
/// interrupt, and returns a future that resolves when one arrives. Call it first thing
/// at startup: a SIGTERM that arrives before this is not seen (the first process of a
/// container ignores it, any other process is killed by it).
pub(super) fn stop_requests() -> impl Future<Output = ()> + Send {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_stop_waits_for_a_worker_with_a_call_and_not_for_an_idle_one() {
        let drain = Drain::default();
        let busy = drain.worker().expect("a running owner registers workers");
        let idle = tokio::spawn({
            let drain = drain.clone();
            async move {
                let _worker = drain.worker().expect("a running owner registers workers");
                drain.stopping().await;
            }
        });
        let started = tokio::time::Instant::now();
        let finishing = tokio::spawn({
            let drain = drain.clone();
            async move { drain.finish(Duration::from_secs(45)).await }
        });
        tokio::time::sleep(Duration::from_secs(7)).await;
        idle.await.unwrap();
        assert!(
            drain.worker().is_none(),
            "a stopping owner starts no worker"
        );
        assert!(!finishing.is_finished(), "one call is still in progress");
        drop(busy);
        assert_eq!(
            finishing.await.unwrap(),
            Unfinished {
                model_calls: 0,
                boots: 0
            }
        );
        assert_eq!(started.elapsed(), Duration::from_secs(7));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_at_the_bound_and_reports_the_calls_it_cut() {
        let drain = Drain::default();
        let _busy = drain.worker().expect("a running owner registers workers");
        let started = tokio::time::Instant::now();
        assert_eq!(
            drain.finish(Duration::from_secs(45)).await,
            Unfinished {
                model_calls: 1,
                boots: 0
            }
        );
        assert_eq!(started.elapsed(), Duration::from_secs(45));
    }

    /// 14 Nov 2026: a release stopped an owner 2.5 s after it delivered a thread's
    /// agent. The stop waited for nothing and the boot was lost; on the retry the
    /// same boot took 14 s.
    #[tokio::test(start_paused = true)]
    async fn a_stop_waits_for_a_boot_in_progress() {
        let drain = Drain::default();
        let boot = drain.hold_boot();
        let started = tokio::time::Instant::now();
        let finishing = tokio::spawn({
            let drain = drain.clone();
            async move { drain.finish(Duration::from_secs(45)).await }
        });
        tokio::time::sleep(Duration::from_secs(7)).await;
        assert!(!finishing.is_finished(), "a boot is still in progress");
        drop(boot);
        assert_eq!(
            finishing.await.unwrap(),
            Unfinished {
                model_calls: 0,
                boots: 0
            }
        );
        assert_eq!(started.elapsed(), Duration::from_secs(7));
    }

    /// A boot already under way when the stop began (a promotion's, or a refused boot
    /// placed again) registers while the stop still waits, and is waited for too.
    #[tokio::test(start_paused = true)]
    async fn a_boot_held_while_stopping_is_still_waited_for() {
        let drain = Drain::default();
        let call = drain.worker().expect("a running owner registers workers");
        let finishing = tokio::spawn({
            let drain = drain.clone();
            async move { drain.finish(Duration::from_secs(45)).await }
        });
        tokio::task::yield_now().await;
        assert!(drain.is_stopping());
        let boot = drain.hold_boot();
        assert!(
            drain.worker().is_none(),
            "a stopping owner starts no worker"
        );
        drop(call);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!finishing.is_finished(), "the boot held while stopping");
        drop(boot);
        assert_eq!(
            finishing.await.unwrap(),
            Unfinished {
                model_calls: 0,
                boots: 0
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_at_the_bound_and_reports_the_boots_it_cut() {
        let drain = Drain::default();
        let _boot = drain.hold_boot();
        let started = tokio::time::Instant::now();
        assert_eq!(
            drain.finish(Duration::from_secs(45)).await,
            Unfinished {
                model_calls: 0,
                boots: 1
            }
        );
        assert_eq!(started.elapsed(), Duration::from_secs(45));
    }
}
