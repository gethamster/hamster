//! Owner configuration. Paths and ports come from arguments; the lifecycle
//! bearer comes only from the environment, never argv.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};
use system_sandbox_placement_policy::SandboxPolicy;

pub struct Config {
    /// Private runtime holding records, journal, OAuth vault and execution.json.
    pub root: PathBuf,
    /// The tenant's private sandbox-access origin and OpenShell workspace.
    pub sandbox_access: String,
    pub sandbox_workspace: String,
    pub sandbox_access_ca: Option<PathBuf>,
    pub policy: SandboxPolicy,
    pub workspace_policy: SandboxPolicy,
    pub standard_policy: Option<SandboxPolicy>,
    pub standard_workspace_policy: Option<SandboxPolicy>,
    /// Installation model credential attached to placements without a model broker.
    pub model_provider: Option<String>,
    pub workspace_image_revision: Option<String>,
    pub retain_replaced_workspaces: bool,
    pub system_url: String,
    /// Private ingress Studio uses to reach each environment.
    pub ingress_listen: std::net::SocketAddr,
    pub ingress_url: String,
    pub vault_dir: PathBuf,
    pub first_port: u16,
    /// The first owner-local port of the System relay tunnels; it counts up.
    pub relay_first_port: u16,
    pub interval_ms: u64,
    pub identity_file: PathBuf,
    pub identity: system_identity::ServiceClient,
    /// Project id (lowercase) to the sandbox template built for that project.
    pub snapshots: HashMap<String, String>,
}

const USAGE: &str = "system-agent minion-owner --runtime DIR --sandbox-access URL --workspace NAME \
--policy PATH --workspace-policy PATH \
--system-url URL --ingress-listen ADDR --ingress-url URL [--sandbox-access-ca PATH] [--model-provider NAME] \
[--snapshots PATH] [--first-port N] [--relay-first-port N] [--interval-ms N]  \
(SYSTEM_SERVICE_IDENTITY_FILE names the sandbox-owner principal's private OIDC configuration)";

fn absolute(value: String, what: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    ensure!(path.is_absolute(), "{what} must be an absolute path");
    Ok(path)
}

impl Config {
    pub fn parse(arguments: &[String]) -> Result<Self> {
        let mut values = BTreeMap::new();
        let mut items = arguments.iter();
        while let Some(flag) = items.next() {
            match flag.as_str() {
                "-h" | "--help" => bail!("{USAGE}"),
                name if name.starts_with("--") => {
                    let value = items
                        .next()
                        .with_context(|| format!("{name} needs a value"))?;
                    values.insert(name.trim_start_matches("--").to_owned(), value.clone());
                }
                other => bail!("unexpected argument {other}\n{USAGE}"),
            }
        }
        let mut take = |name: &str| {
            values
                .remove(name)
                .with_context(|| format!("--{name} is required\n{USAGE}"))
        };
        let root = absolute(take("runtime")?, "--runtime")?;
        let identity_file = PathBuf::from(
            std::env::var_os("SYSTEM_SERVICE_IDENTITY_FILE")
                .context("SYSTEM_SERVICE_IDENTITY_FILE is required")?,
        );
        let mut config = Self {
            vault_dir: root.join("oauth-vault"),
            root,
            sandbox_access: take("sandbox-access")?,
            sandbox_workspace: take("workspace")?,
            policy: SandboxPolicy::load(&absolute(take("policy")?, "--policy")?)?,
            system_url: take("system-url")?,
            ingress_listen: take("ingress-listen")?
                .parse()
                .context("--ingress-listen")?,
            ingress_url: take("ingress-url")?,
            workspace_policy: SandboxPolicy::load(&absolute(
                take("workspace-policy")?,
                "--workspace-policy",
            )?)?,
            sandbox_access_ca: values
                .remove("sandbox-access-ca")
                .map(|p| absolute(p, "--sandbox-access-ca"))
                .transpose()?,
            standard_policy: values
                .remove("standard-policy")
                .map(|p| SandboxPolicy::load(&absolute(p, "--standard-policy")?))
                .transpose()?,
            standard_workspace_policy: values
                .remove("standard-workspace-policy")
                .map(|p| SandboxPolicy::load(&absolute(p, "--standard-workspace-policy")?))
                .transpose()?,
            model_provider: values.remove("model-provider"),
            workspace_image_revision: values.remove("workspace-image-revision"),
            retain_replaced_workspaces: values
                .remove("retain-replaced-workspaces")
                .map(|value| value.parse())
                .transpose()?
                .unwrap_or(false),
            first_port: values
                .remove("first-port")
                .map_or(Ok(18810), |v| v.parse())?,
            relay_first_port: values
                .remove("relay-first-port")
                .map_or(Ok(19000), |v| v.parse())?,
            interval_ms: values
                .remove("interval-ms")
                .map_or(Ok(1000), |v| v.parse())?,
            snapshots: load_snapshots(
                values
                    .remove("snapshots")
                    .map(|p| absolute(p, "--snapshots"))
                    .transpose()?
                    .as_deref(),
            )?,
            identity: system_identity::ServiceClient::load(&identity_file)?,
            identity_file,
        };
        if let Some(path) = values.remove("vault-dir") {
            config.vault_dir = absolute(path, "--vault-dir")?;
        }
        ensure!(
            values.is_empty(),
            "unknown options {:?}\n{USAGE}",
            values.keys()
        );
        ensure!(
            config.standard_policy.is_some() == config.standard_workspace_policy.is_some(),
            "standard thread and workspace policies must be configured together"
        );
        if let Some(revision) = &config.workspace_image_revision {
            ensure!(
                revision.strip_prefix("sha256:").is_some_and(
                    |hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                ),
                "workspace image revision must be an immutable image ID"
            );
        }
        url::Url::parse(&config.system_url).context("--system-url")?;
        ensure!(
            !config.sandbox_access.starts_with("https://") || config.sandbox_access_ca.is_some(),
            "--sandbox-access-ca is required for a TLS sandbox access origin"
        );
        let ingress = url::Url::parse(&config.ingress_url).context("--ingress-url")?;
        ensure!(
            matches!(ingress.scheme(), "http" | "https")
                && ingress.path() == "/"
                && ingress.query().is_none()
                && ingress.username().is_empty(),
            "--ingress-url must be an origin"
        );
        Ok(config)
    }

