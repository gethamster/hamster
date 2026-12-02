//! Stage immutable installation-scoped launchers from an already authenticated selection.
use crate::native_profile::{self, Artifact, paths};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const MAX_LAUNCHER_BYTES: u64 = 128 * 1024 * 1024;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn executable(bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.starts_with(b"\x7fELF")
            || bytes.starts_with(b"\xcf\xfa\xed\xfe")
            || bytes.starts_with(b"\xfe\xed\xfa\xcf"),
        "managed System launcher must be a native executable"
    );
    Ok(())
}

fn current_uid() -> libc::uid_t {
    // SAFETY: geteuid reads the calling process identity and has no preconditions.
    unsafe { libc::geteuid() }
}

fn owned_file(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == current_uid()
            && metadata.mode() & 0o7077 == 0
            && metadata.mode() & 0o100 != 0
            && metadata.len() > 0
            && metadata.len() <= MAX_LAUNCHER_BYTES,
        "managed System launcher must be an owned private executable"
    );
    Ok(file)
}

fn checked_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == current_uid()
            && metadata.mode() & 0o022 == 0,
        "managed launcher directory must be owned and not writable by other users"
    );
    Ok(())
}

/// Remove group and other write from an update folder this user owns, so a folder an older
/// updater created under a group-writable umask passes `checked_directory`.
///
/// Only a real directory owned by the current user is touched; anything else is left for
/// `checked_directory` to refuse, so no folder that others own or replaced is ever trusted.
fn repair_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() && metadata.uid() == current_uid() && metadata.mode() & 0o022 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(metadata.mode() & 0o755))?;
    }
    Ok(())
}

/// Stage the helper selected by a signature-verified catalog without replacing a global CLI.
///
/// The caller must authenticate the selected catalog through the shared update engine before
/// invoking this function. The returned content-addressed path is safe to reuse after rollback.
///
/// # Errors
/// Returns an error if prepared provenance, executable contents, or destination ownership differs.
pub(super) fn stage_selected(state: &Path, catalog: &Value) -> Result<Option<PathBuf>> {
    let Some(value) = catalog["profile"]["artifacts"].get("system-helper") else {
        return Ok(None);
    };
    let artifact: Artifact = serde_json::from_value(value.clone())?;
    ensure!(
        super::model::hex(&artifact.sha256, 64),
        "invalid selected helper digest"
    );
    let state = paths::state(state, false)?;
    checked_directory(&state)?;
    let root = paths::under(&state, &format!("artifacts/{}", artifact.sha256))?;
    let receipt_path = paths::under(&root, "receipt.json")?;
    ensure!(
        fs::metadata(&receipt_path)?.len() <= 1024 * 1024,
        "helper receipt exceeds bound"
    );
    let receipt: Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    let expected = receipt["files"]["bin/system"]
        .as_str()
        .context("selected helper receipt omits System launcher")?
        .to_owned();
    ensure!(
        super::model::hex(&expected, 64),
        "invalid helper member digest"
    );
    native_profile::verify_prepared(&root, &artifact)?;
    let source = paths::under(&root, "bin/system")?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&source)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.len() > 0
            && metadata.len() <= MAX_LAUNCHER_BYTES
            && metadata.mode() & 0o111 != 0,
        "verified System launcher is missing or invalid"
    );
    let parent = paths::under(&state, &format!("updates/launchers/{}", artifact.sha256))?;
    for directory in [
        state.join("updates"),
        state.join("updates/launchers"),
        parent.clone(),
    ] {
        if directory.exists() {
            repair_directory(&directory)?;
            checked_directory(&directory)?;
        }
    }
    // Validate the destination before creating or adjusting any permissions.
    let target = paths::under(&parent, "system")?;
    if target.exists() {
        let mut existing = owned_file(&target)?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut existing)
            .take(MAX_LAUNCHER_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_LAUNCHER_BYTES && digest(&bytes) == expected,
            "managed System launcher changed; recovery required"
        );
        executable(&bytes)?;
        return Ok(Some(target));
    }
    paths::private_directory(&parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    let mut hash = Sha256::new();
    let mut header = Vec::new();
    let mut count = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        count = count
            .checked_add(size as u64)
            .context("launcher size overflow")?;
        ensure!(count <= MAX_LAUNCHER_BYTES, "launcher exceeds byte bound");
        if header.is_empty() {
            header.extend_from_slice(&buffer[..size.min(64)])
        }
        hash.update(&buffer[..size]);
        temporary.write_all(&buffer[..size])?;
    }
    ensure!(
        count == metadata.len() && format!("{:x}", hash.finalize()) == expected,
        "verified System launcher changed during staging"
    );
    executable(&header)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&target)
        .map_err(|error| error.error)?;
    fs::File::open(&parent)?.sync_all()?;
    Ok(Some(target))
}

/// Remove only unreferenced managed launcher directories after validating the full cache.
///
/// The transaction engine supplies every current, previous, pinned, and journal artifact digest.
/// # Errors
/// Holds cleanup without removing any entries when an unknown path or ownership is found.
pub(super) fn cleanup(state: &Path, retained: &BTreeSet<String>) -> Result<()> {
    ensure!(
        retained.iter().all(|id| super::model::hex(id, 64)),
        "invalid retained launcher digest"
    );
    let state = paths::state(state, false)?;
    checked_directory(&state)?;
    let root = paths::under(&state, "updates/launchers")?;
    if !root.exists() {
        return Ok(());
    }
    repair_directory(&state.join("updates"))?;
    checked_directory(&state.join("updates"))?;
    repair_directory(&root)?;
    checked_directory(&root)?;
    let mut obsolete = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid managed launcher name"))?;
        ensure!(
            super::model::hex(&name, 64),
            "unknown managed launcher entry; cleanup held"
        );
        let directory = paths::under(&root, &name)?;
        repair_directory(&directory)?;
        checked_directory(&directory)?;
        let entries = fs::read_dir(&directory)?.collect::<std::io::Result<Vec<_>>>()?;
        ensure!(
            entries.len() == 1 && entries[0].file_name() == "system",
            "unexpected managed launcher contents; cleanup held"
        );
        let executable = paths::under(&directory, "system")?;
        let file = owned_file(&executable)?;
        ensure!(
            file.metadata()?.nlink() == 1,
            "linked managed launcher is not eligible for cleanup"
        );
        if !retained.contains(&name) {
            obsolete.push((directory, executable));
        }
    }
    for (directory, executable) in obsolete {
        fs::remove_file(executable)?;
        fs::remove_dir(directory)?;
    }
    fs::File::open(&root)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
