use super::*;
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    _root: tempfile::TempDir,
    release: std::path::PathBuf,
    prior: Value,
    native: Value,
    target: Vec<u8>,
    archive: Vec<u8>,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let staging = root_path.join("input/local/package");
        fs::create_dir_all(staging.join("bin")).unwrap();
        let native = json!({"source":{"gitCommit":"aa63c0af0c7d8f0a62f13b98afbb0590a829774c"},"application":{"revision":"source:old"}});
        fs::write(
            staging.join("manifest.json"),
            serde_json::to_vec(&native).unwrap(),
        )
        .unwrap();
        fs::write(
            staging.join("bin/native_package.py"),
            b"# qualified owning verifier\n",
        )
        .unwrap();
        for path in [&staging, &staging.join("bin")] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for path in [
            staging.join("manifest.json"),
            staging.join("bin/native_package.py"),
        ] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let mut records = BTreeMap::new();
        records.insert("bin", json!({"kind":"directory","mode":0o755}));
        for name in ["manifest.json", "bin/native_package.py"] {
            let data = fs::read(staging.join(name)).unwrap();
            records.insert(name, json!({"kind":"file","mode":0o644,"bytes":data.len(),"sha256":digest(data.as_slice()).unwrap()}));
        }
        let encoded = serde_json::to_vec(&records).unwrap();
        let size: u64 = records
            .values()
            .filter_map(|row| row["bytes"].as_u64())
            .sum();
        let tar_path = root_path.join("component.tar");
        let mut tar = tar::Builder::new(fs::File::create(&tar_path).unwrap());
        for name in ["local", "local/package", "local/package/bin"] {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_mode(0o755);
            header.set_size(0);
            header.set_cksum();
            tar.append_data(&mut header, name, std::io::empty())
                .unwrap();
        }
        for name in ["manifest.json", "bin/native_package.py"] {
            let data = fs::read(staging.join(name)).unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(data.len() as u64);
            header.set_cksum();
            tar.append_data(
                &mut header,
                format!("local/package/{name}"),
                data.as_slice(),
            )
            .unwrap();
        }
        tar.finish().unwrap();
        drop(tar);
        let archive = Command::new("gzip")
            .arg("-c")
            .arg(&tar_path)
            .output()
            .unwrap();
        assert!(archive.status.success());
        let artifact = json!({"uri":"https://github.com/gethamster/oss-system/releases/download/v0.1.14-tracks.1/agent.tar.gz","bytes":archive.stdout.len(),"sha256":digest(archive.stdout.as_slice()).unwrap()});
        // The published .1 shape has only image/imageId, without legacy carrier claims.
        let distribution = json!({"schemaVersion":1,"repository":"gethamster/system","compositionProfile":"host-docker","version":"0.1.14-tracks.1",
            "images":{"local/core/discover":{"image":format!("us-central1-docker.pkg.dev/test-platform/dashboard/system-local-discover-local@sha256:{}","a".repeat(64)),"imageId":format!("sha256:{}","b".repeat(64))}},
            "applications":{"agent":{"local":{"sourceCommit":native["source"]["gitCommit"]}}}});
        let target = json!({"schemaVersion":2,"distribution":distribution,"components":{"agent":{"version":"aa63c0af0c7d8f0a62f13b98afbb0590a829774c","source_commit":native["source"]["gitCommit"],"artifact":artifact,
            "placements":[{"image":"local/core/discover","tree":{"archiveRoot":"local/package","imageRoot":"opt/system-agent","fileCount":2,"bytes":size,"sha256":digest(encoded.as_slice()).unwrap()}}]}}});
        let target = serde_json::to_vec(&target).unwrap();
        let sha = digest(target.as_slice()).unwrap();
        let release = root_path.join(format!("track-{sha}"));
        fs::create_dir_all(release.join("native")).unwrap();
        fs::rename(&staging, release.join("native/package")).unwrap();
        let mut prior = distribution;
        prior[RECEIPT] = json!(sha);
        Self {
            _root: root,
            release,
            prior,
            native,
            target,
            archive: archive.stdout,
        }
    }
    fn verify(&self) -> Result<bool> {
        self.verify_target(&self.target)
    }
    fn verify_target(&self, target: &[u8]) -> Result<bool> {
        verify_with(
            &self.release,
            &self.prior,
            "local",
            &self.release.join("native/package"),
            &self.native,
            |uri, limit| {
                if uri.ends_with("/docker-linux-arm64.json") {
                    anyhow::ensure!(
                        uri == "https://github.com/gethamster/oss-system/releases/download/v0.1.14-tracks.1/docker-linux-arm64.json",
                        "unexpected target URI"
                    );
                    assert_eq!(limit, crate::release_tracks::MAX_BYTES as u64);
                    Ok(target.to_vec())
                } else {
                    assert_eq!(
                        uri,
                        "https://github.com/gethamster/oss-system/releases/download/v0.1.14-tracks.1/agent.tar.gz"
                    );
                    let _ = limit;
                    Ok(self.archive.clone())
                }
            },
        )
    }
}

