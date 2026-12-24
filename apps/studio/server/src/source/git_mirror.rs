//! Persistent per-repository bare Git mirror cache for Source read/merge operations.
//!
//! Each Our Git repository (keyed by SHA-256 of its canonical remote URL) gets its
//! own bare repository under the cache root, guarded by a per-repository async mutex
//! AND a cross-process advisory file lock (`<mirror>.lock`) with a bounded timeout,
//! so concurrent diff, merge, and held-thread reads on the same repository serialize
//! cleanly across tasks and processes while different repositories run in parallel.
//!
//! Security and disk-hygiene invariants (matching `export_cache.rs`):
//! 1. Remote URLs and credentials are NEVER persisted in `<mirror>/config`: every
//!    `git` command receives them only via ephemeral environment variables (`hardened()`).
//! 2. Default cache root lives under Studio's persistent data directory
//!    (`STUDIO_DATA_DIR/source-git-mirror-cache`, or sibling to `WALGIT__CACHE__DIR`),
//!    honoring `STUDIO_SOURCE_GIT_MIRROR_CACHE_DIR` overrides and falling back to temp.
//! 3. Only genuine local repository corruption (broken `HEAD`/`config`, corrupt packfiles
//!    or objects, stale `.lock` files) triggers a wipe and re-init; missing remote refs
//!    or remote errors leave the mirror intact.
//! 4. Disk usage is bounded BEFORE and AFTER fetches: cold fetches carry a configurable
//!    `--depth` bound, free filesystem headroom (`statvfs`) is verified before fetching
//!    (proactively evicting idle/LRU mirrors if needed), `git gc --auto --quiet` runs
//!    asynchronously outside the request lock, and background maintenance sweeps enforce
//!    idle TTL and total size caps while skipping busy or GC-in-flight mirrors.

use super::{
    export_cache::{dir_size_bytes, parse_byte_size},
    git::hardened,
};
use crate::error::{AppError, AppResult};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    ffi::{CString, OsString},
    fs::{File, OpenOptions},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::OwnedMutexGuard;

static MIRROR_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);
static GC_IN_FLIGHT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
static SWEEP_RUNNING: LazyLock<AtomicBool> = LazyLock::new(|| AtomicBool::new(false));
static LAST_SWEEP: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

/// Default total mirror cache size cap (2 GiB).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_CACHE_MAX_BYTES`.
pub(super) const DEFAULT_MAX_CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Default minimum free disk headroom required on the mirror volume before fetching (512 MiB).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_CACHE_MIN_FREE_BYTES`.
pub(super) const DEFAULT_MIN_FREE_DISK_BYTES: u64 = 512 * 1024 * 1024;
/// Default shallow depth bound for mirror fetches (1000 commits, matching pre-mirror behavior).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_FETCH_DEPTH` (`0` disables the depth limit).
pub(super) const DEFAULT_FETCH_DEPTH: u64 = 1000;
/// Default bounded timeout when acquiring a per-repo mirror lock (30 seconds).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_CACHE_LOCK_TIMEOUT_SECS`.
pub(super) const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// Default idle eviction TTL (7 days).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_CACHE_IDLE_TTL_SECS`.
pub(super) const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// Default periodic `git gc --auto` interval per repo (24 hours).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_CACHE_GC_INTERVAL_SECS`.
pub(super) const DEFAULT_GC_INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// Default number of fetches per repo between `git gc --auto` runs (25).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_CACHE_GC_EVERY`.
pub(super) const DEFAULT_GC_EVERY: u64 = 25;
/// Minimum interval between post-use triggered background sweeps (60 seconds).
const POST_USE_SWEEP_MIN_GAP: Duration = Duration::from_secs(60);
/// Poll interval while waiting on a cross-process advisory file lock.
const FILE_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Bounded timeout for `git gc --auto --quiet`.
const GC_TIMEOUT: Duration = Duration::from_secs(120);
/// Bounded timeout for `git init --bare --quiet`.
const INIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Per-repo metadata files stored inside `<cache_root>/<64-hex-key>/`.
pub(super) const LAST_USED_FILE: &str = ".studio-last-used";
pub(super) const GC_STATE_FILE: &str = ".studio-gc-state";

