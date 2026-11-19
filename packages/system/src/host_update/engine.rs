//! Transactional application and maintenance acknowledgement.
use super::{
    plan::{self, Request},
    source::{self, Storage},
    stage::{self, Resolved},
    state::{Applied, Journal, MaintenanceLease, PendingResume, Quiesced, Selection, State},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub trait Host {
    /// Native artifact platform served by this lifecycle adapter.
    fn platform(&self) -> &str {
        "linux-x86_64"
    }
    fn release_target(&self) -> String {
        format!("local-{}", self.platform())
    }

    fn installed(&self) -> Result<Value>;
    fn health(&self) -> Result<Value>;
    fn apply(&self, catalog: &Path, services: &[String]) -> Result<Value>;
    fn transition(
        &self,
        catalog: &Path,
        services: &[String],
        previous: &Value,
        retired: &std::collections::BTreeSet<String>,
        controller_changed: bool,
    ) -> Result<Value> {
        let _ = (previous, controller_changed);
        ensure!(
            retired.is_empty(),
            "host does not support explicit service retirement"
        );
        self.apply(catalog, services)
    }
    /// Why this installation cannot take the signed catalog yet, if anything.
    /// Checked before anything is downloaded or stopped; `services` are the ones the
    /// update would restart.
    fn hold(&self, _catalog: &Value, _services: &[String]) -> Result<Option<Hold>> {
        Ok(None)
    }
    fn quiesce(&self) -> Result<()>;
    fn resume(&self) -> Result<Value>;
    fn cleanup(&self, _retained: &std::collections::BTreeSet<String>) -> Result<()> {
        Ok(())
    }
    /// Activate a verified controller without changing any application service.
    fn install_reader(&self, _launcher: &Path, _digest: &str) -> Result<()> {
        anyhow::bail!("host does not support independent reader installation")
    }
}
/// A user-facing reason an update cannot proceed now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Clears on its own; the update proceeds on a later attempt.
    Wait(String),
    /// Needs action before the update can proceed.
    Block(String),
}
impl std::fmt::Display for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wait(reason) | Self::Block(reason) => f.write_str(reason),
        }
    }
}
impl std::error::Error for Hold {}
pub struct NativeHost {
    pub config_path: PathBuf,
}
impl Host for NativeHost {
    fn install_reader(&self, launcher: &Path, _digest: &str) -> Result<()> {
        crate::native_host::install_reader(&self.config_path, launcher)
    }
    fn installed(&self) -> Result<Value> {
        crate::native_host::installed_catalog(&self.config_path)
    }
    fn health(&self) -> Result<Value> {
        crate::native_host::health(&self.config_path, &[])
    }
    fn apply(&self, catalog: &Path, services: &[String]) -> Result<Value> {
        crate::native_host::apply_catalog(&self.config_path, catalog, services)
    }
    fn transition(
        &self,
        catalog: &Path,
        services: &[String],
        previous: &Value,
        retired: &std::collections::BTreeSet<String>,
        controller_changed: bool,
    ) -> Result<Value> {
        crate::native_host::transition_catalog(
            &self.config_path,
            catalog,
            services,
            previous,
            retired,
            controller_changed,
        )
    }
    fn quiesce(&self) -> Result<()> {
        crate::native_host::quiesce(&self.config_path)?;
        Ok(())
    }
    fn resume(&self) -> Result<Value> {
        crate::native_host::resume(&self.config_path)
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    pub operation_id: String,
    pub action: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Desired {
    pub schema_version: u32,
    pub generation: u64,
    pub channel: String,
    #[serde(default)]
    pub track: Option<crate::release_tracks::Track>,
    pub paused: bool,
    #[serde(default)]
    pub pins: BTreeMap<String, String>,
    #[serde(default)]
    pub desired_image: Option<String>,
    #[serde(default)]
    pub operation_id: Option<String>,
    #[serde(default)]
    pub maintenance: Option<Maintenance>,
    #[serde(default)]
    pub candidate_digest: Option<String>,
}
impl Desired {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1
                && self.generation > 0
                && (matches!(self.channel.as_str(), "stable" | "candidate")
                    || self.channel.parse::<crate::release_tracks::Track>().is_ok()),
            "unsupported desired host state"
        );
        ensure!(
            self.pins.len() <= 64
                && self
                    .pins
                    .iter()
                    .all(|(k, v)| super::model::identifier(k) && super::model::identifier(v)),
            "invalid desired component pins"
        );
        ensure!(
            self.operation_id
                .as_ref()
                .is_none_or(|v| super::model::identifier(v)),
            "invalid desired operation"
        );
        ensure!(
            self.candidate_digest
                .as_ref()
                .is_none_or(|digest| super::model::hex(digest, 64)),
            "invalid qualification snapshot digest"
        );
        if let Some(m) = &self.maintenance {
            ensure!(
                super::model::identifier(&m.operation_id)
                    && matches!(m.action.as_str(), "quiesce" | "resume"),
                "unsupported host maintenance request"
            );
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Acknowledgement {
    pub generation: u64,
    #[serde(default)]
    pub operation_id: Option<String>,
}
/// Paths and optional fleet identity shared by every native updater.
#[derive(Clone, Debug)]
pub struct UpdateConfig {
    pub settings_updates_enabled: bool,
    pub general_release_only: bool,
    pub state_dir: PathBuf,
    pub release_dir: PathBuf,
    pub catalog_path: PathBuf,
    pub trusted_public_key: PathBuf,
    pub update_manifest_uri: String,
    pub tenant_id: String,
    pub installation_id: String,
    pub status_bucket: String,
}
impl From<&crate::native_host::Config> for UpdateConfig {
    fn from(config: &crate::native_host::Config) -> Self {
        Self {
            settings_updates_enabled: config.settings_updates_enabled,
            general_release_only: config.general_release_only,
            state_dir: config.state_dir.clone(),
            release_dir: config.release_dir.clone(),
            catalog_path: config.catalog_path.clone(),
            trusted_public_key: config.trusted_public_key.clone(),
            update_manifest_uri: config.update_manifest_uri.clone(),
            tenant_id: config.tenant_id.clone(),
            installation_id: config.installation_id.clone(),
            status_bucket: config.status_bucket.clone(),
        }
    }
}
impl From<&UpdateConfig> for UpdateConfig {
    fn from(config: &UpdateConfig) -> Self {
        config.clone()
    }
}
pub struct Engine<'a> {
    pub config: UpdateConfig,
    pub state: State,
    pub source: &'a dyn Storage,
    pub host: &'a dyn Host,
    pub pem: String,
}
impl<'a> Engine<'a> {
    pub fn new(
        config: impl Into<UpdateConfig>,
        source: &'a dyn Storage,
        host: &'a dyn Host,
    ) -> Result<Self> {
        let config = config.into();
        super::model::platform_parts(host.platform())?;
        let state = State::new(&config.state_dir)?;
        let metadata = fs::symlink_metadata(&config.trusted_public_key)?;
        ensure!(
            metadata.is_file() && metadata.len() <= 16384,
            "invalid baked trust key file"
        );
        let pem = fs::read_to_string(&config.trusted_public_key)?;
        Ok(Self {
            config,
            state,
            source,
            host,
            pem,
        })
    }
    pub(super) fn checked_platform(&self, release: Resolved) -> Result<Resolved> {
        ensure!(
            release.release.platform == self.host.platform(),
            "signed release platform differs from this installation"
        );
        Ok(release)
    }
    pub fn status(&self) -> Result<Value> {
        let selection = self.state.selection()?;
        Ok(
            json!({"track":selection.track.unwrap_or_default(),"manifest_digest":selection.current.as_ref().and_then(|c|c.manifest_digest.as_ref()),"feature_flags":selection.current.as_ref().map(|c| &c.feature_flags).cloned().unwrap_or_default(),"current":selection.current.as_ref().map(|c|json!({"release_id":c.release_id,"system_version":c.system_version,"catalog_sha256":c.catalog_sha256,"manifest_digest":c.manifest_digest,"feature_flags":c.feature_flags,"track":c.track,"artifacts":c.artifacts.iter().map(|(id,p)|(id,p.version.clone())).collect::<BTreeMap<_,_>>()})),"reader":self.reader_status()?,"pins":selection.pins,"health":self.host.health()?,"recovery_required":self.state.path("journal.json")?.exists() || self.state.path("reader-journal.json")?.exists(),"quiesced":self.state.path("quiesced.json")?.exists()}),
        )
    }
    pub fn pin(&self, id: &str, release: Option<&str>) -> Result<Value> {
        self.require_unrestricted_update()?;
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.require_no_pending_resume()?;
        ensure!(super::model::identifier(id), "invalid component identity");
        let mut selection = self.initialise()?;
        ensure!(
            selection.track.is_none() || release.is_none(),
            "component overrides are unavailable for release tracks; unpin existing components before migration"
        );
        ensure!(
            selection
                .current
                .as_ref()
                .is_some_and(|c| c.artifacts.contains_key(id)),
            "component is not installed"
        );
        if let Some(release) = release {
            let verified = self.resolve_release(release)?;
            ensure!(
                verified.release.artifacts.contains_key(id),
                "pinned release omits selected artifact"
            );
            selection.pins.insert(id.into(), release.into());
        } else {
            selection.pins.remove(id);
        }
        self.state.write("selection.json", &selection)?;
        Ok(json!({"pins":selection.pins}))
    }
}
mod control;
mod reader;
mod retirement;
#[cfg(test)]
mod tests;
mod tracks;
mod transactions;
