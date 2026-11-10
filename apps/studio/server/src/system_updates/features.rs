//! Effective flags are read from one installed snapshot, never from request input.
use super::wire::{Status, Track};
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const RELEASE_DETAILS: &str = "studio.release-details";
/// This build has GitHub access mode. It gates nothing in Studio, where
/// `STUDIO_GITHUB_AUTHORITY` still chooses the mode: the hosted tenant manager
/// writes the access-mode settings into an instance only when its release
/// enables this flag, so a build without access mode is never handed them.
pub const GITHUB_ACCESS: &str = "studio.github-access";
const SUPPORTED_FLAGS: &[&str] = &[RELEASE_DETAILS, GITHUB_ACCESS];

/// Supplied by the installation controller, never by a browser request.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledRelease {
    pub track: Track,
    pub release_id: String,
    pub manifest_digest: String,
    pub feature_flags: BTreeMap<String, bool>,
    #[serde(default)]
    pub artifact_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub generation: Option<u64>,
    #[serde(default)]
    pub component_versions: BTreeMap<String, String>,
    #[serde(default)]
    pub target: Option<String>,
}

impl InstalledRelease {
    pub fn into_status(self) -> anyhow::Result<Status> {
        anyhow::ensure!(
            valid_digest(&self.manifest_digest),
            "invalid installed manifest digest"
        );
        anyhow::ensure!(
            !self.release_id.is_empty()
                && self.release_id.len() <= 128
                && self
                    .release_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)),
            "invalid installed release identity"
        );
        anyhow::ensure!(
            self.artifact_digests
                .values()
                .all(|digest| valid_digest(digest)),
            "invalid installed artifact digest"
        );
        anyhow::ensure!(
            self.generation.is_none_or(|generation| generation > 0),
            "invalid installed release generation"
        );
        anyhow::ensure!(
            self.target.as_deref().is_none_or(valid_identifier),
            "invalid installed release target"
        );
        anyhow::ensure!(
            self.component_versions
                .iter()
                .all(|(id, version)| valid_identifier(id) && valid_identifier(version)),
            "invalid installed component version"
        );
        Ok(Status {
            track: self.track,
            installed_track: Some(self.track),
            manifest_digest: Some(self.manifest_digest),
            feature_flags: self.feature_flags,
            artifact_digests: self.artifact_digests,
            installed: Some(
                json!({"release_id":self.release_id,"artifacts":self.component_versions,
                "generation":self.generation,"target":self.target}),
            ),
            ..Status::default()
        })
    }
}

#[derive(Default, Serialize)]
pub struct Snapshot {
    pub track: Option<Track>,
    pub manifest_digest: Option<String>,
    pub flags: BTreeMap<String, bool>,
}

impl Snapshot {
    pub fn installed(status: Option<&Status>) -> Self {
        let Some(status) = status else {
            return Self::default();
        };
        let Some(digest) = status
            .manifest_digest
            .as_ref()
            .filter(|value| valid_digest(value))
        else {
            return Self::default();
        };
        let Some(track) = status.installed_track else {
            return Self::default();
        };
        Self {
            track: Some(track),
            manifest_digest: Some(digest.clone()),
            flags: SUPPORTED_FLAGS
                .iter()
                .map(|name| {
                    (
                        (*name).to_owned(),
                        status.feature_flags.get(*name).copied().unwrap_or(false),
                    )
                })
                .collect(),
        }
    }

    pub fn enabled(&self, name: &str) -> bool {
        SUPPORTED_FLAGS.contains(&name) && self.flags.get(name).copied().unwrap_or(false)
    }
}

