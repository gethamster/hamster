//! Per-subject retry pacing for failed lifecycle work.
//!
//! System keeps a failed request pending, so the owner sees it on every poll.
//! Each retry spends a gateway mutation admission, and the gateway bounds the
//! pending admissions per principal; an unpaced retry loop exhausts that bound.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const FIRST: Duration = Duration::from_secs(2);
const CAP: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct Backoff {
    subjects: HashMap<String, (u32, Instant)>,
}

impl Backoff {
    /// Whether the subject's previous failure has waited out its delay.
    pub(super) fn ready(&self, subject: &str, now: Instant) -> bool {
        self.subjects
            .get(subject)
            .is_none_or(|(_, retry_at)| now >= *retry_at)
    }

    /// Records a failure and returns the delay before the next attempt:
    /// 2s doubling to a 5-minute cap, jittered into its upper half.
    pub(super) fn failed(&mut self, subject: &str, now: Instant) -> Duration {
        self.failed_with(subject, now, jitter())
    }

    fn failed_with(&mut self, subject: &str, now: Instant, unit: f64) -> Duration {
        let failures = self.subjects.get(subject).map_or(0, |(n, _)| *n) + 1;
        let full = FIRST
            .saturating_mul(1u32 << (failures - 1).min(16))
            .min(CAP);
        let delay = full.mul_f64(0.5 + 0.5 * unit.clamp(0.0, 1.0));
        self.subjects
            .insert(subject.to_owned(), (failures, now + delay));
        delay
    }

    pub(super) fn succeeded(&mut self, subject: &str) {
        self.subjects.remove(subject);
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
        let delays: Vec<_> = (0..10)
            .map(|_| backoff.failed_with("p", now, 1.0))
            .collect();
        assert_eq!(delays[0], Duration::from_secs(2));
        assert_eq!(delays[1], Duration::from_secs(4));
        assert_eq!(delays[7], Duration::from_secs(256));
        assert_eq!(delays[8], CAP);
        assert_eq!(delays[9], CAP);
        assert!(!backoff.ready("p", now + Duration::from_secs(299)));
        assert!(backoff.ready("p", now + CAP));
        assert!(
            backoff.ready("other", now),
            "subjects back off independently"
        );
        backoff.succeeded("p");
        assert!(backoff.ready("p", now));
        assert_eq!(backoff.failed_with("p", now, 0.0), Duration::from_secs(1));
    }

    #[test]
    fn jitter_stays_in_unit_range() {
        for _ in 0..1000 {
            let value = jitter();
            assert!((0.0..1.0).contains(&value));
        }
    }
}
