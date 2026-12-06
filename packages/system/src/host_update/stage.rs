//! Content-addressed bounded staging; archives are streamed, never buffered in RAM.
use super::{
    model::{ArtifactPin, MAX_MANIFEST_BYTES, ReleaseManifest},
    plan::validate_catalog,
    source::Storage,
    state::State,
    verify::verify_envelope,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// The cache keeps the current and rollback releases' archives while it downloads the next
/// one, so it must hold about two full releases. A full native release is near 3 GiB (Linux,
/// December 2026), and a 3 GiB budget refused every update that brought more than about
/// 150 MiB of new artifacts. `reserve` still keeps the disk's own safety margin.
pub const CACHE_BUDGET: u64 = 16 * 1024 * 1024 * 1024;
pub struct Resolved {
    pub release: ReleaseManifest,
    pub catalog: Value,
}
pub(super) struct Verified {
    pub release: ReleaseManifest,
    bytes: Option<Vec<u8>>,
}
fn digest(path: &Path) -> Result<(String, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file(),
        "artifact cache entry must be a regular file"
    );
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut size = 0;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    Ok((format!("{:x}", hash.finalize()), size))
}
fn valid(path: &Path, sha: &str, bytes: u64) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(m.is_file(), "artifact cache entry must be a regular file");
            if m.len() != bytes {
                return Ok(false);
            }
            let actual = digest(path)?;
            Ok(actual == (sha.to_owned(), bytes))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn cache_dir(state: &State) -> Result<PathBuf> {
    let path = state.path("cache")?;
    crate::native_profile::paths::private_directory(&path)?;
    Ok(path)
}
pub(super) fn recover_downloads(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".download-")
        {
            ensure!(
                fs::symlink_metadata(entry.path())?.is_file(),
                "unexpected interrupted download type"
            );
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
fn used(path: &Path) -> Result<u64> {
    let mut size = 0u64;
    for e in fs::read_dir(path)? {
        let m = e?.metadata()?;
        ensure!(m.is_file(), "unexpected artifact cache entry");
        size = size
            .checked_add(m.len())
            .context("artifact cache accounting overflow")?;
    }
    Ok(size)
}
fn reserve(path: &Path, bytes: u64) -> Result<()> {
    let available = fs2::available_space(path).context("cannot inspect update disk capacity")?;
    ensure!(
        available >= bytes.saturating_add(512 * 1024 * 1024),
        "update disk has insufficient free capacity and safety reserve"
    );
    Ok(())
}

pub fn acquire(
    source: &dyn Storage,
    state: &State,
    uri: &str,
    sha: &str,
    bytes: u64,
    baked: Option<&Path>,
) -> Result<PathBuf> {
    ensure!(
        super::model::hex(sha, 64) && bytes > 0,
        "invalid artifact cache identity"
    );
    let cache = cache_dir(state)?;
    recover_downloads(&cache)?;
    let path = crate::native_profile::paths::under(&cache, sha)?;
    if valid(&path, sha, bytes)? {
        return Ok(path);
    }
    if path.exists() {
        fs::remove_file(&path)?;
    }
    ensure!(
        used(&cache)?
            .checked_add(bytes)
            .is_some_and(|n| n <= CACHE_BUDGET),
        "artifact cache budget reached; retain current and rollback releases before explicit cleanup"
    );
    reserve(&cache, bytes)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".download-")
        .tempfile_in(&cache)?;
    if let Some(baked) = baked.filter(|p| p.exists()) {
        ensure!(
            valid(baked, sha, bytes)?,
            "baked artifact identity mismatch"
        );
        std::io::copy(&mut File::open(baked)?, &mut temporary)?;
    } else {
        ensure!(
            source.fetch_uri(uri, bytes, &mut temporary)?,
            "signed artifact is not available"
        );
    }
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    ensure!(
        valid(temporary.path(), sha, bytes)?,
        "artifact checksum or size mismatch"
    );
    temporary.persist(&path).map_err(|e| e.error)?;
    File::open(cache)?.sync_all()?;
    Ok(path)
}
fn remember(state: &State, release: &ReleaseManifest, bytes: &[u8], pem: &str) -> Result<()> {
    let name = format!("release-{}.json", release.release_id);
    if let Some(old) = state.read::<Value>(&name)? {
        ensure!(
            verify_envelope(&serde_json::to_vec(&old)?, pem)? == *release,
            "immutable release identity was reused with a different payload"
        );
    }
    state.write(&name, &serde_json::from_slice::<Value>(bytes)?)
}
pub(super) fn cached_manifest(state: &State, id: &str, pem: &str) -> Result<Option<Verified>> {
    ensure!(
        super::model::identifier(id),
        "invalid cached release identity"
    );
    let Some(envelope) = state.read::<Value>(&format!("release-{id}.json"))? else {
        return Ok(None);
    };
    let mut verified = verify_bytes("", serde_json::to_vec(&envelope)?, pem)?;
    ensure!(
        verified.release.release_id == id,
        "cached release identity mismatch"
    );
    verified.bytes = None;
    Ok(Some(verified))
}
pub(super) fn active_cached_manifest(
    state: &State,
    id: &str,
    pem: &str,
) -> Result<Option<Verified>> {
    ensure!(
        super::model::identifier(id),
        "invalid cached release identity"
    );
    let Some(envelope) = state.read::<Value>(&format!("release-{id}.json"))? else {
        return Ok(None);
    };
    let bytes = serde_json::to_vec(&envelope)?;
    super::verify::verify_active_envelope(&bytes, pem)?;
    let mut manifest = verify_bytes("", bytes, pem)?;
    ensure!(
        manifest.release.release_id == id,
        "cached release identity mismatch"
    );
    manifest.bytes = None;
    Ok(Some(manifest))
}
pub fn cached(
    source: &dyn Storage,
    state: &State,
    id: &str,
    pem: &str,
    baked_catalog: &Path,
) -> Result<Option<Resolved>> {
    cached_manifest(state, id, pem)?
        .map(|verified| materialize(source, state, verified, pem, Some(baked_catalog)))
        .transpose()
}
pub(super) fn load(source: &dyn Storage, uri: &str, pem: &str) -> Result<Verified> {
    let mut bytes = Vec::new();
    ensure!(
        source.fetch_uri(uri, MAX_MANIFEST_BYTES as u64, &mut bytes)?,
        "signed release manifest is not available"
    );
    super::verify::verify_active_envelope(&bytes, pem)?;
    verify_bytes(uri, bytes, pem)
}
pub(super) fn verify_bytes(uri: &str, bytes: Vec<u8>, pem: &str) -> Result<Verified> {
    ensure!(
        bytes.len() <= MAX_MANIFEST_BYTES,
        "release envelope exceeds bound"
    );
    let release = verify_envelope(&bytes, pem)?;
    if let Ok((tag, _)) = super::model::github_asset(uri) {
        ensure!(
            release.release_id == tag,
            "immutable release object identity mismatch"
        );
    }
    Ok(Verified {
        release,
        bytes: Some(bytes),
    })
}
pub fn resolve(source: &dyn Storage, state: &State, uri: &str, pem: &str) -> Result<Resolved> {
    materialize(source, state, load(source, uri, pem)?, pem, None)
}
pub(super) fn materialize(
    source: &dyn Storage,
    state: &State,
    verified: Verified,
    pem: &str,
    baked_catalog: Option<&Path>,
) -> Result<Resolved> {
    let Verified { release, bytes } = verified;
    let baked = match baked_catalog {
        Some(path) if valid(path, &release.catalog.sha256, release.catalog.bytes)? => Some(path),
        _ => None,
    };
    let path: std::borrow::Cow<'_, Path> = match baked {
        Some(path) => std::borrow::Cow::Borrowed(path),
        None => std::borrow::Cow::Owned(acquire(
            source,
            state,
            &release.catalog.uri,
            &release.catalog.sha256,
            release.catalog.bytes,
            None,
        )?),
    };
    let catalog: Value = serde_json::from_slice(&fs::read(path.as_ref())?)?;
    validate_catalog(&catalog, &release)?;
    if let Some(bytes) = bytes {
        remember(state, &release, &bytes, pem)?;
    }
    Ok(Resolved { release, catalog })
}
pub fn baked(
    state: &State,
    release_dir: &Path,
    catalog_path: &Path,
    pem: &str,
) -> Result<Resolved> {
    let envelope = crate::native_profile::paths::under(release_dir, "manifest.json")?;
    ensure!(
        fs::metadata(&envelope)?.len() <= MAX_MANIFEST_BYTES as u64,
        "baked release envelope exceeds bound"
    );
    let bytes = fs::read(envelope)?;
    let release = verify_envelope(&bytes, pem)?;
    ensure!(
        valid(catalog_path, &release.catalog.sha256, release.catalog.bytes)?,
        "baked catalog identity mismatch"
    );
    let catalog: Value = serde_json::from_slice(&fs::read(catalog_path)?)?;
    validate_catalog(&catalog, &release)?;
    remember(state, &release, &bytes, pem)?;
    Ok(Resolved { release, catalog })
}
pub fn catalog(
    source: &dyn Storage,
    state: &State,
    catalog: &Value,
    pins: &BTreeMap<String, ArtifactPin>,
    release_dir: &Path,
) -> Result<PathBuf> {
    let artifacts = catalog["profile"]["artifacts"]
        .as_object()
        .context("native artifact map missing")?;
    ensure!(
        artifacts.len() == pins.len(),
        "selected artifact provenance is incomplete"
    );
    let total = pins.values().try_fold(0u64, |n, p| {
        n.checked_add(p.bytes).context("artifact size overflow")
    })?;
    ensure!(
        total <= CACHE_BUDGET,
        "selected distribution exceeds bounded native cache"
    );
    let staged = state.path("staged")?;
    crate::native_profile::paths::private_directory(&staged)?;
    let bytes = serde_json::to_vec(catalog)?;
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let target = crate::native_profile::paths::under(&staged, &sha)?;
    crate::native_profile::paths::private_directory(&target)?;
    for (id, item) in artifacts {
        let pin = pins
            .get(id)
            .context("selected artifact provenance missing")?;
        ensure!(
            item["sha256"] == pin.sha256
                && item["sourceCommit"] == pin.source_commit
                && item["bytes"].as_u64() == Some(pin.bytes),
            "selected catalog differs from verified artifact provenance"
        );
        let filename = item["archive"]
            .as_str()
            .context("artifact filename missing")?;
        let destination = crate::native_profile::paths::under(&target, filename)?;
        if valid(&destination, &pin.sha256, pin.bytes)? {
            continue;
        }
        let baked = crate::native_profile::paths::under(release_dir, filename)?;
        // A newer release can reuse a filename; only use the baked file when it matches.
        let baked = if valid(&baked, &pin.sha256, pin.bytes)? {
            Some(baked.as_path())
        } else {
            None
        };
        let cached = acquire(source, state, &pin.uri, &pin.sha256, pin.bytes, baked)?;
        if let Some(parent) = destination.parent() {
            crate::native_profile::paths::private_directory(parent)?;
        }
        if destination.exists() {
            fs::remove_file(&destination)?;
        }
        fs::hard_link(cached, destination)?;
    }
    let path = target.join("catalog.json");
    let mut temp = tempfile::NamedTempFile::new_in(&target)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|e| e.error)?;
    File::open(target)?.sync_all()?;
    Ok(path)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    struct Source {
        bytes: Vec<u8>,
        calls: Cell<usize>,
    }
    impl Storage for Source {
        fn fetch(&self, _: &str, _: &str, _: u64, w: &mut dyn Write) -> Result<bool> {
            self.calls.set(self.calls.get() + 1);
            w.write_all(&self.bytes)?;
            Ok(true)
        }
        fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
            Ok(())
        }
    }
    #[test]
    fn verifies_stream_and_rechecks_cache_before_reuse() {
        let temp = tempfile::tempdir().expect("temp");
        let state = State::new(&temp.path().canonicalize().expect("canonical")).expect("state");
        let source = Source {
            bytes: b"verified".to_vec(),
            calls: Cell::new(0),
        };
        let sha = format!("{:x}", Sha256::digest(&source.bytes));
        let path = acquire(
            &source,
            &state,
            "gs://system-test-system-artifacts/r/a",
            &sha,
            8,
            None,
        )
        .expect("acquire");
        assert_eq!(source.calls.get(), 1);
        acquire(
            &source,
            &state,
            "gs://system-test-system-artifacts/r/a",
            &sha,
            8,
            None,
        )
        .expect("cached");
        assert_eq!(source.calls.get(), 1);
        fs::write(&path, b"tampered").expect("tamper");
        acquire(
            &source,
            &state,
            "gs://system-test-system-artifacts/r/a",
            &sha,
            8,
            None,
        )
        .expect("refetch");
        assert_eq!(source.calls.get(), 2);
        assert!(
            acquire(
                &source,
                &state,
                "gs://system-test-system-artifacts/r/a",
                &"0".repeat(64),
                8,
                None
            )
            .is_err()
        );
        assert!(
            acquire(
                &source,
                &state,
                "gs://system-test-system-artifacts/r/a",
                &sha,
                7,
                None
            )
            .is_err()
        );
    }
    #[test]
    fn validated_raw_cache_hit_bypasses_full_cache_admission() {
        let temp = tempfile::tempdir().expect("temp");
        let state = State::new(&temp.path().canonicalize().expect("canonical")).expect("state");
        let source = Source {
            bytes: b"verified".to_vec(),
            calls: Cell::new(0),
        };
        let cache = cache_dir(&state).expect("cache");
        let filler = cache.join("f".repeat(64));
        File::create(&filler)
            .expect("filler")
            .set_len(CACHE_BUDGET)
            .expect("sparse full cache");
        let sha = format!("{:x}", Sha256::digest(&source.bytes));
        let path = cache.join(&sha);
        fs::write(&path, &source.bytes).expect("cached artifact");
        assert_eq!(
            acquire(
                &source,
                &state,
                "gs://system-test-system-artifacts/r/a",
                &sha,
                8,
                None,
            )
            .expect("validated cache hit"),
            path
        );
        fs::write(&path, b"tampered").expect("tamper");
        assert!(
            acquire(
                &source,
                &state,
                "gs://system-test-system-artifacts/r/a",
                &sha,
                8,
                None,
            )
            .is_err()
        );
        assert_eq!(source.calls.get(), 0);
        assert_eq!(
            fs::metadata(filler).expect("retained filler").len(),
            CACHE_BUDGET
        );
    }
    #[test]
    fn does_not_download_beyond_cache_budget() {
        let t = tempfile::tempdir().expect("temp");
        let state = State::new(&t.path().canonicalize().expect("canonical")).expect("state");
        let source = Source {
            bytes: vec![],
            calls: Cell::new(0),
        };
        assert!(
            acquire(
                &source,
                &state,
                "gs://system-test-system-artifacts/r/a",
                &"a".repeat(64),
                CACHE_BUDGET + 1,
                None
            )
            .is_err()
        );
        assert_eq!(source.calls.get(), 0);
    }
}
