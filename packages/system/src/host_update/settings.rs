//! Settings uses the existing updater process and its maintenance lease.
use super::{
    engine::{Desired, Engine, Hold},
    plan::Request as PlanRequest,
};
use crate::update_settings::{self as wire, Action, Schedule, Status};
use anyhow::{Context, Result, ensure};
use chrono::{Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    schedule: Schedule,
    last_night: Option<String>,
    status: Status,
    #[serde(default)]
    automatic: bool,
}
impl Engine<'_> {
    fn publish_settings(&self, settings: &mut Settings) -> Result<()> {
        settings.status.schedule = settings.schedule.clone();
        settings.status.automatic_updates = settings.automatic;
        let selection = self.state.selection()?;
        settings.status.track = selection.track.unwrap_or_default();
        settings.status.installed_track =
            selection.current.as_ref().and_then(|current| current.track);
        settings.status.manifest_digest = selection
            .current
            .as_ref()
            .and_then(|current| current.manifest_digest.clone());
        settings.status.feature_flags = selection
            .current
            .as_ref()
            .map(|current| current.feature_flags.clone())
            .unwrap_or_default();
        settings.status.artifact_digests = selection
            .current
            .as_ref()
            .map(|current| {
                current
                    .artifacts
                    .iter()
                    .map(|(id, pin)| (id.clone(), pin.sha256.clone()))
                    .collect()
            })
            .unwrap_or_default();
        settings.status.updated_at = Utc::now().timestamp();
        self.state.write("settings.json", settings)?;
        let dir = wire::inbox(&self.config.state_dir)?;
        wire::write(&dir, "status.json", &settings.status, false)
    }
    pub(super) fn settings_progress(&self, phase: &str, services: &[String]) -> Result<()> {
        if let Some(mut settings) = self.state.read::<Settings>("settings.json")? {
            if !matches!(
                settings.status.phase.as_str(),
                "checking" | "downloading" | "restarting" | "verifying"
            ) {
                return Ok(());
            }
            settings.status.phase = phase.into();
            settings.status.services = services.to_vec();
            self.publish_settings(&mut settings)?;
        }
        Ok(())
    }
    pub(super) fn settings_recovery(&self) -> Result<()> {
        if self.config.settings_updates_enabled
            && let Some(mut settings) = self.state.read::<Settings>("settings.json")?
        {
            settings.status.phase = "recovery_required".into();
            settings.status.error = Some("The updater was interrupted. Recover with system update --rollback before retrying.".into());
            self.publish_settings(&mut settings)?;
        }
        Ok(())
    }
    /// Called with the existing poller's lease, after fleet maintenance and recovery checks.
    /// No service identity gains access to updater controls, executables, or private receipts.
    pub(super) fn settings_tick(&self, desired: &Desired) -> Result<Option<Value>> {
        if !self.config.settings_updates_enabled {
            return Ok(None);
        }
        if !self.config.state_dir.join("data/system-update").is_dir() {
            if self.state.read::<Settings>("settings.json")?.is_none() && !desired.paused {
                let result =
                    self.apply_desired_locked(desired, &self.settings_manifest(desired)?)?;
                // Publish the installed policy before a client first opens Settings.
                // Check the existing data capability before persisting the saved policy.
                let _dir = wire::inbox(&self.config.state_dir)?;
                let mut settings = Settings {
                    automatic: true,
                    ..Settings::default()
                };
                settings.status.phase = result["status"].as_str().unwrap_or("ready").into();
                settings.status.installed = self.status()?.get("current").cloned();
                self.publish_settings(&mut settings)?;
                return Ok(Some(result));
            }
            return Ok(Some(
                json!({"status":"held","reason":"installation updates are paused or waiting for its saved update policy"}),
            ));
        }
        let dir = wire::inbox(&self.config.state_dir)?;
        let request = wire::read::<wire::Request>(&dir, "request.json")?;
        let saved = self.state.read::<Settings>("settings.json")?;
        let mut settings = saved.unwrap_or_else(|| Settings {
            automatic: true,
            ..Settings::default()
        });
        if settings.status.phase == "recovery_required"
            && !self.state.path("journal.json")?.exists()
        {
            settings.status.phase = "failed".into();
            settings.status.error =
                Some("Recovery completed. Check for updates again before retrying.".into());
            self.publish_settings(&mut settings)?;
        }
        if let Some(request) = request {
            request.validate()?;
            if settings.status.request_id != Some(request.id) {
                settings.status.request_id = Some(request.id);
                settings.status.error = None;
                settings.status.services.clear();
                settings.status.phase = "checking".into();
                self.publish_settings(&mut settings)?;
                let result = (|| -> Result<()> {
                    match request.action {
                        Action::Automatic {} => {
                            settings.automatic = true;
                            settings.status.phase = "saved".into();
                        }
                        Action::Schedule { schedule } => {
                            schedule.validate()?;
                            settings.schedule = schedule;
                            settings.automatic = false;
                            settings.status.phase = "saved".into();
                        }
                        Action::Track { track } => {
                            self.select_track_locked(track)?;
                            settings.status.available = None;
                            settings.status.phase = "saved".into();
                        }
                        Action::Check {} => {
                            self.initialise()?;
                            let plan = self.settings_plan(desired)?;
                            settings.status.installed = self.status()?.get("current").cloned();
                            settings.status.available = Some(plan);
                            settings.status.phase = "checked".into();
                        }
                        Action::Install {
                            release_id,
                            catalog_sha256,
                        } => {
                            ensure!(
                                !desired.paused,
                                "installation updates are paused by its administrator"
                            );
                            let checked = settings
                                .status
                                .available
                                .as_ref()
                                .context("check for updates before installing")?;
                            ensure!(
                                checked["release_id"] == release_id
                                    && checked["catalog_sha256"] == catalog_sha256,
                                "the checked release changed; check for updates again"
                            );
                            let track_digest = checked
                                .get("manifest_digest")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            let track = self.desired_track(desired)?;
                            let uri = self.source.immutable_manifest_uri(
                                &release_id,
                                &self.config.update_manifest_uri,
                            )?;
                            let plan = if let Some(digest) = &track_digest {
                                self.plan_track_locked(track, &desired.pins, Some(digest))?
                                    .context("checked track manifest unavailable")?
                            } else {
                                self.plan_locked(&uri, &PlanRequest::default(), &desired.pins)?
                            };
                            ensure!(
                                plan["catalog_sha256"] == catalog_sha256,
                                "update selection changed; check for updates again"
                            );
                            settings.status.phase = "downloading".into();
                            self.publish_settings(&mut settings)?;
                            self.state.remove("held-release.json")?;
                            if let Some(digest) = &track_digest {
                                self.apply_track_locked(track, &desired.pins, Some(digest))?
                                    .context("checked track manifest unavailable")?;
                            } else {
                                self.apply_locked(&uri, &PlanRequest::default(), &desired.pins)?;
                            }
                            // Transaction progress may have been persisted while Studio was restarting.
                            settings = self
                                .state
                                .read("settings.json")?
                                .context("settings progress missing")?;
                            settings.status.installed = self.status()?.get("current").cloned();
                            settings.status.available = None;
                            settings.status.phase = "ready".into();
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    settings.status.phase = if waiting(&error) {
                        // The checked release stays on offer to install again.
                        "checked"
                    } else if self.state.path("journal.json")?.exists() {
                        "recovery_required"
                    } else {
                        "failed"
                    }
                    .into();
                    settings.status.error = Some(format!("{error:#}").chars().take(2048).collect());
                }
                self.publish_settings(&mut settings)?;
            } else if matches!(
                settings.status.phase.as_str(),
                "checking" | "downloading" | "restarting" | "verifying"
            ) {
                settings.status.phase = if self.state.path("journal.json")?.exists() {
                    "recovery_required"
                } else {
                    "failed"
                }
                .into();
                settings.status.error = Some("The updater was interrupted. Inspect system update --status and recover with system update --rollback before retrying.".into());
                self.publish_settings(&mut settings)?;
            }
            dir.remove_file("request.json")?;
            return Ok(Some(
                json!({"status":if matches!(settings.status.phase.as_str(), "ready" | "failed" | "recovery_required") { &settings.status.phase } else { "held" },"reason":settings.status.error,"update_phase":settings.status.phase}),
            ));
        }
        if desired.paused {
            return Ok(Some(
                json!({"status":"held","reason":"installation updates paused"}),
            ));
        }
        let now = Utc::now();
        let night = now.format("%Y-%m-%d").to_string();
        if !settings.automatic
            && !night_due(
                &settings.schedule,
                settings.last_night.as_deref(),
                &night,
                now.hour() * 60 + now.minute(),
            )
        {
            return Ok(Some(
                json!({"status":"held","reason":"waiting for a manual update or the configured nightly time"}),
            ));
        }
        let prior_night = settings.last_night.replace(night);
        settings.status.request_id = None;
        settings.status.error = None;
        settings.status.phase = "checking".into();
        self.publish_settings(&mut settings)?;
        let result = self.apply_desired_locked(desired, &self.settings_manifest(desired)?);
        settings = self
            .state
            .read("settings.json")?
            .context("settings progress missing")?;
        match result {
            Ok(value) => {
                settings.status.phase = "ready".into();
                settings.status.installed = self.status()?.get("current").cloned();
                settings.status.available = None;
                self.publish_settings(&mut settings)?;
                Ok(Some(value))
            }
            Err(error) => {
                if waiting(&error) {
                    // Nothing was installed or stopped. The phase reads `checked`, though this
                    // path stores no release to install; a nightly update may try again tonight.
                    settings.status.phase = "checked".into();
                    settings.last_night = prior_night;
                } else {
                    settings.status.phase = if self.state.path("journal.json")?.exists() {
                        "recovery_required"
                    } else {
                        "failed"
                    }
                    .into();
                }
                settings.status.error = Some(format!("{error:#}").chars().take(2048).collect());
                self.publish_settings(&mut settings)?;
                Ok(Some(
                    json!({"status":if matches!(settings.status.phase.as_str(), "ready" | "failed" | "recovery_required") { &settings.status.phase } else { "held" },"reason":settings.status.error,"update_phase":settings.status.phase}),
                ))
            }
        }
    }
    fn settings_plan(&self, desired: &Desired) -> Result<Value> {
        if let Some(plan) = self.plan_track_locked(
            self.desired_track(desired)?,
            &desired.pins,
            desired.candidate_digest.as_deref(),
        )? {
            return Ok(plan);
        }
        self.plan_locked(
            &self.settings_manifest(desired)?,
            &PlanRequest::default(),
            &desired.pins,
        )
    }
    fn settings_manifest(&self, desired: &Desired) -> Result<String> {
        if desired.channel == "candidate" {
            super::model::channel_object(&self.config.update_manifest_uri, "candidate")
        } else {
            self.source
                .channel_manifest_uri(&self.config.update_manifest_uri)
        }
    }
}
fn night_due(schedule: &Schedule, last: Option<&str>, today: &str, minute: u32) -> bool {
    schedule.enabled && last != Some(today) && minute >= u32::from(schedule.minute_utc)
}
/// A hold that clears on its own, which Settings shows without reporting a failure.
fn waiting(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<Hold>(), Some(Hold::Wait(_)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nightly_is_opt_in_and_runs_once_per_utc_day() {
        let mut schedule = Schedule {
            enabled: false,
            minute_utc: 180,
        };
        assert!(!night_due(&schedule, None, "2026-10-31", 240));
        schedule.enabled = true;
        assert!(!night_due(&schedule, None, "2026-10-31", 179));
        assert!(night_due(&schedule, None, "2026-10-31", 180));
        assert!(!night_due(&schedule, Some("2026-10-31"), "2026-10-31", 240));
        assert!(night_due(&schedule, Some("2026-10-30"), "2026-10-31", 240));
    }
}
