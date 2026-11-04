//! One-way, recoverable replacement of a normal tool sandbox with its Docker runtime.
use super::{
    config::{Config, Context, Workload},
    network_profile::Profile,
    rpc::Rpc,
    runtime::Runtime,
    session::Remote,
    wire,
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

const HELPER: &str = "/usr/local/bin/kata-workspace";
const MAX_ARCHIVE: usize = 1024 * 1024 * 1024;

#[derive(Default)]
pub(super) struct State {
    pub active: OnceLock<Arc<Remote>>,
    pub gate: tokio::sync::RwLock<()>,
}

pub(super) struct Source {
    pub config: Arc<Config>,
    pub rpc: Rpc,
    pub name: String,
    pub id: String,
    pub initial: Profile,
    pub requested: Arc<tokio::sync::RwLock<Option<Profile>>>,
    pub state: Arc<State>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Intent {
    version: u32,
    source_name: String,
    source_id: String,
    context: Context,
    target_name: String,
    target_id: Option<String>,
    target_workload: Workload,
    operation: String,
    committed: bool,
}

fn path(config: &Config, name: &str) -> PathBuf {
    config
        .state
        .join("promotions")
        .join(format!("{:x}.json", Sha256::digest(name.as_bytes())))
}
fn read(path: &Path) -> Result<Option<Intent>> {
    match fs::read(path) {
        Ok(bytes) => {
            ensure!(bytes.len() <= 16384, "promotion record exceeds limit");
            Ok(Some(serde_json::from_slice(&bytes)?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn write(path: &Path, intent: &Intent) -> Result<()> {
    let parent = path.parent().context("promotion parent missing")?;
    fs::create_dir_all(parent)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    let temporary = parent.join(format!(".{}", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec(intent)?)?;
    file.sync_all()?;
    fs::rename(temporary, path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Reconcile a committed move even if the harness did not capture its new state yet.
pub(super) fn restore(
    config: &Config,
    origin: &str,
    previous: &mut Map<String, Value>,
) -> Result<()> {
    let Some(intent) = read(&path(config, origin))? else {
        return Ok(());
    };
    ensure!(
        intent.version == 1 && intent.source_name == origin,
        "invalid promotion record"
    );
    if !intent.committed {
        return Ok(());
    }
    let name = previous
        .get("name")
        .and_then(Value::as_str)
        .context("sandbox name missing")?;
    if name == intent.target_name {
        ensure!(
            previous.get("id").and_then(Value::as_str) == intent.target_id.as_deref()
                && previous.get("identity") == Some(&serde_json::to_value(&intent.context)?)
                && previous.get("runtime") == Some(&json!(Runtime::Docker))
                && config.restore_workload(previous)?.workload() == intent.target_workload,
            "promotion target identity changed"
        );
        return Ok(());
    }
    ensure!(
        name == intent.source_name
            && previous.get("id").and_then(Value::as_str) == Some(intent.source_id.as_str())
            && previous.get("identity") == Some(&serde_json::to_value(&intent.context)?),
        "promotion source identity changed"
    );
    let target = config.with_workload(Runtime::Docker, &intent.target_workload)?;
    previous.insert("origin_name".into(), json!(origin));
    previous.insert("name".into(), json!(intent.target_name));
    previous.insert(
        "id".into(),
        json!(
            intent
                .target_id
                .context("committed target identity missing")?
        ),
    );
    previous.insert("runtime".into(), json!(Runtime::Docker));
    previous.insert("image".into(), json!(target.image));
    previous.insert("workload_template".into(), json!(target.workload_template));
    previous.insert("template_version".into(), json!(target.template_version));
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capability {
    version: u32,
    capability: String,
    command_id: String,
}

impl Source {
    async fn recover_source(&self) -> Result<()> {
        let source = Remote::new(
            self.config.clone(),
            self.name.clone(),
            Some(self.id.clone()),
        );
        source
            .admit_restored_network(
                self.rpc.context.clone(),
                self.initial.clone(),
                self.requested
                    .read()
                    .await
                    .clone()
                    .context("source network authority missing")?,
            )
            .await?;
        thaw_pending(&self.config, &self.name, &self.id, source.rpc()?).await
    }

    pub async fn request(&self, command: &str) -> Result<bool> {
        if self.config.runtime != Runtime::Standard {
            return Ok(false);
        }
        let _gate = self.state.gate.write().await;
        if self.state.active.get().is_some() {
            return Ok(true);
        }
        let bytes = execute(
            &self.rpc,
            &self.name,
            vec![HELPER.into(), "capability".into(), command.into()],
            Vec::new(),
            4096,
        )
        .await?;
        let capability: Option<Capability> = serde_json::from_slice(&bytes)?;
        let Some(capability) = capability else {
            return Ok(false);
        };
        ensure!(
            capability.version == 1
                && capability.capability == "docker"
                && capability.command_id == command,
            "invalid Docker capability request"
        );
        let requested = self
            .requested
            .read()
            .await
            .clone()
            .context("source network authority is unavailable")?;
        let record_path = path(&self.config, &self.name);
        let parent = record_path.parent().context("promotion parent missing")?;
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        let operation_lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(record_path.with_extension("lock"))?;
        operation_lock
            .try_lock()
            .context("another handle is moving this sandbox")?;
        let mut intent = match read(&record_path)? {
            Some(intent) => {
                ensure!(
                    intent.version == 1
                        && intent.source_name == self.name
                        && intent.source_id == self.id
                        && intent.context == self.rpc.context,
                    "promotion identity mismatch"
                );
                intent
            }
            None => {
                let hash = Sha256::digest(format!("{}/{}", self.name, self.id));
                let intent = Intent {
                    version: 1,
                    source_name: self.name.clone(),
                    source_id: self.id.clone(),
                    context: self.rpc.context.clone(),
                    target_name: format!("d{}", &format!("{hash:x}")[..18]),
                    target_id: None,
                    target_workload: self.config.for_runtime(Runtime::Docker)?.workload(),
                    operation: uuid::Uuid::new_v4().to_string(),
                    committed: false,
                };
                write(&record_path, &intent)?;
                intent
            }
        };
        let target_config = Arc::new(
            self.config
                .with_workload(Runtime::Docker, &intent.target_workload)?,
        );
        let mut target = Remote::new(
            target_config,
            intent.target_name.clone(),
            intent.target_id.clone(),
        );
        target.create_operation = Some(intent.operation.clone());
        let target = Arc::new(target);
        target
            .admit_restored_network(self.rpc.context.clone(), self.initial.clone(), requested)
            .await?;
        intent.target_id = Some(target.id().await?.to_owned());
        write(&record_path, &intent)?;
        let target_rpc = target.rpc()?.clone();
        let transfer = async {
            // The canonical main holder exits during quiescence, so the export
            // must finish in the same already-admitted execution stream.
            let archive = execute(
                &self.rpc,
                &self.name,
                vec![HELPER.into(), "quiesce-export".into()],
                Vec::new(),
                MAX_ARCHIVE,
            )
            .await?;
            let digest = Sha256::digest(&archive);
            execute(
                &target_rpc,
                &intent.target_name,
                vec![HELPER.into(), "import".into()],
                archive,
                4096,
            )
            .await?;
            let copied = execute(
                &target_rpc,
                &intent.target_name,
                vec![HELPER.into(), "export".into()],
                Vec::new(),
                MAX_ARCHIVE,
            )
            .await?;
            ensure!(
                Sha256::digest(&copied) == digest,
                "workspace transfer verification failed"
            );
            target.verify_helper().await?;
            execute(
                &target_rpc,
                &intent.target_name,
                vec!["docker".into(), "info".into()],
                Vec::new(),
                1024 * 1024,
            )
            .await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = transfer {
            if let Err(recovery) = self.recover_source().await {
                return Err(error.context(format!("source recovery pending: {recovery}")));
            }
            return Err(error);
        }
        intent.committed = true;
        write(&record_path, &intent)?;
        target.commit_initialization().await?;
        self.state
            .active
            .set(target)
            .map_err(|_| anyhow::anyhow!("promotion already committed"))?;
        // A stopped source remains recoverable until the session's normal cleanup.
        let operation = uuid::Uuid::new_v4().to_string();
        let _stopped: Result<wire::SandboxResponse> = self
            .rpc
            .unary(
                "/openshell.v1.OpenShell/StopSandbox",
                wire::Lifecycle {
                    name: self.name.clone(),
                    workspace_scope: self.rpc.scope(),
                    request_id: operation.clone(),
                },
                &operation,
            )
            .await;
        Ok(true)
    }
}

/// A retained uncommitted move can leave the canonical holder completed and
/// launches frozen. Admission restarts that same sandbox before this thaw.
pub(super) async fn thaw_pending(config: &Config, name: &str, id: &str, rpc: &Rpc) -> Result<()> {
    let Some(intent) = read(&path(config, name))? else {
        return Ok(());
    };
    ensure!(
        intent.source_name == name && intent.source_id == id && intent.context == rpc.context,
        "pending promotion source identity changed"
    );
    if !intent.committed {
        execute(
            rpc,
            name,
            vec![HELPER.into(), "thaw".into()],
            Vec::new(),
            4096,
        )
        .await?;
    }
    Ok(())
}

async fn execute(
    rpc: &Rpc,
    name: &str,
    command: Vec<String>,
    stdin: Vec<u8>,
    limit: usize,
) -> Result<Vec<u8>> {
    let (sender, mut events) = rpc
        .exec(wire::Exec {
            sandbox: name.into(),
            command,
            workdir: "/sandbox".into(),
            stdin,
            no_login_shell: true,
            request_id: uuid::Uuid::new_v4().to_string(),
            workspace_scope: rpc.scope(),
            execution_timeout: Some(wire::Duration {
                seconds: 300,
                nanos: 0,
            }),
            ..Default::default()
        })
        .await?;
    drop(sender);
    let mut output = Vec::new();
    let mut stderr = Vec::new();
    while let Some(event) = events.message().await? {
        match event.payload {
            Some(wire::event::Payload::Stdout(bytes)) => {
                ensure!(
                    output.len().saturating_add(bytes.data.len()) <= limit,
                    "helper output limit exceeded"
                );
                output.extend(bytes.data);
            }
            Some(wire::event::Payload::Stderr(bytes)) => {
                let remaining = 4096usize.saturating_sub(stderr.len());
                stderr.extend(bytes.data.into_iter().take(remaining));
            }
            Some(wire::event::Payload::Exit(exit)) => {
                ensure!(
                    exit.exit_code == 0,
                    "workspace helper failed ({}): {}",
                    exit.exit_code,
                    String::from_utf8_lossy(&stderr)
                );
                return Ok(output);
            }
            _ => {}
        }
    }
    anyhow::bail!("workspace helper omitted exit status")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Config, Intent, Map<String, Value>) {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::fixture();
        config.state = root.path().to_owned();
        config.runtime = Runtime::Standard;
        config.docker = Some(super::super::config::Workload {
            template: "system-agent".into(),
            version: "2".into(),
            image: format!("registry.invalid/docker@sha256:{}", "d".repeat(64)),
        });
        let context = Context {
            actor_id: "00000000-0000-4000-8000-000000000001".into(),
            organization_id: "00000000-0000-4000-8000-000000000002".into(),
            conversation_id: "00000000-0000-4000-8000-000000000003".into(),
            project_id: "project".into(),
            external_grant_id: None,
        };
        let intent = Intent {
            version: 1,
            source_name: "source".into(),
            source_id: uuid::Uuid::new_v4().to_string(),
            context: context.clone(),
            target_name: "target".into(),
            target_id: Some(uuid::Uuid::new_v4().to_string()),
            target_workload: config.for_runtime(Runtime::Docker).unwrap().workload(),
            operation: uuid::Uuid::new_v4().to_string(),
            committed: false,
        };
        let previous = json!({"name":intent.source_name,"id":intent.source_id,"identity":context,"image":config.image,"runtime":"standard"}).as_object().unwrap().clone();
        (root, config, intent, previous)
    }

    #[test]
    fn an_incomplete_transfer_never_changes_the_source_identity() {
        let (_root, config, intent, mut previous) = fixture();
        let source = previous.clone();
        write(&path(&config, "source"), &intent).unwrap();
        restore(&config, "source", &mut previous).unwrap();
        assert_eq!(previous, source);
    }

    #[test]
    fn a_committed_transfer_recovers_before_harness_state_capture() {
        let (_root, config, mut intent, mut previous) = fixture();
        intent.committed = true;
        write(&path(&config, "source"), &intent).unwrap();
        restore(&config, "source", &mut previous).unwrap();
        assert_eq!(previous["runtime"], "docker");
        assert_eq!(previous["origin_name"], "source");
        assert_eq!(previous["id"], intent.target_id.clone().unwrap());
        assert_eq!(previous["image"], config.docker.as_ref().unwrap().image);
        let once = previous.clone();
        restore(&config, "source", &mut previous).unwrap();
        assert_eq!(previous, once);
    }

    #[test]
    fn committed_transfer_keeps_target_pins_after_catalog_update() {
        let (_root, mut config, mut intent, mut previous) = fixture();
        intent.committed = true;
        write(&path(&config, "source"), &intent).unwrap();
        config.docker.as_mut().unwrap().image =
            format!("registry.invalid/new@sha256:{}", "b".repeat(64));
        config.docker.as_mut().unwrap().version = "3".into();
        restore(&config, "source", &mut previous).unwrap();
        let restored = config.restore_workload(&previous).unwrap();
        assert_eq!(restored.workload(), intent.target_workload);
        assert_ne!(restored.image, config.docker.as_ref().unwrap().image);
        restore(&config, "source", &mut previous).unwrap();
        previous.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        assert!(restore(&config, "source", &mut previous).is_err());
    }

    #[test]
    fn transfer_recovery_rejects_another_source_or_actor() {
        let (_root, config, mut intent, mut previous) = fixture();
        intent.committed = true;
        write(&path(&config, "source"), &intent).unwrap();
        previous.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        assert!(restore(&config, "source", &mut previous).is_err());
        previous.insert("id".into(), json!(intent.source_id));
        previous["identity"]["actor_id"] = json!("00000000-0000-4000-8000-000000000004");
        assert!(restore(&config, "source", &mut previous).is_err());
    }
}

#[cfg(test)]
#[path = "promotion_tests.rs"]
mod protocol_tests;

/// Retire the transferred source only after the session's active destination is deleted.
pub(super) async fn cleanup_source(
    config: &Config,
    origin: &str,
    current_id: &str,
    context: &Context,
) -> Result<()> {
    let record_path = path(config, origin);
    let Some(intent) = read(&record_path)? else {
        return Ok(());
    };
    ensure!(
        intent.version == 1 && intent.source_name == origin && intent.context == *context,
        "promotion cleanup identity mismatch"
    );
    ensure!(
        intent.committed && intent.target_id.as_deref() == Some(current_id),
        "promotion destination cleanup is unverified"
    );
    let mut source_config = config.clone();
    source_config.runtime = Runtime::Standard;
    let mut rpc = Rpc::connect(Arc::new(source_config), context.clone()).await?;
    rpc.sandbox_id = Some(intent.source_id.clone());
    let operation = uuid::Uuid::new_v4().to_string();
    let deleted: wire::Deleted = rpc
        .unary(
            "/openshell.v1.OpenShell/DeleteSandbox",
            wire::Delete {
                name: intent.source_name.clone(),
                workspace_scope: rpc.scope(),
                allow_missing: true,
                request_id: operation.clone(),
            },
            &operation,
        )
        .await?;
    ensure!(
        deleted.sandbox_id.is_empty() || deleted.sandbox_id == intent.source_id,
        "source deletion identity mismatch"
    );
    let mut observer = rpc.clone();
    observer.sandbox_id = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    while let Some(source) = observer.find(&intent.source_name).await? {
        ensure!(
            source
                .metadata
                .as_ref()
                .is_some_and(|meta| meta.id == intent.source_id),
            "source was replaced during cleanup"
        );
        ensure!(
            tokio::time::Instant::now() < deadline,
            "source deletion remains unverified"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    fs::remove_file(&record_path)?;
    File::open(
        record_path
            .parent()
            .context("promotion cleanup parent missing")?,
    )?
    .sync_all()?;
    Ok(())
}