/// Deterministic, filesystem-safe, tenant/repo-isolated directory key for `remote`.
///
/// Normalizes trailing slashes and hashes with SHA-256 into 64 lowercase hex characters,
/// so mirror paths never leak repo names or credentials and cannot escape `<cache_root>`.
pub(super) fn mirror_key(remote: &str) -> String {
    let normalized = remote.trim().trim_end_matches('/');
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

fn is_valid_mirror_key(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Pure path resolution for the mirror cache root:
/// 1. `STUDIO_SOURCE_GIT_MIRROR_CACHE_DIR` (explicit operator/test override)
/// 2. `<STUDIO_DATA_DIR>/source-git-mirror-cache`
/// 3. Sibling `source-git-mirror-cache` beside `WALGIT__CACHE__DIR`
/// 4. Fallback: `<temp_dir>/studio-source-git-mirror-cache`
pub(super) fn resolve_cache_root(
    explicit_cache_dir: Option<OsString>,
    studio_data_dir: Option<OsString>,
    walgit_cache_dir: Option<OsString>,
    temp_dir: PathBuf,
) -> PathBuf {
    if let Some(dir) = explicit_cache_dir.filter(|value| !value.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(data_dir) = studio_data_dir.filter(|value| !value.is_empty()) {
        return PathBuf::from(data_dir).join("source-git-mirror-cache");
    }
    if let Some(walgit_dir) = walgit_cache_dir.filter(|value| !value.is_empty()) {
        let walgit = PathBuf::from(walgit_dir);
        return match walgit.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != Path::new("/") => {
                parent.join("source-git-mirror-cache")
            }
            _ => walgit.join("source-git-mirror-cache"),
        };
    }
    temp_dir.join("studio-source-git-mirror-cache")
}

/// Root directory holding per-repository bare mirrors.
pub(super) fn cache_root() -> PathBuf {
    resolve_cache_root(
        studio_core::env::var_os("STUDIO_SOURCE_GIT_MIRROR_CACHE_DIR"),
        studio_core::env::var_os("STUDIO_DATA_DIR"),
        studio_core::env::var_os("WALGIT__CACHE__DIR"),
        std::env::temp_dir(),
    )
}

/// Configured total mirror cache size cap in bytes (default 2 GiB).
pub(super) fn max_cache_bytes() -> u64 {
    match studio_core::env::var("STUDIO_SOURCE_GIT_MIRROR_CACHE_MAX_BYTES") {
        Ok(raw) if !raw.trim().is_empty() => match parse_byte_size(&raw) {
            Some(bytes) => bytes,
            None => {
                tracing::warn!(
                    value = %raw,
                    default = DEFAULT_MAX_CACHE_BYTES,
                    "invalid STUDIO_SOURCE_GIT_MIRROR_CACHE_MAX_BYTES; using default"
                );
                DEFAULT_MAX_CACHE_BYTES
            }
        },
        _ => DEFAULT_MAX_CACHE_BYTES,
    }
}

/// Configured minimum free disk headroom required before fetching (default 512 MiB).
pub(super) fn min_free_disk_bytes() -> u64 {
    match studio_core::env::var("STUDIO_SOURCE_GIT_MIRROR_CACHE_MIN_FREE_BYTES") {
        Ok(raw) if !raw.trim().is_empty() => match parse_byte_size(&raw) {
            Some(bytes) => bytes,
            None => {
                tracing::warn!(
                    value = %raw,
                    default = DEFAULT_MIN_FREE_DISK_BYTES,
                    "invalid STUDIO_SOURCE_GIT_MIRROR_CACHE_MIN_FREE_BYTES; using default"
                );
                DEFAULT_MIN_FREE_DISK_BYTES
            }
        },
        _ => DEFAULT_MIN_FREE_DISK_BYTES,
    }
}

/// Configured fetch depth limit for mirror fetches (default 1000; 0 disables depth limit).
pub(super) fn fetch_depth() -> u64 {
    match studio_core::env::var("STUDIO_SOURCE_GIT_MIRROR_FETCH_DEPTH") {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u64>() {
            Ok(depth) => depth,
            Err(_) => {
                tracing::warn!(
                    value = %raw,
                    default = DEFAULT_FETCH_DEPTH,
                    "invalid STUDIO_SOURCE_GIT_MIRROR_FETCH_DEPTH; using default"
                );
                DEFAULT_FETCH_DEPTH
            }
        },
        _ => DEFAULT_FETCH_DEPTH,
    }
}

/// Configured lock acquisition timeout per repo (default 30 seconds).
pub(super) fn lock_timeout() -> Duration {
    parse_duration_secs_env(
        "STUDIO_SOURCE_GIT_MIRROR_CACHE_LOCK_TIMEOUT_SECS",
        DEFAULT_LOCK_TIMEOUT,
    )
}

fn parse_duration_secs_env(name: &str, default: Duration) -> Duration {
    match studio_core::env::var(name) {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            Err(_) => {
                tracing::warn!(
                    env = name,
                    value = %raw,
                    default_secs = default.as_secs(),
                    "invalid mirror cache duration setting; using default"
                );
                default
            }
        },
        _ => default,
    }
}

/// Configured idle eviction TTL (default 7 days).
pub(super) fn idle_ttl() -> Duration {
    parse_duration_secs_env(
        "STUDIO_SOURCE_GIT_MIRROR_CACHE_IDLE_TTL_SECS",
        DEFAULT_IDLE_TTL,
    )
}

/// Configured per-repo `git gc --auto` interval (default 24 hours).
pub(super) fn gc_interval() -> Duration {
    parse_duration_secs_env(
        "STUDIO_SOURCE_GIT_MIRROR_CACHE_GC_INTERVAL_SECS",
        DEFAULT_GC_INTERVAL,
    )
}

/// Configured per-repo fetch count between `git gc --auto` runs (default 25).
pub(super) fn gc_every_uses() -> u64 {
    match studio_core::env::var("STUDIO_SOURCE_GIT_MIRROR_CACHE_GC_EVERY") {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u64>() {
            Ok(count) => count,
            Err(_) => {
                tracing::warn!(
                    value = %raw,
                    default = DEFAULT_GC_EVERY,
                    "invalid STUDIO_SOURCE_GIT_MIRROR_CACHE_GC_EVERY; using default"
                );
                DEFAULT_GC_EVERY
            }
        },
        _ => DEFAULT_GC_EVERY,
    }
}

pub(super) fn mirror_dir(root: &Path, key: &str) -> PathBuf {
    root.join(key)
}

pub(super) fn lock_file_path(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{key}.lock"))
}

pub(super) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn mirror_mutex(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = MIRROR_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = map.get(key) {
        return existing.clone();
    }
    let created = Arc::new(tokio::sync::Mutex::new(()));
    map.insert(key.to_owned(), created.clone());
    created
}

fn is_gc_in_flight(key: &str) -> bool {
    GC_IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(key)
}

async fn acquire_file_lock(root: &Path, key: &str, deadline: Instant) -> AppResult<File> {
    tokio::fs::create_dir_all(root)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;
    let lock_path = lock_file_path(root, key);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| AppError::Internal(error.into()))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(AppError::Unavailable(
                        "Our Git cache is busy with another operation on this repository. Retry in a moment."
                            .into(),
                    ));
                }
                tokio::time::sleep(FILE_LOCK_POLL_INTERVAL).await;
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(AppError::Internal(error.into()));
            }
        }
    }
}

