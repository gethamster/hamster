//! Verified native archive preparation and foreground execution; no supervisor or Docker.
mod archive;
#[cfg(test)]
pub(crate) use archive::take_verified;
pub(crate) mod launch;
pub(crate) mod paths;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifact {
    pub(crate) archive: String,
    pub(crate) sha256: String,
    bytes: u64,
    platform: Platform,
    source_commit: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Platform {
    os: String,
    architecture: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Profile {
    schema_version: u32,
    name: String,
    pub(crate) artifacts: BTreeMap<String, Artifact>,
    pub(crate) services: BTreeMap<String, Service>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Service {
    pub(crate) artifact: String,
    role: String,
    pub(crate) executable: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) runtime_executable: Option<String>,
    pub(crate) interpreter: Option<String>,
    pub(crate) arguments: Vec<String>,
    pub(crate) ports: BTreeMap<String, u16>,
    state_directories: Vec<String>,
    pub(crate) environment: BTreeMap<String, String>,
    inherit_environment: Vec<String>,
}
impl Service {
    fn agent_backend(&self) -> Result<&str> {
        let backend = self
            .environment
            .get("SYSTEM_AGENT_SANDBOX_BACKEND")
            .map(String::as_str)
            .unwrap_or("process");
        ensure!(
            matches!(backend, "process" | "openshell"),
            "native agent backend must be process or openshell"
        );
        ensure!(
            self.environment
                .get("ADAM_SANDBOX")
                .is_none_or(|value| value == backend),
            "native agent backend declarations disagree"
        );
        Ok(backend)
    }
}
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
}
fn hexadecimal(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn architecture(value: &str) -> &str {
    match value {
        "aarch64" => "arm64",
        "amd64" => "x86_64",
        other => other,
    }
}
fn host_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}
fn environment_name(value: &str) -> bool {
    !value.is_empty()
        && value.as_bytes()[0].is_ascii_uppercase()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        && !value.starts_with("DOCKER_")
        && value != "ADAM_SANDBOX_NETWORK_BEST_EFFORT"
}
/// The OpenShell gateway service, which also runs the sandbox initializer.
const GATEWAY_SERVICE: &str = "openshell-gateway";
/// Sandbox preparation runs as the gateway with a cleared environment, so an explicit
/// local Docker endpoint reaches it only by inheritance. That one name, inherited by
/// that one service, is the only Docker input a native profile may declare.
fn inherits_docker_endpoint(service: &str, variable: &str) -> bool {
    service == GATEWAY_SERVICE && variable == "DOCKER_HOST"
}
impl Artifact {
    fn validate(&self) -> Result<()> {
        paths::relative(&self.archive)?;
        ensure!(
            hexadecimal(&self.sha256, 64) && hexadecimal(&self.source_commit, 40) && self.bytes > 0,
            "invalid native archive identity"
        );
        ensure!(
            self.platform.os == host_os()
                && architecture(&self.platform.architecture)
                    == architecture(std::env::consts::ARCH),
            "native archive platform does not match this host"
        );
        Ok(())
    }
    /// Whether two records name the same archive bytes for the same platform. A prepared
    /// artifact is kept under its digest and reused by every later release that pins it;
    /// a reproducible build can publish those same bytes from a new source commit, so the
    /// commit is provenance and never part of what a receipt must match.
    fn same_content(&self, other: &Self) -> bool {
        self.sha256 == other.sha256 && self.bytes == other.bytes && self.platform == other.platform
    }
}

impl Profile {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1 && identifier(&self.name),
            "unsupported native profile"
        );
        ensure!(
            !self.artifacts.is_empty() && !self.services.is_empty(),
            "native archives and services are required"
        );
        for (name, artifact) in &self.artifacts {
            ensure!(identifier(name), "invalid native artifact name");
            artifact.validate()?;
        }
        let mut ports = std::collections::BTreeSet::new();
        for (name, service) in &self.services {
            ensure!(
                identifier(name) && self.artifacts.contains_key(&service.artifact),
                "native service archive is missing"
            );
            ensure!(
                ["agent", "delivery", "service"].contains(&service.role.as_str()),
                "unsupported native service role"
            );
            paths::relative(&service.executable)?;
            if let Some(path) = &service.runtime_executable {
                paths::relative(path)?;
            }
            ensure!(
                service
                    .interpreter
                    .as_deref()
                    .is_none_or(|value| value == "python3"),
                "unsupported native interpreter"
            );
            for argument in &service.arguments {
                ensure!(!argument.contains('\0'), "invalid native argument");
            }
            for (name, port) in &service.ports {
                ensure!(
                    identifier(name) && *port >= 1024 && ports.insert(*port),
                    "invalid or duplicate native listening port"
                );
            }
            for directory in &service.state_directories {
                paths::relative(directory)?;
            }
            let inherited = service
                .inherit_environment
                .iter()
                .filter(|variable| !inherits_docker_endpoint(name, variable));
            for variable in service.environment.keys().chain(inherited) {
                ensure!(
                    environment_name(variable),
                    "Docker and best-effort sandbox variables are not native inputs"
                );
            }
            for value in service.environment.values() {
                ensure!(!value.contains('\0'), "invalid native environment value");
            }
            if service.role == "agent" {
                service.agent_backend()?;
            }
        }
        Ok(())
    }
}
pub(crate) fn read_profile(path: &Path) -> Result<Profile> {
    ensure!(
        fs::metadata(path)?.len() <= 1024 * 1024,
        "native profile exceeds size limit"
    );
    let profile: Profile = serde_json::from_slice(&fs::read(path)?)
        .map_err(|_| anyhow::anyhow!("invalid native profile JSON"))?;
    profile.validate()?;
    Ok(profile)
}
/// Prepare one authenticated controller artifact without changing a service profile.
pub(crate) fn prepare_artifact(
    source: &Path,
    artifact: &Artifact,
    state: &Path,
) -> Result<PathBuf> {
    artifact.validate()?;
    let state = paths::state(state, false)?;
    let destination = paths::under(&state, &format!("artifacts/{}", artifact.sha256))?;
    archive::prepare(source, artifact, &state, &destination)?;
    Ok(destination)
}

