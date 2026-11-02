//! Provider operations through OpenShell's own CLI on one configured gateway.
//! The gateway credentials stay in the owner's private configuration; nothing
//! here is placed in a workload.
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, Command};

/// Gateway-visible state of one sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sandbox {
    pub id: String,
    pub phase: String,
}

/// What to run in a new environment.
pub struct Create<'a> {
    pub name: &'a str,
    pub image: &'a str,
    pub policy: &'a Path,
    pub providers: &'a [String],
    pub command: &'a [&'a str],
}

#[derive(Clone)]
pub struct OpenShell {
    cli: PathBuf,
    gateway: String,
    environment: Vec<(String, String)>,
    identity: system_identity::ServiceClient,
    token_path: PathBuf,
}

/// The first JSON object in CLI output. Credential-refresh notices can surround the
/// document; they are not part of the provider's answer.
pub fn first_object(text: &str) -> Result<Value> {
    let start = text
        .find("\n{")
        .map(|at| at + 1)
        .or_else(|| text.starts_with('{').then_some(0))
        .context("no JSON object in output")?;
    let mut values = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
    values
        .next()
        .context("no JSON object in output")?
        .context("invalid JSON object")
}

/// Provider-safe sandbox names: lowercase letters, digits and '-'.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 19
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl OpenShell {
    /// Uses only the OpenShell configuration variables from `environment`.
    pub fn new(
        cli: PathBuf,
        gateway: String,
        environment: Vec<(String, String)>,
        identity: system_identity::ServiceClient,
    ) -> Result<Self> {
        ensure!(cli.is_absolute(), "OpenShell CLI path must be absolute");
        ensure!(
            !gateway.is_empty()
                && gateway != "."
                && gateway != ".."
                && gateway
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid OpenShell gateway name"
        );
        let configured = |key| {
            environment
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| PathBuf::from(value))
        };
        let root = configured("XDG_CONFIG_HOME")
            .or_else(|| configured("HOME").map(|home| home.join(".config")))
            .context("OpenShell configuration directory is required")?;
        ensure!(
            root.is_absolute(),
            "OpenShell configuration directory must be absolute"
        );
        let token_path = root
            .join("openshell/gateways")
            .join(&gateway)
            .join("oidc_token.json");
        validate_gateway_identity(&token_path, &identity)?;
        Ok(Self {
            cli,
            gateway,
            environment,
            identity,
            token_path,
        })
    }

    async fn refresh_identity(&self) -> Result<()> {
        use std::{
            fs,
            io::Write,
            os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        };
        // A changed CLI profile must never silently switch the owner to mTLS.
        validate_gateway_identity(&self.token_path, &self.identity)?;
        let token = self.identity.access_token().await?;
        let parent = self.token_path.parent().context("OpenShell token parent")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let metadata = fs::symlink_metadata(parent)?;
        ensure!(
            metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
            "OpenShell gateway configuration must be private"
        );
        let temporary = parent.join(format!(".system-token-{}", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            serde_json::to_writer(
                &mut file,
                &serde_json::json!({
                    "access_token": token.expose(), "expires_at": token.expires_at(),
                    "issuer": token.principal().issuer(), "client_id": self.identity.client_id()
                }),
            )?;
            file.flush()?;
            file.sync_all()?;
            fs::rename(&temporary, &self.token_path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.cli);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .envs(self.environment.iter().cloned())
            .args(["--color", "never", "-g", &self.gateway])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn run(&self, args: &[&str]) -> Result<String> {
        self.refresh_identity().await?;
        let output =
            tokio::time::timeout(Duration::from_secs(300), self.command().args(args).output())
                .await
                .with_context(|| format!("openshell {} timed out", label(args)))??;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            bail!(
                "openshell {} failed ({}): {}",
                label(args),
                output.status,
                detail.trim().chars().take(300).collect::<String>()
            );
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    pub async fn sandbox(&self, name: &str) -> Result<Sandbox> {
        let text = self.run(&["sandbox", "get", name, "-o", "json"]).await?;
        let value = first_object(&text).context("sandbox get JSON")?;
        let id = value["id"]
            .as_str()
            .context("OpenShell sandbox ID missing")?;
        Ok(Sandbox {
            id: id.into(),
            phase: value["phase"].as_str().unwrap_or("Unknown").into(),
        })
    }

    /// Creates a new environment; an existing sandbox name is never adopted.
    pub async fn create(&self, spec: &Create<'_>) -> Result<Sandbox> {
        ensure!(valid_name(spec.name), "invalid sandbox name {}", spec.name);
        ensure!(
            spec.policy.is_absolute() && !spec.command.is_empty(),
            "creation requires an absolute policy and a command"
        );
        let policy = spec.policy.to_str().context("policy path must be UTF-8")?;
        let mut args = vec![
            "sandbox",
            "create",
            "--name",
            spec.name,
            "--from",
            spec.image,
            "--policy",
            policy,
            "--no-auto-providers",
            "--detach",
        ];
        for provider in spec.providers {
            args.extend(["--provider", provider.as_str()]);
        }
        args.push("--");
        args.extend(spec.command);
        self.run(&args).await?;
        let created = self.sandbox(spec.name).await?;
        self.wait_ready(spec.name, &created.id).await?;
        Ok(Sandbox {
            phase: "Ready".into(),
            ..created
        })
    }

    /// Starts the exact recorded sandbox if stopped and waits until it serves.
    pub async fn wake(&self, name: &str, id: &str) -> Result<()> {
        let current = self.sandbox(name).await?;
        ensure!(
            current.id == id,
            "sandbox identity changed; explicit recovery is required"
        );
        if current.phase == "Stopped" {
            self.run(&["sandbox", "start", name]).await?;
        }
        self.wait_ready(name, id).await
    }

    pub async fn stop(&self, name: &str, id: &str) -> Result<Sandbox> {
        ensure!(
            self.sandbox(name).await?.id == id,
            "sandbox identity changed; refusing to stop another environment"
        );
        self.run(&["sandbox", "stop", name]).await?;
        self.sandbox(name).await
    }

    pub async fn restart(&self, name: &str, id: &str) -> Result<()> {
        self.run(&["sandbox", "stop", name]).await?;
        self.wait(name, |s| s.phase != "Ready" && s.phase != "Stopping")
            .await?;
        self.run(&["sandbox", "start", name]).await?;
        self.wait_ready(name, id).await
    }

    async fn wait_ready(&self, name: &str, id: &str) -> Result<()> {
        let sandbox = self
            .wait(name, |s| {
                s.id != id || matches!(s.phase.as_str(), "Ready" | "Failed" | "Error")
            })
            .await?;
        ensure!(sandbox.id == id, "OpenShell sandbox identity changed");
        ensure!(
            sandbox.phase == "Ready",
            "OpenShell sandbox failed readiness"
        );
        Ok(())
    }

    async fn wait(&self, name: &str, done: impl Fn(&Sandbox) -> bool) -> Result<Sandbox> {
        for _ in 0..480 {
            let sandbox = self.sandbox(name).await?;
            if done(&sandbox) {
                return Ok(sandbox);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        bail!("sandbox {name} did not reach the expected phase within two minutes")
    }

    pub async fn upload(&self, name: &str, local: &Path, remote: &str) -> Result<()> {
        let local = local.to_str().context("upload path must be UTF-8")?;
        self.run(&["sandbox", "upload", name, local, remote, "--no-git-ignore"])
            .await
            .map(|_| ())
    }

    /// Start only the verified, owner-staged runtime in a generic hosted guest.
    pub async fn start_bundle(&self, name: &str, delivery: bool) -> Result<()> {
        let role = if delivery { "minion" } else { "chief" };
        self.run(&["sandbox", "exec", name, "--", "/bin/sh", "-c", &format!(
            "chmod -R u+rx /sandbox/.system-runtime/bin; chmod u+x /sandbox/.system-runtime/entry.sh; nohup /sandbox/.system-runtime/entry.sh {role} >/sandbox/.system-runtime/runtime.log 2>&1 </dev/null &"
        )]).await.map(|_| ())
    }

    pub async fn has_provider(&self, provider: &str) -> Result<bool> {
        Ok(first_columns(&self.run(&["provider", "list"]).await?).any(|c| c == provider))
    }

    pub async fn ensure_attached(&self, name: &str, provider: &str) -> Result<()> {
        let attached = self.run(&["sandbox", "provider", "list", name]).await?;
        if !first_columns(&attached).any(|c| c == provider) {
            self.run(&["sandbox", "provider", "attach", name, provider, "--wait"])
                .await?;
        }
        Ok(())
    }

    /// Forwards a loopback port to the sandbox's agent port until the child exits.
    pub async fn forward(
        &self,
        name: &str,
        target_port: u16,
        local_port: u16,
        log: &Path,
    ) -> Result<Child> {
        self.refresh_identity().await?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?;
        Ok(self
            .command()
            .args(["forward", "service", name, "--target-port"])
            .arg(target_port.to_string())
            .arg("--local")
            .arg(format!("127.0.0.1:{local_port}"))
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?)
    }
}

fn validate_gateway_identity(
    token_path: &Path,
    identity: &system_identity::ServiceClient,
) -> Result<()> {
    let metadata = token_path.with_file_name("metadata.json");
    let value: Value = serde_json::from_slice(
        &std::fs::read(&metadata).context("read owner OpenShell gateway metadata")?,
    )?;
    ensure!(
        value["auth_mode"].as_str() == Some("oidc")
            && value["oidc_issuer"].as_str() == Some(identity.principal().issuer())
            && value["oidc_client_id"].as_str() == Some(identity.client_id())
            && value["oidc_audience"].as_str() == Some(identity.audience()),
        "owner OpenShell gateway must use its configured OIDC issuer, client and audience"
    );
    Ok(())
}

fn first_columns(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter_map(|line| line.split_whitespace().next())
}

fn label(args: &[&str]) -> String {
    args.iter().take(2).copied().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_provider_safe() {
        for name in ["tm-0123456789ab", "a", "tw-0123456789ab-2"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["", "-x", "Upper", "a/b", "a_b", "01234567890123456789"] {
            assert!(!valid_name(name), "{name}");
        }
    }

    #[test]
    fn provider_listings_match_whole_first_columns() {
        let listing = "NAME TYPE\nanthropic anthropic\nclaude-sub-abc claude\n";
        assert!(first_columns(listing).any(|c| c == "anthropic"));
        assert!(!first_columns(listing).any(|c| c == "claude"));
    }
}

#[cfg(test)]
mod output_tests {
    use super::first_object;

    #[test]
    fn provider_json_survives_surrounding_notices() {
        let doc = "{\n  \"id\": \"a\",\n  \"phase\": \"Ready\"\n}\n";
        assert_eq!(first_object(doc).unwrap()["id"], "a");
        let noisy =
            format!("Warning: OIDC token refresh failed; continuing\n{doc}trailing notice\n");
        assert_eq!(first_object(&noisy).unwrap()["phase"], "Ready");
        assert!(first_object("Error: nothing").is_err());
    }
}