fn try_acquire_file_lock(root: &Path, key: &str) -> Option<File> {
    let lock_path = lock_file_path(root, key);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok()?;
    file.try_lock().ok().map(|()| file)
}

/// Exclusive lease on a repository's persistent bare mirror directory.
///
/// Holds both the in-process per-repository async mutex and a cross-process
/// advisory file lock (`<mirror>.lock`) for the lifetime of the `Checkout`.
/// On drop, releases both locks BEFORE spawning any deferred background `git gc`
/// or maintenance sweep, so neither GC nor sweeps ever stall live requests.
pub(super) struct MirrorLease {
    root: PathBuf,
    key: String,
    path: PathBuf,
    permit: Option<OwnedMutexGuard<()>>,
    file_lock: Option<File>,
    gc_due: bool,
    immediate_sweep: bool,
}

impl MirrorLease {
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn mark_gc_due(&mut self) {
        self.gc_due = true;
    }

    pub(super) fn mark_immediate_sweep(&mut self) {
        self.immediate_sweep = true;
    }
}

impl Drop for MirrorLease {
    fn drop(&mut self) {
        // Release both the cross-process file lock and in-process mutex BEFORE
        // scheduling background GC or maintenance sweeps so live requests are never
        // stalled behind `git gc` and sweeps never see this repo as busy.
        let _ = self.file_lock.take();
        let _ = self.permit.take();
        if self.gc_due {
            schedule_background_gc(self.path.clone(), self.key.clone());
        }
        let min_gap = if self.immediate_sweep {
            Duration::ZERO
        } else {
            POST_USE_SWEEP_MIN_GAP
        };
        schedule_sweep_if_due(min_gap);
    }
}

/// Acquire both the in-process per-repository async mutex and cross-process advisory
/// file lock for `remote` within the configured lock timeout. Never holds the map
/// mutex across `.await`.
pub(super) async fn lock(remote: &str) -> AppResult<MirrorLease> {
    lock_in_root(&cache_root(), remote, lock_timeout()).await
}

pub(super) async fn lock_in_root(
    root: &Path,
    remote: &str,
    timeout: Duration,
) -> AppResult<MirrorLease> {
    let key = mirror_key(remote);
    let deadline = Instant::now() + timeout;
    let mutex = mirror_mutex(&key);
    let permit = tokio::time::timeout(timeout, mutex.lock_owned())
        .await
        .map_err(|_| {
            AppError::Unavailable(
                "Our Git cache is busy with another operation on this repository. Retry in a moment."
                    .into(),
            )
        })?;
    let file_lock = acquire_file_lock(root, &key, deadline).await?;
    let path = mirror_dir(root, &key);
    Ok(MirrorLease {
        root: root.to_path_buf(),
        key,
        path,
        permit: Some(permit),
        file_lock: Some(file_lock),
        gc_due: false,
        immediate_sweep: false,
    })
}

