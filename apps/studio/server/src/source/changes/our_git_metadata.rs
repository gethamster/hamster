//! Live branch heads and immutable commit parents, without downloading repository objects.
use crate::{
    error::{AppError, AppResult},
    source::{RepositoryBinding, git::our_git_token},
};
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, de::DeserializeOwned};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use uuid::Uuid;

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_COMMITS: usize = 200_000;
const MAX_HISTORY_REQUESTS: usize = 256;
static HTTP: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
});

// Only immutable SHA-to-parent edges survive a request. Heads, credentials and
// authorization decisions are always read again. Each edge has at most 64 parents.
// The cache is bounded by size, not by commit count: a repository of any length is kept
// while the total stays under CACHED_BYTES, and the least recently read repository goes
// first. Re-walking a long history costs one Our Git round per 200 commits on every poll.
/// Map entry and allocation overhead per edge, beyond the 40-character hashes.
const EDGE_OVERHEAD: usize = 112;
const CACHED_BYTES: usize = 64 * 1024 * 1024;
type CachedGraphs = VecDeque<((String, String), Graph)>;
static GRAPHS: LazyLock<Mutex<CachedGraphs>> = LazyLock::new(|| Mutex::new(VecDeque::new()));

fn cached_graph(key: &(String, String)) -> Graph {
    kept_graph(key).unwrap_or_default()
}

fn kept_graph(key: &(String, String)) -> Option<Graph> {
    let mut graphs = GRAPHS.lock().ok()?;
    let index = graphs.iter().position(|(cached, _)| cached == key)?;
    let entry = graphs.remove(index).expect("a known cache entry");
    let graph = entry.1.clone();
    graphs.push_back(entry);
    Some(graph)
}

fn retain_graph(key: (String, String), graph: Graph) {
    if let Ok(mut graphs) = GRAPHS.lock() {
        keep_within_budget(&mut graphs, key, graph);
    }
}

/// Keep `graph` as the most recently read, dropping the least recently read until the
/// total fits. A graph larger than the whole budget is not kept. `fresh` stays on the kept
/// graph: edges a reader added through `cached_graph` are saved by the next read that holds
/// a store.
fn keep_within_budget(graphs: &mut CachedGraphs, key: (String, String), graph: Graph) {
    if graph.bytes > CACHED_BYTES {
        return;
    }
    graphs.retain(|(cached, _)| cached != &key);
    let mut total = graph.bytes + graphs.iter().map(|(_, graph)| graph.bytes).sum::<usize>();
    while total > CACHED_BYTES
        && let Some((_, evicted)) = graphs.pop_front()
    {
        total -= evicted.bytes;
    }
    graphs.push_back((key, graph));
}

/// The repository's commit graph for one read. Whatever the read learned is kept when it
/// ends, also when it fails or its caller times it out, so the next read continues from
/// there and a history too long for one timeout still converges.
struct Retained {
    key: (String, String),
    graph: Graph,
    /// Where edges the read learned are saved for other replicas and the next start.
    store: Option<(sqlx::PgPool, Uuid)>,
}
impl Retained {
    fn new(key: (String, String)) -> Self {
        let graph = cached_graph(&key);
        Self {
            key,
            graph,
            store: None,
        }
    }

