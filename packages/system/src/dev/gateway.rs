//! The local OpenShell gateway: PKI, configuration, CLI registration and the
//! installation model provider. Provider credentials stay inside the gateway.
use super::{
    layout::{Layout, ports, slot},
    secrets::{private_dir, private_file},
    services::docker,
};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    env, fs,
    process::{Command, Stdio},
};

/// Hamster OSS turns OpenShell's upstream telemetry off on every gateway it starts.
pub const OPENSHELL_TELEMETRY: (&str, &str) = ("OPENSHELL_TELEMETRY_ENABLED", "false");

// The base workload and retained managed sandbox runtime images.
pub(super) const DEFAULT_IMAGE: &str = "nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378";
const RUNTIME_IMAGE: &str = "us-central1-docker.pkg.dev/oss-foundry/oss-releases/openshell-sandbox@sha256:86159446aadd2f49b189f75d51b366487829da39ffdae38595b9be1330e2f59f";
const SUPERVISOR_IMAGE: &str = "us-central1-docker.pkg.dev/oss-foundry/oss-releases/openshell-supervisor@sha256:1f272456384169f04546a785814d8e0331dcc42fa21531eb537bb6f4a0e124cf";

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
    crate::native_sandbox::crypto::refresh_signer(&layout.path("tls"))?;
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
        "secp384r1",
        "-genkey",
        "-noout",
        "-out",
        &key,
    ])?;
    run(&[
        "req",
        "-new",
        "-sha384",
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
        "-sha384",
        "-extfile",
        &extensions.to_string_lossy(),
        "-out",
        &operator.join("tls.crt").to_string_lossy(),
    ])?;
    Ok(())
}

#[cfg(test)]
mod pki_tests {
    use super::{Layout, ensure_pki};
    use std::{fs, process::Command};

