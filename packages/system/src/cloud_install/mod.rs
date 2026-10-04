//! Private cloud profile using the existing Rust cluster engine.
use crate::{cluster, install::InstallOptions};
use anyhow::{Result, ensure};
use fs2::FileExt;
use serde_json::{Value, json};
mod lifecycle;
mod state;

pub fn run(action: &str, options: &InstallOptions) -> Result<Value> {
    ensure!(
        ["install", "start", "status", "stop", "render", "preflight"].contains(&action),
        "unsupported cloud installation action"
    );
    let state = state::directory(&options.state)?;
    let lease = state::lease(&state)?;
    lease
        .try_lock_exclusive()
        .map_err(|_| anyhow::anyhow!("cloud installation operation already running"))?;
    let installed_path = state.join("installation.json");
    let pending_path = state.join("candidate.json");
    let receipt_path = if installed_path.exists() {
        installed_path.clone()
    } else {
        pending_path.clone()
    };
    let config = if action == "install" || action == "render" || action == "preflight" {
        if let Some(path) = &options.config {
            state::read_json(path)?
        } else {
            state::read_receipt(&receipt_path)?["configuration"].clone()
        }
    } else {
        state::read_receipt(&receipt_path)?["configuration"].clone()
    };
    let (stack, images) = validate(&config)?;
    if receipt_path.exists() {
        let previous = state::read_receipt(&receipt_path)?;
        ensure!(
            ["gcp_project", "name", "zone", "kube_context", "namespace"]
                .iter()
                .all(|key| previous["configuration"]["stack"]["cluster"][key]
                    == stack["cluster"][key]),
            "cloud installation target changed; use a separate state directory for that target"
        );
    }
    let result = match action {
        "stop" => lifecycle::stop(stack, images),
        "start" | "install" => {
            state::write_receipt(
                &pending_path,
                &json!({"schemaVersion":1,"profile":"cloud","configuration":config,"ready":false}),
            )?;
            let result = cluster::runtime::run("install", stack, images)?;
            let receipt = json!({"schemaVersion":1,"profile":"cloud","configuration":config,
                "studioUrl":stack["applications"]["studio"]["public_origin"],"ready":true});
            state::write_receipt(&installed_path, &receipt)?;
            std::fs::remove_file(&pending_path)?;
            Ok(
                json!({"profile":"cloud","installed":true,"studioUrl":receipt["studioUrl"],
                "state":state,"cluster":result,"end_to_end_verified":false}),
            )
        }
        action => cluster::runtime::run(action, stack, images),
    };
    let _ = FileExt::unlock(&lease);
    result
}

pub fn validate(configuration: &Value) -> Result<(&Value, &Value)> {
    ensure!(
        configuration["schemaVersion"] == 1,
        "unsupported cloud configuration schema"
    );
    ensure!(
        configuration.get("profile").is_none() || configuration["profile"] == "cloud",
        "configuration does not describe the cloud profile"
    );
    let stack = &configuration["stack"];
    let images = &configuration["images"];
    cluster::validate::validate(stack, images)?;
    ensure!(
        cluster::cloud::enabled(stack),
        "cloud product profile requires Studio configuration"
    );
    ensure!(
        cluster::cloud_agent::enabled(stack),
        "cloud product profile requires the isolated AX native application"
    );
    Ok((stack, images))
}

#[cfg(test)]
mod tests;
