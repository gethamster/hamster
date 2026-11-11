//! Durable workspace transfers for capability requests and workspace image updates.
use super::placement::{Authority, THREAD_TEMPLATE, WORKSPACE_TEMPLATE};
use super::state::Promotion;
use super::{Create, Owner, Record, compact, text, workspace_key};
use crate::openshell::runtime::Runtime;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};

const HELPER: &str = "/usr/local/bin/kata-workspace";

/// Keep the transport alive after the controlled workload stops so the owner can export it.
pub(super) fn command(name: &str, argv: &[String]) -> Result<Vec<String>> {
    let digest = Sha256::digest(name.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    let id = uuid::Uuid::from_bytes(bytes);
    let arguments = serde_json::to_string(argv)?.replace('\'', "'\\''");
    Ok(vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("{HELPER} run {id} '{arguments}'; exec /usr/local/bin/kata-workspace hold {id}"),
    ])
}

/// Transfer preserves mutable runtime state, while these two directories belong to
/// the destination image when it carries its own agent. Keep their snapshot until the
/// owner commits the transfer. An image that takes a delivered agent seeds none: its
/// entry installs the delivered definitions at every boot.
fn definition_command(snapshot: &str, restore: bool) -> Vec<String> {
    let script = if restore {
        r#"test -f "$1/ready"
if [ -d "$1/compile" ]; then
    rm -rf "$2/.adam/compile" "$2/.adam/discovery"
    cp -a "$1/compile" "$2/.adam/compile"
    cp -a "$1/discovery" "$2/.adam/discovery"
fi"#
    } else {
        r#"if [ ! -f "$1/ready" ]; then
    rm -rf "$1"
    mkdir -m 700 "$1"
    if [ -d "$2/.adam/compile" ]; then
        cp -a "$2/.adam/compile" "$1/compile"
        cp -a "$2/.adam/discovery" "$1/discovery"
    fi
    touch "$1/ready"
fi"#
    };
    vec![
        "sh".into(),
        "-ec".into(),
        script.into(),
        "sh".into(),
        snapshot.into(),
        "/sandbox".into(),
    ]
}

impl Owner {
    /// A capability signal is a request, never permission to change policy or identity.
    /// True when this pass is done: a promotion was requested or the environment lost.
    pub(super) async fn poll_docker(
        &mut self,
        key: &str,
        work: &serde_json::Value,
    ) -> Result<bool> {
        let record = self.store.get(key)?.clone();
        let authority = record
            .authority
            .as_ref()
            .context("placement authority missing")?;
        if authority.runtime != Runtime::Standard {
            return Ok(false);
        }
        if record.promotion.is_none() {
            let id = record
                .sandbox_id
                .as_deref()
                .context("placement identity missing")?;
            // A failed poll must not stop the presence check that follows: a gone,
            // failed or unreachable sandbox is found there and recovered.
            let requests = match self
                .placement
                .docker_requests(authority, &record.name, id)
                .await
            {
                Ok(requests) => {
                    self.exec_failing_since.remove(key);
                    requests
                }
                Err(error) => {
                    let generation = work["generation"].as_i64().context("generation missing")?;
                    return Ok(self.exec_failed(key, &record, generation, &error).await);
                }
            };
            if requests.is_empty() {
                return Ok(false);
            }
            let generation = work["generation"].as_i64().context("generation missing")? + 1;
            let target_name = if let Some(project) = key.strip_prefix("workspace:") {
                format!("tw-{}-{generation}", compact(project))
            } else {
                format!("tm-{}-{generation}", compact(key))
            };
            self.store.update(key, |r| Record {
                promotion: Some(Promotion {
                    target_name,
                    target_id: None,
                    generation,
                    requests,
                    workspace_image_revision: None,
                }),
                ..r
            })?;
        }
        self.unforward(key).await;
        // Studio fences the old binding before authorizing the next generation.
        let body = match key.strip_prefix("workspace:") {
            Some(project) => {
                json!({"action":"workspace_lost","projectId":project,"generation":work["generation"],"reason":"Docker capability requested; interrupted commands must not be replayed automatically"})
            }
            None => {
                json!({"action":"lost","threadId":key,"generation":work["generation"],"reason":"Docker capability requested; interrupted commands must not be replayed automatically"})
            }
        };
        self.api(body).await?;
        self.store
            .record(json!({"event":"docker_promotion_requested","subject":key,"runtime":"docker"}));
        Ok(true)
    }