#[test]
fn published_v2_shape_uses_installed_signed_target_digest() -> Result<()> {
    let f = Fixture::new();
    assert!(f.verify()?);
    assert!(f.release.join("retained-docker-target.json").is_file());
    // A later unavailable feed cannot invalidate previously authenticated bytes.
    assert!(verify_with(
        &f.release,
        &f.prior,
        "local",
        &f.release.join("native/package"),
        &f.native,
        |_, _| anyhow::bail!("offline")
    )?);
    Ok(())
}

#[test]
fn target_tampering_or_missing_trust_anchor_never_falls_back() {
    let f = Fixture::new();
    let mut changed = f.target.clone();
    changed.push(b' ');
    assert!(f.verify_target(&changed).is_err());
    let mut prior = f.prior.clone();
    prior[RECEIPT] = Value::Null;
    assert!(
        verify_with(
            &f.release,
            &prior,
            "local",
            &f.release.join("native/package"),
            &f.native,
            |_, _| unreachable!()
        )
        .is_err()
    );
    let mut legacy = f.prior.clone();
    legacy.as_object_mut().unwrap().remove(RECEIPT);
    assert!(
        !verify_with(
            &f.release,
            &legacy,
            "local",
            &f.release.join("native/package"),
            &f.native,
            |_, _| unreachable!()
        )
        .unwrap()
    );
}

#[test]
fn retained_image_distribution_and_owner_cannot_change() {
    for pointer in [
        "/images/local~1core~1discover/imageId",
        "/images/local~1core~1discover/image",
        "/version",
    ] {
        let f = Fixture::new();
        let mut prior = f.prior.clone();
        *prior.pointer_mut(pointer).unwrap() = json!("foreign");
        assert!(
            verify_with(
                &f.release,
                &prior,
                "local",
                &f.release.join("native/package"),
                &f.native,
                |_, _| Ok(f.target.clone())
            )
            .is_err()
        );
    }
    let f = Fixture::new();
    let mut native = f.native.clone();
    native["source"]["gitCommit"] = json!("e".repeat(40));
    assert!(
        verify_with(
            &f.release,
            &f.prior,
            "local",
            &f.release.join("native/package"),
            &native,
            |_, _| Ok(f.target.clone())
        )
        .is_err()
    );
}

