//! Private, crash-durable update receipts and the shared host maintenance lease.
use super::model::{ArtifactPin, ReleaseManifest};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Applied {
    pub schema_version: u32,
    pub release_id: String,
    pub system_version: String,
    pub generation: u64,
    pub catalog_sha256: String,
    pub artifacts: BTreeMap<String, ArtifactPin>,
    pub backward_compatible: bool,
    #[serde(default)]
    pub authored_owner_revision: Option<String>,
    #[serde(default)]
    pub store_schemas: BTreeMap<String, u64>,
    pub catalog: Value,
    #[serde(default)]
    pub track: Option<crate::release_tracks::Track>,
    #[serde(default)]
    pub manifest_digest: Option<String>,
    #[serde(default)]
    pub feature_flags: BTreeMap<String, bool>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrackObservation {
    pub generation: u64,
    pub digest: String,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub schema_version: u32,
    #[serde(default)]
    pub highest_generation: u64,
    #[serde(default)]
    pub current: Option<Applied>,
    #[serde(default)]
    pub previous: Option<Applied>,
    #[serde(default)]
    pub pins: BTreeMap<String, String>,
    #[serde(default)]
    pub track: Option<crate::release_tracks::Track>,
    #[serde(default)]
    pub track_observations: BTreeMap<crate::release_tracks::Track, TrackObservation>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    pub schema_version: u32,
    pub operation_id: String,
    pub phase: String,
    pub services: Vec<String>,
    pub before: Selection,
    pub proposed: Applied,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<Migration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_observation: Option<TrackObservation>,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Migration {
    pub manifest_digest: String,
    pub retired_services: std::collections::BTreeSet<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HeldRelease {
    pub catalog_sha256: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Quiesced {
    pub schema_version: u32,
    pub operation_id: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PendingResume {
    pub schema_version: u32,
    pub operation_id: String,
    pub generation: u64,
}

pub struct State {
    pub root: PathBuf,
}
impl State {
    pub fn new(state: &Path) -> Result<Self> {
        let exists = state.exists();
        let directory = crate::native_profile::paths::state(state, !exists)?;
        if !exists {
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o750))?;
        }
        let root = directory.join("updates");
        crate::native_profile::paths::under(state, "updates")?;
        fs::create_dir_all(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755))?;
        Ok(Self { root })
    }
    pub fn path(&self, name: &str) -> Result<PathBuf> {
        crate::native_profile::paths::under(&self.root, name)
    }
    pub fn read<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = self.path(name)?;
        match fs::symlink_metadata(&path) {
            Ok(m) => {
                ensure!(
                    m.is_file() && m.len() <= 16 * 1024 * 1024,
                    "invalid private update record"
                );
                Ok(Some(
                    serde_json::from_slice(&fs::read(path)?)
                        .context("invalid private update record")?,
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub fn selection(&self) -> Result<Selection> {
        let s = self
            .read::<Selection>("selection.json")?
            .unwrap_or(Selection {
                schema_version: 1,
                ..Selection::default()
            });
        ensure!(s.schema_version == 1, "unsupported update selection");
        Ok(s)
    }
    pub fn write<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        let path = self.path(name)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(&mut temp, value)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
    pub fn remove(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.path(name)?) {
            Ok(()) => File::open(&self.root)?.sync_all()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}
pub struct MaintenanceLease(File);
/// How long a person's command waits for the lease. The background update poll holds it
/// for each check (tens of seconds, every minute), so a command that gave up at once
/// was refused about half the time while nothing was wrong.
const LEASE_PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 90 });
const LEASE_RETRY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 250 });
impl MaintenanceLease {
    /// The lease for a person's command: it waits a bounded time for a running check.
    pub fn acquire(state_dir: &Path) -> Result<Self> {
        Self::acquire_within(state_dir, LEASE_PATIENCE)
    }
    /// The lease for the background poll: a busy lease means another operation runs
    /// now, and the next poll tries again.
    pub fn try_acquire(state_dir: &Path) -> Result<Self> {
        Self::acquire_within(state_dir, Duration::ZERO)
    }
    fn acquire_within(state_dir: &Path, patience: Duration) -> Result<Self> {
        crate::native_profile::paths::state(state_dir, false)?;
        let path = crate::native_profile::paths::under(state_dir, ".maintenance.lock")?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        let deadline = Instant::now() + patience;
        let mut told = false;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => return Ok(Self(file)),
                Err(_) if Instant::now() + LEASE_RETRY < deadline => {
                    if !told {
                        eprintln!("System is waiting for another update operation to finish.");
                        told = true;
                    }
                    std::thread::sleep(LEASE_RETRY);
                }
                Err(error) => {
                    return Err(error).context("another host maintenance operation is active");
                }
            }
        }
    }
}
impl Drop for MaintenanceLease {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}
impl Applied {
    pub fn from_release(release: &ReleaseManifest, catalog: Value) -> Self {
        Self {
            schema_version: 1,
            release_id: release.release_id.clone(),
            system_version: release.system_version.clone(),
            generation: release.generation,
            catalog_sha256: release.catalog.sha256.clone(),
            artifacts: release.artifacts.clone(),
            backward_compatible: release.compatibility.backward_compatible,
            authored_owner_revision: release.compatibility.authored_owner_revision.clone(),
            store_schemas: BTreeMap::new(),
            catalog,
            track: None,
            manifest_digest: None,
            feature_flags: BTreeMap::new(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receipts_survive_reopen_and_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().expect("dir");
        let canonical = t.path().canonicalize().expect("canonical");
        let s = State::new(&canonical).expect("state");
        s.write(
            "selection.json",
            &Selection {
                schema_version: 1,
                ..Selection::default()
            },
        )
        .expect("write");
        assert_eq!(
            State::new(&canonical)
                .expect("reopen")
                .selection()
                .expect("read")
                .schema_version,
            1
        );
        assert_eq!(
            fs::metadata(s.path("selection.json").expect("path"))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(s.path("../secret").is_err());
    }
    #[test]
    fn maintenance_is_exclusive_and_not_age_based() {
        let t = tempfile::tempdir().expect("dir");
        let canonical = t.path().canonicalize().expect("canonical");
        let a = MaintenanceLease::acquire(&canonical).expect("first");
        assert!(MaintenanceLease::acquire(&canonical).is_err());
        assert!(MaintenanceLease::try_acquire(&canonical).is_err());
        drop(a);
        assert!(MaintenanceLease::acquire(&canonical).is_ok());
    }
    #[test]
    fn a_command_waits_for_a_running_check_but_the_poll_does_not() {
        let t = tempfile::tempdir().expect("dir");
        let canonical = t.path().canonicalize().expect("canonical");
        let check = MaintenanceLease::try_acquire(&canonical).expect("poll");
        let released = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(check);
        });
        let started = Instant::now();
        assert!(MaintenanceLease::try_acquire(&canonical).is_err());
        assert!(started.elapsed() < Duration::from_millis(100));
        let command = MaintenanceLease::acquire(&canonical).expect("waits for the check");
        assert!(started.elapsed() >= Duration::from_millis(150));
        released.join().expect("released");
        drop(command);
    }
}
