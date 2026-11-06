//! Acquire a signed native installation before any application process is started.
use super::{
    model::{MAX_MANIFEST_BYTES, ReleaseManifest, github_asset, identifier},
    plan::validate_catalog,
    portable_source::GithubStorage,
    source::Storage,
    stage,
    state::State,
    verify::verify_envelope,
};
use crate::native_profile::paths;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct SignedInstall {
    pub catalog_path: PathBuf,
    pub envelope: Vec<u8>,
}

pub(super) fn acquire(version: &str, scope: &str, staging: &Path) -> Result<Option<SignedInstall>> {
    let source = GithubStorage::public(scope)?;
    acquire_from(
        version,
        scope,
        staging,
        &source,
        super::portable::PUBLIC_KEY,
        super::portable::platform(),
    )
}

fn acquire_from(
    version: &str,
    scope: &str,
    staging: &Path,
    source: &dyn Storage,
    public_key: &str,
    platform: &str,
) -> Result<Option<SignedInstall>> {
    ensure!(identifier(version), "invalid native release identity");
    validate_scope(scope)?;
    let uri = source.immutable_manifest_uri(version, "")?;
    let mut envelope = Vec::new();
    if !source.fetch_uri(&uri, MAX_MANIFEST_BYTES as u64, &mut envelope)? {
        return Ok(None);
    }
    let release = verified(&envelope, scope, Some(version), public_key, platform)?;
    // Authentication and platform binding precede even staging-directory creation.
    let staging = paths::state(staging, true)?;
    let state = State::new(&staging)?;
    let catalog_path = stage::acquire(
        source,
        &state,
        &release.catalog.uri,
        &release.catalog.sha256,
        release.catalog.bytes,
        None,
    )?;
    let bytes = read_regular(&catalog_path, MAX_MANIFEST_BYTES as u64)?
        .context("verified native catalog disappeared")?;
    let catalog = serde_json::from_slice(&bytes).context("invalid signed native catalog")?;
    validate_catalog(&catalog, &release)?;
    let catalog_path = stage::catalog(source, &state, &catalog, &release.artifacts, &staging)?;
    Ok(Some(SignedInstall {
        catalog_path,
        envelope,
    }))
}

pub(super) fn directory(root: &Path, scope: &str) -> Result<Option<SignedInstall>> {
    directory_with_key(
        root,
        scope,
        super::portable::PUBLIC_KEY,
        super::portable::platform(),
    )
}

fn directory_with_key(
    root: &Path,
    scope: &str,
    public_key: &str,
    platform: &str,
) -> Result<Option<SignedInstall>> {
    validate_scope(scope)?;
    let manifest = paths::under(root, &format!("system-update-{scope}-{platform}.json"))?;
    let Some(envelope) = read_regular(&manifest, MAX_MANIFEST_BYTES as u64)? else {
        return Ok(None);
    };
    let release = verified(&envelope, scope, None, public_key, platform)?;
    let (_, filename) = release_asset(&release.catalog.uri)?;
    let catalog_path = paths::under(root, filename)?;
    let bytes = read_regular(&catalog_path, MAX_MANIFEST_BYTES as u64)?
        .context("signed native catalog is absent")?;
    ensure!(
        bytes.len() as u64 == release.catalog.bytes && hash(&bytes) == release.catalog.sha256,
        "native catalog checksum or size differs from its signed release"
    );
    let catalog = serde_json::from_slice(&bytes).context("invalid signed native catalog")?;
    validate_catalog(&catalog, &release)?;
    Ok(Some(SignedInstall {
        catalog_path,
        envelope,
    }))
}

fn validate_scope(scope: &str) -> Result<()> {
    ensure!(
        matches!(scope, "local" | "standalone"),
        "invalid native installation scope"
    );
    Ok(())
}

pub(super) fn verified(
    envelope: &[u8],
    scope: &str,
    version: Option<&str>,
    public_key: &str,
    platform: &str,
) -> Result<ReleaseManifest> {
    let release = verify_envelope(envelope, public_key)?;
    ensure!(
        release.platform == platform && (platform != "darwin-arm64" || release.image.is_none()),
        "signed installation does not target this host platform"
    );
    ensure!(
        version.is_none_or(|version| release.release_id == version),
        "signed installation release identity differs from the requested release"
    );
    let (tag, filename) = release_asset(&release.catalog.uri)?;
    ensure!(
        tag == release.release_id && filename == format!("system-native-{scope}-{platform}.json"),
        "signed catalog scope or release identity differs from the installation"
    );
    Ok(release)
}

fn release_asset(uri: &str) -> Result<(&str, &str)> {
    if let Ok(key) = super::model::public_object(uri) {
        let (release, filename) = key
            .strip_prefix("releases/")
            .and_then(|path| path.split_once('/'))
            .context("native installation requires an immutable release asset")?;
        ensure!(
            identifier(release) && identifier(filename),
            "invalid native release asset identity"
        );
        Ok((release, filename))
    } else {
        github_asset(uri)
    }
}

fn read_regular(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "signed installation metadata must be a bounded regular file"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "signed installation metadata exceeds its byte bound"
    );
    Ok(Some(bytes))
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests;

/// The existing directory installer stores all immutable assets next to its catalog.
pub(super) struct DirectoryStorage {
    root: PathBuf,
}
impl DirectoryStorage {
    pub(super) fn new(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        ensure!(root.is_dir(), "native release directory is missing");
        Ok(Self { root })
    }
    fn copy(&self, name: &str, limit: u64, out: &mut dyn std::io::Write) -> Result<bool> {
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(paths::under(&self.root, name)?)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= limit,
            "native directory asset exceeds its bound"
        );
        ensure!(
            std::io::copy(&mut file.take(limit + 1), out)? == metadata.len(),
            "native directory asset changed while reading"
        );
        Ok(true)
    }
}
impl Storage for DirectoryStorage {
    fn fetch_uri(&self, uri: &str, limit: u64, out: &mut dyn std::io::Write) -> Result<bool> {
        let (_, asset) = release_asset(uri)?;
        self.copy(asset, limit, out)
    }
    fn fetch_tracks(&self, _: &str, limit: u64, out: &mut dyn std::io::Write) -> Result<bool> {
        self.copy("tracks.json", limit, out)
    }
    fn fetch(&self, _: &str, _: &str, _: u64, _: &mut dyn std::io::Write) -> Result<bool> {
        anyhow::bail!("native directory installation cannot read cloud objects")
    }
    fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
        anyhow::bail!("native directory installation cannot report to cloud storage")
    }
}
