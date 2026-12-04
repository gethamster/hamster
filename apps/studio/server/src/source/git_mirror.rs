//! Persistent per-repository bare Git mirror cache for Source read/merge operations.
//!
//! Each Our Git repository (keyed by SHA-256 of its canonical remote URL) gets its
//! own bare repository under the cache root, guarded by a per-repository async mutex
//! so concurrent diff, merge, and held-thread reads on the same repository serialize
//! cleanly without corrupting `.git` state while different repositories run in parallel.
//!
//! Security and disk-hygiene invariants (matching `export_cache.rs`):
//! 1. Remote URLs and credentials are NEVER persisted in `<mirror>/config`: every
//!    `git` command receives them only via ephemeral environment variables (`hardened()`).
//! 2. Default cache root lives under Studio's persistent data directory
//!    (`STUDIO_DATA_DIR/source-git-mirror-cache`, or sibling to `WALGIT__CACHE__DIR`),
//!    honoring `STUDIO_SOURCE_GIT_MIRROR_CACHE_DIR` overrides and falling back to temp.
//! 3. Corrupted mirrors (broken `HEAD`, corrupt packfiles, stale lockfiles) are wiped
//!    and re-initialized cleanly once before retrying.
//! 4. Disk usage is bounded by periodic `git gc --auto --quiet` per repo under its
//!    exclusive mutex, plus rate-limited background maintenance sweeps that evict idle
//!    mirrors past the idle TTL and least-recently-used mirrors when total size exceeds
//!    the configured cap (skipping busy mirrors via non-blocking `try_lock_owned`).

use super::{
    export_cache::{dir_size_bytes, parse_byte_size},
    git::hardened,
};
use crate::error::{AppError, AppResult};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::OsString,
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
static SWEEP_RUNNING: LazyLock<AtomicBool> = LazyLock::new(|| AtomicBool::new(false));
static LAST_SWEEP: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

/// Default total mirror cache size cap (2 GiB).
/// Overridable via `STUDIO_SOURCE_GIT_MIRROR_CACHE_MAX_BYTES`.
pub(super) const DEFAULT_MAX_CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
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

/// Exclusive lease on a repository's persistent bare mirror directory.
///
/// Holds the per-repository async mutex for the lifetime of the `Checkout`,
/// and schedules a rate-limited background maintenance sweep when dropped.
pub(super) struct MirrorLease {
    key: String,
    path: PathBuf,
    permit: Option<OwnedMutexGuard<()>>,
}

