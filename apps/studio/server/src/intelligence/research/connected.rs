//! Read an immutable Git tree without checking it out or running repository code.
use super::{
    ExecutionContext, MAX_READ_FILE_BYTES, MAX_READ_SLICE_BYTES, MAX_SEARCH_QUERY_BYTES,
    WindowedUtf8Reader, knowledge, repository, unavailable,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
    source::{ProjectSource, Provider, hardened, project_sources_in, require_repository_access_in},
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::{
    collections::HashMap,
    path::Path,
    process::Stdio,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

const TREE_REF: &str = "refs/heads/research";
const MAX_OUTPUT: usize = 128 * 1024;
/// Stderr bytes kept from a failed git command, and characters of it that reach the log.
const MAX_STDERR_READ: usize = 16 * 1024;
const MAX_STDERR_LOG: usize = 600;
/// How long one research call may take, from the read credential to the answer. The agent's
/// relay stops waiting for Studio after 30 seconds, so Studio answers well before that.
const BUDGET: Duration = Duration::from_secs(20);
/// Time a content search keeps for `git grep` after it downloads file contents.
const GREP_RESERVE: Duration = Duration::from_secs(3);
/// Most bytes every mirror together may hold. A hosted Studio's /tmp holds 256 MiB and Studio
/// is evicted when it fills; this leaves 56 MiB for Studio's other temporary files. A 163 MB
/// tip (twentyhq/twenty) takes 166 MiB with its folders.
const DISK_LIMIT: u64 = 200 * 1024 * 1024;
/// How long a download may go without growing before it counts as stalled.
const STALL_LIMIT: Duration = Duration::from_secs(60);
/// How long a downloaded copy is kept from eviction after a search used it.
const IN_USE: Duration = Duration::from_secs(30);
/// Longest a fetch of the branch's folders may take, so a remote that stops answering leaves
/// time to answer from the last fetch.
const FETCH_LIMIT: Duration = Duration::from_secs(8);
const COULD_NOT_READ: &str = "Studio could not read the connected repository.";
/// Stands for the remote refusing a fetch until `execute` names the provider.
const REFUSED: &str = "The remote refused to send the connected repository.";
const TOO_LARGE: &str = "This repository's files do not fit in the space Studio keeps for repository files, so Studio cannot search them by content. Search with mode paths to find files by name, then read them.";
const NO_ROOM: &str = "Other repositories' files fill the space Studio keeps for repository files right now. Try again in a few minutes, or search with mode paths and read files.";
const DOWNLOAD_FAILED: &str = "Studio could not download this repository's files to search them. Try again in a minute. Search with mode paths and reading files work now.";
const STILL_DOWNLOADING: &str = "Studio is still downloading this repository's files to search them. Try again in a minute. Search with mode paths and reading files work now.";
/// How long a fetched branch answers reads before it is fetched again. An agent reads a
/// repository in bursts of many calls; they share one fetch and see one commit.
const MIRROR_FRESH: Duration = Duration::from_secs(30);
/// How old a fetched branch may be and still answer when the remote cannot be reached.
/// The result names its commit, so the reader knows what it was shown.
const MIRROR_USABLE: Duration = Duration::from_secs(600);
/// A mirror is replaced after this long, so the objects of old commits do not accumulate.
const MIRROR_LIFETIME: Duration = Duration::from_secs(6 * 3600);
const MIRRORS: usize = 32;
/// Characters of a matching line a search returns; the agent reads around the line for more.
const EXCERPT_CHARS: usize = 300;

fn provider_slug(provider: Provider) -> &'static str {
    match provider {
        Provider::Github => "github",
        Provider::OurGit => "our_git",
    }
}

fn source_id(source: &ProjectSource) -> String {
    let provider = provider_slug(source.binding.provider);
    format!("repository:{provider}:{}", source.binding.repository_id)
}

async fn authorize(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    project: Uuid,
    source: &ProjectSource,
) -> AppResult<()> {
    // Pure read authorization: share the `organizations` row so concurrent
    // research callbacks and `prepare_ms` revalidations do not serialize on the org row.
    let read_state = AppState {
        authz: Arc::new(state.authz.sharing_revision()),
        ..state.clone()
    };
    require_repository_access_in(
        &read_state,
        tx,
        ctx.actor_id,
        ctx.organization_id,
        project,
        &source.binding,
        "git_read",
    )
    .await?;
    for actor in ctx
        .audience
        .iter()
        .copied()
        .filter(|id| *id != ctx.actor_id)
    {
        require_repository_access_in(
            &read_state,
            tx,
            actor,
            ctx.organization_id,
            project,
            &source.binding,
            "git_read",
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn list(
    state: &AppState,
    ctx: &ExecutionContext,
    require_all_active_git_read: bool,
) -> AppResult<Vec<Value>> {
    let Some(project) = ctx.project_id else {
        return Ok(Vec::new());
    };
    let mut tx = state.pool.begin().await?;
    match knowledge::guard_read(state, &mut tx, ctx, project, true).await {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let sources = project_sources_in(&mut tx, project, ctx.organization_id).await?;
    let org_git_readable: Option<std::collections::HashSet<Uuid>> = if require_all_active_git_read {
        let access_ids: Vec<Uuid> = sources.iter().map(|s| s.access_project_id).collect();
        Some(
            crate::intelligence::projects::permitted_by_all_active_members(
                &mut *tx,
                ctx.organization_id,
                &access_ids,
                "git_read",
            )
            .await?
            .into_iter()
            .collect(),
        )
    } else {
        None
    };
    let mut results = Vec::new();
    for source in sources {
        if let Some(ref allowed_git) = org_git_readable
            && !allowed_git.contains(&source.access_project_id)
        {
            continue;
        }
        match authorize(state, &mut tx, ctx, project, &source).await {
            Ok(()) => results.push(json!({
                "id": source_id(&source),
                "kind": "repository",
                "sourceResourceId": project,
                "label": source.binding.full_name,
                "repositoryId": source.binding.repository_id,
                "provider": source.binding.provider,
                "baseBranch": source.binding.base_branch,
            })),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    tx.commit().await?;
    Ok(results)
}

async fn resolve(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    project: Uuid,
    id: &str,
) -> AppResult<ProjectSource> {
    knowledge::guard_read(state, tx, ctx, project, true).await?;
    let source = project_sources_in(tx, project, ctx.organization_id)
        .await?
        .into_iter()
        .find(|source| source_id(source) == id)
        .ok_or(AppError::NotFound)?;
    authorize(state, tx, ctx, project, &source).await?;
    Ok(source)
}

pub(super) async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    id: &str,
    capability: &str,
    args: &Value,
) -> AppResult<Value> {
    let request = match capability {
        "research.read" => {
            let path = match args.get("path") {
                Some(Value::String(raw)) => raw.trim_start_matches('/'),
                _ => {
                    return Err(AppError::Invalid(
                        "File path is required and must be at most 2048 bytes. Pass a relative path such as src/main.rs.".into(),
                    ));
                }
            };
            if path.is_empty() || path.len() > 2048 {
                return Err(AppError::Invalid(
                    "File path is required and must be at most 2048 bytes. Pass a relative path such as src/main.rs.".into(),
                ));
            }
            repository::relative(path)?;
            Request::Read(path, super::read_window(args))
        }
        "research.search" => Request::Search(Search::parse(args)?),
        _ => {
            return Err(AppError::Invalid(
                "Use research read or search for a connected repository.".into(),
            ));
        }
    };
    // Resolve the repository in the home project first, then across other allowed projects.
    let (resolved_state, resolved_ctx, project, source) = {
        let mut found = None;
        if let Some(home) = ctx.project_id {
            let mut tx = state.pool.begin().await?;
            match resolve(state, &mut tx, ctx, home, id).await {
                Ok(source) => {
                    tx.commit().await?;
                    found = Some((state.clone(), ctx.clone(), home, source));
                }
                Err(AppError::NotFound) => {
                    tx.commit().await?;
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(hit) = found {
            hit
        } else {
            let allowed = crate::intelligence::projects::AllowedProjects::load(state, ctx).await?;
            let mut cross = None;
            for proj in allowed.projects() {
                if Some(proj.id) == ctx.project_id {
                    continue;
                }
                let proj_state = allowed.state_for(state, proj.id)?;
                let proj_ctx = allowed.context_for(ctx, proj.id)?;
                let mut tx = state.pool.begin().await?;
                match resolve(&proj_state, &mut tx, &proj_ctx, proj.id, id).await {
                    Ok(source) => {
                        tx.commit().await?;
                        if allowed.fallback()
                            && Some(source.access_project_id) != ctx.project_id
                            && !crate::intelligence::projects::permitted_by_all_active_members(
                                &state.pool,
                                ctx.organization_id,
                                &[source.access_project_id],
                                "git_read",
                            )
                            .await?
                            .contains(&source.access_project_id)
                        {
                            continue;
                        }
                        cross = Some((proj_state, proj_ctx, proj.id, source));
                        break;
                    }
                    Err(AppError::NotFound | AppError::Forbidden) => {
                        tx.commit().await?;
                    }
                    Err(error) => return Err(error),
                }
            }
            cross.ok_or(AppError::NotFound)?
        }
    };
    let started = Instant::now();
    let read = async {
        let (remote, authorization) = source.read_only_origin().await?;
        inspect(
            started,
            &remote,
            &authorization,
            &source.binding.base_branch,
            request,
            DISK_LIMIT,
        )
        .await
    };
    let (commit, mut result) = tokio::time::timeout(BUDGET, read)
        .await
        .map_err(|_| timed_out())?
        .map_err(|error| match error {
            AppError::Unavailable(message) if message == REFUSED => {
                AppError::Unavailable(match source.binding.provider {
                    Provider::Github => "GitHub refused to send this repository. Check in Settings that it is still connected.".into(),
                    // Studio reads Our Git with the installation's own access.
                    Provider::OurGit => "Our Git refused to send this repository. Ask an administrator to check Studio's Our Git access.".into(),
                })
            }
            error => error,
        })?;
    let mut tx = state.pool.begin().await?;
    let current = resolve(&resolved_state, &mut tx, &resolved_ctx, project, id).await?;
    if current.binding != source.binding || current.access_project_id != source.access_project_id {
        return Err(AppError::Conflict(
            "The connected repository changed. List sources and retry.".into(),
        ));
    }
    if let Some(conversation) = ctx.conversation_id {
        sqlx::query(
            "INSERT INTO intelligence_repository_sources(conversation_id, repository_id, provider, access_project_id)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(conversation)
        .bind(&source.binding.repository_id)
        .bind(provider_slug(source.binding.provider))
        .bind(source.access_project_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    result["provenance"] = json!({
        "sourceId": id,
        "sourceResourceId": project,
        "repositoryId": source.binding.repository_id,
        "repository": source.binding.full_name,
        "provider": source.binding.provider,
        "baseBranch": source.binding.base_branch,
        "commit": commit,
        "observedAt": chrono::Utc::now(),
        "untrustedContent": true,
    });
    Ok(result)
}

/// Tool results may be replayed later, under a different audience or repository policy.
///
/// `tx` holds the organization's revision row from the first check on, so everything here reads
/// on it: a second connection could be one that waits for that row.
pub(in super::super) async fn revalidate(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    conversation: Uuid,
) -> AppResult<()> {
    let retained: Vec<(String, String, Uuid)> = sqlx::query_as(
        "SELECT repository_id, provider, access_project_id
         FROM intelligence_repository_sources WHERE conversation_id = $1",
    )
    .bind(conversation)
    .fetch_all(&mut **tx)
    .await?;
    if retained.is_empty() {
        return Ok(());
    }
    let project = ctx.project_id.ok_or(AppError::Forbidden)?;
    knowledge::guard_read(state, tx, ctx, project, true).await?;
    let archived: bool = sqlx::query_scalar(
        "SELECT archived_at IS NOT NULL FROM projects WHERE id = $1 AND org_id = $2",
    )
    .bind(project)
    .bind(ctx.organization_id)
    .fetch_one(&mut **tx)
    .await?;
    if archived {
        let access_projects: Vec<Uuid> = retained.iter().map(|(_, _, access)| *access).collect();
        let denied: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM unnest($2::uuid[]) AS access_project(id)
                CROSS JOIN unnest(array_append($3::uuid[], $4)) AS recipient(id)
                WHERE NOT authz_permission_valid($1, recipient.id, access_project.id,
                    'git_read', false, ARRAY[]::uuid[]))",
        )
        .bind(ctx.organization_id)
        .bind(&access_projects)
        .bind(&ctx.audience)
        .bind(ctx.actor_id)
        .fetch_one(&mut **tx)
        .await?;
        if denied {
            return Err(AppError::Forbidden);
        }
    } else {
        let home_sources = project_sources_in(tx, project, ctx.organization_id).await?;
        let mut unresolved = Vec::new();
        for (repository_id, provider, access_project) in retained {
            if let Some(source) = home_sources.iter().find(|source| {
                source.binding.repository_id == repository_id
                    && provider_slug(source.binding.provider) == provider
                    && source.access_project_id == access_project
            }) {
                authorize(state, tx, ctx, project, source).await?;
            } else {
                unresolved.push((repository_id, provider, access_project));
            }
        }
        if !unresolved.is_empty() {
            let allowed =
                crate::intelligence::projects::AllowedProjects::load_in_conn(tx, state, ctx)
                    .await?;
            let mut candidate_sources: Vec<(AppState, ExecutionContext, Uuid, Vec<ProjectSource>)> =
                Vec::new();
            for proj in allowed.projects() {
                if proj.id == project {
                    continue;
                }
                let proj_state = allowed.state_for(state, proj.id)?;
                let proj_ctx = allowed.context_for(ctx, proj.id)?;
                let sources = project_sources_in(tx, proj.id, ctx.organization_id).await?;
                candidate_sources.push((proj_state, proj_ctx, proj.id, sources));
            }
            for (repository_id, provider, access_project) in unresolved {
                let mut matched = false;
                for (proj_state, proj_ctx, proj_id, sources) in &candidate_sources {
                    if let Some(source) = sources.iter().find(|source| {
                        source.binding.repository_id == repository_id
                            && provider_slug(source.binding.provider) == provider
                            && source.access_project_id == access_project
                    }) {
                        knowledge::guard_read(proj_state, tx, proj_ctx, *proj_id, true).await?;
                        if allowed.fallback()
                            && source.access_project_id != project
                            && !crate::intelligence::projects::permitted_by_all_active_members(
                                &mut **tx,
                                ctx.organization_id,
                                &[source.access_project_id],
                                "git_read",
                            )
                            .await?
                            .contains(&source.access_project_id)
                        {
                            return Err(AppError::Forbidden);
                        }
                        authorize(proj_state, tx, proj_ctx, *proj_id, source).await?;
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    return Err(AppError::Forbidden);
                }
            }
        }
    }
    Ok(())
}

enum Request<'a> {
    Read(&'a str, (usize, usize)),
    Search(Search<'a>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Matching lines, each with its path and line number.
    Lines,
    /// Paths of the files that contain a match.
    Files,
    /// Paths of the repository's files, by name.
    Paths,
}

struct Search<'a> {
    query: &'a str,
    mode: Mode,
    regex: bool,
    /// A Git pathspec that limits the search to a directory or a glob.
    within: Option<String>,
    limit: usize,
}

impl<'a> Search<'a> {
    /// A limit out of range is brought into range: the agent gets a bounded answer, not a refusal.
    fn parse(args: &'a Value) -> AppResult<Self> {
        let (mut mode, mode_explicit) = match args.get("mode") {
            None | Some(Value::Null) => (Mode::Lines, false),
            Some(Value::String(value)) => match value.as_str() {
                "lines" => (Mode::Lines, true),
                "files" => (Mode::Files, true),
                "paths" => (Mode::Paths, true),
                _ => {
                    return Err(AppError::Invalid(
                        "Search mode must be lines, files, or paths.".into(),
                    ));
                }
            },
            Some(_) => {
                return Err(AppError::Invalid(
                    "Search mode must be lines, files, or paths.".into(),
                ));
            }
        };
        let within = match args.get("path") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let path = raw.trim_start_matches('/');
                if path.is_empty() {
                    None
                } else if path.len() > 512
                    || path.starts_with(':')
                    || path.contains(['\0', '\n', '\r'])
                {
                    return Err(AppError::Invalid(
                        "Search path must be a repository directory or glob, such as apps/studio or **/*.rs.".into(),
                    ));
                } else {
                    Some(format!(":(glob){path}"))
                }
            }
            Some(_) => {
                return Err(AppError::Invalid(
                    "Search path must be a repository directory or glob, such as apps/studio or **/*.rs.".into(),
                ));
            }
        };
        let raw_query = match args.get("query") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => {
                let trimmed = value
                    .strip_suffix("\r\n")
                    .or_else(|| value.strip_suffix('\n'))
                    .or_else(|| value.strip_suffix('\r'))
                    .unwrap_or(value.as_str());
                Some(trimmed)
            }
            Some(_) => {
                return Err(AppError::Invalid("Search query must be a string.".into()));
            }
        };
        if !mode_explicit && within.is_some() && raw_query.is_none_or(|q| q.trim().is_empty()) {
            mode = Mode::Paths;
        }
        let query = match (mode, raw_query) {
            // A path listing needs no text: every file under `path` is listed.
            (Mode::Paths, None) => "",
            (Mode::Paths, Some(q)) if q.trim().is_empty() => "",
            (_, None) | (_, Some("")) => {
                return Err(AppError::InvalidCode {
                    code: "search_query_missing",
                    message: "Nothing was searched: this call has no `query`. The same call fails again. Send `query` with the text to find, for example {\"sourceId\":\"...\",\"query\":\"fn main\"}. To list files without text, set `mode` to `paths`.".into(),
                });
            }
            (_, Some(q)) if q.len() > MAX_SEARCH_QUERY_BYTES => {
                return Err(AppError::Invalid(format!(
                    "Search query exceeds {MAX_SEARCH_QUERY_BYTES} bytes. Shorten the query or split it into smaller searches."
                )));
            }
            (_, Some(q)) => q,
        };
        if query.contains(['\0', '\n', '\r']) {
            return Err(AppError::Invalid(
                "Search query must be one line. Remove line breaks and retry.".into(),
            ));
        }
        let (default, most) = if mode == Mode::Lines {
            (10, 50)
        } else {
            (50, 200)
        };
        let limit = args["limit"]
            .as_u64()
            .map_or(default, |limit| limit.clamp(1, most) as usize);
        Ok(Self {
            query,
            mode,
            regex: args["regex"] == true,
            within,
            limit,
        })
    }
}

/// A bare repository holding one fetched branch: its folders, and file contents as they are
/// read. It records the remote's address but no credential: authorization is passed to each
/// command that reaches the remote and never stored.
struct Mirror {
    directory: tempfile::TempDir,
    created: Instant,
    fetched: Option<Instant>,
    /// When a fetch last ran out of time.
    stalled: Option<Instant>,
    contents: Arc<Contents>,
}

impl Mirror {
    async fn create(remote: &str, branch: &str) -> AppResult<Self> {
        Ok(Self {
            directory: blank(remote).await?,
            created: Instant::now(),
            fetched: None,
            stalled: None,
            contents: Contents::create(remote, branch),
        })
    }
}

/// Every mirror lives here, so one limit counts them together. Studio empties it when it
/// starts, so a download a stopped Studio left behind takes no space.
static MIRROR_ROOT: LazyLock<std::path::PathBuf> = LazyLock::new(|| {
    let root = std::env::temp_dir().join("studio-repository-mirrors");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::create_dir_all(&root);
    root
});

async fn blank(remote: &str) -> AppResult<tempfile::TempDir> {
    let directory =
        tempfile::tempdir_in(&*MIRROR_ROOT).map_err(|err| AppError::Internal(err.into()))?;
    git(
        directory.path(),
        None,
        &["init", "--bare", "--quiet"],
        false,
    )
    .await?;
    git(
        directory.path(),
        None,
        &["config", "--", "remote.origin.url", remote],
        false,
    )
    .await?;
    Ok(directory)
}

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    Missing,
    Downloading,
    /// The copy holds every file of this commit.
    Ready(String),
    /// This commit's files do not fit in `DISK_LIMIT`, alone or beside the folder lists.
    TooLarge(String),
    /// Other copies in use left no room; the next search tries again.
    Full,
    /// The last download stopped before it finished; the next search tries again.
    Failed,
}

/// A branch's files for content search, in a copy of its own that downloads in the background,
/// so listing and reading never wait for it.
struct Contents {
    remote: String,
    branch: String,
    phase: tokio::sync::watch::Sender<Phase>,
    /// Shared while it is searched or updated; taken alone to install or evict it.
    copy: tokio::sync::RwLock<Option<tempfile::TempDir>>,
    used: std::sync::Mutex<Instant>,
}

static CONTENTS_SET: LazyLock<std::sync::Mutex<Vec<std::sync::Weak<Contents>>>> =
    LazyLock::new(Default::default);

/// What the copies share: the folder they live in, the most bytes it may hold and their list.
struct Room<'a> {
    root: &'a Path,
    limit: u64,
    set: &'a std::sync::Mutex<Vec<std::sync::Weak<Contents>>>,
}

impl Room<'static> {
    fn shared() -> Self {
        Self {
            root: &MIRROR_ROOT,
            limit: DISK_LIMIT,
            set: &CONTENTS_SET,
        }
    }
}

impl Contents {
    fn create(remote: &str, branch: &str) -> Arc<Self> {
        let contents = Arc::new(Self {
            remote: remote.to_owned(),
            branch: branch.to_owned(),
            phase: tokio::sync::watch::Sender::new(Phase::Missing),
            copy: Default::default(),
            used: std::sync::Mutex::new(Instant::now()),
        });
        let mut set = CONTENTS_SET
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        set.retain(|contents| contents.strong_count() > 0);
        set.push(Arc::downgrade(&contents));
        contents
    }

    fn phase(&self) -> Phase {
        self.phase.borrow().clone()
    }

    fn used(&self) -> Instant {
        *self
            .used
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Start downloading the branch's files, or the commits since the copy's, unless a download
    /// runs already. Returns the download, which stops when aborted.
    fn start(
        self: &Arc<Self>,
        authorization: &str,
        commit: &str,
        disk_limit: u64,
    ) -> Option<tokio::task::AbortHandle> {
        let mut previous = Phase::Missing;
        let started = self.phase.send_if_modified(|phase| {
            if *phase == Phase::Downloading {
                return false;
            }
            previous = std::mem::replace(phase, Phase::Downloading);
            true
        });
        if !started {
            return None;
        }
        // Set back when the download ends any way but finishing, a stopped task included.
        let restore = Restore {
            contents: self.clone(),
            phase: match previous {
                Phase::Ready(commit) => Phase::Ready(commit),
                _ => Phase::Failed,
            },
        };
        let (authorization, commit) = (authorization.to_owned(), commit.to_owned());
        let task = tokio::spawn(async move {
            let phase = restore
                .contents
                .download(&authorization, commit, disk_limit)
                .await;
            match phase {
                Ok(phase) => restore.finish(phase),
                Err(error) => tracing::warn!(%error, "downloading a repository's files failed"),
            }
        });
        Some(task.abort_handle())
    }

    async fn download(
        &self,
        authorization: &str,
        commit: String,
        disk_limit: u64,
    ) -> AppResult<Phase> {
        let copy = self.copy.read().await;
        let fresh = match &*copy {
            Some(_) => None,
            None => Some(blank(&self.remote).await?),
        };
        let directory = fresh
            .as_ref()
            .or(copy.as_ref())
            .map(|copy| copy.path().to_owned())
            .ok_or_else(unavailable)?;
        remove_stale_locks(&directory);
        let refspec = format!("+refs/heads/{}:{TREE_REF}", self.branch);
        let args = [
            "fetch",
            "--no-tags",
            "--depth=1",
            "--no-recurse-submodules",
            "--quiet",
            "origin",
            &refspec,
        ];
        let stop = tokio::select! {
            fetched = git(&directory, Some(authorization), &args, false) => {
                fetched?;
                None
            }
            stop = self.watch(&directory, disk_limit, Room::shared()) => Some(stop),
        };
        let phase = match stop {
            // A download can finish between two looks of `watch`.
            None if dir_size(&directory) > disk_limit => Phase::TooLarge(commit),
            None => Phase::Ready(head(&directory).await?),
            Some(Stop::TooLarge) => Phase::TooLarge(commit),
            Some(Stop::Full) => Phase::Full,
            Some(Stop::Stalled) => return Err(timed_out()),
        };
        drop(copy);
        match (&phase, fresh) {
            (Phase::Ready(_), Some(fresh)) => *self.copy.write().await = Some(fresh),
            (Phase::Ready(_), None) => {}
            // A partial download would crowd /tmp, so nothing of it is kept.
            _ => drop(self.copy.write().await.take()),
        }
        Ok(phase)
    }

    /// Resolves when the download must stop: this copy alone passes `disk_limit`, everything in
    /// `room` passes its limit and no other copy is idle to evict, or the copy stops growing.
    async fn watch(&self, directory: &Path, disk_limit: u64, room: Room<'_>) -> Stop {
        let (mut size, mut grew) = (0, Instant::now());
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let own = dir_size(directory);
            if own > disk_limit {
                return Stop::TooLarge;
            }
            // Asked before the sizes are read too: files that another download removes
            // meanwhile may be in the sum, and then a later search can find room.
            let others = self.others_hold_files(&room);
            if dir_size(room.root) > room.limit && !self.evict_another(&room) {
                return if others || self.others_hold_files(&room) {
                    Stop::Full
                } else {
                    Stop::TooLarge
                };
            }
            if own > size {
                (size, grew) = (own, Instant::now());
            } else if grew.elapsed() > STALL_LIMIT {
                return Stop::Stalled;
            }
        }
    }

    fn others(&self, room: &Room<'_>) -> Vec<Arc<Self>> {
        room.set
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .filter(|other| !std::ptr::eq(other.as_ref(), self))
            .collect()
    }

    /// Whether another branch's files are downloaded or downloading, so room can come free.
    fn others_hold_files(&self, room: &Room<'_>) -> bool {
        self.others(room)
            .iter()
            .any(|other| matches!(other.phase(), Phase::Ready(_) | Phase::Downloading))
    }

    /// Remove the least recently used downloaded copy of another branch that nobody searched
    /// within `IN_USE`.
    fn evict_another(&self, room: &Room<'_>) -> bool {
        let idle = self
            .others(room)
            .into_iter()
            .filter(|other| {
                matches!(other.phase(), Phase::Ready(_)) && other.used().elapsed() >= IN_USE
            })
            .min_by_key(|other| other.used());
        let Some(idle) = idle else {
            return false;
        };
        let Ok(mut copy) = idle.copy.try_write() else {
            return false;
        };
        tracing::info!("evicting a repository's downloaded files to make room");
        copy.take();
        idle.phase.send_replace(Phase::Missing);
        true
    }
}

enum Stop {
    TooLarge,
    Full,
    Stalled,
}

struct Restore {
    contents: Arc<Contents>,
    phase: Phase,
}

impl Restore {
    fn finish(mut self, phase: Phase) {
        self.phase = phase;
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        let phase = std::mem::replace(&mut self.phase, Phase::Missing);
        self.contents.phase.send_replace(phase);
    }
}

/// Search the branch's files at `commit`. A search starts their download, or joins the one
/// running, and waits for it until the call must answer; a large repository answers that it
/// is still downloading.
async fn search_contents(
    contents: &Arc<Contents>,
    authorization: &str,
    commit: &str,
    deadline: Instant,
    disk_limit: u64,
    request: Request<'_>,
) -> AppResult<(String, Value)> {
    *contents
        .used
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now();
    match contents.phase() {
        Phase::TooLarge(large) if large == commit => {
            return Err(AppError::Unavailable(TOO_LARGE.into()));
        }
        Phase::Ready(ready) if ready == commit => {}
        _ => {
            contents.start(authorization, commit, disk_limit);
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .saturating_sub(GREP_RESERVE);
            let mut phase = contents.phase.subscribe();
            let _ =
                tokio::time::timeout(wait, phase.wait_for(|phase| *phase != Phase::Downloading))
                    .await;
        }
    }
    match contents.phase() {
        Phase::TooLarge(_) => return Err(AppError::Unavailable(TOO_LARGE.into())),
        Phase::Full => return Err(AppError::Unavailable(NO_ROOM.into())),
        _ => {}
    }
    // A copy of an earlier commit answers while the commits since download.
    let wait = deadline.saturating_duration_since(Instant::now());
    let copy = tokio::time::timeout(wait, contents.copy.read())
        .await
        .map_err(|_| still_downloading())?;
    match (&*copy, contents.phase()) {
        (Some(copy), _) => read_tree(copy.path(), None, TREE_REF, request).await,
        (None, Phase::Downloading) => Err(still_downloading()),
        (None, _) => Err(AppError::Unavailable(DOWNLOAD_FAILED.into())),
    }
}

fn still_downloading() -> AppError {
    AppError::Unavailable(STILL_DOWNLOADING.into())
}

type SharedMirror = Arc<tokio::sync::Mutex<Mirror>>;
static MIRROR_SET: LazyLock<std::sync::Mutex<HashMap<String, SharedMirror>>> =
    LazyLock::new(Default::default);

/// The mirror of one remote branch, created on first use. The least recently created
/// mirror leaves the set when it is full; a read in flight keeps its own until it ends.
async fn mirror(remote: &str, branch: &str) -> AppResult<SharedMirror> {
    let key = format!("{remote}\n{branch}");
    let existing = MIRROR_SET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned();
    if let Some(existing) = existing
        && existing.lock().await.created.elapsed() < MIRROR_LIFETIME
    {
        return Ok(existing);
    }
    let created = Arc::new(tokio::sync::Mutex::new(
        Mirror::create(remote, branch).await?,
    ));
    let mut set = MIRROR_SET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if set.len() >= MIRRORS && !set.contains_key(&key) {
        let oldest = set
            .iter()
            .filter_map(|(key, mirror)| Some((key.clone(), mirror.try_lock().ok()?.created)))
            .min_by_key(|(_, created)| *created)
            .map(|(key, _)| key);
        if let Some(oldest) = oldest {
            set.remove(&oldest);
        }
    }
    set.insert(key, created.clone());
    Ok(created)
}

/// Read the branch at its fetched commit. Calls within `MIRROR_FRESH` share one fetch, where
/// each call used to fetch the whole repository again and failed whenever that fetch did.
/// The fetch brings the branch's folders only; a read downloads its one file, and a content
/// search reads the branch's files from `Contents`.
async fn inspect(
    started: Instant,
    remote: &str,
    authorization: &str,
    branch: &str,
    request: Request<'_>,
    disk_limit: u64,
) -> AppResult<(String, Value)> {
    let mirror = mirror(remote, branch).await?;
    // The lock covers the fetch and the read, so a read never sees a half-written fetch.
    let mut mirror = mirror.lock().await;
    remove_stale_locks(mirror.directory.path());
    let refspec = format!("+refs/heads/{branch}:{TREE_REF}");
    let folders = [
        "fetch",
        "--no-tags",
        "--depth=1",
        "--no-recurse-submodules",
        "--filter=blob:none",
        "--quiet",
        "origin",
        &refspec,
    ];
    let directory = mirror.directory.path().to_owned();
    let usable = mirror
        .fetched
        .is_some_and(|at| at.elapsed() < MIRROR_USABLE);
    // A remote that stopped answering within `MIRROR_FRESH` is not waited for again.
    if !(usable && mirror.stalled.is_some_and(|at| at.elapsed() < MIRROR_FRESH)) {
        // Only a fetch with a last fetch to answer from gives up early.
        let limit = if usable { FETCH_LIMIT } else { BUDGET };
        let fetched = git(&directory, Some(authorization), &folders, false);
        let began = Instant::now();
        refresh(&mut mirror, bounded(fetched, limit)).await?;
        mirror.stalled = (began.elapsed() >= limit).then_some(began);
    }
    if let Request::Search(search) = &request
        && search.mode != Mode::Paths
    {
        let commit = head(&directory).await?;
        let contents = mirror.contents.clone();
        drop(mirror);
        let deadline = started + BUDGET;
        return search_contents(
            &contents,
            authorization,
            &commit,
            deadline,
            disk_limit,
            request,
        )
        .await;
    }
    read_tree(&directory, Some(authorization), TREE_REF, request).await
}

/// A fetch that gives up after `limit`, so `refresh` can answer from the last fetch.
async fn bounded(
    fetch: impl Future<Output = AppResult<(Vec<u8>, bool)>>,
    limit: Duration,
) -> AppResult<()> {
    tokio::time::timeout(limit, fetch)
        .await
        .map_err(|_| timed_out())?
        .map(drop)
}

fn timed_out() -> AppError {
    AppError::Unavailable(
        "Studio could not read the connected repository in time. Try again in a minute.".into(),
    )
}

/// Remove what a killed git left in the mirror. Every git that takes a lock here runs under
/// the mirror's lock, so a lock file found here is stale. Git writes a ref or `shallow` to its
/// lock and renames it into place, so removing the lock keeps the last complete state. A
/// temporary pack is unfinished; a lazy fetch that outlived its killed parent owns only one.
fn remove_stale_locks(repo: &Path) {
    fn remove(directory: &Path, recurse: bool, stale: fn(&str) -> bool) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
            if path.is_dir() {
                if recurse {
                    remove(&path, recurse, stale);
                }
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(stale)
            {
                tracing::warn!("removing {} that a stopped git left", path.display());
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    let lock = |name: &str| name.ends_with(".lock");
    remove(repo, false, lock);
    remove(&repo.join("refs"), true, lock);
    remove(&repo.join("objects/pack"), false, |name| {
        name.starts_with("tmp_")
    });
}

async fn head(repo: &Path) -> AppResult<String> {
    let (commit, _) = git(repo, None, &["rev-parse", "--verify", TREE_REF], false).await?;
    let commit = String::from_utf8(commit).map_err(|_| unavailable())?;
    Ok(commit.trim().to_owned())
}

/// Bytes of the files under `path`.
fn dir_size(path: &Path) -> u64 {
    std::fs::read_dir(path).map_or(0, |entries| {
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                Some(if metadata.is_dir() {
                    dir_size(&entry.path())
                } else {
                    metadata.len()
                })
            })
            .sum()
    })
}

/// Run `fetch` unless the mirror was fetched within `MIRROR_FRESH`. A failed fetch is not
/// an error while the last fetched commit is younger than `MIRROR_USABLE`.
async fn refresh(mirror: &mut Mirror, fetch: impl Future<Output = AppResult<()>>) -> AppResult<()> {
    if mirror.fetched.is_some_and(|at| at.elapsed() < MIRROR_FRESH) {
        return Ok(());
    }
    match fetch.await {
        Ok(()) => mirror.fetched = Some(Instant::now()),
        Err(error)
            if mirror
                .fetched
                .is_some_and(|at| at.elapsed() < MIRROR_USABLE) =>
        {
            tracing::warn!(%error, "answering repository research from the last fetched commit");
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Answer from the commit at `reference`. Only a read is given `authorization`: it downloads
/// the one file it opens when the mirror holds the folders alone.
async fn read_tree(
    repo: &Path,
    authorization: Option<&str>,
    reference: &str,
    request: Request<'_>,
) -> AppResult<(String, Value)> {
    let (commit, _) = git(repo, None, &["rev-parse", "--verify", reference], false).await?;
    let commit = String::from_utf8(commit).map_err(|_| unavailable())?;
    let commit = commit.trim();
    let result = match request {
        Request::Read(path, window) => {
            let (entries, _) =
                git(repo, None, &["ls-tree", "-z", commit, "--", path], false).await?;
            let object = file_object(&entries, path).ok_or(AppError::NotFound)?;
            read_blob(repo, authorization, &object, path, window).await?
        }
        Request::Search(search) if search.mode == Mode::Paths => {
            // The folders name every file, so a listing downloads no file contents.
            let (empty, _) =
                git(repo, None, &["hash-object", "-t", "tree", "--stdin"], false).await?;
            let empty = String::from_utf8(empty).map_err(|_| unavailable())?;
            let mut args = vec![
                "diff-tree",
                "-r",
                "--name-only",
                "-z",
                empty.trim(),
                commit,
                "--",
            ];
            // Git matches the name, so the output cap counts matching files, not all files.
            let folder = search.within.as_deref().and_then(|within| {
                let folder = within.strip_prefix(":(glob)")?.trim_end_matches('/');
                (!folder.contains(['*', '?', '[', '\\'])).then_some(folder)
            });
            // A name that the folder itself matches, or that crosses into it, leaves its
            // whole tree to the name filter below.
            let lowered = search.query.to_lowercase();
            let named_in_git = match (&search.within, folder) {
                (None, _) => true,
                (Some(_), Some(folder)) => {
                    !lowered.contains('/') && !folder.to_lowercase().contains(&lowered)
                }
                (Some(_), None) => false,
            };
            let named = (!search.query.is_empty() && named_in_git).then(|| {
                // Each letter matches either case, as the name filter below does.
                let query: String = search
                    .query
                    .chars()
                    .map(|letter| match letter {
                        '\\' | '*' | '?' | '[' => format!("\\{letter}"),
                        _ => {
                            let (mut lower, mut upper) =
                                (letter.to_lowercase(), letter.to_uppercase());
                            match (lower.next(), lower.next(), upper.next(), upper.next()) {
                                (Some(lower), None, Some(upper), None) if lower != upper => {
                                    // A glob compares bytes, so a class cannot hold a letter of
                                    // several bytes; the name filter below checks it.
                                    if letter.is_ascii() {
                                        format!("[{lower}{upper}]")
                                    } else {
                                        "*".to_owned()
                                    }
                                }
                                _ => letter.to_string(),
                            }
                        }
                    })
                    .collect();
                let base = folder.map_or("**".to_owned(), |folder| format!("{folder}/**"));
                [
                    format!(":(glob){base}/*{query}*"),
                    format!(":(glob){base}/*{query}*/**"),
                ]
            });
            match &named {
                Some(named) => args.extend(named.iter().map(String::as_str)),
                None => args.extend(search.within.as_deref()),
            }
            let (output, truncated) = git(repo, None, &args, false).await?;
            let named = search.query.to_lowercase();
            let (files, more) = matched_paths(&output, commit, Some(&named), search.limit);
            json!({"files": files, "truncated": truncated || more})
        }
        Request::Search(search) => {
            let lines = search.mode == Mode::Lines;
            let mut args = vec![
                "grep",
                "--null",
                "--no-textconv",
                "--no-recurse-submodules",
                "-I",
            ];
            args.push(if lines {
                "--line-number"
            } else {
                "--files-with-matches"
            });
            args.push(if search.regex {
                "--extended-regexp"
            } else {
                "--fixed-strings"
            });
            args.extend(["-e", search.query, commit, "--"]);
            if let Some(within) = &search.within {
                args.push(within);
            }
            let (output, truncated) = git(repo, None, &args, true).await?;
            if lines {
                let (matches, more) = search_matches(&output, commit, search.limit);
                json!({"results": matches, "truncated": truncated || more})
            } else {
                let (files, more) = matched_paths(&output, commit, None, search.limit);
                json!({"files": files, "truncated": truncated || more})
            }
        }
    };
    Ok((commit.to_owned(), result))
}

/// NUL separators keep the filename and line number unambiguous even when a
/// filename contains punctuation or newlines.
fn search_matches(mut input: &[u8], commit: &str, limit: usize) -> (Vec<Value>, bool) {
    let mut matches = Vec::new();
    let prefix = format!("{commit}:");
    while !input.is_empty() {
        if matches.len() == limit {
            return (matches, true);
        }
        let Some((path, line_and_text)) = split_byte(input, 0) else {
            return (matches, true);
        };
        let Some((line, text_and_rest)) = split_byte(line_and_text, 0) else {
            return (matches, true);
        };
        let Some((text, rest)) = split_byte(text_and_rest, b'\n') else {
            return (matches, true);
        };
        input = rest;
        let path = path.strip_prefix(prefix.as_bytes()).unwrap_or(path);
        if let (Ok(path), Some(line), Ok(text)) = (
            std::str::from_utf8(path),
            std::str::from_utf8(line)
                .ok()
                .and_then(|line| line.parse::<u64>().ok()),
            std::str::from_utf8(text),
        ) {
            matches.push(json!({
                "path": path,
                "line": line,
                "excerpt": text.chars().take(EXCERPT_CHARS).collect::<String>(),
            }));
        }
    }
    (matches, false)
}

/// Paths from `git grep --files-with-matches --null` or `git diff-tree -z`, optionally only those whose name
/// contains `named` (lower case), up to `limit`.
fn matched_paths(
    input: &[u8],
    commit: &str,
    named: Option<&str>,
    limit: usize,
) -> (Vec<String>, bool) {
    let prefix = format!("{commit}:");
    let mut paths = Vec::new();
    for path in input
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = path.strip_prefix(prefix.as_bytes()).unwrap_or(path);
        let Ok(path) = std::str::from_utf8(path) else {
            continue;
        };
        if named.is_some_and(|named| !path.to_lowercase().contains(named)) {
            continue;
        }
        if paths.len() == limit {
            return (paths, true);
        }
        paths.push(path.to_owned());
    }
    (paths, false)
}

/// The object of the file at `path`, from `git ls-tree -z` output, when `path` names a file.
fn file_object(entries: &[u8], path: &str) -> Option<String> {
    entries.split(|byte| *byte == 0).find_map(|entry| {
        let (meta, named) = std::str::from_utf8(entry).ok()?.split_once('\t')?;
        let mut meta = meta.split(' ').skip(1);
        (named == path && meta.next() == Some("blob")).then(|| meta.next().map(str::to_owned))?
    })
}

fn split_byte(input: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    let index = input.iter().position(|byte| *byte == separator)?;
    Some((&input[..index], &input[index + 1..]))
}

/// The log line for a failed git subcommand: its name, exit status and redacted stderr.
/// Callers never see it; the answer stays "Studio could not read the connected repository."
fn failure_note(
    subcommand: Option<&str>,
    status: &std::process::ExitStatus,
    stderr: &[u8],
    authorization: Option<&str>,
) -> String {
    format!(
        "git {} failed ({status}): {}",
        subcommand.unwrap_or("?"),
        redact_stderr(&String::from_utf8_lossy(stderr), authorization)
    )
}

/// Remove anything in git's stderr that could hold a credential, then cap its length.
fn redact_stderr(stderr: &str, authorization: Option<&str>) -> String {
    static USERINFO: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)[^\s/@]*@").expect("valid regex")
    });
    static SECRET_LINE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)(authorization|bearer|basic|token|password|secret)[^\n]*")
            .expect("valid regex")
    });
    let mut text = stderr.to_owned();
    for secret in authorization.into_iter().flat_map(|value| {
        let token = value.rsplit(' ').next().unwrap_or(value);
        [value, token]
    }) {
        if secret.len() >= 4 {
            text = text.replace(secret, "[redacted]");
        }
    }
    let text = USERINFO.replace_all(&text, "${1}[redacted]@");
    let text = SECRET_LINE.replace_all(&text, "${1} [redacted]");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(MAX_STDERR_LOG) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

/// Whether a failed `git grep` stderr reports a bad regular expression rather than an I/O fault.
fn invalid_regex(stderr: &[u8]) -> bool {
    let stderr = String::from_utf8_lossy(stderr).to_lowercase();
    [
        "fatal: -e option,",
        "fatal: command line,",
        "invalid regular expression",
    ]
    .iter()
    .any(|sign| stderr.contains(sign))
}

/// Whether a failed fetch's stderr says the remote refused it, rather than failed to answer.
fn refused(stderr: &[u8]) -> bool {
    let stderr = String::from_utf8_lossy(stderr).to_lowercase();
    [
        "error: 401",
        "error: 403",
        "error: 404",
        "authentication failed",
        "repository not found",
        "could not read username",
    ]
    .iter()
    .any(|sign| stderr.contains(sign))
}

/// A running git command's stderr. Dropped before git exits, it logs that git was stopped
/// and what git had said: the call ran out of time, hit a limit or was dropped, and
/// `kill_on_drop` killed git.
struct Running {
    subcommand: String,
    started: Instant,
    authorization: Option<String>,
    stderr: Option<tokio::task::JoinHandle<Vec<u8>>>,
}

impl Running {
    /// What git wrote to stderr; call it after git exits.
    async fn stderr(&mut self) -> Vec<u8> {
        match self.stderr.take() {
            Some(task) => tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(task) = self.stderr.take() else {
            return;
        };
        let (subcommand, authorization) = (self.subcommand.clone(), self.authorization.take());
        let elapsed = self.started.elapsed();
        tokio::spawn(async move {
            let stderr = tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            tracing::warn!(
                "git {subcommand} stopped after {} ms: {}",
                elapsed.as_millis(),
                redact_stderr(&String::from_utf8_lossy(&stderr), authorization.as_deref())
            );
        });
    }
}

/// A child running in its own process group so dropping the future kills helper
/// grandchildren (`git-remote-https`, `fetch-pack`) before the child is reaped.
struct ChildGroup {
    child: tokio::process::Child,
    #[cfg(unix)]
    pgid: Option<u32>,
    exited: bool,
}

impl ChildGroup {
    fn spawn(command: &mut tokio::process::Command) -> std::io::Result<Self> {
        #[cfg(unix)]
        command.process_group(0);
        command.kill_on_drop(true);
        let child = command.spawn()?;
        #[cfg(unix)]
        let pgid = child.id();
        Ok(Self {
            child,
            #[cfg(unix)]
            pgid,
            exited: false,
        })
    }

    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await?;
        self.exited = true;
        Ok(status)
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        if self.exited {
            return;
        }
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.and_then(|id| libc::pid_t::try_from(id).ok()) {
            // The child leads its own group, so this also stops helper grandchildren
            // before the child is reaped and PID reuse is possible.
            #[allow(unsafe_code)]
            // SAFETY: killpg only sends a signal; it reads and writes no memory.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }
}

/// Run git in `repo`. Only a command given `authorization` may reach the remote, so a command
/// without it never downloads a file the mirror lacks.
async fn git(
    repo: &Path,
    authorization: Option<&str>,
    args: &[&str],
    allow_no_matches: bool,
) -> AppResult<(Vec<u8>, bool)> {
    let mut command = hardened(repo, authorization);
    if authorization.is_none() {
        command.env("GIT_NO_LAZY_FETCH", "1");
    }
    command
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group =
        ChildGroup::spawn(&mut command).map_err(|err| AppError::Internal(err.into()))?;
    let mut running = Running {
        subcommand: args.first().copied().unwrap_or("?").to_owned(),
        started: Instant::now(),
        authorization: authorization.map(str::to_owned),
        stderr: group.child.stderr.take().map(|mut pipe| {
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let _ = (&mut pipe)
                    .take(MAX_STDERR_READ as u64)
                    .read_to_end(&mut bytes)
                    .await;
                // Keep draining so git never blocks on a full pipe.
                let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
                bytes
            })
        }),
    };
    let mut bytes = Vec::new();
    group
        .child
        .stdout
        .take()
        .ok_or_else(unavailable)?
        .take(MAX_OUTPUT as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    if bytes.len() > MAX_OUTPUT {
        // Enough output: git is stopped on purpose, which is not worth a log line.
        running.stderr = None;
        bytes.truncate(MAX_OUTPUT);
        return Ok((bytes, true));
    }
    let status = group
        .wait()
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    let stderr = running.stderr().await;
    if status.success() || (allow_no_matches && status.code() == Some(1)) {
        return Ok((bytes, false));
    }
    if args.first() == Some(&"grep") && invalid_regex(&stderr) {
        return Err(AppError::Invalid(
            "Search pattern is not a POSIX extended regular expression. PCRE syntax like (?:...) or (?i) is unsupported; fix the pattern or set regex to false.".into(),
        ));
    }
    tracing::warn!(
        "{}",
        failure_note(args.first().copied(), &status, &stderr, authorization)
    );
    let refusal = args.first() == Some(&"fetch") && refused(&stderr);
    Err(AppError::Unavailable(
        if refusal { REFUSED } else { COULD_NOT_READ }.into(),
    ))
}

/// Stream a Git blob into a bounded UTF-8 line window without buffering the full file in RAM.
async fn read_blob(
    repo: &Path,
    authorization: Option<&str>,
    object: &str,
    path: &str,
    window: (usize, usize),
) -> AppResult<Value> {
    let args = ["cat-file", "blob", object];
    let mut command = hardened(repo, authorization);
    if authorization.is_none() {
        command.env("GIT_NO_LAZY_FETCH", "1");
    }
    command
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group =
        ChildGroup::spawn(&mut command).map_err(|err| AppError::Internal(err.into()))?;
    let mut running = Running {
        subcommand: "cat-file".to_owned(),
        started: Instant::now(),
        authorization: authorization.map(str::to_owned),
        stderr: group.child.stderr.take().map(|mut pipe| {
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let _ = (&mut pipe)
                    .take(MAX_STDERR_READ as u64)
                    .read_to_end(&mut bytes)
                    .await;
                // Keep draining so git never blocks on a full pipe.
                let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
                bytes
            })
        }),
    };
    let mut stdout = group.child.stdout.take().ok_or_else(unavailable)?;
    let mut reader = WindowedUtf8Reader::new(window, MAX_READ_FILE_BYTES, MAX_READ_SLICE_BYTES);
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = stdout
            .read(&mut buf)
            .await
            .map_err(|err| AppError::Internal(err.into()))?;
        if n == 0 {
            break;
        }
        if let Err(err) = reader.push(&buf[..n]) {
            // Expected client-facing 400 (binary, non-UTF-8, or >16 MiB): stop git quietly.
            running.stderr = None;
            return Err(err);
        }
    }
    let status = group
        .wait()
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    let stderr = running.stderr().await;
    if !status.success() {
        tracing::warn!(
            "{}",
            failure_note(Some("cat-file"), &status, &stderr, authorization)
        );
        return Err(AppError::Unavailable(COULD_NOT_READ.into()));
    }
    reader.finish(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_exact_git_content_and_cites_matching_paths() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path();
        git(repo, None, &["init", "--quiet"], false).await?;
        std::fs::write(repo.join("a:b"), "  needle\nneedle\n")?;
        git(repo, None, &["add", "--", "a:b"], false).await?;
        git(repo, None, &["commit", "--quiet", "-m", "fixture"], false).await?;
        std::fs::write(repo.join("a:b"), "uncommitted")?;

        let whole = (1, 200);
        let (commit, read) = read_tree(repo, None, "HEAD", Request::Read("a:b", whole)).await?;
        assert_eq!(read["content"], "  needle\nneedle");
        assert_eq!(read["totalLines"], 2);
        assert_eq!(read["truncated"], false);
        assert!(matches!(commit.len(), 40 | 64));
        let (_, second) = read_tree(repo, None, "HEAD", Request::Read("a:b", (2, 1))).await?;
        assert_eq!(second["content"], "needle");
        assert_eq!(
            (&second["startLine"], &second["endLine"]),
            (&json!(2), &json!(2))
        );
        assert_eq!(second["version"], read["version"]);
        let search = |args: Value| async move {
            let search = Search::parse(&args)?;
            read_tree(repo, None, "HEAD", Request::Search(search)).await
        };
        let (searched, results) = search(json!({"query":"needle","limit":1})).await?;
        assert_eq!(searched, commit);
        assert_eq!(
            results["results"],
            json!([{"path":"a:b","line":1,"excerpt":"  needle"}])
        );
        assert_eq!(results["truncated"], true);
        let (_, no_matches) = search(json!({"query":"uncommitted","limit":1})).await?;
        assert_eq!(no_matches, json!({"results":[],"truncated":false}));
        Ok(())
    }

    /// The agent finds files by name, files by content, and lines by pattern within a
    /// directory, then reads the lines it needs: it never has to read a whole file to look.
    #[tokio::test]
    async fn searches_by_path_pattern_and_file_without_reading_files() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path();
        git(repo, None, &["init", "--quiet"], false).await?;
        for (path, content) in [
            (
                "apps/studio/decisions.rs",
                "pub fn receipts() {}\nfn summary() {}\n",
            ),
            ("apps/studio/graph.rs", "fn receipts_of() {}\n"),
            ("apps/agent/Decision_Items.md", "receipts are listed here\n"),
            ("docs/empty.md", "\n"),
        ] {
            let file = repo.join(path);
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(file, content)?;
        }
        git(repo, None, &["add", "--all"], false).await?;
        git(repo, None, &["commit", "--quiet", "-m", "fixture"], false).await?;
        let search = |args: Value| async move {
            let search = Search::parse(&args)?;
            read_tree(repo, None, "HEAD", Request::Search(search))
                .await
                .map(|(_, result)| result)
        };

        let files = search(json!({"query":"receipts","mode":"files"})).await?;
        assert_eq!(
            files,
            json!({"files":["apps/agent/Decision_Items.md","apps/studio/decisions.rs","apps/studio/graph.rs"],"truncated":false})
        );
        let within =
            search(json!({"query":"receipts","mode":"files","path":"apps/studio"})).await?;
        assert_eq!(
            within["files"],
            json!(["apps/studio/decisions.rs", "apps/studio/graph.rs"])
        );
        let globbed = search(json!({"query":"receipts","path":"**/*.rs","limit":1})).await?;
        assert_eq!(globbed["results"][0]["path"], "apps/studio/decisions.rs");
        assert_eq!(globbed["truncated"], true);
        let pattern = search(json!({"query":"fn (summary|receipts_of)\\(","regex":true})).await?;
        assert_eq!(
            pattern["results"],
            json!([
                {"path":"apps/studio/decisions.rs","line":2,"excerpt":"fn summary() {}"},
                {"path":"apps/studio/graph.rs","line":1,"excerpt":"fn receipts_of() {}"}
            ])
        );
        // A literal search does not read the query as a pattern.
        let literal = search(json!({"query":"fn (summary|receipts_of)\\("})).await?;
        assert_eq!(literal["results"], json!([]));

        let named = search(json!({"query":"decision","mode":"paths"})).await?;
        assert_eq!(
            named["files"],
            json!(["apps/agent/Decision_Items.md", "apps/studio/decisions.rs"])
        );
        let listed = search(json!({"mode":"paths","path":"apps/studio/*.rs"})).await?;
        assert_eq!(
            listed["files"],
            json!(["apps/studio/decisions.rs", "apps/studio/graph.rs"])
        );
        let capped = search(json!({"mode":"paths","limit":1})).await?;
        assert_eq!(capped["files"].as_array().unwrap().len(), 1);
        assert_eq!(capped["truncated"], true);

        // Limits out of range are brought into range; pathspec options are not accepted.
        assert_eq!(Search::parse(&json!({"query":"x","limit":40}))?.limit, 40);
        assert_eq!(Search::parse(&json!({"query":"x","limit":4000}))?.limit, 50);
        assert_eq!(Search::parse(&json!({"query":"x","limit":0}))?.limit, 1);
        assert_eq!(
            Search::parse(&json!({"mode":"files","query":"x","limit":4000}))?.limit,
            200
        );
        for refused in [
            json!({"query":"x","path":":(exclude)apps"}),
            json!({"query":"x","mode":"everything"}),
            json!({"mode":"files"}),
        ] {
            assert!(Search::parse(&refused).is_err(), "{refused}");
        }
        // A text search without a query has a code; a listing takes an empty one.
        for missing in [json!({}), json!({"query":""}), json!({"mode":"lines"})] {
            assert!(
                matches!(
                    Search::parse(&missing),
                    Err(AppError::InvalidCode {
                        code: "search_query_missing",
                        ..
                    })
                ),
                "{missing}"
            );
        }
        assert!(Search::parse(&json!({"query":"","mode":"paths"})).is_ok());
        assert!(Search::parse(&json!({"query":"","path":"apps"})).is_ok());
        Ok(())
    }

    /// Issue #5: a failing git command hid its cause because stderr went to null.
    #[test]
    fn failed_git_note_names_the_subcommand_and_redacts_credentials() {
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw(128 << 8);
        let stderr = b"fatal: unable to access 'https://x-access-token:ghs_SECRET123@example.com/o/r.git/': \
            The requested URL returned error: 403\nAuthorization: Basic QUJDREVGRw==\n";
        let note = failure_note(Some("fetch"), &status, stderr, Some("Bearer tok_abcdef"));
        assert!(note.starts_with("git fetch failed"), "{note}");
        assert!(note.contains("exit status: 128"), "{note}");
        assert!(note.contains("returned error: 403"), "{note}");
        for leaked in [
            "ghs_SECRET123",
            "x-access-token",
            "QUJDREVGRw",
            "tok_abcdef",
        ] {
            assert!(!note.contains(leaked), "{leaked} leaked: {note}");
        }
        let long = redact_stderr(&"e".repeat(5000), None);
        assert!(long.len() <= MAX_STDERR_LOG + 3);
    }

    #[tokio::test]
    async fn a_failing_git_command_still_answers_without_stderr() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let error = git(
            directory.path(),
            None,
            &["rev-parse", "--verify", "nope"],
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AppError::Unavailable(message)
            if message == "Studio could not read the connected repository."));
        Ok(())
    }

    /// Foundry, 2026-11-10: every research call fetched the repository again, and seven of
    /// a Chief ask's 22 calls failed when a fetch did.
    #[tokio::test]
    async fn reads_share_one_fetch_and_survive_an_unreachable_remote() -> anyhow::Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let fetches = AtomicUsize::new(0);
        let fetch = |reachable: bool| {
            let fetches = &fetches;
            async move {
                fetches.fetch_add(1, Ordering::SeqCst);
                if reachable {
                    Ok(())
                } else {
                    Err(AppError::Unavailable("remote unreachable".into()))
                }
            }
        };
        let mut mirror = Mirror::create("https://example.invalid/a.git", "main").await?;
        // Nothing fetched yet: an unreachable remote is an error.
        assert!(refresh(&mut mirror, fetch(false)).await.is_err());
        refresh(&mut mirror, fetch(true)).await?;
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
        // Calls in the same burst do not fetch again.
        for _ in 0..5 {
            refresh(&mut mirror, fetch(false)).await?;
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
        // After the fresh window a call fetches; a failed fetch answers from the last commit.
        let last = Instant::now() - MIRROR_FRESH;
        mirror.fetched = Some(last);
        refresh(&mut mirror, fetch(false)).await?;
        assert_eq!(fetches.load(Ordering::SeqCst), 3);
        assert_eq!(mirror.fetched, Some(last));
        refresh(&mut mirror, fetch(true)).await?;
        assert!(mirror.fetched.is_some_and(|at| at > last));
        // A commit too old to stand for the branch does not answer.
        mirror.fetched = Some(Instant::now() - MIRROR_USABLE);
        assert!(refresh(&mut mirror, fetch(false)).await.is_err());

        // One mirror serves a remote branch; another branch has its own.
        let main = super::mirror("https://example.invalid/a.git", "main").await?;
        let again = super::mirror("https://example.invalid/a.git", "main").await?;
        let other = super::mirror("https://example.invalid/a.git", "next").await?;
        assert!(Arc::ptr_eq(&main, &again) && !Arc::ptr_eq(&main, &other));
        Ok(())
    }

    /// Serves `root/repo` over the git protocol with partial fetches allowed, as GitHub and
    /// Our Git do over HTTPS. Returns its address and the daemon, which stops when dropped.
    /// The port is free when it is chosen, but another test can take it before the daemon does.
    /// The daemon then ends, and the next one gets another port.
    async fn serve(root: &Path) -> anyhow::Result<(String, tokio::process::Child)> {
        // The daemon itself, not the `git daemon` wrapper, so dropping it stops serving.
        let exec_path = std::process::Command::new("git")
            .arg("--exec-path")
            .output()?
            .stdout;
        let program = Path::new(String::from_utf8(exec_path)?.trim()).join("git-daemon");
        let mut said = String::new();
        let started = tokio::time::timeout(Duration::from_secs(5), async {
            for _ in 0..10 {
                let port = std::net::TcpListener::bind("127.0.0.1:0")?
                    .local_addr()?
                    .port();
                if let Some(daemon) = start_daemon(&program, root, port, &mut said).await? {
                    return anyhow::Ok(Some((format!("git://127.0.0.1:{port}/repo"), daemon)));
                }
            }
            Ok(None)
        })
        .await;
        match started {
            Ok(served) => {
                served?.ok_or_else(|| anyhow::anyhow!("git daemon ended on every port:\n{said}"))
            }
            Err(_) => anyhow::bail!("git daemon was not ready within 5 seconds:\n{said}"),
        }
    }

    /// A git daemon that listens on `port`, or none when it ended. `said` keeps its output.
    async fn start_daemon(
        program: &Path,
        root: &Path,
        port: u16,
        said: &mut String,
    ) -> anyhow::Result<Option<tokio::process::Child>> {
        use tokio::io::{AsyncBufReadExt, BufReader};
        said.push_str(&format!("port {port}\n"));
        let mut daemon = tokio::process::Command::new(program)
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "uploadpack.allowFilter")
            .env("GIT_CONFIG_VALUE_0", "true")
            .env("GIT_CONFIG_KEY_1", "uploadpack.allowAnySHA1InWant")
            .env("GIT_CONFIG_VALUE_1", "true")
            .args(["--verbose", "--reuseaddr", "--export-all"])
            .arg("--listen=127.0.0.1")
            .arg(format!("--port={port}"))
            .arg(format!("--base-path={}", root.display()))
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let output = daemon.stderr.take().ok_or_else(unavailable)?;
        let mut lines = BufReader::new(output).lines();
        while let Some(line) = lines.next_line().await? {
            // Said once it listens. Asking the port instead could reach another test's server.
            if line.ends_with("Ready to rumble") {
                // Keep reading, so the daemon never blocks on a full pipe.
                tokio::spawn(async move {
                    while let Ok(Some(line)) = lines.next_line().await {
                        eprintln!("git daemon: {line}");
                    }
                });
                return Ok(Some(daemon));
            }
            said.push_str(&format!("{line}\n"));
        }
        said.push_str(&format!("{}\n", daemon.wait().await?));
        Ok(None)
    }

    /// A repository with `files` small files in nested folders and one 2 MiB file.
    async fn source(root: &Path, files: usize) -> anyhow::Result<()> {
        let repo = root.join("repo");
        for index in 0..files {
            let file = repo.join(format!("src/{}/{}/file{index}.rs", index % 7, index % 3));
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(file, format!("fn item_{index}() {{}}\n"))?;
        }
        // Xorshift output, so the file does not compress in a pack.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let noise = (0..2 * 1024 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 56) as u8
            })
            .collect::<Vec<_>>();
        std::fs::write(repo.join("asset.bin"), noise)?;
        git(
            &repo,
            None,
            &["init", "--quiet", "--initial-branch=main"],
            false,
        )
        .await?;
        git(&repo, None, &["add", "--all"], false).await?;
        git(&repo, None, &["commit", "--quiet", "-m", "fixture"], false).await?;
        Ok(())
    }

    async fn ask(remote: &str, request: Request<'_>, limit: u64) -> AppResult<(String, Value)> {
        inspect(
            Instant::now(),
            remote,
            "Bearer none",
            "main",
            request,
            limit,
        )
        .await
    }

    async fn missing_files(remote: &str) -> anyhow::Result<usize> {
        let mirror = super::mirror(remote, "main").await?;
        let mirror = mirror.lock().await;
        let objects = ["rev-list", "--objects", "--missing=print", TREE_REF];
        let (listed, _) = git(mirror.directory.path(), None, &objects, false).await?;
        Ok(listed
            .split(|byte| *byte == b'\n')
            .filter(|line| line.starts_with(b"?"))
            .count())
    }

    /// A hosted Studio, 2026-11-26: a 163 MB branch could not be fetched in 30 seconds. Listing
    /// folders and reading a file now download no file but the one read, and a content
    /// search above its limit fails at once instead of downloading again.
    #[tokio::test]
    async fn lists_and_reads_a_large_repository_without_downloading_its_files() -> anyhow::Result<()>
    {
        let root = tempfile::tempdir()?;
        source(root.path(), 3000).await?;
        let (remote, _daemon) = serve(root.path()).await?;
        let (top, deep) = (
            json!({"mode":"paths","path":"*"}),
            json!({"mode":"paths","path":"src/4/1","limit":200}),
        );
        let (_, listed) = ask(&remote, Request::Search(Search::parse(&top)?), DISK_LIMIT).await?;
        assert_eq!(listed["files"], json!(["asset.bin"]));
        let (_, folder) = ask(&remote, Request::Search(Search::parse(&deep)?), DISK_LIMIT).await?;
        assert_eq!(folder["files"].as_array().unwrap().len(), 143);
        assert_eq!(missing_files(&remote).await?, 3001);

        let read = || Request::Read("src/4/1/file4.rs", (1, 10));
        let (_, first) = ask(&remote, read(), DISK_LIMIT).await?;
        let (_, again) = ask(&remote, read(), DISK_LIMIT).await?;
        assert_eq!(first["content"], "fn item_4() {}");
        assert_eq!(again["version"], first["version"]);
        assert_eq!(missing_files(&remote).await?, 3000);
        let folder_read = ask(&remote, Request::Read("src/4/1", (1, 10)), DISK_LIMIT).await;
        assert!(matches!(folder_read, Err(AppError::NotFound)));

        let needle = json!({"query":"item_2999"});
        for _ in 0..2 {
            let refused = ask(
                &remote,
                Request::Search(Search::parse(&needle)?),
                1024 * 1024,
            )
            .await;
            assert!(
                matches!(&refused, Err(AppError::Unavailable(message)) if message == TOO_LARGE),
                "{refused:?}"
            );
        }
        let (_, listed) = ask(&remote, Request::Search(Search::parse(&top)?), DISK_LIMIT).await?;
        assert_eq!(listed["files"], json!(["asset.bin"]));

        // A repository within the limit is searched by content as before.
        let root = tempfile::tempdir()?;
        source(root.path(), 30).await?;
        let (small, _daemon) = serve(root.path()).await?;
        let needle = json!({"query":"item_29"});
        let (_, found) = ask(&small, Request::Search(Search::parse(&needle)?), DISK_LIMIT).await?;
        assert_eq!(found["results"][0]["path"], "src/1/2/file29.rs");
        Ok(())
    }

    /// A remote that hangs or refuses answers every call within `MIRROR_USABLE` from the last
    /// fetched commit: its folders, and the files read before the outage.
    #[tokio::test]
    async fn an_unreachable_remote_answers_every_call_from_the_last_fetch() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        source(root.path(), 20).await?;
        let (remote, daemon) = serve(root.path()).await?;
        let read = |path| ask(&remote, Request::Read(path, (1, 5)), DISK_LIMIT);
        read("src/1/1/file1.rs").await?;
        drop(daemon);
        let hang = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let silent = format!("git://{}/repo", hang.local_addr()?);
        let _held = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = hang.accept().await {
                held.push(socket);
            }
        });
        let refused = format!("git://127.0.0.1:{}/repo", root_port_closed()?);
        for (call, address) in [silent.as_str(), refused.as_str(), refused.as_str()]
            .into_iter()
            .enumerate()
        {
            {
                let mirror = super::mirror(&remote, "main").await?;
                let mut mirror = mirror.lock().await;
                mirror.fetched = Some(Instant::now() - MIRROR_FRESH);
                let url = ["config", "--", "remote.origin.url", address];
                git(mirror.directory.path(), None, &url, false).await?;
            }
            let started = Instant::now();
            assert_eq!(
                read("src/1/1/file1.rs").await?.1["content"],
                "fn item_1() {}"
            );
            assert!(started.elapsed() < BUDGET, "{:?}", started.elapsed());
            // After a remote stopped answering, calls do not wait for it again.
            if call > 0 {
                assert!(started.elapsed() < FETCH_LIMIT, "{:?}", started.elapsed());
            }
        }
        let unread = read("src/2/2/file2.rs").await;
        assert!(matches!(unread, Err(AppError::Unavailable(message)) if message == COULD_NOT_READ));
        Ok(())
    }

    /// A local port nothing listens on.
    fn root_port_closed() -> anyhow::Result<u16> {
        Ok(std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port())
    }

    /// Searching contents again after the branch moves downloads only the commits since.
    #[tokio::test]
    async fn content_searches_across_commits_keep_one_copy() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        source(root.path(), 20).await?;
        let (remote, _daemon) = serve(root.path()).await?;
        let needle = json!({"query":"item_19"});
        let repo = root.path().join("repo");
        let mut sizes = Vec::new();
        for round in 0..3 {
            if round > 0 {
                let message = format!("round {round}");
                git(
                    &repo,
                    None,
                    &["commit", "--quiet", "--allow-empty", "-m", &message],
                    false,
                )
                .await?;
                super::mirror(&remote, "main").await?.lock().await.fetched = None;
            }
            let (_, found) = ask(
                &remote,
                Request::Search(Search::parse(&needle)?),
                DISK_LIMIT,
            )
            .await?;
            assert_eq!(found["results"][0]["path"], "src/5/1/file19.rs");
            let contents = super::mirror(&remote, "main")
                .await?
                .lock()
                .await
                .contents
                .clone();
            let copy = contents.copy.read().await;
            sizes.push(dir_size(copy.as_ref().unwrap().path()));
        }
        assert!(
            sizes.iter().all(|size| *size < 3 * 1024 * 1024),
            "{sizes:?}"
        );
        Ok(())
    }

    /// A content search the call cannot wait for answers that it is still downloading, the
    /// download goes on without it, and a later search answers from the copy.
    #[tokio::test]
    async fn a_content_search_downloads_in_the_background() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        source(root.path(), 300).await?;
        let (remote, _daemon) = serve(root.path()).await?;
        let needle = json!({"query":"item_299"});
        let search = |started| {
            let request = Request::Search(Search::parse(&needle).unwrap());
            inspect(started, &remote, "Bearer none", "main", request, DISK_LIMIT)
        };
        // The call has no time left to wait for the download.
        let waiting = search(Instant::now() - BUDGET + GREP_RESERVE).await;
        assert!(
            matches!(&waiting, Err(AppError::Unavailable(message)) if message == STILL_DOWNLOADING),
            "{waiting:?}"
        );
        let read = ask(
            &remote,
            Request::Read("src/1/1/file1.rs", (1, 5)),
            DISK_LIMIT,
        )
        .await?;
        assert_eq!(read.1["content"], "fn item_1() {}");
        let contents = super::mirror(&remote, "main")
            .await?
            .lock()
            .await
            .contents
            .clone();
        let mut phase = contents.phase.subscribe();
        tokio::time::timeout(
            Duration::from_secs(20),
            phase.wait_for(|phase| matches!(phase, Phase::Ready(_))),
        )
        .await??;
        let (_, found) = search(Instant::now()).await?;
        assert_eq!(found["results"][0]["path"], "src/5/2/file299.rs");
        Ok(())
    }

    /// A download stopped any way leaves no copy behind, and the next search starts it again.
    #[tokio::test]
    async fn a_stopped_content_download_starts_again() -> anyhow::Result<()> {
        let hang = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let silent = format!("git://{}/repo", hang.local_addr()?);
        let _held = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = hang.accept().await {
                held.push(socket);
            }
        });
        let contents = Contents::create(&silent, "main");
        let task = contents.start("Bearer none", "abc", DISK_LIMIT).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(contents.phase(), Phase::Downloading);
        task.abort();
        let mut phase = contents.phase.subscribe();
        tokio::time::timeout(
            Duration::from_secs(5),
            phase.wait_for(|phase| *phase != Phase::Downloading),
        )
        .await??;
        assert_eq!(contents.phase(), Phase::Failed);
        assert!(contents.copy.read().await.is_none());
        contents.start("Bearer none", "abc", DISK_LIMIT);
        assert_eq!(contents.phase(), Phase::Downloading);
        Ok(())
    }

    /// Paths mode finds a name anywhere in a tree whose listing is far above the output cap.
    #[tokio::test]
    async fn finds_a_name_past_the_output_cap() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path();
        git(repo, None, &["init", "--quiet"], false).await?;
        for index in 0..4000 {
            let file = repo.join(format!(
                "a/{}/long_file_name_to_fill_the_listing_{index}.rs",
                index % 9
            ));
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(file, "x\n")?;
        }
        std::fs::create_dir_all(repo.join("zz/Wanted"))?;
        std::fs::write(repo.join("zz/Wanted/inner.rs"), "x\n")?;
        std::fs::write(repo.join("zz/last_WANTED.rs"), "x\n")?;
        std::fs::write(repo.join("zz/ÜBER.rs"), "x\n")?;
        std::fs::write(repo.join("zz/naïve.rs"), "x\n")?;
        git(repo, None, &["add", "--all"], false).await?;
        git(repo, None, &["commit", "--quiet", "-m", "fixture"], false).await?;
        let search = |args: Value| async move {
            let search = Search::parse(&args)?;
            read_tree(repo, None, "HEAD", Request::Search(search))
                .await
                .map(|(_, result)| result)
        };
        let all = search(json!({"mode":"paths","limit":200})).await?;
        assert_eq!(all["truncated"], true);
        let found = search(json!({"mode":"paths","query":"wanted"})).await?;
        assert_eq!(
            found,
            json!({"files":["zz/Wanted/inner.rs","zz/last_WANTED.rs"],"truncated":false})
        );
        let other_script = search(json!({"mode":"paths","query":"über"})).await?;
        assert_eq!(other_script["files"], json!(["zz/ÜBER.rs"]));
        let inside = search(json!({"mode":"paths","query":"NAÏV"})).await?;
        assert_eq!(inside["files"], json!(["zz/naïve.rs"]));
        let within = search(json!({"mode":"paths","query":"wanted","path":"zz/Wanted"})).await?;
        assert_eq!(within["files"], json!(["zz/Wanted/inner.rs"]));
        Ok(())
    }

    /// A hosted Studio, 2026-11-26: a fetch killed at the deadline left `shallow.lock` in the
    /// mirror, and every later fetch failed at once until Studio restarted.
    #[tokio::test]
    async fn a_stopped_download_does_not_poison_later_reads() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        source(root.path(), 50).await?;
        let (remote, _daemon) = serve(root.path()).await?;
        let read = || {
            ask(
                &remote,
                Request::Read("src/1/1/file1.rs", (1, 5)),
                DISK_LIMIT,
            )
        };
        // Calls dropped at any point, killing git wherever it was.
        for after in [0, 1, 2, 5, 10, 20, 40] {
            let _ = tokio::time::timeout(Duration::from_millis(after), read()).await;
        }
        assert_eq!(read().await?.1["content"], "fn item_1() {}");

        // What a killed fetch leaves, however git was killed: the next call removes it.
        {
            let mirror = super::mirror(&remote, "main").await?;
            let mut mirror = mirror.lock().await;
            mirror.fetched = None;
            let directory = mirror.directory.path();
            std::fs::write(directory.join("shallow.lock"), b"")?;
            std::fs::write(directory.join(format!("{TREE_REF}.lock")), b"")?;
            std::fs::write(directory.join("objects/pack/tmp_pack_x"), b"partial")?;
        }
        assert_eq!(read().await?.1["content"], "fn item_1() {}");
        let mirror = super::mirror(&remote, "main").await?;
        assert!(mirror.lock().await.fetched.is_some());

        // The same with the remote down: the copy is kept, so the file read before still answers.
        {
            let mut mirror = mirror.lock().await;
            mirror.fetched = Some(Instant::now() - MIRROR_FRESH);
            let directory = mirror.directory.path();
            std::fs::write(directory.join("shallow.lock"), b"")?;
            std::fs::write(directory.join("objects/pack/tmp_pack_y"), b"partial")?;
            let closed = format!("git://127.0.0.1:{}/repo", root_port_closed()?);
            git(
                directory,
                None,
                &["config", "--", "remote.origin.url", &closed],
                false,
            )
            .await?;
        }
        assert_eq!(read().await?.1["content"], "fn item_1() {}");
        Ok(())
    }

    /// A download short of room evicts the least recently used copy nobody searched lately.
    #[tokio::test]
    async fn room_is_made_from_idle_copies_only() -> anyhow::Result<()> {
        let ready = |used: Duration| async move {
            let contents = Contents::create("https://example.invalid/evict.git", "main");
            *contents.copy.write().await = Some(blank("https://example.invalid/evict.git").await?);
            contents.phase.send_replace(Phase::Ready("abc".into()));
            *contents.used.lock().unwrap() = Instant::now() - used;
            anyhow::Ok(contents)
        };
        let idle = ready(Duration::from_secs(3600)).await?;
        let recent = ready(Duration::ZERO).await?;
        let downloading = Contents::create("https://example.invalid/new.git", "main");
        assert!(downloading.evict_another(&Room::shared()));
        assert_eq!(idle.phase(), Phase::Missing);
        assert!(idle.copy.read().await.is_none());
        assert_eq!(recent.phase(), Phase::Ready("abc".into()));
        assert!(recent.copy.read().await.is_some());
        Ok(())
    }

    /// A folder `name` in `root` that holds one file of `len` bytes.
    fn copy_of(root: &Path, name: &str, len: usize) -> std::io::Result<std::path::PathBuf> {
        let directory = root.join(name);
        std::fs::create_dir(&directory)?;
        std::fs::write(directory.join("pack"), vec![0; len])?;
        Ok(directory)
    }

    /// The limit of one repository counts its own files only. Compared with the files of every
    /// repository, a small limit stopped a download because of its neighbours.
    #[tokio::test]
    async fn the_limit_of_one_repository_does_not_count_the_others() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        copy_of(root.path(), "other", 2 * 1024 * 1024)?;
        let own = copy_of(root.path(), "own", 0)?;
        let other = Contents::create("https://example.invalid/other.git", "main");
        other.phase.send_replace(Phase::Downloading);
        let contents = Contents::create("https://example.invalid/own.git", "main");
        let set = std::sync::Mutex::new(vec![Arc::downgrade(&other), Arc::downgrade(&contents)]);
        let room = Room {
            root: root.path(),
            limit: DISK_LIMIT,
            set: &set,
        };
        let watch = contents.watch(&own, 1024 * 1024, room);
        let stopped = tokio::time::timeout(Duration::from_secs(1), watch).await;
        assert!(stopped.is_err(), "the download goes on");
        Ok(())
    }

    /// A search is told to try again only while another repository's files take the room. With
    /// nothing but folder lists beside it, a repository gets the answer that it does not fit.
    #[tokio::test]
    async fn a_repository_without_room_waits_only_for_other_files() -> anyhow::Result<()> {
        const LIMIT: u64 = 100_000;
        let root = tempfile::tempdir()?;
        copy_of(root.path(), "folders", 60_000)?;
        let own = copy_of(root.path(), "own", 60_000)?;
        let other = Contents::create("https://example.invalid/other.git", "main");
        let contents = Contents::create("https://example.invalid/own.git", "main");
        let set = std::sync::Mutex::new(vec![Arc::downgrade(&other), Arc::downgrade(&contents)]);
        for (phase, waits) in [
            (Phase::Missing, false),
            (Phase::Failed, false),
            (Phase::TooLarge("abc".into()), false),
            // Being fetched at that moment, and searched a moment ago.
            (Phase::Downloading, true),
            (Phase::Ready("abc".into()), true),
        ] {
            other.phase.send_replace(phase.clone());
            let room = Room {
                root: root.path(),
                limit: LIMIT,
                set: &set,
            };
            let watch = contents.watch(&own, LIMIT, room);
            let stop = tokio::time::timeout(Duration::from_secs(20), watch).await?;
            match stop {
                Stop::Full => assert!(waits, "{phase:?}"),
                Stop::TooLarge => assert!(!waits, "{phase:?}"),
                Stop::Stalled => anyhow::bail!("stalled with {phase:?}"),
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn child_group_kills_grandchild_on_drop() -> anyhow::Result<()> {
        use tokio::io::{AsyncBufReadExt, BufReader};

        let mut command = tokio::process::Command::new("sh");
        command
            .args(["-c", "sleep 60 & echo $!; wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut group = ChildGroup::spawn(&mut command)?;
        let stdout = group.child.stdout.take().expect("piped stdout");
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).await?;
        let grandchild_pid: libc::pid_t = line.trim().parse()?;

        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(group);

        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            #[allow(unsafe_code)]
            // SAFETY: kill(..., 0) only probes whether the PID exists.
            let rc = unsafe { libc::kill(grandchild_pid, 0) };
            if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                #[allow(unsafe_code)]
                unsafe {
                    libc::kill(grandchild_pid, libc::SIGKILL);
                }
                anyhow::bail!("grandchild pid {grandchild_pid} still alive after ChildGroup drop");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn reads_large_utf8_source_files_by_line_window_and_rejects_binary_clearly()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path();
        git(repo, None, &["init", "--quiet"], false).await?;

        // Build a ~250 KiB Rust source file (well above the old 128 KiB MAX_OUTPUT cap).
        let large: String = (1..=6000)
            .map(|n| format!("pub fn handler_{n:04}() -> &'static str {{ \"line_{n:04}\" }}\n"))
            .collect();
        assert!(large.len() > 240 * 1024);
        let expected_version = super::super::version(large.as_bytes());
        std::fs::write(repo.join("worker.rs"), &large)?;
        std::fs::write(repo.join("blob.bin"), [0u8, 1, 2, 3, 255])?;
        git(repo, None, &["add", "--all"], false).await?;
        git(
            repo,
            None,
            &["commit", "--quiet", "-m", "large file fixture"],
            false,
        )
        .await?;

        let (_, head_slice) =
            read_tree(repo, None, "HEAD", Request::Read("worker.rs", (1, 50))).await?;
        assert_eq!(head_slice["startLine"], 1);
        assert_eq!(head_slice["endLine"], 50);
        assert_eq!(head_slice["totalLines"], 6000);
        assert_eq!(head_slice["truncated"], true);
        assert_eq!(head_slice["version"], expected_version);
        assert!(
            head_slice["content"]
                .as_str()
                .unwrap()
                .contains("handler_0001")
        );
        assert!(
            head_slice["content"]
                .as_str()
                .unwrap()
                .contains("handler_0050")
        );

        let (_, mid_slice) =
            read_tree(repo, None, "HEAD", Request::Read("worker.rs", (4500, 100))).await?;
        assert_eq!(mid_slice["startLine"], 4500);
        assert_eq!(mid_slice["endLine"], 4599);
        assert_eq!(mid_slice["totalLines"], 6000);
        assert_eq!(mid_slice["truncated"], true);
        assert_eq!(mid_slice["version"], expected_version);
        assert!(
            mid_slice["content"]
                .as_str()
                .unwrap()
                .contains("handler_4500")
        );
        assert!(
            mid_slice["content"]
                .as_str()
                .unwrap()
                .contains("handler_4599")
        );

        let (_, tail_slice) =
            read_tree(repo, None, "HEAD", Request::Read("worker.rs", (5995, 50))).await?;
        assert_eq!(tail_slice["startLine"], 5995);
        assert_eq!(tail_slice["endLine"], 6000);
        assert_eq!(tail_slice["truncated"], false);

        let bin_err = read_tree(repo, None, "HEAD", Request::Read("blob.bin", (1, 50)))
            .await
            .unwrap_err();
        assert!(
            matches!(&bin_err, AppError::Invalid(msg) if msg.contains("binary")),
            "{bin_err:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn search_accepts_long_queries_infers_paths_and_returns_actionable_errors()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path();
        git(repo, None, &["init", "--quiet"], false).await?;
        std::fs::create_dir_all(repo.join("apps/studio"))?;
        std::fs::write(
            repo.join("apps/studio/slack.rs"),
            "pub fn handle_slack_dm_ingress() {}\npub fn dispatch_chief_turn() {}\n",
        )?;
        git(repo, None, &["add", "--all"], false).await?;
        git(
            repo,
            None,
            &["commit", "--quiet", "-m", "search fixture"],
            false,
        )
        .await?;

        // Long (>256 bytes, <=1024 bytes) regex alternation succeeds instead of 400.
        let mut long_regex = String::from("(handle_slack_dm_ingress");
        for i in 0..20 {
            long_regex.push_str(&format!("|synthetic_symbol_name_{i:02}"));
        }
        long_regex.push(')');
        assert!(long_regex.len() > 300 && long_regex.len() < 1024);
        let args = json!({"query": long_regex, "regex": true});
        let parsed = Search::parse(&args)?;
        let (_, found) = read_tree(repo, None, "HEAD", Request::Search(parsed)).await?;
        assert_eq!(found["results"][0]["path"], "apps/studio/slack.rs");
        assert_eq!(found["results"][0]["line"], 1);

        // Trailing newline/CRLF is stripped cleanly.
        let args = json!({"query": "dispatch_chief_turn\r\n"});
        let parsed = Search::parse(&args)?;
        let (_, found) = read_tree(repo, None, "HEAD", Request::Search(parsed)).await?;
        assert_eq!(found["results"][0]["line"], 2);

        // Omitted mode + empty/missing query + path infers Mode::Paths.
        let args = json!({"path": "apps/studio"});
        let parsed = Search::parse(&args)?;
        assert_eq!(parsed.mode, Mode::Paths);
        let (_, listed) = read_tree(repo, None, "HEAD", Request::Search(parsed)).await?;
        assert_eq!(listed["files"], json!(["apps/studio/slack.rs"]));

        // Invalid POSIX ERE returns 400 Invalid with POSIX ERE guidance, NOT 503 Unavailable.
        let args = json!({"query": "(unclosed_group", "regex": true});
        let bad_regex = Search::parse(&args)?;
        let err = read_tree(repo, None, "HEAD", Request::Search(bad_regex))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Invalid(msg) if msg.contains("POSIX extended regular expression")),
            "{err:?}"
        );

        // Actionable 400s for >1024-byte query, non-string query, and missing query in files mode.
        let too_long = "a".repeat(MAX_SEARCH_QUERY_BYTES + 1);
        assert!(matches!(
            Search::parse(&json!({"query": too_long})),
            Err(AppError::Invalid(msg)) if msg.contains("1024 bytes")
        ));
        assert!(matches!(
            Search::parse(&json!({"query": 123})),
            Err(AppError::Invalid(msg)) if msg.contains("string")
        ));
        assert!(matches!(
            Search::parse(&json!({"mode": "files"})),
            Err(AppError::InvalidCode { message, .. }) if message.contains("`mode` to `paths`")
        ));
        assert!(matches!(
            Search::parse(&json!({"query": "line1\nline2"})),
            Err(AppError::Invalid(msg)) if msg.contains("one line")
        ));
        Ok(())
    }
}
