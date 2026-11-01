//! Owner configuration. Paths and ports come from arguments; the lifecycle
//! bearer comes only from the environment, never argv.
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, path::PathBuf};

pub struct Config {
    /// Private runtime holding records, journal, credentials and execution.json.
    pub root: PathBuf,
    pub openshell_cli: PathBuf,
    pub gateway: String,
    /// Immutable images (`sha256:<64 hex>`).
    pub image: String,
    pub workspace_image: Option<String>,
    pub policy: PathBuf,
    pub workspace_policy: Option<PathBuf>,
    pub system_url: String,
    pub vault_dir: PathBuf,
    pub first_port: u16,
    pub interval_ms: u64,
    pub restore: bool,
    pub runtime_bundle: Option<PathBuf>,
    pub identity: system_identity::ServiceClient,
}

const USAGE: &str = "system-agent minion-owner --runtime DIR --openshell-cli PATH --gateway NAME \
--image sha256:... --policy PATH --system-url URL \
[--workspace-image sha256:... --workspace-policy PATH] [--first-port N] [--interval-ms N] \
[--runtime-bundle DIR] [--no-restore]  (SYSTEM_SERVICE_IDENTITY_FILE names the private OIDC configuration)";

fn immutable(image: &str) -> Result<()> {
    let digest = image
        .strip_prefix("sha256:")
        .or_else(|| image.rsplit_once("@sha256:").map(|(_, digest)| digest))
        .unwrap_or_default();
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "use the immutable image ID (sha256:...), not a tag"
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
        let mut config = Self {
            vault_dir: root.join("oauth-vault"),
            root,
            openshell_cli: absolute(take("openshell-cli")?, "--openshell-cli")?,
            gateway: take("gateway")?,
            image: take("image")?,
            policy: absolute(take("policy")?, "--policy")?,
            system_url: take("system-url")?,
            workspace_image: values.remove("workspace-image"),
            workspace_policy: values
                .remove("workspace-policy")
                .map(|p| absolute(p, "--workspace-policy"))
                .transpose()?,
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
            identity: system_identity::ServiceClient::load(&PathBuf::from(
                std::env::var_os("SYSTEM_SERVICE_IDENTITY_FILE")
                    .context("SYSTEM_SERVICE_IDENTITY_FILE is required")?,
            ))?,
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
        Ok(config)
    }

    /// OpenShell CLI configuration passed through from the owner's environment.
    pub fn openshell_environment() -> Vec<(String, String)> {
        [
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "OPENSHELL_LOCAL_TLS_DIR",
            "OPENSHELL_WORKSPACE",
            "HOME",
        ]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_must_be_immutable() {
        assert!(immutable(&format!("sha256:{}", "a".repeat(64))).is_ok());
        assert!(immutable("supabuild-dev/thread-minion:latest").is_err());
        assert!(immutable("sha256:abc").is_err());
    }
}