pub fn prepare(manifest: &Path, state: &Path) -> Result<Value> {
    prepare_cached(manifest, state, &[])
}
pub(crate) fn prepare_cached(manifest: &Path, state: &Path, existing: &[PathBuf]) -> Result<Value> {
    prepare_with(manifest, state, existing, archive::verify)
}
fn prepare_with(
    manifest: &Path,
    state: &Path,
    existing: &[PathBuf],
    verify: impl Fn(&Path, &Artifact) -> Result<()>,
) -> Result<Value> {
    let profile = read_profile(manifest)?;
    let state = paths::state(state, true)?;
    let parent = manifest
        .canonicalize()?
        .parent()
        .ok_or_else(|| anyhow::anyhow!("native manifest parent missing"))?
        .to_path_buf();
    let mut prepared = BTreeMap::new();
    for (name, artifact) in &profile.artifacts {
        if let Some(cached) = existing
            .iter()
            .map(|root| root.join("artifacts").join(&artifact.sha256))
            .find(|path| path.is_dir())
        {
            verify(&cached, artifact)?;
            prepared.insert(name, cached);
            continue;
        }
        let source = paths::under(&parent, &artifact.archive)?;
        let destination = paths::under(&state, &format!("artifacts/{}", artifact.sha256))?;
        archive::prepare(&source, artifact, &state, &destination)?;
        prepared.insert(name, destination);
    }
    Ok(json!({"profile":profile.name,"prepared":prepared,"completeSystem":false}))
}
pub(crate) fn prepare_cached_host(
    manifest: &Path,
    state: &Path,
    existing: &[PathBuf],
) -> Result<Value> {
    let profile = read_profile(manifest)?;
    for base in existing {
        verify_host_cache(base)?;
    }
    // Validate every existing selected root before any staging permission changes.
    for artifact in profile.artifacts.values() {
        for base in existing {
            let root = base.join("artifacts").join(&artifact.sha256);
            match fs::symlink_metadata(&root) {
                Ok(_) => archive::verify_host(&root, artifact)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    prepare_with(manifest, state, existing, archive::verify_host)
}
pub(crate) fn verify_prepared(root: &Path, artifact: &Artifact) -> Result<()> {
    archive::verify(root, artifact)
}
pub(crate) fn verify_host_prepared(root: &Path, artifact: &Artifact) -> Result<()> {
    archive::verify_host(root, artifact)
}
pub(crate) fn verify_host_parent(path: &Path) -> Result<()> {
    archive::verify_host_parent(path)
}
pub(crate) fn verify_host_cache(root: &Path) -> Result<()> {
    for directory in [root.to_path_buf(), root.join("artifacts")] {
        match fs::symlink_metadata(&directory) {
            Ok(_) => verify_host_parent(&directory)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
pub fn execute(manifest: &Path, service: &str, state: &Path) -> Result<()> {
    let profile = read_profile(manifest)?;
    let state = paths::state(state, false)?;
    let mut command = launch::command(&profile, service, &state)?;
    use std::os::unix::process::CommandExt;
    let error = command.exec();
    Err(anyhow::anyhow!(
        "native foreground service could not execute: {}",
        error.kind()
    ))
}
/// Arguments after `system native`; run replaces the calling process.
pub fn run(args: &[String]) -> Result<Value> {
    let action = args.first().map(String::as_str).unwrap_or("");
    let expected = if action == "prepare" { 4 } else { 5 };
    ensure!(
        matches!(action, "prepare" | "run")
            && args.len() == expected
            && args[expected - 2] == "--state-dir",
        "use system native prepare PROFILE --state-dir STATE or native run PROFILE SERVICE --state-dir STATE"
    );
    let manifest = PathBuf::from(&args[1]);
    let state = PathBuf::from(&args[expected - 1]);
    if action == "prepare" {
        prepare(&manifest, &state)
    } else {
        execute(&manifest, &args[2], &state)?;
        unreachable!("exec replaces this process")
    }
}
#[cfg(test)]
mod tests;
