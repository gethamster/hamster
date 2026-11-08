use super::source::MetadataStorage;
use crate::{native_host::Config, native_profile::paths::under};
use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown},
    path::Path,
    time::Duration,
};

const KEY_NAME: &str = "platform-telemetry-write-key";
const KEY_LENGTH: u64 = 43;

pub(super) fn sync(config: &Config, source: &MetadataStorage) -> Result<()> {
    let object = format!("{}{KEY_NAME}", config.status_prefix);
    let Some(key) = source.fetch_small(
        &config.status_bucket,
        &object,
        KEY_LENGTH,
        Duration::from_secs(3),
    )?
    else {
        return Ok(());
    };
    materialize(&config.state_dir, &key)
}

fn materialize(state: &Path, key: &[u8]) -> Result<()> {
    ensure!(
        key.len() as u64 == KEY_LENGTH
            && URL_SAFE_NO_PAD
                .decode(key)
                .is_ok_and(|decoded| decoded.len() == 32),
        "invalid platform telemetry key"
    );
    let config = under(state, "config")?;
    let owner = config.metadata()?;
    // Bootstrap gives config to the non-root System service identity.
    ensure!(
        owner.is_dir() && owner.uid() != 0 && owner.mode() & 0o077 == 0,
        "invalid platform telemetry key directory"
    );
    let path = config.join(KEY_NAME);
    let existing = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path);
    match existing {
        Ok(file) => {
            let metadata = file.metadata()?;
            ensure!(
                metadata.is_file()
                    && metadata.uid() == owner.uid()
                    && metadata.gid() == owner.gid()
                    && metadata.mode() & 0o777 == 0o600
                    && metadata.len() == KEY_LENGTH,
                "invalid installed platform telemetry key"
            );
            let mut saved = Vec::new();
            file.take(KEY_LENGTH + 1).read_to_end(&mut saved)?;
            ensure!(saved == key, "installed platform telemetry key differs");
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Stage under the verified updater directory, whose entries only root can replace.
    let staging = under(state, "updates")?;
    let mut temporary = tempfile::NamedTempFile::new_in(staging)?;
    temporary.write_all(key)?;
    fchown(temporary.as_file(), Some(owner.uid()), Some(owner.gid()))?;
    temporary
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&path)
        .map_err(|error| error.error)?;
    File::open(config)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn platform_key_is_private_and_existing_keys_and_symlinks_are_preserved() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let state = temporary.path().canonicalize()?;
        let config = state.join("config");
        fs::create_dir(&config)?;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o700))?;
        if config.metadata()?.uid() == 0 {
            std::os::unix::fs::chown(&config, Some(10001), Some(10001))?;
        }
        let owner = config.metadata()?;
        fs::create_dir(state.join("updates"))?;
        let first = URL_SAFE_NO_PAD.encode([1; 32]);
        let changed = URL_SAFE_NO_PAD.encode([2; 32]);
        let path = config.join(KEY_NAME);
        assert!(materialize(&state, b"malformed").is_err());
        assert!(!path.exists());
        materialize(&state, first.as_bytes())?;
        let installed = path.metadata()?;
        assert_eq!(installed.mode() & 0o777, 0o600);
        assert_eq!(
            (installed.uid(), installed.gid()),
            (owner.uid(), owner.gid())
        );
        materialize(&state, first.as_bytes())?;
        assert!(materialize(&state, changed.as_bytes()).is_err());
        assert_eq!(fs::read(&path)?, first.as_bytes());

        let other = config.join("other");
        fs::rename(&path, &other)?;
        symlink(&other, &path)?;
        assert!(materialize(&state, changed.as_bytes()).is_err());
        assert_eq!(fs::read(&other)?, first.as_bytes());
        Ok(())
    }
}
