//! One release selection contract for native and container installations.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

pub use crate::update_settings::Track;

pub const MAX_BYTES: usize = 2 * 1024 * 1024;

/// How a person gets the newest `system` CLI.
pub const UPDATE_CLI: &str = "curl -fsSL https://dl.tryhamster.dev/install.sh | sh";

// The catalog is read forward-compatibly: fields an older CLI does not know are
// ignored, so a new catalog field never stops installed CLIs. When a catalog truly
// needs a newer CLI it says so in `minimum_cli`, and the CLI asks for an update.

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Artifact {
    pub uri: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TargetRevision {
    pub version: String,
    pub source_commit: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Component {
    pub version: String,
    pub source_commit: String,
    #[serde(deserialize_with = "unique_map")]
    pub artifacts: BTreeMap<String, Artifact>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub target_revisions: BTreeMap<String, TargetRevision>,
}

impl Component {
    pub fn revision_for(&self, target: &str) -> (&str, &str) {
        self.target_revisions.get(target).map_or(
            (self.version.as_str(), self.source_commit.as_str()),
            |revision| (revision.version.as_str(), revision.source_commit.as_str()),
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Target {
    pub manifest: Artifact,
    pub components: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TrackRelease {
    pub generation: u64,
    pub release_id: String,
    #[serde(deserialize_with = "unique_map")]
    pub components: BTreeMap<String, Component>,
    #[serde(deserialize_with = "unique_map")]
    pub targets: BTreeMap<String, Target>,
    #[serde(deserialize_with = "unique_map")]
    pub feature_flags: BTreeMap<String, bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Manifest {
    pub schema_version: u32,
    #[serde(deserialize_with = "unique_map")]
    pub tracks: BTreeMap<Track, TrackRelease>,
    /// The oldest `system` CLI (`major.minor.patch`) that can use this catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_cli: Option<String>,
}

/// `major.minor.patch`, ignoring any pre-release or build suffix.
fn cli_version(value: &str) -> Option<(u64, u64, u64)> {
    let core = value.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

fn unique_map<'de, D, K, V>(deserializer: D) -> std::result::Result<BTreeMap<K, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: Deserialize<'de> + Ord,
    V: Deserialize<'de>,
{
    struct Visitor<K, V>(std::marker::PhantomData<(K, V)>);
    impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> serde::de::Visitor<'de>
        for Visitor<K, V>
    {
        type Value = BTreeMap<K, V>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object with unique keys")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut access: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, value)) = access.next_entry()? {
                if result.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate release manifest key"));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(Visitor(std::marker::PhantomData))
}

impl Artifact {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            crate::host_update::model::hex(&self.sha256, 64),
            "invalid artifact digest"
        );
        ensure!(
            self.bytes > 0 && self.bytes <= crate::host_update::model::MAX_ARTIFACT_BYTES,
            "artifact size exceeds release limits"
        );
        ensure!(
            self.uri.len() <= 2048,
            "artifact URI exceeds release limits"
        );
        let uri = url::Url::parse(&self.uri).context("invalid artifact URI")?;
        ensure!(
            uri.username().is_empty()
                && uri.password().is_none()
                && uri.query().is_none()
                && uri.fragment().is_none(),
            "artifact URI contains credentials or mutable parameters"
        );
        match uri.scheme() {
            "https" if uri.host_str() == Some("dl.tryhamster.dev") => {
                let key = crate::host_update::model::public_object(&self.uri)?;
                ensure!(
                    key.starts_with("releases/") || key.starts_with("components/"),
                    "artifact must name an immutable public release object"
                );
            }
            "https" => {
                ensure!(
                    uri.host_str() == Some("github.com"),
                    "unsupported public artifact host"
                );
                let path = uri
                    .path()
                    .strip_prefix("/gethamster/")
                    .context("artifact repository is outside gethamster")?;
                let (_, release) = path
                    .split_once("/releases/download/")
                    .context("artifact must use an immutable release path")?;
                ensure!(
                    release.split('/').count() == 2
                        && release
                            .split('/')
                            .all(crate::host_update::model::identifier),
                    "invalid immutable release asset"
                );
            }
            "gs" | "s3" => {
                let (_, key) = crate::host_update::model::object_uri(&self.uri)?;
                ensure!(
                    key.starts_with("releases/"),
                    "artifact must name an immutable release object"
                );
            }
            "oci" => {
                static ECR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                    regex::Regex::new(
                        r"^[0-9]{12}\.dkr\.ecr\.[a-z]{2}(?:-[a-z]+)+-[0-9]+\.amazonaws\.com$",
                    )
                    .expect("valid ECR host expression")
                });
                let (image, digest) = self
                    .uri
                    .rsplit_once("@sha256:")
                    .context("OCI artifact must be digest pinned")?;
                ensure!(
                    digest == self.sha256 && !image.ends_with('/'),
                    "OCI artifact digest mismatch"
                );
                ensure!(
                    uri.port().is_none()
                        && uri.host_str().is_some_and(|host| host == "ghcr.io"
                            || host == "docker.io"
                            || host.ends_with("-docker.pkg.dev")
                            || ECR.is_match(host)),
                    "unsupported OCI registry"
                );
            }
            _ => anyhow::bail!("unsupported artifact transport"),
        }
        Ok(())
    }
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_BYTES,
            "release tracks manifest exceeds size limit"
        );
        let manifest: Self = serde_json::from_slice(bytes).with_context(|| {
            format!(
                "this system CLI ({}) cannot read the release catalog. Update the CLI with `{UPDATE_CLI}`, then run the command again",
                env!("CARGO_PKG_VERSION")
            )
        })?;
        manifest.supports_cli(env!("CARGO_PKG_VERSION"))?;
        manifest.validate()?;
        Ok(manifest)
    }
    /// Refuses, in plain words, a catalog that names a newer minimum CLI than `cli`.
    pub fn supports_cli(&self, cli: &str) -> Result<()> {
        let Some(minimum) = &self.minimum_cli else {
            return Ok(());
        };
        let minimum_version = cli_version(minimum).context("invalid minimum CLI version")?;
        let current = cli_version(cli).context("invalid CLI version")?;
        ensure!(
            current >= minimum_version,
            "the release catalog needs system CLI {minimum} or later, and this one is {cli}. Update the CLI with `{UPDATE_CLI}`, then run the command again"
        );
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1,
            "unsupported release tracks schema"
        );
        ensure!(
            self.tracks.len() == Track::ALL.len()
                && Track::ALL
                    .iter()
                    .all(|track| self.tracks.contains_key(track)),
            "manifest requires exactly the three release tracks"
        );
        for release in self.tracks.values() {
            release.validate()?;
        }
        Ok(())
    }
    pub fn resolve(&self, track: Track, target: &str) -> Result<&TrackRelease> {
        let release = self
            .tracks
            .get(&track)
            .context("release track is unavailable")?;
        ensure!(
            release.targets.contains_key(target),
            "release track has no qualified artifact for target {target}"
        );
        Ok(release)
    }

    /// A frozen entry can have been published under another track already.
    pub fn resolve_digest(&self, digest: &str, target: &str) -> Result<&TrackRelease> {
        ensure!(
            crate::host_update::model::hex(digest, 64),
            "invalid release entry digest"
        );
        let release = self
            .tracks
            .values()
            .find(|entry| entry.digest().is_ok_and(|actual| actual == digest))
            .context("signed snapshot does not contain the requested release entry")?;
        ensure!(
            release.targets.contains_key(target),
            "release entry has no qualified artifact for target {target}"
        );
        Ok(release)
    }
}

impl TrackRelease {
    pub fn validate(&self) -> Result<()> {
        use crate::host_update::model::{hex, identifier};
        ensure!(
            self.generation > 0 && identifier(&self.release_id),
            "invalid track release identity"
        );
        ensure!(
            !self.components.is_empty()
                && self.components.len() <= 128
                && !self.targets.is_empty()
                && self.targets.len() <= 64,
            "invalid release component or target count"
        );
        ensure!(
            self.feature_flags.len() <= 256
                && self
                    .feature_flags
                    .keys()
                    .all(|key| identifier(key) && key.contains('.')),
            "feature flags require component-qualified names"
        );
        for (name, component) in &self.components {
            ensure!(
                identifier(name)
                    && identifier(&component.version)
                    && hex(&component.source_commit, 40),
                "invalid component release identity"
            );
            ensure!(
                !component.artifacts.is_empty(),
                "component has no artifacts"
            );
            ensure!(
                component.target_revisions.iter().all(|(target, revision)| {
                    component.artifacts.contains_key(target)
                        && identifier(&revision.version)
                        && hex(&revision.source_commit, 40)
                }),
                "invalid target-specific component revision"
            );
            for (target, artifact) in &component.artifacts {
                ensure!(
                    self.targets.contains_key(target),
                    "component references unknown target"
                );
                artifact.validate()?;
            }
        }
        for (name, target) in &self.targets {
            ensure!(
                identifier(name) && !target.components.is_empty(),
                "invalid release target"
            );
            target.manifest.validate()?;
            ensure!(
                target
                    .components
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == target.components.len(),
                "duplicate target component"
            );
            for id in &target.components {
                ensure!(
                    self.components
                        .get(id)
                        .is_some_and(|component| component.artifacts.contains_key(name)),
                    "missing required target artifact for {id}"
                );
            }
            ensure!(
                self.components
                    .iter()
                    .all(|(id, component)| !component.artifacts.contains_key(name)
                        || target.components.contains(id)),
                "unlisted target artifact"
            );
        }
        Ok(())
    }
    /// Hash sorted JSON keys, matching Python's sort_keys/separators canonical form.
    pub fn digest(&self) -> Result<String> {
        let value = serde_json::to_value(self)?;
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?)))
    }
    pub fn validate_native(
        &self,
        target: &str,
        native: &crate::host_update::model::ReleaseManifest,
    ) -> Result<()> {
        let target_entry = self
            .targets
            .get(target)
            .context("native target is unavailable")?;
        ensure!(
            target_entry.components.len() == native.artifacts.len(),
            "native target component set differs from track"
        );
        for id in &target_entry.components {
            let component = &self.components[id];
            let artifact = &component.artifacts[target];
            let pin = native
                .artifacts
                .get(id)
                .context("native manifest omits required component")?;
            let (version, source_commit) = component.revision_for(target);
            ensure!(
                version == pin.version
                    && source_commit == pin.source_commit
                    && artifact.uri == pin.uri
                    && artifact.sha256 == pin.sha256
                    && artifact.bytes == pin.bytes,
                "native artifact {id} differs from the track selection"
            );
        }
        Ok(())
    }
    pub fn feature_enabled(&self, name: &str, supported: &[&str]) -> bool {
        supported.contains(&name) && self.feature_flags.get(name) == Some(&true)
    }
}

