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

/// Listener TLS and an operator certificate bootstrap workspace membership.
pub fn ensure_pki(layout: &Layout) -> Result<()> {
    generate_pki(layout, "tls")?;
    let operator = layout.path("tls/operator");
    if operator.join("tls.crt").is_file() {
        return Ok(());
    }
    private_dir(&operator)?;
    let key = operator.join("tls.key");
    private_file(&key, b"")?;
    let extensions = operator.join("extensions.cnf");
    private_file(&extensions, b"basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n")?;
    let run = |args: &[&str]| -> Result<()> {
        let result = Command::new("openssl").args(args).output()?;
        anyhow::ensure!(
            result.status.success(),
            "local operator certificate generation failed"
        );
        Ok(())
    };
    let key = key.to_string_lossy();
    let csr = operator.join("request.csr").to_string_lossy().into_owned();
    run(&[
        "ecparam",
        "-name",
        "prime256v1",
        "-genkey",
        "-noout",
        "-out",
        &key,
    ])?;
    run(&[
        "req",
        "-new",
        "-key",
        &key,
        "-subj",
        "/CN=System local operator/OU=operator",
        "-out",
        &csr,
    ])?;
    run(&[
        "x509",
        "-req",
        "-in",
        &csr,
        "-CA",
        &layout.path("tls/ca.crt").to_string_lossy(),
        "-CAkey",
        &layout.path("tls/ca.key").to_string_lossy(),
        "-set_serial",
        &format!("0x{}", uuid::Uuid::new_v4().simple()),
        "-days",
        "365",
        "-sha256",
        "-extfile",
        &extensions.to_string_lossy(),
        "-out",
        &operator.join("tls.crt").to_string_lossy(),
    ])?;
    Ok(())
}

pub fn write_config(layout: &Layout) -> Result<()> {
    let identity = configured_identity("SYSTEM_STUDIO_IDENTITY_FILE")?;
    let owner = configured_identity("SYSTEM_OWNER_IDENTITY_FILE")?;
    anyhow::ensure!(
        identity.principal().issuer() == owner.principal().issuer()
            && identity.audience() == owner.audience(),
        "local owner identity must use the installation issuer and audience"
    );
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
operator_enabled = true
[openshell.gateway.gateway_jwt]
signing_key_path = "{tls}/jwt/signing.pem"
public_key_path = "{tls}/jwt/public.pem"
kid_path = "{tls}/jwt/kid"
gateway_id = "{GATEWAY}"
ttl_secs = 300
[openshell.gateway.oidc]
issuer = {issuer}
audience = {audience}
roles_claim = "aud"
user_role = "system-runtime"
admin_role = "system-operator"
scopes_claim = ""
federation_registry_url = "http://127.0.0.1:{studio_port}/internal/openshell/issuers"
dangerously_allow_insecure_http = true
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
        port = ports::GATEWAY,
        studio_port = ports::STUDIO,
        issuer = serde_json::to_string(identity.principal().issuer())?,
        audience = serde_json::to_string(identity.audience())?,
    );
    private_file(&layout.path("gateway.toml"), config.as_bytes())?;
    // Register the gateway for the CLI in the stack's own XDG config.
    let registration = layout.path("config/openshell/gateways").join(GATEWAY);
    private_dir(&registration.join("mtls"))?;
    private_dir(&registration)?;
    let metadata = json!({"name":GATEWAY,"gateway_endpoint":format!("https://127.0.0.1:{}",ports::GATEWAY),
        "is_remote":false,"gateway_port":0,"auth_mode":"mtls"});
    private_file(
        &registration.join("metadata.json"),
        &serde_json::to_vec_pretty(&metadata)?,
    )?;
    for (from, to) in [
        ("ca.crt", "ca.crt"),
        ("operator/tls.crt", "tls.crt"),
        ("operator/tls.key", "tls.key"),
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
    let owner_registration = layout.path("config-owner/openshell/gateways").join(GATEWAY);
    private_dir(&owner_registration.join("mtls"))?;
    // The owner writes its refreshed OIDC token here and refuses a directory others can read.
    private_dir(&owner_registration)?;
    private_file(
        &owner_registration.join("mtls/ca.crt"),
        &fs::read(layout.path("tls/ca.crt"))?,
    )?;
    private_file(
        &owner_registration.join("metadata.json"),
        &serde_json::to_vec(&json!({
            "name":GATEWAY,"gateway_endpoint":format!("https://127.0.0.1:{}",ports::GATEWAY),
            "is_remote":false,"gateway_port":0,"auth_mode":"oidc",
            "oidc_issuer":owner.principal().issuer(),"oidc_client_id":owner.client_id(),"oidc_audience":owner.audience()
        }))?,
    )?;
    private_dir(&layout.path("state"))
}

fn configured_identity(variable: &str) -> Result<system_identity::ServiceClient> {
    let path = env::var_os(variable).with_context(|| format!("{variable} is required"))?;
    Ok(system_identity::ServiceClient::load(std::path::Path::new(
        &path,
    ))?)
}

/// The operator grants only the two registered runtime principals their workspace.
pub fn ensure_workspace(layout: &Layout) -> Result<()> {
    let workspaces = cli(layout, &["workspace", "list", "-o", "json"])?;
    let value: serde_json::Value = serde_json::from_str(&workspaces)?;
    let workspaces = value["workspaces"]
        .as_array()
        .context("workspace listing omitted workspaces")?;
    if !workspaces
        .iter()
        .any(|workspace| workspace["name"] == GATEWAY)
    {
        cli(layout, &["workspace", "create", "--name", GATEWAY])?;
    }
    for variable in ["SYSTEM_RUNTIME_IDENTITY_FILE", "SYSTEM_OWNER_IDENTITY_FILE"] {
        let identity = configured_identity(variable)?;
        let added = cli(
            layout,
            &[
                "workspace",
                "member",
                "add",
                "--workspace",
                GATEWAY,
                "--subject",
                &identity.principal().gateway_subject(),
                "--role",
                "user",
            ],
        );
        // Every start re-applies membership; a principal added by an earlier start is kept.
        match added {
            Err(error) if error.to_string().contains("already exists") => {}
            other => {
                other?;
            }
        }
    }
    Ok(())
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
        .env("OPENSHELL_WORKSPACE", GATEWAY)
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
