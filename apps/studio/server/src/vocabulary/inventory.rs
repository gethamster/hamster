//! Inventories of a project's code at a commit (`system_product_inventory`), computed
//! by Studio from source it fetched itself: the project's Our Git and GitHub
//! repositories, or an operator-approved local checkout. Never accepted from an agent, because the
//! inventory is the vocabulary verifier's veto. Stored as digest-verified objects with
//! a receipt row; a commit is scanned once.
use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::{Storage, storage::ObjectRef},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::io::Read;
use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use system_product_inventory::{
    self as inventory, Anchor, CandidateIndex, Inventory, MemoryTree, Resolution,
};
use uuid::Uuid;

/// The largest compressed repository archive Studio downloads for an inventory.
const MAX_ARCHIVE: usize = 64 * 1024 * 1024;
/// The most bytes read out of one archive or local checkout.
const MAX_TREE: usize = 256 * 1024 * 1024;
/// Bounded in-memory cache of parsed inventories and their candidate indexes.
/// Keeps peak RSS well bounded on a 2 GiB pod while serving hot dreaming and anchor reads.
const CACHE_CAPACITY: usize = 6;
/// Cooperative pacing during background repository scans so a large scan never exhausts
/// CFS CPU quota on a 500m-CPU Studio pod.
const SCAN_PAUSE_EVERY: usize = 32;
const SCAN_PAUSE: Duration = Duration::from_millis(2);

/// A digest-verified inventory paired with its prebuilt inverted candidate index.
pub struct CachedInventory {
    pub inventory: Arc<Inventory>,
    pub index: CandidateIndex,
}

impl Deref for CachedInventory {
    type Target = Inventory;
    fn deref(&self) -> &Self::Target {
        &self.inventory
    }
}

pub trait AsInventory {
    fn as_inventory(&self) -> &Inventory;
}

impl AsInventory for Inventory {
    fn as_inventory(&self) -> &Inventory {
        self
    }
}

impl AsInventory for CachedInventory {
    fn as_inventory(&self) -> &Inventory {
        &self.inventory
    }
}

impl AsInventory for Arc<CachedInventory> {
    fn as_inventory(&self) -> &Inventory {
        &self.inventory
    }
}

type CacheKey = (Uuid, String, String);
type CacheEntries = Vec<(CacheKey, Arc<CachedInventory>)>;

fn cache() -> &'static Mutex<CacheEntries> {
    static CACHE: OnceLock<Mutex<CacheEntries>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::with_capacity(CACHE_CAPACITY)))
}

fn cache_get(project: Uuid, repo: &str, sha256: &str) -> Option<Arc<CachedInventory>> {
    let mut entries = cache().lock().unwrap_or_else(PoisonError::into_inner);
    let pos = entries
        .iter()
        .position(|((p, r, s), _)| *p == project && r == repo && s == sha256)?;
    let entry = entries.remove(pos);
    let value = Arc::clone(&entry.1);
    entries.push(entry);
    Some(value)
}

fn cache_put(project: Uuid, repo: String, sha256: String, value: Arc<CachedInventory>) {
    let mut entries = cache().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(pos) = entries
        .iter()
        .position(|((p, r, s), _)| *p == project && r == &repo && s == &sha256)
    {
        entries.remove(pos);
    } else if entries.len() >= CACHE_CAPACITY {
        entries.remove(0);
    }
    entries.push(((project, repo, sha256), value));
}

fn scan_gate() -> &'static tokio::sync::Semaphore {
    static GATE: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Semaphore::new(1))
}

/// An operator-approved local checkout scanned for one project: the local
/// equivalent of a GitHub repository, configured outside the source tree.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalSource {
    organization_id: Uuid,
    project_id: Uuid,
    repo: String,
    root: String,
}

fn local_sources() -> Vec<LocalSource> {
    let Ok(raw) = studio_core::env::var("STUDIO_VOCABULARY_SOURCES_JSON") else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<LocalSource>>(&raw) {
        Ok(sources) => sources
            .into_iter()
            .filter(|s| {
                std::path::Path::new(&s.root).is_absolute()
                    && !s.repo.is_empty()
                    && s.repo.len() <= 256
                    && !s.repo.contains(['\n', '\0'])
            })
            .take(64)
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "STUDIO_VOCABULARY_SOURCES_JSON is not a valid source list");
            Vec::new()
        }
    }
}

