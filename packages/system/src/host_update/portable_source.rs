//! Download signed native releases without requiring a cloud service account.
use super::{
    model::{github_asset, identifier},
    source::Storage,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const MIN_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(3600);
const METADATA_LIMIT: u64 = 64 * 1024;
const CHUNK_BYTES: usize = 64 * 1024;
const RELEASE_LIST_LIMIT: u64 = 8 * 1024 * 1024;

// Large verified archives need more time without allowing an unbounded transfer.
fn download_timeout(bytes: u64) -> Duration {
    MIN_DOWNLOAD_TIMEOUT
        .saturating_add(Duration::from_secs(bytes.div_ceil(1024 * 1024)))
        .min(MAX_DOWNLOAD_TIMEOUT)
}

/// How release assets named by GitHub URIs are fetched when no mirror is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AssetTransport {
    /// The authenticated GitHub CLI against the private release repository.
    GithubCli,
    /// The public origin, which serves each asset at `releases/{tag}/{name}`.
    PublicOrigin,
}

pub(super) struct GithubStorage {
    scope: String,
    platform: &'static str,
    mirror: Option<PathBuf>,
    transport: AssetTransport,
}
impl GithubStorage {
    /// Fresh installs read the public origin and need no GitHub credentials.
    pub(super) fn public(scope: &str) -> Result<Self> {
        Ok(Self {
            transport: AssetTransport::PublicOrigin,
            platform: super::portable::platform(),
            ..Self::new(scope, None)?
        })
    }

    pub(super) fn new(scope: &str, mirror: Option<PathBuf>) -> Result<Self> {
        ensure!(
            matches!(scope, "local" | "standalone"),
            "invalid native release scope"
        );
        if let Some(root) = &mirror {
            ensure!(
                root.is_absolute(),
                "release mirror must be an absolute path"
            );
            no_symlinks(root)?;
            ensure!(root.is_dir(), "release mirror directory is unavailable");
        }
        Ok(Self {
            scope: scope.into(),
            platform: "darwin-arm64",
            mirror,
            transport: AssetTransport::GithubCli,
        })
    }

    pub(super) fn latest_release(&self) -> Result<String> {
        self.latest_portable_release()?.context("no published signed native release for this platform and scope in the latest 100 releases")
    }

    /// Resolve the legacy installer fallback only when no signed platform release exists.
    pub(super) fn latest_legacy_release(&self) -> Result<String> {
        if self.mirror.is_some() {
            return self.latest_release();
        }
        let mut command = Command::new("gh");
        command.env("GH_HOST", "github.com");
        command.args([
            "api",
            "repos/gethamster/system/releases/latest",
            "--jq",
            ".tag_name",
        ]);
        let mut bytes = Vec::new();
        stream_command(
            &mut command,
            METADATA_LIMIT,
            Duration::from_secs(30),
            &mut bytes,
        )?;
        legacy_tag(&bytes)
    }

