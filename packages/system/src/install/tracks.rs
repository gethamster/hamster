//! Shared signed track selection for the container installation adapters.
use super::{InstallOptions, PreparedInstall, ReleaseSource, archive};
use crate::release_tracks::{Manifest, Track, TrackRelease};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

const PUBLIC_KEY: &str = include_str!("../../../../distribution/native/release-public-key.pem");
pub(super) const SNAPSHOT_DIRECTORY: &str = "release-track";
const MAX_TARGET_BYTES: u64 = 4 * 1024 * 1024;

pub struct Selection {
    pub track: Track,
    pub release: TrackRelease,
    pub target: String,
    pub manifest: Value,
    pub source: ReleaseSource,
}

impl Selection {
    pub fn snapshot(&self) -> Result<Value> {
        let target = &self.release.targets[&self.target];
        let artifacts = target
            .components
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    self.release.components[id].artifacts[&self.target]
                        .sha256
                        .clone(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let versions = target
            .components
            .iter()
            .map(|id| (id.clone(), self.release.components[id].version.clone()))
            .collect::<BTreeMap<_, _>>();
        Ok(
            json!({"track":self.track,"release_id":self.release.release_id,
            "manifest_digest":self.release.digest()?,"generation":self.release.generation,
            "feature_flags":self.release.feature_flags,"artifact_digests":artifacts,
            "component_versions":versions,"target":self.target}),
        )
    }
}

fn read_bounded(path: &Path, maximum: u64) -> Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= maximum,
        "release metadata must be a bounded regular file"
    );
    let mut bytes = Vec::new();
    file.take(maximum + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= maximum,
        "release metadata exceeds limit"
    );
    Ok(bytes)
}

/// Explicit old release directories and versions remain usable during reader migration.
/// An explicit track never falls back to an unrelated release.
pub fn resolve(options: &InstallOptions, target: &str) -> Result<Option<Selection>> {
    resolve_with(options, target, crate::host_update::fetch_track_manifest)
}

fn resolve_with(
    options: &InstallOptions,
    target: &str,
    fetch_manifest: impl FnOnce() -> Result<Option<Vec<u8>>>,
) -> Result<Option<Selection>> {
    let track = options.track.unwrap_or_default();
    let envelope = match &options.source {
        ReleaseSource::Directory(root) => {
            let path = root.join("tracks.json");
            if !path.exists() && options.track.is_none() {
                return Ok(None);
            }
            read_bounded(&path, crate::release_tracks::MAX_BYTES as u64)?
        }
        ReleaseSource::Github(version) if version != "latest" => {
            ensure!(
                options.track.is_none(),
                "a release track cannot be combined with an explicit version"
            );
            return Ok(None);
        }
        ReleaseSource::Github(_) => match fetch_manifest()? {
            Some(envelope) => envelope,
            None if options.track.is_none() => return Ok(None),
            None => anyhow::bail!(
                "release tracks are not published; select an explicit bridge release during migration"
            ),
        },
    };
    let payload = crate::host_update::verify_payload(&envelope, PUBLIC_KEY)?;
    let manifest = Manifest::parse(&payload)?;
    let release = manifest.resolve(track, target)?.clone();
    let target_manifest = &release.targets[target].manifest;
    ensure!(
        target_manifest.bytes <= MAX_TARGET_BYTES,
        "target metadata exceeds limit"
    );
    let target_bytes = match &options.source {
        ReleaseSource::Directory(root) => {
            let name = target_manifest
                .uri
                .rsplit('/')
                .next()
                .context("missing target asset name")?;
            read_bounded(&root.join(name), MAX_TARGET_BYTES)?
        }
        ReleaseSource::Github(_) => {
            crate::host_update::fetch_public_asset(&target_manifest.uri, MAX_TARGET_BYTES)?
        }
    };
    ensure!(
        target_bytes.len() as u64 == target_manifest.bytes
            && format!("{:x}", Sha256::digest(&target_bytes)) == target_manifest.sha256,
        "target manifest differs from the signed track"
    );
    let source = match &options.source {
        ReleaseSource::Directory(root) => ReleaseSource::Directory(root.clone()),
        ReleaseSource::Github(_) => {
            let path = target_manifest
                .uri
                .split("/releases/download/")
                .nth(1)
                .context("target must be an immutable System release asset")?;
            ReleaseSource::Github(
                path.split('/')
                    .next()
                    .context("target release is missing")?
                    .into(),
            )
        }
    };
    let raw: Value = serde_json::from_slice(&target_bytes)?;
    let target_distribution = super::docker_target::distribution(&target_bytes, &release, target)?;
    let selected = Selection {
        track,
        release,
        target: target.into(),
        manifest: target_distribution.unwrap_or(raw),
        source,
    };
    validate_forward(&options.state, &selected.snapshot()?)?;
    Ok(Some(selected))
}

