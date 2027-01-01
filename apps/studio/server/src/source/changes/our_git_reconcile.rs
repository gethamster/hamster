//! Keep delivery thread branches current with their base branch.
//!
//! The Git host refuses force-pushes on every branch, so Studio never rewrites a thread's
//! commits. When the base moves underneath a thread and the two don't conflict, Studio
//! merges the base into the thread branch with a deterministic commit and fast-forwards
//! the branch to it under a lease. A real conflict leaves the change held; once a member
//! has accepted the change, Studio asks its thread to resolve the conflict
//! (`team_work::base_conflict`) and returns the change for approval when the thread has.
use super::metadata;
use crate::{
    AppState,
    error::{AppError, AppResult},
    source::{
        RepositoryBinding,
        git::Checkout,
        landing::{self, Landing},
        submissions,
    },
    team_work::base_conflict::{self, Asked},
};
use chrono::DateTime;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// What bringing a thread up to date with its base would do.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::source::changes) enum Merge {
    /// The thread already contains the base.
    Current,
    /// The base already contains the thread.
    Merged,
    /// The deterministic commit that merges the base into the thread.
    Clean { commit: String, tree: String },
    /// The paths where the thread and the base conflict.
    Conflict(Vec<String>),
}

pub(in crate::source::changes) async fn is_ancestor(
    checkout: &Checkout,
    ancestor: &str,
    of: &str,
) -> AppResult<bool> {
    match checkout
        .exit(&["merge-base", "--is-ancestor", ancestor, of], None, None)
        .await?
    {
        (0, _) => Ok(true),
        (1, _) => Ok(false),
        _ => Err(unreadable()),
    }
}

fn unreadable() -> AppError {
    AppError::Unavailable("Our Git revision could not be read. Refresh to try again.".into())
}

/// Merge `base` into the thread at `head` without a working tree. The commit's parents are
/// the thread head then the base, its date is the later of theirs, and its author is
/// Studio's Source principal, so the same inputs always give the same commit.
///
/// `merge_base` is their one merge base when commit metadata showed it (`held_checkout`):
/// the checkout then holds only the three commits, without history, where Git's own
/// ancestry answers would be wrong, so they are read from it instead.
pub(in crate::source::changes) async fn merge(
    checkout: &Checkout,
    base_branch: &str,
    thread: Uuid,
    (base, head): (&str, &str),
    merge_base: Option<&str>,
) -> AppResult<Merge> {
    let (current, merged) = match merge_base {
        Some(merge_base) => (merge_base == base, merge_base == head),
        None => (
            is_ancestor(checkout, base, head).await?,
            is_ancestor(checkout, head, base).await?,
        ),
    };
    if current {
        return Ok(Merge::Current);
    }
    if merged {
        return Ok(Merge::Merged);
    }
    let known = merge_base.map(|merge_base| format!("--merge-base={merge_base}"));
    let mut args = vec!["merge-tree", "--write-tree", "--name-only", "--no-messages"];
    args.extend(known.as_deref());
    args.extend([head, base]);
    let (code, output) = checkout.exit(&args, None, None).await?;
    let mut lines = output.lines();
    let tree = lines.next().unwrap_or_default().to_owned();
    match code {
        0 if is_oid(&tree) => {}
        1 => {
            let mut paths: Vec<String> = lines
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect();
            paths.dedup();
            paths.truncate(50);
            return Ok(Merge::Conflict(paths));
        }
        _ => return Err(unreadable()),
    }
    let dates = checkout
        .run(&["show", "-s", "--format=%ct", head, base], None, None)
        .await?;
    let seconds = dates
        .lines()
        .filter_map(|line| line.trim().parse::<i64>().ok())
        .max()
        .ok_or_else(unreadable)?;
    let date = DateTime::from_timestamp(seconds, 0).ok_or_else(unreadable)?;
    let message = format!(
        "{}\n\nStudio brought this thread up to date with {base_branch} at {base}.\n",
        merge_subject(base_branch, thread)
    );
    let commit = checkout
        .run(
            &["commit-tree", &tree, "-p", head, "-p", base],
            Some(&message),
            Some(&date.to_rfc3339()),
        )
        .await?;
    Ok(Merge::Clean { commit, tree })
}

fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What Studio last found for a thread head at a base, so each pass doesn't fetch it again
/// until the thread or the base moves: a known conflict, or an accepted change that waits
/// on its thread.
struct Seen {
    base: String,
    head: String,
    /// Whether a member had accepted the change. A conflict seen before that is looked at
    /// again, so its thread is asked.
    accepted: bool,
    /// When a pass looks again although nothing moved: the thread could not take Studio's
    /// message then, and may now. `None` when there is nothing more to do.
    again: Option<Instant>,
}

impl Seen {
    fn is(&self, base: &str, head: &str, accepted: bool) -> bool {
        self.base == base && self.head == head && (self.accepted || !accepted)
    }
}

static SEEN: LazyLock<Mutex<HashMap<(String, Uuid), Seen>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// How long a pass leaves a thread that could not take Studio's message.
const ASK_AGAIN: Duration = Duration::from_secs(600);

