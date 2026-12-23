//! Whether Chief is running a shell command, which an update would cut off.
//!
//! A command runs inside the sandbox and makes no call through this owner, so a workspace
//! looks quiet while one runs. Its agent says how many are running
//! (`crate::minion::Health`). An agent from before 24 December 2026 does not say, and an
//! answer that fails or takes too long says nothing: the update then goes ahead.
use crate::minion::{HEALTH_PATH, Health};
use crate::sandbox_owner::{Owner, Record};
use serde_json::json;
use std::time::{Duration, Instant};

/// The longest an update waits for a command, counted from the agent's last call. The
/// agent stops a command after 30 minutes, so this passes only when that failed.
const LIMIT: Duration = Duration::from_secs(35 * 60);
/// How often a waiting owner asks. Each question opens a connection through sandbox
/// access, which counts against the installation's budget.
const ASK_EVERY: Duration = Duration::from_secs(30);
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// An update that waits for a command of one generation.
pub(in crate::sandbox_owner) struct Wait {
    generation: i64,
    asked: Instant,
}

#[cfg(test)]
impl Wait {
    /// Makes the next question due without waiting for it.
    pub(in crate::sandbox_owner) fn ask_now(&mut self) {
        self.asked -= ASK_EVERY;
    }
}

impl Owner {
    /// Whether an update of this quiet workspace waits, because a command is running.
    /// `quiet_seconds` is the time since the agent's last call; without one the update
    /// does not depend on a quiet workspace, and nothing is asked.
    pub(super) async fn waits_for_command(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
        quiet_seconds: Option<i64>,
    ) -> bool {
        let Some(quiet) = quiet_seconds else {
            return false;
        };
        let waiting = self
            .command_waits
            .get(key)
            .filter(|wait| wait.generation == generation);
        let was_waiting = waiting.is_some();
        let limit = quiet >= LIMIT.as_secs() as i64;
        if !limit && waiting.is_some_and(|wait| wait.asked.elapsed() < ASK_EVERY) {
            return true;
        }
        let running = if limit {
            0
        } else {
            self.running_commands(record.port).await
        };
        if running > 0 {
            let asked = Instant::now();
            self.command_waits
                .insert(key.to_owned(), Wait { generation, asked });
            if !was_waiting {
                self.store
                    .record(json!({"event": "update_waits_for_command", "subject": key,
                    "generation": generation, "running": running, "agentQuietSeconds": quiet}));
            }
            return true;
        }
        self.command_waits.remove(key);
        if was_waiting {
            self.store
                .record(json!({"event": "update_wait_over", "subject": key,
                "generation": generation, "agentQuietSeconds": quiet,
                "reason": if limit { "limit" } else { "no command running" }}));
        }
        false
    }

    async fn running_commands(&self, port: u16) -> u32 {
        let answer = async {
            self.http
                .get(format!("http://127.0.0.1:{port}{HEALTH_PATH}"))
                .timeout(ANSWER_WITHIN)
                .send()
                .await?
                .error_for_status()?
                .json::<Health>()
                .await
        };
        match answer.await {
            Ok(health) => health.running_commands.unwrap_or(0),
            Err(error) => {
                tracing::warn!(port, %error, "agent did not say whether a command is running");
                0
            }
        }
    }
}
