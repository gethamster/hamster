//! Short DB-validated viewer-scoped TTL cache for `changes::list` and `changes::detail`.
//!
//! Safety invariants:
//! - Callers ALWAYS run `CurrentUser` authentication and `authorize` / `require_change`
//!   (`authz.check`) BEFORE consulting this cache.
//! - Every cache hit validates (1) TTL (<= 5 s), (2) the in-process project mutation epoch,
//!   (3) exact viewer `Permissions` bits (and per-repository permissions for `list`), and
//!   (4) a single live Postgres watermark query covering submissions, merged revisions,
//!   export pulls, thread titles, repositories, media attachments, and validation runs.
//! - Any mutation (new change, head update, approval, merge, rejection, comment, media
//!   attach, permission change) invalidates the cache immediately.
use super::{Change, ChangeId, Permissions};
use crate::error::AppResult;
use sqlx::PgPool;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use uuid::Uuid;

const CACHE_TTL: Duration = Duration::from_secs(5);
const GITHUB_LIST_CACHE_TTL: Duration = Duration::from_secs(30);
const GITHUB_REPO_PR_LIST_CACHE_TTL: Duration = Duration::from_secs(20);
const GITHUB_PR_DETAILS_CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_LIST_ENTRIES: usize = 256;
const MAX_DETAIL_ENTRIES: usize = 512;
const MAX_GITHUB_LIST_ENTRIES: usize = 256;
const MAX_GITHUB_REPO_PR_LIST_ENTRIES: usize = 256;
const MAX_GITHUB_PR_DETAILS_ENTRIES: usize = 512;

static GLOBAL_EPOCH: AtomicU64 = AtomicU64::new(1);
static PROJECT_EPOCHS: OnceLock<Mutex<HashMap<Uuid, u64>>> = OnceLock::new();

/// Bumps the invalidation epoch for `project` so any cached list or detail entry for it
/// misses immediately on the very next poll.
pub(crate) fn invalidate_project(project: Uuid) {
    let next = GLOBAL_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut map) = PROJECT_EPOCHS.get_or_init(Default::default).lock() {
        map.insert(project, next);
    }
}