pub fn release_details(status: Option<&Status>) -> AppResult<Value> {
    let snapshot = Snapshot::installed(status);
    if !snapshot.enabled(RELEASE_DETAILS) {
        return Err(AppError::NotFound);
    }
    let status = status.ok_or(AppError::NotFound)?;
    Ok(json!({
        "track": snapshot.track,
        "manifest_digest": snapshot.manifest_digest,
        "artifact_digests": status.artifact_digests,
        "feature_flags": snapshot.flags,
    }))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.+".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed() -> Status {
        Status {
            track: Track::EarlyRelease,
            installed_track: Some(Track::GeneralRelease),
            manifest_digest: Some("a".repeat(64)),
            feature_flags: BTreeMap::from([
                (RELEASE_DETAILS.into(), true),
                ("studio.unsupported".into(), true),
            ]),
            artifact_digests: BTreeMap::from([("studio".into(), "b".repeat(64))]),
            ..Status::default()
        }
    }

    #[test]
    fn snapshot_uses_installed_track_and_filters_unsupported_flags() {
        let status = installed();
        let snapshot = Snapshot::installed(Some(&status));
        assert_eq!(snapshot.track, Some(Track::GeneralRelease));
        assert!(snapshot.enabled(RELEASE_DETAILS));
        assert!(!snapshot.enabled("studio.unsupported"));
        assert_eq!(snapshot.flags.len(), SUPPORTED_FLAGS.len());
        assert_eq!(snapshot.flags.get(GITHUB_ACCESS), Some(&false));
        let response = release_details(Some(&status)).expect("enabled details");
        assert_eq!(response["artifact_digests"]["studio"], "b".repeat(64));
        assert!(
            response["feature_flags"]
                .get("studio.unsupported")
                .is_none()
        );
    }

    #[test]
    fn github_access_is_supported_and_enabled_only_where_the_track_sets_it() {
        let mut status = installed();
        assert!(!Snapshot::installed(Some(&status)).enabled(GITHUB_ACCESS));
        status.feature_flags.insert(GITHUB_ACCESS.into(), true);
        let snapshot = Snapshot::installed(Some(&status));
        assert!(snapshot.enabled("studio.github-access"));
        assert_eq!(snapshot.flags.get(GITHUB_ACCESS), Some(&true));
    }

    #[test]
    fn missing_or_unverified_snapshot_cannot_enable_features() {
        assert!(!Snapshot::installed(None).enabled(RELEASE_DETAILS));
        let status = installed();
        for invalid in [
            Status {
                manifest_digest: None,
                ..status.clone()
            },
            Status {
                manifest_digest: Some("bad".into()),
                ..status.clone()
            },
            Status {
                installed_track: None,
                ..status.clone()
            },
            Status {
                feature_flags: BTreeMap::new(),
                ..status.clone()
            },
        ] {
            assert!(!Snapshot::installed(Some(&invalid)).enabled(RELEASE_DETAILS));
            assert!(matches!(
                release_details(Some(&invalid)),
                Err(AppError::NotFound)
            ));
        }
    }

    #[test]
    fn captured_snapshot_is_stable_when_installed_state_changes() {
        let status = installed();
        let snapshot = Snapshot::installed(Some(&status));
        let next = Status {
            feature_flags: BTreeMap::new(),
            ..status
        };
        assert!(snapshot.enabled(RELEASE_DETAILS));
        assert!(!Snapshot::installed(Some(&next)).enabled(RELEASE_DETAILS));
    }

    #[test]
    fn deployment_snapshot_uses_the_same_evaluator_as_native_status() {
        let release: InstalledRelease = serde_json::from_value(json!({
            "track":"developer-preview", "release_id":"r1", "manifest_digest":"a".repeat(64),
            "generation":3,"target":"docker-linux-arm64",
            "component_versions":{"studio":"0.1.11"},
            "artifact_digests":{"studio":"b".repeat(64)},
            "feature_flags":{"studio.release-details":true,"studio.unknown":true}
        }))
        .expect("deployment snapshot");
        let status = release.into_status().expect("valid snapshot");
        let snapshot = Snapshot::installed(Some(&status));
        assert_eq!(snapshot.track, Some(Track::DeveloperPreview));
        assert!(snapshot.enabled(RELEASE_DETAILS));
        assert!(!snapshot.enabled("studio.unknown"));
        assert_eq!(
            status.installed.as_ref().unwrap()["artifacts"]["studio"],
            "0.1.11"
        );
        assert_eq!(status.installed.as_ref().unwrap()["generation"], 3);
        assert_eq!(
            status.installed.as_ref().unwrap()["target"],
            "docker-linux-arm64"
        );
    }

    #[test]
    #[ignore = "requires the exact release payload supplied by the release workflow"]
    fn release_smoke_fixture() -> anyhow::Result<()> {
        use sha2::{Digest, Sha256};

        let path = std::env::var("SYSTEM_RELEASE_SMOKE_PAYLOAD")?;
        let track = std::env::var("SYSTEM_RELEASE_SMOKE_TRACK")?;
        let expected_digest = std::env::var("SYSTEM_RELEASE_SMOKE_EXPECTED_DIGEST")?;
        let payload: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        let entry = payload["tracks"]
            .get(&track)
            .ok_or_else(|| anyhow::anyhow!("selected track is missing"))?;
        let actual_digest = format!("{:x}", Sha256::digest(serde_json::to_vec(entry)?));
        anyhow::ensure!(
            actual_digest == expected_digest,
            "release fixture digest differs"
        );
        let release: InstalledRelease = serde_json::from_value(json!({
            "track": track,
            "release_id": entry["release_id"],
            "manifest_digest": actual_digest,
            "generation": entry["generation"],
            "feature_flags": entry["feature_flags"],
        }))?;
        let status = release.into_status()?;
        let snapshot = Snapshot::installed(Some(&status));
        for name in SUPPORTED_FLAGS {
            assert_eq!(
                snapshot.enabled(name),
                entry["feature_flags"][name].as_bool().unwrap_or(false),
                "effective default differs for {name}",
            );
        }
        for name in entry["feature_flags"]
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("feature defaults are not an object"))?
            .keys()
            .filter(|name| !SUPPORTED_FLAGS.contains(&name.as_str()))
        {
            assert!(!snapshot.enabled(name), "unsupported flag was enabled");
        }
        assert!(!snapshot.enabled("release-smoke.unsupported"));
        assert_eq!(
            release_details(Some(&status)).is_ok(),
            snapshot.enabled(RELEASE_DETAILS),
            "feature-gated endpoint differs from the installed default",
        );
        Ok(())
    }
}
