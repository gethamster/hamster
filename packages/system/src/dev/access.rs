//! The tenant's private sandbox access, run locally exactly as the cloud runs it.
//!
//! Access fronts the Docker-driver gateway and is the only holder of its operator
//! certificate. Studio, the lifecycle owner and the agent reach OpenShell only
//! through it with their own tenant Zitadel principals, and access asks Studio to
//! authorize every operation. The `local` profile relaxes loopback transport only.
//!
//! Enrollment uses the platform's provisioner check unchanged: a Google
//! service-account ID token. Developers impersonate a shared, role-less dev
//! provisioner (`SUPABUILD_SANDBOX_PROVISIONER` overrides it) with gcloud.
use super::{
    layout::{Layout, ports, slot},
    secrets::{private_dir, private_file},
};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{env, path::Path, process::Command, time::Duration};

/// Shared dev provisioner in the default dev project; it holds no roles.
const PROVISIONER: &str =
    "supabuild-dev-provisioner@oss-tenant-team-systems.iam.gserviceaccount.com";

pub fn origin() -> String {
    format!("http://127.0.0.1:{}", ports().sandbox_access)
}

fn provisioner() -> String {
    env::var("SUPABUILD_SANDBOX_PROVISIONER").unwrap_or_else(|_| PROVISIONER.into())
}

fn identity(variable: &str) -> Result<system_identity::ServiceClient> {
    let path = env::var_os(variable).with_context(|| format!("{variable} is required"))?;
    Ok(system_identity::ServiceClient::load(Path::new(&path))?)
}

fn file(variable: &str) -> Result<String> {
    env::var(variable).with_context(|| format!("{variable} is required"))
}

/// Writes the operator configuration: pinned owner placements, the provider broker,
/// and the gateway operator credential that only access holds.
pub fn write_config(layout: &Layout, minion_image: &str, workspace_image: &str) -> Result<()> {
    let policy = identity("SYSTEM_POLICY_IDENTITY_FILE")?;
    private_dir(&layout.path("access-state"))?;
    let tls = layout.path("tls");
    let config = json!({
        "deployment_profile": "local",
        "provider_execution_scope": "process",
        "instance_id": slot().tenant(),
        "listen": format!("127.0.0.1:{}", ports().sandbox_access),
        "issuer": policy.principal().issuer(),
        "audience": policy.audience(),
        "gateway_endpoint": format!("https://127.0.0.1:{}", ports().gateway),
        // The runtime's per-session tool template is unused locally; it pins the
        // gateway's default guest so a rebuilt minion image never conflicts with it.
        "sandbox_image": super::gateway::DEFAULT_IMAGE,
        "owner_placements": [
            {"template": "thread-minion", "image": minion_image, "resources": "owner-4cpu-8gib",
             "policy_file": layout.path("policies/thread-minion.yaml")},
            {"template": "team-workspace", "image": workspace_image, "resources": "owner-4cpu-8gib",
             "policy_file": layout.path("policies/team-workspace.yaml")},
        ],
        // Studio runs subscription sign-in clients in this template's sandboxes when
        // `STUDIO_PROVIDER_SIGNIN=hosted` (a loopback stack signs in in process).
        "studio_placements": [
            {"template": "provider-sign-in", "image": minion_image, "resources": "sign-in-500m-512mi",
             "policy_file": layout.path("policies/provider-sign-in.yaml")},
        ],
        "owner_installation_providers": ["vertex-local"],
        "studio_endpoint_template": format!("http://127.0.0.1:{}/internal/sandbox/authorize", ports().studio),
        "google_audience": origin(),
        "provisioner_emails": [provisioner()],
        "state_dir": layout.path("access-state"),
        // Access's own service identity and its policy broker are the network-policy principal.
        "service_identity_file": file("SYSTEM_POLICY_IDENTITY_FILE")?,
        "policy_identity_file": file("SYSTEM_POLICY_IDENTITY_FILE")?,
        "private_ca_file": tls.join("ca.crt"),
        "admin_client_cert_file": tls.join("operator/tls.crt"),
        "admin_client_key_file": tls.join("operator/tls.key"),
        "github_app": github_app()?,
    });
    private_file(
        &layout.path("access.json"),
        &serde_json::to_vec_pretty(&config)?,
    )
}

/// With `SUPABUILD_DEV_GITHUB_IN_ACCESS=1`, access holds the stack's GitHub App
/// as it does for hosted tenants, and Studio gets none of its settings and learns
/// the App from access (`stack.rs`). The App's callback stays Studio's own.
fn github_app() -> Result<serde_json::Value> {
    if !github_access_mode() {
        return Ok(serde_json::Value::Null);
    }
    let app_id: u64 = file("STUDIO_GITHUB_APP_ID")?
        .parse()
        .context("STUDIO_GITHUB_APP_ID must be a number")?;
    Ok(json!({
        "app_id": app_id,
        "client_id": file("STUDIO_GITHUB_CLIENT_ID")?,
        "slug": file("STUDIO_GITHUB_APP_SLUG")?,
        "private_key_file": file("STUDIO_GITHUB_PRIVATE_KEY_FILE")?,
        "client_secret_file": file("STUDIO_GITHUB_CLIENT_SECRET_FILE")?,
    }))
}

/// Whether sandbox access, not Studio, holds the stack's GitHub App.
pub fn github_access_mode() -> bool {
    env::var("SUPABUILD_DEV_GITHUB_IN_ACCESS").as_deref() == Ok("1")
}

/// A Google ID token for the dev provisioner, minted by the developer's gcloud sign-in.
pub fn provisioner_token() -> Result<String> {
    let output = Command::new("gcloud")
        .args(["auth", "print-identity-token", "--include-email"])
        .arg(format!("--impersonate-service-account={}", provisioner()))
        .arg(format!("--audiences={}", origin()))
        .output()
        .context("gcloud is required to enroll the local workspace")?;
    if !output.status.success() {
        bail!(
            "could not act as the local sandbox provisioner {} ({}). Sign in with \
             `gcloud auth login` using your tryhamster.com account; see apps/cli/README.md",
            provisioner(),
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .last()
                .unwrap_or_default()
                .trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Enrolls the local tenant: its workspace, the runtime, sandbox-owner and Studio
/// principals, and their gateway memberships. Retrying is idempotent.
pub fn enroll(token: &str) -> Result<()> {
    let runtime = identity("SYSTEM_RUNTIME_IDENTITY_FILE")?;
    let owner = identity("SYSTEM_OWNER_IDENTITY_FILE")?;
    let studio = identity("SYSTEM_STUDIO_IDENTITY_FILE")?;
    let body = json!({
        "identity": {
            "principal": runtime.principal(),
            "audience": runtime.audience(),
            "owner_subject": owner.principal().subject(),
            "studio_subject": studio.principal().subject(),
        },
        "studio_endpoint": format!("http://127.0.0.1:{}/internal/sandbox/authorize", ports().studio),
    });
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()?
        .put(format!(
            "{}/v1/tenants/{}/workspace",
            origin(),
            slot().tenant()
        ))
        .bearer_auth(token)
        .json(&body)
        .send()?;
    let status = response.status();
    if !status.is_success() {
        bail!(
            "enrolling the local workspace returned {status}: {}",
            response
                .text()
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect::<String>()
        );
    }
    Ok(())
}

/// Ready once access reaches the gateway over verified TLS.
pub fn ready() -> bool {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .ok()
        .and_then(|client| client.get(format!("{}/ready", origin())).send().ok())
        .is_some_and(|response| response.status().is_success())
}
