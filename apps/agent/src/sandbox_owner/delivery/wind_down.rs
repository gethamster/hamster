//! The owner's ask that a thread's agent turn end before a stop.
//!
//! Studio asks a thread environment to stop by moving it to `suspend_requested`, and waits
//! for the agent's turn to end, at most a grace period (Studio `team_work::stop_grace`). Once
//! per generation the owner runs `system-agent coding-wind-down <generation>` in the sandbox:
//! it ends a running coding session as a cancel does, so the turn that waits on it can save
//! its code and finish. A sandbox that started before the command existed refuses it; the
//! owner logs that and the grace period still bounds the stop.
use crate::sandbox_owner::Owner;
use serde_json::Value;
use std::time::Duration;

/// The longest the owner waits for the command: a cancel waits at most eight seconds for
/// each session's process, and the exec itself takes a few.
const BOUND: Duration = Duration::from_secs(30);

/// Runs the delivered agent's wind-down command; `$1` is the generation.
const COMMAND: &str = r#"agent=/var/lib/system-agent/current/bin/system-agent
[ -x "$agent" ] || agent=/sandbox/.system-agent/bin/system-agent
[ -x "$agent" ] || agent=/usr/local/bin/system-agent
exec "$agent" coding-wind-down "$1""#;

impl Owner {
    /// Asks generation `env["generation"]` of thread `key` to wind down, once.
    pub(in crate::sandbox_owner) async fn wind_down(&mut self, key: &str, env: &Value) {
        let Some(generation) = env["generation"].as_i64() else {
            return;
        };
        if self.wound_down.get(key) == Some(&generation) {
            return;
        }
        self.wound_down.insert(key.to_owned(), generation);
        let Some(record) = self.store.records.get(key).cloned() else {
            return;
        };
        let (Some(sandbox), Ok(authority)) = (record.sandbox_id.as_deref(), self.authority(key))
        else {
            return;
        };
        let command = ["/bin/sh", "-c", COMMAND, "coding-wind-down"]
            .map(str::to_owned)
            .into_iter()
            .chain([generation.to_string()])
            .collect();
        let asked = self
            .placement
            .exec(&authority, &record.name, sandbox, command, Vec::new());
        match tokio::time::timeout(BOUND, asked).await {
            Ok(Ok(())) => tracing::info!(
                thread = key,
                generation,
                "asked the thread's agent turn to end before its stop"
            ),
            Ok(Err(error)) => {
                tracing::warn!(thread = key, generation, error = %format!("{error:#}"),
                "the thread's agent turn could not be asked to end; its stop still ends it after the grace period")
            }
            Err(_) => tracing::warn!(
                thread = key,
                generation,
                "asking the thread's agent turn to end timed out; its stop still ends it after the grace period"
            ),
        }
    }
}
