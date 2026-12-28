//! Step timing for the owner's boot and stop paths. One `tracing` event per step on
//! the `step_timing` target, with `elapsed_ms` since the previous mark and
//! `total_ms` since the first. Logging only: no step reads these values.
use std::time::Instant;

pub const TARGET: &str = "step_timing";

pub struct Steps {
    flow: &'static str,
    subject: String,
    started: Instant,
    last: Instant,
}

impl Steps {
    pub fn new(flow: &'static str, subject: &str) -> Self {
        let now = Instant::now();
        Self {
            flow,
            subject: subject.to_owned(),
            started: now,
            last: now,
        }
    }

    /// Logs the time since the previous mark under `step`.
    pub fn mark(&mut self, step: &str) {
        let now = Instant::now();
        tracing::info!(
            target: "step_timing",
            flow = self.flow,
            subject = %self.subject,
            step,
            elapsed_ms = now.duration_since(self.last).as_millis() as u64,
            total_ms = now.duration_since(self.started).as_millis() as u64,
            "step timing"
        );
        self.last = now;
    }
}

/// Logs that the start of `subject` begins now and that it was asked for at `asked`
/// (RFC 3339): `waited_ms` lies between the two.
pub fn start_begins(subject: &str, asked: &str, now: chrono::DateTime<chrono::Utc>) {
    let Some(waited_ms) = waited_ms(asked, now) else {
        return;
    };
    tracing::info!(
        target: "step_timing",
        flow = "start",
        subject = %subject,
        step = "begin",
        asked_at = asked,
        waited_ms,
        "step timing"
    );
}

fn waited_ms(asked: &str, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    let asked = chrono::DateTime::parse_from_rfc3339(asked).ok()?;
    let waited = now.signed_duration_since(asked).num_milliseconds();
    // The two clocks may differ a little.
    Some(waited.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::waited_ms;

    #[test]
    fn a_start_waited_from_the_time_it_was_asked_for() {
        let now = "2026-12-24T07:14:05.250Z".parse().unwrap();
        assert_eq!(waited_ms("2026-12-24T07:11:39+00:00", now), Some(146_250));
        assert_eq!(waited_ms("2026-12-24T07:14:06Z", now), Some(0));
        assert_eq!(waited_ms("yesterday", now), None);
    }
}