    /// Select the newest published Mac release without changing GitHub's global Latest.
    pub(super) fn latest_portable_release(&self) -> Result<Option<String>> {
        if self.transport == AssetTransport::PublicOrigin {
            return self.latest_public_release();
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Latest {
            release_id: String,
        }
        let mut bytes = Vec::new();
        if let Some(root) = &self.mirror {
            if !read_file(&root.join("latest.json"), METADATA_LIMIT, &mut bytes)? {
                return Ok(None);
            }
            let value = serde_json::from_slice::<Latest>(&bytes)?.release_id;
            ensure!(identifier(&value), "invalid stable release identity");
            return Ok(Some(value));
        }
        let mut command = Command::new("gh");
        command.env("GH_HOST", "github.com");
        command.args(["api", "repos/gethamster/system/releases?per_page=100"]);
        stream_command(
            &mut command,
            RELEASE_LIST_LIMIT,
            Duration::from_secs(30),
            &mut bytes,
        )?;
        select_stable_release(&self.scope, &bytes)
    }
}
impl GithubStorage {
    /// The host platform's general-release target, read from the signed
    /// public track channel instead of the private repository's release list.
    fn latest_public_release(&self) -> Result<Option<String>> {
        let mut envelope = Vec::new();
        if !super::source::public_tracks(
            self,
            super::model::PUBLIC_TRACKS_URI,
            super::model::MAX_MANIFEST_BYTES as u64,
            &mut envelope,
        )? {
            return Ok(None);
        }
        let payload = super::verify::verify_payload(&envelope, super::portable::PUBLIC_KEY)?;
        let tracks: serde_json::Value = serde_json::from_slice(&payload)?;
        let target = format!("{}-{}", self.scope, self.platform);
        let Some(uri) =
            tracks["tracks"]["general-release"]["targets"][&target]["manifest"]["uri"].as_str()
        else {
            return Ok(None);
        };
        let tag = public_release_tag(uri)?;
        Ok(Some(tag.to_owned()))
    }
}

fn public_release_tag(uri: &str) -> Result<&str> {
    if let Ok(key) = super::model::public_object(uri) {
        let (tag, asset) = key
            .strip_prefix("releases/")
            .and_then(|path| path.split_once('/'))
            .context("track target must name an immutable release asset")?;
        ensure!(
            identifier(tag) && identifier(asset),
            "invalid immutable release asset identity"
        );
        return Ok(tag);
    }
    Ok(github_asset(uri)?.0)
}

/// Relocate an immutable GitHub release asset to its public-origin copy.
fn public_asset(uri: &str) -> Result<String> {
    let (tag, asset) = github_asset(uri)?;
    Ok(format!(
        "{}/releases/{tag}/{asset}",
        super::model::PUBLIC_RELEASE_ORIGIN
    ))
}

fn legacy_tag(bytes: &[u8]) -> Result<String> {
    ensure!(
        bytes.len() as u64 <= METADATA_LIMIT,
        "legacy release response exceeds bound"
    );
    let tag = std::str::from_utf8(bytes)
        .context("invalid legacy release response")?
        .trim_end_matches(['\r', '\n']);
    ensure!(identifier(tag), "invalid legacy release identity");
    Ok(tag.to_owned())
}

fn select_stable_release(scope: &str, bytes: &[u8]) -> Result<Option<String>> {
    ensure!(
        matches!(scope, "local" | "standalone"),
        "invalid native release scope"
    );
    ensure!(
        bytes.len() as u64 <= RELEASE_LIST_LIMIT,
        "release discovery response exceeds bound"
    );
    #[derive(Deserialize)]
    struct Asset {
        name: String,
    }
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        published_at: Option<String>,
        draft: bool,
        prerelease: bool,
        assets: Vec<Asset>,
    }
    let releases: Vec<Release> =
        serde_json::from_slice(bytes).context("invalid release discovery metadata")?;
    ensure!(
        releases.len() <= 100,
        "release discovery exceeds one bounded page"
    );
    let asset = format!("system-update-{scope}-darwin-arm64.json");
    let mut selected = None;
    for release in releases {
        if release.draft
            || release.prerelease
            || !release.assets.iter().any(|item| item.name == asset)
        {
            continue;
        }
        let Some(published) = release.published_at else {
            continue;
        };
        ensure!(
            identifier(&release.tag_name),
            "invalid published native release identity"
        );
        let published = chrono::DateTime::parse_from_rfc3339(&published)
            .context("invalid native release publication time")?;
        if selected.as_ref().is_none_or(|(at, _)| published > *at) {
            selected = Some((published, release.tag_name));
        }
    }
    Ok(selected.map(|(_, tag)| tag))
}

impl Storage for GithubStorage {
    fn fetch_tracks(&self, configured: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        if super::model::public_object(configured).is_ok() {
            return super::source::public_tracks(self, configured, limit, output);
        }
        if self.transport == AssetTransport::PublicOrigin {
            return super::source::public_tracks(
                self,
                super::model::PUBLIC_TRACKS_URI,
                limit,
                output,
            );
        }
        self.fetch_tracks_with(limit, output, &mut stream_command)
    }
    fn channel_manifest_uri(&self, configured: &str) -> Result<String> {
        if super::model::public_object(configured).is_ok() {
            return Ok(configured.into());
        }
        self.immutable_manifest_uri(&self.latest_release()?, "")
    }

