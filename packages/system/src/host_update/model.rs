use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PUBLIC_RELEASE_ORIGIN: &str = "https://dl.tryhamster.dev";
/// The signed track channel that the public installer and portable installs read.
pub const PUBLIC_TRACKS_URI: &str = "https://dl.tryhamster.dev/channels/tracks.json";
/// Key identity for envelopes assembled from a payload and its detached signature.
pub const RELEASE_KEY_ID: &str = "system-releases-v1";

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
/// Check an operator-selected GCS bucket without embedding an installation name.
pub fn bucket_name(value: &str) -> bool {
    (3..=63).contains(&value.len())
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && !value.contains("..")
}

/// Resolve an immutable object in the configured release bucket.
pub fn release_object(configured: &str, relative: &str) -> Result<String> {
    if public_object(configured).is_ok() {
        let value = format!("{PUBLIC_RELEASE_ORIGIN}/releases/{relative}");
        public_object(&value)?;
        return Ok(value);
    }
    let (bucket, _) = object_uri(configured)?;
    let scheme = object_scheme(configured)?;
    let value = format!("{scheme}://{bucket}/releases/{relative}");
    object_uri(&value)?;
    Ok(value)
}

/// Resolve a channel in the configured release bucket.
pub fn channel_object(configured: &str, channel: &str) -> Result<String> {
    ensure!(identifier(channel), "invalid channel name");
    if public_object(configured).is_ok() {
        return Ok(format!("{PUBLIC_RELEASE_ORIGIN}/channels/{channel}.json"));
    }
    let (bucket, _) = object_uri(configured)?;
    Ok(format!(
        "{}://{bucket}/channels/{channel}.json",
        object_scheme(configured)?
    ))
}

fn object_scheme(uri: &str) -> Result<&str> {
    match uri.split_once("://").map(|(scheme, _)| scheme) {
        Some(scheme @ ("gs" | "s3")) => Ok(scheme),
        _ => anyhow::bail!("artifact URI must name a GCS or S3 object"),
    }
}

pub fn object_uri(uri: &str) -> Result<(&str, &str)> {
    object_scheme(uri)?;
    let (bucket, key) = uri
        .split_once("://")
        .and_then(|(_, object)| object.split_once('/'))
        .ok_or_else(|| anyhow::anyhow!("artifact URI must name a GCS or S3 object"))?;
    ensure!(bucket_name(bucket), "invalid artifact bucket");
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
/// Public release objects stay on the published download origin.
pub fn public_object(uri: &str) -> Result<&str> {
    let key = uri
        .strip_prefix(PUBLIC_RELEASE_ORIGIN)
        .and_then(|s| s.strip_prefix('/'))
        .ok_or_else(|| anyhow::anyhow!("artifact URI is outside the public release origin"))?;
    ensure!(
        key.len() <= 2048
            && ["releases/", "components/", "channels/", "keys/"]
                .iter()
                .any(|prefix| key.starts_with(prefix))
            && key
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b)),
        "invalid public release object"
    );
    Ok(key)
}

/// Validate a release artifact location without granting a transport new hosts.
pub fn artifact_uri(uri: &str) -> Result<()> {
    if uri.starts_with("gs://") || uri.starts_with("s3://") {
        object_uri(uri)?;
    } else if public_object(uri).is_err() {
        github_asset(uri)?;
    }
    Ok(())
}

/// Parse an immutable asset in the System release repository, under its current
/// name (`gethamster/hamster`) or a name GitHub still redirects from.
pub fn github_asset(uri: &str) -> Result<(&str, &str)> {
    let path = uri
        .strip_prefix("https://github.com/gethamster/hamster/releases/download/")
        .or_else(|| uri.strip_prefix("https://github.com/gethamster/system/releases/download/"))
        .or_else(|| uri.strip_prefix("https://github.com/gethamster/oss-system/releases/download/"))
        .ok_or_else(|| anyhow::anyhow!("artifact URI is outside approved release sources"))?;
    let (tag, asset) = path
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("release asset URI requires a tag and filename"))?;
    ensure!(
        identifier(tag) && identifier(asset),
        "invalid immutable release asset identity"
    );
    Ok((tag, asset))
}

/// Resolve an immutable release asset, including signed historical object names.
pub fn release_asset(uri: &str) -> Result<(&str, &str)> {
    let key = if uri.starts_with("gs://") || uri.starts_with("s3://") {
        object_uri(uri)?.1
    } else if let Ok(key) = public_object(uri) {
        key
    } else {
        return github_asset(uri);
    };
    let (release, filename) = key
        .strip_prefix("releases/")
        .and_then(|path| path.split_once('/'))
        .ok_or_else(|| anyhow::anyhow!("expected an immutable release asset"))?;
    ensure!(
        identifier(release) && identifier(filename),
        "invalid immutable release asset identity"
    );
    Ok((release, filename))
}

/// The filename of a component archive at its content address, the form Foundry's points
/// name: `releases/components/<component>/<target>/<commit>/<sha256>/<file>`. Only a
/// release directory reads it, by filename; the caller still verifies the signed digest.
pub fn component_asset(uri: &str) -> Result<&str> {
    let key = if uri.starts_with("gs://") || uri.starts_with("s3://") {
        object_uri(uri)?.1
    } else {
        public_object(uri)?
    };
    let parts: Vec<&str> = key.split('/').collect();
    ensure!(
        parts.len() == 7
            && parts[0] == "releases"
            && parts[1] == "components"
            && identifier(parts[2])
            && identifier(parts[3])
            && hex(parts[4], 40)
            && hex(parts[5], 64)
            && identifier(parts[6]),
        "invalid component asset address"
    );
    Ok(parts[6])
}

