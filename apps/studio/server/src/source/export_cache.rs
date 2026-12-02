//! Persistent per-repository bare Git cache for Our Git export pushes.
//!
//! Each Our Git repository gets its own bare repository under the cache root,
//! guarded by a per-repository async mutex so concurrent base-branch and pull
//! request pushes for the same repository share objects safely without
//! corrupting `.git` state. Credentials and remote URLs are never persisted in
//! the cached repository's `config`: every `git` command receives them only on
//! the command line or via `hardened()` environment variables.
use super::{
    export::{QUICK, TRANSFER, git},
    git::our_git_token,
};
use crate::error::{AppError, AppResult};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;

static REPO_LOCKS: LazyLock<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// Root directory holding per-repository bare caches.
/// Configurable via `STUDIO_SOURCE_EXPORT_CACHE_DIR`; defaults to a dedicated
/// subdirectory under `std::env::temp_dir()`.
pub(super) fn cache_root() -> PathBuf {
    studio_core::env::var_os("STUDIO_SOURCE_EXPORT_CACHE_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("studio-source-export-cache"))
}

/// Directory for one repository's bare cache. `repository_id` is a `Uuid`, so
/// its hyphenated display form is strictly ASCII hex and hyphens.
pub(super) fn repo_dir(root: &Path, repository_id: Uuid) -> PathBuf {
    root.join(repository_id.to_string())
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

/// Acquire the per-repository async mutex and return a guard pointing at the
/// repository's bare cache directory. Never holds the map mutex across `.await`.
pub(super) async fn lock(repository_id: Uuid) -> RepoCacheGuard {
    let repo_mutex = {
        let mut map = REPO_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(repository_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let permit = repo_mutex.lock_owned().await;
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
    try_fetch(dir, &ours_auth, our_remote, reference, local_ref)
        .await?
        .ok_or_else(read_unavailable)
}

async fn remove_with_guard(guard: RepoCacheGuard) {
    let repository_id = guard.repository_id;
    match tokio::fs::remove_dir_all(guard.path()).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(
                %error,
                %repository_id,
                "could not remove source export bare cache directory"
            );
        }
    }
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
}

/// Remove a repository's bare cache directory (called when its export target is
/// disconnected). Uses a non-blocking `try_lock_owned` fast-path so an idle
/// cache is deleted immediately, and falls back to a background task when a push
/// is currently in-flight so the HTTP disconnect handler never stalls behind a
/// long Git transfer.
pub(super) async fn remove(repository_id: Uuid) {
    let repo_mutex = {
        let mut map = REPO_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(repository_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let path = repo_dir(&cache_root(), repository_id);
    match repo_mutex.clone().try_lock_owned() {
        Ok(permit) => {
            drop(repo_mutex);
            remove_with_guard(RepoCacheGuard {
                repository_id,
                path,
                _permit: permit,
            })
            .await;
        }
        Err(_) => {
            tokio::spawn(async move {
                let permit = repo_mutex.lock_owned().await;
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
