//! Provider work for one durable promotion, independent of the owner loop.
use super::promotion::{HELPER, creation_operation, definition_command, transfer_recovery_error};
use super::{Record, placement::Authority, state::Promotion};
use crate::openshell::runtime::Runtime;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::sync::Arc;
use tokio::task::JoinHandle;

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
        super::placement::start(
            self.placement.as_ref(),
            target_authority,
            &intent.target_name,
            target_id,
        )
        .await?;
        // A retry may find the source main completed after quiescence. Start
        // that same generation; the retained freeze marker prevents replay.
        super::placement::start(
            self.placement.as_ref(),
            source_authority,
            &source.name,
            source_id,
        )
        .await?;
        let definitions = format!("/tmp/system-image-{operation}");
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