/// Resolve only operator-owned fields in an unsigned source catalog. Signed
/// manifests use `Manifest::parse` directly and are never interpolated.
fn resolve_source(bytes: &[u8], read: impl Fn(&str) -> Option<String>) -> Result<Vec<u8>> {
    ensure!(
        bytes.len() <= MAX_BYTES,
        "source catalog exceeds size limit"
    );
    let mut text = std::str::from_utf8(bytes)?.to_owned();
    while let Some(start) = text.find("${") {
        let end = text[start..]
            .find('}')
            .context("unterminated catalog variable")?
            + start;
        let name = &text[start + 2..end];
        ensure!(
            matches!(
                name,
                "SYSTEM_ARTIFACT_BUCKET" | "SYSTEM_PROJECT_ID" | "SYSTEM_INSTANCE_ID"
            ),
            "unsupported catalog variable"
        );
        let value = read(name).with_context(|| format!("{name} must be configured"))?;
        let valid = match name {
            "SYSTEM_ARTIFACT_BUCKET" => crate::host_update::model::bucket_name(&value),
            "SYSTEM_PROJECT_ID" => {
                (6..=30).contains(&value.len())
                    && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                    && value
                        .as_bytes()
                        .last()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && value.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            }
            "SYSTEM_INSTANCE_ID" => {
                (1..=63).contains(&value.len())
                    && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                    && value.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            }
            _ => false,
        };
        ensure!(valid, "invalid operator catalog value for {name}");
        text.replace_range(start..=end, &value);
        ensure!(
            text.len() <= MAX_BYTES,
            "resolved catalog exceeds size limit"
        );
    }
    Ok(text.into_bytes())
}

