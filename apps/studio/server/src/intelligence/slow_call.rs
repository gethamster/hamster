//! Log an agent callback that runs slower than the caller is likely to wait.
//!
//! The thread owner abandons a forwarded callback after 30 seconds, and the
//! server then drops the handler future. The log is written from `Drop`, so a
//! call that never finishes is still recorded, with `finished=false`.
use std::time::{Duration, Instant};
use uuid::Uuid;

const SLOW: Duration = Duration::from_secs(5);

pub(super) struct SlowCall {
    started: Instant,
    prepared: Option<Duration>,
    finished: bool,
    pub(super) stage: &'static str,
    conversation: Uuid,
    capability: String,
    kind: Option<String>,
}

impl SlowCall {
    pub(super) fn start(
        conversation: Uuid,
        capability: &str,
        arguments: &serde_json::Value,
    ) -> Self {
        Self {
            started: Instant::now(),
            prepared: None,
            finished: false,
            stage: "callback identity",
            conversation,
            capability: capability.to_owned(),
            kind: kind(arguments),
        }
    }

    /// Authorization and context are ready; the capability itself starts now.
    pub(super) fn prepared(&mut self) {
        self.prepared = Some(self.started.elapsed());
    }

    // A fast 503 otherwise leaves only the HTTP status in the request log.
    pub(super) fn unavailable(&self, error: &crate::error::AppError) {
        tracing::warn!(
            conversation = %self.conversation,
            capability = %self.capability,
            stage = self.stage,
            reason = %error,
            "agent callback unavailable"
        );
    }

    pub(super) fn finished(&mut self) {
        self.finished = true;
    }
}

/// `kind` selects a sub-operation (for example `workspace.context`). Log it only
/// when it is a short identifier, so agent-written text never reaches the log.
fn kind(arguments: &serde_json::Value) -> Option<String> {
    arguments["kind"]
        .as_str()
        .filter(|kind| {
            kind.len() <= 40 && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .map(str::to_owned)
}

impl Drop for SlowCall {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        if elapsed < SLOW {
            return;
        }
        tracing::warn!(
            conversation = %self.conversation,
            capability = %self.capability,
            kind = self.kind.as_deref().unwrap_or("-"),
            elapsed_ms = elapsed.as_millis() as u64,
            prepare_ms = self.prepared.map(|d| d.as_millis() as u64),
            finished = self.finished,
            "agent callback was slow"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_short_identifier_kind_is_logged() {
        assert_eq!(
            kind(&json!({"kind": "thread_delivery"})).as_deref(),
            Some("thread_delivery")
        );
        assert_eq!(kind(&json!({"kind": "drop table; --"})), None);
        assert_eq!(kind(&json!({"kind": "x".repeat(41)})), None);
        assert_eq!(kind(&json!({"id": "1"})), None);
    }

    #[test]
    fn an_abandoned_slow_call_is_logged_as_unfinished() {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = buffer.clone();
        crate::logging::keep_log_lines_for_captures();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || Sink(sink.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let mut call =
                SlowCall::start(Uuid::nil(), "workspace.context", &json!({"kind": "thread"}));
            call.started -= Duration::from_secs(31);
            call.prepared();
            // Dropped without `finished()`, as when the caller gives up and the
            // handler future is cancelled.
        });
        let log = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        assert!(log.contains("agent callback was slow"), "{log}");
        assert!(log.contains("capability=workspace.context"), "{log}");
        assert!(log.contains("kind=\"thread\""), "{log}");
        assert!(log.contains("finished=false"), "{log}");
    }

    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