/// Components of the dropped Discovery/Run composition. Go and Rust were only placed in
/// the Docker Delivery container for Horde's builds, so they leave the Docker target too.
const RETIRED_COMPONENTS: [&str; 7] = [
    "bridge",
    "codex",
    "discovery",
    "go",
    "horde",
    "runs",
    "rust",
];

fn validate_forward(state: &Path, next: &Value) -> Result<()> {
    let saved_policy = policy(state)?;
    if let Some(previous) = next["track"]
        .as_str()
        .and_then(|track| saved_policy["accepted"].get(track))
    {
        let generation = next["generation"]
            .as_u64()
            .context("missing release generation")?;
        let highest = previous["generation"]
            .as_u64()
            .context("invalid accepted release generation")?;
        ensure!(
            generation >= highest,
            "release track generation replay rejected"
        );
        ensure!(
            generation != highest || next["manifest_digest"] == previous["manifest_digest"],
            "release track generation changed identity"
        );
    }
    let path = state.join(SNAPSHOT_DIRECTORY).join("snapshot.json");
    if !path.exists() {
        return Ok(());
    }
    let installed: Value = serde_json::from_slice(&read_bounded(&path, MAX_TARGET_BYTES)?)?;
    // Opaque versions are ordered by newer signed entries on the installed
    // track. Switching tracks still needs comparable versions or identical bytes.
    let same_track_update = installed["track"]
        .as_str()
        .zip(next["track"].as_str())
        .is_some_and(|(old, new)| old == new)
        && installed["generation"]
            .as_u64()
            .zip(next["generation"].as_u64())
            .is_some_and(|(old, new)| new > old);
    // A publication counter does not authorize changing installed software backwards.
    let versions = installed["component_versions"]
        .as_object()
        .context("installed component versions missing")?;
    for (id, version) in versions {
        let old = version
            .as_str()
            .context("invalid installed component version")?;
        if next["component_versions"].get(id).is_none() && RETIRED_COMPONENTS.contains(&id.as_str())
        {
            continue;
        }
        let new = next["component_versions"][id]
            .as_str()
            .context("selected track removes an installed component")?;
        let unchanged = installed["artifact_digests"][id] == next["artifact_digests"][id];
        if old == new {
            ensure!(
                unchanged,
                "component {id} reused its version for different artifact bytes"
            );
            continue;
        }
        match (
            semver::Version::parse(old.trim_start_matches('v')),
            semver::Version::parse(new.trim_start_matches('v')),
        ) {
            (Ok(old), Ok(new)) => ensure!(
                new >= old,
                "selected track would downgrade {id}; waiting for a compatible release"
            ),
            _ => ensure!(
                unchanged || same_track_update,
                "cannot establish forward compatibility for opaque component version {id}"
            ),
        }
    }
    Ok(())
}

pub fn docker_target() -> Result<&'static str> {
    match std::env::consts::ARCH {
        "aarch64" => Ok("docker-linux-arm64"),
        "x86_64" => Ok("docker-linux-x86_64"),
        _ => anyhow::bail!("no supported Docker release target for this architecture"),
    }
}

