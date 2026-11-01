use super::*;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    #[serde(default)]
    pub settings_updates_enabled: bool,
    #[serde(default)]
    pub installation_id: String,
    pub tenant_id: String,
    pub public_origin: String,
    pub state_dir: PathBuf,
    pub release_dir: PathBuf,
    pub catalog_path: PathBuf,
    pub enrollment: String,
    pub artifact_bucket: String,
    pub status_bucket: String,
    pub status_prefix: String,
    pub update_manifest_uri: String,
    pub trusted_public_key: PathBuf,
    #[serde(default)]
    pub initial_track: Option<crate::release_tracks::Track>,
    #[serde(default)]
    pub initial_track_digest: Option<String>,
}
pub(super) fn safe_path(path: &Path) -> Result<()> {
    let text = path.to_str().context("host path must be UTF-8")?;
    ensure!(
        path.is_absolute()
            && text.len() < 2048
            && text
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))
            && !text.contains("//"),
        "host paths must be absolute plain paths"
    );
    ensure!(
        path.components().all(|v| !matches!(
            v,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )),
        "host paths cannot traverse parents"
    );
    Ok(())
}
pub(super) fn no_symlinks(path: &Path) -> Result<()> {
    safe_path(path)?;
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => ensure!(
                !metadata.file_type().is_symlink(),
                "host paths cannot traverse symlinks"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        no_symlinks(path)?;
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_file()
                && metadata.len() <= 65536
                && metadata.permissions().mode() & 0o027 == 0,
            "host configuration must be a private regular file"
        );
        let mut config: Self = serde_json::from_slice(&fs::read(path)?)?;
        config.validate()?;
        for configured_path in [
            &config.state_dir,
            &config.release_dir,
            &config.catalog_path,
            &config.trusted_public_key,
        ] {
            no_symlinks(configured_path)?;
        }
        let identity = config.state_dir.join("installation-id");
        if identity.exists() {
            no_symlinks(&identity)?;
            config.installation_id = fs::read_to_string(identity)?.trim().into();
        }
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.initial_track_digest
                .as_ref()
                .is_none_or(|digest| self.initial_track.is_some()
                    && crate::host_update::model::hex(digest, 64)),
            "initial track digest requires an explicit track and SHA256"
        );
        ensure!(
            self.schema_version == 1 && self.enrollment == "deferred",
            "host requires schema 1 and explicit deferred enrollment"
        );
        ensure!(
            !self.tenant_id.is_empty()
                && self.tenant_id.len() <= 48
                && self
                    .tenant_id
                    .bytes()
                    .all(|v| v.is_ascii_lowercase() || v.is_ascii_digit() || v == b'-'),
            "invalid tenant identity"
        );
        ensure!(
            self.installation_id.is_empty() || uuid::Uuid::parse_str(&self.installation_id).is_ok(),
            "invalid installation identity"
        );
        let origin = url::Url::parse(&self.public_origin)?;
        ensure!(
            origin.scheme() == "https"
                && origin.host_str().is_some()
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.path() == "/"
                && origin.query().is_none()
                && origin.fragment().is_none()
                && origin.port().is_none()
                && origin.origin().ascii_serialization() == self.public_origin,
            "canonical public origin must be an HTTPS origin"
        );
        for path in [
            &self.state_dir,
            &self.release_dir,
            &self.catalog_path,
            &self.trusted_public_key,
        ] {
            safe_path(path)?;
        }
        ensure!(
            self.state_dir != Path::new("/")
                && !self.state_dir.starts_with(&self.release_dir)
                && !self.release_dir.starts_with(&self.state_dir),
            "software and tenant data must be separate"
        );
        ensure!(
            self.artifact_bucket == "oss-foundry-system-artifacts"
                && self.status_bucket == "oss-foundry-tenant-state"
                && self.status_prefix == format!("runtime-status/{}/", self.tenant_id),
            "host storage scopes differ from its tenant"
        );
        ensure!(
            self.update_manifest_uri
                .starts_with("gs://oss-foundry-system-artifacts/")
                && !self.update_manifest_uri.contains("..")
                && !self.update_manifest_uri.chars().any(char::is_control),
            "invalid release manifest URI"
        );
        Ok(())
    }
    pub(super) fn service_config(&self) -> PathBuf {
        self.state_dir.join("host-service.json")
    }
}
pub(super) fn private_json(path: &Path, value: &impl Serialize) -> Result<()> {
    no_symlinks(path)?;
    let parent = path.parent().context("private host file parent missing")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
