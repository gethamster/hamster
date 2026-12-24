//! Provider work for one durable promotion, independent of the owner loop.
use super::backoff::StartWait;
use super::placement::{Phase, Trouble};
use super::promotion::{HELPER, definition_command, definitions_snapshot, transfer_recovery_error};
use super::{Record, placement::Authority, state::Promotion};
use crate::openshell::runtime::Runtime;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::Digest;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::task::JoinHandle;

/// An attempt that ended before anything ran in the target, because the source
/// could not be brought to a state it can be exported from. The target is as it was.
#[derive(Debug)]
pub(super) struct SourceNotReady;

impl std::fmt::Display for SourceNotReady {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the workspace to copy from is not ready")
    }
}

/// Whether a failed attempt says nothing against its target: the source was not
/// ready, Access refused a call because the tenant's calls for the minute were
/// spent, or the target waits for a node (the cluster is adding one) or to start. Any
/// other failure may have left the target in a state a second copy should not build on, so
/// that target is discarded. The owner bounds every wait for a node
/// (`Owner::bound_capacity_wait`, `Owner::end_waiting_move`).
pub(super) fn leaves_target_usable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SourceNotReady>().is_some()
        || error.downcast_ref::<StartWait>().is_some()
        || crate::openshell::rpc::rate_limited(error)
        || super::backoff::awaiting_capacity(error)
}

/// How one attempt ended without a committed copy.
#[derive(Debug)]
pub(super) struct Failed {
    pub(super) error: anyhow::Error,
    /// Whether the next copy may go into the same target (`leaves_target_usable`),
    /// decided from the error of the step that failed and from nothing added later.
    pub(super) target_usable: bool,
    /// Whether the target ran in this attempt, so that its wait for a node is over.
    pub(super) target_started: bool,
    /// Whether the attempt already tried to note the failed copy.
    noted: bool,
}

impl From<anyhow::Error> for Failed {
    fn from(error: anyhow::Error) -> Self {
        Self {
            target_usable: leaves_target_usable(&error),
            error,
            target_started: false,
            noted: false,
        }
    }
}

/// Notes of the targets a copy failed in, one empty file each beside the owner's
/// records. The transfer task writes the note at the moment the copy fails, because
/// the owner loop may never see that task end: the owner can stop first, or the
/// loop can drop the finished task when its workspace is not wanted for a moment.
/// The loop moves each note into the record (`PromotionCreate::reusable`) before it
/// decides whether a target takes another copy.
#[derive(Clone, Debug)]
pub(super) struct FailedCopies {
    directory: PathBuf,
}

impl FailedCopies {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            directory: root.join("promotion-failed-copies"),
        }
    }

    /// The note's file name: both parts of the target's identity, in a form that is
    /// safe as a file name whatever the provider calls its sandboxes.
    pub(super) fn name(target_name: &str, target_id: &str) -> String {
        format!(
            "{:x}",
            sha2::Sha256::digest(format!("{target_name}/{target_id}"))
        )
    }

    /// Writes the note. Writing it again changes nothing.
    fn record(&self, target_name: &str, target_id: &str) -> Result<()> {
        let first = !self.directory.try_exists()?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)?;
        if first && let Some(root) = self.directory.parent() {
            std::fs::File::open(root)?.sync_all()?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(self.directory.join(Self::name(target_name, target_id)))?
            .sync_all()?;
        std::fs::File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    /// Whether a copy into this target failed. A note that cannot be read counts as
    /// one: the target is then deleted, as every recorded target was before reuse.
    pub(super) fn noted(&self, target_name: &str, target_id: &str) -> bool {
        self.directory
            .join(Self::name(target_name, target_id))
            .try_exists()
            .unwrap_or(true)
    }

    /// Removes a note the record now holds. A note that stays is read again and
    /// changes nothing.
    pub(super) fn clear(&self, target_name: &str, target_id: &str) {
        let _ = std::fs::remove_file(self.directory.join(Self::name(target_name, target_id)));
    }

    /// Removes the notes of targets no record plans any more.
    pub(super) fn prune(&self, planned: &std::collections::HashSet<String>) {
        let Ok(notes) = std::fs::read_dir(&self.directory) else {
            return;
        };
        for note in notes.flatten() {
            if note
                .file_name()
                .to_str()
                .is_none_or(|name| !planned.contains(name))
            {
                let _ = std::fs::remove_file(note.path());
            }
        }
    }
}

