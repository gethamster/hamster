//! The stack's own Zitadel. The installation identity helper provisions it on the first start
//! (a dedicated database in the stack's PostgreSQL, one container on loopback) and starts it
//! again on later starts. Its settings are loaded into this process's environment for every
//! service; settings already in the shell or `.env` select another identity service instead.
use super::{
    layout::{Layout, ports, slot},
    login, services,
};
use anyhow::{Context, Result, bail};
use std::{env, process::Command};

/// The Zitadel container; the helper's user-defined network shared with
/// PostgreSQL has the same name.
pub fn container() -> String {
    slot().container("identity")
}
const REQUIRED: [&str; 4] = [
    "SYSTEM_RUNTIME_IDENTITY_FILE",
    "SYSTEM_STUDIO_IDENTITY_FILE",
    "SYSTEM_OWNER_IDENTITY_FILE",
    "SYSTEM_POLICY_IDENTITY_FILE",
];

/// OpenShell accepts a plain-HTTP OIDC issuer only on a numeric loopback address.
pub fn issuer() -> String {
    format!("http://127.0.0.1:{}", ports().identity)
}

/// Provision or start the identity service unless one is already configured, then load it.
pub fn ensure(layout: &Layout) -> Result<()> {
    if REQUIRED.iter().all(|name| env::var_os(name).is_some()) {
        return Ok(());
    }
    eprintln!("==> Start the identity service (Zitadel)");
    let (name, postgres) = (container(), services::postgres());
    network(&name, &postgres)?;
    let state = layout.path("identity");
    // The helper imports its sibling modules, so it runs with its own directory on the path.
    let output = Command::new("python3")
        .arg(layout.system.join("apps/studio/deploy/identity/run.py"))
        .arg("--state-dir")
        .arg(&state)
        .args([
            "--postgres-container",
            &postgres,
            "--postgres-admin-user",
            "supabuild",
            "--network",
            &name,
            "--studio-origin",
            &login::origin(),
            "--issuer",
            &issuer(),
            "--port",
            &ports().identity.to_string(),
            "--name",
            &name,
            "--apply",
        ])
        .output()
        .context("running the identity helper (python3)")?;
    if !output.status.success() {
        bail!(
            "the identity service did not start: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let backend = state.join("backend.env");
    // Values already in the environment win, as for `.env`.
    dotenvy::from_path(&backend).with_context(|| format!("reading {}", backend.display()))?;
    for name in REQUIRED {
        anyhow::ensure!(
            env::var_os(name).is_some(),
            "the identity service did not provide {name}"
        );
    }
    Ok(())
}

fn network(network: &str, postgres: &str) -> Result<()> {
    if services::docker(&["network", "inspect", network]).is_err() {
        services::docker(&["network", "create", network])?;
    }
    let networks: serde_json::Value = serde_json::from_str(&services::docker(&[
        "container",
        "inspect",
        "--format",
        "{{json .NetworkSettings.Networks}}",
        postgres,
    ])?)?;
    // A recreated PostgreSQL container starts on the default bridge only.
    if networks.get(network).is_none() {
        services::docker(&["network", "connect", network, postgres])?;
    }
    Ok(())
}
