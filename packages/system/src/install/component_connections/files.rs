//! Bounded private configuration I/O; status never creates files.
use crate::native_profile::paths;
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(in crate::install) fn bytes(state: &Path, relative: &str) -> Result<Vec<u8>> {
    let path = paths::under(state, relative)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .context("private component configuration unavailable")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.permissions().mode() & 0o077 == 0
            && metadata.nlink() == 1
            && metadata.len() <= 1024 * 1024,
        "component configuration must be a private bounded regular file"
    );
    let mut result = Vec::new();
    (&mut file).take(1024 * 1024 + 1).read_to_end(&mut result)?;
    ensure!(
        result.len() <= 1024 * 1024,
        "component configuration exceeds size bound"
    );
    Ok(result)
}
pub(in crate::install) fn read(state: &Path, relative: &str) -> Result<Value> {
    serde_json::from_slice(&bytes(state, relative)?)
        .map_err(|_| anyhow::anyhow!("invalid private component configuration"))
}
pub(super) fn optional(state: &Path, relative: &str) -> Result<Option<Value>> {
    let path = paths::under(state, relative)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    read(state, relative).map(Some)
}
pub(in crate::install) fn write(state: &Path, relative: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() <= 1024 * 1024,
        "component configuration exceeds size bound"
    );
    let path = paths::under(state, relative)?;
    if path.try_exists()? {
        let previous = self::bytes(state, relative)?;
        if previous == bytes {
            return Ok(());
        }
    }
    let parent = path
        .parent()
        .context("component configuration parent missing")?;
    paths::private_directory(parent)?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    stage.write_all(bytes)?;
    stage.as_file().sync_all()?;
    stage
        .persist(&path)
        .map_err(|_| anyhow::anyhow!("component configuration could not be retained"))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
pub(super) fn lock(state: &Path, create: bool) -> Result<Option<File>> {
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
    Ok(Some(file))
}