/// Whether this base and head were seen before: their news has been told.
fn seen(repository: &str, thread: Uuid, base: &str, head: &str, accepted: bool) -> bool {
    SEEN.lock().is_ok_and(|all| {
        all.get(&(repository.to_owned(), thread))
            .is_some_and(|seen| seen.is(base, head, accepted))
    })
}

/// Whether a pass has nothing to do for this base and head now.
fn settled(repository: &str, thread: Uuid, base: &str, head: &str, accepted: bool) -> bool {
    SEEN.lock().is_ok_and(|all| {
        all.get(&(repository.to_owned(), thread))
            .is_some_and(|seen| {
                seen.is(base, head, accepted)
                    && seen.again.is_none_or(|again| Instant::now() < again)
            })
    })
}

fn remember(
    repository: &str,
    thread: Uuid,
    base: &str,
    head: &str,
    accepted: bool,
    again: Option<Instant>,
) {
    if let Ok(mut all) = SEEN.lock() {
        if all.len() >= 4096 {
            all.clear();
        }
        all.insert(
            (repository.to_owned(), thread),
            Seen {
                base: base.to_owned(),
                head: head.to_owned(),
                accepted,
                again,
            },
        );
    }
}

/// What bringing a thread up to date came to.
#[derive(Debug)]
pub(in crate::source::changes) struct Brought {
    pub(in crate::source::changes) merge: Merge,
    /// For a conflict on a change a member accepted: what Studio's ask of its thread came to.
    pub(in crate::source::changes) asked: Option<Asked>,
}

impl Brought {
    fn only(merge: Merge) -> Self {
        Self { merge, asked: None }
    }
}