/// Distribution image identities must all be bound by the selected track.
pub fn validate_distribution(selection: &Selection, scope: &str) -> Result<()> {
    if selection
        .manifest
        .get("_system_target_manifest_sha256")
        .is_some()
    {
        return Ok(()); // The v2 wrapper was checked before its embedded distribution was exposed.
    }
    let images = selection.manifest["images"]
        .as_object()
        .context("target distribution images missing")?;
    let mut allowed = std::collections::BTreeSet::new();
    for id in &selection.release.targets[&selection.target].components {
        let component = &selection.release.components[id];
        let artifact = &component.artifacts[&selection.target];
        let image = artifact
            .uri
            .strip_prefix("oci://")
            .context("container components require OCI artifacts")?;
        allowed.insert(image);
        ensure!(
            images.values().any(|pin| pin["image"] == image
                && (pin["sourceCommit"] == component.source_commit
                    || pin["source_revision"] == component.source_commit)),
            "distribution omits selected immutable component {id}"
        );
    }
    let scope_prefix = format!("{scope}/");
    for (id, pin) in images {
        if id.starts_with(&scope_prefix) || id.starts_with("shared/") {
            let image = pin["image"]
                .as_str()
                .context("distribution image reference missing")?;
            ensure!(
                allowed.contains(image),
                "distribution includes an image outside the selected track: {id}"
            );
        }
    }
    Ok(())
}

pub fn prepare_snapshot_directory(state: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let directory = state.join(SNAPSHOT_DIRECTORY);
    archive::private_directory(&directory)?;
    // The container sees this directory as its read-only mount root. The outer
    // installation state remains private; policy and helper files stay 0600/0700.
    fs::set_permissions(directory, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Called only after the owning adapter verifies the selected services are healthy.
pub fn commit_snapshot(state: &Path, snapshot: &Value) -> Result<()> {
    prepare_snapshot_directory(state)?;
    let mut settings = policy(state)?;
    let track = snapshot["track"]
        .as_str()
        .context("release track is missing")?;
    if settings.get("accepted").is_none() {
        settings["accepted"] = json!({});
    }
    settings["accepted"][track] =
        json!({"generation":snapshot["generation"],"manifest_digest":snapshot["manifest_digest"]});
    atomic_write(
        &state.join(SNAPSHOT_DIRECTORY).join("policy.json"),
        &serde_json::to_vec(&settings)?,
    )?;
    let path = state.join(SNAPSHOT_DIRECTORY).join("snapshot.json");
    atomic_write(&path, &serde_json::to_vec(snapshot)?)?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
    Ok(())
}

pub fn prepared_snapshot(prepared: &PreparedInstall) -> Option<&Value> {
    prepared.manifest.get("_system_release")
}

pub fn public_snapshot(state: &Path) -> Result<Value> {
    let path = state.join(SNAPSHOT_DIRECTORY).join("snapshot.json");
    if !path.exists() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&read_bounded(
        &path,
        MAX_TARGET_BYTES,
    )?)?)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "release state must be a regular file"
        );
    }
    let mut temporary =
        tempfile::NamedTempFile::new_in(path.parent().context("release state parent missing")?)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

pub fn policy(state: &Path) -> Result<Value> {
    let path = state.join(SNAPSHOT_DIRECTORY).join("policy.json");
    if !path.exists() {
        return Ok(json!({"automatic":true,"paused":false}));
    }
    let policy: Value = serde_json::from_slice(&read_bounded(&path, 4096)?)?;
    ensure!(
        policy["automatic"].is_boolean() && policy["paused"].is_boolean(),
        "invalid installation update policy"
    );
    ensure!(
        policy.get("accepted").is_none_or(Value::is_object),
        "invalid accepted release history"
    );
    Ok(policy)
}

pub fn set_paused(state: &Path, paused: bool) -> Result<()> {
    let mut policy = policy(state)?;
    policy["paused"] = json!(paused);
    prepare_snapshot_directory(state)?;
    atomic_write(
        &state.join(SNAPSHOT_DIRECTORY).join("policy.json"),
        &serde_json::to_vec(&policy)?,
    )
}

pub fn save_policy(state: &Path, value: &Value) -> Result<()> {
    prepare_snapshot_directory(state)?;
    atomic_write(
        &state.join(SNAPSHOT_DIRECTORY).join("policy.json"),
        &serde_json::to_vec(value)?,
    )
}

pub fn prepare_control(state: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let data = state.join("data");
    if !data.exists() {
        archive::private_directory(&data)?;
    }
    crate::update_settings::inbox(state)?;
    // Only this bounded queue is writable by Studio. Sticky ownership prevents
    // the service from replacing the updater's status projection.
    fs::set_permissions(
        state.join("data/system-update"),
        fs::Permissions::from_mode(0o1777),
    )?;
    Ok(())
}

