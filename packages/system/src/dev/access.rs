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
use crate::snapshot::Registry;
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
    let mut config = json!({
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
            {"template": "snapshot-builder", "image": minion_image, "resources": "owner-4cpu-8gib",
             "policy_file": layout.path("policies/snapshot-builder.yaml")},
        ],
        // The local thread image is an image ID, so no snapshot prefix derives from
        // it: the slot's registry (or SUPABUILD_SNAPSHOT_REGISTRY) is the prefix, and
        // access serves and pushes only <prefix>/<tenant>/<project> below it. The
        // slot registry takes pushes without authentication.
        "snapshot_push": "none",
        "snapshot_registry": super::snapshots::prefix(),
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
    });
    add_project_placements(layout, &mut config)?;
    private_file(
        &layout.path("access.json"),
        &serde_json::to_vec_pretty(&config)?,
    )
}

/// Adds the per-project snapshot templates from `snapshots.json`, when that file exists.
fn add_project_placements(layout: &Layout, config: &mut serde_json::Value) -> Result<()> {
    let path = layout.path("snapshots.json");
    if path.is_file() {
        config["project_placements"] =
            serde_json::Value::Array(Registry::load(&path)?.placements());
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::Entry;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn layout(state: &Path) -> Layout {
        Layout {
            system: PathBuf::new(),
            adam_override: None,
            state: state.to_path_buf(),
            openshell: PathBuf::new(),
            openshell_gateway: PathBuf::new(),
        }
    }

    #[test]
    fn project_placements_follow_the_registry_file() {
        let directory = tempfile::tempdir().unwrap();
        let layout = layout(directory.path());
        let mut config = json!({"deployment_profile": "local"});
        add_project_placements(&layout, &mut config).unwrap();
        assert!(config.get("project_placements").is_none());

        let project = Uuid::from_u128(9);
        Registry::default()
            .with_entry(Entry {
                project,
                template: crate::snapshot::template_name(project),
                image: "sha256:abc".into(),
                fingerprint: "0".repeat(64),
                base: "sha256:base".into(),
                repo: None,
                allow_dirty: false,
                push: None,
            })
            .save(&layout.path("snapshots.json"))
            .unwrap();
        add_project_placements(&layout, &mut config).unwrap();
        assert_eq!(
            config["project_placements"],
            json!([{"project": project.to_string(),
                    "template": crate::snapshot::template_name(project),
                    "image": "sha256:abc"}])
        );
    }
}
