//! V2 owner proof rooted in the target digest saved after signed-track verification.
//! Re-fetching checks that installed trust anchor; it does not verify a new signature.
use super::{canonical, digest, exact_members};
use crate::install::{archive, docker_target};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path},
    process::{Command, Stdio},
};

const RECEIPT: &str = "_system_target_manifest_sha256";
const TARGET: &str = "docker-linux-arm64";

pub(super) fn verify(
    release: &Path,
    prior: &Value,
    scope: &str,
    package: &Path,
    native: &Value,
) -> Result<bool> {
    verify_with(
        release,
        prior,
        scope,
        package,
        native,
        crate::host_update::fetch_public_asset,
    )
}

fn bytes(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= limit,
        "invalid retained metadata cache"
    );
    let mut result = Vec::new();
    file.take(limit + 1).read_to_end(&mut result)?;
    ensure!(
        result.len() as u64 <= limit,
        "retained metadata exceeds limit"
    );
    Ok(result)
}

fn verify_with(
    release: &Path,
    prior: &Value,
    scope: &str,
    package: &Path,
    native: &Value,
    fetch: impl Fn(&str, u64) -> Result<Vec<u8>>,
) -> Result<bool> {
    let Some(receipt) = prior.get(RECEIPT) else {
        return Ok(false);
    };
    let expected = receipt
        .as_str()
        .context("invalid installed V2 target digest")?;
    ensure!(
        crate::host_update::model::hex(expected, 64)
            && release
                .file_name()
                .is_some_and(|name| name == format!("track-{expected}").as_str()),
        "retained V2 release directory differs from installed digest"
    );
    let version = prior["version"]
        .as_str()
        .filter(|value| crate::host_update::model::identifier(value))
        .context("invalid retained release version")?;
    let uri = format!(
        "https://github.com/gethamster/oss-system/releases/download/v{}/{TARGET}.json",
        version.trim_start_matches('v')
    );
    let cached = release.join("retained-docker-target.json");
    let target_bytes = if cached.try_exists()? {
        bytes(&cached, crate::release_tracks::MAX_BYTES as u64)?
    } else {
        fetch(&uri, crate::release_tracks::MAX_BYTES as u64)?
    };
    ensure!(
        digest(target_bytes.as_slice())? == expected,
        "retained target differs from installed signed-track digest"
    );
    let target = docker_target::retained_target(&target_bytes)?;
    let mut distribution = target["distribution"].clone();
    distribution[RECEIPT] = json!(expected);
    ensure!(
        distribution == *prior,
        "retained target distribution differs from installation"
    );
    let binding = &target["components"]["agent"];
    ensure!(
        binding["source_commit"] == native["source"]["gitCommit"]
            && binding["source_commit"]
                .as_str()
                .is_some_and(|value| crate::host_update::model::hex(value, 40))
            && binding["version"]
                .as_str()
                .is_some_and(crate::host_update::model::identifier),
        "retained Agent source/version differs from authenticated target"
    );
    let artifact: crate::release_tracks::Artifact =
        serde_json::from_value(binding["artifact"].clone())?;
    artifact.validate()?;
    let prefix = format!(
        "{scope}/{}",
        package
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid retained package name")?
    );
    let image = format!("{scope}/core/discover");
    let placement = binding["placements"]
        .as_array()
        .context("retained Agent placements missing")?
        .iter()
        .find(|entry| {
            entry["image"] == image
                && entry["tree"]["archiveRoot"] == prefix
                && entry["tree"]["imageRoot"] == "opt/system-agent"
        })
        .context("retained Agent package has no authenticated image placement")?;
    let archive_path = release.join(format!("retained-agent-{}.tar.gz", artifact.sha256));
    if !archive_path.try_exists()? {
        let content = fetch(&artifact.uri, artifact.bytes)?;
        ensure!(
            content.len() as u64 == artifact.bytes
                && digest(content.as_slice())? == artifact.sha256,
            "retained Agent archive differs from authenticated target"
        );
        archive::private_write(&archive_path, &content)?;
    }
    archive::verify(&archive_path, &binding["artifact"])?;
    verify_tree(&archive_path, &prefix, package, &placement["tree"])?;
    if !cached.try_exists()? {
        archive::private_write(&cached, &target_bytes)?;
    }
    Ok(true)
}

fn verify_tree(archive: &Path, prefix: &str, package: &Path, expected: &Value) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut child = Command::new("gzip")
        .args(["-dc"])
        .arg(archive)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| {
        let mut tar = tar::Archive::new(
            child
                .stdout
                .take()
                .context("cannot read retained component archive")?,
        );
        let mut seen = BTreeSet::new();
        let mut entries = BTreeMap::new();
        let mut members = BTreeSet::new();
        let mut total = 0u64;
        let mut count = 0u64;
        for item in tar.entries()? {
            let mut entry = item?;
            let path = entry.path()?.into_owned();
            ensure!(
                path.components()
                    .all(|part| matches!(part, Component::Normal(_)))
                    && seen.insert(path.clone())
                    && seen.len() <= 300_000,
                "invalid retained component archive member"
            );
            let mode = entry.header().mode()?;
            ensure!(
                mode <= 0o777
                    && (entry.header().entry_type().is_file()
                        || entry.header().entry_type().is_dir()),
                "retained component archive contains special files"
            );
            total = total
                .checked_add(entry.size())
                .context("retained archive size overflow")?;
            ensure!(
                total <= 8 * 1024 * 1024 * 1024,
                "retained component archive exceeds limit"
            );
            let Ok(relative) = path.strip_prefix(prefix) else {
                continue;
            };
            let destination = package.join(relative);
            ensure!(
                canonical(&destination)? == destination,
                "retained package path differs"
            );
            let metadata = fs::symlink_metadata(&destination)?;
            ensure!(
                metadata.permissions().mode() & 0o777 == mode,
                "retained package mode differs from component archive"
            );
            members.insert(
                Path::new(
                    package
                        .file_name()
                        .context("retained package name missing")?,
                )
                .join(relative),
            );
            if relative.as_os_str().is_empty() {
                ensure!(
                    metadata.is_dir(),
                    "retained package root must be a directory"
                );
                continue;
            }
            let record = if entry.header().entry_type().is_dir() {
                ensure!(metadata.is_dir(), "retained package directory differs");
                json!({"kind":"directory","mode":mode})
            } else {
                ensure!(
                    metadata.is_file() && metadata.len() == entry.size(),
                    "retained package file size differs"
                );
                let sha = digest(&mut entry)?;
                ensure!(
                    digest(fs::File::open(&destination)?)? == sha,
                    "retained package file differs from component archive"
                );
                count += 1;
                json!({"kind":"file","mode":mode,"sha256":sha,"bytes":metadata.len()})
            };
            entries.insert(
                relative
                    .to_str()
                    .context("non-UTF8 retained package path")?
                    .to_owned(),
                record,
            );
        }
        exact_members(package, &members)?;
        let encoded = serde_json::to_vec(&entries)?;
        let size: u64 = entries
            .values()
            .filter_map(|value| value["bytes"].as_u64())
            .sum();
        ensure!(
            count > 0
                && expected["fileCount"] == count
                && expected["bytes"] == size
                && expected["sha256"] == digest(encoded.as_slice())?,
            "retained package tree differs from authenticated image placement"
        );
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    ensure!(
        status.success(),
        "cannot decompress retained component archive"
    );
    Ok(())
}

#[cfg(test)]
#[path = "apps_retained_docker_v2_tests.rs"]
mod tests;
