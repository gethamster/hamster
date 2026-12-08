//! How long a sandbox's agent has made no call through this owner.
//!
//! Every Studio callback and every model call the agent makes passes through the owner's
//! relays. A Chief turn makes them at each step, so a workspace whose relays have carried
//! nothing for a while runs no turn. Studio's own quiet clock also counts people reading
//! conversations in Studio, so a team that keeps Chief open never looked quiet, and its
//! workspace kept an old agent for the full upgrade limit (24 hours) while that agent
//! failed every knowledge read against the new Studio.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// One sandbox generation's relayed calls: how many are in progress and when the last
/// one started or ended. A new relay starts the clock, so a fresh owner waits a full
/// quiet period before it calls a workspace quiet.
#[derive(Debug)]
pub(super) struct Activity {
    in_flight: AtomicUsize,
    last: AtomicU64,
}

impl Activity {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            in_flight: AtomicUsize::new(0),
            last: AtomicU64::new(now()),
        })
    }

    /// Advance the quiet clock without waiting in lifecycle regressions.
    #[cfg(test)]
    pub(super) fn idle_for(&self, seconds: u64) {
        self.last
            .store(now().saturating_sub(seconds), Ordering::SeqCst);
    }

    /// Marks one relayed call in progress until the returned guard is dropped.
    pub(super) fn call(self: &Arc<Self>) -> Call {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.last.store(now(), Ordering::SeqCst);
        Call(Arc::clone(self))
    }

    /// Seconds since the agent last made a call; none while a call is in progress.
    pub(super) fn quiet_seconds(&self) -> Option<u64> {
        self.quiet_seconds_at(now())
    }

    fn quiet_seconds_at(&self, at: u64) -> Option<u64> {
        (self.in_flight.load(Ordering::SeqCst) == 0)
            .then(|| at.saturating_sub(self.last.load(Ordering::SeqCst)))
    }
}

/// One relayed call in progress.
pub(super) struct Call(Arc<Activity>);

impl Drop for Call {
    fn drop(&mut self) {
        self.0.last.store(now(), Ordering::SeqCst);
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_in_progress_is_never_quiet_and_its_end_restarts_the_clock() {
        let activity = Activity::new();
        let started = activity.last.load(Ordering::SeqCst);
        assert_eq!(activity.quiet_seconds_at(started + 400), Some(400));
        let call = activity.call();
        assert_eq!(activity.quiet_seconds_at(now() + 900), None);
        drop(call);
        let ended = activity.last.load(Ordering::SeqCst);
        assert!(ended >= started);
        assert_eq!(activity.quiet_seconds_at(ended + 30), Some(30));
    }

    #[test]
    fn overlapping_calls_keep_the_agent_busy_until_the_last_ends() {
        let activity = Activity::new();
        let first = activity.call();
        let second = activity.call();
        drop(first);
        assert_eq!(activity.quiet_seconds(), None);
        drop(second);
        assert!(activity.quiet_seconds().is_some());
    }
}
