//! When a team workspace moves to the installed team-workspace image.
//!
//! A workspace is replaced (its files copied into a new sandbox, `promotion.rs`) only
//! when its **workspace image revision** changes. The revision is declared, not
//! measured: an image digest changes on every rebuild (the release build labels each
//! image with its commit), whether or not anything a workspace uses changed.
//!
//! A team workspace takes four things from its image:
//! - the sandbox contract (`sandboxes/environments/contract`): what the image offers
//!   the delivered agent, with the launcher at `/usr/local/bin/system-agent`;
//! - `kata-workspace`, which copies a workspace between sandboxes;
//! - the operating system base and `rg`;
//! - on the Kata runtime, the guest layer of `oss-openshell-kata`.
//!
//! It takes no toolchains (those are in the thread image) and no agent (the owner
//! delivers the installed release's agent at every start, `agent_bundle.rs`).
//!
//! The revision has two parts:
//! - the sandbox contract the installed agent needs. A release that changes it
//!   changes the revision by itself;
//! - [`WORKSPACE_IMAGE_REVISION`]. Raise it in the change that must reach running
//!   workspaces: a new operating system base, a fixed `kata-workspace` or Kata guest
//!   layer. This is how a security fix in the image reaches workspaces.
//!
//! A workspace with another revision is behind. The owner never ends all of them at a
//! release:
//! - a serving workspace is replaced once Studio has seen it quiet for
//!   [`QUIET`], or after [`LIMIT`] behind if it is never quiet;
//! - the owner ends one workspace at a time for its image, so a copy that fails holds
//!   back the others, which keep serving;
//! - a workspace that starts a generation for another reason (it was lost) is replaced
//!   at that start; a stopped workspace wakes in place and is replaced when next quiet.
//!
//! - an update whose copy fails into `MOVE_COPY_FAILURES` sandboxes is given up: the
//!   planned target is deleted and the current sandbox restarts on its own image
//!   (Foundry, 1 Dec 2026: Chief's workspace parked for an hour on a copy over the
//!   helper's limits). The update is retried after [`HOLD`], or at once for another
//!   installed revision;
//! - an update is also given up after its creates were refused three times in a
//!   row, or its source did not start in [`SOURCE_NOT_READY_LIMIT`] attempts in a row
//!   (hosted p2923bad and p55f, 30 Nov 2026). A source that never starts is replaced
//!   from scratch instead of restarted, and its disk is kept for 7 days (`cleanup.rs`).
//!   Each move has its own request identity, so its target names wrap within the
//!   provider's bound instead of running out;
//! - before it ends a workspace for its image, at a quiet check or at a start, the
//!   owner checks that the files fit one copy (`image_copy_fits`). A workspace that
//!   does not fit keeps serving on its image, held, and the owner alerts. A
//!   stopped workspace wakes in place and is checked when it next serves quiet.
//! - Studio must have copied every transcript. If it is still starting, the owner
//!   rechecks for [a short window](STARTUP_RETRY_WINDOW) before falling back to
//!   recovery. A real copy failure defers the update for [an hour](RETRY).
//!
//! A record from an owner that tracked image digests, or none, is taken to be at the
//! installed revision: the first owner with this rule replaces nothing.
use crate::sandbox_owner::delivery::docker_move::MOVE_COPY_FAILURES;
use crate::sandbox_owner::placement::HelperRefused;
use crate::sandbox_owner::{
    Loss, Owner, RECHECK_INTERVAL, Record, agent_bundle::SandboxAgent, state,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The part of the workspace image revision that is not the sandbox contract.
/// `tests::revision_names_the_pinned_base` fails when the pinned inputs below change
/// without a decision about this number.
///
/// 2: the normal-runtime image's `docker` asks to move the workspace to its Kata guest
/// (the Docker request wrapper, `.dagger/src/system_build/environments.py`).
/// 3: `team-workspace-base` carries `chrome-headless-shell` and its runtime libraries for
/// Chief's local prototype poster snapshots.
pub const WORKSPACE_IMAGE_REVISION: u32 = 3;

/// The pinned image inputs [`WORKSPACE_IMAGE_REVISION`] was last decided for, as
/// `sandboxes/environments/Dockerfile` names them.
#[cfg(test)]
const PINNED: [&str; 2] = [
    "FROM nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378 AS os",
    "ADD https://github.com/gethamster/oss-openshell-kata.git#83a41b1fcc39e3c43f38eaaf15e750fb140eedbe /src",
];

/// How long Studio must have seen a workspace quiet before its image is replaced: the
/// signal a new agent waits for (`AGENT_UPGRADE_QUIET`).
const QUIET: Duration = super::AGENT_UPGRADE_QUIET;
/// The longest a serving workspace stays behind when it is never quiet.
const LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a workspace keeps its image after an update of it was given up. The
/// harness state the copy failed on shrinks with idle retention, so a later copy can
/// pass; each attempt ends the workspace only when it is quiet.
const HOLD: Duration = LIMIT;
/// How long a copy check that failed for another reason than the helper's refusal
/// (the sandbox did not answer, say) holds the update.
const RETRY: Duration = Duration::from_secs(60 * 60);
/// A lost workspace may need this owner to restart it before it can serve any
/// transcripts. Give an already-starting session three rechecks, then recover.
const STARTUP_RETRY_WINDOW: Duration = Duration::from_secs(15);
const STARTUP_HOLD: Duration = Duration::from_secs(60);

#[derive(PartialEq)]
pub(super) enum ImageCopy {
    Ready,
    Waiting,
    Held,
}

/// Studio reports per-conversation errors as text. A mixed or malformed response
/// must not hide a real copy failure behind another session's startup.
fn startup_only(unsynced: &[Value]) -> bool {
    !unsynced.is_empty() && unsynced.iter().all(|item| {
        matches!(
            item["error"].as_str(),
            Some(
                "The agent session is starting. Retry with the same operation ID."
                    | "Chief's workspace is recovering. An automatic start attempt is in progress."
            )
        )
    })
}

fn copy_error(unsynced: &[Value]) -> String {
    if unsynced.is_empty() {
        return "missing transcript copy results".to_owned();
    }
    let errors = unsynced
        .iter()
        .map(|item| {
            format!(
                "{} ({})",
                item["conversationId"].as_str().unwrap_or("?"),
                item["error"].as_str().unwrap_or("unknown")
            )
        })
        .collect::<Vec<_>>();
    format!(
        "{} conversation transcripts not copied: {}",
        errors.len(),
        errors.join("; ")
    )
}

/// Attempts in a row whose source did not start, after which an image update is
/// given up. Each attempt starts the source and, after a failure, stops it again, so
/// a source in a lasting error (hosted p55f, `ProvisioningTimedOut`) is restarted in
/// place instead, where repeated losses replace it from its checkpoint.
pub(in crate::sandbox_owner) const SOURCE_NOT_READY_LIMIT: u32 = 5;
/// How long an ended workspace may take to record its replacement before the owner
/// stops holding the others back for it.
const BEGIN: Duration = Duration::from_secs(300);

/// The revision the installed release wants every team workspace at.
pub fn installed(agent: Option<&SandboxAgent>) -> String {
    let contract = agent.map_or_else(|| "none".to_owned(), |agent| agent.contract.to_string());
    format!("contract-{contract}/workspace-{WORKSPACE_IMAGE_REVISION}")
}

/// A record written before revisions were declared: an image digest, or nothing.
fn undeclared(revision: Option<&str>) -> bool {
    revision.is_none_or(|revision| revision.starts_with("sha256:"))
}

/// Whether a given-up update to `installed` still holds the workspace on its image.
fn held(hold: Option<&state::ImageHold>, installed: &str, now: u64) -> bool {
    hold.is_some_and(|hold| {
        hold.revision == installed
            && now.saturating_sub(hold.since) < hold.seconds.unwrap_or(HOLD.as_secs())
    })
}

/// Whether a workspace that is behind is replaced now.
fn due(quiet_seconds: Option<i64>, behind_seconds: u64) -> bool {
    quiet_seconds.is_some_and(|quiet| quiet >= QUIET.as_secs() as i64)
        || behind_seconds >= LIMIT.as_secs()
}

pub(in crate::sandbox_owner) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Owner {
    /// Whether a workspace's recorded revision is not the installed one. A record with
    /// no declared revision is first taken to be at the installed one.
    pub(in crate::sandbox_owner) fn workspace_image_behind(&mut self, key: &str) -> bool {
        let Some(installed) = self.config.workspace_image_revision.clone() else {
            return false;
        };
        let Some(record) = self.store.records.get(key) else {
            return false;
        };
        if !key.starts_with("workspace:") || record.sandbox_id.is_none() {
            return false;
        }
        let recorded = record.workspace_image_revision.clone();
        if !undeclared(recorded.as_deref()) {
            return recorded.as_ref() != Some(&installed)
                && !held(record.image_update_held.as_ref(), &installed, now());
        }
        let adopted = self.store.update(key, |record| Record {
            workspace_image_revision: Some(installed.clone()),
            ..record
        });
        match adopted {
            Ok(_) => self.store.record(
                json!({"event": "workspace_image_revision_adopted", "subject": key,
                "from": recorded, "revision": installed}),
            ),
            Err(error) => self.store.record(
                json!({"event": "workspace_image_revision_unsaved", "subject": key,
                "error": format!("{error:#}")}),
            ),
        }
        false
    }

    /// Ends a serving workspace whose image is behind, when that is due and no other
    /// workspace is being replaced for its image. Recovery then copies it into a
    /// sandbox from the installed image. True when the generation was ended.
    pub(in crate::sandbox_owner) async fn replace_workspace_image(
        &mut self,
        key: &str,
        generation: i64,
        quiet_seconds: Option<i64>,
    ) -> bool {
        if !self.workspace_image_behind(key) {
            // An installed revision that returned to the recorded one starts no clock.
            if self.store.records.get(key).is_some_and(|record| {
                record.image_behind_since.is_some() || record.image_transcript_retry.is_some()
            }) {
                let _ = self.store.update(key, |record| Record {
                    image_behind_since: None,
                    image_transcript_retry: None,
                    ..record
                });
            }
            return false;
        }
        // A generation that is still booting is not serving yet; it is checked again.
        if self.booting.contains_key(key) {
            return false;
        }
        let Some(record) = self.store.records.get(key).cloned() else {
            return false;
        };
        let since = match record.image_behind_since {
            Some(since) => since,
            None => {
                let since = now();
                let saved = self.store.update(key, |record| Record {
                    image_behind_since: Some(since),
                    ..record
                });
                if saved.is_ok() {
                    self.store
                        .record(json!({"event": "workspace_image_behind", "subject": key,
                        "generation": generation, "from": record.workspace_image_revision,
                        "to": self.config.workspace_image_revision}));
                }
                since
            }
        };
        if !due(quiet_seconds, now().saturating_sub(since))
            || self.replacing_another(key)
            || self
                .waits_for_command(key, &record, generation, quiet_seconds)
                .await
            || self.prepare_image_copy(key, &record, generation).await != ImageCopy::Ready
            // Asked again as the last step before the end: the copy took time.
            || self
                .waits_for_command(key, &record, generation, quiet_seconds)
                .await
        {
            return false;
        }
        self.image_replacement = Some((key.to_owned(), Instant::now()));
        let reason = "workspace image revision changed";
        // A refused loss may leave this generation serving and writing more turns.
        let ended = self
            .lose(key, &record, generation, reason, Loss::Planned)
            .await;
        if let Err(error) = self.store.update(key, |record| Record {
            image_transcripts_generation: ended.then_some(generation),
            image_transcript_retry: None,
            ..record
        }) {
            self.store
                .record(json!({"event": "workspace_transcript_copy_unsaved",
                "subject": key, "generation": generation, "error": format!("{error:#}")}));
        }
        true
    }

    /// Retry on subsequent owner passes so other workspaces can keep starting.
    /// Never promote or reboot a workspace while its transcript copy is pending.
    pub(super) async fn prepare_image_copy(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
    ) -> ImageCopy {
        let retry = record
            .image_transcript_retry
            .as_ref()
            .filter(|r| r.generation == generation);
        let started = now();
        if retry.is_some_and(|r| started < r.retry_at && started < r.deadline) {
            return ImageCopy::Waiting;
        }
        if !self.image_copy_fits(key, record).await {
            return ImageCopy::Held;
        }
        if record.image_transcripts_generation == Some(generation) {
            return ImageCopy::Ready;
        }

        let operation_id = retry.map_or_else(
            || uuid::Uuid::new_v4().to_string(),
            |r| r.operation_id.clone(),
        );
        let (error, startup) = match self.copy_transcripts(key, &operation_id).await {
            Ok(answer) if answer["synced"] == true => return ImageCopy::Ready,
            Ok(answer) => {
                let unsynced = answer["unsynced"].as_array().map_or(&[][..], Vec::as_slice);
                (copy_error(unsynced), startup_only(unsynced))
            }
            Err(error) => (format!("{error:#}"), false),
        };
        let at = now();
        let deadline = retry.map_or(at + STARTUP_RETRY_WINDOW.as_secs(), |r| r.deadline);
        if startup && at < deadline {
            let retry_at = (at + RECHECK_INTERVAL.as_secs()).min(deadline);
            self.store
                .record(json!({"event":"workspace_transcript_retry",
                "subject":key, "generation":generation, "retryAt":retry_at, "deadline":deadline}));
            if let Err(error) = self.store.update(key, |record| Record {
                image_update_held: None,
                image_transcript_retry: Some(state::TranscriptRetry {
                    generation,
                    operation_id,
                    retry_at,
                    deadline,
                }),
                ..record
            }) {
                self.store
                    .record(json!({"event":"workspace_transcript_retry_unsaved",
                    "subject":key, "error":format!("{error:#}")}));
            }
            return ImageCopy::Waiting;
        }
        // A workspace still lost at the deadline cannot finish starting without
        // the owner. Keep the source and try its image again once it has settled.
        let delay = if startup { STARTUP_HOLD } else { RETRY };
        let error = error.chars().take(400).collect::<String>();
        self.store
            .record(json!({"event": "workspace_transcripts_unsynced",
            "subject": key, "error": error}));
        let revision = self
            .config
            .workspace_image_revision
            .clone()
            .unwrap_or_default();
        let cause = format!("its transcripts were not copied: {error}");
        if let Err(saved) = self.hold_image_update(
            key,
            record,
            revision,
            Some(delay.as_secs()),
            "workspace_image_update_held",
            &cause,
        ) {
            self.store
                .record(json!({"event": "workspace_image_hold_unsaved",
                "subject": key, "error": format!("{saved:#}")}));
        }
        ImageCopy::Held
    }

    /// Why a workspace's image update must stop copying, if it must: copies into
    /// `MOVE_COPY_FAILURES` targets failed (a workspace over the copy tool's limits
    /// fails every time), the gateway refused its creates or its source did not start
    /// that many times in a row, or the next target would have no valid name.
    pub(in crate::sandbox_owner) fn image_update_exhausted(
        &self,
        record: &Record,
    ) -> Option<String> {
        let intent = record.promotion.as_ref()?;
        intent.workspace_image_revision.as_ref()?;
        if intent.refused_targets.len() >= MOVE_COPY_FAILURES {
            return Some(format!(
                "the workspace copy failed into {} sandboxes",
                intent.refused_targets.len()
            ));
        }
        if intent.refused_creates as usize >= MOVE_COPY_FAILURES {
            return Some(format!(
                "the gateway refused the copy target's create {} times in a row",
                intent.refused_creates
            ));
        }
        if intent.unready_sources >= SOURCE_NOT_READY_LIMIT {
            return Some(format!(
                "the workspace to copy from did not start in {} attempts in a row",
                intent.unready_sources
            ));
        }
        // Every attempt may need the next name, also a refused create that placed
        // nothing (hosted p2923bad parked at `-999` with no target, 30 Nov 2026).
        if crate::sandbox_owner::promotion::next_target(record, intent).is_err() {
            return Some("the image update ran out of sandbox names".into());
        }
        None
    }

    /// Ends an image update without its copy: deletes the planned target, if one was
    /// placed, and holds the workspace on its current image (see [`HOLD`]). Recovery
    /// then restarts the current sandbox in place, so the workspace keeps serving on
    /// its old image instead of parking.
    pub(in crate::sandbox_owner) async fn give_up_image_update(
        &mut self,
        key: &str,
        record: &Record,
        cause: &str,
    ) -> Result<()> {
        self.discard_move_target(key, record).await?;
        let revision = record
            .promotion
            .as_ref()
            .and_then(|intent| intent.workspace_image_revision.clone())
            .or_else(|| self.config.workspace_image_revision.clone())
            .unwrap_or_default();
        self.store.update(key, |record| Record {
            promotion: None,
            ..record
        })?;
        self.hold_image_update(
            key,
            record,
            revision,
            None,
            "workspace_image_update_given_up",
            cause,
        )
    }

    /// Checks, without stopping the workspace, that its files fit one copy by the
    /// pinned helper's rules and limits (`measure_workspace`). The source's own helper
    /// is not asked: an older one counts the agent harness's state, so a growing
    /// session store would hold every update. A failure holds the update and alerts:
    /// [`HOLD`] when the files are over a limit (the same answer until they change),
    /// [`RETRY`] for any other failure. The workspace keeps serving on its current
    /// image, and the check does not run again at every serving check.
    async fn image_copy_fits(&mut self, key: &str, record: &Record) -> bool {
        let Err(error) = self.measure_workspace(record).await else {
            return true;
        };
        let refused = error.downcast_ref::<HelperRefused>().is_some();
        let revision = self
            .config
            .workspace_image_revision
            .clone()
            .unwrap_or_default();
        let seconds = (!refused).then_some(RETRY.as_secs());
        let cause = format!("the workspace copy check failed: {error:#}");
        if let Err(saved) = self.hold_image_update(
            key,
            record,
            revision,
            seconds,
            "workspace_image_update_held",
            &cause,
        ) {
            self.store.record(
                json!({"event": "workspace_image_hold_unsaved", "subject": key,
                "error": format!("{saved:#}")}),
            );
        }
        false
    }

    /// Asks Studio to copy every transcript of the workspace (ADR 0008) before it is
    /// ended for its image. The error names each conversation it could not copy. A
    /// Studio without this action (before `studio-owner-api` level 12) refuses it, and
    /// the update waits for it.
    async fn copy_transcripts(&self, key: &str, operation_id: &str) -> Result<Value> {
        let project = key.strip_prefix("workspace:").context("not a workspace")?;
        self.api(json!({
            "action": "workspace_transcripts_sync",
            "projectId": project,
            "operationId": operation_id,
        }))
        .await
    }

    /// Holds a workspace on its current image and alerts (`alert.rs`).
    fn hold_image_update(
        &mut self,
        key: &str,
        record: &Record,
        revision: String,
        seconds: Option<u64>,
        event: &str,
        cause: &str,
    ) -> Result<()> {
        let since = now();
        self.store.update(key, |record| Record {
            image_behind_since: None,
            image_transcript_retry: None,
            image_update_held: Some(state::ImageHold {
                revision: revision.clone(),
                since,
                seconds,
            }),
            ..record
        })?;
        if self
            .image_replacement
            .as_ref()
            .is_some_and(|(replacing, _)| replacing == key)
        {
            self.image_replacement = None;
        }
        let cause = cause.chars().take(200).collect::<String>();
        let retry = seconds.unwrap_or(HOLD.as_secs());
        let from = record.workspace_image_revision.as_deref().unwrap_or("none");
        tracing::error!(
            subject = key,
            from,
            to = revision,
            retry_after_seconds = retry,
            error = %cause,
            "workspace image update held; the workspace keeps its current image"
        );
        self.alerts.send(
            event,
            key,
            &format!(
                "Team workspace {key} stays on image {from}, not {revision}, for {retry} s: {cause}"
            ),
        );
        self.store.record(json!({"event": event, "subject": key,
            "from": record.workspace_image_revision, "to": revision,
            "cause": cause, "retryAfterSeconds": retry}));
        Ok(())
    }

    /// Whether another workspace is being replaced for its image: its copy is
    /// recorded, or the owner ended it within [`BEGIN`] and its copy is not recorded yet.
    fn replacing_another(&self, key: &str) -> bool {
        let installed = self.config.workspace_image_revision.as_ref();
        let recorded = self.store.records.iter().any(|(other, record)| {
            other != key
                && record
                    .promotion
                    .as_ref()
                    .is_some_and(|intent| intent.workspace_image_revision.is_some())
        });
        let begun = self.image_replacement.as_ref().is_some_and(|(other, at)| {
            other != key
                && at.elapsed() < BEGIN
                && self
                    .store
                    .records
                    .get(other)
                    .is_some_and(|record| record.workspace_image_revision.as_ref() != installed)
        });
        recorded || begun
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_names_the_contract_and_the_declared_number() {
        let agent = SandboxAgent::fixture(&"a".repeat(64));
        assert_eq!(
            installed(Some(&agent)),
            format!("contract-1/workspace-{WORKSPACE_IMAGE_REVISION}")
        );
        assert_eq!(
            installed(None),
            format!("contract-none/workspace-{WORKSPACE_IMAGE_REVISION}")
        );
    }

    #[test]
    fn only_digests_and_missing_revisions_are_undeclared() {
        assert!(undeclared(None));
        assert!(undeclared(Some(&format!("sha256:{}", "a".repeat(64)))));
        assert!(!undeclared(Some(&installed(None))));
    }

    #[test]
    fn a_given_up_update_holds_only_its_own_revision_until_the_hold_ends() {
        let hold = state::ImageHold {
            revision: "image-2".into(),
            since: 1_000,
            seconds: None,
        };
        assert!(!held(None, "image-2", 1_000));
        assert!(held(Some(&hold), "image-2", 1_000));
        assert!(held(Some(&hold), "image-2", 1_000 + HOLD.as_secs() - 1));
        assert!(!held(Some(&hold), "image-2", 1_000 + HOLD.as_secs()));
        assert!(
            !held(Some(&hold), "image-3", 1_000),
            "a new revision tries at once"
        );
        let short = state::ImageHold {
            seconds: Some(RETRY.as_secs()),
            ..hold
        };
        assert!(held(Some(&short), "image-2", 1_000 + RETRY.as_secs() - 1));
        assert!(!held(Some(&short), "image-2", 1_000 + RETRY.as_secs()));
    }

    #[test]
    fn a_behind_workspace_is_due_when_quiet_or_after_the_limit() {
        assert!(!due(None, 0));
        assert!(!due(Some(299), LIMIT.as_secs() - 1));
        assert!(due(Some(300), 0));
        assert!(due(None, LIMIT.as_secs()));
        assert!(due(Some(0), LIMIT.as_secs()));
    }

    /// The operating system base and the workspace helper are pinned in the image
    /// recipe. A change to either is a change a running workspace may need.
    #[test]
    fn revision_names_the_pinned_base() {
        let recipe = format!(
            "{}/../../sandboxes/environments/Dockerfile",
            env!("CARGO_MANIFEST_DIR")
        );
        // A build that carries only the agent's sources has no recipe to compare.
        let Ok(recipe) = std::fs::read_to_string(recipe) else {
            return;
        };
        for line in PINNED {
            assert!(
                recipe.lines().any(|found| found.trim() == line),
                "sandboxes/environments/Dockerfile no longer has `{line}`. Update PINNED in \
                 workspace/image.rs. If running team workspaces must receive the change, \
                 also raise WORKSPACE_IMAGE_REVISION."
            );
        }
    }
}