/// Available non-privileged free bytes on the filesystem containing `path` (via `statvfs`).
pub(super) fn available_disk_bytes(path: &Path) -> Option<u64> {
    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let c_path = CString::new(probe.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = {
        #[allow(unsafe_code)]
        // SAFETY: `libc::statvfs` is a plain-old-data C struct where all-zero is a valid initial state.
        unsafe {
            std::mem::zeroed()
        }
    };
    #[allow(unsafe_code)]
    // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is a valid mutable `libc::statvfs`.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Some((stat.f_bavail as u64).saturating_mul(block_size))
}

/// Check filesystem free-space headroom and cache cap BEFORE fetching into a mirror.
///
/// 1. If available disk space on the mirror volume is below `min_free_disk_bytes()`,
///    synchronously evicts all non-busy mirrors to reclaim space, then re-checks.
///    If headroom is still insufficient, returns `AppError::Unavailable` so a single
///    fetch cannot fill Studio's data volume.
/// 2. If total mirror cache size is already at or above `max_cache_bytes()`, runs
///    proactive LRU eviction before the fetch begins.
pub(super) async fn ensure_disk_headroom(root: &Path, current_key: &str) -> AppResult<()> {
    ensure_disk_headroom_with(
        root,
        current_key,
        now_unix_secs(),
        max_cache_bytes(),
        min_free_disk_bytes(),
        idle_ttl(),
        available_disk_bytes,
    )
    .await
}

pub(super) async fn ensure_disk_headroom_with<F>(
    root: &Path,
    current_key: &str,
    now_secs: u64,
    max_bytes: u64,
    min_free_bytes: u64,
    idle_ttl: Duration,
    mut free_bytes_fn: F,
) -> AppResult<()>
where
    F: FnMut(&Path) -> Option<u64>,
{
    tokio::fs::create_dir_all(root)
        .await
        .map_err(|error| AppError::Internal(error.into()))?;

    if min_free_bytes > 0
        && let Some(avail) = free_bytes_fn(root)
        && avail < min_free_bytes
    {
        tracing::warn!(
            mirror_key = %current_key,
            available_bytes = avail,
            min_free_bytes,
            "source git mirror volume below free-space headroom; evicting idle mirrors before fetch"
        );
        let _ = sweep_root(root, now_secs, 0, idle_ttl).await;
        if let Some(after) = free_bytes_fn(root)
            && after < min_free_bytes
        {
            tracing::error!(
                mirror_key = %current_key,
                available_bytes = after,
                min_free_bytes,
                "source git mirror volume still below free-space headroom after eviction; refusing fetch"
            );
            return Err(AppError::Unavailable(
                "Not enough free disk space on Studio's storage volume to fetch this repository. Free disk space and retry."
                    .into(),
            ));
        }
    }

    let root_owned = root.to_path_buf();
    let entries = tokio::task::spawn_blocking(move || scan_cache_root(root_owned))
        .await
        .unwrap_or_default();
    let total_bytes: u64 = entries
        .iter()
        .fold(0u64, |acc, item| acc.saturating_add(item.size_bytes));
    if total_bytes > max_bytes {
        tracing::info!(
            mirror_key = %current_key,
            total_bytes,
            max_bytes,
            "source git mirror cache over cap before fetch; running proactive eviction"
        );
        let _ = sweep_root(root, now_secs, max_bytes, idle_ttl).await;
    }

    Ok(())
}

pub(super) fn is_initialized_bare(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir()
}

pub(super) async fn touch_last_used(dir: &Path, now_secs: u64) {
    if let Err(error) = tokio::fs::write(dir.join(LAST_USED_FILE), format!("{now_secs}\n")).await {
        tracing::debug!(%error, path = %dir.display(), "could not update git mirror last-used marker");
    }
}

async fn read_last_used_secs(dir: &Path) -> u64 {
    if let Ok(raw) = tokio::fs::read_to_string(dir.join(LAST_USED_FILE)).await
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return secs;
    }
    tokio::fs::symlink_metadata(dir)
        .await
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn read_last_used_secs_sync(dir: &Path) -> u64 {
    if let Ok(raw) = std::fs::read_to_string(dir.join(LAST_USED_FILE))
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return secs;
    }
    std::fs::symlink_metadata(dir)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

async fn read_gc_state(dir: &Path) -> (u64, u64) {
    let Ok(raw) = tokio::fs::read_to_string(dir.join(GC_STATE_FILE)).await else {
        return (0, 0);
    };
    let mut lines = raw.lines();
    let last_gc = lines
        .next()
        .and_then(|line| line.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let uses = lines
        .next()
        .and_then(|line| line.trim().parse::<u64>().ok())
        .unwrap_or(0);
    (last_gc, uses)
}

async fn write_gc_state(dir: &Path, last_gc_secs: u64, uses_since_gc: u64) {
    let body = format!("{last_gc_secs}\n{uses_since_gc}\n");
    if let Err(error) = tokio::fs::write(dir.join(GC_STATE_FILE), body).await {
        tracing::debug!(%error, path = %dir.display(), "could not update git mirror gc marker");
    }
}

async fn reset_dir(dir: &Path) -> AppResult<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(AppError::Internal(error.into())),
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| AppError::Internal(error.into()))
}

