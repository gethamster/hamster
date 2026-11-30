//! Owner configuration. Paths and ports come from arguments; the lifecycle
//! bearer comes only from the environment, never argv.
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, path::PathBuf};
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
    /// The revision every team workspace is wanted at (`workspace/image.rs`). None
    /// only in an owner built without `parse`, which then replaces none for its image.
    pub workspace_image_revision: Option<String>,
    /// The installed release's agent, delivered into each sandbox at start.
    pub sandbox_agent: Option<super::agent_bundle::SandboxAgent>,
    pub retain_replaced_workspaces: bool,
    /// Runtimes whose thread sandboxes step up one size after running out of
    /// memory. Their operator declared the larger sizes in sandbox access.
    pub step_up_runtimes: Vec<crate::openshell::runtime::Runtime>,
    /// The thread sandbox sizes this host may place on its sized runtimes
    /// (`step_up_runtimes`), smallest first. Studio offers only these in Settings >
    /// Delivery. Without `--thread-sizes`: Standard, plus Large where step-up is on.
    pub thread_sizes: Vec<super::delivery::size::Size>,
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
}

const USAGE: &str = "system-agent minion-owner --runtime DIR --sandbox-access URL --workspace NAME \
--policy PATH --workspace-policy PATH \
--system-url URL --ingress-listen ADDR --ingress-url URL [--sandbox-access-ca PATH] [--model-provider NAME] \
[--sandbox-agent DIR] [--step-up-runtimes standard,docker] [--thread-sizes small,standard,large,extra-large] [--first-port N] [--relay-first-port N] [--interval-ms N]  \
(SYSTEM_SERVICE_IDENTITY_FILE names the sandbox-owner principal's private OIDC configuration)";

fn absolute(value: String, what: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    ensure!(path.is_absolute(), "{what} must be an absolute path");
    Ok(path)
}

/// `standard`, `docker` or both, comma-separated.
fn step_up_runtimes(value: &str) -> Result<Vec<crate::openshell::runtime::Runtime>> {
    use crate::openshell::runtime::Runtime;
    let mut runtimes = Vec::new();
    for name in value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let runtime = match name {
            "standard" => Runtime::Standard,
            "docker" => Runtime::Docker,
            other => bail!("--step-up-runtimes names standard or docker, not {other}"),
        };
        if !runtimes.contains(&runtime) {
            runtimes.push(runtime);
        }
    }
    Ok(runtimes)
}

/// The sizes a host offers: the operator's list with the Standard base always in it, or
/// without one, Standard and (where step-up is on, as phase 1 hosts declare) Large.
fn thread_sizes(
    listed: Vec<super::delivery::size::Size>,
    step_up: bool,
) -> Vec<super::delivery::size::Size> {
    use super::delivery::size::Size;
    let mut sizes = if listed.is_empty() && step_up {
        vec![Size::Standard, Size::Large]
    } else {
        listed
    };
    if !sizes.contains(&Size::Standard) {
        sizes.push(Size::Standard);
    }
    sizes.sort();
    sizes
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
            workspace_image_revision: None,
            sandbox_agent: super::agent_bundle::SandboxAgent::locate(
                values
                    .remove("sandbox-agent")
                    .map(|p| absolute(p, "--sandbox-agent"))
                    .transpose()?,
            )?,
            retain_replaced_workspaces: values
                .remove("retain-replaced-workspaces")
                .map(|value| value.parse())
                .transpose()?
                .unwrap_or(false),
            step_up_runtimes: values
                .remove("step-up-runtimes")
                .map(|value| step_up_runtimes(&value))
                .transpose()?
                .unwrap_or_default(),
            thread_sizes: values
                .remove("thread-sizes")
                .map(|value| super::delivery::size::Size::parse_list(&value))
                .transpose()?
                .unwrap_or_default(),
            first_port: values
                .remove("first-port")
                .map_or(Ok(18810), |v| v.parse())?,
            relay_first_port: values
                .remove("relay-first-port")
                .map_or(Ok(19000), |v| v.parse())?,
            interval_ms: values
                .remove("interval-ms")
                .map_or(Ok(1000), |v| v.parse())?,
            identity: crate::integration_config::load_service_identity(&identity_file)?,
            identity_file,
        };
        config.thread_sizes = thread_sizes(
            std::mem::take(&mut config.thread_sizes),
            !config.step_up_runtimes.is_empty(),
        );
        // Installers that still name the team-workspace image digest are accepted. The
        // digest changes on every image build, so it no longer decides a replacement.
        values.remove("workspace-image-revision");
        config.workspace_image_revision = Some(super::workspace::image::installed(
            config.sandbox_agent.as_ref(),
        ));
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
        // Workspace ports count up from WORKSPACE_PORT_OFFSET above the first port.
        ensure!(
            config
                .first_port
                .checked_add(super::WORKSPACE_PORT_OFFSET)
                .is_some(),
            "--first-port leaves no room for workspace ports"
        );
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