    fn fetch_uri(&self, uri: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        if super::model::public_object(uri).is_ok() {
            return super::source::public_download(uri, limit, output);
        }
        if self.transport == AssetTransport::PublicOrigin {
            // Signed digests and sizes are checked by the caller, so the
            // relocated copy is held to the same identity as the GitHub asset.
            return super::source::public_download(&public_asset(uri)?, limit, output);
        }
        self.fetch_uri_with(uri, limit, output, &mut stream_command)
    }

    fn immutable_manifest_uri(&self, release: &str, configured: &str) -> Result<String> {
        if super::model::public_object(configured).is_ok() {
            return super::compose::immutable_manifest(release, configured);
        }
        ensure!(identifier(release), "invalid immutable release identity");
        Ok(format!(
            "https://github.com/gethamster/system/releases/download/{release}/system-update-{}-{}.json",
            self.scope, self.platform
        ))
    }

    fn fetch(&self, _: &str, _: &str, _: u64, _: &mut dyn Write) -> Result<bool> {
        bail!("portable release source cannot access cloud objects")
    }
    fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
        bail!("portable release source does not report to cloud storage")
    }
}

impl GithubStorage {
    fn fetch_tracks_with<F>(&self, limit: u64, output: &mut dyn Write, run: &mut F) -> Result<bool>
    where
        F: FnMut(&mut Command, u64, Duration, &mut dyn Write) -> Result<u64>,
    {
        if let Some(root) = &self.mirror {
            return read_file(&root.join("tracks.json"), limit, output);
        }
        let mut command = Command::new("gh");
        command.env("GH_HOST", "github.com");
        command.args(["api", "repos/gethamster/oss-system/releases?per_page=100"]);
        let mut metadata = Vec::new();
        run(
            &mut command,
            RELEASE_LIST_LIMIT,
            Duration::from_secs(30),
            &mut metadata,
        )?;
        ensure!(
            metadata.len() as u64 <= RELEASE_LIST_LIMIT,
            "track discovery exceeds byte limit"
        );
        match super::source::track_asset(&metadata)? {
            Some(uri) => self.fetch_uri_with(&uri, limit, output, run),
            None => Ok(false),
        }
    }
    fn fetch_uri_with<F>(
        &self,
        uri: &str,
        limit: u64,
        output: &mut dyn Write,
        run: &mut F,
    ) -> Result<bool>
    where
        F: FnMut(&mut Command, u64, Duration, &mut dyn Write) -> Result<u64>,
    {
        let (release, asset) = github_asset(uri)?;
        ensure!(limit > 0, "release download byte limit must be positive");
        if let Some(root) = &self.mirror {
            let path = root.join(release).join(asset);
            no_symlinks(&path)?;
            return read_file(&path, limit, output);
        }
        // Resolve the fixed repository's asset metadata before requesting its bytes.
        // Missing assets are distinct from an authentication or transport failure.
        let mut metadata = Command::new("gh");
        metadata.env("GH_HOST", "github.com");
        metadata.args([
            "api",
            &format!("repos/gethamster/system/releases/tags/{release}"),
        ]);
        let mut bytes = Vec::new();
        run(
            &mut metadata,
            2 * 1024 * 1024,
            Duration::from_secs(30),
            &mut bytes,
        )?;
        #[derive(Deserialize)]
        struct Asset {
            name: String,
            size: u64,
        }
        #[derive(Deserialize)]
        struct Release {
            assets: Vec<Asset>,
        }
        let release_metadata: Release =
            serde_json::from_slice(&bytes).context("invalid release asset metadata")?;
        let Some(record) = release_metadata
            .assets
            .iter()
            .find(|record| record.name == asset)
        else {
            return Ok(false);
        };
        ensure!(record.size <= limit, "release asset exceeds its byte limit");
        let mut command = Command::new("gh");
        command.env("GH_HOST", "github.com");
        command.args([
            "release",
            "download",
            release,
            "--repo",
            "https://github.com/gethamster/system",
            "--pattern",
            asset,
            "--output",
            "-",
        ]);
        let mut progress =
            crate::download_progress::DownloadProgress::new(output, asset, Some(record.size));
        let count = run(
            &mut command,
            limit,
            download_timeout(record.size),
            &mut progress,
        )?;
        ensure!(
            count == record.size,
            "release asset size changed during download"
        );
        progress.finish()?;
        Ok(true)
    }
}

