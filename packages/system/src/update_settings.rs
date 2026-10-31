//! Bounded Settings requests consumed by the existing installation updater.
use anyhow::{Context, Result, ensure};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions, OpenOptionsExt},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io::Read, os::unix::fs::PermissionsExt, path::Path};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub enabled: bool,
    /// Minute of the day in UTC. A fixed zone avoids DST duplicate installations.
    pub minute_utc: u16,
}
impl Schedule {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.minute_utc < 1440,
            "nightly time must be a valid UTC time"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Check {},
    Install {
        release_id: String,
        catalog_sha256: String,
    },
    Schedule {
        schedule: Schedule,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: Uuid,
    pub action: Action,
}
impl Request {
    pub fn validate(&self) -> Result<()> {
        match &self.action {
            Action::Schedule { schedule } => schedule.validate(),
            Action::Install {
                release_id,
                catalog_sha256,
            } => {
                ensure!(
                    catalog_sha256.len() == 64
                        && catalog_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid catalog digest"
                );
                ensure!(
                    !release_id.is_empty()
                        && release_id.len() <= 128
                        && release_id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
                    "invalid release identity"
                );
                Ok(())
            }
            Action::Check {} => Ok(()),
        }
    }
}
/// A directory capability confines updater replies to already service-writable data.
/// Requests never supply a filesystem path, command, trust key, or download location.
pub fn inbox(state: &Path) -> Result<Dir> {
    let data = state.join("data");
    ensure!(
        std::fs::symlink_metadata(&data)?.is_dir(),
        "installation data directory is unavailable"
    );
    let data = Dir::open_ambient_dir(data, ambient_authority())?;
    data.create_dir_all("system-update")?;
    Ok(data.open_dir("system-update")?)
}
pub fn read<T: serde::de::DeserializeOwned>(dir: &Dir, name: &str) -> Result<Option<T>> {
    let file = match dir.open_with(
        name,
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW),
    ) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= 65536,
        "invalid updater Settings record"
    );
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 65536,
        "updater Settings record exceeds size limit"
    );
    Ok(Some(
        serde_json::from_slice(&bytes).context("invalid updater Settings record")?,
    ))
}
pub fn write(dir: &Dir, name: &str, value: &impl Serialize, exclusive: bool) -> Result<()> {
    let temporary = format!(".{}.json", Uuid::new_v4());
    let result = (|| -> Result<()> {
        let mut file = dir
            .open_with(&temporary, OpenOptions::new().write(true).create_new(true))?
            .into_std();
        file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        serde_json::to_writer(&mut file, value)?;
        file.sync_all()?;
        if exclusive {
            dir.hard_link(&temporary, dir, name)?;
        } else {
            dir.rename(&temporary, dir, name)?;
        }
        // Capability directory handles may be O_PATH on Linux; fsync needs a readable handle.
        dir.open(".")?.into_std().sync_all()?;
        Ok(())
    })();
    let _ = dir.remove_file(temporary);
    result
}
/// Only this public projection is shown by Studio; private catalogs stay in updater state.
#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct Status {
    pub request_id: Option<Uuid>,
    pub phase: String,
    pub error: Option<String>,
    pub installed: Option<Value>,
    pub available: Option<Value>,
    pub schedule: Schedule,
    pub services: Vec<String>,
    pub updated_at: i64,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inbox_is_bounded_exclusive_and_cannot_escape_data() -> Result<()> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir(temp.path().join("data"))?;
        let dir = inbox(temp.path())?;
        let request = Request {
            id: Uuid::new_v4(),
            action: Action::Check {},
        };
        write(&dir, "request.json", &request, true)?;
        assert!(write(&dir, "request.json", &request, true).is_err());
        assert_eq!(
            read::<Request>(&dir, "request.json")?.expect("request").id,
            request.id
        );
        let fifo = temp.path().join("data/system-update/pipe.json");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()?
                .success()
        );
        assert!(read::<Value>(&dir, "pipe.json").is_err());
        dir.write("large.json", vec![b' '; 65537])?;
        assert!(read::<Value>(&dir, "large.json").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                temp.path().join("outside"),
                temp.path().join("data/system-update/escape.json"),
            )?;
            assert!(read::<Value>(&dir, "escape.json").is_err());
            let _ = write(
                &dir,
                "escape.json",
                &serde_json::json!({"safe": true}),
                false,
            );
            assert!(!temp.path().join("outside").exists());
        }
        assert!(
            serde_json::from_value::<Request>(
                serde_json::json!({"id":request.id,"action":"check","command":"evil"})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<Action>(
                serde_json::json!({"action":"check","command":"evil"})
            )
            .is_err()
        );
        assert!(
            Schedule {
                enabled: true,
                minute_utc: 1440
            }
            .validate()
            .is_err()
        );
        Ok(())
    }
}
