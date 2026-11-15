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
