//! Provider work for one durable promotion, independent of the owner loop.
use super::promotion::{
    HELPER, creation_operation, definition_command, definitions_snapshot, transfer_recovery_error,
};
use super::{Record, placement::Authority, state::Promotion};
use crate::openshell::runtime::Runtime;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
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
/// ready, or Access refused a call because the tenant's calls for the minute were
/// spent. Any other failure may have left the target in a state a second copy
/// should not build on, so that target is discarded.
pub(super) fn leaves_target_usable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SourceNotReady>().is_some() || crate::openshell::rpc::rate_limited(error)
}

pub(super) struct Transfer {
    pub(super) placement: Arc<dyn super::placement::Placement>,
    pub(super) source: Record,
    pub(super) intent: Promotion,
    pub(super) target_authority: Authority,
}

impl Transfer {
    pub(super) async fn run(self) -> Result<()> {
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
        let operation = creation_operation(source_id, &intent.target_name);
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
        super::placement::start(
            self.placement.as_ref(),
            target_authority,
            &intent.target_name,
            target_id,
        )
        .await?;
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
            // image refresh preserves its runtime; a locally Docker-hosted
            // Discovery workspace does not include the Delivery Docker CLI.
            if !image_update && target_authority.runtime == Runtime::Docker {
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
            // Source files and identity remain authoritative. A retry discards this target.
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
            if let Err(recovery) = recovery {
                return Err(transfer_recovery_error(error, recovery));
            }
            return Err(error);
        }
        Ok(())
    }
}

pub(super) struct Pending {
    pub(super) work: Value,
    pub(super) source: Record,
    pub task: JoinHandle<Result<()>>,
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
