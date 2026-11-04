//! Bind logical component archives to files in complete Docker distributions.
use crate::release_tracks::{Artifact, TrackRelease};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

const RECEIPT_KEY: &str = "_system_target_manifest_sha256";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    schema_version: u32,
    distribution: Value,
    #[serde(deserialize_with = "unique_components")]
    components: BTreeMap<String, Binding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    version: String,
    source_commit: String,
    artifact: Artifact,
    placements: Vec<Placement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Placement {
    image: String,
    #[serde(default, deserialize_with = "present")]
    files: Option<Vec<File>>,
    #[serde(default, deserialize_with = "present")]
    tree: Option<Tree>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Tree {
    archive_root: String,
    image_root: String,
    sha256: String,
    file_count: u64,
    bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct File {
    archive_path: String,
    image_path: String,
    sha256: String,
    bytes: u64,
    mode: u32,
}

fn unique_components<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, Binding>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = BTreeMap<String, Binding>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique component bindings")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut access: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, value)) = access.next_entry()? {
                if result.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate component binding"));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(Visitor)
}

fn safe_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && !value.chars().any(char::is_control)
        && Path::new(value)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && value
            .split('/')
            .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
}

fn image_identity(image: &Value) -> Result<&str> {
    let uri = image["image"]
        .as_str()
        .context("Docker image URI missing")?;
    let (_, digest) = uri
        .rsplit_once("@sha256:")
        .context("Docker image is not immutable")?;
    Artifact {
        uri: format!("oci://{uri}"),
        sha256: digest.into(),
        bytes: 1,
    }
    .validate()?;
    let id = image["imageId"]
        .as_str()
        .context("Docker image content identity missing")?;
    ensure!(
        id.strip_prefix("sha256:")
            .is_some_and(|hash| crate::host_update::model::hex(hash, 64)),
        "Docker image content identity missing"
    );
    Ok(id)
}

/// Return the embedded v1 installer data only after verifying every v2 binding.
pub(super) fn distribution(
    bytes: &[u8],
    release: &TrackRelease,
    target: &str,
) -> Result<Option<Value>> {
    let raw: Value = serde_json::from_slice(bytes)?;
    if raw["schemaVersion"] != 2 {
        ensure!(
            raw.get(RECEIPT_KEY).is_none(),
            "target uses reserved installation field"
        );
        return Ok(None);
    }
    ensure!(
        target == "docker-linux-arm64",
        "unsupported Docker v2 target"
    );
    let value = validated(bytes)?;
    let selected = release
        .targets
        .get(target)
        .context("missing Docker release target")?;
    ensure!(
        value.components.len() == selected.components.len()
            && selected
                .components
                .iter()
                .all(|id| value.components.contains_key(id)),
        "Docker component set differs from track"
    );
    if value.components.contains_key("studio") {
        ensure!(
            value.distribution["applications"]["studio"]["sourceCommit"].as_str()
                == Some(release.components["studio"].source_commit.as_str()),
            "Studio application source differs from track"
        );
    }
    if value.components.contains_key("agent") {
        let scopes = value.distribution["applications"]["agent"]
            .as_object()
            .context("Agent application scopes missing")?;
        ensure!(
            !scopes.is_empty()
                && scopes.values().all(|scope| scope["sourceCommit"].as_str()
                    == Some(release.components["agent"].source_commit.as_str())),
            "Agent application source differs from track"
        );
    }
    for (id, binding) in &value.components {
        let expected = &release.components[id];
        let artifact = &expected.artifacts[target];
        ensure!(
            binding.version == expected.version
                && binding.source_commit == expected.source_commit
                && binding.artifact.uri == artifact.uri
                && binding.artifact.sha256 == artifact.sha256
                && binding.artifact.bytes == artifact.bytes,
            "Docker component {id} differs from track"
        );
    }
    let mut distribution = value.distribution;
    ensure!(
        distribution.get(RECEIPT_KEY).is_none(),
        "target uses reserved installation field"
    );
    distribution[RECEIPT_KEY] = Value::String(selected.manifest.sha256.clone());
    Ok(Some(distribution))
}

/// Recheck a target already authenticated by the protected installation receipt.
/// This does not verify a fresh root signature or create a release policy.
pub(super) fn retained_target(bytes: &[u8]) -> Result<Value> {
    let value = validated(bytes)?;
    ensure!(
        value.distribution.get(RECEIPT_KEY).is_none(),
        "target uses reserved installation field"
    );
    Ok(serde_json::from_slice(bytes)?)
}

