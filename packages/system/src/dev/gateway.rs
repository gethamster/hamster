//! The local OpenShell gateway: PKI, configuration, CLI registration and the
//! installation model provider. Provider credentials stay inside the gateway.
use super::{
    layout::{GATEWAY, Layout, ports},
    secrets::{private_dir, private_file},
    services::docker,
};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    env, fs,
    process::{Command, Stdio},
};

// The sandbox images OpenShell 0.1.6 was qualified with locally.
const DEFAULT_IMAGE: &str = "nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378";
const RUNTIME_IMAGE: &str = "ghcr.io/nvidia/openshell/sandbox@sha256:1038eb5c1f191fa3c34684fd7041b891c78ec570979d487f36e06e08f91bfb63";
const SUPERVISOR_IMAGE: &str = "ghcr.io/nvidia/openshell/supervisor@sha256:ce859a7d77ee515d3fe0b3c7dc61286516f402eb1d25c761d806d9ae5ed96c0b";

fn generate_pki(layout: &Layout, dir: &str) -> Result<()> {
    let output = layout.path(dir);
    if output.join("ca.crt").is_file() {
        return Ok(());
    }
    private_dir(&output)?;
    let status = Command::new(&layout.openshell_gateway)
        .args(["generate-certs", "--output-dir"])
        .arg(&output)
        .args(["--server-san", "host.docker.internal"])
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        bail!("openshell-gateway generate-certs failed for {dir}");
    }
    Ok(())
}

/// Gateway mTLS PKI, plus a separate CA for the minion ingress: workloads trust
/// only the ingress CA, never the one that signs gateway client certificates.
pub fn ensure_pki(layout: &Layout) -> Result<()> {
    generate_pki(layout, "tls")?;
    generate_pki(layout, "ingress-pki")?;
    let ingress = layout.path("mcp-tls");
    private_dir(&ingress)?;
    for (from, to) in [
        ("ca.crt", "ca.pem"),
        ("server/tls.crt", "server.pem"),
        ("server/tls.key", "server.key"),
    ] {
        let target = ingress.join(to);
        if !target.exists() {
            private_file(&target, &fs::read(layout.path("ingress-pki").join(from))?)?;
        }
    }
    Ok(())
}

pub fn write_config(layout: &Layout) -> Result<()> {
    let host = docker(&[
        "context",
        "inspect",
        "--format",
        "{{.Endpoints.docker.Host}}",
    ])?;
    let socket = host
        .strip_prefix("unix://")
        .context("the Docker context must use a local unix socket")?;
    let tls = layout.path("tls");
    let tls = tls.display();
    let config = format!(
        r#"[openshell]
version = 2
[openshell.gateway]
name = "{GATEWAY}"
bind_address = "127.0.0.1:{port}"
compute_driver = "docker"
guest_tls_ca = "{tls}/ca.crt"
[openshell.gateway.tls]
cert_path = "{tls}/server/tls.crt"
key_path = "{tls}/server/tls.key"
client_ca_path = "{tls}/ca.crt"
[openshell.gateway.mtls_auth]
enabled = true
[openshell.drivers.docker]
socket_path = "{socket}"
sandbox_label = "{GATEWAY}"
supervisor_network_mode = "bridge"
grpc_endpoint = "https://host.docker.internal:{port}"
default_image = "{DEFAULT_IMAGE}"
sandbox_runtime_image = "{RUNTIME_IMAGE}"
supervisor_image = "{SUPERVISOR_IMAGE}"
enable_bind_mounts = false
"#,
        port = ports::GATEWAY
    );
    private_file(&layout.path("gateway.toml"), config.as_bytes())?;
    // Register the gateway for the CLI in the stack's own XDG config.
    let registration = layout.path("config/openshell/gateways").join(GATEWAY);
    private_dir(&registration.join("mtls"))?;
    let metadata = json!({"name":GATEWAY,"gateway_endpoint":format!("https://127.0.0.1:{}",ports::GATEWAY),
        "is_remote":false,"gateway_port":0,"auth_mode":"mtls"});
    private_file(
        &registration.join("metadata.json"),
        &serde_json::to_vec_pretty(&metadata)?,
    )?;
    for (from, to) in [
        ("ca.crt", "ca.crt"),
        ("client/tls.crt", "tls.crt"),
        ("client/tls.key", "tls.key"),
    ] {
        private_file(
            &registration.join("mtls").join(to),
            &fs::read(layout.path("tls").join(from))?,
        )?;
    }
    private_file(
        &layout.path("config/openshell/active_gateway"),
        GATEWAY.as_bytes(),
    )?;
    private_dir(&layout.path("state"))
}