/// Where one repository's code comes from.
enum Location {
    GitHub {
        repository: u64,
        full_name: String,
        branch: String,
    },
    /// An Our Git repository selected for the project, read at its base branch head.
    OurGit(Box<crate::source::ProjectSource>),
    Local {
        root: String,
    },
}

struct Source {
    repo: String,
    location: Location,
}

async fn sources(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Source>> {
    let mut found: Vec<Source> = sqlx::query(
        "SELECT installation_id,repository_id,full_name,default_branch FROM project_repositories WHERE org_id=$1 AND project_id=$2 ORDER BY full_name",
    )
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|row| {
        let full_name: String = row.get("full_name");
        Source {
            repo: full_name.clone(),
            location: Location::GitHub {
                repository: row.get::<i64, _>("repository_id") as u64,
                full_name,
                branch: row.get("default_branch"),
            },
        }
    })
    .collect();
    found.extend(
        crate::source::project_sources(&state.pool, project)
            .await?
            .into_iter()
            .filter(|s| s.binding.provider == crate::source::Provider::OurGit)
            .filter(|s| !found.iter().any(|f| f.repo == s.binding.full_name))
            .map(|s| Source {
                repo: s.binding.full_name.clone(),
                location: Location::OurGit(Box::new(s)),
            })
            .collect::<Vec<_>>(),
    );
    found.extend(
        local_sources()
            .into_iter()
            .filter(|s| s.organization_id == org && s.project_id == project)
            .map(|s| Source {
                repo: s.repo,
                location: Location::Local { root: s.root },
            }),
    );
    Ok(found)
}

/// Whether the project has any source an inventory can be computed from.
pub async fn has_sources(state: &AppState, org: Uuid, project: Uuid) -> AppResult<bool> {
    Ok(!sources(state, org, project).await?.is_empty())
}

/// Reads a gzipped GitHub tarball into a tree, dropping its top-level directory.
fn untar(bytes: &[u8]) -> AppResult<MemoryTree> {
    let invalid = || AppError::Unavailable("The repository archive could not be read.".into());
    let mut tree = MemoryTree::default();
    let mut total = 0usize;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in archive.entries().map_err(|_| invalid())? {
        let mut entry = entry.map_err(|_| invalid())?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|_| invalid())?
            .to_string_lossy()
            .into_owned();
        let Some((_, relative)) = path.split_once('/') else {
            continue;
        };
        if relative.is_empty() || tree.files.len() >= inventory::MAX_FILES {
            continue;
        }
        let size = entry.header().size().unwrap_or(u64::MAX) as usize;
        let mut content = Vec::new();
        if size <= inventory::MAX_FILE_BYTES && total + size <= MAX_TREE {
            entry.read_to_end(&mut content).map_err(|_| invalid())?;
            total += content.len();
        }
        tree.files.insert(relative.to_owned(), content);
    }
    Ok(tree)
}

/// Reads an approved local checkout; its commit is the digest of what was read.
fn walk(root: &str) -> AppResult<(String, MemoryTree)> {
    let tree = read_tree(root)?;
    let mut digest = Sha256::new();
    for (path, content) in &tree.files {
        digest.update(path.as_bytes());
        digest.update([0]);
        digest.update(Sha256::digest(content));
    }
    Ok((format!("tree-{}", hex::encode(digest.finalize())), tree))
}

/// Reads the files under `root`, skipping Git metadata and build output.
fn read_tree(root: &str) -> AppResult<MemoryTree> {
    let mut tree = MemoryTree::default();
    let mut total = 0usize;
    let base = std::path::Path::new(root);
    for entry in walkdir::WalkDir::new(base)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            !matches!(
                e.file_name().to_str(),
                Some("node_modules" | "target" | ".git" | "dist" | "build" | ".next")
            )
        })
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() || tree.files.len() >= inventory::MAX_FILES {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(base) else {
            continue;
        };
        let relative = relative.to_string_lossy().replace('\\', "/");
        let size = entry
            .metadata()
            .map(|m| m.len() as usize)
            .unwrap_or(usize::MAX);
        let content = if size <= inventory::MAX_FILE_BYTES && total + size <= MAX_TREE {
            std::fs::read(entry.path()).unwrap_or_default()
        } else {
            Vec::new()
        };
        total += content.len();
        tree.files.insert(relative, content);
    }
    if tree.files.is_empty() {
        return Err(AppError::Unavailable(format!(
            "The vocabulary source {root} is empty or unreadable."
        )));
    }
    Ok(tree)
}

