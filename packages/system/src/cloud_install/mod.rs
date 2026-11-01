//! Private cloud profile using the existing Rust cluster engine.
use crate::{cluster, install::InstallOptions};
use anyhow::{Result, ensure};
use fs2::FileExt;
use serde_json::{Value, json};
mod lifecycle;
mod state;
mod tracks;

pub fn run(action: &str, options: &InstallOptions) -> Result<Value> {
    run_selected(action, options, None)
}

pub(crate) fn run_selected(
    action: &str,
    options: &InstallOptions,
    frozen: Option<crate::install::tracks::Selection>,
) -> Result<Value> {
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
    let mut config = if action == "install" || action == "render" || action == "preflight" {
        if let Some(path) = &options.config {
            state::read_json(path)?
        } else {
            state::read_receipt(&receipt_path)?["configuration"].clone()
        }
    } else {
        state::read_receipt(&receipt_path)?["configuration"].clone()
    };
    let selection = if matches!(action, "install" | "render" | "preflight") {
        let selected = match frozen {
            Some(selected) => Some(selected),
            None => crate::install::tracks::resolve(options, "kubernetes-linux-x86_64")?,
        };
        if let Some(selected) = &selected {
            tracks::configure(&mut config, selected)?;
        }
        selected
    } else {
        None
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
        "stop" => {
            let stopped = lifecycle::stop(stack, images)?;
            if !crate::install::tracks::public_snapshot(&options.state)?.is_null() {
                crate::install::tracks::set_paused(&options.state, true)?;
            }
            Ok(stopped)
        }
        "start" | "install" => {
            state::write_receipt(
                &pending_path,
                &json!({"schemaVersion":1,"profile":"cloud","configuration":config,"ready":false}),
            )?;
            let result = cluster::runtime::run("install", stack, images)?;
            if let Some(selected) = &selection {
                tracks::verify_images(stack, selected)?;
                tracks::apply_snapshot(stack, &selected.snapshot()?)?;
                crate::install::tracks::commit_snapshot(&options.state, &selected.snapshot()?)?;
            }
            let receipt = json!({"schemaVersion":1,"profile":"cloud","configuration":config,
                "studioUrl":stack["applications"]["studio"]["public_origin"],"ready":true});
            state::write_receipt(&installed_path, &receipt)?;
            std::fs::remove_file(&pending_path)?;
            if action == "start"
                && !crate::install::tracks::public_snapshot(&options.state)?.is_null()
            {
                crate::install::tracks::set_paused(&options.state, false)?;
            }
            if selection.is_some() {
                crate::install::tracks::install_reconciler(options)?;
            }
            Ok(
                json!({"profile":"cloud","installed":true,"studioUrl":receipt["studioUrl"],
                "state":state,"cluster":result,"end_to_end_verified":false}),
            )
        }
        action => cluster::runtime::run(action, stack, images),
    };
    let _ = FileExt::unlock(&lease);
    result.and_then(|mut result| {
        let snapshot = crate::install::tracks::public_snapshot(&options.state)?;
        if let Some(object) = result.as_object_mut()
            && !snapshot.is_null()
        {
            object.insert("release".into(), snapshot);
        }
        Ok(result)
    })
}

pub(crate) fn apply_track_flags(options: &InstallOptions, snapshot: &Value) -> Result<Value> {
    let state = state::directory(&options.state)?;
    let lease = state::lease(&state)?;
    lease
        .try_lock_exclusive()
        .map_err(|_| anyhow::anyhow!("cloud installation operation already running"))?;
    let receipt = state::read_receipt(&state.join("installation.json"))?;
    let (stack, _) = validate(&receipt["configuration"])?;
    tracks::apply_snapshot(stack, snapshot)?;
    crate::install::tracks::commit_snapshot(&options.state, snapshot)?;
    Ok(json!({"status":"updated","release":snapshot,"services_restarted":[]}))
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
