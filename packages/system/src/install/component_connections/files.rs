//! Bounded owner configuration I/O; service mounts retain their bootstrap modes.
use crate::{bootstrap::init::bridge, native_profile::paths};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

fn open(state: &Path, relative: &str, service_mount: bool) -> Result<(File, u32)> {
    let path = paths::under(state, relative)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .context("component configuration unavailable")?;
    let metadata = file.metadata()?;
    let mode = metadata.permissions().mode() & 0o777;
    let owner = fs::metadata(state)?.uid();
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.len() <= 1024 * 1024
            && metadata.uid() == owner
            && (unsafe { libc::geteuid() } == 0 || unsafe { libc::geteuid() } == owner),
        "component configuration must be a bounded owner regular file"
    );
    if service_mount && mode == 0o644 {
        // Bootstrap intentionally exports its hash-only bridge config and setup
        // token to a non-host container UID. Private owner directories protect it.
        for directory in [
            state,
            path.parent().context("configuration parent missing")?,
        ] {
            let metadata = fs::metadata(directory)?;
            ensure!(
                metadata.is_dir()
                    && metadata.uid() == owner
                    && metadata.permissions().mode() & 0o077 == 0,
                "service configuration requires private owner directories"
            );
        }
    } else {
        ensure!(
            mode == 0o600 || mode == 0o400,
            "component configuration must be private or an explicit bootstrap service mount"
        );
    }
    Ok((file, mode))
}
fn contents(mut file: File) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    (&mut file).take(1024 * 1024 + 1).read_to_end(&mut result)?;
    ensure!(
        result.len() <= 1024 * 1024,
        "component configuration exceeds size bound"
    );
    Ok(result)
}
pub(in crate::install) fn bytes(state: &Path, relative: &str) -> Result<Vec<u8>> {
    contents(open(state, relative, false)?.0)
}
pub(in crate::install) fn read(state: &Path, relative: &str) -> Result<Value> {
    serde_json::from_slice(&bytes(state, relative)?)
        .map_err(|_| anyhow::anyhow!("invalid private component configuration"))
}
pub(super) fn setup_token(state: &Path) -> Result<()> {
    // Preserve Client::new's content validation; only check the owner/path/mount boundary here.
    open(state, "config/delivery-admin-token", true)?;
    Ok(())
}
pub(super) fn bridge(state: &Path) -> Result<Value> {
    bridge::parse(&contents(open(state, "config/bridge.json", true)?.0)?)
}
pub(super) fn write_bridge(state: &Path, config: &Value) -> Result<()> {
    bridge::validate(config)?;
    let (file, mode) = open(state, "config/bridge.json", true)?;
    publish(
        state,
        "config/bridge.json",
        &serde_json::to_vec(config)?,
        mode,
        Some(contents(file)?),
    )
}
pub(super) fn optional(state: &Path, relative: &str) -> Result<Option<Value>> {
    let path = paths::under(state, relative)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    read(state, relative).map(Some)
}
pub(in crate::install) fn write(state: &Path, relative: &str, bytes: &[u8]) -> Result<()> {
    let path = paths::under(state, relative)?;
    let previous = if path.try_exists()? {
        Some(self::bytes(state, relative)?)
    } else {
        None
    };
    publish(state, relative, bytes, 0o600, previous)
}
fn publish(
    state: &Path,
    relative: &str,
    bytes: &[u8],
    mode: u32,
    previous: Option<Vec<u8>>,
) -> Result<()> {
    ensure!(
        bytes.len() <= 1024 * 1024,
        "component configuration exceeds size bound"
    );
    if previous.as_deref() == Some(bytes) {
        return Ok(());
    }
    let path = paths::under(state, relative)?;
    let parent = path
        .parent()
        .context("component configuration parent missing")?;
    paths::private_directory(parent)?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    stage.write_all(bytes)?;
    stage.as_file().sync_all()?;
    stage
        .persist(&path)
        .map_err(|_| anyhow::anyhow!("component configuration could not be retained"))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
pub(super) struct Lease(File);
impl Drop for Lease {
    fn drop(&mut self) {
        // Closing only this descriptor leaves a forked pre-exec child holding
        // the same lock. Intentional children must not own this critical section.
        let _ = FileExt::unlock(&self.0);
    }
}
pub(super) fn lock(state: &Path, create: bool) -> Result<Option<Lease>> {
    let relative = "config/component-connections.lock";
    let path = paths::under(state, relative)?;
    if !create && !path.try_exists()? {
        return Ok(None);
    }
    if path.try_exists()? {
        bytes(state, relative)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if create {
        file.try_lock_exclusive()?;
    } else {
        FileExt::try_lock_shared(&file)?;
    }
    Ok(Some(Lease(file)))
}

#[cfg(test)]
#[path = "lock_tests.rs"]
mod lock_tests;
