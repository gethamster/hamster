//! Install and operate a complete verified local System distribution.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
mod accounts;
pub mod apps;
mod archive;
mod container;
#[cfg(test)]
mod container_tests;
mod core;
mod preview;
mod provision;
mod release;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug)]
pub enum ReleaseSource {
    Directory(PathBuf),
    Github(String),
}
#[derive(Clone, Debug)]
pub struct InstallOptions {
    pub scope: String,
    pub state: PathBuf,
    pub source: ReleaseSource,
    pub port_offset: u16,
    pub config: Option<PathBuf>,
}
pub struct PreparedInstall {
    pub options: InstallOptions,
    pub manifest: Value,
    pub release_root: PathBuf,
    pub studio_root: PathBuf,
    pub agent_root: PathBuf,
    pub resources_root: PathBuf,
}
pub fn run(args: &[String]) -> Result<Value> {
    let (action, options) = parse(args)?;
    if action == "install" {
        let prepared = release::prepare(options)?;
        apps::configure(&prepared)?;
        save_receipt(&prepared, false)?;
        core::start(&prepared)?;
        provision::reconcile(&prepared)?;
        let applications = apps::start(&prepared)?;
        save_receipt(&prepared, true)?;
        Ok(
            json!({"installed":true,"version":prepared.manifest["version"],"state":prepared.options.state,"studioUrl":applications["studioUrl"],"applications":applications}),
        )
    } else {
        let prepared = load_receipt(options)?;
        match action.as_str() {
            "start" => {
                core::start(&prepared)?;
                provision::reconcile(&prepared)?;
                let applications = apps::start(&prepared)?;
                save_receipt(&prepared, true)?;
                Ok(applications)
            }
            "stop" => {
                let applications = apps::stop(&prepared)?;
                core::stop(&prepared)?;
                Ok(json!({"stopped":true,"applications":applications}))
            }
            "status" => Ok(
                json!({"version":prepared.manifest["version"],"core":core::status(&prepared)?,"applications":apps::status(&prepared)?}),
            ),
            _ => bail!("expected install, start, stop, or status"),
        }
    }
}
fn parse(args: &[String]) -> Result<(String, InstallOptions)> {
    let action = args
        .first()
        .ok_or_else(|| anyhow::anyhow!("expected installation command"))?
        .clone();
    if !["install", "start", "stop", "status"].contains(&action.as_str()) {
        bail!("unknown installation command");
    }
    let mut scope = "local".to_owned();
    let mut state = None;
    let mut source = ReleaseSource::Github("latest".into());
    let mut port_offset = 0;
    let mut config = None;
    let mut index = 1;
    while index < args.len() {
        let key = &args[index];
        let value = args
            .get(index + 1)
            .ok_or_else(|| anyhow::anyhow!("missing value for {key}"))?;
        match key.as_str() {
            "--scope" => scope = value.clone(),
            "--state-dir" => state = Some(PathBuf::from(value)),
            "--release-dir" => source = ReleaseSource::Directory(PathBuf::from(value)),
            "--version" => source = ReleaseSource::Github(value.clone()),
            "--port-offset" => {
                port_offset = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("port offset must be an integer"))?
            }
            "--config" => config = Some(PathBuf::from(value)),
            _ => bail!("unknown installation option: {key}"),
        }
        index += 2;
    }
    if !["foundry", "local"].contains(&scope.as_str()) {
        bail!("scope must be foundry or local");
    }
    if port_offset > 47000 {
        bail!("installation port offset is out of range");
    }
    let state = state.unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join(".local/share/hamster-system")
            .join(&scope)
    });
    Ok((
        action,
        InstallOptions {
            scope,
            state,
            source,
            port_offset,
            config,
        },
    ))
}
fn save_receipt(p: &PreparedInstall, ready: bool) -> Result<()> {
    let receipt = json!({"schemaVersion":1,"ready":ready,"scope":p.options.scope,"portOffset":p.options.port_offset,"releaseRoot":p.release_root,"studioRoot":p.studio_root,"agentRoot":p.agent_root,"resourcesRoot":p.resources_root,"manifest":p.manifest});
    archive::private_write(
        &p.options.state.join("installation.json"),
        &serde_json::to_vec_pretty(&receipt)?,
    )
}
fn load_receipt(mut options: InstallOptions) -> Result<PreparedInstall> {
    options.state = options.state.canonicalize()?;
    if options
        .state
        .starts_with(crate::resources::repository_root())
    {
        bail!("state must be outside the checkout");
    }
    let receipt: Value =
        serde_json::from_slice(&fs::read(options.state.join("installation.json"))?)?;
    if receipt["schemaVersion"] != 1 || receipt["scope"] != options.scope {
        bail!("invalid installation receipt or mismatched scope");
    }
    options.port_offset = receipt["portOffset"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("missing installed port offset"))?
        .try_into()?;
    fn path(v: &Value, key: &str) -> Result<PathBuf> {
        Ok(Path::new(
            v[key]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing installed resource path"))?,
        )
        .to_path_buf())
    }
    Ok(PreparedInstall {
        options,
        release_root: path(&receipt, "releaseRoot")?,
        studio_root: path(&receipt, "studioRoot")?,
        agent_root: path(&receipt, "agentRoot")?,
        resources_root: path(&receipt, "resourcesRoot")?,
        manifest: receipt["manifest"].clone(),
    })
}