pub fn report(
    state: &Path,
    request: Option<uuid::Uuid>,
    track: Track,
    phase: &str,
    error: Option<String>,
    available: Option<Value>,
) -> Result<()> {
    let snapshot = public_snapshot(state)?;
    let policy = policy(state)?;
    let dir = crate::update_settings::inbox(state)?;
    let (installed_track, feature_flags, artifact_digests) = if snapshot.is_null() {
        (None, BTreeMap::new(), BTreeMap::new())
    } else {
        (
            Some(serde_json::from_value(snapshot["track"].clone())?),
            serde_json::from_value(snapshot["feature_flags"].clone())?,
            serde_json::from_value(snapshot["artifact_digests"].clone())?,
        )
    };
    let status = crate::update_settings::Status {
        request_id: request,
        phase: phase.into(),
        error,
        installed: (!snapshot.is_null()).then(|| snapshot.clone()),
        available,
        track,
        installed_track,
        manifest_digest: snapshot["manifest_digest"].as_str().map(str::to_owned),
        feature_flags,
        artifact_digests,
        automatic_updates: policy["automatic"] == true,
        updated_at: chrono::Utc::now().timestamp(),
        schedule: policy
            .get("schedule")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default(),
        ..Default::default()
    };
    crate::update_settings::write(&dir, "status.json", &status, false)?;
    if request.is_some() {
        dir.remove_file("request.json")?;
    }
    Ok(())
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn validate_search_path(search_path: &str) -> Result<()> {
    ensure!(
        !search_path.is_empty()
            && !search_path.chars().any(char::is_control)
            && std::env::split_paths(search_path).all(|path| path.is_absolute()),
        "reconciliation PATH must contain absolute directories without control characters"
    );
    Ok(())
}

fn launch_agent_content(label: &str, args: &[&str], search_path: &str) -> String {
    let arguments = args
        .iter()
        .map(|value| format!("<string>{}</string>", xml(value)))
        .collect::<String>();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\"><plist version=\"1.0\"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array>{arguments}</array><key>EnvironmentVariables</key><dict><key>PATH</key><string>{}</string></dict><key>StartInterval</key><integer>60</integer><key>RunAtLoad</key><true/></dict></plist>",
        xml(search_path)
    )
}

fn systemd_service_content(
    executable: &str,
    scope: &str,
    state: &str,
    search_path: &str,
) -> String {
    let quote = |value: &str| {
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    };
    format!(
        "[Unit]\nDescription=Reconcile System release track\n[Service]\nType=oneshot\nEnvironment=\"PATH={}\"\nExecStart=\"{}\" reconcile --scope \"{}\" --state-dir \"{}\"\nUMask=0077\n",
        quote(search_path),
        quote(executable),
        quote(scope),
        quote(state)
    )
}