pub(super) fn project_epoch(project: Uuid) -> u64 {
    PROJECT_EPOCHS
        .get_or_init(Default::default)
        .lock()
        .ok()
        .and_then(|map| map.get(&project).copied())
        .unwrap_or(0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PermissionsKey {
    pub(super) read: bool,
    pub(super) write: bool,
    pub(super) merge: bool,
    pub(super) github: bool,
    pub(super) archived: bool,
}

impl From<Permissions> for PermissionsKey {
    fn from(p: Permissions) -> Self {
        Self {
            read: p.read,
            write: p.write,
            merge: p.merge,
            github: p.github,
            archived: p.archived,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ListWatermark {
    pub(super) submissions: String,
    pub(super) revisions: String,
    pub(super) exports: String,
    pub(super) threads: String,
    pub(super) repos: String,
    pub(super) thread_bindings: i64,
    pub(super) github_repos: String,
    pub(super) external_changes: String,
}

impl ListWatermark {
    pub(super) fn has_github_repos(&self) -> bool {
        !self.github_repos.starts_with("0:")
    }
}

/// One fast Postgres round-trip capturing the exact state of all tables that feed
/// `changes::list` for `(org, project)`.
pub(super) async fn list_watermark(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<ListWatermark> {
    let row: (String, String, String, String, String, i64, String, String) = sqlx::query_as(
        "SELECT
            (SELECT count(*)::text || ':' || COALESCE(max(updated_at)::text, '')
               FROM source_submissions WHERE project_id = $1)
              || '|' || (SELECT count(*)::text || ':' || COALESCE(max(j.updated_at)::text, '')
                    FROM verdict_refresh_jobs j JOIN source_submissions s ON s.id=j.submission_id
                   WHERE s.project_id=$1)
              || '|' || (SELECT count(*)::text || ':' || COALESCE(max(v.recorded_at)::text, '')
                    FROM team_validation_runs v JOIN team_work w ON w.thread_id=v.thread_id
                   WHERE w.project_id=$1 AND v.command->>1='run'),
            (SELECT count(*)::text || ':' || COALESCE(max(observed_at)::text, '')
               FROM source_merged_revisions WHERE project_id = $1),
            (SELECT count(*)::text || ':' || COALESCE(max(x.updated_at)::text, '')
               FROM source_export_pulls x
               JOIN our_git_repositories g ON g.id = x.repository_id
              WHERE g.project_id = $1),
            (SELECT count(*)::text || ':' || COALESCE(max(r.updated_at)::text, '')
               FROM resources r
              WHERE r.project_id = $1 AND r.org_id = $2 AND r.kind = 'thread'),
            (SELECT count(*)::text || ':' || COALESCE(
                    string_agg(id::text || ':' || COALESCE(access_project_id::text, '') || ':' || base_branch, ',' ORDER BY id),
                    ''
                )
               FROM our_git_repositories WHERE project_id = $1),
            (SELECT count(*)
               FROM thread_source_bindings b
               JOIN resources r ON r.id = b.thread_id AND r.project_id = b.project_id
              WHERE b.project_id = $1 AND r.org_id = $2 AND r.kind = 'thread'
                AND b.repositories @> '[{\"provider\":\"our_git\"}]'::jsonb),
            (SELECT count(*)::text || ':' || COALESCE(
                    string_agg(repository_id::text || ':' || installation_id::text || ':' || full_name || ':' || COALESCE(base_branch, default_branch), ',' ORDER BY repository_id),
                    ''
                )
               FROM project_repositories WHERE project_id = $1 AND org_id = $2),
            (SELECT count(*)::text || ':' || COALESCE(max(updated_at)::text, '')
               FROM thread_external_changes WHERE project_id = $1 AND provider = 'github')",
    )
    .bind(project)
    .bind(org)
    .fetch_one(pool)
    .await?;
    Ok(ListWatermark {
        submissions: row.0,
        revisions: row.1,
        exports: row.2,
        threads: row.3,
        repos: row.4,
        thread_bindings: row.5,
        github_repos: row.6,
        external_changes: row.7,
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct DetailWatermark {
    pub(super) token: String,
    pub(super) cacheable: bool,
}

/// One fast Postgres round-trip capturing the exact state of a single change for
/// `changes::detail`. Returns `cacheable: false` for live GitHub PRs, live thread branches,
/// or raised branches whose head follows external Git pushes outside Postgres.
pub(super) async fn detail_watermark(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    id: &ChangeId,
    raw_id: &str,
) -> AppResult<DetailWatermark> {
    match id {
        ChangeId::Submission(sub_id) => {
            let row: Option<(String, bool)> = sqlx::query_as(
                "SELECT
                    s.state || '|' || s.head_sha || '|' || s.base_sha || '|'
                    || COALESCE(s.merge_sha, '') || '|' || s.updated_at::text || '|'
                    || COALESCE(md5(s.description), '') || '|'
                    || COALESCE(md5(s.file_stats::text), '') || '|'
                    || COALESCE((SELECT r.updated_at::text FROM resources r WHERE r.id = s.thread_id), '') || '|'
                    || COALESCE((SELECT count(*)::text || ':' || COALESCE(max(m.observed_at)::text, '')
                                   FROM source_merged_revisions m
                                  WHERE m.project_id = s.project_id AND m.repository_id = s.repository_id::text), '') || '|'
                    || COALESCE((SELECT count(*)::text || ':' || COALESCE(max(a.attached_at)::text, '') || ':' || COALESCE(max(a.removed_at)::text, '')
                                   FROM media_attachments a
                                   JOIN media m ON m.id = a.media_id
                                  WHERE a.target_kind = 'change' AND a.target_id = $3 AND m.state = 'ready'), '') || '|'
                    || COALESCE((SELECT count(*)::text || ':' || COALESCE(max(v.recorded_at)::text, '')
                                   FROM team_validation_runs v
                                  WHERE v.thread_id = s.thread_id), '') || '|'
                    || COALESCE((SELECT j.updated_at::text FROM verdict_refresh_jobs j
                                  WHERE j.submission_id=s.id), '') || '|'
                    || COALESCE((SELECT count(*)::text || ':' || COALESCE(max(x.updated_at)::text, '')
                                   FROM source_export_pulls x
                                  WHERE x.repository_id = s.repository_id AND x.thread_id = s.thread_id), ''),
                    (s.state IN ('merged', 'rejected') OR s.source_branch IS NULL)
                 FROM source_submissions s
                 JOIN projects p ON p.id = s.project_id
                WHERE s.id = $1 AND s.project_id = $2 AND p.org_id = $4",
            )
            .bind(sub_id)
            .bind(project)
            .bind(raw_id)
            .bind(org)
            .fetch_optional(pool)
            .await?;
            Ok(match row {
                Some((token, cacheable)) => DetailWatermark { token, cacheable },
                None => DetailWatermark {
                    token: String::new(),
                    cacheable: false,
                },
            })
        }
        ChangeId::Revision(rev_id) => {
            let row: Option<String> = sqlx::query_scalar(
                "SELECT
                    s.commit_sha || '|' || s.observed_at::text || '|'
                    || COALESCE((SELECT count(*)::text || ':' || COALESCE(max(a.attached_at)::text, '') || ':' || COALESCE(max(a.removed_at)::text, '')
                                   FROM media_attachments a
                                   JOIN media m ON m.id = a.media_id
                                  WHERE a.target_kind = 'change' AND a.target_id = $3 AND m.state = 'ready'), '')
                 FROM source_merged_revisions s
                 JOIN projects p ON p.id = s.project_id
                WHERE s.id = $1 AND s.project_id = $2 AND p.org_id = $4",
            )
            .bind(rev_id)
            .bind(project)
            .bind(raw_id)
            .bind(org)
            .fetch_optional(pool)
            .await?;
            Ok(match row {
                Some(token) => DetailWatermark {
                    token,
                    cacheable: true,
                },
                None => DetailWatermark {
                    token: String::new(),
                    cacheable: false,
                },
            })
        }
        ChangeId::Thread(..) | ChangeId::Github(..) => Ok(DetailWatermark {
            token: String::new(),
            cacheable: false,
        }),
    }
}

type ListCacheKey = (Uuid, Uuid, Uuid, bool);

#[derive(Clone)]
pub(super) struct CachedListEntry {
    pub(super) expires_at: Instant,
    pub(super) epoch: u64,
    pub(super) permissions: PermissionsKey,
    pub(super) watermark: ListWatermark,
    pub(super) repo_permissions: Vec<(Uuid, PermissionsKey)>,
    pub(super) json_bytes: Vec<u8>,
    pub(super) etag: String,
}

type DetailCacheKey = (Uuid, Uuid, Uuid, String);

#[derive(Clone)]
pub(super) struct CachedDetailEntry {
    pub(super) expires_at: Instant,
    pub(super) epoch: u64,
    pub(super) permissions: PermissionsKey,
    pub(super) watermark: String,
    pub(super) json_bytes: Vec<u8>,
    pub(super) etag: String,
}

type ListStore = Mutex<(
    HashMap<ListCacheKey, CachedListEntry>,
    VecDeque<ListCacheKey>,
)>;
type DetailStore = Mutex<(
    HashMap<DetailCacheKey, CachedDetailEntry>,
    VecDeque<DetailCacheKey>,
)>;

static LIST_CACHE: OnceLock<ListStore> = OnceLock::new();
static DETAIL_CACHE: OnceLock<DetailStore> = OnceLock::new();

pub(super) fn get_list(key: &ListCacheKey) -> Option<CachedListEntry> {
    let store = LIST_CACHE.get_or_init(Default::default);
    let guard = store.lock().ok()?;
    let entry = guard.0.get(key)?;
    (entry.expires_at > Instant::now()).then(|| entry.clone())
}

pub(super) fn put_list(key: ListCacheKey, entry: CachedListEntry) {
    let store = LIST_CACHE.get_or_init(Default::default);
    let Ok(mut guard) = store.lock() else {
        return;
    };
    if !guard.0.contains_key(&key) {
        while guard.0.len() >= MAX_LIST_ENTRIES {
            let Some(oldest) = guard.1.pop_front() else {
                break;
            };
            guard.0.remove(&oldest);
        }
        guard.1.push_back(key);
    }
    guard.0.insert(key, entry);
}

pub(super) fn get_detail(key: &DetailCacheKey) -> Option<CachedDetailEntry> {
    let store = DETAIL_CACHE.get_or_init(Default::default);
    let guard = store.lock().ok()?;
    let entry = guard.0.get(key)?;
    (entry.expires_at > Instant::now()).then(|| entry.clone())
}

pub(super) fn put_detail(key: DetailCacheKey, entry: CachedDetailEntry) {
    let store = DETAIL_CACHE.get_or_init(Default::default);
    let Ok(mut guard) = store.lock() else {
        return;
    };
    if !guard.0.contains_key(&key) {
        while guard.0.len() >= MAX_DETAIL_ENTRIES {
            let Some(oldest) = guard.1.pop_front() else {
                break;
            };
            guard.0.remove(&oldest);
        }
        guard.1.push_back(key.clone());
    }
    guard.0.insert(key, entry);
}

pub(super) fn next_expiry() -> Instant {
    Instant::now() + CACHE_TTL
}

/// Cache key for raw GitHub PR lists (before per-viewer permission application).
///
/// Safety invariants:
/// - Includes `(org, project, sorted reachable_repo_ids, watermark)` so two viewers with
///   different GitHub repository reach NEVER share a cached PR list.
/// - Validated against `project_epoch(project)` and a short 30 s TTL, and immediately
///   invalidated on GitHub `pull_request`/`push` webhooks and Studio change mutations.
/// - Error responses and partial failures (`errors` non-empty) are never cached.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct GithubListCacheKey {
    pub(super) org: Uuid,
    pub(super) project: Uuid,
    pub(super) reachable_repo_ids: Vec<i64>,
    pub(super) watermark: ListWatermark,
}

#[derive(Clone)]
struct CachedGithubListEntry {
    expires_at: Instant,
    epoch: u64,
    changes: Vec<Change>,
}

type GithubListStore = Mutex<(
    HashMap<GithubListCacheKey, CachedGithubListEntry>,
    VecDeque<GithubListCacheKey>,
)>;
type GithubListFlightKey = (GithubListCacheKey, u64);
type GithubListFlightPayload = (Vec<Change>, Vec<String>);
type GithubListFlightMap =
    Mutex<HashMap<GithubListFlightKey, watch::Receiver<Option<GithubListFlightPayload>>>>;

static GITHUB_LIST_CACHE: OnceLock<GithubListStore> = OnceLock::new();
static GITHUB_LIST_FLIGHTS: OnceLock<GithubListFlightMap> = OnceLock::new();

fn get_github_list(key: &GithubListCacheKey, epoch: u64) -> Option<Vec<Change>> {
    let store = GITHUB_LIST_CACHE.get_or_init(Default::default);
    let guard = store.lock().ok()?;
    let entry = guard.0.get(key)?;
    (entry.epoch == epoch && entry.expires_at > Instant::now()).then(|| entry.changes.clone())
}

fn put_github_list(key: GithubListCacheKey, epoch: u64, ttl: Duration, changes: Vec<Change>) {
    let store = GITHUB_LIST_CACHE.get_or_init(Default::default);
    let Ok(mut guard) = store.lock() else {
        return;
    };
    if !guard.0.contains_key(&key) {
        while guard.0.len() >= MAX_GITHUB_LIST_ENTRIES {
            let Some(oldest) = guard.1.pop_front() else {
                break;
            };
            guard.0.remove(&oldest);
        }
        guard.1.push_back(key.clone());
    }
    guard.0.insert(
        key,
        CachedGithubListEntry {
            expires_at: Instant::now() + ttl,
            epoch,
            changes,
        },
    );
}

struct GithubListFlightGuard {
    key: GithubListFlightKey,
}

impl Drop for GithubListFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = GITHUB_LIST_FLIGHTS.get_or_init(Default::default).lock() {
            map.remove(&self.key);
        }
    }
}

/// Returns the cached raw GitHub PR list for `(key, epoch)` if fresh, otherwise coalesces
/// concurrent callers on the same `(key, epoch)` into a single in-flight fetch.
pub(super) async fn get_or_fetch_github_list<F, Fut>(
    key: GithubListCacheKey,
    epoch: u64,
    fetch: F,
) -> AppResult<(Vec<Change>, Vec<String>)>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = AppResult<(Vec<Change>, Vec<String>)>>,
{
    get_or_fetch_github_list_with_ttl(key, epoch, GITHUB_LIST_CACHE_TTL, fetch).await
}

enum GithubListFlightRole {
    Hit(Vec<Change>),
    Follower(watch::Receiver<Option<GithubListFlightPayload>>),
    Leader(
        watch::Sender<Option<GithubListFlightPayload>>,
        Box<GithubListFlightGuard>,
    ),
}

pub(super) async fn get_or_fetch_github_list_with_ttl<F, Fut>(
    key: GithubListCacheKey,
    epoch: u64,
    ttl: Duration,
    fetch: F,
) -> AppResult<(Vec<Change>, Vec<String>)>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = AppResult<(Vec<Change>, Vec<String>)>>,
{
    if let Some(changes) = get_github_list(&key, epoch) {
        return Ok((changes, Vec::new()));
    }

    let flight_key = (key.clone(), epoch);
    let role = {
        let flights = GITHUB_LIST_FLIGHTS.get_or_init(Default::default);
        let mut guard = flights.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(changes) = get_github_list(&key, epoch) {
            GithubListFlightRole::Hit(changes)
        } else if let Some(rx) = guard.get(&flight_key) {
            GithubListFlightRole::Follower(rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            guard.insert(flight_key.clone(), rx);
            GithubListFlightRole::Leader(tx, Box::new(GithubListFlightGuard { key: flight_key }))
        }
    };

    match role {
        GithubListFlightRole::Hit(changes) => Ok((changes, Vec::new())),
        GithubListFlightRole::Follower(mut rx) => {
            if let Ok(value) = rx.wait_for(|v| v.is_some()).await
                && let Some(payload) = value.as_ref()
            {
                return Ok(payload.clone());
            }
            // Leader errored or was cancelled; re-check cache once then fetch directly.
            if let Some(changes) = get_github_list(&key, epoch) {
                return Ok((changes, Vec::new()));
            }
            let (changes, errors) = fetch().await?;
            if errors.is_empty() && project_epoch(key.project) == epoch {
                put_github_list(key, epoch, ttl, changes.clone());
            }
            Ok((changes, errors))
        }
        GithubListFlightRole::Leader(tx, _guard) => {
            let (changes, errors) = fetch().await?;
            if errors.is_empty() && project_epoch(key.project) == epoch {
                put_github_list(key, epoch, ttl, changes.clone());
            }
            let _ = tx.send(Some((changes.clone(), errors.clone())));
            Ok((changes, errors))
        }
    }
}

/// Cache key for a single GitHub repository's raw pull-request list (`GET /pulls?...`).
///
/// Safety invariants:
/// - Installation-scoped raw PR payloads; callers check per-viewer repository reach before
///   reading or returning changes.
/// - Validated against `project_epoch(project)` and a short 20 s TTL; never caches errors.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct GithubRepoPrListKey {
    pub(super) project: Uuid,
    pub(super) installation_id: i64,
    pub(super) repository_id: i64,
    pub(super) base_branch: String,
}

#[derive(Clone)]
struct CachedGithubRepoPrListEntry {
    expires_at: Instant,
    epoch: u64,
    rows: Vec<serde_json::Value>,
}

type GithubRepoPrListStore = Mutex<(
    HashMap<GithubRepoPrListKey, CachedGithubRepoPrListEntry>,
    VecDeque<GithubRepoPrListKey>,
)>;
type GithubRepoPrListFlightKey = (GithubRepoPrListKey, u64);
type GithubRepoPrListFlightMap =
    Mutex<HashMap<GithubRepoPrListFlightKey, watch::Receiver<Option<Vec<serde_json::Value>>>>>;

static GITHUB_REPO_PR_LIST_CACHE: OnceLock<GithubRepoPrListStore> = OnceLock::new();
static GITHUB_REPO_PR_LIST_FLIGHTS: OnceLock<GithubRepoPrListFlightMap> = OnceLock::new();

fn get_github_repo_pr_list(
    key: &GithubRepoPrListKey,
    epoch: u64,
) -> Option<Vec<serde_json::Value>> {
    let store = GITHUB_REPO_PR_LIST_CACHE.get_or_init(Default::default);
    let guard = store.lock().ok()?;
    let entry = guard.0.get(key)?;
    (entry.epoch == epoch && entry.expires_at > Instant::now()).then(|| entry.rows.clone())
}

fn put_github_repo_pr_list(
    key: GithubRepoPrListKey,
    epoch: u64,
    ttl: Duration,
    rows: Vec<serde_json::Value>,
) {
    let store = GITHUB_REPO_PR_LIST_CACHE.get_or_init(Default::default);
    let Ok(mut guard) = store.lock() else {
        return;
    };
    if !guard.0.contains_key(&key) {
        while guard.0.len() >= MAX_GITHUB_REPO_PR_LIST_ENTRIES {
            let Some(oldest) = guard.1.pop_front() else {
                break;
            };
            guard.0.remove(&oldest);
        }
        guard.1.push_back(key.clone());
    }
    guard.0.insert(
        key,
        CachedGithubRepoPrListEntry {
            expires_at: Instant::now() + ttl,
            epoch,
            rows,
        },
    );
}

struct GithubRepoPrListFlightGuard {
    key: GithubRepoPrListFlightKey,
}

impl Drop for GithubRepoPrListFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = GITHUB_REPO_PR_LIST_FLIGHTS
            .get_or_init(Default::default)
            .lock()
        {
            map.remove(&self.key);
        }
    }
}

enum GithubRepoPrListFlightRole {
    Hit(Vec<serde_json::Value>),
    Follower(watch::Receiver<Option<Vec<serde_json::Value>>>),
    Leader(
        watch::Sender<Option<Vec<serde_json::Value>>>,
        Box<GithubRepoPrListFlightGuard>,
    ),
}

pub(super) async fn get_or_fetch_github_repo_pr_list<F, Fut>(
    key: GithubRepoPrListKey,
    epoch: u64,
    fetch: F,
) -> AppResult<Vec<serde_json::Value>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = AppResult<Vec<serde_json::Value>>>,
{
    get_or_fetch_github_repo_pr_list_with_ttl(key, epoch, GITHUB_REPO_PR_LIST_CACHE_TTL, fetch)
        .await
}

pub(super) async fn get_or_fetch_github_repo_pr_list_with_ttl<F, Fut>(
    key: GithubRepoPrListKey,
    epoch: u64,
    ttl: Duration,
    fetch: F,
) -> AppResult<Vec<serde_json::Value>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = AppResult<Vec<serde_json::Value>>>,
{
    if let Some(rows) = get_github_repo_pr_list(&key, epoch) {
        return Ok(rows);
    }

    let flight_key = (key.clone(), epoch);
    let role = {
        let flights = GITHUB_REPO_PR_LIST_FLIGHTS.get_or_init(Default::default);
        let mut guard = flights.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rows) = get_github_repo_pr_list(&key, epoch) {
            GithubRepoPrListFlightRole::Hit(rows)
        } else if let Some(rx) = guard.get(&flight_key) {
            GithubRepoPrListFlightRole::Follower(rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            guard.insert(flight_key.clone(), rx);
            GithubRepoPrListFlightRole::Leader(
                tx,
                Box::new(GithubRepoPrListFlightGuard { key: flight_key }),
            )
        }
    };

    match role {
        GithubRepoPrListFlightRole::Hit(rows) => Ok(rows),
        GithubRepoPrListFlightRole::Follower(mut rx) => {
            if let Ok(value) = rx.wait_for(|v| v.is_some()).await
                && let Some(rows) = value.as_ref()
            {
                return Ok(rows.clone());
            }
            if let Some(rows) = get_github_repo_pr_list(&key, epoch) {
                return Ok(rows);
            }
            let rows = fetch().await?;
            if project_epoch(key.project) == epoch {
                put_github_repo_pr_list(key, epoch, ttl, rows.clone());
            }
            Ok(rows)
        }
        GithubRepoPrListFlightRole::Leader(tx, _guard) => {
            let rows = fetch().await?;
            if project_epoch(key.project) == epoch {
                put_github_repo_pr_list(key, epoch, ttl, rows.clone());
            }
            let _ = tx.send(Some(rows.clone()));
            Ok(rows)
        }
    }
}

/// Cache key for per-PR files and checks attached during thread detail reads.
///
/// Safety invariants:
/// - Keyed on `(project, installation_id, repository_id, number, head_sha, base_sha, base_branch)`
///   after a live `GET /pulls/{number}`, so any head/base/branch change busts immediately.
/// - Validated against `project_epoch(project)` and a short 15 s TTL.
/// - Never caches errors or degraded check-verification failures (`degraded == true`).
/// - Only used by `thread_repository_changes`; `github::detail` and `approve_claimed` stay live.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct GithubPrDetailsKey {
    pub(super) project: Uuid,
    pub(super) installation_id: i64,
    pub(super) repository_id: i64,
    pub(super) number: u64,
    pub(super) head_sha: String,
    pub(super) base_sha: Option<String>,
    pub(super) base_branch: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct GithubPrDetails {
    pub(super) files: Vec<serde_json::Value>,
    pub(super) checks: Vec<serde_json::Value>,
    pub(super) blockers: Vec<String>,
    pub(super) checks_wait: Option<super::checks_wait::ChecksWait>,
    pub(super) blocks_approval: bool,
}

#[derive(Clone)]
struct CachedGithubPrDetailsEntry {
    expires_at: Instant,
    epoch: u64,
    details: GithubPrDetails,
}

type GithubPrDetailsStore = Mutex<(
    HashMap<GithubPrDetailsKey, CachedGithubPrDetailsEntry>,
    VecDeque<GithubPrDetailsKey>,
)>;
type GithubPrDetailsFlightKey = (GithubPrDetailsKey, u64);
type GithubPrDetailsFlightMap =
    Mutex<HashMap<GithubPrDetailsFlightKey, watch::Receiver<Option<GithubPrDetails>>>>;

static GITHUB_PR_DETAILS_CACHE: OnceLock<GithubPrDetailsStore> = OnceLock::new();
static GITHUB_PR_DETAILS_FLIGHTS: OnceLock<GithubPrDetailsFlightMap> = OnceLock::new();

fn get_github_pr_details(key: &GithubPrDetailsKey, epoch: u64) -> Option<GithubPrDetails> {
    let store = GITHUB_PR_DETAILS_CACHE.get_or_init(Default::default);
    let guard = store.lock().ok()?;
    let entry = guard.0.get(key)?;
    (entry.epoch == epoch && entry.expires_at > Instant::now()).then(|| entry.details.clone())
}

fn put_github_pr_details(
    key: GithubPrDetailsKey,
    epoch: u64,
    ttl: Duration,
    details: GithubPrDetails,
) {
    let store = GITHUB_PR_DETAILS_CACHE.get_or_init(Default::default);
    let Ok(mut guard) = store.lock() else {
        return;
    };
    if !guard.0.contains_key(&key) {
        while guard.0.len() >= MAX_GITHUB_PR_DETAILS_ENTRIES {
            let Some(oldest) = guard.1.pop_front() else {
                break;
            };
            guard.0.remove(&oldest);
        }
        guard.1.push_back(key.clone());
    }
    guard.0.insert(
        key,
        CachedGithubPrDetailsEntry {
            expires_at: Instant::now() + ttl,
            epoch,
            details,
        },
    );
}

struct GithubPrDetailsFlightGuard {
    key: GithubPrDetailsFlightKey,
}

impl Drop for GithubPrDetailsFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = GITHUB_PR_DETAILS_FLIGHTS
            .get_or_init(Default::default)
            .lock()
        {
            map.remove(&self.key);
        }
    }
}

enum GithubPrDetailsFlightRole {
    Hit(GithubPrDetails),
    Follower(watch::Receiver<Option<GithubPrDetails>>),
    Leader(
        watch::Sender<Option<GithubPrDetails>>,
        Box<GithubPrDetailsFlightGuard>,
    ),
}

pub(super) async fn get_or_fetch_github_pr_details<F, Fut>(
    key: GithubPrDetailsKey,
    epoch: u64,
    fetch: F,
) -> AppResult<GithubPrDetails>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = AppResult<(GithubPrDetails, bool)>>,
{
    get_or_fetch_github_pr_details_with_ttl(key, epoch, GITHUB_PR_DETAILS_CACHE_TTL, fetch).await
}

pub(super) async fn get_or_fetch_github_pr_details_with_ttl<F, Fut>(
    key: GithubPrDetailsKey,
    epoch: u64,
    ttl: Duration,
    fetch: F,
) -> AppResult<GithubPrDetails>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = AppResult<(GithubPrDetails, bool)>>,
{
    if let Some(details) = get_github_pr_details(&key, epoch) {
        return Ok(details);
    }

    let flight_key = (key.clone(), epoch);
    let role = {
        let flights = GITHUB_PR_DETAILS_FLIGHTS.get_or_init(Default::default);
        let mut guard = flights.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(details) = get_github_pr_details(&key, epoch) {
            GithubPrDetailsFlightRole::Hit(details)
        } else if let Some(rx) = guard.get(&flight_key) {
            GithubPrDetailsFlightRole::Follower(rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            guard.insert(flight_key.clone(), rx);
            GithubPrDetailsFlightRole::Leader(
                tx,
                Box::new(GithubPrDetailsFlightGuard { key: flight_key }),
            )
        }
    };

    match role {
        GithubPrDetailsFlightRole::Hit(details) => Ok(details),
        GithubPrDetailsFlightRole::Follower(mut rx) => {
            if let Ok(value) = rx.wait_for(|v| v.is_some()).await
                && let Some(details) = value.as_ref()
            {
                return Ok(details.clone());
            }
            if let Some(details) = get_github_pr_details(&key, epoch) {
                return Ok(details);
            }
            let (details, degraded) = fetch().await?;
            if !degraded && project_epoch(key.project) == epoch {
                put_github_pr_details(key, epoch, ttl, details.clone());
            }
            Ok(details)
        }
        GithubPrDetailsFlightRole::Leader(tx, _guard) => {
            let (details, degraded) = fetch().await?;
            if !degraded && project_epoch(key.project) == epoch {
                put_github_pr_details(key, epoch, ttl, details.clone());
            }
            let _ = tx.send(Some(details.clone()));
            Ok(details)
        }
    }
}

const REACH_TTL: Duration = Duration::from_secs(60);
const MAX_REACH_ENTRIES: usize = 1024;
type ReachKey = (Uuid, i64, i64);
type ReachStore = Mutex<(
    HashMap<ReachKey, (Instant, crate::github::repositories::Reach)>,
    VecDeque<ReachKey>,
)>;
static REACH_CACHE: OnceLock<ReachStore> = OnceLock::new();

#[cfg(test)]
static TEST_REACH: OnceLock<Mutex<HashMap<(Uuid, i64), crate::github::repositories::Reach>>> =
    OnceLock::new();

#[cfg(test)]
pub(super) fn set_reach(actor: Uuid, repository: i64, reach: crate::github::repositories::Reach) {
    if let Ok(mut map) = TEST_REACH.get_or_init(Default::default).lock() {
        map.insert((actor, repository), reach);
    }
}

/// What `actor` reaches, kept 60 s so a thread or list read asks the key holder once.
/// ponytail: process-local map; a member removed on GitHub keeps reads for at most 60 s on this process.
pub(super) async fn reach(
    state: &crate::AppState,
    actor: Uuid,
    repository: &crate::github::authority::BinderRow,
    fresh: bool,
) -> AppResult<crate::github::repositories::Reach> {
    #[cfg(test)]
    if let Some(overridden) = TEST_REACH
        .get_or_init(Default::default)
        .lock()
        .ok()
        .and_then(|map| map.get(&(actor, repository.repository_id)).copied())
    {
        return Ok(overridden);
    }
    let key = (actor, repository.installation_id, repository.repository_id);
    if !fresh {
        let store = REACH_CACHE.get_or_init(Default::default);
        if let Ok(guard) = store.lock()
            && let Some((expires_at, cached)) = guard.0.get(&key)
            && *expires_at > Instant::now()
        {
            return Ok(*cached);
        }
    }
    let Some((github_user_id, login)) = crate::github::linked_account(&state.pool, actor).await?
    else {
        if let Ok(mut guard) = REACH_CACHE.get_or_init(Default::default).lock() {
            guard.0.retain(|(a, _, _), _| *a != actor);
            guard.1.retain(|(a, _, _)| *a != actor);
        }
        return Ok(crate::github::repositories::Reach::None);
    };
    let app = crate::github::GitHubApp::configured().await?;
    let level = crate::github::repositories::member_reach_for_account(
        &app,
        actor,
        github_user_id,
        login,
        repository,
    )
    .await?;
    let store = REACH_CACHE.get_or_init(Default::default);
    if let Ok(mut guard) = store.lock() {
        if !guard.0.contains_key(&key) {
            while guard.0.len() >= MAX_REACH_ENTRIES {
                let Some(oldest) = guard.1.pop_front() else {
                    break;
                };
                guard.0.remove(&oldest);
            }
            guard.1.push_back(key);
        }
        guard.0.insert(key, (Instant::now() + REACH_TTL, level));
    }
    Ok(level)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{HeaderValue, Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    #[test]
    fn invalidate_project_monotonically_advances_epoch() {
        let project = Uuid::new_v4();
        let before = project_epoch(project);
        invalidate_project(project);
        let after = project_epoch(project);
        assert!(after > before);
        invalidate_project(project);
        assert!(project_epoch(project) > after);
    }

    fn sample_watermark(tag: &str) -> ListWatermark {
        ListWatermark {
            submissions: "0:".into(),
            revisions: "0:".into(),
            exports: "0:".into(),
            threads: "0:".into(),
            repos: "0:".into(),
            thread_bindings: 0,
            github_repos: format!("1:101:1:org/repo-{tag}:main"),
            external_changes: format!("0:{tag}"),
        }
    }

    fn sample_change(repo_id: i64, number: u64, title: &str) -> Change {
        Change {
            id: format!("github:{repo_id}:{number}"),
            provider: "github".into(),
            title: title.into(),
            thread_title: None,
            description: None,
            repository_id: repo_id.to_string(),
            repository: format!("org/repo-{repo_id}"),
            branch: format!("feat/{number}"),
            base_branch: "main".into(),
            head_sha: "a".repeat(40),
            base_sha: Some("b".repeat(40)),
            thread_id: None,
            url: Some(format!(
                "https://github.com/org/repo-{repo_id}/pull/{number}"
            )),
            author: Some("alice".into()),
            state: "open".into(),
            reason: None,
            merge_sha: None,
            latest_change_id: None,
            held_reason: None,
            previous_heads: None,
            merge: None,
            blockers: Vec::new(),
            can_review: false,
            can_approve: false,
            can_reject: false,
            checks: Vec::new(),
            evidence_check: None,
            checks_wait: None,
            files: None,
            diff: None,
        }
    }

    #[tokio::test]
    async fn github_list_cache_hit_ttl_isolation_invalidation_and_no_error_caching() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let org = Uuid::new_v4();
        let project = Uuid::new_v4();
        let watermark = sample_watermark("v1");
        let epoch = project_epoch(project);
        let calls = Arc::new(AtomicUsize::new(0));

        // 1. Cold miss followed by fast (<5ms) cache hit with 0 extra calls.
        let key_all = GithubListCacheKey {
            org,
            project,
            reachable_repo_ids: vec![101, 102],
            watermark: watermark.clone(),
        };
        let (first, errs1) = get_or_fetch_github_list_with_ttl(
            key_all.clone(),
            epoch,
            Duration::from_millis(80),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((
                        vec![
                            sample_change(101, 1, "Repo 101 PR"),
                            sample_change(102, 2, "Repo 102 PR"),
                        ],
                        Vec::new(),
                    ))
                }
            },
        )
        .await
        .unwrap();
        assert!(errs1.is_empty());
        assert_eq!(first.len(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let started = Instant::now();
        let (second, errs2) = get_or_fetch_github_list_with_ttl(
            key_all.clone(),
            epoch,
            Duration::from_millis(80),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((vec![], Vec::new()))
                }
            },
        )
        .await
        .unwrap();
        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(errs2.is_empty());
        assert_eq!(second.len(), 2);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "warm hit must make 0 extra fetches"
        );

        // 2. Different reachable_repo_ids MUST NOT share cached entry (zero cross-user leakage).
        let key_subset = GithubListCacheKey {
            org,
            project,
            reachable_repo_ids: vec![101],
            watermark: watermark.clone(),
        };
        let (subset, _) = get_or_fetch_github_list_with_ttl(
            key_subset.clone(),
            epoch,
            Duration::from_millis(80),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((vec![sample_change(101, 1, "Repo 101 PR")], Vec::new()))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(subset.len(), 1);
        assert_eq!(subset[0].repository_id, "101");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 3. TTL expiry forces a fresh fetch.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (after_ttl, _) = get_or_fetch_github_list_with_ttl(
            key_all.clone(),
            epoch,
            Duration::from_secs(30),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((vec![sample_change(101, 3, "Fresh after TTL")], Vec::new()))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(after_ttl[0].title, "Fresh after TTL");
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // 4. Project invalidation (webhook / mutation) immediately misses.
        invalidate_project(project);
        let new_epoch = project_epoch(project);
        assert!(new_epoch > epoch);
        let (after_inv, _) = get_or_fetch_github_list_with_ttl(
            key_all.clone(),
            new_epoch,
            Duration::from_secs(30),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((
                        vec![sample_change(101, 4, "After invalidation")],
                        Vec::new(),
                    ))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(after_inv[0].title, "After invalidation");
        assert_eq!(calls.load(Ordering::SeqCst), 4);

        // 5. Partial failures (`errors` non-empty) and hard `Err` are NEVER cached.
        let key_err = GithubListCacheKey {
            org,
            project,
            reachable_repo_ids: vec![202],
            watermark: watermark.clone(),
        };
        let (_, partial_errs) = get_or_fetch_github_list_with_ttl(
            key_err.clone(),
            new_epoch,
            Duration::from_secs(30),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((
                        vec![sample_change(202, 1, "Partial")],
                        vec!["GitHub timeout".into()],
                    ))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(partial_errs.len(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 5);

        let hard_err = get_or_fetch_github_list_with_ttl(
            key_err.clone(),
            new_epoch,
            Duration::from_secs(30),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(crate::error::AppError::Unavailable("down".into()))
                }
            },
        )
        .await;
        assert!(hard_err.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 6);

        let (recovered, recovered_errs) = get_or_fetch_github_list_with_ttl(
            key_err.clone(),
            new_epoch,
            Duration::from_secs(30),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((vec![sample_change(202, 2, "Recovered")], Vec::new()))
                }
            },
        )
        .await
        .unwrap();
        assert!(recovered_errs.is_empty());
        assert_eq!(recovered[0].title, "Recovered");
        assert_eq!(calls.load(Ordering::SeqCst), 7);
    }

    #[tokio::test]
    async fn github_list_cache_single_flight_deduplicates_concurrent_refreshes() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let org = Uuid::new_v4();
        let project = Uuid::new_v4();
        let epoch = project_epoch(project);
        let key = GithubListCacheKey {
            org,
            project,
            reachable_repo_ids: vec![303],
            watermark: sample_watermark("sf"),
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let key = key.clone();
            let calls = Arc::clone(&calls);
            tasks.push(tokio::spawn(async move {
                get_or_fetch_github_list_with_ttl(
                    key,
                    epoch,
                    Duration::from_secs(30),
                    || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        Ok((vec![sample_change(303, 9, "Coalesced PR")], Vec::new()))
                    },
                )
                .await
                .unwrap()
            }));
        }
        for task in tasks {
            let (changes, errors) = task.await.unwrap();
            assert!(errors.is_empty());
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].title, "Coalesced PR");
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "5 concurrent refreshes must share 1 single-flight fetch"
        );
    }

    async fn http_get(
        app: &axum::Router,
        uri: &str,
        cookie: &str,
        if_none_match: Option<&str>,
    ) -> anyhow::Result<(StatusCode, Option<String>, Vec<u8>)> {
        let mut req = Request::builder()
            .method("GET")
            .uri(uri)
            .header(header::COOKIE, HeaderValue::from_str(cookie)?);
        if let Some(tag) = if_none_match {
            req = req.header(header::IF_NONE_MATCH, HeaderValue::from_str(tag)?);
        }
        let res = app.clone().oneshot(req.body(Body::empty())?).await?;
        let status = res.status();
        let etag = res
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = axum::body::to_bytes(res.into_body(), 10 * 1024 * 1024)
            .await?
            .to_vec();
        Ok((status, etag, body))
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_changes_list_detail_etag_cache_and_safety() -> anyhow::Result<()> {
        studio_db::test_util::isolated("changes_etag_safety", |pool| async move {
            let (state, _, cookie_a, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let viewer_a: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let app = crate::router(state.clone());

            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Changes ETag','changes-etag')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(viewer_a)
                .execute(&pool)
                .await?;

            // Seed a merged revision (immutable change) so list & detail work without external Git.
            let rev_id = Uuid::new_v4();
            let repo_id = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
                .bind(repo_id)
                .bind(format!("source-{repo_id}"))
                .bind(org)
                .bind(viewer_a)
                .bind(json!({}))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'org/app','main',true)")
                .bind(repo_id)
                .bind(project)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,'our_git',$3,'refs/heads/main',$4,$5,'approved',now())")
                .bind(rev_id)
                .bind(project)
                .bind(repo_id.to_string())
                .bind("a".repeat(40))
                .bind("b".repeat(40))
                .execute(&pool)
                .await?;

            // Seed Viewer B with Member role on the org via `/auth/smoke`.
            let res_b = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/auth/smoke")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(
                            "x-studio-smoke-token",
                            "isolated-smoke-identity-token-0000000000",
                        )
                        .body(Body::from(
                            json!({"identity": "viewer-b-changes", "name": "Viewer B"}).to_string(),
                        ))?,
                )
                .await?;
            assert_eq!(res_b.status(), StatusCode::OK);
            let cookie_b = res_b
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .find_map(|v| {
                    let s = v.to_str().ok()?;
                    s.contains("studio-session-")
                        .then(|| s.split(';').next().unwrap().to_owned())
                })
                .expect("Viewer B session cookie");
            let session_b = crate::model_access::smoke::body(
                crate::model_access::smoke::get(&app, "/auth/session", &cookie_b).await,
            )
            .await;
            let viewer_b: Uuid = serde_json::from_value(session_b["user"]["id"].clone())?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind,active) VALUES($1,$2,'member',true) ON CONFLICT(org_id,user_id) DO UPDATE SET active=true")
                .bind(org)
                .bind(viewer_b)
                .execute(&pool)
                .await?;
            sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
                .bind(org)
                .bind(viewer_b)
                .execute(&pool)
                .await?;
            let reader_role = Uuid::new_v4();
            sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Changes reader',ARRAY['read','git_read'])")
                .bind(reader_role)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')",
            )
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(viewer_b)
            .bind(reader_role)
            .execute(&pool)
            .await?;

            let list_uri = format!("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes?recorded=true");
            let detail_uri = format!("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes/revision:{rev_id}");

            // 1. Cold 200 + warm 304 for Viewer A, and distinct ETag for Viewer B.
            let (st1, etag_a, body1) = http_get(&app, &list_uri, &cookie_a, None).await?;
            assert_eq!(st1, StatusCode::OK);
            let etag_a = etag_a.expect("list ETag");
            assert!(!body1.is_empty());

            let (st2, etag_a2, body2) = http_get(&app, &list_uri, &cookie_a, Some(&etag_a)).await?;
            assert_eq!(st2, StatusCode::NOT_MODIFIED);
            assert_eq!(etag_a2.as_deref(), Some(etag_a.as_str()));
            assert!(body2.is_empty());

            let (st_b, etag_b, _) = http_get(&app, &list_uri, &cookie_b, Some(&etag_a)).await?;
            assert_eq!(st_b, StatusCode::OK, "cross-viewer If-None-Match must never return 304");
            let etag_b = etag_b.expect("Viewer B ETag");
            assert_ne!(etag_a, etag_b);

            let (dst1, detag_a, dbody1) = http_get(&app, &detail_uri, &cookie_a, None).await?;
            assert_eq!(dst1, StatusCode::OK);
            let detag_a = detag_a.expect("detail ETag");
            assert!(!dbody1.is_empty());

            let (dst2, detag_a2, dbody2) = http_get(&app, &detail_uri, &cookie_a, Some(&detag_a)).await?;
            assert_eq!(dst2, StatusCode::NOT_MODIFIED);
            assert_eq!(detag_a2.as_deref(), Some(detag_a.as_str()));
            assert!(dbody2.is_empty());

            // 2. Cross-viewer invalidation: new merged revision invalidates Viewer A's list immediately.
            sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,'our_git',$3,'refs/heads/main',$4,$5,'approved-2',now())")
                .bind(Uuid::new_v4())
                .bind(project)
                .bind(repo_id.to_string())
                .bind("c".repeat(40))
                .bind("d".repeat(40))
                .execute(&pool)
                .await?;
            let (st3, etag_a3, body3) = http_get(&app, &list_uri, &cookie_a, Some(&etag_a)).await?;
            assert_eq!(st3, StatusCode::OK, "mutation must invalidate list cache & ETag immediately");
            let etag_a3 = etag_a3.expect("fresh list ETag");
            assert_ne!(etag_a, etag_a3);
            let parsed3: Value = serde_json::from_slice(&body3)?;
            assert_eq!(parsed3["changes"].as_array().map(Vec::len), Some(2));

            // 3. Access removal: strip Viewer B's grants -> immediate 403 Forbidden (never 304).
            let (st_b_304, _, _) = http_get(&app, &list_uri, &cookie_b, Some(&etag_b)).await?;
            // Viewer B's old ETag is stale after mutation, get fresh ETag first then revoke.
            let fresh_b_etag = if st_b_304 == StatusCode::OK {
                http_get(&app, &list_uri, &cookie_b, None).await?.1.unwrap()
            } else {
                etag_b
            };
            let (st_b_hit, _, _) = http_get(&app, &list_uri, &cookie_b, Some(&fresh_b_etag)).await?;
            assert_eq!(st_b_hit, StatusCode::NOT_MODIFIED);
            sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
                .bind(org)
                .bind(viewer_b)
                .execute(&pool)
                .await?;
            let (st_b_revoked, _, _) = http_get(&app, &list_uri, &cookie_b, Some(&fresh_b_etag)).await?;
            assert_eq!(st_b_revoked, StatusCode::FORBIDDEN);
            let (dst_b_revoked, _, _) = http_get(&app, &detail_uri, &cookie_b, Some(&detag_a)).await?;
            assert_eq!(dst_b_revoked, StatusCode::FORBIDDEN);

            // 4. Sign-out & revoked session -> immediate 401 Unauthorized.
            let csrf_a = session["csrfToken"].as_str().unwrap_or_default();
            let logout = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/auth/logout")
                        .header(header::ORIGIN, state.config.public_origin.as_str())
                        .header(header::COOKIE, HeaderValue::from_str(&cookie_a)?)
                        .header("x-studio-csrf", HeaderValue::from_str(csrf_a)?)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(logout.status(), StatusCode::OK);
            let (st_out, _, _) = http_get(&app, &list_uri, &cookie_a, Some(&etag_a3)).await?;
            assert_eq!(st_out, StatusCode::UNAUTHORIZED);
            let (dst_out, _, _) = http_get(&app, &detail_uri, &cookie_a, Some(&detag_a)).await?;
            assert_eq!(dst_out, StatusCode::UNAUTHORIZED);

            // DB-revoked session for Viewer B -> immediate 401 Unauthorized.
            sqlx::query("DELETE FROM browser_sessions WHERE user_id=$1")
                .bind(viewer_b)
                .execute(&pool)
                .await?;
            let (st_rev, _, _) = http_get(&app, &list_uri, &cookie_b, Some(&fresh_b_etag)).await?;
            assert_eq!(st_rev, StatusCode::UNAUTHORIZED);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_github_recorded_skips_accepted_source_and_webhooks_invalidate()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("github_recorded_and_webhook_inv", |pool| async move {
            let (state, _, cookie_a, session) =
                crate::model_access::smoke::seed(pool.clone()).await?;
            let viewer_a: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let app = crate::router(state.clone());

            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'GitHub Recorded','github-recorded')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(viewer_a)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,42,'acme','Organization',$2)")
                .bind(org)
                .bind(viewer_a)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,42,9001,'acme/app','main',$3)")
                .bind(project)
                .bind(org)
                .bind(viewer_a)
                .execute(&pool)
                .await?;

            // Seed a GitHub merged revision row that previously caused the synthetic
            // "Accepted source" row to flash on `?recorded=true`.
            sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,'github','9001','refs/heads/main',$3,$4,'github:12',now())")
                .bind(Uuid::new_v4())
                .bind(project)
                .bind("e".repeat(40))
                .bind("f".repeat(40))
                .execute(&pool)
                .await?;

            let recorded_uri = format!(
                "/api/v1/admin/organizations/{org}/projects/{project}/releases/changes?recorded=true"
            );
            let (st, _, body) = http_get(&app, &recorded_uri, &cookie_a, None).await?;
            assert_eq!(st, StatusCode::OK);
            let parsed: Value = serde_json::from_slice(&body)?;
            assert_eq!(
                parsed["changes"].as_array().map(Vec::len),
                Some(0),
                "GitHub-backed ?recorded=true must never flash synthetic Accepted source rows"
            );

            // Both unadopted `pull_request` (`opened`) and `push` webhooks immediately bump
            // `project_epoch(project)` so cached GitHub PR lists invalidate immediately.
            let secret = b"test-webhook-secret";
            let epoch_before = project_epoch(project);

            let pr_body = serde_json::to_vec(&json!({
                "action": "opened",
                "installation": {"id": 42},
                "repository": {"id": 9001},
                "pull_request": {
                    "number": 99,
                    "title": "New PR",
                    "head": {"sha": "a".repeat(40), "repo": {"id": 9001}},
                    "base": {"repo": {"id": 9001}}
                }
            }))?;
            let mut pr_headers = axum::http::HeaderMap::new();
            pr_headers.insert("x-github-event", HeaderValue::from_static("pull_request"));
            pr_headers.insert(
                "x-hub-signature-256",
                HeaderValue::from_str(&crate::github::webhook::sign_payload(secret, &pr_body))?,
            );
            let pr_res =
                crate::github::webhook::handle_with_secret(&state, Some(secret), &pr_headers, &pr_body)
                    .await;
            assert_eq!(pr_res.status(), StatusCode::OK);
            let epoch_after_pr = project_epoch(project);
            assert!(
                epoch_after_pr > epoch_before,
                "unadopted pull_request opened webhook must invalidate project cache"
            );

            let push_body = serde_json::to_vec(&json!({
                "installation": {"id": 42},
                "repository": {"id": 9001},
                "ref": "refs/heads/main"
            }))?;
            let mut push_headers = axum::http::HeaderMap::new();
            push_headers.insert("x-github-event", HeaderValue::from_static("push"));
            push_headers.insert(
                "x-hub-signature-256",
                HeaderValue::from_str(&crate::github::webhook::sign_payload(secret, &push_body))?,
            );
            let push_res = crate::github::webhook::handle_with_secret(
                &state,
                Some(secret),
                &push_headers,
                &push_body,
            )
            .await;
            assert_eq!(push_res.status(), StatusCode::OK);
            assert!(
                project_epoch(project) > epoch_after_pr,
                "push webhook must invalidate project cache"
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn github_repo_pr_list_cache_single_flight_ttl_invalidation_and_no_error_caching() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let project = Uuid::new_v4();
        let epoch = project_epoch(project);
        let key = GithubRepoPrListKey {
            project,
            installation_id: 77,
            repository_id: 9001,
            base_branch: "main".into(),
        };

        // 1. Single-flight coalescing: two concurrent misses execute `fetch` only once.
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let (k1, k2) = (key.clone(), key.clone());
        let (c1, c2) = (Arc::clone(&calls), Arc::clone(&calls));
        let (b1, b2) = (Arc::clone(&barrier), Arc::clone(&barrier));
        let t1 = tokio::spawn(async move {
            get_or_fetch_github_repo_pr_list_with_ttl(k1, epoch, Duration::from_millis(80), || {
                let calls = c1;
                let barrier = b1;
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    let _ = barrier;
                    Ok(vec![json!({"number": 11, "title": "PR 11"})])
                }
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let t2 = tokio::spawn(async move {
            get_or_fetch_github_repo_pr_list_with_ttl(k2, epoch, Duration::from_millis(80), || {
                let calls = c2;
                let _ = b2;
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![json!({"number": 99, "title": "Should not run"})])
                }
            })
            .await
        });
        let r1 = t1.await.unwrap().unwrap();
        let r2 = t2.await.unwrap().unwrap();
        assert_eq!(r1, r2);
        assert_eq!(r1[0]["number"], 11);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "single-flight must coalesce"
        );

        // 2. Warm TTL hit makes 0 extra fetches.
        let warm = get_or_fetch_github_repo_pr_list_with_ttl(
            key.clone(),
            epoch,
            Duration::from_millis(80),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![])
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(warm[0]["number"], 11);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 3. Different base_branch misses cache.
        let other_branch = GithubRepoPrListKey {
            base_branch: "release".into(),
            ..key.clone()
        };
        let other = get_or_fetch_github_repo_pr_list_with_ttl(
            other_branch,
            epoch,
            Duration::from_secs(20),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![json!({"number": 22})])
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(other[0]["number"], 22);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 4. TTL expiry forces a fresh fetch.
        tokio::time::sleep(Duration::from_millis(95)).await;
        let after_ttl = get_or_fetch_github_repo_pr_list_with_ttl(
            key.clone(),
            epoch,
            Duration::from_secs(20),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![json!({"number": 12})])
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(after_ttl[0]["number"], 12);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // 5. `invalidate_project` bumps epoch and immediately busts the cache.
        invalidate_project(project);
        let new_epoch = project_epoch(project);
        assert!(new_epoch > epoch);
        let after_inv = get_or_fetch_github_repo_pr_list_with_ttl(
            key.clone(),
            new_epoch,
            Duration::from_secs(20),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![json!({"number": 13})])
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(after_inv[0]["number"], 13);
        assert_eq!(calls.load(Ordering::SeqCst), 4);

        // 6. Errors are never cached.
        let err_key = GithubRepoPrListKey {
            repository_id: 9002,
            ..key
        };
        let err = get_or_fetch_github_repo_pr_list_with_ttl(
            err_key.clone(),
            new_epoch,
            Duration::from_secs(20),
            || async { Err(crate::error::AppError::Unavailable("transient".into())) },
        )
        .await;
        assert!(err.is_err());
        let recovered = get_or_fetch_github_repo_pr_list_with_ttl(
            err_key,
            new_epoch,
            Duration::from_secs(20),
            || async { Ok(vec![json!({"number": 14})]) },
        )
        .await
        .unwrap();
        assert_eq!(recovered[0]["number"], 14);
    }

    #[tokio::test]
    async fn github_pr_details_cache_single_flight_ttl_key_bust_and_never_caches_degraded() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let project = Uuid::new_v4();
        let epoch = project_epoch(project);
        let base_key = GithubPrDetailsKey {
            project,
            installation_id: 77,
            repository_id: 9001,
            number: 42,
            head_sha: "a".repeat(40),
            base_sha: Some("b".repeat(40)),
            base_branch: "main".into(),
        };
        let sample = |file: &str, ok: bool| GithubPrDetails {
            checks_wait: None,
            files: vec![json!({"path": file})],
            checks: vec![json!({"name": "ci", "state": if ok { "passed" } else { "pending" }})],
            blockers: if ok {
                Vec::new()
            } else {
                vec!["GitHub checks could not be verified.".into()]
            },
            blocks_approval: !ok,
        };

        // 1. Degraded check failure (`degraded == true`) MUST NOT be cached.
        let calls = Arc::new(AtomicUsize::new(0));
        let degraded_res = get_or_fetch_github_pr_details_with_ttl(
            base_key.clone(),
            epoch,
            Duration::from_secs(15),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((sample("a.rs", false), true))
                }
            },
        )
        .await
        .unwrap();
        assert!(degraded_res.blocks_approval);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Next call retries because degraded result was not cached, then caches healthy result.
        let healthy = get_or_fetch_github_pr_details_with_ttl(
            base_key.clone(),
            epoch,
            Duration::from_millis(80),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((sample("a.rs", true), false))
                }
            },
        )
        .await
        .unwrap();
        assert!(!healthy.blocks_approval);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 2. Warm TTL hit makes 0 extra fetches.
        let warm = get_or_fetch_github_pr_details_with_ttl(
            base_key.clone(),
            epoch,
            Duration::from_millis(80),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((sample("stale.rs", true), false))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(warm.files[0]["path"], "a.rs");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 3. Single-flight coalescing on a fresh key.
        let sf_key = GithubPrDetailsKey {
            number: 43,
            ..base_key.clone()
        };
        let sf_calls = Arc::new(AtomicUsize::new(0));
        let (sk1, sk2) = (sf_key.clone(), sf_key.clone());
        let (sc1, sc2) = (Arc::clone(&sf_calls), Arc::clone(&sf_calls));
        let t1 = tokio::spawn(async move {
            get_or_fetch_github_pr_details_with_ttl(sk1, epoch, Duration::from_secs(15), || {
                let sf_calls = sc1;
                async move {
                    sf_calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    Ok((sample("sf.rs", true), false))
                }
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let t2 = tokio::spawn(async move {
            get_or_fetch_github_pr_details_with_ttl(sk2, epoch, Duration::from_secs(15), || {
                let sf_calls = sc2;
                async move {
                    sf_calls.fetch_add(1, Ordering::SeqCst);
                    Ok((sample("wrong.rs", true), false))
                }
            })
            .await
        });
        assert_eq!(t1.await.unwrap().unwrap().files[0]["path"], "sf.rs");
        assert_eq!(t2.await.unwrap().unwrap().files[0]["path"], "sf.rs");
        assert_eq!(sf_calls.load(Ordering::SeqCst), 1);

        // 4. Changing head_sha, base_sha, or base_branch busts the cache immediately.
        for (variant, label) in [
            (
                GithubPrDetailsKey {
                    head_sha: "c".repeat(40),
                    ..base_key.clone()
                },
                "head_sha",
            ),
            (
                GithubPrDetailsKey {
                    base_sha: Some("d".repeat(40)),
                    ..base_key.clone()
                },
                "base_sha",
            ),
            (
                GithubPrDetailsKey {
                    base_branch: "release".into(),
                    ..base_key.clone()
                },
                "base_branch",
            ),
        ] {
            let before = calls.load(Ordering::SeqCst);
            let got = get_or_fetch_github_pr_details_with_ttl(
                variant,
                epoch,
                Duration::from_secs(15),
                || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok((sample(label, true), false))
                    }
                },
            )
            .await
            .unwrap();
            assert_eq!(got.files[0]["path"], label);
            assert_eq!(calls.load(Ordering::SeqCst), before + 1);
        }

        // 5. `invalidate_project` busts the cache immediately.
        invalidate_project(project);
        let new_epoch = project_epoch(project);
        let before = calls.load(Ordering::SeqCst);
        let after_inv = get_or_fetch_github_pr_details_with_ttl(
            base_key.clone(),
            new_epoch,
            Duration::from_secs(15),
            || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok((sample("post-inv.rs", true), false))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(after_inv.files[0]["path"], "post-inv.rs");
        assert_eq!(calls.load(Ordering::SeqCst), before + 1);
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_reachable_github_repositories_preserves_order_and_isolates_private_repos()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("reachable_gh_repos_isolation", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let viewer_a: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;

            let viewer_b = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'viewer-b-gh@test.local','Viewer B')")
                .bind(viewer_b)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
                .bind(org)
                .bind(viewer_b)
                .execute(&pool)
                .await?;

            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Private Isolation','private-isolation')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(viewer_a)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,55,'acme','Organization',$2)")
                .bind(org)
                .bind(viewer_a)
                .execute(&pool)
                .await?;
            for (repo_id, full_name) in [
                (1001i64, "acme/alpha"),
                (1002i64, "acme/beta-private"),
                (1003i64, "acme/gamma"),
            ] {
                sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,55,$3,$4,'main',$5)")
                    .bind(project)
                    .bind(org)
                    .bind(repo_id)
                    .bind(full_name)
                    .bind(viewer_a)
                    .execute(&pool)
                    .await?;
            }

            // Viewer A reaches all 3 repos; Viewer B reaches only alpha and gamma (not beta-private).
            set_reach(viewer_a, 1001, crate::github::repositories::Reach::Read);
            set_reach(viewer_a, 1002, crate::github::repositories::Reach::Read);
            set_reach(viewer_a, 1003, crate::github::repositories::Reach::Read);
            set_reach(viewer_b, 1001, crate::github::repositories::Reach::Read);
            set_reach(viewer_b, 1002, crate::github::repositories::Reach::None);
            set_reach(viewer_b, 1003, crate::github::repositories::Reach::Read);

            let member_perms = Permissions {
                read: true,
                write: false,
                merge: false,
                github: false,
                archived: false,
            };
            let repos_a = super::super::reachable_github_repositories(
                &state,
                viewer_a,
                org,
                project,
                member_perms,
            )
            .await?;
            let ids_a: Vec<i64> = repos_a.iter().map(|r| r.binder.repository_id).collect();
            assert_eq!(ids_a, vec![1001, 1002, 1003]);

            let repos_b = super::super::reachable_github_repositories(
                &state,
                viewer_b,
                org,
                project,
                member_perms,
            )
            .await?;
            let ids_b: Vec<i64> = repos_b.iter().map(|r| r.binder.repository_id).collect();
            assert_eq!(
                ids_b,
                vec![1001, 1003],
                "Viewer B must not see private repo 1002 and order must stay deterministic"
            );
            Ok(())
        })
        .await
    }
}
