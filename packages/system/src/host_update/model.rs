use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ARTIFACT_BUCKET: &str = "oss-foundry-system-artifacts";
pub const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedEnvelope {
    pub schema_version: u32,
    pub key_id: String,
    pub payload: String,
    pub signature: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactKind {
    Application,
    Dependency,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactPin {
    pub kind: ArtifactKind,
    pub version: String,
    pub uri: String,
    pub sha256: String,
    pub bytes: u64,
    pub source_commit: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogPin {
    pub uri: String,
    pub sha256: String,
    pub bytes: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SchemaRange {
    pub min: u64,
    pub max: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    pub host_protocol_min: u32,
    pub host_protocol_max: u32,
    pub backward_compatible: bool,
    #[serde(default)]
    pub store_schema_ranges: BTreeMap<String, SchemaRange>,
    #[serde(default)]
    pub authored_owner_revision: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImagePin {
    pub self_link: String,
    pub minimum_machine_type: String,
    pub boot_disk_gib: u32,
    pub data_disk_gib: u32,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    pub schema_version: u32,
    pub generation: u64,
    pub release_id: String,
    pub system_version: String,
    pub platform: String,
    pub catalog: CatalogPin,
    pub artifacts: BTreeMap<String, ArtifactPin>,
    pub compatibility: Compatibility,
    #[serde(default)]
    pub image: Option<ImagePin>,
}
pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
pub fn hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn object_uri(uri: &str) -> Result<(&str, &str)> {
    let (bucket, key) = uri
        .strip_prefix("gs://")
        .and_then(|s| s.split_once('/'))
        .ok_or_else(|| anyhow::anyhow!("artifact URI must name a GCS object"))?;
    ensure!(
        bucket == ARTIFACT_BUCKET,
        "artifact URI is outside the approved bucket"
    );
    ensure!(
        !key.is_empty()
            && key.len() <= 2048
            && key
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != "..")
            && !key.contains('\\')
            && key
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"?#%".contains(&b)),
        "invalid artifact object name"
    );
    Ok((bucket, key))
}
impl ReleaseManifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1 && self.generation > 0 && self.platform == "linux-x86_64",
            "unsupported native release protocol or platform"
        );
        ensure!(
            identifier(&self.release_id) && identifier(&self.system_version),
            "invalid release identity"
        );
        ensure!(
            hex(&self.catalog.sha256, 64)
                && self.catalog.bytes > 0
                && self.catalog.bytes <= MAX_MANIFEST_BYTES as u64,
            "invalid catalog identity"
        );
        object_uri(&self.catalog.uri)?;
        ensure!(
            !self.artifacts.is_empty() && self.artifacts.len() <= 64,
            "invalid release artifact count"
        );
        for (id, pin) in &self.artifacts {
            ensure!(
                identifier(id)
                    && hex(&pin.sha256, 64)
                    && hex(&pin.source_commit, 40)
                    && identifier(&pin.version)
                    && pin.bytes > 0
                    && pin.bytes <= MAX_ARTIFACT_BYTES,
                "invalid artifact identity"
            );
            object_uri(&pin.uri)?;
        }
        ensure!(
            self.compatibility.host_protocol_min <= 1 && self.compatibility.host_protocol_max >= 1,
            "release requires a different host protocol"
        );
        ensure!(
            self.compatibility
                .store_schema_ranges
                .iter()
                .all(|(k, r)| identifier(k) && r.min <= r.max),
            "invalid store schema range"
        );
        ensure!(
            self.compatibility
                .authored_owner_revision
                .as_ref()
                .is_none_or(|s| !s.is_empty()
                    && s.len() <= 256
                    && !s.chars().any(char::is_control)),
            "invalid authored owner revision"
        );
        if let Some(image) = &self.image {
            ensure!(
                image.self_link.starts_with(
                    "https://www.googleapis.com/compute/v1/projects/oss-foundry/global/images/"
                ) && image.self_link.rsplit('/').next().is_some_and(identifier),
                "image is outside Foundry"
            );
            ensure!(
                ["e2-micro", "e2-small"].contains(&image.minimum_machine_type.as_str())
                    && image.boot_disk_gib >= 20
                    && image.data_disk_gib >= 10,
                "image exceeds or omits the qualified tiny profile"
            );
        }
        Ok(())
    }
}
