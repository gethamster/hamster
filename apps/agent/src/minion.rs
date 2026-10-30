//! Thread-minion placement inside one prepared thread sandbox.
//!
//! The external lifecycle owner writes a binding file for each provider generation.
//! The process receives only that generation's thread-scoped key; System derives
//! and checks it per binding. No broker, service secret or provider credentials.
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::OnceLock};

pub const BINDING_HEADER: &str = "x-system-minion-binding";
const CONFIG_ENV: &str = "SYSTEM_MINION_CONFIG";
// Operator and provider configuration that never belongs inside a thread workload.
const PROHIBITED_ENV: &[&str] = &[
    "SYSTEM_OPENSHELL_CLI",
    "SYSTEM_OPENSHELL_CONFIG_HOME",
    "SYSTEM_OPENSHELL_STATE_HOME",
    "SYSTEM_OPENSHELL_TLS_DIR",
    "STUDIO_ADAM_SERVICE_SECRET",
    "SYSTEM_ANTHROPIC_TRANSPORT_TOKEN",
    "SYSTEM_AGENT_ANTHROPIC_LOCAL_ENDPOINT",
];

/// Provider identity recorded by the external owner for this exact generation.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub binding_id: uuid::Uuid,
    /// `thread` (delivery minion) or `workspace` (team Chief workspace, ADR 0006).
    #[serde(default = "thread_kind")]
    pub kind: String,
    #[serde(default)]
    pub thread_id: Option<uuid::Uuid>,
    pub workspace_id: uuid::Uuid,
    pub provider: String,
    pub sandbox_id: String,
    pub sandbox_name: String,
    pub generation: u64,
    pub ca_file: PathBuf,
}

struct Loaded {
    path: PathBuf,
    binding: Binding,
}

fn loaded() -> anyhow::Result<Option<&'static Loaded>> {
    static LOADED: OnceLock<Option<Loaded>> = OnceLock::new();
    if let Some(loaded) = LOADED.get() {
        return Ok(loaded.as_ref());
    }
    let value = match std::env::var_os(CONFIG_ENV) {
        None => None,
        Some(path) => {
            let path = PathBuf::from(path);
            Some(Loaded {
                binding: read(&path)?,
                path,
            })
        }
    };
    Ok(LOADED.get_or_init(|| value).as_ref())
}

fn read(path: &std::path::Path) -> anyhow::Result<Binding> {
    ensure!(path.is_absolute(), "Minion binding path must be absolute");
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 4096 && metadata.permissions().mode() & 0o077 == 0,
        "Minion binding must be a small private file"
    );
    let binding: Binding = serde_json::from_slice(&std::fs::read(path)?)?;
    ensure!(
        binding.generation > 0
            && binding.provider == "openshell"
            && matches!(binding.kind.as_str(), "thread" | "workspace")
            && (binding.kind == "workspace" || binding.thread_id.is_some())
            && [&binding.sandbox_id, &binding.sandbox_name]
                .iter()
                .all(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
            && binding.ca_file.is_absolute(),
        "Invalid minion binding"
    );
    Ok(binding)
}

fn thread_kind() -> String {
    "thread".into()
}

/// The current generation's binding, when this process is a thread minion.
pub fn binding() -> anyhow::Result<Option<&'static Binding>> {
    Ok(loaded()?.map(|loaded| &loaded.binding))
}

pub fn active() -> bool {
    std::env::var_os(CONFIG_ENV).is_some()
}

/// A delivery minion for one thread, as opposed to the team Chief workspace.
pub fn thread_minion() -> bool {
    binding().ok().flatten().is_some_and(|b| b.kind == "thread")
}

/// Fail startup when a minion has host/provider authority or an unsupported placement.
pub fn validate_startup() -> anyhow::Result<()> {
    let Some(binding) = binding()? else {
        return Ok(());
    };
    for name in PROHIBITED_ENV {
        ensure!(
            std::env::var_os(name).is_none(),
            "Thread minions must not receive {name}"
        );
    }
    ensure!(
        std::env::var("SYSTEM_AGENT_SANDBOX_BACKEND").as_deref() == Ok("process"),
        "Thread minions use their own prepared environment as the working copy"
    );
    let tools = url::Url::parse(&crate::integration_config::var("ADAM_STUDIO_TOOLS_URL")?)?;
    ensure!(
        tools.scheme() == "https",
        "Thread minions reach System through the authenticated ingress"
    );
    ensure!(
        std::fs::metadata(&binding.ca_file)?.is_file(),
        "Minion ingress trust anchor is missing"
    );
    Ok(())
}

/// HTTP client for System calls: minions trust only the pinned ingress anchor.
pub fn http_client(builder: reqwest::ClientBuilder) -> anyhow::Result<reqwest::ClientBuilder> {
    let Some(binding) = binding()? else {
        return Ok(builder);
    };
    let pem = std::fs::read(&binding.ca_file).context("Minion ingress trust anchor unavailable")?;
    Ok(builder
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(&pem)?))
}

/// Shared local lease for working-copy effects. A newer generation's binding
/// (written by the external owner after a restart) fences this process.
pub struct Lease {
    _file: std::fs::File,
}
impl adam::sandbox::SandboxOperationLease for Lease {
    fn generation(&self) -> u64 {
        binding().ok().flatten().map_or(0, |b| b.generation)
    }
}

pub fn operation_lease() -> anyhow::Result<Box<dyn adam::sandbox::SandboxOperationLease>> {
    let loaded = loaded()?.context("Thread minion binding unavailable")?;
    let lock = loaded.path.with_file_name("operation.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)?;
    file.try_lock_shared()
        .map_err(|_| anyhow::anyhow!("Thread environment is transitioning"))?;
    ensure!(
        read(&loaded.path)? == loaded.binding,
        "Stale minion generation is fenced"
    );
    Ok(Box::new(Lease { _file: file }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(dir: &std::path::Path, generation: u64) -> PathBuf {
        let path = dir.join("binding.json");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(
            serde_json::json!({"bindingId":uuid::Uuid::nil(),"threadId":uuid::Uuid::nil(),
                "workspaceId":uuid::Uuid::nil(),"provider":"openshell","sandboxId":"id",
                "sandboxName":"adam-x","generation":generation,"caFile":"/sandbox/ca.pem"})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    #[test]
    fn binding_requires_private_exact_generation_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), 2);
        assert_eq!(read(&path).unwrap().generation, 2);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&path).is_err());
        let zero = write(dir.path(), 0);
        assert!(read(&zero).is_err());
        let mut extra: serde_json::Value =
            serde_json::from_slice(&std::fs::read(write(dir.path(), 1)).unwrap()).unwrap();
        extra["serviceSecret"] = "forged".into();
        std::fs::write(&path, extra.to_string()).unwrap();
        assert!(read(&path).is_err());
    }
}