fn validated(bytes: &[u8]) -> Result<Target> {
    ensure!(
        bytes.len() <= crate::release_tracks::MAX_BYTES,
        "Docker v2 metadata exceeds limit"
    );
    let value: Target = serde_json::from_slice(bytes).context("invalid Docker v2 target")?;
    ensure!(value.schema_version == 2, "unsupported Docker v2 target");
    ensure!(
        value.distribution["schemaVersion"] == 1
            && value.distribution["repository"] == "gethamster/system"
            && value.distribution["compositionProfile"] == "host-docker",
        "Docker v2 requires the complete host-Docker distribution"
    );
    let images = value.distribution["images"]
        .as_object()
        .context("Docker images missing")?;
    for image in images.values() {
        image_identity(image)?;
    }
    let mut claims: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut total_files = 0usize;
    for binding in value.components.values() {
        binding.artifact.validate()?;
        ensure!(
            !binding.artifact.uri.starts_with("oci:") && binding.artifact.uri.ends_with(".tar.gz"),
            "Docker v2 components require immutable archives"
        );
        ensure!(
            !binding.placements.is_empty(),
            "Docker component has no placement"
        );
        let mut archive_files = BTreeMap::new();
        let mut archive_trees = BTreeMap::new();
        for placement in &binding.placements {
            let image = images
                .get(&placement.image)
                .context("component references unknown Docker image")?;
            ensure!(
                placement.files.is_some() != placement.tree.is_some(),
                "Docker placement must name files or one tree"
            );
            if let Some(tree) = &placement.tree {
                ensure!(
                    (tree.archive_root == "." || safe_path(&tree.archive_root))
                        && safe_path(&tree.image_root)
                        && crate::host_update::model::hex(&tree.sha256, 64)
                        && (1..=300_000).contains(&tree.file_count)
                        && tree.bytes <= 8 * 1024 * 1024 * 1024,
                    "invalid Docker component tree binding"
                );
                let identity = (&tree.sha256, tree.file_count, tree.bytes);
                if let Some(previous) = archive_trees.insert(&tree.archive_root, identity) {
                    ensure!(
                        previous == identity,
                        "archive tree has inconsistent placements"
                    );
                }
                let paths = claims.entry(image_identity(image)?).or_default();
                ensure!(
                    paths.iter().all(|path| *path != tree.image_root
                        && !tree.image_root.starts_with(&format!("{path}/"))
                        && !path.starts_with(&format!("{}/", tree.image_root))),
                    "overlapping Docker component tree claims"
                );
                paths.push(&tree.image_root);
            }
            let files = placement.files.as_deref().unwrap_or_default();
            ensure!(
                placement.tree.is_some() || !files.is_empty(),
                "Docker placement has no files"
            );
            for file in files {
                total_files += 1;
                ensure!(
                    total_files <= 32768
                        && safe_path(&file.archive_path)
                        && safe_path(&file.image_path)
                        && crate::host_update::model::hex(&file.sha256, 64)
                        && file.mode <= 0o777
                        && file.bytes <= crate::host_update::model::MAX_ARTIFACT_BYTES,
                    "invalid Docker component file binding"
                );
                let identity = (&file.sha256, file.bytes, file.mode);
                if let Some(previous) = archive_files.insert(&file.archive_path, identity) {
                    ensure!(
                        previous == identity,
                        "archive file has inconsistent placements"
                    );
                }
                let paths = claims.entry(image_identity(image)?).or_default();
                ensure!(
                    paths.iter().all(|path| *path != file.image_path
                        && !file.image_path.starts_with(&format!("{path}/"))
                        && !path.starts_with(&format!("{}/", file.image_path))),
                    "overlapping Docker component file claims"
                );
                paths.push(&file.image_path);
            }
        }
    }
    Ok(value)
}

/// Packaging changes must not take the configuration-only reconciliation path.
#[cfg(test)]
pub(super) fn unchanged(state: &Path, manifest: &Value) -> Result<bool> {
    let receipt = super::release::read_private_json(&state.join("installation.json"))?;
    Ok(match manifest.get(RECEIPT_KEY) {
        Some(expected) => receipt["manifest"][RECEIPT_KEY] == *expected,
        None => receipt["manifest"][RECEIPT_KEY].is_null(),
    })
}

#[cfg(test)]
mod tests;
