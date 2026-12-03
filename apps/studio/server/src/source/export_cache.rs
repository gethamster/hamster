//! Persistent per-repository bare Git cache for Our Git export pushes.
//!
//! Each Our Git repository gets its own bare repository under the cache root,
//! guarded by a per-repository async mutex so concurrent base-branch and pull
//! request pushes for the same repository share objects safely without
//! corrupting `.git` state. Credentials and remote URLs are never persisted in
//! the cached repository's `config`: every `git` command receives them only on
//! the command line or via `hardened()` environment variables.
//!
//! Disk usage is bounded by:
//! 1. Defaulting the cache root under Studio's persistent data directory
//!    (`STUDIO_DATA_DIR/source-export-cache`, or sibling to `WALGIT__CACHE__DIR`)
//!    rather than the root filesystem's temp directory, while honoring explicit
//!    `STUDIO_SOURCE_EXPORT_CACHE_DIR` overrides.
//! 2. Periodic `git gc --prune=now` per repository under its exclusive mutex so
//!    loose and unreachable objects from incremental fetches are reclaimed.
//! 3. Periodic maintenance sweeps that evict idle repositories past the idle TTL
//!    and least-recently-used repositories when total cache size exceeds the cap,
//!    skipping any repository with an in-flight export via non-blocking `try_lock`.
use super::{
    export::{QUICK, TRANSFER, git},
    git::{hardened, our_git_token},
};
use crate::error::{AppError, AppResult};
use std::{
    collections::{HashMap, HashSet},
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
use uuid::Uuid;

static REPO_LOCKS: LazyLock<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);
static SWEEP_RUNNING: LazyLock<AtomicBool> = LazyLock::new(|| AtomicBool::new(false));
static LAST_SWEEP: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));
static LAST_ORPHAN_SWEEP: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

/// Default total cache size cap (2 GiB). Overridable via `STUDIO_SOURCE_EXPORT_CACHE_MAX_BYTES`.
pub(super) const DEFAULT_MAX_CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Default idle eviction TTL (7 days). Overridable via `STUDIO_SOURCE_EXPORT_CACHE_IDLE_TTL_SECS`.
pub(super) const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// Default periodic `git gc` interval per repo (24 hours). Overridable via
/// `STUDIO_SOURCE_EXPORT_CACHE_GC_INTERVAL_SECS`.
pub(super) const DEFAULT_GC_INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// Default number of fetches per repo between `git gc` runs. Overridable via
/// `STUDIO_SOURCE_EXPORT_CACHE_GC_EVERY`.
pub(super) const DEFAULT_GC_EVERY: u64 = 25;
/// Default maintenance sweep cadence (5 minutes). Overridable via
/// `STUDIO_SOURCE_EXPORT_CACHE_SWEEP_INTERVAL_SECS`.
pub(super) const DEFAULT_SWEEP_INTERVAL: Duration = Duration::from_secs(300);
/// Minimum interval between post-push triggered background sweeps.
const POST_USE_SWEEP_MIN_GAP: Duration = Duration::from_secs(60);
/// Bounded timeout for `git gc --prune=now`.
const GC_TIMEOUT: Duration = Duration::from_secs(120);

/// Per-repo metadata files stored inside `<cache_root>/<uuid>/`.
pub(super) const LAST_USED_FILE: &str = ".studio-last-used";
pub(super) const GC_STATE_FILE: &str = ".studio-gc-state";

/// Pure path resolution for the export cache root:
/// 1. `STUDIO_SOURCE_EXPORT_CACHE_DIR` (explicit operator/test override)
/// 2. `<STUDIO_DATA_DIR>/source-export-cache`
/// 3. Sibling `source-export-cache` beside `WALGIT__CACHE__DIR` (on the same persistent volume)
/// 4. Fallback: `<temp_dir>/studio-source-export-cache`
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
        return PathBuf::from(data_dir).join("source-export-cache");
    }
    if let Some(walgit_dir) = walgit_cache_dir.filter(|value| !value.is_empty()) {
        let walgit = PathBuf::from(walgit_dir);
        return match walgit.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != Path::new("/") => {
                parent.join("source-export-cache")
            }
            _ => walgit.join("source-export-cache"),
        };
    }
    temp_dir.join("studio-source-export-cache")
}

