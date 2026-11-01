//! Install and operate a complete verified local System distribution.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
pub(crate) mod accounts;
pub mod apps;
mod archive;
pub mod component_connections;
mod container;
#[cfg(test)]
mod container_tests;
mod core;
mod docker_target;
pub mod provision;
mod release;
#[cfg(test)]
mod tests;
pub(crate) mod tracks;

#[derive(Clone, Debug)]
pub enum ReleaseSource {
    Directory(PathBuf),
    Github(String),
}
#[derive(Clone, Debug)]
pub struct InstallOptions {
    pub track: Option<crate::release_tracks::Track>,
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
    let mut args = args.to_vec();
    let explicit = if args
        .get(1)
        .is_some_and(|v| ["native", "docker", "cloud"].contains(&v.as_str()))
    {
        Some(args.remove(1))
    } else {
        None
    };
    let (action, options) = parse(&args)?;
    let state = crate::native_profile::paths::state(&options.state, action == "install")?;
    let marker = crate::native_profile::paths::under(&state, "installation-profile.json")?;
    let recorded = stored_profile(&state, &options.scope)?;
    let profile = explicit
        .or_else(|| recorded.clone())
        .unwrap_or_else(|| "native".into());
    anyhow::ensure!(
        recorded
            .as_ref()
            .is_none_or(|existing| existing == &profile),
        "installation already uses another runtime profile; choose a separate private state directory"
    );
    if action == "install" && recorded.is_none() {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&marker)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(file, &json!({"schemaVersion":1,"profile":profile}))?;
    }
    match profile.as_str() {
        "native" => crate::native_install::run(&action, &options),
        "docker" => run_docker(&args),
        "cloud" => crate::cloud_install::run(&action, &options),
        _ => bail!("unsupported installation profile"),
    }
}
fn stored_profile(state: &Path, scope: &str) -> Result<Option<String>> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    for (filename, marker) in [
        ("installation-profile.json", true),
        ("installation.json", false),
    ] {
        let path = crate::native_profile::paths::under(state, filename)?;
        if !path.exists() {
            continue;
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file()
                && metadata.len() < 4 * 1024 * 1024
                && metadata.permissions().mode() & 0o077 == 0,
            "installation receipt must be a private regular file"
        );
        let value: Value = serde_json::from_reader(file)?;
        anyhow::ensure!(
            value["schemaVersion"] == 1,
            "unsupported installation profile receipt"
        );
        if !marker {
            anyhow::ensure!(value["scope"] == scope, "installation scope mismatch");
        }
        let profile = value["profile"]
            .as_str()
            .unwrap_or(if marker { "" } else { "docker" });
        anyhow::ensure!(
            ["native", "docker", "cloud"].contains(&profile),
            "invalid recorded installation profile"
        );
        return Ok(Some(profile.into()));
    }
    Ok(None)
}
fn run_docker(args: &[String]) -> Result<Value> {
    let (action, options) = parse(args)?;
    if action == "install" {
        let prepared = release::prepare(options)?;
        install_docker(prepared)
    } else {
        let prepared = load_receipt(options)?;
        match action.as_str() {
            "start" => {
                core::start(&prepared)?;
                provision::reconcile(&prepared)?;
                let applications = apps::start(&prepared)?;
                save_receipt(&prepared, true)?;
                if tracks::prepared_snapshot(&prepared).is_some() {
                    tracks::set_paused(&prepared.options.state, false)?;
                }
                Ok(applications)
            }
            "stop" => {
                let applications = apps::stop(&prepared)?;
                core::stop(&prepared)?;
                if tracks::prepared_snapshot(&prepared).is_some() {
                    tracks::set_paused(&prepared.options.state, true)?;
                }
                Ok(json!({"stopped":true,"applications":applications}))
            }
            "status" => Ok(
                json!({"version":prepared.manifest["version"],"core":core::status(&prepared)?,"applications":apps::status(&prepared)?,"release":tracks::public_snapshot(&prepared.options.state)?}),
            ),
            _ => bail!("expected install, start, stop, or status"),
        }
    }
}

fn install_docker(prepared: PreparedInstall) -> Result<Value> {
    apps::configure(&prepared)?;
    save_receipt(&prepared, false)?;
    core::start(&prepared)?;
    provision::reconcile(&prepared)?;
    let applications = apps::start(&prepared)?;
    save_receipt(&prepared, true)?;
    if let Some(snapshot) = tracks::prepared_snapshot(&prepared) {
        tracks::commit_snapshot(&prepared.options.state, snapshot)?;
        tracks::report(
            &prepared.options.state,
            None,
            prepared.options.track.unwrap_or_default(),
            "ready",
            None,
            None,
        )?;
        tracks::install_reconciler(&prepared.options)?;
    }
    Ok(
        json!({"installed":true,"version":prepared.manifest["version"],"state":prepared.options.state,"studioUrl":applications["studioUrl"],"applications":applications,"release":tracks::public_snapshot(&prepared.options.state)?}),
    )
}