/// Inspect the source contract without applying an installation or publishing.
pub fn run(args: &[String]) -> Result<serde_json::Value> {
    let [operation, path, rest @ ..] = args else {
        anyhow::bail!("tracks requires validate|show|resolve MANIFEST [TRACK TARGET]")
    };
    let bytes = std::fs::read(Path::new(path))?;
    ensure!(
        serde_json::from_slice::<crate::host_update::model::SignedEnvelope>(&bytes).is_err(),
        "{path} is a signed release catalog. `system tracks` reads the manifest inside it: base64-decode the file's `payload` field and pass that file instead."
    );
    let resolved = resolve_source(&bytes, |name| std::env::var(name).ok())?;
    let manifest = Manifest::parse(&resolved)?;
    match (operation.as_str(), rest) {
        ("validate", []) => {
            Ok(serde_json::json!({"valid":true,"schema_version":manifest.schema_version}))
        }
        ("show", []) => Ok(serde_json::to_value(manifest)?),
        ("resolve", [track, target]) => {
            let track: Track = track.parse()?;
            let release = manifest.resolve(track, target)?;
            Ok(
                serde_json::json!({"track":track,"manifest_digest":release.digest()?,"release":release}),
            )
        }
        _ => anyhow::bail!("tracks requires validate|show|resolve MANIFEST [TRACK TARGET]"),
    }
}

#[cfg(test)]
mod tests;