pub(super) struct Transfer {
    pub(super) placement: Arc<dyn super::placement::Placement>,
    pub(super) source: Record,
    pub(super) intent: Promotion,
    pub(super) target_authority: Authority,
    pub(super) failed_copies: FailedCopies,
}

impl Transfer {
    /// Runs one attempt. A failure that condemns the target is noted durably, so the
    /// next attempt deletes that target whoever makes it. A failed copy is noted in
    /// `attempt`, before the source recovery; this covers every other failure.
    pub(super) async fn run(self) -> Result<(), Failed> {
        let Err(failed) = self.attempt().await else {
            return Ok(());
        };
        if failed.target_usable || failed.noted {
            return Err(failed);
        }
        Err(Failed {
            error: self.noted(failed.error),
            target_usable: false,
            target_started: failed.target_started,
            noted: true,
        })
    }

    /// Notes that a copy into the target failed, and says so in the error if the
    /// note could not be written.
    fn noted(&self, error: anyhow::Error) -> anyhow::Error {
        let Some(target_id) = self.intent.target_id.as_deref() else {
            return error;
        };
        match self
            .failed_copies
            .record(&self.intent.target_name, target_id)
        {
            Ok(()) => error,
            Err(unwritten) => error.context(format!(
                "the failed copy into {} was not noted: {unwritten}",
                self.intent.target_name
            )),
        }
    }

    /// Marks the failed start of a thread's target as a wait when the target only waits to
    /// start: the gateway is at a limit, the sandbox is still starting (a new machine first
    /// downloads the image), its start deadline passed, or nobody could say. Nothing ran in
    /// it yet, and three failed copies would cost the thread its source, which holds the
    /// files. A target the provider removed while it was starting never ran either: on a
    /// cluster OpenShell deletes one that found no node for about five minutes. The next
    /// attempt sees that it is gone and takes a new one. A workspace's image update gives up
    /// instead and keeps its source.
    async fn waiting_target(&self, target_id: &str, error: anyhow::Error) -> anyhow::Error {
        if self.intent.workspace_image_revision.is_some() || super::backoff::permanent(&error) {
            return error;
        }
        let error = super::backoff::limit_is_a_wait(error);
        if leaves_target_usable(&error) {
            return error;
        }
        let found = self
            .placement
            .sandbox(&self.target_authority, &self.intent.target_name)
            .await;
        let waits = match found {
            Ok(Some(target)) if target.id == target_id => match target.phase {
                Phase::Provisioning | Phase::Starting => target.trouble != Some(Trouble::DiskLost),
                Phase::Deleting => true,
                Phase::Failed => {
                    matches!(target.trouble, Some(Trouble::StartTimedOut | Trouble::Gone))
                }
                _ => false,
            },
            Ok(None) => true,
            Ok(Some(_)) => false,
            Err(_) => true,
        };
        if waits {
            error.context(StartWait::Slow)
        } else {
            error
        }
    }

