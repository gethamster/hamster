use super::*;
use crate::native_install::host;
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    process::Command,
    time::{Duration, Instant},
};
pub(super) fn root() -> Result<()> {
    #[cfg(test)]
    if super::mock::enabled() {
        return Ok(());
    }
    ensure!(
        cfg!(target_os = "linux") && unsafe { libc::geteuid() } == 0,
        "native host changes require root on Linux"
    );
    Ok(())
}
pub(super) fn systemctl(args: &[&str]) -> Result<String> {
    #[cfg(test)]
    if let Some(result) = super::mock::systemctl(args) {
        return result;
    }
    let output = Command::new("/usr/bin/systemctl").args(args).output()?;
    ensure!(
        output.status.success(),
        "systemd operation failed ({})",
        args.first().unwrap_or(&"unknown")
    );
    Ok(String::from_utf8(output.stdout)?)
}
fn catalog(config: &Config) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(
        config.state_dir.join("host-catalog.json"),
    )?)?)
}
fn readonly_tree(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        !metadata.file_type().is_symlink(),
        "immutable software cannot include symlinks"
    );
    if metadata.is_dir() {
        if metadata.permissions().mode() & 0o7777 != 0o755 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
        for entry in fs::read_dir(path)? {
            readonly_tree(&entry?.path())?;
        }
    } else {
        ensure!(
            metadata.is_file(),
            "immutable software must be regular files"
        );
        let mode = if metadata.permissions().mode() & 0o111 != 0 {
            0o755
        } else {
            0o644
        };
        if metadata.permissions().mode() & 0o7777 != mode {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}
pub(super) fn prepare(config: &Config) -> Result<Value> {
    root()?;
    ensure!(
        config.catalog_path.starts_with(&config.release_dir),
        "image catalog must reside in release directory"
    );
    verify_seed(config)?;
    let catalog = host::load(&config.catalog_path)?;
    ensure!(
        catalog["completeSystem"] == true && units::names(&catalog)?.len() >= 17,
        "image requires complete native catalog"
    );
    let destination = PathBuf::from(host::PREPARED);
    #[cfg(test)]
    let destination = if super::mock::enabled() {
        config
            .release_dir
            .parent()
            .context("mock root missing")?
            .join("prepared")
    } else {
        destination
    };
    let report = host::prepare(&config.catalog_path, &destination)?;
    readonly_tree(&destination)?;
    Ok(json!({"prepared":report,"mutable_state_created":false}))
}
fn verify_seed(config: &Config) -> Result<()> {
    use sha2::{Digest, Sha256};
    let envelope_path = config.release_dir.join("manifest.json");
    ensure!(
        fs::metadata(&envelope_path)?.len() <= 2 * 1024 * 1024
            && fs::metadata(&config.trusted_public_key)?.len() <= 16384
            && fs::metadata(&config.catalog_path)?.len() <= 4 * 1024 * 1024,
        "image seed metadata exceeds size limit"
    );
    let envelope = fs::read(envelope_path)?;
    let pem = fs::read_to_string(&config.trusted_public_key)?;
    let release = crate::host_update::verify_active_envelope(&envelope, &pem)?;
    let bytes = fs::read(&config.catalog_path)?;
    ensure!(
        bytes.len() as u64 == release.catalog.bytes
            && format!("{:x}", Sha256::digest(&bytes)) == release.catalog.sha256,
        "image catalog differs from signed release"
    );
    let catalog: Value = serde_json::from_slice(&bytes)?;
    let artifacts = catalog["profile"]["artifacts"]
        .as_object()
        .context("image artifact map missing")?;
    ensure!(
        artifacts.len() == release.artifacts.len(),
        "image artifact set differs from signed release"
    );
    for (name, artifact) in artifacts {
        let pin = release
            .artifacts
            .get(name)
            .context("image artifact is unsigned")?;
        ensure!(
            artifact["sha256"] == pin.sha256
                && artifact["bytes"] == pin.bytes
                && artifact["sourceCommit"] == pin.source_commit
                && pin.uri.ends_with(&format!(
                    "/{}",
                    artifact["archive"]
                        .as_str()
                        .context("archive name missing")?
                )),
            "image artifact identity differs from signed release"
        );
    }
    Ok(())
}
fn account() -> Result<()> {
    #[cfg(test)]
    if super::mock::enabled() {
        return Ok(());
    }
    let existing = Command::new("/usr/bin/id")
        .args(["-u", "system"])
        .output()?;
    if existing.status.success() {
        let uid = String::from_utf8(existing.stdout)?.trim().parse::<u32>()?;
        ensure!(
            uid > 0,
            "System services must not use a privileged identity"
        );
        let group = Command::new("/usr/bin/id")
            .args(["-gn", "system"])
            .output()?;
        ensure!(
            group.status.success() && String::from_utf8(group.stdout)?.trim() == "system",
            "System service identity requires its dedicated group"
        );
    } else {
        ensure!(
            Command::new("/usr/sbin/useradd")
                .args([
                    "--system",
                    "--user-group",
                    "--home-dir",
                    "/var/lib/system",
                    "--shell",
                    "/usr/sbin/nologin",
                    "system"
                ])
                .status()?
                .success(),
            "cannot create System service identity"
        );
    }
    Ok(())
}
fn ownership(path: &Path, owner: &str, recursive: bool) -> Result<()> {
    #[cfg(test)]
    if super::mock::enabled() {
        return Ok(());
    }
    let mut command = Command::new("/usr/bin/chown");
    if recursive {
        command.arg("-R");
    }
    ensure!(
        command.arg(owner).arg(path).status()?.success(),
        "cannot assign native host path ownership"
    );
    Ok(())
}
fn protect_state(config: &Config, catalog: &Value) -> Result<()> {
    // Never turn an untrusted writable/user-owned cache into a protected receipt.
    crate::native_profile::verify_host_parent(&config.state_dir)?;
    host::verify_roots(config, catalog)?;
    // A root-owned parent prevents a service from renaming root-owned update controls.
    ownership(&config.state_dir, "root:system", false)?;
    fs::set_permissions(&config.state_dir, fs::Permissions::from_mode(0o750))?;
    let mut mutable = std::collections::BTreeSet::from([
        "config".to_owned(),
        "data".to_owned(),
        "home".to_owned(),
    ]);
    for service in catalog["profile"]["services"]
        .as_object()
        .context("native services missing")?
        .values()
    {
        for path in service["stateDirectories"]
            .as_array()
            .context("native state directories missing")?
        {
            let path = path.as_str().context("invalid service state directory")?;
            crate::native_profile::paths::relative(path)?;
            mutable.insert(
                path.split('/')
                    .next()
                    .context("state directory missing")?
                    .to_owned(),
            );
        }
    }
    for name in mutable {
        ensure!(
            ![
                "updates",
                "installation-id",
                "host-service.json",
                "host-catalog.json",
                ".maintenance.lock"
            ]
            .contains(&name.as_str()),
            "service state directory overlaps host control"
        );
        let path = crate::native_profile::paths::under(&config.state_dir, &name)?;
        fs::create_dir_all(&path)?;
        ownership(&path, "system:system", true)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    for name in [
        "credentials.json",
        "native-generated.json",
        "host-postgres-secret.json",
    ] {
        let path = crate::native_profile::paths::under(&config.state_dir, name)?;
        if path.exists() {
            ownership(&path, "system:system", false)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    for path in [
        config.service_config(),
        config.state_dir.join("host-catalog.json"),
        config.state_dir.join("installation-id"),
    ] {
        ownership(&path, "root:system", false)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o640))?;
    }
    let updates = crate::native_profile::paths::under(&config.state_dir, "updates")?;
    fs::create_dir_all(&updates)?;
    crate::native_profile::verify_host_parent(&updates)?;
    ownership(&updates, "root:root", false)?;
    if fs::metadata(&updates)?.permissions().mode() & 0o7777 != 0o755 {
        fs::set_permissions(&updates, fs::Permissions::from_mode(0o755))?;
    }
    for root in host::selected_roots(config, catalog)? {
        readonly_tree(&root)?;
    }
    Ok(())
}
fn unit_directory(config: &Config) -> Result<PathBuf> {
    let directory = PathBuf::from("/etc/systemd/system");
    #[cfg(test)]
    let directory = if super::mock::enabled() {
        config
            .state_dir
            .parent()
            .context("mock parent missing")?
            .join("units")
    } else {
        directory
    };
    let _ = config;
    Ok(directory)
}
fn write_units(config: &Config, catalog: &Value) -> Result<()> {
    let directory = unit_directory(config)?;
    fs::create_dir_all(&directory)?;
    for (name, content) in units::render(config, catalog)? {
        fs::write(directory.join(name), content)?;
    }
    systemctl(&["daemon-reload"])?;
    Ok(())
}
pub(super) fn bootstrap(path: &Path) -> Result<Value> {
    let config = Config::read(path)?;
    bootstrap_with_source(
        path,
        &crate::host_update::MetadataStorage::for_uri(&config.update_manifest_uri)?,
    )
}
pub(super) fn bootstrap_with_source(
    path: &Path,
    source: &dyn crate::host_update::Storage,
) -> Result<Value> {
    root()?;
    let mut config = Config::read(path)?;
    let mounted = || -> Result<bool> {
        #[cfg(test)]
        if super::mock::enabled() {
            return Ok(true);
        }
        Ok(Command::new("/usr/bin/mountpoint")
            .arg("-q")
            .arg(&config.state_dir)
            .status()?
            .success())
    };
    ensure!(
        mounted()?,
        "tenant state must be an independently mounted persistent data disk"
    );
    let installed = config.state_dir.join("host-catalog.json");
    let initial_host = crate::host_update::NativeHost {
        config_path: config.service_config(),
    };
    if config.general_release_only && installed.exists() {
        host::verify_update_parents(&config)?;
        crate::host_update::verify_protected_installation(&config, source, &initial_host)?;
    }
    if !installed.exists() {
        crate::host_update::verify_initial_catalog(&config, source, &initial_host)?;
    }
    crate::native_profile::paths::state(&config.state_dir, false)?;
    host::verify_update_parents(&config)?;
    let _lease = maintenance::lease(&config)?;
    let initial_catalog = if !installed.exists() {
        crate::host_update::prepare_initial_catalog(&config, source, &initial_host)?
    } else {
        None
    };
    if let Some(catalog) = &initial_catalog {
        host::prepare_updates(&config, catalog)?;
    }
    account()?;
    let identity = config.state_dir.join("installation-id");
    if !identity.exists() {
        config.installation_id = uuid::Uuid::new_v4().to_string();
        use std::io::Write;
        let mut generated = tempfile::NamedTempFile::new_in(&config.state_dir)?;
        generated.write_all(config.installation_id.as_bytes())?;
        generated.as_file().sync_all()?;
        generated
            .persist_noclobber(&identity)
            .map_err(|e| e.error)?;
        fs::File::open(&config.state_dir)?.sync_all()?;
    }
    config::private_json(&config.service_config(), &config)?;
    // Render only once on retained data. Stable updates own subsequent selected catalogs.
    if !installed.exists() {
        let value = host::render(
            &config,
            initial_catalog.as_deref().unwrap_or(&config.catalog_path),
        )?;
        config::private_json(&installed, &value)?;
    }
    let catalog = catalog(&config)?;
    if config.initial_track.is_some()
        || config.state_dir.join("updates/initial-track.json").exists()
    {
        crate::host_update::record_initial_catalog(&config, source, &initial_host)?;
    }
    protect_state(&config, &catalog)?;
    write_units(&config, &catalog)?;
    maintenance::configure()?;
    systemctl(&[
        "enable",
        "system-native.target",
        "system-native-update.timer",
        "system-native-os-maintenance.timer",
    ])?;
    systemctl(&[
        "start",
        "system-native-update.timer",
        "system-native-os-maintenance.timer",
    ])?;
    if config.state_dir.join("updates/quiesced.json").exists() {
        return Ok(
            json!({"healthy":false,"state":"quiesced","installation_id":config.installation_id}),
        );
    }
    start(path)
}
pub(super) fn start(path: &Path) -> Result<Value> {
    root()?;
    let config = Config::read(path)?;
    maintenance::available(&config)?;
    let catalog = catalog(&config)?;
    for name in units::names(&catalog)? {
        systemctl(&["start", &format!("system-native-{name}.service")])?;
    }
    health(path, &[])
}
pub(super) fn stop(path: &Path) -> Result<Value> {
    root()?;
    let config = Config::read(path)?;
    for name in units::names(&catalog(&config)?)?.iter().rev() {
        systemctl(&["stop", &format!("system-native-{name}.service")])?;
    }
    Ok(json!({"state":"stopped"}))
}
pub(super) fn execute(config: &Config, name: &str) -> Result<Value> {
    maintenance::available(config)?;
    host::execute(config, &catalog(config)?, name)?;
    unreachable!("exec replaces foreground host process")
}
pub(super) fn initialize(config: &Config, name: &str) -> Result<Value> {
    maintenance::available(config)?;
    host::initialize(config, &catalog(config)?, name)?;
    Ok(json!({"initialized":name}))
}
pub(super) fn wait_ready(config: &Config, name: &str) -> Result<Value> {
    let catalog = catalog(config)?;
    let deadline = Instant::now() + Duration::from_secs(110);
    loop {
        if host::ready(config, &catalog, name)? {
            return Ok(json!({"ready":name}));
        }
        ensure!(
            Instant::now() < deadline,
            "native service {name} readiness timed out"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}
fn selected(catalog: &Value, services: &[String]) -> Result<Vec<String>> {
    let names = units::names(catalog)?;
    ensure!(
        services.iter().all(|s| names.contains(s)),
        "unknown selected host service"
    );
    Ok(names
        .into_iter()
        .filter(|n| services.is_empty() || services.contains(n))
        .collect())
}
pub(super) fn health(path: &Path, services: &[String]) -> Result<Value> {
    let config = Config::read(path)?;
    let catalog = catalog(&config)?;
    let names = units::names(&catalog)?;
    let mut result = BTreeMap::new();
    for name in selected(&catalog, services)? {
        let show = systemctl(&[
            "show",
            &format!("system-native-{name}.service"),
            "--property=ActiveState,SubState,MainPID,NRestarts",
        ])?;
        let fields = show
            .lines()
            .filter_map(|v| v.split_once('='))
            .collect::<BTreeMap<_, _>>();
        let active = fields.get("ActiveState").copied().unwrap_or("unknown");
        let pid = fields
            .get("MainPID")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let healthy = active == "active" && pid > 0 && host::ready(&config, &catalog, &name)?;
        result.insert(name,json!({"healthy":healthy,"active_state":active,"sub_state":fields.get("SubState"),"pid":pid,"restart_count":fields.get("NRestarts").and_then(|v|v.parse::<u64>().ok()).unwrap_or(0)}));
    }
    Ok(
        json!({"healthy":result.values().all(|s|s["healthy"]==true),"services":result,"expected_services":names,"installation_id":config.installation_id,"tenant_id":config.tenant_id,"studioUrl":config.public_origin}),
    )
}
pub(super) fn apply_catalog(path: &Path, source: &Path, services: &[String]) -> Result<Value> {
    let config = Config::read(path)?;
    let raw = host::load(source)?;
    let names = selected(&raw, services)?;
    transition_catalog(
        path,
        source,
        &names,
        &catalog(&config)?,
        &Default::default(),
        names
            .iter()
            .any(|name| raw["profile"]["services"][name]["artifact"] == "system-helper"),
    )
}

pub(super) fn transition_catalog(
    path: &Path,
    source: &Path,
    services: &[String],
    previous: &Value,
    retired: &std::collections::BTreeSet<String>,
    controller_changed: bool,
) -> Result<Value> {
    root()?;
    let config = Config::read(path)?;
    maintenance::available(&config)?;
    let raw = host::load(source)?;
    let names = units::names(&raw)?;
    ensure!(
        services.iter().all(|name| names.contains(name)),
        "unknown selected host service"
    );
    let selected = names
        .iter()
        .filter(|name| services.contains(name))
        .cloned()
        .collect::<Vec<_>>(); // Empty means controller-only, never all services.
    let installed = catalog(&config)?;
    let previous_names = units::names(previous)?;
    let installed_names = units::names(&installed)?;
    ensure!(
        (installed["profile"]["artifacts"] == previous["profile"]["artifacts"]
            && installed_names == previous_names)
            || (installed["profile"]["artifacts"] == raw["profile"]["artifacts"]
                && installed_names == names),
        "host differs from migration journal"
    );
    let removed = previous_names
        .iter()
        .filter(|name| !names.contains(name))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    ensure!(
        removed == *retired,
        "host retirement set differs from verified catalogs"
    );
    let directory = unit_directory(&config)?;
    let previous_units = units::render(&config, previous)?;
    for name in retired {
        let filename = format!("system-native-{name}.service");
        let file = directory.join(&filename);
        owned_unit_present(&file, &previous_units[&filename])?;
    }
    let mut introduced = selected
        .iter()
        .filter(|name| !previous_names.contains(name))
        .peekable();
    if introduced.peek().is_some() {
        let destination_units = units::render(&config, &raw)?;
        for name in introduced {
            let filename = format!("system-native-{name}.service");
            let present =
                owned_unit_present(&directory.join(&filename), &destination_units[&filename])?;
            if !present || !installed_names.contains(name) {
                require_stopped_unit(&filename)?;
            }
        }
    }
    // All staged archives remain checksum-verified; baked artifacts are reused by digest.
    let needs_prepare = raw["profile"]["artifacts"]
        .as_object()
        .context("artifact map missing")?
        .values()
        .any(|a| {
            !Path::new(host::PREPARED)
                .join("artifacts")
                .join(a["sha256"].as_str().unwrap_or(""))
                .is_dir()
        });
    if needs_prepare {
        host::prepare_updates(&config, source)?;
    }
    for name in installed_names
        .iter()
        .rev()
        .filter(|name| retired.contains(*name) || selected.contains(*name))
    {
        let filename = format!("system-native-{name}.service");
        if !retired.contains(name) {
            if previous_names.contains(name) || directory.join(&filename).exists() {
                systemctl(&["stop", &filename])?;
            }
            continue;
        }
        let file = directory.join(&filename);
        if file.exists() {
            systemctl(&["stop", &filename])?;
            systemctl(&["disable", &filename])?;
            fs::remove_file(file)?;
        } else {
            // A previous attempt may have removed and unloaded this exact unit.
            // Do not require systemctl stop to succeed for an absent unit, or
            // silently accept an active unit whose definition is now missing.
            require_stopped_unit(&filename)?;
        }
    }
    for name in previous_names
        .iter()
        .rev()
        .filter(|name| retired.contains(*name) && !installed_names.contains(*name))
    {
        let filename = format!("system-native-{name}.service");
        require_stopped_unit(&filename)?;
        let file = directory.join(&filename);
        if file.exists() {
            systemctl(&["disable", &filename])?;
            fs::remove_file(file)?;
        }
    }
    let rendered = host::render(&config, source)?;
    config::private_json(&config.state_dir.join("host-catalog.json"), &rendered)?;
    protect_state(&config, &rendered)?;
    if controller_changed {
        let target = PathBuf::from("/usr/local/bin/system");
        #[cfg(test)]
        let target = if super::mock::enabled() {
            config
                .state_dir
                .parent()
                .context("mock root missing")?
                .join("bin/system")
        } else {
            target
        };
        host::install_cli(&config, &rendered, &target)?;
    }
    write_units(&config, &rendered)?;
    for name in &selected {
        systemctl(&["start", &format!("system-native-{name}.service")])?;
    }
    health(path, &selected)
}

fn owned_unit_present(path: &Path, expected: &str) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && fs::read_to_string(path)? == expected,
                "native unit differs from owned definition"
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn require_stopped_unit(filename: &str) -> Result<()> {
    let status = systemctl(&["show", filename, "--property=LoadState,ActiveState,MainPID"])?;
    ensure!(
        retired_unit_stopped(&status),
        "native unit must be inactive with no process before recovery"
    );
    Ok(())
}

fn retired_unit_stopped(status: &str) -> bool {
    let fields = status
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect::<BTreeMap<_, _>>();
    fields.get("ActiveState") == Some(&"inactive") && fields.get("MainPID") == Some(&"0")
}

#[cfg(test)]
mod retirement_status_tests {
    use super::retired_unit_stopped;
    #[test]
    fn missing_unit_never_overrides_live_process_evidence() {
        assert!(!retired_unit_stopped(
            "LoadState=not-found\nActiveState=active\nMainPID=42\n"
        ));
        assert!(!retired_unit_stopped(
            "LoadState=not-found\nActiveState=inactive\nMainPID=42\n"
        ));
        assert!(retired_unit_stopped(
            "LoadState=not-found\nActiveState=inactive\nMainPID=0\n"
        ));
    }
}
