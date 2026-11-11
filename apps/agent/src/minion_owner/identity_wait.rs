//! The owner's wait for its identity service before convergence starts.
//!
//! The wait usually ends in seconds, while the issuer starts. It can also last for days:
//! a hosted tenant whose public route is not published serves no issuer at its address
//! until an operator publishes it. The owner therefore asks less often after the first
//! minute, and records a failure when it changes and every five minutes, not on every
//! attempt.
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// How long the owner treats the issuer as starting.
const STARTING: Duration = Duration::from_secs(60);
/// The delay between attempts while the issuer may be starting.
const STARTING_RETRY: Duration = Duration::from_secs(2);
/// The delay between attempts after that. The owner starts to converge at most this
/// long after its issuer first answers.
const WAITING_RETRY: Duration = Duration::from_secs(10);
/// How often the owner records a failure that did not change.
const RECORD_AGAIN: Duration = Duration::from_secs(300);

pub(super) struct IdentityWait {
    started: Instant,
    attempts: u64,
    /// The last recorded failure and when it was recorded.
    recorded: Option<(String, Instant)>,
}

impl IdentityWait {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            started: now,
            attempts: 0,
            recorded: None,
        }
    }

    /// Count a failed attempt. Returns the journal event when the failure is the first,
    /// differs from the last recorded one, or was last recorded five minutes ago.
    pub(super) fn failed(&mut self, error: &str, now: Instant) -> Option<Value> {
        self.attempts += 1;
        let repeats = self.recorded.as_ref().is_some_and(|(recorded, at)| {
            recorded == error && now.duration_since(*at) < RECORD_AGAIN
        });
        if repeats {
            return None;
        }
        self.recorded = Some((error.to_owned(), now));
        Some(self.event("restore_identity_pending", Some(error), now))
    }

    /// The delay before the next attempt.
    pub(super) fn retry_after(&self, now: Instant) -> Duration {
        if now.duration_since(self.started) < STARTING {
            STARTING_RETRY
        } else {
            WAITING_RETRY
        }
    }

    /// The journal event for the end of a wait that had at least one failure.
    pub(super) fn ready(&self, now: Instant) -> Option<Value> {
        (self.attempts > 0).then(|| self.event("restore_identity_ready", None, now))
    }

    fn event(&self, name: &str, error: Option<&str>, now: Instant) -> Value {
        let mut event = json!({"event": name, "attempts": self.attempts,
            "waitedSeconds": now.duration_since(self.started).as_secs()});
        if let Some(error) = error {
            event["error"] = error.into();
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOT_SERVED: &str = "identity service is not served at its issuer address";

    /// A tenant without a published route fails the same way for days. The journal gets
    /// the first failure and one line every five minutes with the attempt count, where
    /// it got one line every two seconds.
    #[test]
    fn an_unchanged_failure_is_recorded_once_and_then_every_five_minutes() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut wait = IdentityWait::new(start);
        let first = wait.failed(NOT_SERVED, at(0)).expect("the first failure");
        assert_eq!(first["event"], "restore_identity_pending");
        assert_eq!(first["error"], NOT_SERVED);
        assert_eq!(first["attempts"], 1);
        for seconds in [2, 60, 299] {
            assert!(wait.failed(NOT_SERVED, at(seconds)).is_none(), "{seconds}");
        }
        let again = wait.failed(NOT_SERVED, at(300)).expect("five minutes on");
        assert_eq!(again["attempts"], 5);
        assert_eq!(again["waitedSeconds"], 300);
        assert!(wait.failed(NOT_SERVED, at(310)).is_none());
    }

    /// A different failure is new information: the route came up and the credentials
    /// are now refused, or the issuer went away.
    #[test]
    fn a_changed_failure_is_recorded_at_once() {
        let start = Instant::now();
        let mut wait = IdentityWait::new(start);
        assert!(wait.failed(NOT_SERVED, start).is_some());
        let rejected = "identity service rejected the request";
        let changed = wait
            .failed(rejected, start + Duration::from_secs(2))
            .expect("the changed failure");
        assert_eq!(changed["error"], rejected);
        assert!(
            wait.failed(rejected, start + Duration::from_secs(4))
                .is_none()
        );
        assert!(
            wait.failed(NOT_SERVED, start + Duration::from_secs(6))
                .is_some()
        );
    }

    /// The owner asks every 2 seconds for the first minute, then every 10 seconds.
    #[test]
    fn the_owner_asks_less_often_after_the_first_minute() {
        let start = Instant::now();
        let wait = IdentityWait::new(start);
        for (seconds, delay) in [(0, 2), (59, 2), (60, 10), (86_400, 10)] {
            assert_eq!(
                wait.retry_after(start + Duration::from_secs(seconds)),
                Duration::from_secs(delay),
                "{seconds}"
            );
        }
    }

    /// The end of a wait is recorded with its length. A start without a failure
    /// records nothing.
    #[test]
    fn the_end_of_a_wait_is_recorded_only_after_a_failure() {
        let start = Instant::now();
        let mut wait = IdentityWait::new(start);
        assert!(wait.ready(start).is_none());
        wait.failed(NOT_SERVED, start);
        let ready = wait
            .ready(start + Duration::from_secs(42))
            .expect("the end of the wait");
        assert_eq!(ready["event"], "restore_identity_ready");
        assert_eq!(ready["attempts"], 1);
        assert_eq!(ready["waitedSeconds"], 42);
        assert!(ready.get("error").is_none());
    }
}