/// Root directory holding per-repository bare caches.
pub(super) fn cache_root() -> PathBuf {
    resolve_cache_root(
        studio_core::env::var_os("STUDIO_SOURCE_EXPORT_CACHE_DIR"),
        studio_core::env::var_os("STUDIO_DATA_DIR"),
        studio_core::env::var_os("WALGIT__CACHE__DIR"),
        std::env::temp_dir(),
    )
}

/// Parse a byte size from a plain integer or with an optional unit suffix
/// (`B`, `K`/`KiB`, `KB`, `M`/`MiB`, `MB`, `G`/`GiB`, `GB`, case-insensitive).
pub(super) fn parse_byte_size(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let split = trimmed
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (digits, unit) = trimmed.split_at(split);
    let value: u64 = digits.parse().ok()?;
    let multiplier: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kib" => 1024,
        "kb" => 1_000,
        "m" | "mib" => 1024 * 1024,
        "mb" => 1_000_000,
        "g" | "gib" => 1024 * 1024 * 1024,
        "gb" => 1_000_000_000,
        _ => return None,
    };
    value.checked_mul(multiplier)
}

/// Configured total cache size cap in bytes (default 2 GiB).
pub(super) fn max_cache_bytes() -> u64 {
    match studio_core::env::var("STUDIO_SOURCE_EXPORT_CACHE_MAX_BYTES") {
        Ok(raw) if !raw.trim().is_empty() => match parse_byte_size(&raw) {
            Some(bytes) => bytes,
            None => {
                tracing::warn!(
                    value = %raw,
                    default = DEFAULT_MAX_CACHE_BYTES,
                    "invalid STUDIO_SOURCE_EXPORT_CACHE_MAX_BYTES; using default"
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
                    "invalid cache duration setting; using default"
                );
                default
            }
        },
        _ => default,
    }
}

/// Configured idle eviction TTL (default 7 days).
pub(super) fn idle_ttl() -> Duration {
    parse_duration_secs_env("STUDIO_SOURCE_EXPORT_CACHE_IDLE_TTL_SECS", DEFAULT_IDLE_TTL)
}

/// Configured per-repo `git gc` interval (default 24 hours).
pub(super) fn gc_interval() -> Duration {
    parse_duration_secs_env(
        "STUDIO_SOURCE_EXPORT_CACHE_GC_INTERVAL_SECS",
        DEFAULT_GC_INTERVAL,
    )
}

/// Configured per-repo fetch count between `git gc` runs (default 25).
pub(super) fn gc_every_uses() -> u64 {
    match studio_core::env::var("STUDIO_SOURCE_EXPORT_CACHE_GC_EVERY") {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u64>() {
            Ok(count) => count,
            Err(_) => {
                tracing::warn!(
                    value = %raw,
                    default = DEFAULT_GC_EVERY,
                    "invalid STUDIO_SOURCE_EXPORT_CACHE_GC_EVERY; using default"
                );
                DEFAULT_GC_EVERY
            }
        },
        _ => DEFAULT_GC_EVERY,
    }
}

/// Configured maintenance sweep interval (default 5 minutes).
pub(super) fn sweep_interval() -> Duration {
    parse_duration_secs_env(
        "STUDIO_SOURCE_EXPORT_CACHE_SWEEP_INTERVAL_SECS",
        DEFAULT_SWEEP_INTERVAL,
    )
}

/// Directory for one repository's bare cache. `repository_id` is a `Uuid`, so
/// its hyphenated display form is strictly ASCII hex and hyphens.
pub(super) fn repo_dir(root: &Path, repository_id: Uuid) -> PathBuf {
    root.join(repository_id.to_string())
}

pub(super) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Exclusive lease on a repository's bare cache directory.
pub(super) struct RepoCacheGuard {
    repository_id: Uuid,
    path: PathBuf,
    _permit: OwnedMutexGuard<()>,
}