/// The files of one Our Git commit, fetched one commit deep with Studio's credential.
async fn our_git_tree(
    source: &crate::source::ProjectSource,
    commit: &str,
) -> AppResult<MemoryTree> {
    let bundle = source.bundle(Some(commit)).await?;
    let directory = tempfile::tempdir().map_err(|e| AppError::Internal(e.into()))?;
    let root = directory.path().join("source");
    bundle.checkout(&root, commit).await?;
    let root = root.to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || read_tree(&root))
        .await
        .map_err(anyhow::Error::from)?
}

/// The outcome of checking one repository.
pub struct Scanned {
    pub repo: String,
    pub commit: String,
    /// A new commit was scanned (false: this commit already has an inventory).
    pub changed: bool,
    pub anchors: usize,
    pub incomplete: Vec<String>,
    /// The freshly scanned inventory when `changed` is true, avoiding a redundant reload.
    pub inventory: Option<Arc<CachedInventory>>,
}

fn key(project: Uuid, repo: &str, commit: &str) -> String {
    let safe: String = repo
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("projects/{project}/inventory/{safe}/{commit}.json")
}

/// The receipt of a commit already scanned, as a result that reports no change.
async fn known(
    state: &AppState,
    project: Uuid,
    repo: &str,
    commit: &str,
) -> AppResult<Option<Scanned>> {
    let row: Option<(i64, Vec<String>)> = sqlx::query_as(
        "SELECT anchors,incomplete FROM vocabulary_inventories WHERE project_id=$1 AND repo=$2 AND commit_id=$3",
    )
    .bind(project)
    .bind(repo)
    .bind(commit)
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map(|(anchors, incomplete)| Scanned {
        repo: repo.to_owned(),
        commit: commit.to_owned(),
        changed: false,
        anchors: usize::try_from(anchors).unwrap_or_default(),
        incomplete,
        inventory: None,
    }))
}

