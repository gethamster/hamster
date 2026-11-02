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
    /// Operator-pinned images; access admits each only with its exact policy.
    pub image: String,
    pub workspace_image: Option<String>,
    pub policy: SandboxPolicy,
    pub workspace_policy: Option<SandboxPolicy>,
    /// Installation model credential attached to placements without a model broker.
    pub model_provider: Option<String>,
    pub system_url: String,
    /// Private ingress Studio uses to reach each environment.
    pub ingress_listen: std::net::SocketAddr,
    pub ingress_url: String,
    pub vault_dir: PathBuf,
    pub first_port: u16,
    pub interval_ms: u64,
    pub restore: bool,
    pub runtime_bundle: Option<PathBuf>,
    pub identity_file: PathBuf,
    pub identity: system_identity::ServiceClient,
}

const USAGE: &str = "system-agent minion-owner --runtime DIR --sandbox-access URL --workspace NAME \
--image IMAGE --policy PATH --system-url URL --ingress-listen ADDR --ingress-url URL \
[--workspace-image IMAGE --workspace-policy PATH] [--sandbox-access-ca PATH] [--model-provider NAME] \
[--first-port N] [--interval-ms N] [--runtime-bundle DIR] [--no-restore]  \
(SYSTEM_SERVICE_IDENTITY_FILE names the sandbox-owner principal's private OIDC configuration)";

fn immutable(image: &str) -> Result<()> {
    let digest = image
        .strip_prefix("sha256:")
        .or_else(|| image.rsplit_once("@sha256:").map(|(_, digest)| digest))
        .unwrap_or_default();
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "use an immutable image (name@sha256:... or a local sha256: image ID), not a tag"
    );
    Ok(())
}

fn absolute(value: String, what: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    ensure!(path.is_absolute(), "{what} must be an absolute path");
    Ok(path)
}

impl Config {
    pub fn parse(arguments: &[String]) -> Result<Self> {
        let mut values = BTreeMap::new();
        let mut restore = true;
        let mut items = arguments.iter();
        while let Some(flag) = items.next() {
            match flag.as_str() {
                "--no-restore" => restore = false,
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
            image: take("image")?,
            policy: SandboxPolicy::load(&absolute(take("policy")?, "--policy")?)?,
            system_url: take("system-url")?,
            ingress_listen: take("ingress-listen")?
                .parse()
                .context("--ingress-listen")?,
            ingress_url: take("ingress-url")?,
            workspace_image: values.remove("workspace-image"),
            workspace_policy: values
                .remove("workspace-policy")
                .map(|p| absolute(p, "--workspace-policy").and_then(|p| SandboxPolicy::load(&p)))
                .transpose()?,
            sandbox_access_ca: values
                .remove("sandbox-access-ca")
                .map(|p| absolute(p, "--sandbox-access-ca"))
                .transpose()?,
            model_provider: values.remove("model-provider"),
            first_port: values
                .remove("first-port")
                .map_or(Ok(18810), |v| v.parse())?,
            interval_ms: values
                .remove("interval-ms")
                .map_or(Ok(1000), |v| v.parse())?,
            restore,
            runtime_bundle: values
                .remove("runtime-bundle")
                .map(|p| absolute(p, "--runtime-bundle"))
                .transpose()?,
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
        immutable(&config.image)?;
        if let Some(image) = &config.workspace_image {
            immutable(image)?;
        }
        url::Url::parse(&config.system_url).context("--system-url")?;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_must_be_immutable() {
        assert!(immutable(&format!("sha256:{}", "a".repeat(64))).is_ok());
        assert!(immutable("supabuild-dev/thread-minion:latest").is_err());
        assert!(immutable(&format!("registry/x@sha256:{}", "b".repeat(64))).is_ok());
        assert!(immutable("sha256:abc").is_err());
    }
}