impl MirrorLease {
    pub(super) fn key(&self) -> &str {
        &self.key
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for MirrorLease {
    fn drop(&mut self) {
        // Release the per-repo lock before triggering a background sweep so the
        // sweep never unnecessarily sees this repo as busy.
        let _ = self.permit.take();
        schedule_sweep_if_due(POST_USE_SWEEP_MIN_GAP);
    }
}

/// Acquire the per-repository async mutex for `remote` and return a lease pointing
/// at the repository's bare mirror directory. Never holds the map mutex across `.await`.
pub(super) async fn lock(remote: &str) -> MirrorLease {
    let key = mirror_key(remote);
    let mutex = mirror_mutex(&key);
    let permit = mutex.lock_owned().await;
    let path = mirror_dir(&cache_root(), &key);
    MirrorLease {
        key,
        path,
        permit: Some(permit),
    }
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

/// Run periodic `git gc --auto --quiet` on the guarded bare mirror when due by
/// fetch count or elapsed interval. Never fails the caller: any timeout or error
/// is logged as a warning and ignored. Uses `hardened(dir, None)` so no credentials
/// ever enter the `git gc` environment or `.git/config`.
///
/// Returns `true` if `git gc --auto` ran and exited cleanly.
pub(super) async fn maybe_gc(lease: &MirrorLease) -> bool {
    maybe_gc_with(
        lease.path(),
        lease.key(),
        now_unix_secs(),
        gc_interval(),
        gc_every_uses(),
    )
    .await
}

pub(super) async fn maybe_gc_with(
    dir: &Path,
    key: &str,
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

    // Record the attempt regardless of outcome so a broken repo does not retry-storm gc.
    write_gc_state(dir, now_secs, 0).await;

    match result {
        Ok(Ok(output)) if output.status.success() => {
            tracing::debug!(mirror_key = %key, uses, "source git mirror gc --auto completed");
            true
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail: String = stderr.trim().chars().take(300).collect();
            tracing::warn!(
                mirror_key = %key,
                code = output.status.code().unwrap_or(-1),
                stderr = %detail,
                "source git mirror gc --auto exited non-zero; continuing"
            );
            false
        }
        Ok(Err(error)) => {
            tracing::warn!(
                %error,
                mirror_key = %key,
                "source git mirror gc --auto could not start; continuing"
            );
            false
        }
        Err(_) => {
            tracing::warn!(
                mirror_key = %key,
                timeout_secs = GC_TIMEOUT.as_secs(),
                "source git mirror gc --auto timed out; continuing"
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

async fn remove_with_permit(key: &str, path: &Path, permit: OwnedMutexGuard<()>) -> bool {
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
    drop(permit);
    removed
}

/// Evict idle bare mirrors past `idle_ttl` and least-recently-used mirrors until
/// total size is at or below `max_bytes`.
///
/// Acquires each repository's async mutex with non-blocking `try_lock_owned` so
/// active checkouts are skipped without blocking or deleting files mid-read.
/// Re-checks last-used timestamps under the lock to prevent scan/lock TOCTOU races.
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
        let mutex = mirror_mutex(&entry.key);
        let Ok(permit) = mutex.try_lock_owned() else {
            stats.skipped_busy += 1;
            continue;
        };
        let fresh_last_used = read_last_used_secs(&entry.path).await;
        if fresh_last_used > entry.last_used_secs
            || now_secs.saturating_sub(fresh_last_used) < idle_secs
        {
            drop(permit);
            entry.last_used_secs = fresh_last_used;
            remaining.push(entry);
            continue;
        }
        if remove_with_permit(&entry.key, &entry.path, permit).await {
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
            let mutex = mirror_mutex(&entry.key);
            let Ok(permit) = mutex.try_lock_owned() else {
                stats.skipped_busy += 1;
                continue;
            };
            let fresh_last_used = read_last_used_secs(&entry.path).await;
            if fresh_last_used > entry.last_used_secs {
                drop(permit);
                continue;
            }
            if remove_with_permit(&entry.key, &entry.path, permit).await {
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
    async fn maybe_gc_runs_git_gc_auto_on_count_and_interval() {
        let root = tempfile::tempdir().unwrap();
        let key = mirror_key("https://example.test/git/gc-repo.git");
        let dir = mirror_dir(root.path(), &key);
        init_bare(&dir).await.unwrap();

        // Not due on first use with threshold=3 and 24h interval.
        let now = now_unix_secs();
        write_gc_state(&dir, now, 0).await;
        assert!(!maybe_gc_with(&dir, &key, now + 10, Duration::from_secs(3600), 3).await);
        assert_eq!(read_gc_state(&dir).await, (now, 1));
        assert!(!maybe_gc_with(&dir, &key, now + 20, Duration::from_secs(3600), 3).await);
        assert_eq!(read_gc_state(&dir).await, (now, 2));

        // 3rd use triggers `git gc --auto --quiet` and resets counter.
        assert!(maybe_gc_with(&dir, &key, now + 30, Duration::from_secs(3600), 3).await);
        assert_eq!(read_gc_state(&dir).await, (now + 30, 0));

        // Elapsed interval triggers `git gc --auto --quiet` even on 1st use.
        assert!(maybe_gc_with(&dir, &key, now + 4000, Duration::from_secs(3600), 25).await);
        assert_eq!(read_gc_state(&dir).await, (now + 4000, 0));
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