/// Wipe and initialize a clean bare Git repository at `dir` with zero persisted
/// remotes or credentials.
pub(super) async fn init_bare(dir: &Path) -> AppResult<()> {
    reset_dir(dir).await?;
    let output = tokio::time::timeout(
        INIT_TIMEOUT,
        hardened(dir, None)
            .args(["init", "--bare", "--quiet"])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| AppError::Unavailable("Our Git operation timed out; retry the same read.".into()))?
    .map_err(|error| AppError::Internal(error.into()))?;
    if !output.status.success() {
        return Err(AppError::Internal(anyhow::anyhow!(
            "git init --bare failed for mirror cache: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let now = now_unix_secs();
    touch_last_used(dir, now).await;
    write_gc_state(dir, now, 0).await;
    Ok(())
}

/// Record one mirror use under the request lease and decide whether background
/// `git gc --auto --quiet` is due by fetch count or elapsed interval.
///
/// Never runs `git gc` while the request lock is held; if due, marks `lease` so
/// `MirrorLease::drop` spawns `run_gc_auto` asynchronously AFTER releasing both
/// the in-process mutex and cross-process advisory file lock.
pub(super) async fn record_use_and_check_gc_due(lease: &mut MirrorLease) -> bool {
    let due = record_use_and_check_gc_due_with(
        lease.path(),
        now_unix_secs(),
        gc_interval(),
        gc_every_uses(),
    )
    .await;
    if due {
        lease.mark_gc_due();
    }
    due
}

pub(super) async fn record_use_and_check_gc_due_with(
    dir: &Path,
    now_secs: u64,
    interval: Duration,
    every_uses: u64,
) -> bool {
    if !is_initialized_bare(dir) {
        return false;
    }
    let (last_gc_secs, uses_since_gc) = read_gc_state(dir).await;
    let uses = uses_since_gc.saturating_add(1);
    let due_by_uses = every_uses > 0 && uses >= every_uses;
    let due_by_time =
        interval.is_zero() || now_secs.saturating_sub(last_gc_secs) >= interval.as_secs();
    if !due_by_uses && !due_by_time {
        write_gc_state(dir, last_gc_secs, uses).await;
        return false;
    }
    // Record the scheduled timestamp immediately so back-to-back requests do not
    // queue duplicate background gc runs.
    write_gc_state(dir, now_secs, 0).await;
    true
}

struct GcInFlightGuard {
    key: String,
}

impl Drop for GcInFlightGuard {
    fn drop(&mut self) {
        GC_IN_FLIGHT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.key);
    }
}

/// Spawn `git gc --auto --quiet` in a detached background task outside the request
/// lock. Deduplicated per repo via `GC_IN_FLIGHT` so at most one GC runs per mirror
/// at a time and `sweep_root` skips the mirror while GC is active.
pub(super) fn schedule_background_gc(dir: PathBuf, key: String) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    {
        let mut active = GC_IN_FLIGHT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !active.insert(key.clone()) {
            return;
        }
    }
    handle.spawn(async move {
        let _guard = GcInFlightGuard { key: key.clone() };
        let _ = run_gc_auto(&dir, &key).await;
    });
}

/// Execute `git gc --auto --quiet` with bounded timeout and zero credentials.
/// Returns `true` if `git gc --auto` exited cleanly.
pub(super) async fn run_gc_auto(dir: &Path, key: &str) -> bool {
    if !is_initialized_bare(dir) {
        return false;
    }
    let result = tokio::time::timeout(
        GC_TIMEOUT,
        hardened(dir, None)
            .args(["gc", "--auto", "--quiet"])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await;

    match result {
        Ok(Ok(output)) if output.status.success() => {
            tracing::debug!(mirror_key = %key, "source git mirror background gc --auto completed");
            true
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail: String = stderr.trim().chars().take(300).collect();
            tracing::warn!(
                mirror_key = %key,
                code = output.status.code().unwrap_or(-1),
                stderr = %detail,
                "source git mirror background gc --auto exited non-zero; continuing"
            );
            false
        }
        Ok(Err(error)) => {
            tracing::warn!(
                %error,
                mirror_key = %key,
                "source git mirror background gc --auto could not start; continuing"
            );
            false
        }
        Err(_) => {
            tracing::warn!(
                mirror_key = %key,
                timeout_secs = GC_TIMEOUT.as_secs(),
                "source git mirror background gc --auto timed out; continuing"
            );
            false
        }
    }
}

/// Summary of one maintenance sweep over the mirror cache root.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SweepStats {
    pub(super) scanned_repos: usize,
    pub(super) initial_bytes: u64,
    pub(super) remaining_bytes: u64,
    pub(super) evicted_idle: usize,
    pub(super) evicted_lru: usize,
    pub(super) freed_bytes: u64,
    pub(super) skipped_busy: usize,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    key: String,
    path: PathBuf,
    last_used_secs: u64,
    size_bytes: u64,
}

/// Scan direct child 64-hex directories of `root` (skipping symlinks and unrelated entries).
fn scan_cache_root(root: PathBuf) -> Vec<CacheEntry> {
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_valid_mirror_key(name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let last_used_secs = read_last_used_secs_sync(&path);
        let size_bytes = dir_size_bytes(&path);
        found.push(CacheEntry {
            key: name.to_owned(),
            path,
            last_used_secs,
            size_bytes,
        });
    }
    found
}

async fn remove_with_permit(
    key: &str,
    path: &Path,
    permit: OwnedMutexGuard<()>,
    file_lock: File,
) -> bool {
    let removed = match tokio::fs::remove_dir_all(path).await {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::warn!(
                %error,
                mirror_key = %key,
                "could not remove source git mirror cache directory"
            );
            false
        }
    };
    // Remove the mutex entry only if no other task holds a clone of the Arc
    // (strong_count == 2 means only the map and our `permit` hold it).
    let mut map = MIRROR_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if map.get(key).is_some_and(|arc| Arc::strong_count(arc) == 2) {
        map.remove(key);
    }
    drop(map);
    drop(file_lock);
    drop(permit);
    removed
}

/// Evict idle bare mirrors past `idle_ttl` and least-recently-used mirrors until
/// total size is at or below `max_bytes`.
///
/// Acquires each repository's in-process async mutex and cross-process advisory file
/// lock non-blockingly and skips mirrors with background `git gc` in flight so active
/// checkouts or GC jobs are never disrupted. Re-checks last-used timestamps under the
/// lock to prevent scan/lock TOCTOU races.
pub(super) async fn sweep_root(
    root: &Path,
    now_secs: u64,
    max_bytes: u64,
    idle_ttl: Duration,
) -> SweepStats {
    let root_owned = root.to_path_buf();
    let entries = tokio::task::spawn_blocking(move || scan_cache_root(root_owned))
        .await
        .unwrap_or_default();
    let initial_bytes: u64 = entries
        .iter()
        .fold(0u64, |acc, item| acc.saturating_add(item.size_bytes));
    let mut stats = SweepStats {
        scanned_repos: entries.len(),
        initial_bytes,
        remaining_bytes: initial_bytes,
        ..SweepStats::default()
    };

    let idle_secs = idle_ttl.as_secs();
    let mut remaining = Vec::with_capacity(entries.len());

    // Phase 1: Idle-TTL eviction.
    for mut entry in entries {
        if now_secs.saturating_sub(entry.last_used_secs) < idle_secs {
            remaining.push(entry);
            continue;
        }
        if is_gc_in_flight(&entry.key) {
            stats.skipped_busy += 1;
            continue;
        }
        let mutex = mirror_mutex(&entry.key);
        let Ok(permit) = mutex.try_lock_owned() else {
            stats.skipped_busy += 1;
            continue;
        };
        let Some(file_lock) = try_acquire_file_lock(root, &entry.key) else {
            drop(permit);
            stats.skipped_busy += 1;
            continue;
        };
        let fresh_last_used = read_last_used_secs(&entry.path).await;
        if fresh_last_used > entry.last_used_secs
            || now_secs.saturating_sub(fresh_last_used) < idle_secs
        {
            drop(file_lock);
            drop(permit);
            entry.last_used_secs = fresh_last_used;
            remaining.push(entry);
            continue;
        }
        if remove_with_permit(&entry.key, &entry.path, permit, file_lock).await {
            stats.evicted_idle += 1;
            stats.freed_bytes = stats.freed_bytes.saturating_add(entry.size_bytes);
            stats.remaining_bytes = stats.remaining_bytes.saturating_sub(entry.size_bytes);
        }
    }

    // Phase 2: LRU size-cap eviction.
    if stats.remaining_bytes > max_bytes {
        remaining.sort_by(|a, b| (a.last_used_secs, &a.key).cmp(&(b.last_used_secs, &b.key)));
        for entry in remaining {
            if stats.remaining_bytes <= max_bytes {
                break;
            }
            if is_gc_in_flight(&entry.key) {
                stats.skipped_busy += 1;
                continue;
            }
            let mutex = mirror_mutex(&entry.key);
            let Ok(permit) = mutex.try_lock_owned() else {
                stats.skipped_busy += 1;
                continue;
            };
            let Some(file_lock) = try_acquire_file_lock(root, &entry.key) else {
                drop(permit);
                stats.skipped_busy += 1;
                continue;
            };
            let fresh_last_used = read_last_used_secs(&entry.path).await;
            if fresh_last_used > entry.last_used_secs {
                drop(file_lock);
                drop(permit);
                continue;
            }
            if remove_with_permit(&entry.key, &entry.path, permit, file_lock).await {
                stats.evicted_lru += 1;
                stats.freed_bytes = stats.freed_bytes.saturating_add(entry.size_bytes);
                stats.remaining_bytes = stats.remaining_bytes.saturating_sub(entry.size_bytes);
            }
        }
    }

    if stats.evicted_idle > 0 || stats.evicted_lru > 0 {
        tracing::info!(
            scanned_repos = stats.scanned_repos,
            evicted_idle = stats.evicted_idle,
            evicted_lru = stats.evicted_lru,
            freed_bytes = stats.freed_bytes,
            remaining_bytes = stats.remaining_bytes,
            max_bytes,
            skipped_busy = stats.skipped_busy,
            "source git mirror cache maintenance sweep completed"
        );
    }
    stats
}

struct SweepFlagGuard;

impl Drop for SweepFlagGuard {
    fn drop(&mut self) {
        SWEEP_RUNNING.store(false, Ordering::Release);
    }
}

/// Spawn a non-blocking background maintenance sweep if none is running and at
/// least `min_gap` has elapsed since the previous sweep.
pub(super) fn schedule_sweep_if_due(min_gap: Duration) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let due = {
        let last = LAST_SWEEP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        last.is_none_or(|instant| instant.elapsed() >= min_gap)
    };
    if !due {
        return;
    }
    if SWEEP_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    {
        let mut last = LAST_SWEEP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last = Some(Instant::now());
    }
    handle.spawn(async move {
        let _guard = SweepFlagGuard;
        let _ = sweep_root(
            &cache_root(),
            now_unix_secs(),
            max_cache_bytes(),
            idle_ttl(),
        )
        .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_cache_root_prefers_explicit_then_data_dir_then_walgit_sibling_then_temp() {
        let tmp = PathBuf::from("/tmp/fallback");
        assert_eq!(
            resolve_cache_root(
                Some(OsString::from("/var/cache/custom-mirror")),
                Some(OsString::from("/data/studio")),
                Some(OsString::from("/data/walgit/cache")),
                tmp.clone(),
            ),
            PathBuf::from("/var/cache/custom-mirror")
        );
        assert_eq!(
            resolve_cache_root(
                None,
                Some(OsString::from("/data/studio")),
                Some(OsString::from("/data/walgit/cache")),
                tmp.clone(),
            ),
            PathBuf::from("/data/studio/source-git-mirror-cache")
        );
        assert_eq!(
            resolve_cache_root(
                None,
                None,
                Some(OsString::from("/data/walgit/cache")),
                tmp.clone(),
            ),
            PathBuf::from("/data/walgit/source-git-mirror-cache")
        );
        assert_eq!(
            resolve_cache_root(None, None, None, tmp),
            PathBuf::from("/tmp/fallback/studio-source-git-mirror-cache")
        );
    }

    #[test]
    fn mirror_key_is_deterministic_normalized_and_isolated() {
        let a = mirror_key("https://foundry.example/git/org-a/repo.git");
        let a_slash = mirror_key("https://foundry.example/git/org-a/repo.git/");
        let b = mirror_key("https://foundry.example/git/org-b/repo.git");
        assert_eq!(a, a_slash);
        assert_ne!(a, b);
        assert!(is_valid_mirror_key(&a));
        assert!(is_valid_mirror_key(&b));
        assert!(!is_valid_mirror_key("not-a-valid-key"));
        assert!(!is_valid_mirror_key(&"G".repeat(64)));
    }

    #[tokio::test]
    async fn gc_due_triggers_on_count_and_interval_and_runs_outside_lock() {
        let root = tempfile::tempdir().unwrap();
        let key = mirror_key("https://example.test/git/gc-repo.git");
        let dir = mirror_dir(root.path(), &key);
        init_bare(&dir).await.unwrap();

        // Not due on first use with threshold=3 and 1h interval.
        let now = now_unix_secs();
        write_gc_state(&dir, now, 0).await;
        assert!(
            !record_use_and_check_gc_due_with(&dir, now + 10, Duration::from_secs(3600), 3).await
        );
        assert_eq!(read_gc_state(&dir).await, (now, 1));
        assert!(
            !record_use_and_check_gc_due_with(&dir, now + 20, Duration::from_secs(3600), 3).await
        );
        assert_eq!(read_gc_state(&dir).await, (now, 2));

        // 3rd use marks GC due and resets counter immediately.
        assert!(
            record_use_and_check_gc_due_with(&dir, now + 30, Duration::from_secs(3600), 3).await
        );
        assert_eq!(read_gc_state(&dir).await, (now + 30, 0));

        // Running `run_gc_auto` succeeds cleanly without holding the request lock.
        assert!(run_gc_auto(&dir, &key).await);

        // Elapsed interval marks GC due even on 1st use.
        assert!(
            record_use_and_check_gc_due_with(&dir, now + 4000, Duration::from_secs(3600), 25).await
        );
        assert_eq!(read_gc_state(&dir).await, (now + 4000, 0));
    }

    #[tokio::test]
    async fn lock_times_out_when_in_process_or_cross_process_lock_is_held() {
        let root = tempfile::tempdir().unwrap();
        let remote = "https://example.test/git/lock-timeout-repo.git";

        // 1. In-process mutex contention times out cleanly.
        let lease = lock_in_root(root.path(), remote, Duration::from_secs(2))
            .await
            .unwrap();
        let err = match lock_in_root(root.path(), remote, Duration::from_millis(80)).await {
            Err(err) => err,
            Ok(_) => panic!("expected lock timeout"),
        };
        assert!(
            matches!(err, AppError::Unavailable(_)),
            "expected Unavailable on lock timeout, got {err:?}"
        );
        drop(lease);

        // 2. Cross-process advisory file lock contention (simulated by holding another File lock)
        // also times out cleanly without deadlocking.
        let key = mirror_key(remote);
        let external_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_file_path(root.path(), &key))
            .unwrap();
        // Not `try_lock`: a process another test starts at this moment holds a copy of the
        // released lock until it runs its program.
        external_file.lock().unwrap();

        let err = match lock_in_root(root.path(), remote, Duration::from_millis(80)).await {
            Err(err) => err,
            Ok(_) => panic!("expected file lock timeout"),
        };
        assert!(
            matches!(err, AppError::Unavailable(_)),
            "expected Unavailable on file lock timeout, got {err:?}"
        );
        drop(external_file);

        // Once released, lock acquisition succeeds again.
        let lease = lock_in_root(root.path(), remote, Duration::from_secs(2))
            .await
            .unwrap();
        drop(lease);
    }

    #[tokio::test]
    async fn ensure_disk_headroom_evicts_before_fetch_and_refuses_when_disk_stays_full() {
        let root = tempfile::tempdir().unwrap();
        let now = 1_800_000_000u64;
        let current_remote = "https://example.test/git/current-repo.git";
        let other_key = mirror_key("https://example.test/git/evictable-repo.git");
        let other_dir = mirror_dir(root.path(), &other_key);
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(other_dir.join(LAST_USED_FILE), format!("{}\n", now - 500)).unwrap();
        std::fs::write(other_dir.join("pack.bin"), vec![0xCD; 8192]).unwrap();

        // Hold the lease on `current_remote` (as Checkout::mirror does).
        let lease = lock_in_root(root.path(), current_remote, Duration::from_secs(2))
            .await
            .unwrap();

        // Scenario A: free space starts below threshold, eviction frees `other_dir`, second check
        // sees enough space -> Ok(()).
        let mut checks = 0usize;
        ensure_disk_headroom_with(
            root.path(),
            lease.key(),
            now,
            1024 * 1024,
            100 * 1024 * 1024,
            Duration::from_secs(3600),
            |_| {
                checks += 1;
                if checks == 1 {
                    Some(10 * 1024 * 1024)
                } else {
                    Some(500 * 1024 * 1024)
                }
            },
        )
        .await
        .unwrap();
        assert!(
            !other_dir.exists(),
            "evictable mirror should be removed before fetch"
        );

        // Scenario B: free space remains below threshold even after eviction -> Unavailable.
        let err = ensure_disk_headroom_with(
            root.path(),
            lease.key(),
            now,
            1024 * 1024,
            100 * 1024 * 1024,
            Duration::from_secs(3600),
            |_| Some(5 * 1024 * 1024),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, AppError::Unavailable(_)),
            "expected Unavailable when disk stays below headroom, got {err:?}"
        );
        drop(lease);

        // Scenario C: real statvfs reports positive free space on temp dir.
        let real_free = available_disk_bytes(root.path()).expect("statvfs should succeed");
        assert!(real_free > 0);
    }

    #[tokio::test]
    async fn sweep_skips_mirrors_with_gc_in_flight() {
        let root = tempfile::tempdir().unwrap();
        let now = 1_800_000_000u64;
        let gc_key = mirror_key("https://example.test/git/gc-active.git");
        let dir = mirror_dir(root.path(), &gc_key);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LAST_USED_FILE), format!("{}\n", now - 10_000)).unwrap();
        std::fs::write(dir.join("payload.bin"), vec![0xAA; 4096]).unwrap();

        GC_IN_FLIGHT.lock().unwrap().insert(gc_key.clone());
        let _guard = GcInFlightGuard {
            key: gc_key.clone(),
        };
        let stats = sweep_root(root.path(), now, 0, Duration::from_secs(60)).await;
        assert_eq!(stats.skipped_busy, 1);
        assert_eq!(stats.evicted_idle, 0);
        assert!(dir.exists());
    }

    #[tokio::test]
    async fn sweep_evicts_idle_and_lru_while_skipping_busy_and_unrelated_entries() {
        let root = tempfile::tempdir().unwrap();
        let now = 1_800_000_000u64;

        let idle_key = mirror_key("https://example.test/git/idle.git");
        let busy_key = mirror_key("https://example.test/git/busy.git");
        let old_lru_key = mirror_key("https://example.test/git/old-lru.git");
        let fresh_key = mirror_key("https://example.test/git/fresh.git");

        for (key, last_used, payload_len) in [
            (&idle_key, now - 10_000, 4096usize),
            (&busy_key, now - 10_000, 4096),
            (&old_lru_key, now - 500, 8192),
            (&fresh_key, now - 10, 4096),
        ] {
            let dir = mirror_dir(root.path(), key);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(LAST_USED_FILE), format!("{last_used}\n")).unwrap();
            std::fs::write(dir.join("payload.bin"), vec![0xAB; payload_len]).unwrap();
        }
        // Unrelated directory should be ignored by sweep.
        let unrelated = root.path().join("unrelated-dir");
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(unrelated.join("keep.txt"), b"keep").unwrap();

        // Hold an active lock on `busy_key` so sweep skips it.
        let busy_permit = mirror_mutex(&busy_key).lock_owned().await;

        let fresh_size = dir_size_bytes(&mirror_dir(root.path(), &fresh_key));
        let busy_size = dir_size_bytes(&mirror_dir(root.path(), &busy_key));
        // Cap allows `busy` + `fresh`, forcing `old_lru` to be evicted by LRU after `idle` is evicted by TTL.
        let max_bytes = busy_size + fresh_size + 512;

        let stats = sweep_root(root.path(), now, max_bytes, Duration::from_secs(3600)).await;
        drop(busy_permit);

        assert_eq!(stats.scanned_repos, 4);
        assert_eq!(stats.evicted_idle, 1);
        assert_eq!(stats.evicted_lru, 1);
        assert_eq!(stats.skipped_busy, 1);
        assert!(!mirror_dir(root.path(), &idle_key).exists());
        assert!(!mirror_dir(root.path(), &old_lru_key).exists());
        assert!(mirror_dir(root.path(), &busy_key).exists());
        assert!(mirror_dir(root.path(), &fresh_key).exists());
        assert!(unrelated.exists());
    }
}
