use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

pub(super) fn directory(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    while !existing.exists() {
        missing.push(
            existing
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("invalid cloud state path"))?
                .to_owned(),
        );
        existing = existing
            .parent()
            .ok_or_else(|| anyhow::anyhow!("invalid cloud state path"))?;
    }
    let mut resolved = existing.canonicalize()?;
    for part in missing.iter().rev() {
        resolved.push(part);
    }
    let mut normalized = PathBuf::new();
    for part in resolved.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            part => normalized.push(part.as_os_str()),
        }
    }
    let checkout = Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    ensure!(
        !normalized.starts_with(checkout),
        "cloud state must be outside the checkout"
    );
    if absolute.exists() {
        ensure!(
            !fs::symlink_metadata(&absolute)?.file_type().is_symlink(),
            "cloud state cannot be a symlink"
        );
    }
    fs::create_dir_all(&normalized)?;
    fs::set_permissions(&normalized, fs::Permissions::from_mode(0o700))?;
    let state = normalized.join("cloud");
    if state.exists() {
        ensure!(
            !fs::symlink_metadata(&state)?.file_type().is_symlink() && state.is_dir(),
            "cloud receipt directory must be a real directory"
        );
    }
    fs::create_dir_all(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    Ok(state)
}
pub(super) fn lease(state: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(state.join("operation.lock"))?)
}
pub(super) fn read_receipt(path: &Path) -> Result<Value> {
    let value = read_json(path)?;
    ensure!(
        value["schemaVersion"] == 1 && value["profile"] == "cloud",
        "invalid cloud installation receipt"
    );
    Ok(value)
}
pub(super) fn write_receipt(path: &Path, value: &Value) -> Result<()> {
    ensure!(
        !fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()),
        "cloud receipt cannot be a symlink"
    );
    let mut file = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("cloud receipt parent missing"))?,
    )?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(super) fn read_json(path: &Path) -> Result<Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| anyhow::anyhow!("cannot open private cloud configuration"))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.permissions().mode() & 0o7777 == 0o600
            && metadata.len() <= 1024 * 1024,
        "cloud configuration must be a bounded regular 0600 file"
    );
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "cloud configuration exceeded size limit"
    );
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid private cloud configuration JSON"))
}