/// A GitHub source's grant and head commit; none while it waits for its binder.
async fn github_head(
    pool: &sqlx::PgPool,
    app: &crate::github::GitHubApp,
    org: Uuid,
    project: Uuid,
    repository: u64,
    full_name: &str,
    branch: &str,
) -> AppResult<Option<(crate::github::authority::Grant, String)>> {
    use crate::{error::AppError, github::authority::Grant};
    let grant = match Grant::load(pool, org, project, repository).await {
        Ok(Some(grant)) => grant,
        // Gone from the project since its sources were read, or waiting.
        Ok(None) | Err(AppError::BinderWaiting(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    match app.branch_head(&grant, full_name, branch).await {
        Ok(commit) => Ok(Some((grant, commit))),
        Err(AppError::BinderWaiting(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Fetches and unpacks one GitHub commit tarball.
async fn github_tree(
    app: &crate::github::GitHubApp,
    grant: &crate::github::authority::Grant,
    full_name: &str,
    commit: &str,
) -> AppResult<MemoryTree> {
    let bytes = app.tarball(grant, full_name, commit, MAX_ARCHIVE).await?;
    tokio::task::spawn_blocking(move || untar(&bytes))
        .await
        .map_err(anyhow::Error::from)?
}

/// Resolves one repository's fetch step, logging and skipping per-repository errors so one
/// failing or oversized repository never aborts the rest of the project.
fn isolate_repo_error<T>(
    project: Uuid,
    repo: &str,
    outcome: AppResult<Option<T>>,
    message: &'static str,
) -> Option<T> {
    match outcome {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(%project, %repo, %error, "{message}");
            None
        }
    }
}

/// Checks every source of the project and scans commits not seen before.
pub async fn scan_project(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Scanned>> {
    let _permit = scan_gate()
        .acquire()
        .await
        .map_err(|e| AppError::Internal(anyhow::Error::from(e)))?;
    let storage = Storage::configured()?;
    let mut results = Vec::new();
    for source in sources(state, org, project).await? {
        let (commit, tree) = match &source.location {
            Location::GitHub {
                repository,
                full_name,
                branch,
            } => {
                // One repository GitHub cannot serve right now (or whose archive exceeds the
                // bound) leaves the others scanned; the next watch tries it again.
                let Some(app) = isolate_repo_error(
                    project,
                    &source.repo,
                    crate::github::GitHubApp::configured().await.map(Some),
                    "GitHub vocabulary scan pending",
                ) else {
                    continue;
                };
                let Some((grant, commit)) = isolate_repo_error(
                    project,
                    &source.repo,
                    github_head(
                        &state.pool,
                        &app,
                        org,
                        project,
                        *repository,
                        full_name,
                        branch,
                    )
                    .await,
                    "GitHub vocabulary scan pending",
                ) else {
                    continue;
                };
                if let Some(scanned) = known(state, project, &source.repo, &commit).await? {
                    results.push(scanned);
                    continue;
                }
                let Some(tree) = isolate_repo_error(
                    project,
                    &source.repo,
                    github_tree(&app, &grant, full_name, &commit)
                        .await
                        .map(Some),
                    "GitHub vocabulary scan pending",
                ) else {
                    continue;
                };
                (commit, tree)
            }
            Location::OurGit(project_source) => {
                // One repository Our Git cannot serve right now leaves the others scanned;
                // the next watch tries it again.
                let commit = match project_source.tip().await {
                    Ok(Some(commit)) => commit,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(%project, repo = %source.repo, %error, "Our Git vocabulary scan pending");
                        continue;
                    }
                };
                if let Some(scanned) = known(state, project, &source.repo, &commit).await? {
                    results.push(scanned);
                    continue;
                }
                match our_git_tree(project_source, &commit).await {
                    Ok(tree) => (commit, tree),
                    Err(error) => {
                        tracing::warn!(%project, repo = %source.repo, %commit, %error, "Our Git vocabulary scan pending");
                        continue;
                    }
                }
            }
            Location::Local { root } => {
                let root = root.clone();
                tokio::task::spawn_blocking(move || walk(&root))
                    .await
                    .map_err(anyhow::Error::from)??
            }
        };
        if let Some(scanned) = known(state, project, &source.repo, &commit).await? {
            results.push(scanned);
            continue;
        }
        let (repo, at) = (source.repo.clone(), commit.clone());
        let (scanned, index, bytes) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let scanned = inventory::scan_paced(
                &repo,
                &at,
                &tree,
                &inventory::default_scanners(),
                SCAN_PAUSE_EVERY,
                SCAN_PAUSE,
            );
            let bytes = serde_json::to_vec(&scanned)?;
            let index = scanned.candidate_index();
            Ok((scanned, index, bytes))
        })
        .await
        .map_err(anyhow::Error::from)??;
        let object = storage
            .put(&key(project, &source.repo, &commit), bytes)
            .await?;
        let sha256 = object.sha256().to_owned();
        let anchor_count = scanned.anchors.len();
        let incomplete = scanned.incomplete.clone();
        sqlx::query("INSERT INTO vocabulary_inventories(project_id,repo,commit_id,object_ref,sha256,anchors,incomplete) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING")
            .bind(project)
            .bind(&source.repo)
            .bind(&commit)
            .bind(serde_json::to_value(&object).map_err(anyhow::Error::from)?)
            .bind(&sha256)
            .bind(anchor_count as i64)
            .bind(&incomplete)
            .execute(&state.pool)
            .await?;
        let cached = Arc::new(CachedInventory {
            inventory: Arc::new(scanned),
            index,
        });
        cache_put(project, source.repo.clone(), sha256, Arc::clone(&cached));
        tracing::info!(%project, repo = %source.repo, %commit, anchors = anchor_count, "vocabulary inventory scanned");
        results.push(Scanned {
            repo: source.repo,
            commit,
            changed: true,
            anchors: anchor_count,
            incomplete,
            inventory: Some(cached),
        });
    }
    Ok(results)
}

/// Projects with a code source: Our Git or GitHub repositories, or an approved local
/// checkout.
pub async fn watched_projects(state: &AppState) -> AppResult<Vec<(Uuid, Uuid)>> {
    let mut projects: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT p.org_id,r.project_id FROM project_repositories r JOIN projects p ON p.id=r.project_id WHERE p.archived_at IS NULL \
         UNION SELECT p.org_id,r.project_id FROM our_git_repositories r JOIN projects p ON p.id=r.project_id WHERE r.selected AND p.archived_at IS NULL \
         ORDER BY 2",
    )
    .fetch_all(&state.pool)
    .await?;
    for source in local_sources() {
        if !projects.contains(&(source.organization_id, source.project_id)) {
            projects.push((source.organization_id, source.project_id));
        }
    }
    Ok(projects)
}

async fn decode_cached(bytes: Vec<u8>) -> AppResult<Arc<CachedInventory>> {
    tokio::task::spawn_blocking(move || -> anyhow::Result<Arc<CachedInventory>> {
        let inventory: Inventory = serde_json::from_slice(&bytes)?;
        let index = inventory.candidate_index();
        Ok(Arc::new(CachedInventory {
            inventory: Arc::new(inventory),
            index,
        }))
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(AppError::from)
}

/// The newest inventory of each repository, read back digest-verified and cached by digest.
pub async fn latest(state: &AppState, project: Uuid) -> AppResult<Vec<Arc<CachedInventory>>> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (repo) repo,sha256,object_ref FROM vocabulary_inventories WHERE project_id=$1 ORDER BY repo, scanned_at DESC",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut storage: Option<Storage> = None;
    let mut found = Vec::with_capacity(rows.len());
    for row in rows {
        let repo: String = row.get("repo");
        let sha256: String = row.get("sha256");
        if let Some(hit) = cache_get(project, &repo, &sha256) {
            found.push(hit);
            continue;
        }
        let storage = match storage.as_ref() {
            Some(s) => s,
            None => storage.insert(Storage::configured()?),
        };
        let object: ObjectRef =
            serde_json::from_value(row.get("object_ref")).map_err(anyhow::Error::from)?;
        let bytes = storage.read(&object).await?;
        let cached = decode_cached(bytes).await?;
        cache_put(project, repo, sha256, Arc::clone(&cached));
        found.push(cached);
    }
    Ok(found)
}

/// The previous inventory of a repository before `commit`, if any.
pub async fn previous(
    state: &AppState,
    project: Uuid,
    repo: &str,
    commit: &str,
) -> AppResult<Option<Arc<CachedInventory>>> {
    let row = sqlx::query(
        "SELECT sha256,object_ref FROM vocabulary_inventories WHERE project_id=$1 AND repo=$2 AND commit_id<>$3 ORDER BY scanned_at DESC LIMIT 1",
    )
    .bind(project)
    .bind(repo)
    .bind(commit)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let sha256: String = row.get("sha256");
    if let Some(hit) = cache_get(project, repo, &sha256) {
        return Ok(Some(hit));
    }
    let object: ObjectRef =
        serde_json::from_value(row.get("object_ref")).map_err(anyhow::Error::from)?;
    let bytes = Storage::configured()?.read(&object).await?;
    let cached = decode_cached(bytes).await?;
    cache_put(project, repo.to_owned(), sha256, Arc::clone(&cached));
    Ok(Some(cached))
}

/// How each written anchor fares against the newest inventories.
pub fn resolve<I: AsInventory>(inventories: &[I], anchors: &[String]) -> Vec<Value> {
    anchors
        .iter()
        .map(|written| match written.parse::<Anchor>() {
            Err(_) => json!({"anchor":written,"resolution":"invalid"}),
            Ok(anchor) if inventories.is_empty() => {
                json!({"anchor":anchor.to_string(),"resolution":"unknown","detail":"No inventory has been scanned for this project."})
            }
            Ok(anchor) => match inventories
                .iter()
                .map(AsInventory::as_inventory)
                .find(|i| i.resolve(&anchor) == Resolution::Resolved)
            {
                Some(found) => json!({"anchor":anchor.to_string(),"resolution":"resolved","repo":found.repo,"commit":found.commit}),
                None => json!({"anchor":anchor.to_string(),"resolution":"dangling","commits":inventories.iter().map(AsInventory::as_inventory).map(|i| json!({"repo":i.repo,"commit":i.commit})).collect::<Vec<_>>()}),
            },
        })
        .collect()
}

/// Receipts of the newest scans, for status.
pub async fn receipts(state: &AppState, project: Uuid) -> AppResult<Vec<Value>> {
    Ok(sqlx::query(
        "SELECT DISTINCT ON (repo) repo,commit_id,anchors,incomplete,scanned_at FROM vocabulary_inventories WHERE project_id=$1 ORDER BY repo, scanned_at DESC",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|r| json!({"repo":r.get::<String,_>("repo"),"commit":r.get::<String,_>("commit_id"),"anchors":r.get::<i64,_>("anchors"),"incomplete":r.get::<Vec<String>,_>("incomplete"),"scannedAt":r.get::<chrono::DateTime<chrono::Utc>,_>("scanned_at")}))
    .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_a_repository_waiting_for_its_binder_leaves_the_others_scanned()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("vocabulary_waiting", |pool| async move {
            let (github, api) = system_github_authority::fake::GitHub::serve().await?;
            let app = crate::github::GitHubApp::fixture(&api);
            // acme/two's binder linked as `writer`; acme/three's never linked GitHub.
            let (org, project, _) =
                crate::github::tokens::tests::seed(&pool, Some("writer"), None).await?;
            let waiting = github_head(&pool, &app, org, project, 3, "acme/three", "main").await?;
            assert!(waiting.is_none());
            assert!(
                github.minted().is_empty(),
                "nothing is asked of GitHub for it"
            );
            let (_, commit) = github_head(&pool, &app, org, project, 2, "acme/two", "main")
                .await?
                .expect("the linked repository is scanned");
            assert_eq!(commit, format!("{:0>40}", 2));
            Ok(())
        })
        .await
    }

    #[test]
    fn a_github_tarball_reads_without_its_top_directory() {
        let mut archive = tar::Builder::new(Vec::new());
        for (path, body) in [
            ("acme-app-abc123/src/brief.ts", "export class Brief {}"),
            ("acme-app-abc123/README.md", "# App"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive
                .append_data(&mut header, path, body.as_bytes())
                .unwrap();
        }
        let raw = archive.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &raw).unwrap();
        let tree = untar(&gz.finish().unwrap()).unwrap();
        assert_eq!(
            tree.files.keys().cloned().collect::<Vec<_>>(),
            vec!["README.md".to_owned(), "src/brief.ts".to_owned()]
        );
        let scanned = inventory::scan("acme/app", "abc123", &tree, &inventory::default_scanners());
        let resolved = resolve(
            &[scanned],
            &[
                "code:src/brief.ts#Brief".into(),
                "table:pitches".into(),
                "nope".into(),
            ],
        );
        assert_eq!(resolved[0]["resolution"], "resolved");
        assert_eq!(resolved[1]["resolution"], "dangling");
        assert_eq!(resolved[2]["resolution"], "invalid");
    }

    #[test]
    fn a_local_checkout_has_a_content_commit() {
        let dir = std::env::temp_dir().join(format!("vocab-walk-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/task.ts"), "export interface Task {}").unwrap();
        let (first, tree) = walk(dir.to_str().unwrap()).unwrap();
        assert!(first.starts_with("tree-") && tree.files.contains_key("src/task.ts"));
        std::fs::write(
            dir.join("src/task.ts"),
            "export interface Task { done: boolean }",
        )
        .unwrap();
        let (second, _) = walk(dir.to_str().unwrap()).unwrap();
        assert_ne!(first, second);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn per_repo_errors_are_isolated_from_other_repositories() {
        let project = Uuid::new_v4();
        let outcomes: Vec<(&str, AppResult<Option<&str>>)> = vec![
            (
                "acme/oversized",
                Err(AppError::Unavailable(
                    "archive exceeded maximum size".into(),
                )),
            ),
            ("acme/waiting", Ok(None)),
            ("acme/healthy", Ok(Some("abc123"))),
        ];
        let scanned: Vec<(&str, &str)> = outcomes
            .into_iter()
            .filter_map(|(repo, outcome)| {
                isolate_repo_error(project, repo, outcome, "GitHub vocabulary scan pending")
                    .map(|commit| (repo, commit))
            })
            .collect();
        assert_eq!(scanned, vec![("acme/healthy", "abc123")]);
    }
}
