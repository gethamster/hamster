#[cfg(test)]
use anyhow::bail;
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};
#[cfg(test)]
use std::{
    path::Component,
    process::{Command, Stdio},
};

pub fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    Ok(())
}
pub fn verify(path: &Path, expected: &serde_json::Value) -> Result<()> {
    ensure!(
        !fs::symlink_metadata(path)?.file_type().is_symlink(),
        "distribution archive cannot be a symlink"
    );
    let mut file = File::open(path)?;
    ensure!(
        file.metadata()?.len()
            == expected["bytes"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("missing archive byte length"))?,
        "archive size does not match manifest: {}",
        path.display()
    );
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    ensure!(
        format!("{:x}", digest.finalize()) == expected["sha256"].as_str().unwrap_or(""),
        "archive checksum does not match manifest: {}",
        path.display()
    );
    Ok(())
}
#[cfg(test)]
pub fn extract(path: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| anyhow::anyhow!("archive destination has no parent"))?;
    let staging = tempfile::tempdir_in(parent)?;
    let mut child = Command::new("gzip")
        .arg("-dc")
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("cannot read decompressed archive"))?;
    let result = extract_tar(stdout, staging.path());
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "cannot decompress distribution archive");
    if destination.exists() {
        verify_existing(staging.path(), destination)?;
    } else {
        fs::rename(staging.path(), destination)?;
    }
    Ok(())
}
#[cfg(test)]
pub fn extract_tar(reader: impl Read, destination: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries()? {
        let mut entry = entry?;
        // Git archives carry commit provenance in a PAX global metadata record.
        if entry.header().entry_type().is_pax_global_extensions() {
            continue;
        }
        let path = entry.path()?.into_owned();
        ensure!(
            !path.as_os_str().is_empty()
                && path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
            "unsafe archive path"
        );
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            bail!("distribution archives cannot contain links or special files");
        }
        ensure!(
            entry.unpack_in(destination)?,
            "archive path escapes installation"
        );
    }
    Ok(())
}

#[cfg(test)]
fn verify_existing(expected: &Path, installed: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(installed)?;
    ensure!(
        !metadata.file_type().is_symlink(),
        "installed application path cannot be a symlink"
    );
    if expected.is_dir() {
        ensure!(metadata.is_dir(), "installed resource is not a directory");
        for entry in fs::read_dir(expected)? {
            let entry = entry?;
            verify_existing(&entry.path(), &installed.join(entry.file_name()))?;
        }
    } else {
        ensure!(
            metadata.is_file() && metadata.len() == expected.metadata()?.len(),
            "installed application differs from verified archive"
        );
        fn digest(path: &Path) -> Result<Vec<u8>> {
            let mut file = File::open(path)?;
            let mut digest = Sha256::new();
            let mut buffer = [0u8; 65536];
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
            }
            Ok(digest.finalize().to_vec())
        }
        ensure!(
            digest(expected)? == digest(installed)?,
            "installed application differs from verified archive"
        );
    }
    Ok(())
}
pub fn private_directory(path: &Path) -> Result<()> {
    if path.exists() {
        ensure!(
            !fs::symlink_metadata(path)?.file_type().is_symlink() && path.is_dir(),
            "installation resource directory cannot be a symlink or file"
        );
    } else {
        fs::create_dir(path)?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