    pub(super) async fn promote(&mut self, work: &serde_json::Value) -> Result<()> {
        let workspace = work["kind"] == "workspace";
        let key = if workspace {
            workspace_key(text(work, "projectId")?)
        } else {
            text(work, "threadId")?.to_owned()
        };
        let source = self.store.get(&key)?.clone();
        let mut intent = source
            .promotion
            .clone()
            .context("promotion intent missing")?;
        let source_authority = source
            .authority
            .clone()
            .context("source authority missing")?;
        let image_update = intent.workspace_image_revision.is_some();
        ensure!(
            image_update || source_authority.runtime == Runtime::Standard,
            "only normal sandboxes are promoted"
        );
        if image_update {
            ensure!(workspace, "only workspace images are refreshed");
            if intent.workspace_image_revision != self.config.workspace_image_revision {
                // A newer image replaced the one this transfer targets (for example a fixed
                // release after a broken one). The source still holds the workspace, so drop
                // the stale target and transfer to the current image instead of refusing
                // forever.
                ensure!(
                    self.config.workspace_image_revision.is_some(),
                    "workspace image revision missing"
                );
                // Keep the destination if the source is no longer a safe retained copy.
                let retained = self
                    .placement
                    .sandbox(&source_authority, &source.name)
                    .await?
                    .context("workspace transfer source is absent; preserve its destination")?;
                ensure!(
                    Some(&retained.id) == source.sandbox_id.as_ref()
                        && retained.phase != super::placement::Phase::Deleting,
                    "workspace transfer source changed; preserve its destination"
                );
                let target_authority = Authority {
                    runtime: source_authority.runtime,
                    ..source_authority.clone()
                };
                if let Some(target) = self
                    .placement
                    .sandbox(&target_authority, &intent.target_name)
                    .await?
                {
                    ensure!(
                        intent.target_id.as_ref().is_none_or(|id| id == &target.id),
                        "promotion target identity changed"
                    );
                    self.delete_before_reallocation(
                        &key,
                        &target_authority,
                        &intent.target_name,
                        &target.id,
                    )
                    .await?;
                }
                intent.target_name =
                    super::cleanup::next_name(&intent.target_name, intent.generation)?;
                intent.target_id = None;
                intent.workspace_image_revision = self.config.workspace_image_revision.clone();
                self.store.update(&key, |r| Record {
                    promotion: Some(intent),
                    pending_deletion: None,
                    start_image: None,
                    ..r
                })?;
                anyhow::bail!(
                    "workspace image changed during transfer; retargeting the current image"
                );
            }
        }
        let source_id = source
            .sandbox_id
            .as_deref()
            .context("source sandbox identity missing")?;
        let target_authority = Authority {
            runtime: if image_update {
                source_authority.runtime
            } else {
                Runtime::Docker
            },
            ..source_authority.clone()
        };
        let providers = self.environment_providers(work, workspace, &source_authority.actor);
        let template = if workspace {
            WORKSPACE_TEMPLATE.to_owned()
        } else {
            THREAD_TEMPLATE.to_owned()
        };
        let digest = Sha256::digest(format!("{source_id}/{}", intent.target_name).as_bytes());
        let mut operation = [0u8; 16];
        operation.copy_from_slice(&digest[..16]);
        let operation = uuid::Uuid::from_bytes(operation).to_string();
        let observed = self
            .placement
            .sandbox(&target_authority, &intent.target_name)
            .await?;
        if let Some(target) = &observed {
            ensure!(
                intent.target_id.as_ref().is_none_or(|id| id == &target.id),
                "promotion target identity changed"
            );
            if intent.target_id.is_none() {
                intent.target_id = Some(target.id.clone());
                self.store.update(&key, |r| Record {
                    promotion: Some(intent.clone()),
                    ..r
                })?;
            }
            if target.phase == super::placement::Phase::Deleting
                || source.pending_deletion.is_some()
            {
                self.delete_before_reallocation(
                    &key,
                    &target_authority,
                    &intent.target_name,
                    &target.id,
                )
                .await?;
                intent.target_name =
                    super::cleanup::next_name(&intent.target_name, intent.generation)?;
                intent.target_id = None;
                self.store.update(&key, |r| Record {
                    promotion: Some(intent),
                    ..r
                })?;
                anyhow::bail!(
                    "promotion target deletion confirmed; retrying a fresh physical allocation"
                );
            }
        } else if intent.target_id.is_some() {
            // The exact lookup confirmed absence; never replay a completed create
            // under a name whose immutable admission belongs to an older target.
            self.store.update(&key, |r| Record {
                pending_deletion: None,
                ..r
            })?;
            intent.target_name = super::cleanup::next_name(&intent.target_name, intent.generation)?;
            intent.target_id = None;
            self.store.update(&key, |r| Record {
                promotion: Some(intent),
                ..r
            })?;
            anyhow::bail!("promotion target is absent; retrying a fresh physical allocation");
        }
        if intent.target_id.is_none() {
            let role = if workspace {
                super::delivery::Role::Workspace
            } else {
                super::delivery::Role::Thread
            };
            let command = command(&intent.target_name, &super::delivery::command(role))?;
            let command = command.iter().map(String::as_str).collect::<Vec<_>>();
            let (target, report) = self
                .placement
                .create_with_start_image(
                    &target_authority,
                    &Create {
                        request_id: Some(&operation),
                        name: &intent.target_name,
                        template: &template,
                        policy: self
                            .config
                            .placement_policy(target_authority.runtime, workspace)?,
                        providers: &providers,
                        command: &command,
                    },
                )
                .await?;
            intent.target_id = Some(target.id.clone());
            self.store.update(&key, |r| Record {
                promotion: Some(intent.clone()),
                start_image: report.map(|report| super::state::StartImage {
                    sandbox_id: target.id,
                    report,
                    promoted: !image_update,
                }),
                ..r
            })?;
        }
        let target_id = intent
            .target_id
            .as_deref()
            .context("target identity missing")?;
        super::placement::start(
            self.placement.as_ref(),
            &target_authority,
            &intent.target_name,
            target_id,
        )
        .await?;
        // A retry may find the source main completed after quiescence. Start
        // that same generation; the retained freeze marker prevents replay.
        super::placement::start(
            self.placement.as_ref(),
            &source_authority,
            &source.name,
            source_id,
        )
        .await?;
        let definitions = format!("/tmp/system-image-{operation}");
        let transfer = async {
            if image_update {
                self.placement
                    .exec(
                        &target_authority,
                        &intent.target_name,
                        target_id,
                        definition_command(&definitions, false),
                        vec![],
                    )
                    .await?;
            }
            self.placement
                .transfer_workspace(
                    &source_authority,
                    &source.name,
                    source_id,
                    &target_authority,
                    &intent.target_name,
                    target_id,
                )
                .await?;
            ensure!(
                self.placement
                    .capture(
                        &target_authority,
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
                        &target_authority,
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
                        &target_authority,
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
            // Source files and identity remain authoritative. A retry uses the same target.
            let recovery = async {
                super::placement::start(
                    self.placement.as_ref(),
                    &source_authority,
                    &source.name,
                    source_id,
                )
                .await?;
                self.placement
                    .exec(
                        &source_authority,
                        &source.name,
                        source_id,
                        vec![HELPER.into(), "thaw".into()],
                        vec![],
                    )
                    .await
            }
            .await;
            if let Err(recovery) = recovery {
                return Err(error.context(format!("source recovery pending: {recovery}")));
            }
            return Err(error);
        }
        let mut retained = source.clone();
        retained.promotion = None;
        retained.pending_deletion = None;
        retained.replaced.clear();
        let mut replaced = source.replaced.clone();
        replaced.push(serde_json::to_value(retained)?);
        let mut target = Record {
            name: intent.target_name.clone(),
            creation_request_id: Some(operation),
            sandbox_id: Some(target_id.to_owned()),
            authority: Some(target_authority.clone()),
            promotion: None,
            pending_deletion: self.store.get(&key)?.pending_deletion.clone(),
            workspace_image_revision: intent
                .workspace_image_revision
                .clone()
                .or_else(|| source.workspace_image_revision.clone()),
            replaced,
            // Recorded with the target's creation, after `source` was read.
            start_image: self.store.get(&key)?.start_image.clone(),
            ..source.clone()
        };
        target
            .retained
            .insert("workspaceTransferred".into(), json!(true));
        // Only a fully copied, checked destination can become the durable active record.
        self.store.put(&key, target)?;
        let event = if image_update {
            "workspace_image_updated"
        } else {
            "docker_promotion_committed"
        };
        self.store.record(json!({"event":event,"subject":key,"sandboxId":target_id,"interruptedCommands":intent.requests,"automaticReplay":false}));
        // The source is no longer writable; cleanup retries use the retained record.
        if let Err(error) = self
            .placement
            .stop(&source_authority, &source.name, source_id)
            .await
        {
            self.store.record(json!({"event":"docker_source_stop_pending","subject":key,"error":error.to_string()}));
        }
        if image_update
            && let Err(error) = self
                .placement
                .exec(
                    &target_authority,
                    &intent.target_name,
                    target_id,
                    vec!["rm".into(), "-rf".into(), definitions],
                    vec![],
                )
                .await
        {
            self.store.record(json!({"event":"image_definition_cleanup_pending","subject":key,"error":error.to_string()}));
        }
        if workspace {
            self.boot_workspace(text(work, "projectId")?, target_id, intent.generation)
                .await?;
        } else {
            self.start_thread(&key, target_id, intent.generation)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workloads_are_cancellable_without_ending_the_transport() {
        let argv = super::super::delivery::command(super::super::delivery::Role::Thread);
        let command = command("tm-test", &argv).unwrap();
        assert_eq!(&command[..2], ["/bin/sh", "-c"]);
        assert!(command[2].contains("kata-workspace run"));
        assert!(command[2].contains("exec /usr/local/bin/kata-workspace hold"));
        assert_eq!(command, super::command("tm-test", &argv).unwrap());
    }

    #[test]
    fn image_definitions_survive_transfer_retries_without_replacing_session_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sandbox");
        let snapshot = temp.path().join("snapshot");
        for name in ["compile", "discovery", "sessions"] {
            std::fs::create_dir_all(root.join(".adam").join(name)).unwrap();
        }
        let compiled = root.join(".adam/compile/compiled-agent-manifest.json");
        let discovery = root.join(".adam/discovery/agent-discovery-manifest.json");
        let session = root.join(".adam/sessions/current");
        std::fs::write(&compiled, "new compiled definition").unwrap();
        std::fs::write(&discovery, "new discovery definition").unwrap();
        // A partially written snapshot from a failed attempt is replaced safely.
        std::fs::create_dir_all(snapshot.join("compile")).unwrap();
        std::fs::write(snapshot.join("compile/partial"), "partial").unwrap();
        let execute = |restore| {
            let mut arguments = definition_command(snapshot.to_str().unwrap(), restore);
            arguments[5] = root.to_str().unwrap().to_owned();
            assert!(
                std::process::Command::new(&arguments[0])
                    .args(&arguments[1..])
                    .status()
                    .unwrap()
                    .success()
            );
        };
        execute(false);
        std::fs::write(&compiled, "old source definition").unwrap();
        std::fs::write(&discovery, "old source discovery").unwrap();
        std::fs::write(&session, "retained session").unwrap();
        // After interruption, staging must never overwrite the image snapshot.
        execute(false);
        execute(true);
        execute(true);
        assert_eq!(
            std::fs::read_to_string(compiled).unwrap(),
            "new compiled definition"
        );
        assert_eq!(
            std::fs::read_to_string(discovery).unwrap(),
            "new discovery definition"
        );
        assert_eq!(
            std::fs::read_to_string(session).unwrap(),
            "retained session"
        );
        assert!(!snapshot.join("compile/partial").exists());
    }

    #[test]
    fn existing_promotion_records_keep_the_docker_destination() {
        let intent: Promotion = serde_json::from_value(json!({
            "targetName":"next", "targetId":null, "generation":4, "requests":[]
        }))
        .unwrap();
        assert!(intent.workspace_image_revision.is_none());
    }
}