fn install_launch_agent(
    path: &Path,
    target: &str,
    domain: &str,
    content: &[u8],
    mut control: impl FnMut(&[&std::ffi::OsStr]) -> Result<bool>,
) -> Result<()> {
    use std::ffi::OsStr;
    let previous = match read_bounded(path, MAX_TARGET_BYTES) {
        Ok(bytes) => Some(bytes),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    let changed = previous.as_deref() != Some(content);
    let loaded = control(&[OsStr::new("print"), OsStr::new(target)])?;
    if changed && loaded {
        ensure!(
            control(&[OsStr::new("bootout"), OsStr::new(target)])?,
            "cannot reload installation reconciliation"
        );
    }
    // Preserve the old definition if unloading fails; retries must still see a change.
    if changed {
        atomic_write(path, content)?;
    }
    if changed || !loaded {
        ensure!(
            control(&[
                OsStr::new("bootstrap"),
                OsStr::new(domain),
                path.as_os_str()
            ])?,
            "cannot enable installation reconciliation"
        );
    }
    Ok(())
}

/// The owning OS schedules reconciliation; Studio and browsers do not own it.
pub fn install_reconciler(options: &InstallOptions) -> Result<()> {
    use std::process::Command;
    let search_path = std::env::var("PATH").context("reconciliation PATH is unavailable")?;
    validate_search_path(&search_path)?;
    let current = std::env::current_exe()?.canonicalize()?;
    let executable = stage_reconciler(&options.state, &current)?;
    let suffix = format!(
        "{:x}",
        Sha256::digest(options.state.as_os_str().as_encoded_bytes())
    );
    let id = format!("system-track-{}", &suffix[..16]);
    let home = std::env::var_os("HOME").context("installation owner home is unavailable")?;
    let state = options.state.to_str().context("invalid state path")?;
    ensure!(!state.contains(['\n', '\r', '\0']), "invalid state path");
    let executable = executable.to_str().context("invalid executable path")?;
    match std::env::consts::OS {
        "macos" => {
            let directory = Path::new(&home).join("Library/LaunchAgents");
            fs::create_dir_all(&directory)?;
            let label = format!("dev.gethamster.{id}");
            let path = directory.join(format!("{label}.plist"));
            let args = [
                executable,
                "reconcile",
                "--scope",
                &options.scope,
                "--state-dir",
                state,
            ];
            let content = launch_agent_content(&label, &args, &search_path);
            let domain = format!("gui/{}", unsafe { libc::geteuid() });
            install_launch_agent(
                &path,
                &format!("{domain}/{label}"),
                &domain,
                content.as_bytes(),
                |args| {
                    Ok(Command::new("launchctl")
                        .args(args)
                        .output()?
                        .status
                        .success())
                },
            )?;
        }
        "linux" => {
            let directory = Path::new(&home).join(".config/systemd/user");
            fs::create_dir_all(&directory)?;
            let service = systemd_service_content(executable, &options.scope, state, &search_path);
            let timer = format!(
                "[Unit]\nDescription=Check System release track\n[Timer]\nOnBootSec=60\nOnUnitActiveSec=60\nRandomizedDelaySec=15\nUnit={id}.service\n[Install]\nWantedBy=timers.target\n"
            );
            atomic_write(&directory.join(format!("{id}.service")), service.as_bytes())?;
            atomic_write(&directory.join(format!("{id}.timer")), timer.as_bytes())?;
            ensure!(
                Command::new("systemctl")
                    .args(["--user", "daemon-reload"])
                    .status()?
                    .success(),
                "cannot reload installation timer"
            );
            ensure!(
                Command::new("systemctl")
                    .args(["--user", "enable", "--now", &format!("{id}.timer")])
                    .status()?
                    .success(),
                "cannot enable installation timer"
            );
        }
        _ => anyhow::bail!("automatic track reconciliation is unsupported on this OS"),
    }
    Ok(())
}

fn stage_reconciler(state: &Path, current: &Path) -> Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let bytes = read_bounded(current, 128 * 1024 * 1024)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let directory = state.join(SNAPSHOT_DIRECTORY).join("executables");
    archive::private_directory(&directory)?;
    let path = directory.join(format!("system-{digest}"));
    if path.exists() {
        ensure!(
            read_bounded(&path, 128 * 1024 * 1024)? == bytes,
            "installed reconciliation executable identity mismatch"
        );
    } else {
        atomic_write(&path, &bytes)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_agent_preserves_only_the_executable_search_path() {
        let path = "/opt/homebrew/bin:/private/tools & helpers:/usr/bin";
        let content = launch_agent_content(
            "dev.gethamster.system-track-owned",
            &["/private/system", "reconcile"],
            path,
        );
        assert!(content.contains("<key>EnvironmentVariables</key><dict><key>PATH</key><string>/opt/homebrew/bin:/private/tools &amp; helpers:/usr/bin</string></dict>"));
        assert!(!content.contains("GH_TOKEN"));
        assert!(!content.contains("OPENAI_API_KEY"));
    }

    #[test]
    fn changed_loaded_launch_agent_reloads_only_its_owned_label() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("owned.plist");
        fs::write(&path, b"old definition")?;
        let mut commands = Vec::new();
        install_launch_agent(
            &path,
            "gui/501/dev.gethamster.system-track-owned",
            "gui/501",
            b"new definition",
            |args| {
                commands.push(
                    args.iter()
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect::<Vec<_>>(),
                );
                Ok(true)
            },
        )?;
        assert_eq!(
            commands
                .iter()
                .map(|args| args[0].as_str())
                .collect::<Vec<_>>(),
            ["print", "bootout", "bootstrap"]
        );
        assert_eq!(
            commands[1],
            ["bootout", "gui/501/dev.gethamster.system-track-owned"]
        );
        assert_eq!(fs::read(&path)?, b"new definition");
        Ok(())
    }

    #[test]
    fn launch_agent_keeps_unchanged_loaded_jobs_and_recovers_missing_jobs() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir()?;
        let path = root.path().join("owned.plist");
        fs::write(&path, b"same definition")?;
        let inode = fs::metadata(&path)?.ino();
        let mut commands = Vec::new();
        install_launch_agent(
            &path,
            "gui/501/owned",
            "gui/501",
            b"same definition",
            |args| {
                commands.push(args[0].to_string_lossy().into_owned());
                Ok(true)
            },
        )?;
        assert_eq!(commands, ["print"]);
        assert_eq!(fs::metadata(&path)?.ino(), inode);
        commands.clear();
        install_launch_agent(
            &path,
            "gui/501/owned",
            "gui/501",
            b"same definition",
            |args| {
                commands.push(args[0].to_string_lossy().into_owned());
                Ok(args[0] != std::ffi::OsStr::new("print"))
            },
        )?;
        assert_eq!(commands, ["print", "bootstrap"]);
        Ok(())
    }

    #[test]
    fn launch_agent_reload_failures_remain_retryable() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("owned.plist");
        fs::write(&path, b"old")?;
        assert!(
            install_launch_agent(&path, "gui/501/owned", "gui/501", b"new", |args| {
                Ok(args[0] != std::ffi::OsStr::new("bootout"))
            })
            .is_err()
        );
        assert_eq!(fs::read(&path)?, b"old");
        assert!(
            install_launch_agent(&path, "gui/501/owned", "gui/501", b"new", |args| {
                Ok(args[0] != std::ffi::OsStr::new("bootstrap"))
            })
            .is_err()
        );
        assert_eq!(fs::read(&path)?, b"new");
        let mut commands = Vec::new();
        install_launch_agent(&path, "gui/501/owned", "gui/501", b"new", |args| {
            commands.push(args[0].to_string_lossy().into_owned());
            Ok(args[0] != std::ffi::OsStr::new("print"))
        })?;
        assert_eq!(commands, ["print", "bootstrap"]);
        Ok(())
    }

    #[test]
    fn reconciliation_path_is_validated_and_resolves_tools_without_shell_startup() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        for invalid in [
            "",
            ".:/usr/bin",
            "/usr/bin:",
            "/usr/bin\nTOKEN=value",
            "/usr/bin\0",
        ] {
            assert!(validate_search_path(invalid).is_err());
        }
        let root = tempfile::tempdir()?;
        let directory = root.path().join("tools & helpers");
        fs::create_dir(&directory)?;
        let executable = directory.join("gh");
        fs::write(&executable, b"#!/bin/sh\nprintf found-owned-tool")?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let search_path = format!("{}:/usr/bin:/bin", directory.display());
        validate_search_path(&search_path)?;
        let output = std::process::Command::new("gh")
            .env_clear()
            .env("PATH", &search_path)
            .output()?;
        assert!(output.status.success());
        assert_eq!(output.stdout, b"found-owned-tool");
        let unit = systemd_service_content(
            "/private/system",
            "local",
            "/private/state",
            "/tools with space%/bin:/usr/bin",
        );
        assert!(unit.contains("Environment=\"PATH=/tools with space%%/bin:/usr/bin\""));
        assert!(!unit.contains("GH_TOKEN"));
        Ok(())
    }

    fn snapshot(track: &str, generation: u64, version: &str, artifact: &str) -> Value {
        json!({"track":track,"generation":generation,"manifest_digest":format!("{track}-{generation}"),
            "component_versions":{"studio":version},"artifact_digests":{"studio":artifact}})
    }

    #[test]
    fn newer_publication_cannot_downgrade_component() -> Result<()> {
        let state = tempfile::tempdir()?;
        commit_snapshot(
            state.path(),
            &snapshot("developer-preview", 2, "1.2.0", "a"),
        )?;
        assert!(
            validate_forward(state.path(), &snapshot("general-release", 9, "1.1.0", "b")).is_err()
        );
        assert!(
            validate_forward(state.path(), &snapshot("general-release", 9, "1.2.0", "b")).is_err()
        );
        assert!(
            validate_forward(state.path(), &snapshot("general-release", 9, "1.3.0", "b")).is_ok()
        );
        Ok(())
    }

    #[test]
    fn only_dropped_composition_components_may_leave_the_track() -> Result<()> {
        let state = tempfile::tempdir()?;
        let mut installed = snapshot("general-release", 2, "1.2.0", "a");
        for id in ["horde", "runs", "go"] {
            installed["component_versions"][id] = json!("0.1.0");
            installed["artifact_digests"][id] = json!("x");
        }
        installed["component_versions"]["signals"] = json!("0.1.0");
        commit_snapshot(state.path(), &installed)?;
        let mut next = snapshot("general-release", 3, "1.3.0", "b");
        next["component_versions"]["signals"] = json!("0.1.0");
        next["artifact_digests"]["signals"] = json!(null);
        validate_forward(state.path(), &next)?;
        next["component_versions"]
            .as_object_mut()
            .unwrap()
            .remove("signals");
        assert!(validate_forward(state.path(), &next).is_err());
        Ok(())
    }

    #[test]
    fn prerelease_order_and_opaque_versions_fail_closed() -> Result<()> {
        let state = tempfile::tempdir()?;
        commit_snapshot(
            state.path(),
            &snapshot("developer-preview", 2, "1.2.0-rc.1", "a"),
        )?;
        assert!(
            validate_forward(state.path(), &snapshot("general-release", 9, "1.2.0", "b")).is_ok()
        );
        commit_snapshot(
            state.path(),
            &snapshot("developer-preview", 3, "git-123", "a"),
        )?;
        assert!(
            validate_forward(
                state.path(),
                &snapshot("general-release", 9, "git-456", "b")
            )
            .is_err()
        );
        assert!(
            validate_forward(
                state.path(),
                &snapshot("general-release", 9, "git-456", "a")
            )
            .is_ok()
        );
        Ok(())
    }

    #[test]
    fn same_track_opaque_update_requires_a_newer_generation() -> Result<()> {
        let state = tempfile::tempdir()?;
        let installed = snapshot(
            "developer-preview",
            2,
            "46426bc4782ac75b30d320348cac1d913a7d9de5",
            "old-artifact",
        );
        commit_snapshot(state.path(), &installed)?;
        let candidate = snapshot(
            "developer-preview",
            3,
            "aa8e9bd9cc88d212f13c5a2a21507fd16c887554",
            "new-artifact",
        );
        validate_forward(state.path(), &candidate)?;
        let mut same_generation = candidate.clone();
        same_generation["generation"] = json!(2);
        same_generation["manifest_digest"] = installed["manifest_digest"].clone();
        assert!(validate_forward(state.path(), &same_generation).is_err());
        let mut same_version = candidate.clone();
        same_version["component_versions"] = installed["component_versions"].clone();
        assert!(validate_forward(state.path(), &same_version).is_err());
        let mut switched = candidate;
        switched["track"] = json!("general-release");
        assert!(validate_forward(state.path(), &switched).is_err());
        switched["artifact_digests"] = installed["artifact_digests"].clone();
        validate_forward(state.path(), &switched)?;
        assert_eq!(public_snapshot(state.path())?, installed);
        Ok(())
    }

    #[test]
    fn per_track_replay_history_survives_track_switches() -> Result<()> {
        let state = tempfile::tempdir()?;
        commit_snapshot(state.path(), &snapshot("general-release", 9, "1.2.0", "a"))?;
        let early = snapshot("early-release", 2, "1.2.0", "a");
        assert!(validate_forward(state.path(), &early).is_ok());
        commit_snapshot(state.path(), &early)?;
        assert!(
            validate_forward(state.path(), &snapshot("general-release", 8, "1.2.0", "a")).is_err()
        );
        let mut conflicting = snapshot("general-release", 9, "1.2.0", "a");
        conflicting["manifest_digest"] = json!("different");
        assert!(validate_forward(state.path(), &conflicting).is_err());
        Ok(())
    }

    #[test]
    fn committing_flags_preserves_explicit_manual_policy() -> Result<()> {
        let state = tempfile::tempdir()?;
        prepare_snapshot_directory(state.path())?;
        atomic_write(
            &state.path().join("release-track/policy.json"),
            b"{\"automatic\":false,\"paused\":true}",
        )?;
        commit_snapshot(state.path(), &snapshot("general-release", 1, "1.2.0", "a"))?;
        assert_eq!(policy(state.path())?["automatic"], false);
        assert_eq!(policy(state.path())?["paused"], true);
        Ok(())
    }

    #[test]
    fn explicit_track_does_not_fall_back_to_unsigned_directory() -> Result<()> {
        let state = tempfile::tempdir()?;
        let options = InstallOptions {
            track: Some(Track::GeneralRelease),
            scope: "local".into(),
            state: state.path().into(),
            source: ReleaseSource::Directory(state.path().into()),
            port_offset: 0,
            config: None,
        };
        assert!(resolve(&options, "docker-linux-arm64").is_err());
        let legacy = InstallOptions {
            track: None,
            ..options
        };
        assert!(resolve(&legacy, "docker-linux-arm64")?.is_none());
        Ok(())
    }

    #[test]
    fn unpublished_tracks_preserve_default_install_but_hold_explicit_selection() -> Result<()> {
        let state = tempfile::tempdir()?;
        let options = InstallOptions {
            track: None,
            scope: "local".into(),
            state: state.path().into(),
            source: ReleaseSource::Github("latest".into()),
            port_offset: 0,
            config: None,
        };
        assert!(resolve_with(&options, "docker-linux-arm64", || Ok(None))?.is_none());
        assert!(resolve_with(&options, "docker-linux-arm64", || anyhow::bail!("offline")).is_err());
        assert!(
            resolve_with(&options, "docker-linux-arm64", || Ok(Some(
                b"invalid signature".to_vec()
            )))
            .is_err()
        );
        let explicit = InstallOptions {
            track: Some(Track::GeneralRelease),
            ..options
        };
        assert!(resolve_with(&explicit, "docker-linux-arm64", || Ok(None)).is_err());
        Ok(())
    }

    #[test]
    fn reconciler_executable_survives_source_removal() -> Result<()> {
        let state = tempfile::tempdir()?;
        prepare_snapshot_directory(state.path())?;
        let source = state.path().join("temporary-system");
        fs::write(&source, b"trusted executable")?;
        let staged = stage_reconciler(state.path(), &source)?;
        fs::remove_file(source)?;
        assert_eq!(fs::read(staged)?, b"trusted executable");
        Ok(())
    }

    #[test]
    fn studio_track_request_persists_while_manual_installation_is_held() -> Result<()> {
        use crate::update_settings::{Action, Request, Status};
        let state = tempfile::tempdir()?;
        let root = state.path().canonicalize()?;
        archive::private_write(
            &root.join("installation-profile.json"),
            b"{\"schemaVersion\":1,\"profile\":\"docker\"}",
        )?;
        archive::private_write(
            &root.join("installation.json"),
            b"{\"schemaVersion\":1,\"scope\":\"local\",\"ready\":true,\"portOffset\":0}",
        )?;
        prepare_control(&root)?;
        save_policy(&root, &json!({"automatic":false,"paused":false}))?;
        let request = Request {
            id: uuid::Uuid::new_v4(),
            action: Action::Track {
                track: Track::EarlyRelease,
            },
        };
        let dir = crate::update_settings::inbox(&root)?;
        crate::update_settings::write(&dir, "request.json", &request, true)?;
        let result = crate::install::reconcile(&[
            "--state-dir".into(),
            root.to_string_lossy().into_owned(),
        ])?;
        assert_eq!(result["status"], "held");
        assert_eq!(policy(&root)?["track"], "early-release");
        assert_eq!(policy(&root)?["automatic"], false);
        let status: Status =
            crate::update_settings::read(&dir, "status.json")?.context("status missing")?;
        assert_eq!(status.track, Track::EarlyRelease);
        assert!(status.installed_track.is_none());
        assert!(!dir.exists("request.json"));
        Ok(())
    }
}