    async fn attempt(&self) -> Result<(), Failed> {
        let source = &self.source;
        let intent = &self.intent;
        let source_authority = source
            .authority
            .as_ref()
            .context("source authority missing")?;
        let source_id = source
            .sandbox_id
            .as_deref()
            .context("source identity missing")?;
        let target_authority = &self.target_authority;
        let image_update = intent.workspace_image_revision.is_some();
        let operation = intent.operation(source_id);
        let target_id = intent
            .target_id
            .as_deref()
            .context("target identity missing")?;
        // The source first: an attempt that cannot export must not touch the target.
        // A retry may find the source main completed after quiescence. Start
        // that same generation; the retained freeze marker prevents replay.
        super::placement::start(
            self.placement.as_ref(),
            source_authority,
            &source.name,
            source_id,
        )
        .await
        .map_err(|error| error.context(SourceNotReady))?;
        let target_started = super::placement::start(
            self.placement.as_ref(),
            target_authority,
            &intent.target_name,
            target_id,
        )
        .await;
        if let Err(error) = target_started {
            return Err(self.waiting_target(target_id, error).await.into());
        }
        let definitions = definitions_snapshot(&operation);
        let transfer = async {
            if image_update {
                self.placement
                    .exec(
                        target_authority,
                        &intent.target_name,
                        target_id,
                        definition_command(&definitions, false),
                        vec![],
                    )
                    .await?;
            }
            self.placement
                .transfer_workspace(
                    source_authority,
                    &source.name,
                    source_id,
                    target_authority,
                    &intent.target_name,
                    target_id,
                )
                .await?;
            ensure!(
                self.placement
                    .capture(
                        target_authority,
                        &intent.target_name,
                        target_id,
                        vec![HELPER.into(), "protocol".into()]
                    )
                    .await?
                    == b"openshell-kata-workspace/1\n",
                "target helper protocol mismatch"
            );
            // Docker promotion must prove the new build capability. A workspace
            // image refresh and a size step-up preserve their runtime; a locally
            // Docker-hosted Discovery workspace does not include the Delivery Docker CLI.
            if !image_update && !intent.step_up && target_authority.runtime == Runtime::Docker {
                self.placement
                    .exec(
                        target_authority,
                        &intent.target_name,
                        target_id,
                        vec!["docker".into(), "info".into()],
                        vec![],
                    )
                    .await?;
            }
            if image_update {
                self.placement
                    .exec(
                        target_authority,
                        &intent.target_name,
                        target_id,
                        definition_command(&definitions, true),
                        vec![],
                    )
                    .await?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = transfer {
            // Source files and identity remain authoritative. A retry discards this
            // target unless the copy's own error leaves it usable. Decide that now:
            // the recovery below can fail too, and its error joins this one's text.
            let target_usable = leaves_target_usable(&error);
            // Note a failed copy before the recovery, not after it: the recovery
            // waits for the source to start, up to minutes, and an owner that stops
            // in that time ends this task where it waits.
            let error = if target_usable {
                error
            } else {
                self.noted(error)
            };
            let recovery = async {
                super::placement::start(
                    self.placement.as_ref(),
                    source_authority,
                    &source.name,
                    source_id,
                )
                .await?;
                self.placement
                    .exec(
                        source_authority,
                        &source.name,
                        source_id,
                        vec![HELPER.into(), "thaw".into()],
                        vec![],
                    )
                    .await
            }
            .await;
            let error = match recovery {
                Ok(()) => error,
                Err(recovery) => transfer_recovery_error(error, recovery),
            };
            return Err(Failed {
                error,
                target_usable,
                target_started: true,
                noted: !target_usable,
            });
        }
        Ok(())
    }
}

pub(super) struct Pending {
    pub(super) work: Value,
    pub(super) source: Record,
    pub task: JoinHandle<Result<(), Failed>>,
}

impl Pending {
    pub(super) fn current(&self, work: &Value, record: Option<&Record>) -> bool {
        record == Some(&self.source)
            && [
                "kind",
                "projectId",
                "threadId",
                "organizationId",
                "generation",
                "phase",
                "want",
                "sandboxId",
            ]
            .iter()
            .all(|field| self.work[field] == work[field])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failure_of_the_copy_itself_condemns_its_target() {
        let refused = |status: tonic::Status| {
            crate::openshell::rpc::status_error("OpenShell access returned", &status)
        };
        let not_ready = refused(tonic::Status::failed_precondition(
            "start sandbox failed: Docker sandbox is already running generation 1",
        ))
        .context(SourceNotReady);
        assert!(leaves_target_usable(&not_ready));
        // The cause stays readable and classifiable beneath the marker.
        assert!(format!("{not_ready:#}").starts_with("the workspace to copy from is not ready: "));
        assert!(super::super::placement::already_running(&not_ready));
        assert!(leaves_target_usable(&refused(tonic::Status::internal(
            r#"HTTP 429 Too Many Requests: {"error":{"code":"rate_limited"}}"#,
        ))));
        assert!(leaves_target_usable(&StartWait::Slow.into()));
        for failed in [
            anyhow::anyhow!("workspace transfer verification failed"),
            anyhow::anyhow!(
                "sandbox command exited 1: staged workspace archive holds 1 of 2 bytes"
            ),
            refused(tonic::Status::unavailable("gateway restarting")),
        ] {
            assert!(!leaves_target_usable(&failed), "{failed:#}");
        }
    }
}