    /// The kept graph of `repository`, or the edges saved in the database when this process
    /// holds none (a start, another replica's work). An unreadable store starts empty.
    async fn open(pool: &sqlx::PgPool, repository: Uuid, key: (String, String)) -> Self {
        let graph = match kept_graph(&key) {
            Some(graph) => graph,
            None => load_edges(pool, repository).await.unwrap_or_else(|error| {
                tracing::warn!(%error, "Our Git commit edges could not be read");
                Graph::default()
            }),
        };
        Self {
            key,
            graph,
            store: Some((pool.clone(), repository)),
        }
    }
}
impl std::ops::Deref for Retained {
    type Target = Graph;
    fn deref(&self) -> &Graph {
        &self.graph
    }
}
impl std::ops::DerefMut for Retained {
    fn deref_mut(&mut self) -> &mut Graph {
        &mut self.graph
    }
}
impl Drop for Retained {
    fn drop(&mut self) {
        let mut graph = std::mem::take(&mut self.graph);
        let edges: Vec<(String, Vec<String>)> = std::mem::take(&mut graph.fresh)
            .into_iter()
            .filter_map(|sha| {
                graph
                    .parents
                    .get(&sha)
                    .map(|parents| (sha, parents.clone()))
            })
            .collect();
        retain_graph(self.key.clone(), graph);
        if let Some((pool, repository)) = self.store.take()
            && !edges.is_empty()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                if let Err(error) = save_edges(&pool, repository, &edges).await {
                    tracing::warn!(%error, "Our Git commit edges could not be saved");
                }
            });
        }
    }
}

const EDGE_BATCH: usize = 2000;

/// Every saved edge of `repository`. An edge is immutable, so a saved one is never stale.
async fn load_edges(pool: &sqlx::PgPool, repository: Uuid) -> Result<Graph, sqlx::Error> {
    let rows: Vec<(String, Vec<String>)> =
        sqlx::query_as("SELECT sha,parents FROM source_commit_edges WHERE repository_id=$1")
            .bind(repository)
            .fetch_all(pool)
            .await?;
    let mut graph = Graph::default();
    for (sha, parents) in rows {
        if graph.insert(sha, parents, false).is_err() {
            return Ok(Graph::default());
        }
    }
    Ok(graph)
}

/// Save edges a read learned. A row already there is the same edge: its sha names it.
async fn save_edges(
    pool: &sqlx::PgPool,
    repository: Uuid,
    edges: &[(String, Vec<String>)],
) -> Result<(), sqlx::Error> {
    for batch in edges.chunks(EDGE_BATCH) {
        let rows = serde_json::Value::Array(
            batch
                .iter()
                .map(|(sha, parents)| serde_json::json!({"sha": sha, "parents": parents}))
                .collect(),
        );
        sqlx::query(
            "INSERT INTO source_commit_edges(repository_id,sha,parents) \
             SELECT $1,e->>'sha',ARRAY(SELECT jsonb_array_elements_text(e->'parents')) \
             FROM jsonb_array_elements($2::jsonb) e ON CONFLICT DO NOTHING",
        )
        .bind(repository)
        .bind(rows)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Every failure keeps one message for readers; the logged reason tells operators which
/// check failed, so Signals can separate a transport error from a history or ref limit.
fn invalid(reason: &'static str) -> AppError {
    tracing::warn!(
        error_type = reason,
        "Our Git returned invalid or incomplete branch metadata"
    );
    AppError::Unavailable("Our Git returned invalid or incomplete branch metadata.".into())
}
fn transport(error: reqwest::Error) -> AppError {
    invalid(if error.is_timeout() {
        "timeout"
    } else {
        "transport"
    })
}
fn status_reason(status: reqwest::StatusCode) -> &'static str {
    match status.as_u16() {
        401 => "status 401",
        403 => "status 403",
        404 => "status 404",
        500..=599 => "status 5xx",
        _ => "status other",
    }
}
fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Merged,
    Available,
    Held,
}

#[derive(Clone)]
pub(super) struct Branch {
    pub head: String,
    pub base: String,
    pub state: State,
}