#[test]
fn retained_archive_and_live_package_must_match_bound_placement() {
    let mut f = Fixture::new();
    f.archive.push(0);
    assert!(f.verify().is_err());
    let f = Fixture::new();
    fs::write(
        f.release.join("native/package/manifest.json"),
        b"changed owner",
    )
    .unwrap();
    assert!(f.verify().is_err());
    let f = Fixture::new();
    fs::write(f.release.join("native/package/extra.py"), b"unarchived").unwrap();
    assert!(f.verify().is_err());
    let f = Fixture::new();
    fs::set_permissions(
        f.release.join("native/package/manifest.json"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert!(f.verify().is_err());
}

#[test]
fn cached_target_or_archive_tampering_holds() {
    let f = Fixture::new();
    assert!(f.verify().unwrap());
    fs::write(f.release.join("retained-docker-target.json"), b"{}").unwrap();
    assert!(f.verify().is_err());
    let f = Fixture::new();
    assert!(f.verify().unwrap());
    let cached = fs::read_dir(&f.release)
        .unwrap()
        .map(|item| item.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("retained-agent-")
        })
        .unwrap();
    fs::write(cached, b"changed").unwrap();
    assert!(f.verify().is_err());
}

#[test]
fn authenticated_target_still_requires_valid_schema_and_exact_placement() {
    for (pointer, change) in [
        ("/schemaVersion", json!(1)),
        (
            "/components/agent/placements/0/tree/archiveRoot",
            json!("other/package"),
        ),
        (
            "/components/agent/placements/0/tree/imageRoot",
            json!("opt/other"),
        ),
        ("/components/agent/placements/0/tree/fileCount", json!(3)),
        ("/components/agent/placements/0/tree/bytes", json!(1)),
        (
            "/components/agent/placements/0/tree/sha256",
            json!("0".repeat(64)),
        ),
    ] {
        let mut f = Fixture::new();
        let mut target: Value = serde_json::from_slice(&f.target).unwrap();
        *target.pointer_mut(pointer).unwrap() = change;
        f.target = serde_json::to_vec(&target).unwrap();
        let hash = digest(f.target.as_slice()).unwrap();
        let release = f.release.parent().unwrap().join(format!("track-{hash}"));
        fs::rename(&f.release, &release).unwrap();
        f.release = release;
        f.prior[RECEIPT] = json!(hash);
        assert!(f.verify().is_err(), "accepted {pointer}");
    }
}

/// Explicit read-only qualification copies only immutable package files into a temporary
/// release. The original installation, its credentials and its runtime are never changed.
#[test]
#[ignore = "requires explicit retained release, target and logical archive paths"]
fn published_v014_real_target_proves_retained_owner() -> Result<()> {
    fn env(name: &str) -> Result<std::path::PathBuf> {
        Ok(std::env::var_os(name).context(name.to_owned())?.into())
    }
    let original = env("SYSTEM_RETAINED_V2_RELEASE")?;
    let target = fs::read(env("SYSTEM_RETAINED_V2_TARGET")?)?;
    let logical = fs::read(env("SYSTEM_RETAINED_V2_ARCHIVE")?)?;
    let prior: Value =
        serde_json::from_slice(&fs::read(original.join("distribution-manifest.json"))?)?;
    ensure!(
        prior["version"] == "0.1.14-tracks.1",
        "expected the published .1 release"
    );
    ensure!(
        prior["images"]["local/core/discover"]
            .as_object()
            .is_some_and(|image| image.len() == 2),
        "expected actual V2 carrier shape"
    );
    let package = fs::read_dir(original.join("native"))?
        .next()
        .context("no installed package")??
        .path();
    let native: Value = serde_json::from_slice(&fs::read(package.join("manifest.json"))?)?;
    let temp = tempfile::tempdir()?;
    let release = temp
        .path()
        .canonicalize()?
        .join(original.file_name().context("release name missing")?);
    let copied = release
        .join("native")
        .join(package.file_name().context("package name missing")?);
    fn copy(source: &Path, dest: &Path) -> Result<()> {
        fs::create_dir_all(dest)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let path = entry.path();
            let to = dest.join(entry.file_name());
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                !metadata.file_type().is_symlink(),
                "unexpected package symlink"
            );
            if metadata.is_dir() {
                copy(&path, &to)?;
            } else {
                fs::hard_link(path, to)?;
            }
        }
        fs::set_permissions(dest, fs::metadata(source)?.permissions())?;
        Ok(())
    }
    copy(&package, &copied)?;
    assert!(verify_with(
        &release,
        &prior,
        "local",
        &copied,
        &native,
        |uri, _| {
            Ok(if uri.ends_with("/docker-linux-arm64.json") {
                target.clone()
            } else {
                logical.clone()
            })
        }
    )?);
    Ok(())
}
