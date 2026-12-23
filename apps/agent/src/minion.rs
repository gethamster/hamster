//! Thread-minion placement inside one prepared thread sandbox.
//!
//! The external lifecycle owner writes a binding file for each provider generation.
//! The process receives only that generation's thread-scoped key; System derives
//! and checks it per binding. No broker, service secret or provider credentials.
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::OnceLock};

pub const BINDING_HEADER: &str = "x-system-minion-binding";
const CONFIG_ENV: &str = "SYSTEM_MINION_CONFIG";
// Operator and provider configuration that never belongs inside a thread workload.
const PROHIBITED_ENV: &[&str] = &[
    "SYSTEM_OPENSHELL_CLI",
    "SYSTEM_OPENSHELL_CONFIG_HOME",
    "SYSTEM_OPENSHELL_STATE_HOME",
    "SYSTEM_OPENSHELL_TLS_DIR",
    "STUDIO_HARNESS_SERVICE_SECRET",
    "ADAM_STUDIO_SERVICE_SECRET",
    "SYSTEM_SERVICE_IDENTITY_FILE",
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
    ensure!(
        path.is_absolute(),
        "Delivery sandbox binding path must be absolute"
    );
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 4096 && metadata.permissions().mode() & 0o077 == 0,
        "Delivery sandbox binding must be a small private file"
    );
    let binding: Binding = serde_json::from_slice(&std::fs::read(path)?)?;
    ensure!(
        binding.generation > 0
            && binding.provider == "openshell"
            && matches!(binding.kind.as_str(), "thread" | "workspace")
            && (binding.kind == "workspace" || binding.thread_id.is_some())
            && [&binding.sandbox_id, &binding.sandbox_name]
                .iter()
                .all(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control)),
        "Invalid delivery sandbox binding"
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

/// The bound agent's health route: it answers the [`Health`] (binding id and
/// generation) of the binding this process loaded, and 404 without one. The lifecycle
/// owner still reads the consumed `current/binding.json` today; it moves to this route
/// once every thread image serves it.
pub const HEALTH_PATH: &str = "/internal/minion/health";

/// What [`HEALTH_PATH`] answers. The owner and the thread image deploy separately,
/// so a field an image adds later must never fail an owner that reads it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    pub binding_id: uuid::Uuid,
    pub generation: u64,
    /// The shell commands running now. The owner of a team workspace holds an update for
    /// them. An agent from before 24 December 2026 does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_commands: Option<u32>,
}

impl From<&Binding> for Health {
    fn from(binding: &Binding) -> Self {
        Self {
            binding_id: binding.binding_id,
            generation: binding.generation,
            running_commands: Some(crate::command_journal::running()),
        }
    }
}

pub fn active() -> bool {
    std::env::var_os(CONFIG_ENV).is_some()
}

/// A delivery minion for one thread, as opposed to the team Chief workspace.
pub fn thread_minion() -> bool {
    binding().ok().flatten().is_some_and(|b| b.kind == "thread")
}

/// A file the owner placed in this generation's boot, beside `binding.json`.
pub fn boot_file(name: &str) -> anyhow::Result<Option<PathBuf>> {
    Ok(loaded()?
        .map(|loaded| loaded.path.with_file_name(name))
        .filter(|path| path.is_file()))
}

/// The thread conversation's Studio scope (`session.json`), placed by the owner so the
/// runtime can call Studio outside a turn. Studio admits it only with this binding's key
/// and only when it matches the thread's own record.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Session {
    pub conversation_id: uuid::Uuid,
    pub organization_id: uuid::Uuid,
    pub actor_id: uuid::Uuid,
    pub external_grant_id: uuid::Uuid,
    pub session_id: String,
}

impl Session {
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.session_id.is_empty()
                && self.session_id.len() <= 256
                && !self.session_id.chars().any(char::is_control),
            "Invalid conversation session"
        );
        Ok(())
    }
}

/// This generation's conversation scope, when the owner placed one.
pub fn session() -> anyhow::Result<Option<Session>> {
    let Some(path) = boot_file("session.json")? else {
        return Ok(None);
    };
    let session: Session = serde_json::from_slice(&std::fs::read(path)?)?;
    session.validate()?;
    Ok(Some(session))
}

/// Fail startup when a minion has host/provider authority or an unsupported placement.
pub fn validate_startup() -> anyhow::Result<()> {
    let Some(_) = binding()? else {
        return Ok(());
    };
    for name in PROHIBITED_ENV {
        ensure!(
            std::env::var_os(name).is_none(),
            "A delivery sandbox must not receive {name}"
        );
    }
    ensure!(
        std::env::var("SYSTEM_AGENT_SANDBOX_BACKEND").as_deref() == Ok("process"),
        "A delivery sandbox uses its own prepared environment as the working copy"
    );
    gateway_relay(&crate::integration_config::var("ADAM_STUDIO_TOOLS_URL")?)
}

/// Sandbox callbacks reach Studio only through the gateway relay on guest loopback.
fn gateway_relay(tools: &str) -> anyhow::Result<()> {
    ensure!(
        url::Url::parse(tools)?.as_str() == crate::system_relay::url(),
        "Sandbox callbacks must use the OpenShell gateway relay"
    );
    Ok(())
}

/// HTTP client for System calls: minions trust only the pinned ingress anchor.
pub fn http_client(builder: reqwest::ClientBuilder) -> anyhow::Result<reqwest::ClientBuilder> {
    Ok(builder
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none()))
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
    let loaded = loaded()?.context("Delivery sandbox binding unavailable")?;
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
        "Stale delivery sandbox generation is fenced"
    );
    Ok(Box::new(Lease { _file: file }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn startup_admits_only_the_gateway_relay() {
        gateway_relay(&crate::system_relay::url()).unwrap();
        let other = format!(
            "http://127.0.0.1:{}/",
            system_identity::SYSTEM_RELAY_PORT + 1
        );
        assert!(gateway_relay(&other).is_err());
    }

    fn write(dir: &std::path::Path, generation: u64) -> PathBuf {
        let path = dir.join("binding.json");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(
            serde_json::json!({"bindingId":uuid::Uuid::nil(),"threadId":uuid::Uuid::nil(),
                "workspaceId":uuid::Uuid::nil(),"provider":"openshell","sandboxId":"id",
                "sandboxName":"adam-x","generation":generation})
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