/// Reconcile an already installed container profile without a browser process.
pub fn reconcile(args: &[String]) -> Result<Value> {
    use fs2::FileExt;
    use std::os::unix::fs::OpenOptionsExt;
    let mut parsed = vec!["install".to_owned()];
    parsed.extend_from_slice(args);
    let (_, mut options) = parse(&parsed)?;
    options.state = crate::native_profile::paths::state(&options.state, false)?;
    let profile = stored_profile(&options.state, &options.scope)?
        .ok_or_else(|| anyhow::anyhow!("installation profile is missing"))?;
    anyhow::ensure!(
        matches!(profile.as_str(), "docker" | "cloud"),
        "container reconciliation requires a Docker or cloud installation"
    );
    if profile == "docker" {
        options = docker_reconcile_options(options)?;
    } else {
        anyhow::ensure!(
            !options.state.join("cloud/candidate.json").exists(),
            "interrupted cloud installation requires explicit installation recovery"
        );
    }
    tracks::prepare_snapshot_directory(&options.state)?;
    tracks::prepare_control(&options.state)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(options.state.join("release-track/reconcile.lock"))?;
    lock.try_lock_exclusive()
        .map_err(|_| anyhow::anyhow!("installation reconciliation is already running"))?;
    let inbox = crate::update_settings::inbox(&options.state)?;
    let request =
        crate::update_settings::read::<crate::update_settings::Request>(&inbox, "request.json")?;
    if let Some(request) = &request {
        request.validate()?;
    }
    let previous =
        crate::update_settings::read::<crate::update_settings::Status>(&inbox, "status.json")?
            .unwrap_or_default();
    let mut policy = tracks::policy(&options.state)?;
    let current = tracks::public_snapshot(&options.state)?;
    let selected_track = options
        .track
        .or_else(|| {
            request.as_ref().and_then(|request| match request.action {
                crate::update_settings::Action::Track { track } => Some(track),
                _ => None,
            })
        })
        .or_else(|| serde_json::from_value(policy["track"].clone()).ok())
        .or_else(|| serde_json::from_value(current["track"].clone()).ok())
        .unwrap_or_default();
    options.track = Some(selected_track);
    if let Some(request) = &request {
        match &request.action {
            crate::update_settings::Action::Track { .. } => {
                policy["track"] = json!(selected_track);
                tracks::save_policy(&options.state, &policy)?;
            }
            crate::update_settings::Action::Schedule { schedule } => {
                policy["schedule"] = serde_json::to_value(schedule)?;
                policy["automatic"] = json!(schedule.enabled);
                tracks::save_policy(&options.state, &policy)?;
                tracks::report(
                    &options.state,
                    Some(request.id),
                    selected_track,
                    "saved",
                    None,
                    previous.available,
                )?;
                return Ok(json!({"status":"saved"}));
            }
            _ => {}
        }
    }
    let check = matches!(
        request.as_ref().map(|r| &r.action),
        Some(crate::update_settings::Action::Check {})
    );
    let manual = matches!(
        request.as_ref().map(|r| &r.action),
        Some(crate::update_settings::Action::Install { .. })
    );
    if policy["paused"] == true
        || (!manual && !check && !automatic_due(&policy))
        || (current.is_null() && request.is_none())
    {
        tracks::report(
            &options.state,
            request.as_ref().map(|r| r.id),
            selected_track,
            "saved",
            None,
            previous.available,
        )?;
        return Ok(
            json!({"status":"held","reason":"automatic updates paused or awaiting explicit enrollment"}),
        );
    }
    let result = reconcile_release(
        &profile,
        &options,
        &current,
        request.as_ref(),
        previous.available,
    );
    if let Err(error) = &result {
        tracks::report(
            &options.state,
            request.as_ref().map(|r| r.id),
            selected_track,
            "failed",
            Some(error.to_string()),
            None,
        )?;
    } else if !manual && !check && policy.get("schedule").is_some() {
        let mut applied_policy = tracks::policy(&options.state)?;
        applied_policy["last_day"] = json!(chrono::Utc::now().format("%Y-%m-%d").to_string());
        tracks::save_policy(&options.state, &applied_policy)?;
    }
    result
}

fn docker_reconcile_options(mut options: InstallOptions) -> Result<InstallOptions> {
    let receipt = release::read_private_json(&options.state.join("installation.json"))?;
    anyhow::ensure!(
        receipt["schemaVersion"] == 1 && receipt["scope"] == options.scope,
        "invalid container installation receipt"
    );
    anyhow::ensure!(
        receipt["ready"] == true,
        "interrupted container installation requires explicit installation recovery"
    );
    // Reconciliation has no user-selected offset. Retain the same installation
    // identity used by start/status instead of the parser's fresh-install default.
    options.port_offset = receipt["portOffset"]
        .as_u64()
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| *value <= 47000)
        .ok_or_else(|| anyhow::anyhow!("invalid installed port offset"))?;
    Ok(options)
}