struct Api {
    base: url::Url,
    token: String,
}
impl Api {
    fn new(binding: &RepositoryBinding) -> AppResult<Self> {
        let base = api_base(
            binding,
            crate::source::our_git::configured_base().as_deref(),
            crate::source::our_git::internal_base().as_deref(),
        )?;
        Ok(Self {
            base,
            token: our_git_token()?,
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        route: &str,
        query: &[(&str, String)],
    ) -> AppResult<T> {
        self.find(route, query)
            .await?
            .ok_or_else(|| invalid(status_reason(reqwest::StatusCode::NOT_FOUND)))
    }

    /// `get`, where a 404 answers that nothing is there.
    async fn find<T: DeserializeOwned>(
        &self,
        route: &str,
        query: &[(&str, String)],
    ) -> AppResult<Option<T>> {
        let url = self.base.join(route).map_err(|_| invalid("api url"))?;
        let client = HTTP.as_ref().map_err(|_| invalid("http client"))?;
        let mut response = client
            .get(url)
            .query(query)
            .bearer_auth(&self.token)
            .header(reqwest::header::CACHE_CONTROL, "no-cache")
            .send()
            .await
            .map_err(transport)?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(invalid(status_reason(response.status())));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(invalid("oversize body"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(invalid("oversize body"));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| invalid("parse"))
    }

    async fn thread_heads(&self, threads: &[Uuid]) -> AppResult<HashMap<Uuid, String>> {
        let wanted: HashMap<String, Uuid> = threads
            .iter()
            .map(|id| (format!("threads/{id}"), *id))
            .collect();
        let Some(last_wanted) = wanted.keys().max() else {
            return Ok(HashMap::new());
        };
        let mut heads = HashMap::new();
        let mut after = String::new();
        for _ in 0..32 {
            let page: Refs = self
                .get(
                    "refs/branches",
                    &[
                        ("prefix", "threads/".into()),
                        ("after", after.clone()),
                        ("n", "1000".into()),
                    ],
                )
                .await?;
            if page.refs.len() > 1000 || page.refs.is_empty() && page.more {
                return Err(invalid("ref page"));
            }
            for reference in page.refs {
                if !crate::source::config::valid_branch(&reference.name)
                    || !reference.name.starts_with("threads/")
                    || reference.name <= after
                    || !oid(&reference.sha)
                {
                    return Err(invalid("ref order"));
                }
                after = reference.name;
                if let Some(id) = wanted.get(&after) {
                    heads.insert(*id, reference.sha);
                }
            }
            if !page.more || heads.len() == wanted.len() || after >= *last_wanted {
                return Ok(heads);
            }
        }
        Err(invalid("ref page cap"))
    }

    async fn history(&self, reference: &str, expected: Option<&str>) -> AppResult<History> {
        let history: History = self
            .get(
                "commits",
                &[
                    ("ref", reference.into()),
                    ("n", if expected.is_none() { "1" } else { "200" }.into()),
                ],
            )
            .await?;
        if expected.is_some_and(|sha| history.sha != sha) || !valid_page(&history) {
            return Err(invalid("history shape"));
        }
        Ok(history)
    }
}

/// A history page that starts at the commit it names and holds at most 200 commits.
fn valid_page(history: &History) -> bool {
    oid(&history.sha)
        && !history.commits.is_empty()
        && history.commits.len() <= 200
        && history.commits[0].sha == history.sha
}

fn api_base(
    binding: &RepositoryBinding,
    canonical: Option<&str>,
    internal: Option<&str>,
) -> AppResult<url::Url> {
    let remote = url::Url::parse(
        binding
            .remote
            .as_deref()
            .ok_or_else(|| invalid("remote config"))?,
    )
    .map_err(|_| invalid("remote config"))?;
    let expected = format!("{}.git", binding.full_name);
    // The installation may serve Our Git under a path such as `/git/`.
    if !origin(&remote) || !remote.path().ends_with(&format!("/{expected}")) {
        return Err(invalid("remote config"));
    }
    let mut base = remote.clone();
    let canonical = canonical
        .map(|value| {
            crate::source::our_git::parse_installation_base(value)
                .filter(origin)
                .ok_or_else(|| invalid("api config"))
        })
        .transpose()?;
    if internal.is_some() && canonical.is_none() {
        return Err(invalid("api config"));
    }
    if let Some(canonical) = canonical {
        // Bindings recorded before the installation moved Our Git under its path keep the
        // root form; the installation still serves Git there, but not the API.
        let root_form =
            remote.origin() == canonical.origin() && remote.path() == format!("/{expected}");
        if root_form || canonical.join(&expected).ok().as_ref() == Some(&remote) {
            base = canonical
                .join(&expected)
                .map_err(|_| invalid("api config"))?;
            // The private transport is optional; public metadata still uses the
            // installation's current path when the binding predates that path.
            if let Some(internal) = internal {
                let internal = crate::source::our_git::parse_internal_base(internal)
                    .ok_or_else(|| invalid("api config"))?;
                base = internal
                    .join(&expected)
                    .map_err(|_| invalid("api config"))?;
            }
        }
    }
    let path = base
        .path()
        .strip_suffix(".git")
        .ok_or_else(|| invalid("remote config"))?;
    base.set_path(&format!("{path}/api/"));
    Ok(base)
}

fn origin(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

#[derive(Deserialize)]
struct Reference {
    name: String,
    sha: String,
}
#[derive(Deserialize)]
struct Refs {
    refs: Vec<Reference>,
    more: bool,
}
#[derive(Deserialize)]
struct Commit {
    sha: String,
    parents: Vec<String>,
}
#[derive(Deserialize)]
struct History {
    sha: String,
    commits: Vec<Commit>,
    #[serde(rename = "more")]
    _more: bool,
}

#[derive(Clone, Default)]
struct Graph {
    parents: HashMap<String, Vec<String>>,
    /// An estimate of the memory the edges hold, for the cache bound.
    bytes: usize,
    /// Edges added since the graph was loaded or kept: the ones still to save.
    fresh: Vec<String>,
}
struct Reach {
    found: bool,
    missing: BTreeSet<String>,
}
#[derive(Default)]
struct Above {
    visited: HashSet<String>,
    missing: BTreeSet<String>,
    reached: bool,
}
impl Graph {
    fn add(&mut self, history: History) -> AppResult<()> {
        for commit in history.commits {
            self.insert(commit.sha, commit.parents, true)?;
        }
        Ok(())
    }

    fn insert(&mut self, sha: String, parents: Vec<String>, fresh: bool) -> AppResult<()> {
        if !oid(&sha) || parents.len() > 64 || parents.iter().any(|parent| !oid(parent)) {
            return Err(invalid("commit shape"));
        }
        if let Some(previous) = self.parents.get(&sha) {
            return if *previous != parents {
                Err(invalid("commit shape"))
            } else {
                Ok(())
            };
        }
        self.bytes += EDGE_OVERHEAD + 40 * (1 + parents.len());
        if fresh {
            self.fresh.push(sha.clone());
        }
        self.parents.insert(sha, parents);
        if self.parents.len() > MAX_COMMITS {
            return Err(invalid("commit cap"));
        }
        Ok(())
    }

    /// Every commit known to be reachable from `start`, including `start` and commits whose
    /// own parents are not yet known.
    fn known_ancestry(&self, start: &str) -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut pending = vec![start];
        while let Some(sha) = pending.pop() {
            if !seen.insert(sha.to_owned()) {
                continue;
            }
            if let Some(parents) = self.parents.get(sha) {
                pending.extend(parents.iter().map(String::as_str));
            }
        }
        seen
    }

    /// The commit nearest `head`, in its known history, that the known history of `base`
    /// also holds: a commit they share, which `same_merge_base` may then show is their one
    /// merge base. `None` when their known histories meet nowhere.
    fn nearest_shared(&self, head: &str, base: &str) -> Option<String> {
        let shared = self.known_ancestry(base);
        let mut seen = HashSet::new();
        let mut pending = VecDeque::from([head]);
        while let Some(sha) = pending.pop_front() {
            if shared.contains(sha) {
                return Some(sha.to_owned());
            }
            if seen.insert(sha)
                && let Some(parents) = self.parents.get(sha)
            {
                pending.extend(parents.iter().map(String::as_str));
            }
        }
        None
    }

    /// `same_merge_base` from the commits known so far, or the commits whose parents it needs.
    fn keeps_merge_base(
        &self,
        was: &str,
        base: &str,
        head: &str,
        merge_base: &str,
    ) -> Result<bool, BTreeSet<String>> {
        let gained = self.above(base, &self.known_ancestry(was), was);
        let own = self.above(head, &self.known_ancestry(merge_base), merge_base);
        if gained.missing.is_empty() && own.missing.is_empty() {
            return Ok(gained.reached && gained.visited.is_disjoint(&own.visited));
        }
        Err(gained.missing.union(&own.missing).cloned().collect())
    }

    /// The commits reachable from `start` without passing through `stop`, whether one of them
    /// is `target`, and those among them whose parents are not known yet.
    fn above(&self, start: &str, stop: &HashSet<String>, target: &str) -> Above {
        let mut above = Above::default();
        let mut pending = vec![start];
        while let Some(sha) = pending.pop() {
            above.reached |= sha == target;
            if stop.contains(sha) || !above.visited.insert(sha.to_owned()) {
                continue;
            }
            match self.parents.get(sha) {
                Some(parents) => pending.extend(parents.iter().map(String::as_str)),
                None => {
                    above.missing.insert(sha.to_owned());
                }
            }
        }
        above
    }

    #[cfg(test)]
    fn reaches(&self, start: &str, target: &str) -> AppResult<Reach> {
        self.reaches_except(start, target, &HashSet::new())
    }

    /// Whether `target` is reachable from `start`. A commit in `beside` (other than `target`)
    /// is not followed: callers pass proper ancestors of `target`, through which `target`
    /// can't be reached in an acyclic history. That keeps a proof of non-ancestry to the
    /// commits two branches don't share, instead of their whole history.
    fn reaches_except(
        &self,
        start: &str,
        target: &str,
        beside: &HashSet<String>,
    ) -> AppResult<Reach> {
        let mut found = false;
        let mut missing = BTreeSet::new();
        let mut visited = HashSet::new();
        let mut active = HashSet::new();
        let mut pending = vec![(start, false)];
        while let Some((sha, leaving)) = pending.pop() {
            if leaving {
                active.remove(sha);
                visited.insert(sha);
                continue;
            }
            if visited.contains(sha) {
                continue;
            }
            if sha != start && sha != target && beside.contains(sha) {
                visited.insert(sha);
                continue;
            }
            if !active.insert(sha) {
                return Err(invalid("history cycle"));
            }
            found |= sha == target;
            pending.push((sha, true));
            if let Some(parents) = self.parents.get(sha) {
                pending.extend(parents.iter().rev().map(|parent| (parent.as_str(), false)));
            } else {
                missing.insert(sha.to_owned());
            }
        }
        Ok(Reach { found, missing })
    }
}

/// The commits `branches` point at, by branch name: one request per branch, all at once, so
/// the answer takes one round trip where `ls-remote` takes two. A branch that does not exist
/// is absent.
pub(super) async fn heads(
    binding: &RepositoryBinding,
    branches: &[&str],
) -> AppResult<HashMap<String, String>> {
    let api = Api::new(binding)?;
    let found = futures::future::try_join_all(branches.iter().map(|branch| {
        let api = &api;
        async move {
            let history: Option<History> = api
                .find(
                    "commits",
                    &[("ref", format!("refs/heads/{branch}")), ("n", "1".into())],
                )
                .await?;
            match history {
                None => Ok(None),
                Some(history) if oid(&history.sha) => Ok(Some(((*branch).to_owned(), history.sha))),
                Some(_) => Err(invalid("history shape")),
            }
        }
    }))
    .await?;
    Ok(found.into_iter().flatten().collect())
}

/// How long a list keeps a branch comparison without a push to learn of. Every push to Our
/// Git passes Studio's `/git/` route, which moves the repository's version; a push that
/// bypasses Studio shows after at most this long.
const LISTED_MAX_AGE: Duration = Duration::from_secs(30);
const LISTED_ENTRIES: usize = 256;
type ListKey = (String, String, String, Vec<Uuid>);
type Listed = (i64, std::time::Instant, HashMap<Uuid, Branch>);
static LISTED: LazyLock<Mutex<VecDeque<(ListKey, Listed)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

/// `branches` for a list refresh: the last comparison of these threads is served while the
/// repository's version, which every push moves, has not changed and is younger than
/// [`LISTED_MAX_AGE`]. The version is read before Our Git is asked, so a push that lands
/// meanwhile moves it past the one the answer is kept under. Reviews, approvals and the
/// reconcile pass call `branches` and always ask Our Git.
pub(super) async fn branches_listed(
    pool: &sqlx::PgPool,
    binding: &RepositoryBinding,
    threads: &[Uuid],
) -> AppResult<HashMap<Uuid, Branch>> {
    let version = refs_version(pool, &binding.full_name).await;
    let mut ids = threads.to_vec();
    ids.sort();
    let key = (
        binding.repository_id.clone(),
        binding.remote.clone().unwrap_or_default(),
        binding.base_branch.clone(),
        ids,
    );
    through_listed(key, version, LISTED_MAX_AGE, || {
        branches(pool, binding, threads)
    })
    .await
}

async fn through_listed<F, Fut>(
    key: ListKey,
    version: Option<i64>,
    max_age: Duration,
    compute: F,
) -> AppResult<HashMap<Uuid, Branch>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AppResult<HashMap<Uuid, Branch>>>,
{
    let Some(version) = version else {
        return compute().await;
    };
    if let Ok(mut listed) = LISTED.lock()
        && let Some(index) = listed.iter().position(|(known, _)| *known == key)
    {
        let entry = listed.remove(index).expect("a known entry");
        let fresh = entry.1.0 == version && entry.1.1.elapsed() < max_age;
        let found = fresh.then(|| entry.1.2.clone());
        if fresh {
            listed.push_back(entry);
        }
        if let Some(found) = found {
            return Ok(found);
        }
    }
    let started = std::time::Instant::now();
    let branches = compute().await?;
    if let Ok(mut listed) = LISTED.lock() {
        listed.retain(|(known, _)| *known != key);
        if listed.len() == LISTED_ENTRIES {
            listed.pop_front();
        }
        listed.push_back((key, (version, started, branches.clone())));
    }
    Ok(branches)
}

/// The version of a repository's refs, which Studio's Git route moves on every push. A
/// repository with no push yet is version 0. Unreadable is `None`: ask Our Git.
pub(super) async fn refs_version(pool: &sqlx::PgPool, full_name: &str) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT COALESCE((SELECT version FROM source_repository_refs WHERE full_name=$1),0)",
    )
    .bind(full_name)
    .fetch_one(pool)
    .await
    .map_err(|error| tracing::warn!(%error, "Our Git refs version could not be read"))
    .ok()
}

/// `heads`, with each branch's last commits and their parents kept, so a `same_merge_base`
/// that follows reads no more history: the heads and the history arrive in one round trip.
pub(super) async fn heads_with_history(
    binding: &RepositoryBinding,
    branches: &[&str],
) -> AppResult<HashMap<String, String>> {
    let api = Api::new(binding)?;
    let key = graph_key(binding)?;
    let pages = futures::future::try_join_all(branches.iter().map(|branch| {
        let api = &api;
        async move {
            let reference = format!("refs/heads/{branch}");
            let page: Option<History> = api
                .find("commits", &[("ref", reference), ("n", "200".into())])
                .await?;
            match page {
                None => Ok(None),
                Some(page) if valid_page(&page) => Ok(Some(((*branch).to_owned(), page))),
                Some(_) => Err(invalid("history shape")),
            }
        }
    }))
    .await?;
    let mut graph = cached_graph(&key);
    let mut heads = HashMap::new();
    for (branch, page) in pages.into_iter().flatten() {
        heads.insert(branch, page.sha.clone());
        graph.add(page)?;
    }
    retain_graph(key, graph);
    Ok(heads)
}

fn graph_key(binding: &RepositoryBinding) -> AppResult<(String, String)> {
    Ok((
        binding.repository_id.clone(),
        binding
            .remote
            .clone()
            .ok_or_else(|| invalid("remote config"))?,
    ))
}

/// How many more rounds of history pages `same_merge_base` reads before it answers no.
const PROOF_ROUNDS: usize = 2;

/// Whether `merge_base`, the one merge base Git found for `head` and `was`, is still the merge
/// base of `head` and `base`. It is when `base` contains `was` and none of the commits `base`
/// gained since `was` is one of the head's own commits above `merge_base`: the two then share
/// exactly the commits they shared before. It answers no when the history it may read can't
/// show that, and the caller reads the merge from a checkout instead.
pub(super) async fn same_merge_base(
    binding: &RepositoryBinding,
    was: &str,
    base: &str,
    head: &str,
    merge_base: &str,
) -> AppResult<bool> {
    let api = Api::new(binding)?;
    let key = graph_key(binding)?;
    let mut graph = cached_graph(&key);
    // `heads_with_history` usually read both already.
    let unread: Vec<&str> = [base, head]
        .into_iter()
        .filter(|sha| !graph.parents.contains_key(*sha))
        .collect();
    let pages =
        futures::future::try_join_all(unread.iter().map(|sha| api.history(sha, Some(sha)))).await?;
    for page in pages {
        graph.add(page)?;
    }
    let mut requested = HashSet::from([base.to_owned(), head.to_owned()]);
    for round in 0..=PROOF_ROUNDS {
        let missing = match graph.keeps_merge_base(was, base, head, merge_base) {
            Ok(same) => {
                retain_graph(key, graph);
                return Ok(same);
            }
            Err(missing) => missing,
        };
        let next: Vec<_> = missing
            .iter()
            .filter(|sha| !requested.contains(*sha))
            .take(4)
            .cloned()
            .collect();
        if round == PROOF_ROUNDS || next.is_empty() {
            break;
        }
        requested.extend(next.iter().cloned());
        let pages =
            futures::future::try_join_all(next.iter().map(|sha| api.history(sha, Some(sha))))
                .await?;
        for page in pages {
            graph.add(page)?;
        }
    }
    retain_graph(key, graph);
    Ok(false)
}

/// The one merge base of `base` and `head`, shown from commit metadata, so a merge needs only
/// those commits and no history. `hint` is a merge base Git found when the base was at `was`
/// (`source_change_landings`). Without one, or when it no longer holds, the candidate is the
/// commit nearest `head` that both known histories hold. `None` when the history this may
/// read can't show it: the caller then reads the branch in full.
pub(super) async fn merge_base(
    binding: &RepositoryBinding,
    base: &str,
    head: &str,
    hint: Option<(&str, &str)>,
) -> AppResult<Option<String>> {
    if let Some((was, merge_base)) = hint
        && same_merge_base(binding, was, base, head, merge_base).await?
    {
        return Ok(Some(merge_base.to_owned()));
    }
    let Some(candidate) = cached_graph(&graph_key(binding)?).nearest_shared(head, base) else {
        return Ok(None);
    };
    // A shared commit is their one merge base when the base gained none of the head's own
    // commits above it: `same_merge_base` from that commit to itself.
    Ok(same_merge_base(binding, &candidate, base, head, &candidate)
        .await?
        .then_some(candidate))
}

pub(super) async fn branches(
    pool: &sqlx::PgPool,
    binding: &RepositoryBinding,
    threads: &[Uuid],
) -> AppResult<HashMap<Uuid, Branch>> {
    let api = Api::new(binding)?;
    let graph = retained(pool, binding).await?;
    compare(&api, &binding.base_branch, threads, graph).await
}

/// Where each of `heads` stands against the base branch, by its key: a submission whose
/// exact head the base holds reads [`State::Merged`]. The same comparison as [`branches`],
/// for heads the caller names instead of thread branch tips.
pub(super) async fn commits(
    pool: &sqlx::PgPool,
    binding: &RepositoryBinding,
    heads: HashMap<Uuid, String>,
) -> AppResult<HashMap<Uuid, Branch>> {
    if heads.values().any(|head| !oid(head)) {
        return Err(invalid("commit"));
    }
    let api = Api::new(binding)?;
    let graph = retained(pool, binding).await?;
    let history = api
        .history(&format!("refs/heads/{}", binding.base_branch), None)
        .await?;
    resolve(&api, history, heads, graph).await
}

async fn retained(pool: &sqlx::PgPool, binding: &RepositoryBinding) -> AppResult<Retained> {
    let key = (
        binding.repository_id.clone(),
        binding
            .remote
            .clone()
            .ok_or_else(|| invalid("remote config"))?,
    );
    Ok(match binding.repository_id.parse() {
        Ok(repository) => Retained::open(pool, repository, key).await,
        Err(_) => Retained::new(key),
    })
}

async fn compare(
    api: &Api,
    base_branch: &str,
    threads: &[Uuid],
    graph: Retained,
) -> AppResult<HashMap<Uuid, Branch>> {
    let base_reference = format!("refs/heads/{base_branch}");
    let (history, heads) = tokio::try_join!(
        api.history(&base_reference, None),
        api.thread_heads(threads),
    )?;
    resolve(api, history, heads, graph).await
}

async fn resolve(
    api: &Api,
    history: History,
    heads: HashMap<Uuid, String>,
    mut graph: Retained,
) -> AppResult<HashMap<Uuid, Branch>> {
    let base = history.sha.clone();
    let mut resolved = HashMap::new();
    let mut requested = HashSet::new();
    graph.add(history)?;
    requested.insert(base.clone());
    loop {
        let mut missing = BTreeSet::new();
        // A held thread shares most history with the base; proving neither contains
        // the other only needs the commits after their shared ancestry. The base's side
        // is the same for every thread, so it is walked once per round.
        let mut below_base = graph.known_ancestry(&base);
        below_base.remove(&base);
        for (id, head) in &heads {
            if resolved.contains_key(id) {
                continue;
            }
            let mut below_head = graph.known_ancestry(head);
            below_head.remove(head);
            let merged = graph.reaches_except(&base, head, &below_head)?;
            let ahead = graph.reaches_except(head, &base, &below_base)?;
            let state = if merged.found {
                Some(State::Merged)
            } else if ahead.found {
                Some(State::Available)
            } else if merged.missing.is_empty() && ahead.missing.is_empty() {
                Some(State::Held)
            } else {
                None
            };
            if let Some(state) = state {
                resolved.insert(
                    *id,
                    Branch {
                        head: head.clone(),
                        base: base.clone(),
                        state,
                    },
                );
            } else {
                missing.extend(merged.missing);
                missing.extend(ahead.missing);
            }
        }
        if resolved.len() == heads.len() {
            return Ok(resolved);
        }
        let next: Vec<_> = missing
            .into_iter()
            .filter(|sha| !requested.contains(sha))
            .take(4)
            .collect();
        if next.is_empty() {
            return Err(invalid("history incomplete"));
        }
        if requested.len() + next.len() > MAX_HISTORY_REQUESTS {
            return Err(invalid("history cap"));
        }
        requested.extend(next.iter().cloned());
        let pages = stream::iter(next)
            .map(|sha| {
                let api = &api;
                async move { api.history(&sha, Some(&sha)).await }
            })
            .buffer_unordered(4)
            .try_collect::<Vec<_>>()
            .await?;
        // History pages are byte-bounded and may stop before all parents. Address each
        // unseen parent by immutable SHA, including every parent of a merge; never treat
        // a page boundary or a first-parent path as proof of non-ancestry.
        for page in pages {
            graph.add(page)?;
        }
    }
}

#[cfg(test)]
#[path = "our_git_metadata_tests.rs"]
mod tests;
