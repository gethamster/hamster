use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

const ORIGIN: &str = "https://telemetry.tryhamster.dev";

pub(super) struct Settings {
    pub(super) state: Option<PathBuf>,
    pub(super) managed_key: Option<PathBuf>,
    pub(super) origin: String,
    pub(super) operator_enabled: bool,
}

#[derive(PartialEq)]
pub(super) struct Preference {
    pub(super) enabled: bool,
    pub(super) modified: Option<SystemTime>,
}

impl Settings {
    pub(super) fn from_env() -> Result<Option<Self>> {
        let path = |name| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let state = path("SYSTEM_PLATFORM_TELEMETRY_STATE_DIR");
        let managed_key = path("SYSTEM_PLATFORM_TELEMETRY_KEY_FILE");
        if state.is_none() && managed_key.is_none() {
            return Ok(None);
        }
        ensure!(
            state
                .iter()
                .chain(&managed_key)
                .all(|value| value.is_absolute()),
            "platform telemetry paths must be absolute"
        );
        let operator_enabled = match std::env::var("SYSTEM_PLATFORM_TELEMETRY_ENABLED").as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("1") => true,
            Ok("0") => false,
            _ => anyhow::bail!("invalid platform telemetry setting"),
        };
        let origin =
            std::env::var("SYSTEM_PLATFORM_TELEMETRY_ORIGIN").unwrap_or_else(|_| ORIGIN.into());
        let url = url::Url::parse(&origin).context("invalid platform telemetry origin")?;
        ensure!(
            (url.scheme() == "https"
                || (url.scheme() == "http"
                    && url
                        .host_str()
                        .is_some_and(|host| host == "127.0.0.1" || host == "[::1]")))
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "invalid platform telemetry origin"
        );
        Ok(Some(Self {
            state,
            managed_key,
            origin: origin.trim_end_matches('/').to_owned(),
            operator_enabled,
        }))
    }

    pub(super) fn preference(&self) -> Result<Preference> {
        let Some(state) = &self.state else {
            return Ok(Preference {
                enabled: self.operator_enabled,
                modified: None,
            });
        };
        let path = state.join("reporting");
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Preference {
                    enabled: self.operator_enabled,
                    modified: None,
                });
            }
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= 4,
            "invalid platform telemetry preference"
        );
        let mut value = String::new();
        file.take(5).read_to_string(&mut value)?;
        let enabled = match value.trim() {
            "yes" => self.operator_enabled,
            "no" => false,
            _ => anyhow::bail!("invalid platform telemetry preference"),
        };
        Ok(Preference {
            enabled,
            modified: Some(metadata.modified()?),
        })
    }

    pub(super) fn key(&self) -> Result<Option<String>> {
        if let Some(path) = &self.managed_key {
            return key_file(path, true);
        }
        let state = self
            .state
            .as_ref()
            .context("platform telemetry state missing")?;
        std::fs::create_dir_all(state)?;
        let path = state.join("write-key");
        if let Some(key) = key_file(&path, false)? {
            return Ok(Some(key));
        }
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("could not generate platform telemetry key"))?;
        let key = URL_SAFE_NO_PAD.encode(bytes);
        let mut temporary = tempfile::NamedTempFile::new_in(state)?;
        temporary.write_all(key.as_bytes())?;
        temporary.as_file().sync_all()?;
        temporary.persist_noclobber(&path)?;
        std::fs::File::open(state)?.sync_all()?;
        Ok(Some(key))
    }
}

fn key_file(path: &Path, managed: bool) -> Result<Option<String>> {
    let mut options = std::fs::OpenOptions::new();
    let flags = libc::O_NONBLOCK | if managed { 0 } else { libc::O_NOFOLLOW };
    options.read(true).custom_flags(flags);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    // A Kubernetes Secret projection uses a symlink to a group-readable target.
    let forbidden = if managed { 0o037 } else { 0o077 };
    ensure!(
        metadata.is_file()
            && metadata.len() <= 64
            && metadata.permissions().mode() & forbidden == 0,
        "invalid platform telemetry key file"
    );
    let mut token = String::new();
    file.take(65).read_to_string(&mut token)?;
    let token = token.trim();
    ensure!(
        URL_SAFE_NO_PAD
            .decode(token)
            .is_ok_and(|bytes| bytes.len() == 32),
        "invalid platform telemetry key"
    );
    Ok(Some(token.to_owned()))
}
