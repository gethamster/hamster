//! Per-subject retry pacing for failed lifecycle work.
//!
//! System keeps a failed request pending, so the owner sees it on every poll.
//! Each retry spends a gateway mutation admission, and the gateway bounds the
//! pending admissions per principal; an unpaced retry loop exhausts that bound.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const FIRST: Duration = Duration::from_secs(5);
const CAP: Duration = Duration::from_secs(30 * 60);

pub(super) struct Backoff {
    subjects: HashMap<String, (u32, Instant)>,
    /// Subjects whose failure retrying cannot fix, with the desired state they failed in.
    parked: HashMap<String, String>,
    /// The longest delay between two attempts.
    cap: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::capped(CAP)
    }
}

/// Whether the gateway's answer to this error will stay the same on a retry: it
/// refused the request itself (policy or permission), or the request is malformed.
/// Other errors, including connection loss and rate limits, are transient.
pub(super) fn permanent(error: &anyhow::Error) -> bool {
    error.downcast_ref::<tonic::Status>().is_some_and(|status| {
        matches!(
            status.code(),
            tonic::Code::PermissionDenied | tonic::Code::InvalidArgument
        )
    })
}

/// Only a safe classification crosses the owner lifecycle API.
pub(super) fn failure_class(error: &anyhow::Error) -> &'static str {
    match error
        .downcast_ref::<tonic::Status>()
        .map(tonic::Status::code)
    {
        Some(tonic::Code::ResourceExhausted) => "capacity",
        Some(tonic::Code::PermissionDenied | tonic::Code::Unauthenticated) => "access_denied",
        Some(tonic::Code::DeadlineExceeded) => "provisioning_timeout",
        Some(tonic::Code::Unavailable) => "unavailable",
        _ if refused_by_caller(error) => "unavailable",
        _ => "startup_failed",
    }
}

/// Whether the gateway or Access declined the call for its own reasons (an admission
/// or rate limit, or an overloaded or unreachable service) rather than anything about
/// the sandbox. Such a failure is retried under backoff and is never evidence that the
/// sandbox cannot serve (see `Owner::counted_losses`).
pub(super) fn refused_by_caller(error: &anyhow::Error) -> bool {
    // Every OpenShell refusal carries the marker (`openshell::rpc::status_error`), and
    // `downcast_ref` also finds it attached as context.
    error
        .downcast_ref::<crate::openshell::rpc::CallerRefused>()
        .is_some()
}

impl Backoff {
    /// A backoff whose delay doubles from 5s to `cap`.
    pub(super) fn capped(cap: Duration) -> Self {
        Self {
            subjects: HashMap::new(),
            parked: HashMap::new(),
            cap,
        }
    }

    /// Whether the subject's previous failure has waited out its delay.
    pub(super) fn ready(&self, subject: &str, now: Instant) -> bool {
        self.subjects
            .get(subject)
            .is_none_or(|(_, retry_at)| now >= *retry_at)
    }

    /// How long until the subject's previous failure has waited out its delay.
    pub(super) fn retry_in(&self, subject: &str, now: Instant) -> Duration {
        self.subjects
            .get(subject)
            .map_or(Duration::ZERO, |(_, retry_at)| {
                retry_at.saturating_duration_since(now)
            })
    }

    /// Whether a permanent failure stopped the subject in this desired state.
    /// A new state (a different `state` token) gets one more attempt.
    pub(super) fn parked(&self, subject: &str, state: &str) -> bool {
        self.parked
            .get(subject)
            .is_some_and(|parked| parked == state)
    }

    /// Stops retrying the subject until its desired state changes.
    pub(super) fn park(&mut self, subject: &str, state: &str) {
        self.subjects.remove(subject);
        self.parked.insert(subject.to_owned(), state.to_owned());
    }

    /// Records a failure and returns the delay before the next attempt:
    /// 5s doubling to the cap (30 minutes by default), jittered into its upper half.
    pub(super) fn failed(&mut self, subject: &str, now: Instant) -> Duration {
        self.failed_with(subject, now, jitter())
    }

    fn failed_with(&mut self, subject: &str, now: Instant, unit: f64) -> Duration {
        let failures = self.subjects.get(subject).map_or(0, |(n, _)| *n) + 1;
        let full = FIRST
            .saturating_mul(1u32 << (failures - 1).min(16))
            .min(self.cap);
        let delay = full.mul_f64(0.5 + 0.5 * unit.clamp(0.0, 1.0));
        self.subjects
            .insert(subject.to_owned(), (failures, now + delay));
        delay
    }

    /// Ends the subject's current delay, as if it had passed, keeping its failures.
    #[cfg(test)]
    pub(super) fn elapse(&mut self, subject: &str) {
        if let Some((_, retry_at)) = self.subjects.get_mut(subject) {
            *retry_at = Instant::now();
        }
    }

    pub(super) fn succeeded(&mut self, subject: &str) {
        self.subjects.remove(subject);
        self.parked.remove(subject);
    }
}

/// A uniform value in [0, 1) from the process's random source.
pub(super) fn jitter() -> f64 {
    (uuid::Uuid::new_v4().as_u128() as u64 >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_double_to_a_cap_and_success_resets() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        assert!(backoff.ready("p", now));
        let delays: Vec<_> = (0..12)
            .map(|_| backoff.failed_with("p", now, 1.0))
            .collect();
        assert_eq!(delays[0], Duration::from_secs(5));
        assert_eq!(delays[1], Duration::from_secs(10));
        assert_eq!(delays[8], Duration::from_secs(1280));
        assert_eq!(delays[9], CAP);
        assert_eq!(delays[11], CAP);
        assert!(!backoff.ready("p", now + CAP - Duration::from_secs(1)));
        assert!(backoff.ready("p", now + CAP));
        assert!(
            backoff.ready("other", now),
            "subjects back off independently"
        );
        backoff.succeeded("p");
        assert!(backoff.ready("p", now));
        assert_eq!(
            backoff.failed_with("p", now, 0.0),
            Duration::from_millis(2500)
        );
    }

    #[test]
    fn a_permanent_failure_parks_until_the_desired_state_changes() {
        let returned = |status: tonic::Status| {
            crate::openshell::rpc::status_error("OpenShell access returned", &status)
        };
        assert!(permanent(&returned(tonic::Status::permission_denied(
            "policy refused"
        ))));
        assert!(permanent(&returned(tonic::Status::invalid_argument("bad"))));
        // A caller's own context over the refusal, as the workspace helper check adds,
        // keeps both readings.
        let helper = |status| returned(status).context("OpenShell guest workspace helper check");
        assert!(permanent(&helper(tonic::Status::permission_denied(
            "policy"
        ))));
        assert!(refused_by_caller(&helper(
            tonic::Status::resource_exhausted("limit")
        )));
        for transient in [
            tonic::Status::resource_exhausted("429"),
            tonic::Status::unavailable("down"),
            tonic::Status::failed_precondition("replay"),
        ] {
            assert!(!permanent(&returned(transient)));
        }
        assert!(!permanent(&anyhow::anyhow!("sandbox did not start")));

        let mut backoff = Backoff::default();
        backoff.park("t", "requested:3");
        assert!(backoff.parked("t", "requested:3"));
        assert!(!backoff.parked("t", "requested:4"), "a new state is tried");
        assert!(!backoff.parked("other", "requested:3"));
        backoff.succeeded("t");
        assert!(!backoff.parked("t", "requested:3"));
    }

    #[test]
    fn jitter_stays_in_unit_range() {
        for _ in 0..1000 {
            let value = jitter();
            assert!((0.0..1.0).contains(&value));
        }
    }
}