impl RepoCacheGuard {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

fn repo_mutex(repository_id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = REPO_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(repository_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Acquire the per-repository async mutex and return a guard pointing at the
/// repository's bare cache directory. Never holds the map mutex across `.await`.
pub(super) async fn lock(repository_id: Uuid) -> RepoCacheGuard {
    let mutex = repo_mutex(repository_id);
    let permit = mutex.lock_owned().await;
    RepoCacheGuard {
        repository_id,
        path: repo_dir(&cache_root(), repository_id),
        _permit: permit,
    }
}

fn valid_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_initialized_bare(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir()
}

async fn touch_last_used(dir: &Path, now_secs: u64) {
    if let Err(error) = tokio::fs::write(dir.join(LAST_USED_FILE), format!("{now_secs}\n")).await {
        tracing::debug!(%error, path = %dir.display(), "could not update export cache last-used marker");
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
        tracing::debug!(%error, path = %dir.display(), "could not update export cache gc marker");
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

fn read_unavailable() -> AppError {
    AppError::Unavailable(
        concat!(
            "Our Git could not be read. ",
            studio_core::product_name!(),
            " retries the export."
        )
        .into(),
    )
}

async fn init_bare(dir: &Path, ours_auth: &str) -> AppResult<()> {
    reset_dir(dir).await?;
    if git(dir, ours_auth, QUICK, &["init", "--bare", "--quiet"])
        .await?
        .code
        != 0
    {
        return Err(read_unavailable());
    }
    let now = now_unix_secs();
    touch_last_used(dir, now).await;
    write_gc_state(dir, now, 0).await;
    Ok(())
}

async fn try_fetch(
    dir: &Path,
    ours_auth: &str,
    our_remote: &str,
    reference: &str,
    local_ref: &str,
) -> AppResult<Option<String>> {
    let source = format!("+{reference}:{local_ref}");
    let fetched = git(
        dir,
        ours_auth,
        TRANSFER,
        &["fetch", "--quiet", "--no-tags", our_remote, &source],
    )
    .await?;
    if fetched.code != 0 {
        return Ok(None);
    }
    let parsed = git(dir, ours_auth, QUICK, &["rev-parse", "--verify", local_ref]).await?;
    if parsed.code != 0 {
        return Ok(None);
    }
    let tip = parsed.stdout.trim().to_owned();
    if !valid_oid(&tip) {
        return Ok(None);
    }
    Ok(Some(tip))
}

/// Incrementally fetch `reference` from `our_remote` into the guarded bare
/// cache as `local_ref` and return the resolved tip SHA.
///
/// If a warm cache fails (e.g. corrupt packfile, truncated `HEAD`, or stale
/// lock file left by an interrupted process), the cache directory is wiped and
/// re-initialized once before retrying.
pub(super) async fn fetch_into_cache(
    guard: &RepoCacheGuard,
    our_remote: &str,
    reference: &str,
    local_ref: &str,
) -> AppResult<String> {
    let ours_auth = format!("Bearer {}", our_git_token()?);
    let dir = guard.path();
    let warm = is_initialized_bare(dir);
    if !warm {
        init_bare(dir, &ours_auth).await?;
    }
    if let Some(tip) = try_fetch(dir, &ours_auth, our_remote, reference, local_ref).await? {
        touch_last_used(dir, now_unix_secs()).await;
        return Ok(tip);
    }
    if !warm {
        return Err(read_unavailable());
    }
    tracing::warn!(
        repository_id = %guard.repository_id,
        "source export bare cache fetch failed; wiping cache and retrying once"
    );
    init_bare(dir, &ours_auth).await?;
    let tip = try_fetch(dir, &ours_auth, our_remote, reference, local_ref)
        .await?
        .ok_or_else(read_unavailable)?;
    touch_last_used(dir, now_unix_secs()).await;
    Ok(tip)
}

/// Run periodic `git gc --prune=now --quiet` on the guarded bare repository when
/// due by fetch count or elapsed interval. Never fails the caller: any timeout
/// or error is logged as a warning and ignored. Uses `hardened(dir, None)` so no
/// credentials ever enter the `git gc` environment or `.git/config`.
///
/// Returns `true` if `git gc` ran and exited cleanly.
pub(super) async fn maybe_gc(guard: &RepoCacheGuard) -> bool {
    maybe_gc_with(guard, now_unix_secs(), gc_interval(), gc_every_uses()).await
}

pub(super) async fn maybe_gc_with(
    guard: &RepoCacheGuard,
    now_secs: u64,
    interval: Duration,
    every_uses: u64,
) -> bool {
    let dir = guard.path();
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
            .args(["gc", "--prune=now", "--quiet"])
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
            tracing::debug!(
                repository_id = %guard.repository_id,
                uses,
                "source export bare cache git gc completed"
            );
            true
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail: String = stderr.trim().chars().take(300).collect();
            tracing::warn!(
                repository_id = %guard.repository_id,
                code = output.status.code().unwrap_or(-1),
                stderr = %detail,
                "source export bare cache git gc exited non-zero; continuing"
            );
            false
        }
        Ok(Err(error)) => {
            tracing::warn!(
                %error,
                repository_id = %guard.repository_id,
                "source export bare cache git gc could not start; continuing"
            );
            false
        }
        Err(_) => {
            tracing::warn!(
                repository_id = %guard.repository_id,
                timeout_secs = GC_TIMEOUT.as_secs(),
                "source export bare cache git gc timed out; continuing"
            );
            false
        }
    }
}

/// Complete a cache use: run periodic `git gc` while holding the per-repo mutex,
/// release the mutex, and trigger a rate-limited background maintenance sweep if due.
pub(super) async fn finish_use(guard: RepoCacheGuard) {
    let _ = maybe_gc(&guard).await;
    drop(guard);
    schedule_sweep_if_due(POST_USE_SWEEP_MIN_GAP, None);
}

/// Summary of one maintenance sweep over the export cache root.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SweepStats {
    pub(super) scanned_repos: usize,
    pub(super) initial_bytes: u64,
    pub(super) remaining_bytes: u64,
    pub(super) evicted_orphan: usize,
    pub(super) evicted_idle: usize,
    pub(super) evicted_lru: usize,
    pub(super) freed_bytes: u64,
    pub(super) skipped_busy: usize,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    repository_id: Uuid,
    path: PathBuf,
    last_used_secs: u64,
    size_bytes: u64,
}

/// Iteratively compute total byte size under `root` without following symlinks.
pub(super) fn dir_size_bytes(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                total = total.saturating_add(meta.len());
            } else if file_type.is_dir() {
                stack.push(path);
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Scan direct child UUID directories of `root` (skipping symlinks and non-UUID entries).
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
        let Ok(repository_id) = Uuid::parse_str(name) else {
            continue;
        };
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
            repository_id,
            path,
            last_used_secs,
            size_bytes,
        });
    }
    found
}