    #[test]
    fn operator_certificate_uses_p384_and_retains_existing_identity() {
        let directory = tempfile::tempdir().unwrap();
        let layout = Layout {
            system: directory.path().join("source"),
            adam_override: None,
            state: directory.path().to_path_buf(),
            openshell: directory.path().join("unused-openshell"),
            openshell_gateway: directory.path().join("unused-gateway"),
        };
        let tls = layout.path("tls");
        fs::create_dir(&tls).unwrap();
        let run = |args: &[&str]| {
            let output = Command::new("openssl").args(args).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        let ca_key = tls.join("ca.key");
        let ca_cert = tls.join("ca.crt");
        run(&[
            "req",
            "-new",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-384",
            "-nodes",
            "-sha384",
            "-days",
            "1",
            "-subj",
            "/CN=Local PKI test CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-keyout",
            ca_key.to_str().unwrap(),
            "-out",
            ca_cert.to_str().unwrap(),
        ]);
        let retained_ca = fs::read(&ca_cert).unwrap();
        let retained_ca_key = fs::read(&ca_key).unwrap();
        ensure_pki(&layout).unwrap();
        let key = tls.join("operator/tls.key");
        let cert = tls.join("operator/tls.crt");
        assert!(
            run(&["pkey", "-in", key.to_str().unwrap(), "-text", "-noout"]).contains("secp384r1")
        );
        assert!(
            run(&["x509", "-in", cert.to_str().unwrap(), "-text", "-noout"])
                .contains("ecdsa-with-SHA384")
        );
        run(&[
            "verify",
            "-purpose",
            "sslclient",
            "-CAfile",
            ca_cert.to_str().unwrap(),
            cert.to_str().unwrap(),
        ]);
        let retained_key = fs::read(&key).unwrap();
        let retained_cert = fs::read(&cert).unwrap();
        ensure_pki(&layout).unwrap();
        assert_eq!(fs::read(key).unwrap(), retained_key);
        assert_eq!(fs::read(cert).unwrap(), retained_cert);
        assert_eq!(fs::read(ca_key).unwrap(), retained_ca_key);
        assert_eq!(fs::read(ca_cert).unwrap(), retained_ca);
    }
}

pub fn write_config(layout: &Layout) -> Result<()> {
    let identity = configured_identity("SYSTEM_STUDIO_IDENTITY_FILE")?;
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
    let gateway = slot().gateway();
    let supervisor_image = std::env::var("SUPABUILD_OPENSHELL_SUPERVISOR_IMAGE")
        .unwrap_or_else(|_| SUPERVISOR_IMAGE.to_owned());
    let mut config = format!(
        r#"[openshell]
version = 2
[openshell.gateway]
name = "{gateway}"
bind_address = "127.0.0.1:{port}"
compute_driver = "docker"
ssh_host_key_algorithm = "p384"
guest_tls_ca = "{tls}/ca.crt"
# Send each configuration change, such as a provider attach, over the
# supervisor session at once. Supervisors without streamed configuration
# keep polling every 10 seconds.
config_delivery_mode = "push"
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
gateway_id = "{gateway}"
ttl_secs = 300
[openshell.gateway.oidc]
issuer = {issuer}
audience = {audience}
roles_claim = "aud"
user_role = "system-runtime"
admin_role = "system-operator"
scopes_claim = ""
federation_registry_url = "http://127.0.0.1:{access_port}/v1/federation/issuers"
dangerously_allow_insecure_http = true
[openshell.drivers.docker]
socket_path = "{socket}"
sandbox_label = "{gateway}"
supervisor_network_mode = "bridge"
grpc_endpoint = "https://host.docker.internal:{port}"
default_image = "{DEFAULT_IMAGE}"
sandbox_runtime_image = "{RUNTIME_IMAGE}"
supervisor_image = {supervisor_image}
enable_bind_mounts = false
"#,
        port = ports().gateway,
        access_port = ports().sandbox_access,
        issuer = serde_json::to_string(identity.principal().issuer())?,
        audience = serde_json::to_string(identity.audience())?,
        supervisor_image = serde_json::to_string(&supervisor_image)?,
    );
    if let Some(endpoint) = crate::telemetry::environment(&layout.state, "openshell")?
        .get("OTEL_EXPORTER_OTLP_ENDPOINT")
    {
        config.push_str(&format!(
            "\n[openshell.gateway.otlp]\nendpoint = {}\nservice_name = \"openshell-gateway\"\n",
            serde_json::to_string(endpoint)?
        ));
    }
    private_file(&layout.path("gateway.toml"), config.as_bytes())?;
    // Register the gateway for the CLI in the stack's own XDG config.
    let registration = layout.path("config/openshell/gateways").join(&gateway);
    private_dir(&registration.join("mtls"))?;
    private_dir(&registration)?;
    let metadata = json!({"name":gateway,"gateway_endpoint":format!("https://127.0.0.1:{}",ports().gateway),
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
        gateway.as_bytes(),
    )?;
    private_dir(&layout.path("state"))
}

fn configured_identity(variable: &str) -> Result<system_identity::ServiceClient> {
    let path = env::var_os(variable).with_context(|| format!("{variable} is required"))?;
    Ok(system_identity::ServiceClient::load(std::path::Path::new(
        &path,
    ))?)
}

pub fn cli(layout: &Layout, args: &[&str]) -> Result<String> {
    cli_with(layout, args, &[])
}

fn cli_with(layout: &Layout, args: &[&str], extra: &[(&str, &str)]) -> Result<String> {
    let output = Command::new(&layout.openshell)
        .args(["--color", "never", "-g", &slot().gateway()])
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .envs(layout.openshell_env())
        // The operator configures installation providers in the enrolled tenant workspace.
        .env("OPENSHELL_WORKSPACE", slot().tenant())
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
        ("openrouter", "openrouter.profile.yaml"),
        ("tuara", "tuara.profile.yaml"),
        ("github-user", "github-user.profile.yaml"),
        ("github-installation", "github-installation.profile.yaml"),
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

/// Local model credentials stay in OpenShell, which refreshes the authorized-user ADC grant.
fn gcloud_config() -> Result<(String, String)> {
    let home = env::var("HOME").context("HOME is required for Google ADC")?;
    let config = env::var("CLOUDSDK_CONFIG").unwrap_or_else(|_| format!("{home}/.config/gcloud"));
    Ok((home, config))
}

/// Replace the gateway's ADC refresh material with the developer's current ADC.
fn reseed_vertex(layout: &Layout) -> Result<()> {
    let (_, config) = gcloud_config()?;
    let adc: serde_json::Value = serde_json::from_slice(
        &std::fs::read(std::path::Path::new(&config).join("application_default_credentials.json"))
            .context("Google ADC is missing; run `gcloud auth application-default login`")?,
    )?;
    let field = |name: &str| {
        adc[name].as_str().map(str::to_owned).with_context(|| {
            format!("Google ADC has no {name}; run `gcloud auth application-default login`")
        })
    };
    let (client_id, client_secret, refresh_token) = (
        field("client_id")?,
        field("client_secret")?,
        field("refresh_token")?,
    );
    cli_with(
        layout,
        &[
            "provider",
            "refresh",
            "configure",
            "vertex-local",
            "--credential-key",
            "GOOGLE_VERTEX_AI_TOKEN",
            "--strategy",
            "oauth2-refresh-token",
            "--material",
            &format!("client_id={client_id}"),
            "--secret-material-env",
            "client_secret=SUPABUILD_ADC_CLIENT_SECRET",
            "--secret-material-env",
            "refresh_token=SUPABUILD_ADC_REFRESH_TOKEN",
        ],
        &[
            ("SUPABUILD_ADC_CLIENT_SECRET", &client_secret),
            ("SUPABUILD_ADC_REFRESH_TOKEN", &refresh_token),
        ],
    )?;
    Ok(())
}

/// The Google Cloud project the local stack calls Vertex in.
pub fn vertex_project() -> Result<String> {
    super::layout::required_setting(
        "GOOGLE_CLOUD_PROJECT",
        "the Google Cloud project to call Vertex in",
    )
}

pub fn ensure_vertex(layout: &Layout) -> Result<bool> {
    let project = vertex_project()?;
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
        let rotate = [
            "provider",
            "refresh",
            "rotate",
            "vertex-local",
            "--credential-key",
            "GOOGLE_VERTEX_AI_TOKEN",
        ];
        let refreshed = cli(layout, &rotate).or_else(|_| {
            reseed_vertex(layout)?;
            cli(layout, &rotate)
        });
        if refreshed.is_err() {
            eprintln!(
                "[dev] Vertex credential refresh failed; Studio remains available for setup, but model access is not ready."
            );
        }
        return Ok(refreshed.is_ok());
    }
    let (home, config) = gcloud_config()?;
    if !std::path::Path::new(&config)
        .join("application_default_credentials.json")
        .is_file()
    {
        return Ok(false);
    }
    let created = cli_with(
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
    );
    if created.is_err() {
        eprintln!(
            "[dev] Vertex authorization failed; Studio remains available for setup, but model access is not ready."
        );
    }
    Ok(created.is_ok())
}
