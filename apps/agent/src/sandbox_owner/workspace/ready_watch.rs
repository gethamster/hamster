//! An alert when a team workspace that should run has had no ready sandbox for longer
//! than [`NOT_READY_ALERT`]: three hosted tenants lost Chief's workspace on an image
//! update and nobody heard of it until people asked (30 Nov 2026).
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a team workspace may want to run without serving before the owner alerts.
pub(in crate::sandbox_owner) const NOT_READY_ALERT: Duration = Duration::from_secs(10 * 60);
/// How long a parked team workspace waits before the owner tries it again by itself.
pub(in crate::sandbox_owner) const PARK_LAPSE: Duration = Duration::from_secs(15 * 60);
/// What a person must do when the agent a workspace moved to does not serve. Nothing
/// replaces it by itself then (`Owner::replaceable`): that would cost it its files.
const AGENT_DOWN: &str = ". It has not served since it moved to a new agent. Its files are kept, but it stays down until you install an agent release that starts. Do not go back to a release from before 23 December 2026: it deletes kept disks";

/// What the watch says about one observation.
#[derive(Debug, PartialEq)]
pub(in crate::sandbox_owner) enum Watch {
    Quiet,
    /// The workspace has not been ready for this long: alert once.
    Alert(Duration),
    /// The workspace serves again after an alert.
    Recovered(Duration),
}

/// When each team workspace was first seen wanting to run without serving, and whether
/// its outage was alerted.
#[derive(Default)]
pub(in crate::sandbox_owner) struct ReadyWatch {
    since: HashMap<String, (Instant, bool)>,
}

/// Whether Studio's desired state says the workspace should serve and does not.
fn not_ready(want: &str, phase: &str) -> bool {
    want == "run" && matches!(phase, "requested" | "starting" | "lost" | "suspended")
}

impl ReadyWatch {
    pub(in crate::sandbox_owner) fn observe(
        &mut self,
        key: &str,
        want: &str,
        phase: &str,
        now: Instant,
    ) -> Watch {
        if !not_ready(want, phase) {
            return match self.since.remove(key) {
                Some((since, true)) => Watch::Recovered(now.saturating_duration_since(since)),
                _ => Watch::Quiet,
            };
        }
        let (since, alerted) = self.since.entry(key.to_owned()).or_insert((now, false));
        let down = now.saturating_duration_since(*since);
        if *alerted || down < NOT_READY_ALERT {
            return Watch::Quiet;
        }
        *alerted = true;
        Watch::Alert(down)
    }

    /// Forgets the workspaces Studio no longer reports.
    pub(in crate::sandbox_owner) fn retain(&mut self, reported: &[String]) {
        self.since.retain(|key, _| reported.contains(key));
    }
}

impl crate::sandbox_owner::Owner {
    /// Alerts once when a team workspace has wanted to run without a ready sandbox for
    /// [`NOT_READY_ALERT`], and journals when it serves again.
    pub(in crate::sandbox_owner) fn watch_workspace_ready(
        &mut self,
        key: &str,
        env: &serde_json::Value,
    ) {
        let want = env["want"].as_str().unwrap_or_default();
        let phase = env["phase"].as_str().unwrap_or_default();
        match self.ready_watch.observe(key, want, phase, Instant::now()) {
            Watch::Quiet => {}
            Watch::Alert(down) => {
                let minutes = down.as_secs() / 60;
                let project = key.strip_prefix("workspace:").unwrap_or(key);
                let waits = self.start_waits.reason(project);
                let record = self.store.records.get(key);
                let moving = record.is_some_and(|record| record.agent_update);
                let sandbox = record.map_or_else(String::new, |r| format!(" ({})", r.name));
                let message = format!(
                    "project {project}: the team workspace{sandbox} has had no ready sandbox for {minutes} minutes (phase {phase}, generation {}{waits}){}",
                    env["generation"],
                    if moving && waits.is_empty() {
                        AGENT_DOWN
                    } else {
                        ""
                    }
                );
                tracing::error!(subject = key, minutes, phase, "{message}");
                self.store
                    .record(serde_json::json!({"event": "workspace_not_ready_alert",
                    "subject": key, "phase": phase, "generation": env["generation"],
                    "downSeconds": down.as_secs()}));
                self.alerts.send("workspace_not_ready", key, &message);
            }
            Watch::Recovered(down) => {
                self.store
                    .record(serde_json::json!({"event": "workspace_ready_again",
                    "subject": key, "downSeconds": down.as_secs()}));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_without_a_ready_sandbox_for_ten_minutes_alerts_once() {
        let mut watch = ReadyWatch::default();
        let start = Instant::now();
        assert_eq!(watch.observe("w", "run", "lost", start), Watch::Quiet);
        let minute = Duration::from_secs(60);
        assert_eq!(
            watch.observe("w", "run", "starting", start + 9 * minute),
            Watch::Quiet
        );
        assert_eq!(
            watch.observe("w", "run", "lost", start + 10 * minute),
            Watch::Alert(10 * minute)
        );
        assert_eq!(
            watch.observe("w", "run", "lost", start + 30 * minute),
            Watch::Quiet,
            "one alert per outage"
        );
        assert_eq!(
            watch.observe("w", "run", "active", start + 31 * minute),
            Watch::Recovered(31 * minute)
        );
        assert_eq!(
            watch.observe("w", "run", "lost", start + 32 * minute),
            Watch::Quiet,
            "a new outage starts its own clock"
        );
    }

    #[test]
    fn a_workspace_asked_to_sleep_or_serving_never_alerts() {
        let mut watch = ReadyWatch::default();
        let start = Instant::now();
        let late = start + NOT_READY_ALERT * 3;
        for (want, phase) in [("sleep", "suspended"), ("run", "active"), ("stop", "lost")] {
            watch.observe(want, want, phase, start);
            assert_eq!(watch.observe(want, want, phase, late), Watch::Quiet);
        }
        watch.observe("gone", "run", "lost", start);
        watch.retain(&[]);
        assert_eq!(watch.observe("gone", "run", "lost", late), Watch::Quiet);
    }
}
