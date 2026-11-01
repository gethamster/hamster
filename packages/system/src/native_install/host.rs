//! Host adaptation of the authoritative native catalog; portable enrollment is unchanged.
use super::*;
use crate::native_host::Config;
use std::process::Command;

pub(crate) const PREPARED: &str = "/opt/system/prepared";

/// Reject pre-existing untrusted update ancestors before a caller can repair modes.
pub(crate) fn verify_update_parents(config: &Config) -> Result<()> {
    native_profile::verify_host_parent(&config.state_dir)?;
    for relative in ["updates", "updates/prepared", "updates/prepared/artifacts"] {
        let path = paths::under(&config.state_dir, relative)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => native_profile::verify_host_parent(&path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
pub(crate) fn load(path: &Path) -> Result<Value> {
    ensure!(
        fs::metadata(path)?.len() < 4 * 1024 * 1024,
        "native host catalog too large"
    );
    let catalog: Catalog = serde_json::from_slice(&fs::read(path)?)?;
    validate(&catalog)?;
    catalog.profile.validate()?;
    Ok(serde_json::to_value(catalog)?)
}
pub(crate) fn prepare(path: &Path, destination: &Path) -> Result<Value> {
    let catalog: Catalog = serde_json::from_value(load(path)?)?;
    native_profile::verify_host_parent(destination.parent().context("prepared parent missing")?)?;
    native_profile::verify_host_cache(destination)?;
    if destination.exists() {
        for artifact in catalog.profile.artifacts.values() {
            let root = destination.join("artifacts").join(&artifact.sha256);
            match fs::symlink_metadata(&root) {
                Ok(_) => native_profile::verify_host_prepared(&root, artifact)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    let parent = path.parent().context("catalog parent missing")?;
    let manifest = tempfile::NamedTempFile::new_in(parent)?;
    write_json(manifest.path(), &catalog.profile)?;
    native_profile::prepare(manifest.path(), destination)
}
pub(crate) fn prepare_updates(config: &Config, path: &Path) -> Result<Value> {
    use std::os::unix::fs::PermissionsExt;
    let catalog: Catalog = serde_json::from_value(load(path)?)?;
    let updates = paths::under(&config.state_dir, "updates")?;
    verify_update_parents(config)?;
    fs::create_dir_all(&updates)?;
    native_profile::verify_host_parent(&updates)?;
    let destination = updates.join("prepared");
    native_profile::verify_host_cache(&destination)?;
    let temporary = tempfile::tempdir_in(&updates)?;
    let manifest =
        tempfile::NamedTempFile::new_in(path.parent().context("catalog parent missing")?)?;
    write_json(manifest.path(), &catalog.profile)?;
    let report = native_profile::prepare_cached_host(
        manifest.path(),
        temporary.path(),
        &[PathBuf::from(PREPARED), destination.clone()],
    )?;
    let final_artifacts = paths::under(&destination, "artifacts")?;
    fs::create_dir_all(&final_artifacts)?;
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o755))?;
    fs::set_permissions(&final_artifacts, fs::Permissions::from_mode(0o755))?;
    let artifacts = temporary.path().join("artifacts");
    if artifacts.exists() {
        for entry in fs::read_dir(artifacts)? {
            let entry = entry?;
            let target = final_artifacts.join(entry.file_name());
            ensure!(
                !target.exists(),
                "prepared artifact appeared while staging update"
            );
            fs::rename(entry.path(), target)?;
        }
    }
    Ok(report)
}
pub(crate) fn artifact_parent(config: &Config, catalog: &Value, name: &str) -> Result<PathBuf> {
    let digest = catalog["profile"]["artifacts"][name]["sha256"]
        .as_str()
        .context("host artifact identity missing")?;
    paths::relative(digest)?;
    let baked = Path::new(PREPARED).join("artifacts");
    match fs::symlink_metadata(baked.join(digest)) {
        Ok(_) => Ok(baked),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(config.state_dir.join("updates/prepared/artifacts"))
        }
        Err(error) => Err(error.into()),
    }
}
pub(crate) fn render(config: &Config, path: &Path) -> Result<Value> {
    let mut catalog: Catalog = serde_json::from_value(load(path)?)?;
    ensure!(
        catalog.complete_system && catalog.profile.services.len() >= 17,
        "host installation requires the complete catalog including helper processes"
    );
    let raw = serde_json::to_value(&catalog)?;
    let mut roots = serde_json::Map::new();
    for name in catalog.profile.artifacts.keys() {
        let parent = artifact_parent(config, &raw, name)?;
        roots.insert(
            name.clone(),
            json!(parent.join(&catalog.profile.artifacts[name].sha256)),
        );
    }
    let input = config.state_dir.join("host-input.json");
    write_json(&input, &json!({"host":config,"_host_artifacts":roots}))?;
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: config.state_dir.clone(),
        source: ReleaseSource::Directory(config.release_dir.clone()),
        port_offset: 0,
        config: Some(input.clone()),
    };
    let result = configure::render(&mut catalog, &options, &config.state_dir);
    fs::remove_file(input)?;
    result?;
    configure::write(&catalog, &config.state_dir)?;
    Ok(serde_json::to_value(catalog)?)
}

/// Validate selected roots before ownership or permission correction can confer trust.
pub(crate) fn verify_roots(config: &Config, catalog: &Value) -> Result<()> {
    let parsed: Catalog = serde_json::from_value(catalog.clone())?;
    let bases = [
        PathBuf::from(PREPARED),
        config.state_dir.join("updates/prepared"),
    ];
    for base in &bases {
        native_profile::verify_host_cache(base)?;
    }
    for artifact in parsed.profile.artifacts.values() {
        let mut found = false;
        for base in &bases {
            let root = base.join("artifacts").join(&artifact.sha256);
            match fs::symlink_metadata(&root) {
                Ok(_) => {
                    native_profile::verify_host_prepared(&root, artifact)?;
                    found = true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        ensure!(found, "selected host artifact has not been prepared");
    }
    Ok(())
}
pub(crate) fn selected_roots(config: &Config, catalog: &Value) -> Result<Vec<PathBuf>> {
    let parsed: Catalog = serde_json::from_value(catalog.clone())?;
    parsed
        .profile
        .artifacts
        .iter()
        .map(|(name, artifact)| Ok(artifact_parent(config, catalog, name)?.join(&artifact.sha256)))
        .collect()
}
fn verify_service_references(
    config: &Config,
    profile: &native_profile::Profile,
    name: &str,
) -> Result<()> {
    fn references(value: &Value, root: &str, token: &str) -> bool {
        match value {
            Value::String(value) => {
                value.contains(token)
                    || value.match_indices(root).any(|(index, _)| {
                        value[index + root.len()..]
                            .chars()
                            .next()
                            .is_none_or(|next| matches!(next, '/' | ':' | ';' | ' ' | '\t' | '\n'))
                    })
            }
            Value::Array(values) => values.iter().any(|value| references(value, root, token)),
            Value::Object(values) => values.values().any(|value| references(value, root, token)),
            _ => false,
        }
    }
    let service = profile
        .services
        .get(name)
        .context("unknown service references")?;
    let raw = json!({"profile":profile});
    let value = serde_json::to_value(service)?;
    for (id, artifact) in &profile.artifacts {
        if id == &service.artifact {
            continue;
        } // The launcher checks its own root once.
        let root = artifact_parent(config, &raw, id)?.join(&artifact.sha256);
        if references(
            &value,
            root.to_str().context("invalid artifact root")?,
            &format!("{{artifact:{id}}}"),
        ) {
            native_profile::verify_host_prepared(&root, artifact)?;
        }
    }
    Ok(())
}

pub(crate) fn execute(config: &Config, catalog: &Value, name: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let catalog: Catalog = serde_json::from_value(catalog.clone())?;
    let service = catalog
        .profile
        .services
        .get(name)
        .context("unknown host service")?;
    verify_service_references(config, &catalog.profile, name)?;
    let parent = artifact_parent(config, &serde_json::to_value(&catalog)?, &service.artifact)?;
    let mut command = native_profile::launch::command_for_host(
        &catalog.profile,
        name,
        &config.state_dir,
        &parent,
    )?;
    Err(command.exec().into())
}
pub(crate) fn initialize(config: &Config, catalog: &Value, name: &str) -> Result<()> {
    let catalog: Catalog = serde_json::from_value(catalog.clone())?;
    ensure!(
        catalog.profile.services.contains_key(name),
        "unknown initializer service"
    );
    for init in catalog.initialise.iter().filter(|i| i.service == name) {
        let marker = paths::under(&config.state_dir, &init.unless_exists)?;
        if marker.exists() {
            continue;
        }
        let mut profile = catalog.profile.clone();
        let service = profile
            .services
            .get_mut(name)
            .context("initializer service missing")?;
        service.arguments = init.arguments.clone();
        if let Some(artifact) = &init.artifact {
            service.artifact = artifact.clone();
        }
        if let Some(executable) = &init.executable {
            service.executable = executable.clone();
            service.runtime_executable = None;
        }
        service.environment.extend(init.environment.clone());
        verify_service_references(config, &profile, name)?;
        let parent = artifact_parent(
            config,
            &serde_json::to_value(&catalog)?,
            &profile.services[name].artifact,
        )?;
        let mut command: Command =
            native_profile::launch::command_for_host(&profile, name, &config.state_dir, &parent)?;
        ensure!(
            command.status()?.success(),
            "native host initializer failed for {name}"
        );
        if !marker.exists() {
            paths::private_directory(
                marker
                    .parent()
                    .context("initializer marker parent missing")?,
            )?;
            fs::write(marker, b"initialized\n")?;
        }
    }
    Ok(())
}
pub(crate) fn ready(config: &Config, catalog: &Value, name: &str) -> Result<bool> {
    #[cfg(test)]
    if crate::native_host::mock::enabled() {
        return Ok(true);
    }
    use std::{
        net::{SocketAddr, TcpStream},
        time::Duration,
    };
    let catalog: Catalog = serde_json::from_value(catalog.clone())?;
    ensure!(
        catalog.profile.services.contains_key(name),
        "unknown readiness service"
    );
    let Some(check) = catalog.readiness.get(name) else {
        return Ok(true);
    };
    if let Some(port) = &check.tcp_port {
        let port = catalog.profile.services[name].ports[port];
        Ok(TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_secs(1),
        )
        .is_ok())
    } else if let Some(url) = &check.http {
        let url = if name == "studio" {
            "http://127.0.0.1:8080/health"
        } else {
            url
        };
        Ok(reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()?
            .get(url)
            .send()
            .is_ok_and(|r| r.status().is_success()))
    } else {
        let _ = config;
        Ok(false)
    }
}

/// Switch the root launcher only from an already verified selected native artifact.
pub(crate) fn install_cli(config: &Config, catalog: &Value, target: &Path) -> Result<()> {
    let parsed: Catalog = serde_json::from_value(catalog.clone())?;
    let artifact = parsed
        .profile
        .artifacts
        .get("system-helper")
        .context("selected System helper artifact missing")?;
    let root = artifact_parent(config, catalog, "system-helper")?.join(&artifact.sha256);
    native_profile::verify_prepared(&root, artifact)?;
    let source = paths::under(&root, "bin/system")?;
    install_verified_cli(&source, target)
}

/// Atomically replace the managed CLI after the caller authenticated its prepared archive.
pub(crate) fn install_verified_cli(source: &Path, target: &Path) -> Result<()> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let metadata = fs::symlink_metadata(source)?;
    ensure!(
        metadata.is_file()
            && metadata.len() > 0
            && metadata.len() <= 128 * 1024 * 1024
            && metadata.permissions().mode() & 0o111 != 0,
        "verified System launcher is missing or invalid"
    );
    let parent = target.parent().context("root launcher directory missing")?;
    let name = target
        .file_name()
        .and_then(|v| v.to_str())
        .context("root launcher path invalid")?;
    paths::under(parent, name)?;
    let mut source = fs::File::open(source)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    std::io::copy(&mut source, &mut temp)?;
    // root creates this file; do not inherit source ownership, capabilities, or set-ID bits.
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(target).map_err(|e| e.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod fast_tests;