pub fn cli(layout: &Layout, args: &[&str]) -> Result<String> {
    cli_with(layout, args, &[])
}

fn cli_with(layout: &Layout, args: &[&str], extra: &[(&str, &str)]) -> Result<String> {
    let output = Command::new(&layout.openshell)
        .args(["--color", "never", "-g", GATEWAY])
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .envs(layout.openshell_env())
        .envs(extra.iter().copied())
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!(
            "openshell {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Imports the provider profiles the sandboxes use.
pub fn ensure_profiles(layout: &Layout) -> Result<()> {
    let examples = layout.examples().join("thread-minion");
    let profiles = cli(layout, &["provider", "profile", "list"])?;
    for (id, file) in [
        ("google-vertex-ai", "google-vertex-ai.profile.yaml"),
        ("claude-subscription", "claude-subscription.profile.yaml"),
    ] {
        if !profiles
            .lines()
            .any(|line| line.split_whitespace().next() == Some(id))
        {
            let path = examples.join(file);
            cli(
                layout,
                &[
                    "provider",
                    "profile",
                    "import",
                    "--file",
                    &path.to_string_lossy(),
                ],
            )?;
        }
    }
    Ok(())
}

pub fn has_provider(layout: &Layout, name: &str) -> Result<bool> {
    let providers = cli(layout, &["provider", "list"])?;
    Ok(providers
        .lines()
        .any(|line| line.split_whitespace().next() == Some(name)))
}

/// Copies one credential from the developer's environment (`.env`) into the
/// gateway provider `name`, creating it or updating it in place, so editing
/// `.env` and restarting rotates it. The value reaches the CLI through its
/// environment, never argv; sandboxes only ever see a placeholder.
/// Returns false when the variable is unset.
pub fn sync_provider(layout: &Layout, name: &str, kind: &str, variable: &str) -> Result<bool> {
    let Some(value) = env::var(variable)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    else {
        return Ok(false);
    };
    let secret = [(variable, value.as_str())];
    if has_provider(layout, name)? {
        cli_with(
            layout,
            &["provider", "update", name, "--credential", variable],
            &secret,
        )?;
    } else {
        cli_with(
            layout,
            &[
                "provider",
                "create",
                "--name",
                name,
                "--type",
                kind,
                "--credential",
                variable,
            ],
            &secret,
        )?;
    }
    Ok(true)
}

/// Local model credentials stay in OpenShell, which refreshes the authorized-user ADC grant.
pub fn ensure_vertex(layout: &Layout) -> Result<bool> {
    let project =
        env::var("GOOGLE_CLOUD_PROJECT").unwrap_or_else(|_| "oss-tenant-team-systems".into());
    if has_provider(layout, "vertex-local")? {
        cli(
            layout,
            &[
                "provider",
                "update",
                "vertex-local",
                "--config",
                &format!("VERTEX_AI_PROJECT_ID={project}"),
                "--config",
                "VERTEX_AI_REGION=global",
            ],
        )?;
        cli(
            layout,
            &[
                "provider",
                "refresh",
                "rotate",
                "vertex-local",
                "--credential-key",
                "GOOGLE_VERTEX_AI_TOKEN",
            ],
        )?;
        return Ok(true);
    }
    let home = env::var("HOME").context("HOME is required for Google ADC")?;
    let config = env::var("CLOUDSDK_CONFIG").unwrap_or_else(|_| format!("{home}/.config/gcloud"));
    if !std::path::Path::new(&config)
        .join("application_default_credentials.json")
        .is_file()
    {
        return Ok(false);
    }
    cli_with(
        layout,
        &[
            "provider",
            "create",
            "--name",
            "vertex-local",
            "--type",
            "google-vertex-ai",
            "--from-gcloud-adc",
            "--config",
            &format!("VERTEX_AI_PROJECT_ID={project}"),
            "--config",
            "VERTEX_AI_REGION=global",
        ],
        &[("HOME", &home), ("CLOUDSDK_CONFIG", &config)],
    )?;
    Ok(true)
}
