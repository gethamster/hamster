//! Collect unreferenced updater-owned content before acquisition and after durable selection.
use super::{
    engine::Engine,
    model::hex,
    state::{Applied, Journal},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path};
fn remove_children(root: &Path, keep: &BTreeSet<String>, directories: bool) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    ensure!(
        fs::symlink_metadata(root)?.is_dir(),
        "updater cache root must be a real directory"
    );
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("invalid updater cache entry")?;
        ensure!(
            hex(name, 64),
            "unrecognized updater cache entry; cleanup held"
        );
        let metadata = fs::symlink_metadata(entry.path())?;
        ensure!(
            !metadata.file_type().is_symlink() && metadata.is_dir() == directories,
            "unexpected updater cache type"
        );
        if !keep.contains(name) {
            if directories {
                fs::remove_dir_all(entry.path())?
            } else {
                fs::remove_file(entry.path())?
            }
        }
    }
    Ok(())
}
impl Engine<'_> {
    pub(super) fn cleanup(&self) -> Result<()> {
        self.cleanup_candidates(&[])
    }
    pub(super) fn cleanup_candidates(
        &self,
        candidates: &[&super::model::ReleaseManifest],
    ) -> Result<()> {
        let selection = self.state.selection()?;
        let journal = self.state.read::<Journal>("journal.json")?;
        let mut installed: Vec<&Applied> =
            [selection.current.as_ref(), selection.previous.as_ref()]
                .into_iter()
                .flatten()
                .collect();
        if let Some(journal) = &journal {
            installed.push(&journal.proposed);
            installed.extend(
                [
                    journal.before.current.as_ref(),
                    journal.before.previous.as_ref(),
                ]
                .into_iter()
                .flatten(),
            );
        }
        let mut artifacts = BTreeSet::new();
        let mut catalogs = BTreeSet::new();
        let mut records = BTreeSet::new();
        let mut candidate_artifacts = BTreeSet::new();
        for release in candidates {
            records.insert(release.release_id.clone());
            artifacts.insert(release.catalog.sha256.clone());
            catalogs.insert(release.catalog.sha256.clone());
            candidate_artifacts.extend(release.artifacts.values().map(|pin| pin.sha256.clone()));
        }
        artifacts.extend(candidate_artifacts.iter().cloned());
        for applied in &installed {
            artifacts.extend(applied.artifacts.values().map(|p| p.sha256.clone()));
            catalogs.insert(format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&applied.catalog)?)
            ));
            records.insert(applied.release_id.clone());
        }
        records.extend(selection.pins.values().cloned());
        for (release, artifact) in self.reader_references()? {
            records.insert(release);
            artifacts.insert(artifact.sha256);
        }
        // Keep a signed source for each artifact in every retained selection.
        let mut required = installed
            .iter()
            .flat_map(|a| a.artifacts.iter())
            .collect::<Vec<_>>();
        let mut manifests = Vec::new();
        for entry in fs::read_dir(&self.state.root)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str().map(str::to_owned) else {
                continue;
            };
            if !name.starts_with("release-") || !name.ends_with(".json") {
                continue;
            }
            let value = self
                .state
                .read::<Value>(&name)?
                .context("release receipt missing")?;
            let release = super::verify::verify_envelope(&serde_json::to_vec(&value)?, &self.pem)?;
            if required
                .iter()
                .any(|(id, pin)| release.artifacts.get(*id) == Some(*pin))
            {
                records.insert(release.release_id.clone());
                required.retain(|(id, pin)| release.artifacts.get(*id) != Some(*pin));
            }
            manifests.push((name, release));
        }
        ensure!(
            required.is_empty(),
            "retained selection lacks signed provenance"
        );
        for (_, release) in &manifests {
            if records.contains(&release.release_id) {
                artifacts.insert(release.catalog.sha256.clone());
            }
            for (id, target) in &selection.pins {
                if target == &release.release_id
                    && let Some(pin) = release.artifacts.get(id)
                {
                    artifacts.insert(pin.sha256.clone());
                }
            }
        }
        // Composed catalogs have a derived digest, not a signed catalog digest.
        // Preserve already staged candidates by their signed artifact roots too.
        let staged = self.state.path("staged")?;
        if !candidate_artifacts.is_empty() && staged.exists() {
            for entry in fs::read_dir(&staged)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_str().context("invalid staged catalog entry")?;
                ensure!(
                    hex(name, 64) && entry.file_type()?.is_dir(),
                    "unexpected staged catalog entry"
                );
                let path = entry.path().join("catalog.json");
                if !path.exists() {
                    continue;
                }
                let catalog: Value = serde_json::from_slice(&fs::read(path)?)?;
                let pins = catalog["profile"]["artifacts"]
                    .as_object()
                    .context("staged artifact map missing")?;
                if !pins.is_empty()
                    && pins.values().all(|pin| {
                        pin["sha256"]
                            .as_str()
                            .is_some_and(|sha| artifacts.contains(sha))
                    })
                    && pins.values().any(|pin| {
                        pin["sha256"]
                            .as_str()
                            .is_some_and(|sha| candidate_artifacts.contains(sha))
                    })
                {
                    catalogs.insert(name.to_owned());
                }
            }
        }
        self.host.cleanup(&artifacts)?;
        let cache = self.state.path("cache")?;
        if cache.exists() {
            ensure!(
                fs::symlink_metadata(&cache)?.is_dir(),
                "updater cache root must be a real directory"
            );
            super::stage::recover_downloads(&cache)?;
        }
        remove_children(&cache, &artifacts, false)?;
        remove_children(&self.state.path("staged")?, &catalogs, true)?;
        // Keep prepared artifacts for current and previous selections, pins, readers,
        // journals, and active acquisition candidates.
        remove_children(&self.state.path("prepared/artifacts")?, &artifacts, true)?;
        for (name, release) in manifests {
            if !records.contains(&release.release_id) {
                self.state.remove(&name)?;
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_unreferenced_digest_children_are_removed() {
        let t = tempfile::tempdir().expect("temp");
        let root = t.path();
        let keep = "a".repeat(64);
        let old = "b".repeat(64);
        fs::write(root.join(&keep), b"keep").expect("keep");
        fs::write(root.join(&old), b"old").expect("old");
        remove_children(root, &BTreeSet::from([keep.clone()]), false).expect("prune");
        assert!(root.join(&keep).is_file());
        assert!(!root.join(old).exists());
        fs::write(root.join("unrelated"), b"private").expect("unrelated");
        assert!(remove_children(root, &BTreeSet::new(), false).is_err());
        assert!(root.join("unrelated").is_file());
    }
}
