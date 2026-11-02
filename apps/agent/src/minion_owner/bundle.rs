//! Verified credential-free runtime payload for operator-pinned generic guests.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    source_commit: String,
    files: BTreeMap<String, String>,
}

pub(super) struct Prepared {
    directory: std::path::PathBuf,
    payload: std::path::PathBuf,
}
impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}
impl Prepared {
    /// The verified runtime tree, uploaded to `/sandbox/.system-runtime`.
    pub fn payload(&self) -> &Path {
        &self.payload
    }
}

fn allowed(path: &str) -> bool {
    !path.starts_with('/')
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
        && (matches!(path, "entry.sh" | "bin/system-agent" | "bin/rg")
            || path.starts_with("chief/.adam/")
            || path.starts_with("minion/.adam/"))
}

pub(super) fn prepare(source: &Path, runtime: &Path) -> Result<Prepared> {
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(source.join("manifest.json"))?)?;
    ensure!(
        manifest.schema_version == 1
            && manifest.source_commit.len() == 40
            && manifest
                .source_commit
                .bytes()
                .all(|v| v.is_ascii_hexdigit())
            && manifest.files.len() <= 2000,
        "invalid runtime bundle manifest"
    );
    for required in ["entry.sh", "bin/system-agent", "bin/rg"] {
        ensure!(
            manifest.files.contains_key(required),
            "runtime bundle lacks {required}"
        );
    }
    use std::os::unix::fs::DirBuilderExt;
    let directory = runtime.join(format!(".runtime-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
    let payload = directory.join(".system-runtime");
    std::fs::create_dir(&payload)?;
    let prepared = Prepared { directory, payload };
    let source = source.canonicalize()?;
    let mut total = 0usize;
    for (name, expected) in &manifest.files {
        ensure!(allowed(name), "unsupported runtime payload path");
        let path = source.join(name);
        ensure!(
            std::fs::symlink_metadata(&path)?.is_file()
                && path.canonicalize()?.starts_with(&source),
            "runtime payload must be a regular file"
        );
        let bytes = std::fs::read(&path)?;
        total = total
            .checked_add(bytes.len())
            .context("runtime bundle size")?;
        ensure!(
            total <= 512 * 1024 * 1024 && format!("{:x}", Sha256::digest(&bytes)) == *expected,
            "runtime payload checksum or size differs"
        );
        let target = prepared.payload.join(name);
        std::fs::create_dir_all(target.parent().context("runtime payload parent")?)?;
        std::fs::write(target, bytes)?;
    }
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn payload_is_limited_to_runtime_files() {
        for path in [
            "../credentials",
            "bin/../../secret",
            "/tmp/entry.sh",
            "identity.json",
            "bin/tool",
            "chief/.adam/../secret",
        ] {
            assert!(!allowed(path), "{path}");
        }
        assert!(allowed("chief/.adam/manifest.json"));
        assert!(allowed("bin/system-agent"));
        assert!(!allowed("bin/system-minion"));
    }

    #[test]
    fn verified_bundle_uses_one_binary_for_both_authored_roles() {
        let source = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let files: BTreeMap<_, _> = [
            ("entry.sh", "#!/bin/sh\nexec bin/system-agent serve\n"),
            ("bin/system-agent", "single agent runtime"),
            ("bin/rg", "search helper"),
            ("chief/.adam/manifest.json", "discovery definition"),
            ("minion/.adam/manifest.json", "delivery definition"),
        ]
        .into_iter()
        .map(|(name, content)| {
            let path = source.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
            (
                name.to_owned(),
                format!("{:x}", Sha256::digest(content.as_bytes())),
            )
        })
        .collect();
        std::fs::write(
            source.path().join("manifest.json"),
            serde_json::to_vec(
                &serde_json::json!({"schemaVersion":1,"sourceCommit":"a".repeat(40),"files":files}),
            )
            .unwrap(),
        )
        .unwrap();
        let prepared = prepare(source.path(), runtime.path()).unwrap();
        assert!(prepared.payload.join("bin/system-agent").is_file());
        assert!(!prepared.payload.join("bin/system-minion").exists());
        assert!(prepared.payload.join("chief/.adam/manifest.json").is_file());
        assert!(
            prepared
                .payload
                .join("minion/.adam/manifest.json")
                .is_file()
        );
    }
}