/// Query the set of repository IDs that currently have an active, selected, unarchived
/// Our Git export target in Postgres.
pub(super) async fn active_export_repositories(
    pool: &sqlx::PgPool,
) -> Result<HashSet<Uuid>, sqlx::Error> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.repository_id
         FROM source_export_targets t
         JOIN our_git_repositories r ON r.id = t.repository_id AND r.selected
         JOIN projects p ON p.id = t.project_id AND p.archived_at IS NULL
         JOIN provider_connections c ON c.id = r.id AND c.library_id = 'our-git' AND c.state = 'active'",
    )
    .fetch_all(pool)
    .await?;
    Ok(ids.into_iter().collect())
}

/// Evict orphaned bare caches (when `active_repositories` is provided), idle bare caches
/// past `idle_ttl`, and least-recently-used caches until total size is at or below
/// `max_bytes`.
///
/// Acquires each repository's async mutex with non-blocking `try_lock_owned` so
/// actively-exporting repositories are skipped without blocking or deleting files
/// mid-push. Re-checks last-used timestamps under the lock to avoid evicting a
/// repository that was refreshed between scanning and locking.
async fn sweep_entries(
    entries: Vec<CacheEntry>,
    now_secs: u64,
    max_bytes: u64,
    idle_ttl: Duration,
    active_repositories: Option<&HashSet<Uuid>>,
) -> SweepStats {
    let initial_bytes: u64 = entries
        .iter()
        .fold(0u64, |acc, item| acc.saturating_add(item.size_bytes));
    let mut stats = SweepStats {
        scanned_repos: entries.len(),
        initial_bytes,
        remaining_bytes: initial_bytes,
        ..SweepStats::default()
    };

    // Phase 0: DB-backed orphan pruning. Evicts cached directories whose export target
    // is disconnected, deselected, revoked, or belongs to an archived/deleted project.
    let after_orphan = if let Some(active) = active_repositories {
        let mut kept = Vec::with_capacity(entries.len());
        for mut entry in entries {
            if active.contains(&entry.repository_id) {
                kept.push(entry);
                continue;
            }
            let mutex = repo_mutex(entry.repository_id);
            let Ok(permit) = mutex.try_lock_owned() else {
                stats.skipped_busy += 1;
                continue;
            };
            // Skip if an export refreshed this directory after the scan started.
            let fresh_last_used = read_last_used_secs(&entry.path).await;
            if fresh_last_used > entry.last_used_secs {
                drop(permit);
                entry.last_used_secs = fresh_last_used;
                kept.push(entry);
                continue;
            }
            if remove_with_guard(RepoCacheGuard {
                repository_id: entry.repository_id,
                path: entry.path,
                _permit: permit,
            })
            .await
            {
                stats.evicted_orphan += 1;
                stats.freed_bytes = stats.freed_bytes.saturating_add(entry.size_bytes);
                stats.remaining_bytes = stats.remaining_bytes.saturating_sub(entry.size_bytes);
            }
        }
        kept
    } else {
        entries
    };

    let idle_secs = idle_ttl.as_secs();
    let mut remaining = Vec::with_capacity(after_orphan.len());

    // Phase 1: Idle-TTL eviction.
    for mut entry in after_orphan {
        if now_secs.saturating_sub(entry.last_used_secs) < idle_secs {
            remaining.push(entry);
            continue;
        }
        let mutex = repo_mutex(entry.repository_id);
        let Ok(permit) = mutex.try_lock_owned() else {
            stats.skipped_busy += 1;
            continue;
        };
        // Re-check last-used under the lock in case an export finished after scan.
        let fresh_last_used = read_last_used_secs(&entry.path).await;
        if fresh_last_used > entry.last_used_secs
            || now_secs.saturating_sub(fresh_last_used) < idle_secs
        {
            drop(permit);
            entry.last_used_secs = fresh_last_used;
            remaining.push(entry);
            continue;
        }
        if remove_with_guard(RepoCacheGuard {
            repository_id: entry.repository_id,
            path: entry.path,
            _permit: permit,
        })
        .await
        {
            stats.evicted_idle += 1;
            stats.freed_bytes = stats.freed_bytes.saturating_add(entry.size_bytes);
            stats.remaining_bytes = stats.remaining_bytes.saturating_sub(entry.size_bytes);
        }
    }

    // Phase 2: LRU size-cap eviction.
    if stats.remaining_bytes > max_bytes {
        remaining.sort_by_key(|entry| (entry.last_used_secs, entry.repository_id));
        for entry in remaining {
            if stats.remaining_bytes <= max_bytes {
                break;
            }
            let mutex = repo_mutex(entry.repository_id);
            let Ok(permit) = mutex.try_lock_owned() else {
                stats.skipped_busy += 1;
                continue;
            };
            // Skip if the repo was refreshed after the scan started.
            let fresh_last_used = read_last_used_secs(&entry.path).await;
            if fresh_last_used > entry.last_used_secs {
                drop(permit);
                continue;
            }
            if remove_with_guard(RepoCacheGuard {
                repository_id: entry.repository_id,
                path: entry.path,
                _permit: permit,
            })
            .await
            {
                stats.evicted_lru += 1;
                stats.freed_bytes = stats.freed_bytes.saturating_add(entry.size_bytes);
                stats.remaining_bytes = stats.remaining_bytes.saturating_sub(entry.size_bytes);
            }
        }
    }

    if stats.evicted_orphan > 0 || stats.evicted_idle > 0 || stats.evicted_lru > 0 {
        tracing::info!(
            scanned_repos = stats.scanned_repos,
            evicted_orphan = stats.evicted_orphan,
            evicted_idle = stats.evicted_idle,
            evicted_lru = stats.evicted_lru,
            freed_bytes = stats.freed_bytes,
            remaining_bytes = stats.remaining_bytes,
            max_bytes,
            skipped_busy = stats.skipped_busy,
            "source export bare cache maintenance sweep completed"
        );
    }
    stats
}

