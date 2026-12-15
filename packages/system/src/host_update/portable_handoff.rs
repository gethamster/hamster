//! Hand an update this CLI refuses to the target release's own signed updater.
//!
//! Studio's poll and `system update` run the CLI that installed the system until the first
//! update selects a newer one. An installed CLI whose admission rules are older than a release
//! would refuse that release on every poll, and the installation could never update. The
//! release's own updater is signed with it and carries its rules, so this CLI stages that
//! updater and runs the same command with it, once.
//!
//! The updater runs from a fixed copy, `updates/handoff/system`. A Studio that it restarts
//! polls through that path, and an older updater's cleanup removes only unselected launchers,
//! so the copy stays after a failed update rolls back.
use super::{engine::Engine, portable_launcher, stage, state::MaintenanceLease};
use crate::native_profile;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
};

/// Set on the release updater's process, so its refusal is final and never handed on.
const HANDED_OFF: &str = "SYSTEM_UPDATE_HANDED_OFF";

/// Run the same `update` command with the release's own updater. That replaces this process,
/// so a return means no hand-off: `Ok` when the updater is this CLI, has already refused, or
/// is unavailable, or the release is held after a failed health check, and `Err` when it
/// could not start.
pub(super) fn hand_off(engine: &Engine<'_>, args: &[String], refusal: &str) -> Result<()> {
    if std::env::var_os(HANDED_OFF).is_some() {
        return Ok(());
    }
    let Ok(Some(launcher)) = release_updater(engine) else {
        return Ok(());
    };
    eprintln!(
        "This System CLI cannot apply the current release: {refusal}. The release's own updater applies it now."
    );
    let error = std::process::Command::new(&launcher)
        .arg("update")
        .args(args)
        .env(HANDED_OFF, "1")
        .exec();
    Err(error).context("the release's own updater did not start")
}

/// Stage the selected track's signed updater. `None` when it is the CLI that runs now or the
/// release is held after a failed health check.
pub(super) fn release_updater(engine: &Engine<'_>) -> Result<Option<PathBuf>> {
    let _lease = MaintenanceLease::try_acquire(&engine.config.state_dir)?;
    let track = engine.requested_track("")?;
    let Some((_, resolved)) = engine.track_release(track, None)? else {
        return Ok(None);
    };
    if engine
        .state
        .read::<super::state::HeldRelease>("held-release.json")?
        .is_some_and(|held| held.catalog_sha256 == resolved.release.catalog.sha256)
    {
        return Ok(None);
    }
    let Some(pin) = resolved.release.artifacts.get("system-helper") else {
        return Ok(None);
    };
    let archive = stage::acquire(
        engine.source,
        &engine.state,
        &pin.uri,
        &pin.sha256,
        pin.bytes,
        None,
    )?;
    let artifact: native_profile::Artifact =
        serde_json::from_value(resolved.catalog["profile"]["artifacts"]["system-helper"].clone())
            .context("release catalog omits its updater")?;
    native_profile::prepare_artifact(&archive, &artifact, &engine.config.state_dir)?;
    let launcher = portable_launcher::stage_selected(&engine.config.state_dir, &resolved.catalog)?
        .context("release updater launcher missing")?;
    let bytes = fs::read(&launcher)?;
    if Sha256::digest(fs::read(std::env::current_exe()?)?) == Sha256::digest(&bytes) {
        return Ok(None);
    }
    stable_copy(&engine.config.state_dir, &bytes).map(Some)
}

/// Replace `updates/handoff/system` with the verified updater's bytes in one rename.
fn stable_copy(state: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let directory = state.join("updates/handoff");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let target = directory.join("system");
    let temporary = directory.join(format!(".system-{}", std::process::id()));
    if let Err(error) = fs::remove_file(&temporary)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, &target)?;
    Ok(target)
}