/// One pass of the Source worker over the most recent settled delivery threads of every
/// active project: each held one that merges cleanly is brought up to date, and each
/// accepted change that waits on a conflict is moved on (its thread asked, or its
/// resolution returned for approval).
pub(crate) async fn pass(state: &AppState) -> AppResult<()> {
    if let Err(error) = settle_raised(state).await {
        tracing::warn!(%error, "Raised changes could not be settled against their base");
    }
    if let Err(error) = super::landed::pass(state).await {
        tracing::warn!(%error, "Open changes already on their base could not be recorded merged");
    }
    // A change held for longer is left to its reader, whose read still moves it on: a pass
    // starts no thread again for a change nobody has touched in two weeks.
    let waiting: HashSet<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT thread_id,repository_id FROM source_submissions WHERE state='held' AND source_branch IS NULL AND updated_at>now()-interval '14 days'",
    )
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    // The head each thread's latest open submission names, when that is a pending one: when
    // the thread moves past it, the same change follows the thread to its new head.
    let pending: HashMap<(Uuid, Uuid), String> = sqlx::query_as(
        "SELECT thread_id,repository_id,head_sha FROM (SELECT DISTINCT ON (thread_id,repository_id) thread_id,repository_id,head_sha,state FROM source_submissions WHERE source_branch IS NULL AND updated_at>now()-interval '14 days' ORDER BY thread_id,repository_id,created_at DESC,id DESC) latest WHERE state='pending'",
    )
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|(thread, repository, head): (Uuid, Uuid, String)| ((thread, repository), head))
    .collect();
    // A thread whose turn is still running keeps its branch to itself until it settles.
    // A thread whose sandbox the owner gave up on runs nothing until a person acts, so its
    // branch is brought up to date like a settled one's.
    let threads: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(&format!("SELECT org_id,project_id,id FROM (SELECT p.org_id,r.project_id,r.id,row_number() OVER (PARTITION BY r.project_id ORDER BY r.updated_at DESC) AS n FROM resources r JOIN projects p ON p.id=r.project_id JOIN thread_source_bindings b ON b.thread_id=r.id LEFT JOIN team_work t ON t.thread_id=r.id WHERE r.kind='thread' AND p.archived_at IS NULL AND b.repositories @> '[{{\"provider\":\"our_git\"}}]'::jsonb AND (t.state IS NULL OR t.state NOT IN ('queued','running','waiting') OR {})) recent WHERE n<=20", crate::team_work::minion::given_up_sql("r.id")))
        .fetch_all(&state.pool).await?;
    let mut groups: Vec<(Uuid, Uuid, RepositoryBinding, Vec<Uuid>)> = Vec::new();
    for (org, project, thread) in threads {
        let Ok(bindings) = submissions::repositories(state, org, project, thread).await else {
            continue;
        };
        for binding in bindings {
            let mut tx = state.pool.begin().await?;
            let live = submissions::require_live(&mut tx, org, project, &binding).await;
            tx.commit().await?;
            if live.is_err() {
                continue;
            }
            match groups
                .iter_mut()
                .find(|(_, p, repo, _)| *p == project && *repo == binding)
            {
                Some((_, _, _, threads)) => threads.push(thread),
                None => groups.push((org, project, binding, vec![thread])),
            }
        }
    }
    let mut failure = None;
    for (org, project, binding, threads) in groups {
        let branches = match metadata::branches(&state.pool, &binding, &threads).await {
            Ok(branches) => branches,
            Err(error) => {
                failure.get_or_insert(error);
                continue;
            }
        };
        let repository = binding.repository_id.parse::<Uuid>().ok();
        for (thread, branch) in branches {
            let accepted = repository.is_some_and(|id| waiting.contains(&(thread, id)));
            // A pending change its thread moved past follows the thread to its new head.
            let moved = repository.is_some_and(|id| {
                pending
                    .get(&(thread, id))
                    .is_some_and(|head| *head != branch.head)
            });
            // An accepted change whose thread already contains its base may be a resolved
            // conflict, which returns for approval.
            let due = match branch.state {
                metadata::State::Held => true,
                metadata::State::Available => accepted || moved,
                metadata::State::Merged => false,
            };
            let id = &binding.repository_id;
            if !due || settled(id, thread, &branch.base, &branch.head, accepted) {
                continue;
            }
            match bring_up_to_date(state, org, project, thread, &binding, &branch).await {
                // A clean merge moved the head, and a conflict recorded what it found.
                Ok(Brought {
                    merge: Merge::Clean { .. } | Merge::Conflict(_),
                    ..
                }) => {}
                Ok(_) => remember(id, thread, &branch.base, &branch.head, accepted, None),
                Err(error) => {
                    tracing::warn!(%thread, %error, "A delivery thread could not be brought up to date");
                    failure.get_or_insert(error);
                }
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

/// The base and branch tips each raised change was last settled at, so a pass fetches it
/// again only when one of them moves.
static SETTLED_RAISED: LazyLock<Mutex<HashMap<Uuid, (String, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// An open change raised from a member's branch, as the pass settles it.
#[derive(sqlx::FromRow)]
struct OpenRaised {
    id: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
    head: String,
    branch: String,
    recorded: String,
}

/// Settle each open change raised from a member's branch against its base as it is now.
/// Studio never writes to that branch (decision ee25dd77, rule 3.5): a change that merges
/// cleanly with the base stays pending, and approving it merges it with the base; one that
/// conflicts is held until the member merges the base, resolves the conflicts and raises it
/// again; a held one that merges cleanly again is released. A change nobody touched in two
/// weeks is left to its reader, whose read settles it all the same.
async fn settle_raised(state: &AppState) -> AppResult<()> {
    let raised: Vec<OpenRaised> = sqlx::query_as(
        "SELECT s.id,p.org_id AS org,s.project_id AS project,s.thread_id AS thread,s.repository_id AS repository,s.head_sha AS head,s.source_branch AS branch,s.state AS recorded FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.state IN ('pending','held') AND s.source_branch IS NOT NULL AND p.archived_at IS NULL AND s.updated_at>now()-interval '14 days'",
    )
    .fetch_all(&state.pool)
    .await?;
    for OpenRaised {
        id,
        org,
        project,
        thread,
        repository,
        head,
        branch,
        recorded,
    } in raised
    {
        let Ok(binding) =
            submissions::repository(state, org, project, thread, Some(repository)).await
        else {
            continue;
        };
        // One repository that can't be read leaves the other changes to be settled. The
        // heads come with their recent history, which shows the merge base below.
        let branches = [binding.base_branch.as_str(), branch.as_str()];
        let Ok(tips) = metadata::heads_with_history(&binding, &branches).await else {
            continue;
        };
        let (Some(base), Some(tip)) = (tips.get(&binding.base_branch), tips.get(&branch)) else {
            continue;
        };
        // A branch that moved past its change: the change follows it to the new head
        // (decision ee25dd77, rule 3.5), which settles it against the base as it is now.
        if *tip != head {
            if let Err(error) = crate::source::follow::follow(state, org, project, id).await {
                tracing::warn!(%id, %error, "A raised change could not follow its branch");
            }
            continue;
        }
        let at = (base.clone(), tip.clone());
        if SETTLED_RAISED
            .lock()
            .is_ok_and(|settled| settled.get(&id) == Some(&at))
        {
            continue;
        }
        let landed =
            match super::landing_without_download(state, &binding, repository, base, &head).await {
                Some(landed) => Ok(landed),
                None => land_from_checkout(state, &binding, repository, &branch, &head).await,
            };
        let landing = match landed {
            Ok(landing) => landing,
            Err(error) => {
                tracing::warn!(%id, %error, "A raised change could not be settled against its base");
                continue;
            }
        };
        match (recorded.as_str(), landing) {
            // A held change keeps the files it conflicts in now, so a listing names them.
            (_, Landing::Conflict(paths)) => {
                submissions::hold_raised(state, org, project, id, &paths).await?;
            }
            ("held", Landing::Tree(_)) => {
                submissions::release_raised(state, org, project, id).await?;
            }
            _ => {}
        }
        if let Ok(mut settled) = SETTLED_RAISED.lock() {
            if settled.len() >= 4096 {
                settled.clear();
            }
            settled.insert(id, at);
        }
    }
    Ok(())
}

/// What merging a raised change's `head` into its base gives, read from a checkout of the
/// whole branch: the fallback when commit metadata can't show their merge base. The result
/// is kept, so the next base move fetches only the three commits.
async fn land_from_checkout(
    state: &AppState,
    binding: &RepositoryBinding,
    repository: Uuid,
    branch: &str,
    head: &str,
) -> AppResult<Landing> {
    let remote = binding.remote.as_deref().ok_or(AppError::Forbidden)?;
    let checkout = Checkout::fetch_if_exists(remote, &binding.base_branch, branch)
        .await?
        .ok_or(AppError::NotFound)?;
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let landing = landing::landing(&checkout, &base, head).await?;
    let merge_base = landing::merge_base(&checkout, &base, head).await;
    super::patch::keep_landing(
        state,
        repository,
        (&base, head),
        merge_base.as_deref(),
        &landing,
    )
    .await;
    Ok(landing)
}

/// What a reader's request to bring a held thread up to date came to.
pub(in crate::source::changes) enum Update {
    /// The thread's turn is still running, so its branch stays its own until it settles.
    Working,
    /// The merge was tried: see [`Brought`].
    Tried(Brought),
}

/// Bring a held thread up to date for a reader who waits on it, instead of leaving it to the
/// next pass: a held change can be neither reviewed nor submitted. `checkout` holds the base
/// and the thread, and comes back with the merge commit when one was made. The work runs on
/// its own task, so a reader who gives up cannot stop it between the push and the
/// submission's new revision.
pub(in crate::source::changes) async fn bring_up_to_date_now(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    (checkout, merge_base): (Checkout, Option<String>),
) -> (Option<Checkout>, AppResult<Update>) {
    let (state, binding) = (state.clone(), binding.clone());
    let task = studio_core::db_pool::spawn("source changes", async move {
        let outcome = async {
            let merge_base = merge_base.as_deref();
            let working: bool = sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1 AND state IN ('queued','running','waiting')) AND NOT {}", crate::team_work::minion::given_up_sql("$1")))
                .bind(thread).fetch_one(&state.pool).await?;
            if working {
                return resolving(&state, project, thread, &binding, &checkout, merge_base).await;
            }
            bring_up_to_date_in(&state, org, project, thread, &binding, &checkout, merge_base)
                .await
                .map(Update::Tried)
        }
        .await;
        (checkout, outcome)
    });
    match task.await {
        Ok((checkout, outcome)) => (Some(checkout), outcome),
        Err(error) => (None, Err(AppError::Internal(error.into()))),
    }
}

/// What a working thread is working on, for its reader: an accepted change that conflicts
/// with its base is with the thread when Studio asked it to resolve that conflict. A change
/// accepted during another turn is asked about when that turn ends. Nothing is changed.
async fn resolving(
    state: &AppState,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    checkout: &Checkout,
    merge_base: Option<&str>,
) -> AppResult<Update> {
    let repository: Uuid = binding
        .repository_id
        .parse()
        .map_err(|_| AppError::NotFound)?;
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/submission"], None, None)
        .await?;
    let merge = merge(
        checkout,
        &binding.base_branch,
        thread,
        (&base, &head),
        merge_base,
    )
    .await?;
    if !matches!(merge, Merge::Conflict(_)) {
        return Ok(Update::Working);
    }
    let mut tx = state.pool.begin().await?;
    let latest = Latest::read(&mut tx, thread, project, repository).await?;
    drop(tx);
    let accepted = match latest {
        Some(latest) => latest.state == "held" && latest.follows(checkout, &head).await,
        None => false,
    };
    let accepted =
        accepted && base_conflict::asked(&state.pool, thread, repository, &base, &head).await?;
    Ok(match accepted {
        true => Update::Tried(Brought {
            merge,
            asked: Some(Asked::Working),
        }),
        false => Update::Working,
    })
}

/// Bring one thread branch up to date with its base. A pending or held submission at the
/// thread's head is frozen again at the new base, head and tree. One that was approved
/// before its base moved keeps its approval, since Studio's merge adds only the base; any
/// other waits for approval of that exact revision. An approved one that is not held is
/// left to the merge worker.
///
/// On a conflict, an accepted change is held and its thread is asked to resolve it. When
/// the thread has (its head moved past the held submission and contains the base), the
/// submission is frozen at the thread's head and returns for approval.
async fn bring_up_to_date(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    branch: &metadata::Branch,
) -> AppResult<Brought> {
    if let Some((checkout, merge_base)) = held_checkout(state, binding, thread, branch).await {
        return bring_up_to_date_in(
            state,
            org,
            project,
            thread,
            binding,
            &checkout,
            Some(&merge_base),
        )
        .await;
    }
    let Some(checkout) = Checkout::fetch_if_exists(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &format!("threads/{thread}"),
    )
    .await?
    else {
        return Err(AppError::NotFound);
    };
    bring_up_to_date_in(state, org, project, thread, binding, &checkout, None).await
}

/// The thread's base and head with their one merge base, fetched without history or file
/// contents (`Checkout::fetch_commits`) when commit metadata shows that merge base: all that
/// bringing the thread up to date needs, as `refs/heads/base` and `refs/heads/submission`.
/// `None` sends the caller to a checkout of the whole branch: when the merge base can't be
/// shown, or when the thread's held submission names an earlier head, since whether the
/// thread moved on from it is a question of history.
pub(super) async fn held_checkout(
    state: &AppState,
    binding: &RepositoryBinding,
    thread: Uuid,
    branch: &metadata::Branch,
) -> Option<(Checkout, String)> {
    let repository: Uuid = binding.repository_id.parse().ok()?;
    let latest: Option<(String, String)> = sqlx::query_as("SELECT state,head_sha FROM source_submissions WHERE thread_id=$1 AND repository_id=$2 AND source_branch IS NULL ORDER BY created_at DESC,id DESC LIMIT 1")
        .bind(thread).bind(repository).fetch_optional(&state.pool).await.ok()?;
    if latest.is_some_and(|(state, head)| {
        matches!(state.as_str(), "held" | "pending") && head != branch.head
    }) {
        return None;
    }
    let kept = super::patch::landing(state, repository, &branch.head)
        .await
        .ok()
        .flatten();
    let hint = kept
        .as_ref()
        .and_then(|kept| Some((kept.base.as_str(), kept.merge_base.as_deref()?)));
    let merge_base = metadata::merge_base(binding, &branch.base, &branch.head, hint)
        .await
        .inspect_err(
            |error| tracing::debug!(%thread, %error, "A thread's merge base could not be shown"),
        )
        .ok()??;
    let checkout = commits_checkout(binding, branch, &merge_base).await?;
    Some((checkout, merge_base))
}

/// Only the thread's base and head and their merge base, without history or file contents,
/// as `refs/heads/base` and `refs/heads/submission`. Git answers no ancestry question in it
/// correctly beyond the merge commit Studio makes on top: the caller knows the merge base.
pub(super) async fn commits_checkout(
    binding: &RepositoryBinding,
    branch: &metadata::Branch,
    merge_base: &str,
) -> Option<Checkout> {
    let mut commits = vec![branch.base.as_str(), branch.head.as_str()];
    if !commits.contains(&merge_base) {
        commits.push(merge_base);
    }
    let checkout = Checkout::fetch_commits(binding.remote.as_deref()?, &commits)
        .await
        .inspect_err(|error| tracing::debug!(%error, "A thread's commits could not be fetched"))
        .ok()?;
    for (reference, sha) in [
        ("refs/heads/base", &branch.base),
        ("refs/heads/submission", &branch.head),
    ] {
        checkout
            .run(&["update-ref", reference, sha], None, None)
            .await
            .ok()?;
    }
    Some(checkout)
}

/// The thread's latest submission of its own branch in one repository. A change a member
/// raised from their branch is never brought up to date here: Studio does not write to it.
struct Latest {
    id: Uuid,
    state: String,
    head: String,
    base: String,
    approver: Option<Uuid>,
    description: Option<String>,
}

impl Latest {
    /// Lock and read it, so its state can't change before this transaction ends.
    async fn read(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread: Uuid,
        project: Uuid,
        repository: Uuid,
    ) -> AppResult<Option<Self>> {
        type Row = (Uuid, String, String, String, Option<Uuid>, Option<String>);
        let row: Option<Row> = sqlx::query_as("SELECT id,state,head_sha,base_sha,approved_by,description FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch IS NULL ORDER BY created_at DESC,id DESC LIMIT 1 FOR UPDATE")
            .bind(thread).bind(project).bind(repository).fetch_optional(&mut **tx).await?;
        Ok(
            row.map(|(id, state, head, base, approver, description)| Self {
                id,
                state,
                head,
                base,
                approver,
                description,
            }),
        )
    }

    /// Whether a decision on this submission keeps the thread at `head`: it is approved, so
    /// its approved head merges as it is, or rejected at that head.
    pub(super) fn stays(&self, head: &str) -> bool {
        self.state == "approved" || (self.state == "rejected" && self.head == head)
    }

    /// Whether this submission still stands for a thread now at `head`: it is open and
    /// names that head, or the thread moved on from the head it names. A change whose head
    /// moves stays the same change, as a raised change follows its branch.
    async fn follows(&self, checkout: &Checkout, head: &str) -> bool {
        match self.state.as_str() {
            "pending" | "held" => {
                self.head == head
                    || is_ancestor(checkout, &self.head, head)
                        .await
                        .unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Whether the new `base` already holds this change's work: its tree is the new `tree`,
    /// and every path the change touched, between its previous base and head, has the content
    /// on `base` that it had at its previous head. Equal trees alone are not enough: a thread
    /// that deletes its own work, or takes the base's side of a conflict, ends with the base's
    /// tree although its work never landed. A path that can't be read keeps the change open.
    async fn landed(&self, checkout: &Checkout, base: &str, tree: &str) -> bool {
        if tree_of(checkout, base).await.as_deref() != Some(tree) {
            return false;
        }
        let Ok(changed) = checkout
            .run(
                &[
                    "diff",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    &self.base,
                    &self.head,
                ],
                None,
                None,
            )
            .await
        else {
            return false;
        };
        let paths: Vec<&str> = changed
            .split('\0')
            .filter(|path| !path.is_empty())
            .collect();
        if paths.is_empty() || paths.len() > 2000 {
            return false;
        }
        for path in paths {
            let (Ok(kept), Ok(now)) = (
                blob_at(checkout, &self.head, path).await,
                blob_at(checkout, base, path).await,
            ) else {
                return false;
            };
            if kept != now {
                return false;
            }
        }
        true
    }

    /// Freeze this submission again at a new base, head and tree. An approval stays only
    /// when the thread's own head is the one that was approved.
    ///
    /// When `landed` says nothing is left to merge (see [`Latest::landed`]), the change is
    /// recorded merged instead, and the result is true.
    async fn freeze(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_head: &str,
        base: &str,
        head: &str,
        tree: &str,
        landed: bool,
    ) -> AppResult<bool> {
        let approved = self.state == "held" && self.approver.is_some() && self.head == thread_head;
        let state = if approved { "approved" } else { "pending" };
        // The thread pushed past this change and nobody described that. A merge of the base alone
        // is no news for the text.
        let description = self
            .description
            .as_deref()
            .filter(|_| self.head != thread_head)
            .map(crate::team_work::completion::moved_description);
        sqlx::query("UPDATE source_submissions SET head_pushed_at=CASE WHEN head_sha<>$3 THEN now() ELSE head_pushed_at END,base_sha=$2,head_sha=$3,tree_sha=$4,state=$5,merge_sha=NULL,approved_by=CASE WHEN $6 THEN approved_by END,approved_at=CASE WHEN $6 THEN approved_at END,description=COALESCE($7,description),updated_at=now() WHERE id=$1")
            .bind(self.id).bind(base).bind(head).bind(tree).bind(state).bind(approved).bind(description)
            .execute(&mut **tx).await?;
        if landed {
            super::landed::record_emptied(tx, self.id).await?;
            return Ok(true);
        }
        if let Some(approver) = self.approver.filter(|_| !approved) {
            crate::thread_conversation::record_approval_dropped(tx, self.id, approver, &self.head)
                .await?;
        }
        Ok(false)
    }
}

/// [`bring_up_to_date`] on a checkout that already holds the base and the thread: their
/// whole branches, or only the three commits when `merge_base` was shown (`held_checkout`).
async fn bring_up_to_date_in(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    checkout: &Checkout,
    merge_base: Option<&str>,
) -> AppResult<Brought> {
    let repository: Uuid = binding
        .repository_id
        .parse()
        .map_err(|_| AppError::NotFound)?;
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/submission"], None, None)
        .await?;
    let outcome = merge(
        checkout,
        &binding.base_branch,
        thread,
        (&base, &head),
        merge_base,
    )
    .await?;
    let (commit, tree) = match &outcome {
        Merge::Clean { commit, tree } => (commit, tree),
        Merge::Conflict(paths) => {
            let asked = conflict(
                state, org, project, thread, binding, repository, checkout, &base, &head, paths,
            )
            .await?;
            return Ok(Brought {
                merge: outcome,
                asked,
            });
        }
        Merge::Current => {
            resolved(
                state, org, project, thread, binding, repository, checkout, &base, &head,
            )
            .await?;
            return Ok(Brought::only(outcome));
        }
        Merge::Merged => return Ok(Brought::only(outcome)),
    };
    // Read, then let go: the push below holds no database connection.
    let mut tx = state.pool.begin().await?;
    submissions::require_live(&mut tx, org, project, binding).await?;
    let latest = Latest::read(&mut tx, thread, project, repository).await?;
    tx.commit().await?;
    if latest.as_ref().is_some_and(|latest| latest.stays(&head)) {
        return Ok(Brought::only(Merge::Current));
    }
    // The lease makes this a compare-and-swap on the thread's head; the commit descends
    // from that head, so the host's fast-forward protection still applies.
    if !push_thread(checkout, thread, (&head, commit)).await? {
        // Another pass or the thread's own sandbox moved it first; the next pass reads it.
        return Ok(Brought::only(Merge::Current));
    }
    studio_identity::auth::bump_our_git_refs(&state.pool, &binding.full_name).await;
    let replaced = match record_pushed(
        state,
        (project, thread, repository),
        checkout,
        (&base, &head),
        (commit, tree),
    )
    .await?
    {
        Pushed::Decided => return Ok(Brought::only(Merge::Current)),
        Pushed::Frozen(old) => {
            crate::source::export::wake();
            Some(old)
        }
        Pushed::Emptied(old) => {
            crate::source::export::wake();
            // Nothing is left to review, so nothing is kept or announced.
            super::patch::replaced(state, repository, &old).await;
            return Ok(Brought::only(outcome));
        }
        Pushed::Unsubmitted => None,
    };
    // The merge commit's review is kept whether or not it was submitted, so its first open
    // downloads nothing. The commit's second parent is the base, its merge base with it.
    keep_review(state, binding, checkout, (&base, commit), tree).await;
    // What was kept for the head it replaced is read by nothing that no submission names.
    super::patch::replaced(state, repository, &head).await;
    if let Some(old) = replaced.filter(|old| *old != head) {
        super::patch::replaced(state, repository, &old).await;
    }
    tracing::info!(%thread, repository = %binding.repository_id, %commit, "Brought a delivery thread up to date with its base");
    // The thread's own work is current for the first time, so its change may now be ready
    // to submit. A later merge of the base onto Studio's own merge is no news.
    let merged_before = checkout
        .run(&["show", "-s", "--format=%s", &head], None, None)
        .await
        .is_ok_and(|subject| subject == merge_subject(&binding.base_branch, thread));
    if !merged_before {
        announce(state, thread).await;
    }
    Ok(Brought::only(outcome))
}

/// The thread conflicts with its base. A change a member accepted is held, and Studio asks
/// its thread to resolve the conflict; any other change waits for someone to accept it.
/// Returns what the ask came to.
#[allow(clippy::too_many_arguments)]
async fn conflict(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    repository: Uuid,
    checkout: &Checkout,
    base: &str,
    head: &str,
    paths: &[String],
) -> AppResult<Option<Asked>> {
    let mut tx = state.pool.begin().await?;
    submissions::require_live(&mut tx, org, project, binding).await?;
    let latest = Latest::read(&mut tx, thread, project, repository).await?;
    let accepted = match &latest {
        Some(latest) => latest.follows(checkout, head).await,
        None => false,
    };
    let mut held_id = None;
    if let Some(latest) = latest.filter(|latest| accepted && latest.state == "pending") {
        sqlx::query("UPDATE source_submissions SET state='held',updated_at=now() WHERE id=$1")
            .bind(latest.id)
            .execute(&mut *tx)
            .await?;
        held_id = Some(latest.id);
    }
    tx.commit().await?;
    if let Some(id) = held_id {
        crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
        crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
    }
    let asked = if accepted {
        let ask = base_conflict::Conflict {
            thread,
            repository,
            repository_name: &binding.full_name,
            base_branch: &binding.base_branch,
            base,
            head,
            paths,
        };
        Some(base_conflict::ask(state, &ask).await?)
    } else {
        None
    };
    let news = !seen(&binding.repository_id, thread, base, head, accepted);
    // A thread that could not take the message is asked again: at once when its own turn
    // was in the way, later when a person has to act first.
    let again = match &asked {
        Some(Asked::Working) => Some(Instant::now()),
        Some(Asked::Later(_)) => Some(Instant::now() + ASK_AGAIN),
        _ => None,
    };
    remember(&binding.repository_id, thread, base, head, accepted, again);
    if news {
        announce(state, thread).await;
    }
    Ok(asked)
}

/// Move the thread branch from `from` to `to`, only while it is still at `from`. Returns
/// false when another writer moved it first: then nothing was pushed.
async fn push_thread(
    checkout: &Checkout,
    thread: Uuid,
    (from, to): (&str, &str),
) -> AppResult<bool> {
    let branch = format!("threads/{thread}");
    let (code, output) = checkout
        .exit(
            &[
                "push",
                "--porcelain",
                &format!("--force-with-lease=refs/heads/{branch}:{from}"),
                "origin",
                &format!("{to}:refs/heads/{branch}"),
            ],
            None,
            None,
        )
        .await?;
    if code == 0 {
        return Ok(true);
    }
    // A lease refused by Git or by the server reads the same: the branch is no longer at
    // `from`, because another pass or the thread's own sandbox moved it first.
    let now = checkout
        .run(
            &[
                "ls-remote",
                "--heads",
                "origin",
                &format!("refs/heads/{branch}"),
            ],
            None,
            None,
        )
        .await?;
    if now.split_whitespace().next() != Some(from) {
        return Ok(false);
    }
    tracing::debug!(%thread, %output, "A thread push was refused");
    Err(AppError::Conflict(
        "Our Git revision changed or could not be read. Refresh before retrying.".into(),
    ))
}

/// After the thread moved from `head` to its merge `commit` with `base`, freeze its latest
/// submission at the merge, deciding from the row as it is now.
pub(super) async fn record_pushed(
    state: &AppState,
    (project, thread, repository): (Uuid, Uuid, Uuid),
    checkout: &Checkout,
    (base, head): (&str, &str),
    (commit, tree): (&str, &str),
) -> AppResult<Pushed> {
    let mut tx = state.pool.begin().await?;
    let latest = Latest::read(&mut tx, thread, project, repository).await?;
    match &latest {
        Some(now) if now.stays(head) => {
            // Our Git refuses to move a branch back, so the thread keeps its merge commit.
            // An approval of `head` still lands `head`: the merge worker takes a branch whose
            // one new commit is this merge. A rejection keeps the branch in Our Git at the
            // merge, which only adds the base: the rejection follows it there, so that head
            // stays rejected.
            tx.commit().await?;
            if now.state == "rejected" {
                sqlx::query("UPDATE source_submissions SET head_pushed_at=CASE WHEN head_sha<>$3 THEN now() ELSE head_pushed_at END,base_sha=$2,head_sha=$3,tree_sha=$4,updated_at=now() WHERE id=$1 AND state='rejected' AND head_sha=$5")
                    .bind(now.id).bind(base).bind(commit).bind(tree).bind(head)
                    .execute(&state.pool).await?;
            }
            tracing::info!(%thread, state = %now.state, "A thread change was decided while it was brought up to date");
            Ok(Pushed::Decided)
        }
        Some(now) if now.follows(checkout, head).await => {
            let landed = now.landed(checkout, base, tree).await;
            let emptied = now
                .freeze(&mut tx, head, base, commit, tree, landed)
                .await?;
            if !emptied {
                super::super::verdict_refresh::queue_merge(&mut tx, now.id, head).await?;
            }
            tx.commit().await?;
            crate::chat::unfurl::mark_dirty(&state.pool, "change", now.id).await;
            crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
            if emptied {
                return Ok(Pushed::Emptied(now.head.clone()));
            }
            Ok(Pushed::Frozen(now.head.clone()))
        }
        _ => {
            tx.commit().await?;
            Ok(Pushed::Unsubmitted)
        }
    }
}

/// What [`record_pushed`] did.
#[derive(Debug, PartialEq)]
pub(super) enum Pushed {
    /// The change was approved, or rejected, at the old head while the push ran.
    Decided,
    /// The submission was frozen at the merge; it named this head before.
    Frozen(String),
    /// The merge left nothing to merge: the submission was recorded merged; it named this
    /// head before.
    Emptied(String),
    /// No open submission follows the thread.
    Unsubmitted,
}

/// The tree of a commit, when the checkout can read it.
async fn tree_of(checkout: &Checkout, commit: &str) -> Option<String> {
    checkout
        .run(&["rev-parse", &format!("{commit}^{{tree}}")], None, None)
        .await
        .ok()
}

/// The blob id of `path` at `commit`: none when the commit has no such file, an error when
/// the checkout can't tell.
async fn blob_at(checkout: &Checkout, commit: &str, path: &str) -> AppResult<Option<String>> {
    match checkout
        .exit(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{commit}:{path}"),
            ],
            None,
            None,
        )
        .await?
    {
        (0, id) => Ok(Some(id.trim().to_owned())),
        (1, _) => Ok(None),
        _ => Err(AppError::Conflict("A file could not be read.".into())),
    }
}

/// Keep the review of a thread just brought to `head` on `base`, from the checkout that holds
/// both, so its first review after the base moved downloads nothing. The head contains the
/// base, so it lands as its own tree, and the base is their merge base.
async fn keep_review(
    state: &AppState,
    binding: &RepositoryBinding,
    checkout: &Checkout,
    (base, head): (&str, &str),
    tree: &str,
) {
    let Ok(repository) = binding.repository_id.parse() else {
        return;
    };
    super::patch::keep_at(
        state,
        checkout,
        repository,
        (base, head),
        base,
        Some(&Landing::Tree(tree.to_owned())),
    )
    .await;
}

/// The thread contains its base. A held submission of it is a conflict its thread has
/// resolved, or an approval the thread moved past, and a pending one names a head the
/// thread moved past: either is frozen at the thread's head, so it stays the same change.
#[allow(clippy::too_many_arguments)]
async fn resolved(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    repository: Uuid,
    checkout: &Checkout,
    base: &str,
    head: &str,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    submissions::require_live(&mut tx, org, project, binding).await?;
    let Some(latest) = Latest::read(&mut tx, thread, project, repository)
        .await?
        .filter(|latest| {
            latest.state == "held" || (latest.state == "pending" && latest.head != head)
        })
    else {
        return Ok(());
    };
    if !latest.follows(checkout, head).await {
        return Ok(());
    }
    let tree = checkout
        .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
        .await?;
    let landed = latest.landed(checkout, base, &tree).await;
    let emptied = latest
        .freeze(&mut tx, head, base, head, &tree, landed)
        .await?;
    tx.commit().await?;
    crate::chat::unfurl::mark_dirty(&state.pool, "change", latest.id).await;
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
    if emptied {
        super::patch::replaced(state, repository, &latest.head).await;
        return Ok(());
    }
    keep_review(state, binding, checkout, (base, head), &tree).await;
    if latest.head != head {
        super::patch::replaced(state, repository, &latest.head).await;
    }
    tracing::info!(%thread, repository = %binding.repository_id, %head, "Moved an open change to its thread's head");
    announce(state, thread).await;
    Ok(())
}

/// Whether `branch_head` is Studio's own merge of `base_branch` onto `head`: the only commit
/// a bring-up adds to a thread, so an approval of `head` still stands for the thread.
pub(super) async fn merged_onto(
    checkout: &Checkout,
    branch_head: &str,
    head: &str,
    base_branch: &str,
    thread: Uuid,
) -> bool {
    let first_parent = format!("{branch_head}^1");
    let parent = checkout
        .run(
            &["rev-parse", "--verify", "--quiet", &first_parent],
            None,
            None,
        )
        .await;
    if !parent.is_ok_and(|parent| parent == head) {
        return false;
    }
    checkout
        .run(&["show", "-s", "--format=%s", branch_head], None, None)
        .await
        .is_ok_and(|subject| subject == merge_subject(base_branch, thread))
}

/// The first line of the commit Studio makes when it merges the base into a thread.
fn merge_subject(base_branch: &str, thread: Uuid) -> String {
    format!("Merge {base_branch} into threads/{thread}")
}

/// Mark the thread changed so the events sweep reads it again and tells its subscribers:
/// a conflict, or a change that became current, is Git's news and moves no team work.
async fn announce(state: &AppState, thread: Uuid) {
    if let Err(error) = sqlx::query("UPDATE team_work SET updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .execute(&state.pool)
        .await
    {
        tracing::warn!(%thread, %error, "A thread's change could not be marked for its subscribers");
    }
}