    pub fn runtime(&self) -> crate::openshell::runtime::Runtime {
        if self.standard_policy.is_some() {
            crate::openshell::runtime::Runtime::Standard
        } else {
            crate::openshell::runtime::Runtime::Docker
        }
    }

    pub fn placement_policy(
        &self,
        runtime: crate::openshell::runtime::Runtime,
        workspace: bool,
    ) -> Result<&SandboxPolicy> {
        use crate::openshell::runtime::Runtime;
        match (runtime, workspace) {
            (Runtime::Docker, false) => Ok(&self.policy),
            (Runtime::Docker, true) => Ok(&self.workspace_policy),
            (Runtime::Standard, false) => self
                .standard_policy
                .as_ref()
                .context("standard thread policy is not configured"),
            (Runtime::Standard, true) => self
                .standard_workspace_policy
                .as_ref()
                .context("standard workspace policy is not configured"),
        }
    }
}

#[derive(serde::Deserialize)]
struct SnapshotFile {
    snapshots: Vec<SnapshotEntry>,
}

#[derive(serde::Deserialize)]
struct SnapshotEntry {
    project: String,
    template: String,
}

/// Reads the project snapshot registry. No path or no file means no snapshots;
/// a file that cannot be parsed is a startup error.
pub fn load_snapshots(path: Option<&Path>) -> Result<HashMap<String, String>> {
    let Some(path) = path else {
        return Ok(HashMap::new());
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading snapshots {}", path.display()));
        }
    };
    let file: SnapshotFile = serde_json::from_slice(&bytes)
        .with_context(|| format!("--snapshots {} is malformed", path.display()))?;
    Ok(file
        .snapshots
        .into_iter()
        .map(|entry| (entry.project.to_ascii_lowercase(), entry.template))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, text: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("snapshots-{}-{name}", uuid::Uuid::new_v4()));
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn snapshots_map_projects_to_templates_and_ignore_other_fields() {
        let path = file(
            "ok",
            r#"{"snapshots":[{"project":"AAAA","template":"project-a","image":"r","fingerprint":"f"}]}"#,
        );
        let map = load_snapshots(Some(&path)).unwrap();
        assert_eq!(map.get("aaaa").map(String::as_str), Some("project-a"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn missing_flag_or_file_means_no_snapshots() {
        assert!(load_snapshots(None).unwrap().is_empty());
        let absent = std::env::temp_dir().join(format!("absent-{}", uuid::Uuid::new_v4()));
        assert!(load_snapshots(Some(&absent)).unwrap().is_empty());
    }

    #[test]
    fn a_malformed_file_is_a_startup_error() {
        let path = file("bad", "{not json");
        let error = load_snapshots(Some(&path)).unwrap_err();
        assert!(format!("{error:#}").contains("malformed"));
        std::fs::remove_file(path).unwrap();
    }
}