pub(super) fn authenticated_tracks(limit: u64, output: &mut dyn Write) -> Result<bool> {
    GithubStorage::new("local", None)?.fetch_tracks("", limit, output)
}

pub(super) fn authenticated_asset(uri: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
    GithubStorage::new("local", None)?.fetch_uri(uri, limit, output)
}

fn no_symlinks(path: &Path) -> Result<()> {
    ensure!(
        path.components().all(|part| !matches!(
            part,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )),
        "release mirror path traverses parents"
    );
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => ensure!(
                !metadata.file_type().is_symlink(),
                "release mirror cannot traverse symlinks"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn read_file(path: &Path, limit: u64, output: &mut dyn Write) -> Result<bool> {
    no_symlinks(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "release mirror asset exceeds its bound or is not a regular file"
    );
    use std::os::unix::fs::OpenOptionsExt;
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let count = std::io::copy(&mut Read::by_ref(&mut input).take(limit), output)?;
    let mut trailing = [0u8; 1];
    ensure!(
        input.read(&mut trailing)? == 0 && count == metadata.len(),
        "release mirror asset changed during download"
    );
    Ok(true)
}

struct CommandChild {
    child: Child,
    finished: bool,
}
impl CommandChild {
    fn stop(&mut self) {
        if !self.finished {
            // SAFETY: The child was launched as leader of its own process group.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.finished = true;
        }
    }
}
impl Drop for CommandChild {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Chunk {
    Bytes(Vec<u8>),
    End(std::io::Result<()>),
}
fn stream_command(
    command: &mut Command,
    limit: u64,
    timeout: Duration,
    output: &mut dyn Write,
) -> Result<u64> {
    let mut child = CommandChild {
        child: command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("cannot start release download; check GitHub CLI installation")?,
        finished: false,
    };
    let mut stdout = child
        .child
        .stdout
        .take()
        .context("release download stdout unavailable")?;
    let (sender, receiver) = mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        loop {
            let mut bytes = vec![0u8; CHUNK_BYTES];
            match stdout.read(&mut bytes) {
                Ok(0) => {
                    let _ = sender.send(Chunk::End(Ok(())));
                    return;
                }
                Ok(size) => {
                    bytes.truncate(size);
                    if sender.send(Chunk::Bytes(bytes)).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let _ = sender.send(Chunk::End(Err(error)));
                    return;
                }
            }
        }
    });
    let result = consume(&mut child, &receiver, limit, timeout, output);
    drop(receiver);
    child.stop();
    reader
        .join()
        .map_err(|_| anyhow::anyhow!("release download reader failed"))?;
    result
}
fn consume(
    child: &mut CommandChild,
    receiver: &mpsc::Receiver<Chunk>,
    limit: u64,
    timeout: Duration,
    output: &mut dyn Write,
) -> Result<u64> {
    let deadline = Instant::now() + timeout;
    let mut count = 0u64;
    let mut ended = false;
    loop {
        ensure!(Instant::now() < deadline, "release download timed out");
        if !ended {
            match receiver.recv_timeout(Duration::from_millis(20)) {
                Ok(Chunk::Bytes(bytes)) => {
                    count = count
                        .checked_add(bytes.len() as u64)
                        .context("release download size overflow")?;
                    ensure!(count <= limit, "release download exceeds its byte limit");
                    output.write_all(&bytes)?;
                }
                Ok(Chunk::End(result)) => {
                    result?;
                    ended = true;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("release download reader disconnected")
                }
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
        if let Some(status) = child.child.try_wait()? {
            ensure!(
                status.success(),
                "release download failed; check GitHub authentication and release availability"
            );
            if ended {
                child.finished = true;
                return Ok(count);
            }
        }
    }
}
#[cfg(test)]
mod tests;