/// Evict orphaned, idle, and least-recently-used bare caches under `root`.
#[cfg(test)]
pub(super) async fn sweep_root(
    root: &Path,
    now_secs: u64,
    max_bytes: u64,
    idle_ttl: Duration,
    active_repositories: Option<&HashSet<Uuid>>,
) -> SweepStats {
    let root_owned = root.to_path_buf();
    let entries = tokio::task::spawn_blocking(move || scan_cache_root(root_owned))
        .await
        .unwrap_or_default();
    sweep_entries(entries, now_secs, max_bytes, idle_ttl, active_repositories).await
}

/// Scan `root` first, then (when non-empty and `pool` is provided) query Postgres for
/// active export repositories and run orphan + idle-TTL + LRU eviction.
///
/// Scanning before querying Postgres prevents a race where a newly connected target's
/// cache directory appears between the DB query and the directory scan. If the DB query
/// fails, orphan pruning is skipped cleanly so transient DB errors never wipe live caches.
pub(super) async fn sweep_root_with_pool(
    root: &Path,
    now_secs: u64,
    max_bytes: u64,
    idle_ttl: Duration,
    pool: Option<&sqlx::PgPool>,
) -> SweepStats {
    let root_owned = root.to_path_buf();
    let entries = tokio::task::spawn_blocking(move || scan_cache_root(root_owned))
        .await
        .unwrap_or_default();
    if entries.is_empty() {
        return SweepStats::default();
    }
    let active_repositories = match pool {
        Some(pool) => match active_export_repositories(pool).await {
            Ok(active) => Some(active),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "could not query active export repositories; skipping orphan pruning for this sweep"
                );
                None
            }
        },
        None => None,
    };
    sweep_entries(
        entries,
        now_secs,
        max_bytes,
        idle_ttl,
        active_repositories.as_ref(),
    )
    .await
}

