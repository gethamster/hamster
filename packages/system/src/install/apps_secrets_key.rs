//! The key Studio encrypts app secrets with (Slack, project secrets, provider keys, Git
//! export tokens). The installer makes it once, on the first install or the first refresh
//! after this release, and keeps it: refresh, update and reinstall never replace an existing
//! key file. Studio reads it through `STUDIO_SECRETS_KEYS_FILE`. Losing it means people enter
//! their app secrets again, so it is backed up with the install's state.
use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(crate) const SETTING: &str = "STUDIO_SECRETS_KEYS_FILE";
const FILE: &str = "studio-secrets-keys";

/// The key file in `directory`, made with a new random key when it does not exist yet.
pub(crate) fn ensure(directory: &Path) -> Result<PathBuf> {
    let path = directory.join(FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && !metadata.file_type().is_symlink(),
                "the app secret key file must be a regular file"
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            return Ok(path);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("app secret key file unavailable"),
    }
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes[..]))
        .context("no random bytes for the app secret key")?;
    let line = format!(
        "install-1:{}\n",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    );
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .context("app secret key file cannot be created")?;
    file.write_all(line.as_bytes())?;
    file.sync_all()?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_made_once_and_then_kept() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = ensure(directory.path())?;
        let first = fs::read_to_string(&path)?;
        let (id, key) = first.trim().split_once(':').context("pair")?;
        assert_eq!(id, "install-1");
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(key)?.len(),
            32
        );
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        // A refresh or update keeps the existing key.
        assert_eq!(ensure(directory.path())?, path);
        assert_eq!(fs::read_to_string(&path)?, first);
        Ok(())
    }
}
