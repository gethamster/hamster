//! Native Linux hosts: catalog-driven systemd services and private persistent state.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
mod config;
mod lifecycle;
mod maintenance;
#[cfg(test)]
pub(crate) mod mock;
mod units;
pub use config::Config;
#[cfg(test)]
mod tests;

pub fn installed_catalog(config_path: &Path) -> Result<Value> {
    let config = Config::read(config_path)?;
    Ok(serde_json::from_slice(&fs::read(
        config.state_dir.join("host-catalog.json"),
    )?)?)
}
/// Install a signature-verified reader without replacing the installed service catalog.
pub(crate) fn install_reader(config_path: &Path, launcher: &Path) -> Result<()> {
    lifecycle::root()?;
    let config = Config::read(config_path)?;
    crate::native_install::host::verify_update_parents(&config)?;
    let target = PathBuf::from("/usr/local/bin/system");
    #[cfg(test)]
    let target = if mock::enabled() {
        config
            .state_dir
            .parent()
            .context("mock root missing")?
            .join("bin/system")
    } else {
        target
    };
    crate::native_install::host::install_verified_cli(launcher, &target)
}

pub fn apply_catalog(
    config_path: &Path,
    catalog_path: &Path,
    services: &[String],
) -> Result<Value> {
    lifecycle::apply_catalog(config_path, catalog_path, services)
}
pub(crate) fn transition_catalog(
    config_path: &Path,
    catalog_path: &Path,
    services: &[String],
    previous: &Value,
    retired: &std::collections::BTreeSet<String>,
    controller_changed: bool,
) -> Result<Value> {
    lifecycle::transition_catalog(
        config_path,
        catalog_path,
        services,
        previous,
        retired,
        controller_changed,
    )
}
pub fn health(config_path: &Path, services: &[String]) -> Result<Value> {
    lifecycle::health(config_path, services)
}
pub fn quiesce(config_path: &Path) -> Result<Value> {
    lifecycle::stop(config_path)
}
pub fn resume(config_path: &Path) -> Result<Value> {
    lifecycle::start(config_path)
}
pub fn maybe_run(args: &[String]) -> Result<Option<Value>> {
    let path = Path::new("/etc/system/host.json");
    if !cfg!(target_os = "linux") || !path.is_file() {
        return Ok(None);
    }
    ensure!(
        args.len() == 1,
        "native host lifecycle accepts no portable installation options; use system host ACTION --config PATH"
    );
    let action = if args[0] == "install" {
        "bootstrap"
    } else {
        &args[0]
    };
    run(&[
        action.to_owned(),
        "--config".into(),
        path.display().to_string(),
    ])
    .map(Some)
}
pub fn run(args: &[String]) -> Result<Value> {
    let action = args
        .first()
        .map(String::as_str)
        .context("host action required")?;
    let index = args
        .iter()
        .position(|v| v == "--config")
        .context("host requires --config PATH")?;
    ensure!(
        index + 2 == args.len()
            && index
                == if matches!(action, "exec" | "initialize" | "wait-ready") {
                    2
                } else {
                    1
                },
        "host requires --config PATH as final arguments"
    );
    let path = PathBuf::from(&args[index + 1]);
    let service = args
        .get(1)
        .filter(|s| s.as_str() != "--config")
        .map(String::as_str);
    let config = Config::read(&path)?;
    match action {
        "prepare" => lifecycle::prepare(&config),
        "bootstrap" => lifecycle::bootstrap(&path),
        "status" => health(&path, &[]),
        "start" | "stop" => {
            lifecycle::root()?;
            let _lease = maintenance::lease(&config)?;
            if action == "start" {
                lifecycle::start(&path)
            } else {
                lifecycle::stop(&path)
            }
        }
        "exec" => lifecycle::execute(&config, service.context("service required")?),
        "initialize" => lifecycle::initialize(&config, service.context("service required")?),
        "wait-ready" => lifecycle::wait_ready(&config, service.context("service required")?),
        "os-maintenance" => maintenance::run(&config),
        _ => anyhow::bail!("unsupported host action"),
    }
}