/// The supported native distribution platform and its catalog spelling.
pub fn platform_parts(platform: &str) -> Result<(&str, &str)> {
    match platform {
        "linux-x86_64" => Ok(("linux", "x86_64")),
        "linux-arm64" => Ok(("linux", "arm64")),
        "darwin-arm64" => Ok(("darwin", "arm64")),
        _ => anyhow::bail!("unsupported native release platform"),
    }
}
impl ReleaseManifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1 && self.generation > 0,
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
        platform_parts(&self.platform)?;
        artifact_uri(&self.catalog.uri)?;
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
            artifact_uri(&pin.uri)?;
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
                valid_compute_image(&image.self_link),
                "invalid compute image identity"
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

fn valid_compute_image(value: &str) -> bool {
    let Some(path) = value.strip_prefix("https://www.googleapis.com/compute/v1/projects/") else {
        return false;
    };
    let Some((project, image)) = path.split_once("/global/images/") else {
        return false;
    };
    identifier(project) && identifier(image)
}

#[cfg(test)]
mod s3_tests {
    use super::*;

    #[test]
    fn s3_locations_keep_their_provider_and_immutable_identity() {
        let configured = "s3://test-artifacts/channels/stable.json";
        assert_eq!(
            channel_object(configured, "tracks").unwrap(),
            "s3://test-artifacts/channels/tracks.json"
        );
        assert_eq!(
            release_object(configured, "r1/manifest.json").unwrap(),
            "s3://test-artifacts/releases/r1/manifest.json"
        );
        assert_eq!(
            release_asset("s3://test-artifacts/releases/r1/studio.tgz").unwrap(),
            ("r1", "studio.tgz")
        );
        assert!(artifact_uri("s3://test-artifacts/releases/r1/studio.tgz").is_ok());
        for bad in [
            "s3://test-artifacts/../key",
            "s3://test-artifacts/key?query",
            "s3://../key",
            "s3://test-artifacts/a//b",
        ] {
            assert!(artifact_uri(bad).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supported_platform_names_are_explicit() {
        assert_eq!(
            platform_parts("darwin-arm64").expect("Mac platform"),
            ("darwin", "arm64")
        );
        assert_eq!(
            platform_parts("linux-arm64").expect("Linux ARM platform"),
            ("linux", "arm64")
        );
        assert_eq!(
            platform_parts("linux-x86_64").expect("Linux AMD platform"),
            ("linux", "x86_64")
        );
        for unsupported in [
            "darwin-x86_64",
            "windows-arm64",
            "linux-amd64",
            "",
            "../darwin-arm64",
        ] {
            assert!(
                platform_parts(unsupported).is_err(),
                "unsupported platform {unsupported}"
            );
        }
    }
    #[test]
    fn signed_artifact_locations_accept_only_approved_immutable_sources() {
        let uri = "https://github.com/gethamster/system/releases/download/v0.1.13/system-studio-darwin-arm64.tar.gz";
        assert!(
            artifact_uri(uri).is_ok(),
            "approved pinned GitHub release asset"
        );
        let canonical = "https://github.com/gethamster/oss-system/releases/download/v0.1.13/system-studio-darwin-arm64.tar.gz";
        assert_eq!(
            github_asset(canonical).expect("canonical System release asset"),
            ("v0.1.13", "system-studio-darwin-arm64.tar.gz")
        );
        let renamed = "https://github.com/gethamster/hamster/releases/download/v0.1.13/system-studio-darwin-arm64.tar.gz";
        assert_eq!(
            github_asset(renamed).expect("renamed System release asset"),
            ("v0.1.13", "system-studio-darwin-arm64.tar.gz")
        );
        assert!(
            artifact_uri("gs://system-test-system-artifacts/releases/r1/manifest.json").is_ok()
        );
        for invalid in [
            "http://github.com/gethamster/system/releases/download/v1/a.tgz",
            "https://github.com.evil/gethamster/system/releases/download/v1/a.tgz",
            "https://github.com/other/system/releases/download/v1/a.tgz",
            "https://github.com/gethamster/oss-system-evil/releases/download/v1/a.tgz",
            "https://github.com/gethamster/hamster-evil/releases/download/v1/a.tgz",
            "https://github.com/gethamster/hamster/releases/latest/download/a.tgz",
            "https://github.com.evil/gethamster/oss-system/releases/download/v1/a.tgz",
            "https://github.com/gethamster/oss-system/releases/latest/download/a.tgz",
            "https://github.com/gethamster/oss-system/releases/download/v1/a.tgz?token=secret",
            "https://github.com/gethamster/system/releases/latest/download/a.tgz",
            "https://github.com/gethamster/system/releases/download/../a.tgz",
            "https://github.com/gethamster/system/releases/download/v1/a/b.tgz",
            "https://github.com/gethamster/system/releases/download/v1/a.tgz?token=secret",
            "https://github.com/gethamster/system/releases/download/v1/%2e%2e",
            "gs://../releases/r1/a.tgz",
        ] {
            assert!(
                artifact_uri(invalid).is_err(),
                "invalid artifact URI {invalid}"
            );
        }
    }
}