/// Run one maintenance sweep against the configured cache root and limits.
pub(super) async fn sweep(pool: Option<&sqlx::PgPool>) -> SweepStats {
    sweep_root_with_pool(
        &cache_root(),
        now_unix_secs(),
        max_cache_bytes(),
        idle_ttl(),
        pool,
    )
    .await
}

struct SweepFlagGuard;

impl Drop for SweepFlagGuard {
    fn drop(&mut self) {
        SWEEP_RUNNING.store(false, Ordering::Release);
    }
}

/// Spawn a non-blocking background maintenance sweep if none is running and at
/// least `min_gap` has elapsed since the previous sweep.
///
/// DB-backed sweeps (`pool.is_some()`) track their cadence independently in
/// `LAST_ORPHAN_SWEEP` so frequent post-push sweeps (`pool.is_none()`) cannot
/// starve periodic orphan pruning on busy instances.
pub(super) fn schedule_sweep_if_due(min_gap: Duration, pool: Option<sqlx::PgPool>) {
    let with_db = pool.is_some();
    let due = {
        let tracker = if with_db {
            &LAST_ORPHAN_SWEEP
        } else {
            &LAST_SWEEP
        };
        let last = tracker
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
    let now = Instant::now();
    {
        let mut last = LAST_SWEEP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last = Some(now);
    }
    if with_db {
        let mut last = LAST_ORPHAN_SWEEP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last = Some(now);
    }
    tokio::spawn(async move {
        let _guard = SweepFlagGuard;
        let _ = sweep(pool.as_ref()).await;
    });
}

async fn remove_with_guard(guard: RepoCacheGuard) -> bool {
    let repository_id = guard.repository_id;
    let removed = match tokio::fs::remove_dir_all(guard.path()).await {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::warn!(
                %error,
                %repository_id,
                "could not remove source export bare cache directory"
            );
            false
        }
    };
    // Remove the mutex entry only if no other task holds a clone of the Arc
    // (strong_count == 2 means only the map and our `guard._permit` hold it).
    let mut map = REPO_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if map
        .get(&repository_id)
        .is_some_and(|arc| Arc::strong_count(arc) == 2)
    {
        map.remove(&repository_id);
    }
    drop(map);
    drop(guard);
    removed
}

/// Remove a repository's bare cache directory (called when its export target is
/// disconnected, its repository is deselected/revoked, or its project is archived).
/// Uses a non-blocking `try_lock_owned` fast-path so an idle cache is deleted
/// immediately, and falls back to a background task when a push is currently
/// in-flight so HTTP handlers never stall behind a long Git transfer.
pub(crate) async fn remove(repository_id: Uuid) {
    let mutex = repo_mutex(repository_id);
    let path = repo_dir(&cache_root(), repository_id);
    match mutex.clone().try_lock_owned() {
        Ok(permit) => {
            drop(mutex);
            remove_with_guard(RepoCacheGuard {
                repository_id,
                path,
                _permit: permit,
            })
            .await;
        }
        Err(_) => {
            tokio::spawn(async move {
                let permit = mutex.lock_owned().await;
                remove_with_guard(RepoCacheGuard {
                    repository_id,
                    path,
                    _permit: permit,
                })
                .await;
            });
        }
    }
}