fn automatic_due(policy: &Value) -> bool {
    use chrono::Timelike;
    if policy["automatic"] != true {
        return false;
    }
    if policy.get("schedule").is_none() {
        return true;
    }
    let now = chrono::Utc::now();
    policy["schedule"]["enabled"] == true
        && policy["last_day"] != now.format("%Y-%m-%d").to_string()
        && now.hour() * 60 + now.minute()
            >= policy["schedule"]["minute_utc"].as_u64().unwrap_or(1440) as u32
}

fn available_release(current: &Value, next: &Value) -> Value {
    let no_change = [
        "track",
        "manifest_digest",
        "feature_flags",
        "component_versions",
        "artifact_digests",
    ]
    .iter()
    .all(|field| current[field] == next[field]);
    json!({"release_id":next["release_id"],"catalog_sha256":next["manifest_digest"],"manifest_digest":next["manifest_digest"],"versions":next["component_versions"],"components":next["component_versions"],"feature_flags":next["feature_flags"],"no_change":no_change})
}

fn reconcile_release(
    profile: &str,
    options: &InstallOptions,
    current: &Value,
    request: Option<&crate::update_settings::Request>,
    previous: Option<Value>,
) -> Result<Value> {
    let track = options.track.unwrap_or_default();
    let target = if profile == "cloud" {
        "kubernetes-linux-x86_64"
    } else {
        tracks::docker_target()?
    };
    let selected = tracks::resolve(options, target)?
        .ok_or_else(|| anyhow::anyhow!("release track is unavailable"))?;
    let next = selected.snapshot()?;
    let available = available_release(current, &next);
    let request_id = request.map(|r| r.id);
    if matches!(
        request.map(|r| &r.action),
        Some(crate::update_settings::Action::Check {})
    ) {
        tracks::report(
            &options.state,
            request_id,
            track,
            "checked",
            None,
            Some(available.clone()),
        )?;
        return Ok(json!({"status":"checked","available":available}));
    }
    if let Some(crate::update_settings::Action::Install {
        release_id,
        catalog_sha256,
    }) = request.map(|r| &r.action)
    {
        anyhow::ensure!(
            previous
                .as_ref()
                .is_some_and(|checked| checked["release_id"] == *release_id
                    && checked["catalog_sha256"] == *catalog_sha256)
                && next["release_id"] == *release_id
                && next["manifest_digest"] == *catalog_sha256,
            "the checked release changed; check for updates again"
        );
    }
    let result = if current["manifest_digest"] == next["manifest_digest"] {
        json!({"status":"unchanged","release":current})
    } else if current["artifact_digests"] == next["artifact_digests"]
        && (profile == "cloud" || docker_target::unchanged(&options.state, &selected.manifest)?)
    {
        if profile == "cloud" {
            crate::cloud_install::apply_track_flags(options, &next)?
        } else {
            tracks::commit_snapshot(&options.state, &next)?;
            json!({"status":"updated","release":next,"services_restarted":[]})
        }
    } else if profile == "cloud" {
        crate::cloud_install::run_selected("install", options, Some(selected))?
    } else {
        install_docker(release::prepare_selected(options.clone(), Some(selected))?)?
    };
    tracks::report(&options.state, request_id, track, "ready", None, None)?;
    Ok(result)
}
pub(crate) fn parse(args: &[String]) -> Result<(String, InstallOptions)> {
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
    let mut track = None;
    let mut index = 1;
    while index < args.len() {
        let key = &args[index];
        let value = args
            .get(index + 1)
            .ok_or_else(|| anyhow::anyhow!("missing value for {key}"))?;
        match key.as_str() {
            "--scope" => scope = value.clone(),
            "--track" => {
                anyhow::ensure!(track.is_none(), "duplicate release track");
                track = Some(value.parse()?);
            }
            "--state-dir" => state = Some(PathBuf::from(value)),
            "--release-dir" => source = ReleaseSource::Directory(PathBuf::from(value)),
            "--version" => {
                source = ReleaseSource::Github(if value == "latest" || value.starts_with('v') {
                    value.clone()
                } else {
                    format!("v{value}")
                })
            }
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
    if !["standalone", "local"].contains(&scope.as_str()) {
        bail!("scope must be standalone or local");
    }
    anyhow::ensure!(
        track.is_none() || action == "install",
        "track selection applies to installation or reconciliation"
    );
    anyhow::ensure!(
        track.is_none()
            || !matches!(&source, ReleaseSource::Github(version) if version != "latest"),
        "track selection cannot be combined with an explicit version"
    );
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
            track,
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
    let receipt: Value = serde_json::from_slice(&fs::read(crate::native_profile::paths::under(
        &options.state,
        "installation.json",
    )?)?)?;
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
