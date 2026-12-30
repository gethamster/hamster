use super::{AppError, AppResult, Change};
use crate::{
    AppState,
    source::{
        RepositoryBinding,
        git::Checkout,
        landing::{self, Landing},
        submissions,
    },
    team_work::base_conflict::Asked,
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "our_git_backfill.rs"]
pub(super) mod backfill;
#[path = "our_git_heads.rs"]
pub(super) mod heads;
#[path = "our_git_landed.rs"]
pub(in crate::source) mod landed;
#[path = "our_git_metadata.rs"]
mod metadata;
#[path = "our_git_patch.rs"]
pub(in crate::source) mod patch;
#[path = "our_git_reconcile.rs"]
pub(super) mod reconcile;
#[path = "our_git_status.rs"]
pub(super) mod status;

pub(super) async fn recorded(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Change>> {
    let rows: Vec<Value> = sqlx::query_scalar(&format!("SELECT jsonb_build_object('id',s.id,'thread',s.thread_id,'head',s.head_sha,'base',s.base_sha,'merge',s.merge_sha,'state',s.state,'repositoryId',s.repository_id,'repository',g.full_name,'baseBranch',g.base_branch,'title',COALESCE(w.title,r.data->>'title',s.thread_id::text),'threadTitle',COALESCE(w.title,r.data->>'title'),{PARTS},'description',s.description,'author',u.name,'sourceBranch',s.source_branch,'conflicts',s.file_stats->'conflicts','url',(SELECT x.url FROM source_export_pulls x WHERE x.repository_id=s.repository_id AND x.thread_id=s.thread_id AND x.source_branch=COALESCE(s.source_branch,''))) FROM source_submissions s JOIN projects p ON p.id=s.project_id JOIN resources r ON r.id=s.thread_id JOIN our_git_repositories g ON g.id=s.repository_id JOIN users u ON u.id=s.requested_by LEFT JOIN workspace_threads w ON w.id=s.thread_id WHERE s.project_id=$1 AND p.org_id=$2 ORDER BY s.updated_at DESC LIMIT 50", PARTS = crate::source::change_title::JSON_PARTS))
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    Ok(rows.iter().map(project_submission).collect())
}

pub(super) async fn list(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<(Vec<Change>, Vec<String>)> {
    let mut changes = recorded(state, org, project).await?;
    let threads: Vec<(Uuid, String)> = sqlx::query_as("SELECT r.id,COALESCE(w.title,r.data->>'title',r.id::text) FROM resources r JOIN projects p ON p.id=r.project_id JOIN thread_source_bindings b ON b.thread_id=r.id LEFT JOIN workspace_threads w ON w.id=r.id WHERE r.project_id=$1 AND p.org_id=$2 AND r.kind='thread' AND b.repositories @> '[{\"provider\":\"our_git\"}]'::jsonb ORDER BY r.updated_at DESC LIMIT 20")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    let ids: Vec<Uuid> = threads.iter().map(|(id, _)| *id).collect();
    let rejected = rejected_heads(state, project, &ids).await?;
    let results = list_threads(state, actor, org, project, threads).await;
    let available: Vec<&Change> = results
        .iter()
        .flatten()
        .filter(|item| item.state == "available")
        .collect();
    let empty = patch::empty_heads(
        state,
        (
            available
                .iter()
                .filter_map(|item| item.repository_id.parse().ok())
                .collect(),
            available.iter().map(|item| item.head_sha.clone()).collect(),
        ),
    )
    .await?;
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(item)
                if item.state != "merged"
                    && item.head_sha != item.base_sha.clone().unwrap_or_default()
                    && !rejected.contains(&(
                        item.thread_id,
                        item.repository_id.clone(),
                        item.head_sha.clone(),
                    ))
                    // A thread whose own changes are empty offers nothing: its work is
                    // already on the base.
                    && !(item.state == "available"
                        && empty.contains(&(
                            item.repository_id.clone(),
                            item.head_sha.clone(),
                            item.base_sha.clone().unwrap_or_default(),
                        ))) =>
            {
                // A held submission stands for its thread until Studio has brought the thread
                // up to date, so the live branch is not listed beside it.
                if !changes.iter().any(|existing| {
                    existing.thread_id == item.thread_id
                        && existing.repository_id == item.repository_id
                        && existing.branch == item.branch
                        && (existing.head_sha == item.head_sha || existing.state == "held")
                }) {
                    changes.push(item);
                }
            }
            Ok(_) | Err(AppError::NotFound) => {}
            _ => {
                if errors.is_empty() {
                    errors.push(
                        "Some delivery branches could not be read. Refresh to try again.".into(),
                    );
                }
            }
        }
    }
    Ok((changes, errors))
}

/// The thread heads whose latest own submission rejected that exact head, however long ago.
/// The Git host may keep a rejected thread branch (it can refuse to delete it), and the
/// listing reads only the most recent submissions, so without this an old rejection drops
/// out and its branch would list again as a change waiting to be brought up to date.
async fn rejected_heads(
    state: &AppState,
    project: Uuid,
    threads: &[Uuid],
) -> AppResult<std::collections::HashSet<(Option<Uuid>, String, String)>> {
    let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as("SELECT thread_id,repository_id,head_sha FROM (SELECT DISTINCT ON (thread_id,repository_id) thread_id,repository_id,head_sha,state FROM source_submissions WHERE project_id=$1 AND thread_id=ANY($2) AND source_branch IS NULL ORDER BY thread_id,repository_id,created_at DESC,id DESC) latest WHERE state='rejected'")
        .bind(project).bind(threads).fetch_all(&state.pool).await?;
    Ok(rows
        .into_iter()
        .map(|(thread, repository, head)| (Some(thread), repository.to_string(), head))
        .collect())
}

fn add_to_group(
    groups: &mut Vec<(RepositoryBinding, Vec<(Uuid, String)>)>,
    binding: RepositoryBinding,
    thread: Uuid,
    title: &str,
) {
    if let Some((_, threads)) = groups.iter_mut().find(|(repo, _)| *repo == binding) {
        threads.push((thread, title.to_owned()));
    } else {
        groups.push((binding, vec![(thread, title.to_owned())]));
    }
}

async fn thread_repositories(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    threads: &[Uuid],
) -> AppResult<std::collections::HashMap<Uuid, AppResult<Vec<RepositoryBinding>>>> {
    if threads.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(
        "SELECT b.thread_id, b.repositories \
         FROM thread_source_bindings b \
         JOIN resources r ON r.id = b.thread_id AND r.project_id = b.project_id \
         WHERE b.thread_id = ANY($1) AND b.project_id = $2 AND r.org_id = $3 AND r.kind = 'thread'",
    )
    .bind(threads)
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    let mut by_thread = std::collections::HashMap::with_capacity(rows.len());
    for (thread_id, value) in rows {
        let parsed = serde_json::from_value::<Vec<RepositoryBinding>>(value)
            .map(|bindings| {
                bindings
                    .into_iter()
                    .filter(|binding| binding.provider == crate::source::Provider::OurGit)
                    .collect()
            })
            .map_err(|_| AppError::Invalid("Invalid thread source binding.".into()));
        by_thread.insert(thread_id, parsed);
    }
    Ok(by_thread)
}

async fn list_threads(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    threads: Vec<(Uuid, String)>,
) -> Vec<AppResult<Change>> {
    // Group the checkouts of different threads by repository so branch discovery
    // does one metadata request per source instead of fetching Git objects.
    let mut groups: Vec<(RepositoryBinding, Vec<(Uuid, String)>)> = Vec::new();
    let mut results = Vec::new();
    let thread_ids: Vec<Uuid> = threads.iter().map(|(id, _)| *id).collect();
    let mut by_thread = match thread_repositories(&state.pool, org, project, &thread_ids).await {
        Ok(map) => map,
        Err(error) => {
            results.push(Err(error));
            return results;
        }
    };
    // The member's access and the repository's state are the same for every thread bound
    // to it, so each binding is checked once per list. A failed check is not remembered.
    let mut checked: Vec<(RepositoryBinding, bool)> = Vec::new();
    let sharing = state.sharing_revision();
    for (thread, title) in threads {
        let bindings = match by_thread.remove(&thread) {
            Some(Ok(bindings)) => bindings,
            Some(Err(error)) => {
                results.push(Err(error));
                continue;
            }
            None => continue,
        };
        for binding in bindings {
            if let Some((_, live)) = checked.iter().find(|(known, _)| *known == binding) {
                if *live {
                    add_to_group(&mut groups, binding, thread, &title);
                }
                continue;
            }
            let mut tx = match state.pool.begin().await {
                Ok(tx) => tx,
                Err(error) => {
                    results.push(Err(error.into()));
                    continue;
                }
            };
            let access = crate::source::require_repository_access_in(
                &sharing, &mut tx, actor, org, project, &binding, "git_read",
            )
            .await;
            match access {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound) => {
                    checked.push((binding, false));
                    continue;
                }
                Err(error) => {
                    results.push(Err(error));
                    continue;
                }
            }
            match submissions::require_live(&mut tx, org, project, &binding).await {
                Ok(()) => {
                    checked.push((binding.clone(), true));
                    add_to_group(&mut groups, binding, thread, &title);
                }
                Err(AppError::Forbidden) => checked.push((binding, false)),
                Err(error) => results.push(Err(error)),
            }
        }
    }
    let fetched = stream::iter(groups)
        .map(|(binding, threads)| async move {
            tokio::time::timeout(std::time::Duration::from_secs(12), async {
                let ids: Vec<_> = threads.iter().map(|(id, _)| *id).collect();
                let mut branches = metadata::branches_listed(&state.pool, &binding, &ids).await?;
                let mut changes = Vec::new();
                for (thread, title) in threads {
                    if let Some(branch) = branches.remove(&thread) {
                        changes.push(Ok(project_thread_change(
                            binding.clone(),
                            thread,
                            title,
                            branch,
                        )));
                    }
                }
                Ok::<_, AppError>(changes)
            })
            .await
            .unwrap_or_else(|_| Err(AppError::Unavailable("Source listing timed out.".into())))
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    for group in fetched {
        match group {
            Ok(changes) => results.extend(changes),
            Err(error) => results.push(Err(error)),
        }
    }
    results
}

fn project_submission(row: &Value) -> Change {
    let state = row["state"].as_str().unwrap_or("held");
    let thread = row["thread"].as_str().and_then(|v| v.parse().ok());
    let raised = row["sourceBranch"].as_str();
    let blockers = match (state, raised) {
        ("held", Some(branch)) => {
            // The conflicting files Studio found when it held the change.
            let paths: Vec<String> = row["conflicts"]
                .as_array()
                .map(|paths| paths.iter().filter_map(|path| path.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            vec![crate::source::raise::held_blocker(branch, &text(row, "baseBranch"), &paths)]
        }
        ("held", None) => vec!["The base branch moved after this change was accepted. Hamster brings the thread up to date: it merges the base branch, or asks the thread to resolve conflicts.".into()],
        _ => Vec::new(),
    };
    Change {
        id: format!("submission:{}", row["id"].as_str().unwrap_or_default()),
        provider: "our_git".into(),
        thread_title: row["threadTitle"].as_str().map(str::to_owned),
        description: row["description"].as_str().map(str::to_owned),
        title: crate::source::change_title::own_title(
            row["subject"].as_str(),
            row["subjectFrom"].as_str(),
            row["deliveredTitle"].as_str(),
        )
        .unwrap_or_else(|| text(row, "title")),
        repository_id: text(row, "repositoryId"),
        repository: text(row, "repository"),
        branch: raised.map_or_else(
            || format!("threads/{}", row["thread"].as_str().unwrap_or_default()),
            str::to_owned,
        ),
        base_branch: text(row, "baseBranch"),
        head_sha: text(row, "head"),
        base_sha: Some(text(row, "base")),
        thread_id: thread,
        // The copy of this change as a pull request on the export target's host.
        url: row["url"].as_str().map(str::to_owned),
        author: row["author"].as_str().map(str::to_owned),
        state: state.into(),
        reason: None,
        merge_sha: row["merge"].as_str().map(str::to_owned),
        blockers,
        can_review: state == "pending",
        can_approve: state == "pending",
        can_reject: matches!(state, "pending" | "held"),
        latest_change_id: None,
        held_reason: None,
        previous_heads: None,
        merge: None,
        checks: Vec::new(),
        evidence_check: None,
        checks_wait: None,
        files: None,
        diff: None,
    }
}

fn text(row: &Value, key: &str) -> String {
    row[key].as_str().unwrap_or_default().into()
}

async fn recorded_submission(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Change> {
    let row: Value = sqlx::query_scalar(&format!("SELECT jsonb_build_object('id',s.id,'thread',s.thread_id,'head',s.head_sha,'base',s.base_sha,'merge',s.merge_sha,'state',s.state,'repositoryId',s.repository_id,'repository',g.full_name,'baseBranch',g.base_branch,'title',COALESCE(w.title,r.data->>'title',s.thread_id::text),'threadTitle',COALESCE(w.title,r.data->>'title'),{PARTS},'description',s.description,'author',u.name,'sourceBranch',s.source_branch,'conflicts',s.file_stats->'conflicts','url',(SELECT x.url FROM source_export_pulls x WHERE x.repository_id=s.repository_id AND x.thread_id=s.thread_id AND x.source_branch=COALESCE(s.source_branch,''))) FROM source_submissions s JOIN projects p ON p.id=s.project_id JOIN resources r ON r.id=s.thread_id JOIN our_git_repositories g ON g.id=s.repository_id JOIN users u ON u.id=s.requested_by LEFT JOIN workspace_threads w ON w.id=s.thread_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3", PARTS = crate::source::change_title::JSON_PARTS))
        .bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    Ok(project_submission(&row))
}

/// What became of a held change whose reader asked Studio to bring its thread up to date.
enum Hold {
    /// The thread now contains its base, at this merge commit.
    Released(String),
    /// Still held: why, when Studio tried to bring it up to date.
    Kept(Option<Kept>),
}

/// Why a change is still held.
struct Kept {
    reason: &'static str,
    /// The blocker that says what happens next.
    blocker: String,
    /// Whether accepting the change can move it on.
    accept: bool,
}

impl Kept {
    fn apply(self, mut change: Change) -> Change {
        change.held_reason = Some(self.reason.into());
        change.blockers = vec![self.blocker];
        change
    }
}

/// Bring a held change's thread up to date for the reader who is waiting on it. `checkout`
/// holds the base and the thread (only those commits when their merge base is given, as
/// `held_checkout` fetches them), and comes back with the merge commit when one was made.
async fn release(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    held: (Checkout, Option<String>),
) -> (Option<Checkout>, Hold) {
    let base = &binding.base_branch;
    let (checkout, update) =
        reconcile::bring_up_to_date_now(state, org, project, thread, binding, held).await;
    let hold = match update.map(|update| match update {
        reconcile::Update::Tried(brought) => (Some(brought.merge), brought.asked),
        reconcile::Update::Working => (None, None),
    }) {
        Ok((Some(reconcile::Merge::Clean { commit, .. }), _)) => Hold::Released(commit),
        Ok((Some(reconcile::Merge::Conflict(paths)), asked)) => {
            let next = match asked {
                Some(asked) => Next::Asked(asked),
                // Nobody accepted the change yet: say whether accepting it can start its thread.
                None => Next::Accept(
                    sqlx::query_scalar::<_, String>(
                        "SELECT state FROM team_work WHERE thread_id=$1",
                    )
                    .bind(thread)
                    .fetch_optional(&state.pool)
                    .await
                    .ok()
                    .flatten(),
                ),
            };
            Hold::Kept(Some(Kept {
                reason: next.reason(),
                blocker: conflict_blocker(base, &paths, &next),
                accept: next.accepts(),
            }))
        }
        Ok((None, _)) => Hold::Kept(Some(Kept {
            reason: "working",
            blocker: format!(
                "{base} moved after this thread started. Hamster brings the thread up to date when its current turn ends."
            ),
            accept: true,
        })),
        // An approved submission belongs to the merge worker, which holds or lands it; a
        // conflict its thread resolved has returned for approval.
        Ok((Some(reconcile::Merge::Current | reconcile::Merge::Merged), _)) => Hold::Kept(None),
        Err(error) => {
            tracing::warn!(%thread, %error, "A held thread could not be brought up to date for its reader");
            Hold::Kept(Some(Kept {
                reason: "unavailable",
                blocker: format!(
                    "{base} moved after this thread started, and Hamster could not bring the thread up to date. Refresh to try again."
                ),
                accept: true,
            }))
        }
    };
    (checkout, hold)
}

/// A held submission's thread, for `release`: only its base, head and merge base when commit
/// metadata shows that merge base, else its whole branch. `None` when the thread has no
/// branch.
async fn held_thread(
    state: &AppState,
    binding: &RepositoryBinding,
    thread: Uuid,
) -> AppResult<Option<(Checkout, Option<String>)>> {
    if let Ok(mut branches) = metadata::branches(&state.pool, binding, &[thread]).await
        && let Some(branch) = branches.remove(&thread)
        && let Some((checkout, merge_base)) =
            reconcile::held_checkout(state, binding, thread, &branch).await
    {
        return Ok(Some((checkout, Some(merge_base))));
    }
    let Some(remote) = binding.remote.as_deref() else {
        return Ok(None);
    };
    let branch = format!("threads/{thread}");
    Ok(
        Checkout::fetch_if_exists(remote, &binding.base_branch, &branch)
            .await?
            .map(|checkout| (checkout, None)),
    )
}

pub(super) async fn submission(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    detail: bool,
) -> AppResult<Change> {
    let submission_id = id;
    let mut change = recorded_submission(state, org, project, id).await?;
    // A held submission waits for nothing its reader can do, so the read brings its thread
    // up to date and returns it for approval instead of leaving that to the next pass.
    if detail
        && change.state == "held"
        && !raised(&change)
        && let Some(thread) = change.thread_id
        && let Ok(repository) = change.repository_id.parse::<Uuid>()
        && let Ok(binding) =
            submissions::repository(state, org, project, thread, Some(repository)).await
        && let Some(held) = held_thread(state, &binding, thread).await?
    {
        match release(state, org, project, thread, &binding, held).await.1 {
            Hold::Released(_) | Hold::Kept(None) => {
                change = recorded_submission(state, org, project, id).await?;
            }
            Hold::Kept(Some(kept)) => change = kept.apply(change),
        }
    }
    if detail && raised(&change) {
        let heads = crate::source::follow::previous_heads(state, org, id, &change.head_sha).await?;
        change.previous_heads = (!heads.is_empty()).then_some(heads);
    }
    // A rejected change's record stands without a diff.
    if detail && change.state != "rejected" {
        let id = change
            .repository_id
            .parse()
            .map_err(|_| AppError::NotFound)?;
        let binding = match submissions::repository(
            state,
            org,
            project,
            change.thread_id.ok_or(AppError::NotFound)?,
            Some(id),
        )
        .await
        {
            Ok(binding) => binding,
            Err(AppError::NotFound | AppError::Forbidden) => {
                change.can_review = false;
                change.can_approve = false;
                change
                    .blockers
                    .push("This repository is no longer connected to this project.".into());
                return Ok(change);
            }
            Err(error) => return Err(error),
        };
        let base = change.base_sha.clone().ok_or(AppError::NotFound)?;
        let kept = patch::read(state, id, &base, &change.head_sha).await?;
        let live = matches!(change.state.as_str(), "pending" | "held" | "approved");
        if let Some((files, diff)) = kept.clone() {
            change.files = Some(files);
            change.diff = Some(diff);
            // A merged change's review is its kept patch: nothing of it is read live.
            if !live {
                return Ok(change);
            }
        }
        let current = match kept {
            Some(_) => current_without_download(state, &binding, &change, id).await,
            None => None,
        };
        let (current_base, current_head, landing) = match current {
            Some(current) => current,
            None => {
                let checkout = Checkout::fetch(
                    binding.remote.as_deref().ok_or(AppError::Forbidden)?,
                    &binding.base_branch,
                    &change.branch,
                )
                .await?;
                if kept.is_none() {
                    attach_diff(&mut change, &checkout).await?;
                    if let (Some(files), Some(diff)) = (&change.files, &change.diff) {
                        patch::keep(state, id, &base, &change.head_sha, (files, diff)).await;
                    }
                }
                let current_base = checkout
                    .run(&["rev-parse", "refs/heads/base"], None, None)
                    .await?;
                let current_head = checkout
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await?;
                // A raised change whose branch was rewritten may no longer have its head in
                // the branch to merge: it follows the branch before anything reads that head.
                if current_head != change.head_sha
                    && raised(&change)
                    && matches!(change.state.as_str(), "pending" | "held")
                    && crate::source::follow::follow(state, org, project, submission_id).await?
                {
                    return Box::pin(submission(state, org, project, submission_id, detail)).await;
                }
                // Whether the frozen head still merges with the base as it is now, and if
                // not, which files conflict: the review says so whether or not the base moved.
                let landing = if live {
                    let at = (current_base.as_str(), change.head_sha.as_str());
                    let landing = landing::landing(&checkout, at.0, at.1).await?;
                    let merge_base = landing::merge_base(&checkout, at.0, at.1).await;
                    patch::keep_landing(state, id, at, merge_base.as_deref(), &landing).await;
                    Some(landing)
                } else {
                    None
                };
                (current_base, current_head, landing)
            }
        };
        let head_moved = current_head != change.head_sha;
        // A raised change follows its branch: it moves to the new head, and is read there.
        if head_moved
            && raised(&change)
            && matches!(change.state.as_str(), "pending" | "held")
            && crate::source::follow::follow(state, org, project, submission_id).await?
        {
            return Box::pin(submission(state, org, project, submission_id, detail)).await;
        }
        let base_moved = Some(&current_base) != change.base_sha.as_ref();
        if let Some(landing) = &landing {
            change.merge = Some(super::MergeCheck::read(
                current_base.clone(),
                landing.clone(),
            ));
        }
        // The thread summary calls this same function (`status::submission_status`), so a base
        // move cannot leave one read approvable and the other not.
        against_base(
            state,
            org,
            project,
            id,
            &mut change,
            head_moved,
            base_moved,
            landing,
        )
        .await?;
    }
    Ok(change)
}

/// The base and head branches of a live change as they are now, with what merging its frozen
/// head into that base gives, read without downloading the branch. The kept merge check
/// serves while the base has not moved. Once it moved on, and still shares exactly the same
/// commits with the head, only the base, the head and their merge base are fetched, without
/// file contents, to merge them again. `None` means the review reads them from a checkout.
async fn current_without_download(
    state: &AppState,
    binding: &RepositoryBinding,
    change: &Change,
    repository: Uuid,
) -> Option<(String, String, Option<Landing>)> {
    let branches = [binding.base_branch.as_str(), change.branch.as_str()];
    let heads = match metadata::heads_with_history(binding, &branches).await {
        Ok(heads) => heads,
        Err(_) => status::heads(binding, &branches).await.ok()?,
    };
    let base = heads.get(&binding.base_branch)?.clone();
    let head = heads.get(&change.branch)?.clone();
    let landed =
        landing_without_download(state, binding, repository, &base, &change.head_sha).await?;
    Some((base, head, Some(landed)))
}

/// What merging `head` into the base branch at `base` gives, without downloading the branch:
/// the kept merge check while the base has not moved. Once it moved on, and commit metadata
/// shows their one merge base, only the base, the head and that merge base are fetched,
/// without file contents, to merge them again. `None` means it is read from a checkout.
/// The heads were read with their history first (`metadata::heads_with_history`).
pub(super) async fn landing_without_download(
    state: &AppState,
    binding: &RepositoryBinding,
    repository: Uuid,
    base: &str,
    head: &str,
) -> Option<Landing> {
    let kept = patch::landing(state, repository, head).await.ok().flatten();
    if let Some(kept) = &kept
        && kept.base == base
    {
        return Some(kept.landing.clone());
    }
    let hint = kept
        .as_ref()
        .and_then(|kept| Some((kept.base.as_str(), kept.merge_base.as_deref()?)));
    let merge_base = metadata::merge_base(binding, base, head, hint)
        .await
        .inspect_err(|error| tracing::debug!(%error, "A change's merge base could not be shown"))
        .ok()??;
    let landed = if merge_base == head {
        Landing::Merged
    } else {
        let checkout =
            Checkout::fetch_commits(binding.remote.as_deref()?, &[base, head, &merge_base])
                .await
                .ok()?;
        landing::landing_at(&checkout, base, head, &merge_base)
            .await
            .ok()?
    };
    patch::keep_landing(state, repository, (base, head), Some(&merge_base), &landed).await;
    Some(landed)
}

/// Where a live change stands once its base or head may have moved. The change read and the
/// thread summary both call this. A raised change whose head did not move is settled from
/// `landing`: a clean merge stays approvable, and a conflict or a base that already contains
/// the branch clears approval. Anything else whose head or base moved is stale. A raised
/// change with no landing yet is left as its record reads; the caller fetches the landing
/// and calls again.
pub(super) async fn against_base(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    change: &mut Change,
    head_moved: bool,
    base_moved: bool,
    landing: Option<Landing>,
) -> AppResult<()> {
    match placement(change, head_moved, base_moved, landing.as_ref()) {
        Placement::Raised(landing) => {
            settle_raised(state, org, project, id, change, landing.clone()).await
        }
        Placement::Stale { head_moved } => stale(change, head_moved),
        Placement::Same => Ok(()),
    }
}

/// Which way [`against_base`] settles a change. One function, so the two reads cannot drift.
pub(super) enum Placement<'a> {
    Raised(&'a Landing),
    Stale { head_moved: bool },
    Same,
}

pub(super) fn placement<'a>(
    change: &Change,
    head_moved: bool,
    base_moved: bool,
    landing: Option<&'a Landing>,
) -> Placement<'a> {
    if raised(change)
        && !head_moved
        && matches!(change.state.as_str(), "pending" | "held")
        && let Some(landing) = landing
    {
        return Placement::Raised(landing);
    }
    if change.state == "pending" && (head_moved || base_moved) && !(raised(change) && !head_moved) {
        return Placement::Stale { head_moved };
    }
    Placement::Same
}

/// Settle a raised change at its frozen head against its base as it is now. One that merges
/// cleanly is pending, and approving it merges it with the base. One that conflicts is held,
/// and its blocker names the conflicting files. The record follows, so a listing that reads
/// no Git shows the same.
async fn settle_raised(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    change: &mut Change,
    landing: Landing,
) -> AppResult<()> {
    match landing {
        Landing::Tree(_) => {
            if change.state == "held"
                && let Some(released) = submissions::release_raised(state, org, project, id).await?
            {
                let pending = released == "pending";
                change.state = released;
                change.blockers.clear();
                change.can_review = pending;
                change.can_approve = pending;
                change.can_reject = pending;
            }
        }
        Landing::Conflict(paths) => {
            submissions::hold_raised(state, org, project, id, &paths).await?;
            change.state = "held".into();
            change.can_approve = false;
            change.can_review = false;
            change.blockers = vec![crate::source::raise::held_blocker(
                &change.branch,
                &change.base_branch,
                &paths,
            )];
        }
        Landing::Merged => {
            change.can_approve = false;
            change.can_review = false;
            change.blockers = vec![format!(
                "{} already contains {}. Reject this change.",
                change.base_branch, change.branch
            )];
        }
    }
    Ok(())
}

/// Whether `change` was raised from a member's own branch rather than its thread's branch.
pub(super) fn raised(change: &Change) -> bool {
    !change.branch.starts_with("threads/")
}

/// A pending submission whose branch or base moved since it was frozen: it can no longer be
/// approved, and its blocker names what moves it on. A thread's branch is submitted again
/// from its live change. A member's raised change follows its branch (`source::follow`), so
/// it is stale here only when it could not follow: the branch is gone. A base
/// move alone is not stale for a raised change: [`against_base`] settles that from the merge.
pub(super) fn stale(change: &mut Change, head_moved: bool) -> AppResult<()> {
    change.can_approve = false;
    change.can_review = false;
    if raised(change) {
        if head_moved {
            change
                .blockers
                .push(crate::source::raise::moved_blocker(&change.branch));
        }
        return Ok(());
    }
    change.latest_change_id = Some(format!(
        "thread:{}:{}",
        change.thread_id.ok_or(AppError::NotFound)?,
        change.repository_id
    ));
    change
        .blockers
        .push("Source changed since this review was submitted. Review the new revision.".into());
    Ok(())
}

pub(super) async fn thread(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Option<Uuid>,
    detail: bool,
) -> AppResult<Change> {
    let binding = submissions::repository(state, org, project, thread, repository).await?;
    let title: String = sqlx::query_scalar("SELECT COALESCE(w.title,r.data->>'title',r.id::text) FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id WHERE r.id=$1 AND r.project_id=$2")
        .bind(thread).bind(project).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    if detail {
        match kept_thread(state, &binding, thread, &title).await {
            Some(KeptThread::Review(change)) => return Ok(*change),
            Some(KeptThread::Branch(branch)) => {
                if let Some(change) =
                    light_thread(state, org, project, thread, &binding, &title, branch).await?
                {
                    return Ok(change);
                }
            }
            None => {}
        }
    }
    let branch = format!("threads/{thread}");
    let checkout = Checkout::fetch_if_exists(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &branch,
    )
    .await?
    .ok_or(AppError::NotFound)?;
    let change = read_thread(
        &checkout,
        binding.clone(),
        thread,
        title.clone(),
        "refs/heads/submission",
        detail,
    )
    .await?;
    if let (Ok(repository), Some(base), Some(files), Some(diff)) = (
        change.repository_id.parse::<Uuid>(),
        &change.base_sha,
        &change.files,
        &change.diff,
    ) && change.state == "available"
    {
        patch::keep(state, repository, base, &change.head_sha, (files, diff)).await;
    }
    if !detail || change.state != "held" {
        return Ok(change);
    }
    held_review(
        state,
        (org, project, thread),
        &binding,
        &title,
        change,
        (checkout, None),
    )
    .await
}

/// A held thread change for its reader. It can be neither reviewed nor submitted, so the read
/// brings the thread up to date itself instead of leaving its reader to wait for the next
/// pass. `held` is what `release` takes.
async fn held_review(
    state: &AppState,
    (org, project, thread): (Uuid, Uuid, Uuid),
    binding: &RepositoryBinding,
    title: &str,
    change: Change,
    held: (Checkout, Option<String>),
) -> AppResult<Change> {
    match release(state, org, project, thread, binding, held).await {
        (Some(checkout), Hold::Released(commit)) => {
            read_thread(
                &checkout,
                binding.clone(),
                thread,
                title.to_owned(),
                &commit,
                true,
            )
            .await
        }
        (_, Hold::Kept(Some(kept))) => {
            // Accepting a change whose thread can't start again would leave it held for good.
            let accept = kept.accept;
            let mut change = kept.apply(change);
            change.can_review = accept;
            Ok(change)
        }
        _ => Ok(change),
    }
}

/// A thread change's review from only its base, its head and their merge base, fetched
/// without history (`reconcile::commits_checkout`): an available thread whose patch is not
/// kept yet, against its base, or a held thread, which the read also brings up to date.
/// `None` when a held thread's merge base can't be shown: the review then reads the branch
/// in full.
async fn light_thread(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    title: &str,
    branch: metadata::Branch,
) -> AppResult<Option<Change>> {
    let held = branch.state == metadata::State::Held;
    let fetched = if held {
        reconcile::held_checkout(state, binding, thread, &branch).await
    } else {
        // An available thread contains its base, so the base is their merge base.
        reconcile::commits_checkout(binding, &branch, &branch.base)
            .await
            .map(|checkout| (checkout, branch.base.clone()))
    };
    let Some((checkout, merge_base)) = fetched else {
        return Ok(None);
    };
    let (base, head) = (branch.base.clone(), branch.head.clone());
    let mut change = project_thread_change(binding.clone(), thread, title.to_owned(), branch);
    let (files, diff) = patch_from(&checkout, &merge_base, &head, None).await?;
    if !held {
        if let Ok(repository) = binding.repository_id.parse() {
            patch::keep(state, repository, &base, &head, (&files, &diff)).await;
        }
        change.files = Some(files);
        change.diff = Some(diff);
        return Ok(Some(change));
    }
    change.files = Some(files);
    change.diff = Some(diff);
    let held = (checkout, Some(merge_base));
    held_review(state, (org, project, thread), binding, title, change, held)
        .await
        .map(Some)
}

async fn read_thread(
    checkout: &Checkout,
    binding: RepositoryBinding,
    thread: Uuid,
    title: String,
    reference: &str,
    detail: bool,
) -> AppResult<Change> {
    let head = checkout.run(&["rev-parse", reference], None, None).await?;
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let state = if checkout
        .run(&["merge-base", "--is-ancestor", &head, &base], None, None)
        .await
        .is_ok()
    {
        metadata::State::Merged
    } else if checkout
        .run(&["merge-base", "--is-ancestor", &base, &head], None, None)
        .await
        .is_err()
    {
        metadata::State::Held
    } else {
        metadata::State::Available
    };
    let mut change = project_thread_change(
        binding,
        thread,
        title,
        metadata::Branch { head, base, state },
    );
    if detail {
        attach_diff(&mut change, checkout).await?;
    }
    Ok(change)
}

/// A thread change's review from its branch heads and its kept patch, without downloading the
/// branch. A held change is read from a checkout instead, since its read may bring the thread
/// up to date; so is one whose heads or patch can't be read this way. A review read from a
/// checkout keeps its patch for the next one.
async fn kept_thread(
    state: &AppState,
    binding: &RepositoryBinding,
    thread: Uuid,
    title: &str,
) -> Option<KeptThread> {
    let repository = binding.repository_id.parse::<Uuid>().ok()?;
    let branch = metadata::branches(&state.pool, binding, &[thread])
        .await
        .ok()?
        .remove(&thread)?;
    // A merged thread's head is in its base, so it has nothing of its own to show. An
    // available thread's head contains its base: the base is where they last met.
    let (files, diff) = match branch.state {
        metadata::State::Held => return Some(KeptThread::Branch(branch)),
        metadata::State::Merged => (Vec::new(), String::new()),
        metadata::State::Available => {
            match patch::read(state, repository, &branch.base, &branch.head)
                .await
                .ok()?
            {
                Some(patch) => patch,
                None => return Some(KeptThread::Branch(branch)),
            }
        }
    };
    let mut change = project_thread_change(binding.clone(), thread, title.to_owned(), branch);
    change.files = Some(files);
    change.diff = Some(diff);
    Some(KeptThread::Review(Box::new(change)))
}

/// What `kept_thread` read without downloading the branch.
enum KeptThread {
    /// The review, from the branch heads and the kept patch.
    Review(Box<Change>),
    /// Only the branch heads: a held thread, or an available one whose patch is not kept.
    Branch(metadata::Branch),
}

/// What happens next for a thread that conflicts with its base.
enum Next {
    /// Nobody accepted the change yet. Carries the state of the thread's work, if it has any.
    Accept(Option<String>),
    /// A member accepted the change: what Studio's ask of the thread came to.
    Asked(Asked),
}

impl Next {
    /// Why the change stays held: `conflict` until someone accepts it, `resolving` while
    /// its thread works on the conflict, `unresolved` when its thread did not or can't.
    fn reason(&self) -> &'static str {
        match self {
            Self::Accept(_) => "conflict",
            Self::Asked(Asked::Now | Asked::Working) => "resolving",
            Self::Asked(_) => "unresolved",
        }
    }

    /// Whether accepting the change starts its thread again: nobody accepted it yet, and
    /// its work can take Studio's message.
    fn accepts(&self) -> bool {
        matches!(self, Self::Accept(Some(work)) if !matches!(work.as_str(), "stopped" | "failed" | "blocked"))
    }
}

const START_AGAIN: &str = "Reject the change and start the work again in a new thread.";

/// A held thread that can't be brought up to date: where it conflicts and what happens next.
fn conflict_blocker(base_branch: &str, paths: &[String], next: &Next) -> String {
    let listed = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    let more = paths.len().saturating_sub(5);
    let where_ = match (listed.is_empty(), more) {
        (true, _) => String::new(),
        (false, 0) => format!(" in {listed}"),
        (false, more) => format!(" in {listed} and {more} more"),
    };
    let step = match next {
        Next::Accept(Some(work)) if work == "stopped" => {
            format!("The thread was stopped and takes no more messages. {START_AGAIN}")
        }
        Next::Accept(Some(work)) if matches!(work.as_str(), "failed" | "blocked") => {
            "Open the thread and retry it. Then accept the change.".into()
        }
        Next::Accept(None) => format!(
            "No delivery sandbox is working on this thread. Merge {base_branch} into its branch and resolve the conflicts, or reject the change."
        ),
        Next::Accept(Some(_)) => format!(
            "Accept the change, and Hamster starts the thread again to merge {base_branch} and resolve the conflicts."
        ),
        Next::Asked(Asked::Now | Asked::Working) => format!(
            "Hamster asked the thread to merge {base_branch} and resolve the conflicts. The change returns for approval when the thread finishes."
        ),
        Next::Asked(Asked::Before) => format!(
            "Hamster asked the thread to resolve the conflicts, and the thread finished without resolving them. {START_AGAIN}"
        ),
        Next::Asked(Asked::Later(reason)) => {
            format!("Hamster can’t start the thread again to resolve the conflicts yet. {reason}")
        }
        Next::Asked(Asked::Refused(reason)) => {
            format!("Hamster can’t start the thread again to resolve the conflicts. {reason}")
        }
    };
    format!("This thread conflicts with the current {base_branch}{where_}. {step}")
}

fn project_thread_change(
    binding: RepositoryBinding,
    thread: Uuid,
    title: String,
    branch: metadata::Branch,
) -> Change {
    let mut change = Change {
        id: format!("thread:{thread}:{}", binding.repository_id),
        provider: "our_git".into(),
        thread_title: Some(title.clone()),
        description: None,
        title,
        repository_id: binding.repository_id,
        repository: binding.full_name,
        branch: format!("threads/{thread}"),
        base_branch: binding.base_branch,
        head_sha: branch.head,
        base_sha: Some(branch.base),
        thread_id: Some(thread),
        url: None,
        author: None,
        state: "available".into(),
        reason: None,
        merge_sha: None,
        blockers: Vec::new(),
        can_review: true,
        can_approve: false,
        can_reject: true,
        latest_change_id: None,
        held_reason: None,
        previous_heads: None,
        merge: None,
        checks: Vec::new(),
        evidence_check: None,
        checks_wait: None,
        files: None,
        diff: None,
    };
    match branch.state {
        metadata::State::Merged => {
            change.state = "merged".into();
            change.can_review = false;
            change.can_reject = false;
        }
        // A held change can still be accepted: Studio then brings its thread up to date.
        metadata::State::Held => {
            change.state = "held".into();
            change.blockers.push(format!(
                "{} moved after this thread started. Hamster brings the thread up to date automatically unless they conflict.",
                change.base_branch
            ));
        }
        metadata::State::Available => {}
    }
    change
}

/// The thread's own changes: its head against where it last met the base branch, never
/// against the base's current tip, whose newer commits would read as reverted.
async fn attach_diff(change: &mut Change, checkout: &Checkout) -> AppResult<()> {
    let base = change.base_sha.as_deref().ok_or(AppError::NotFound)?;
    let (files, diff) = read_patch(checkout, base, &change.head_sha).await?;
    change.files = Some(files);
    change.diff = Some(diff);
    Ok(())
}

/// The files and patch of `head` against where it last met `base`. Both must be in `checkout`.
async fn read_patch(
    checkout: &Checkout,
    base: &str,
    head: &str,
) -> AppResult<(Vec<Value>, String)> {
    let merge_base = checkout
        .run(&["merge-base", base, head], None, None)
        .await?;
    patch_from(checkout, &merge_base, head, None).await
}

/// The files and patch of `head` against `merge_base`, with `files` when they were counted.
/// A patch over the review's budget shows the files that fit and marks the rest as too large
/// to show here, so a change of any size can be read.
async fn patch_from(
    checkout: &Checkout,
    merge_base: &str,
    head: &str,
    files: Option<Vec<Value>>,
) -> AppResult<(Vec<Value>, String)> {
    let files = match files {
        Some(files) => files,
        None => numstat(checkout, merge_base, head).await?,
    };
    let paths: Vec<&str> = files
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect();
    let diff = checkout
        .patch(
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                merge_base,
                head,
                "--",
            ],
            &paths,
        )
        .await?;
    Ok((files, diff))
}

/// The per-file line counts of `head` against where it last met `base` (as `attach_diff`
/// counts them), without the patch.
pub(in crate::source) async fn file_stats(
    checkout: &Checkout,
    base: &str,
    head: &str,
) -> AppResult<Vec<Value>> {
    let merge_base = checkout
        .run(&["merge-base", base, head], None, None)
        .await?;
    numstat(checkout, &merge_base, head).await
}

/// What a submission keeps on its row (`file_stats`): the counts of `head` against `base`
/// (`file_stats`), the change's own subject and the subjects of its commits
/// (`commitSubjects`), for the commits they were read between. `others` is what the thread's
/// other raised changes hold (`others`); `title` is the summary the member gave when raising
/// it, which stands instead of the commits' subject.
pub(in crate::source) async fn kept_stats(
    checkout: &Checkout,
    base: &str,
    head: &str,
    others: &Others,
    title: Option<&str>,
) -> AppResult<Value> {
    let files = file_stats(checkout, base, head).await?;
    let (named, commits) = subject(checkout, base, head, others).await;
    let (subject, from) = match title {
        Some(title) => (Some(title.to_owned()), RAISER),
        None => (named, COMMITS),
    };
    Ok(serde_json::json!({
        "base": base, "head": head, "files": files, "subject": subject, "subjectFrom": from,
        "commitSubjects": commits,
    }))
}

/// Where a kept subject came from (`file_stats.subjectFrom`): the change's own commits, or the
/// title the member raised it with. A row without it was named by an older rule and is named
/// again once (`backfill`).
pub(in crate::source) const COMMITS: &str = "commits";
pub(in crate::source) const RAISER: &str = "raiser";
/// How many commit subjects a change keeps for the changes raised after it.
const KEPT_SUBJECTS: usize = 200;
/// The longest subject a change keeps.
const SUBJECT_MAX: usize = 200;

/// What the thread's other raised changes hold, so a change is named by its own work: their
/// heads, in any state (a branch built on a change that was rejected or raised again is still
/// built on its commits), and the commit subjects of those raised before it, which name the
/// commits a branch copied from them rather than built on.
#[derive(Default)]
pub(in crate::source) struct Others {
    heads: Vec<String>,
    subjects: std::collections::HashSet<String>,
}

/// What the changes raised on `thread` in `repository` from branches other than `branch` hold.
pub(in crate::source) async fn others(
    state: &AppState,
    thread: Uuid,
    repository: Uuid,
    branch: &str,
) -> AppResult<Others> {
    let heads = sqlx::query_scalar("SELECT DISTINCT head_sha FROM source_submissions WHERE thread_id=$1 AND repository_id=$2 AND source_branch IS NOT NULL AND source_branch<>$3")
        .bind(thread)
        .bind(repository)
        .bind(branch)
        .fetch_all(&state.pool)
        .await?;
    let subjects: Vec<String> = sqlx::query_scalar("SELECT DISTINCT jsonb_array_elements_text(file_stats->'commitSubjects') FROM source_submissions WHERE thread_id=$1 AND repository_id=$2 AND source_branch IS NOT NULL AND source_branch<>$3 AND jsonb_typeof(file_stats->'commitSubjects')='array' AND created_at<COALESCE((SELECT min(created_at) FROM source_submissions WHERE thread_id=$1 AND repository_id=$2 AND source_branch=$3),now())")
        .bind(thread)
        .bind(repository)
        .bind(branch)
        .fetch_all(&state.pool)
        .await?;
    Ok(Others {
        heads,
        subjects: subjects.into_iter().collect(),
    })
}

/// The change's own summary, and the subjects of all its commits after where `head` last met
/// `base`. The summary is the subject of its first commit that is not a merge, not a commit of
/// another raised change whose head this branch contains, and not a subject an earlier change
/// on the thread already holds: a branch built on, or copied from, another change's branch is
/// named by its own work. Without such a commit it is the first own commit's subject. Commit
/// text is untrusted, and a subject that cannot be read is none: the thread page then names the
/// change by its branch.
async fn subject(
    checkout: &Checkout,
    base: &str,
    head: &str,
    others: &Others,
) -> (Option<String>, Vec<String>) {
    let Ok(merge_base) = checkout.run(&["merge-base", base, head], None, None).await else {
        return (None, Vec::new());
    };
    let range = format!("{}..{head}", merge_base.trim());
    let mut args = vec!["log", "--no-merges", "--reverse", "--format=%s", &range];
    let all = subjects(&checkout.run(&args, None, None).await.unwrap_or_default());
    let mut excluded = Vec::new();
    for other in &others.heads {
        let contained = other != head
            && other.bytes().all(|b| b.is_ascii_hexdigit())
            && matches!(
                checkout
                    .exit(&["merge-base", "--is-ancestor", other, head], None, None)
                    .await,
                Ok((0, _))
            );
        if contained {
            excluded.push(format!("^{other}"));
        }
    }
    let own = if excluded.is_empty() {
        all.clone()
    } else {
        args.extend(excluded.iter().map(String::as_str));
        subjects(&checkout.run(&args, None, None).await.unwrap_or_default())
    };
    let named = own
        .iter()
        .find(|subject| !others.subjects.contains(*subject))
        .or(own.first())
        .cloned();
    (named, all.into_iter().take(KEPT_SUBJECTS).collect())
}

/// The non-empty lines of `git log --format=%s`, each at most [`SUBJECT_MAX`] characters.
fn subjects(log: &str) -> Vec<String> {
    log.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.chars().take(SUBJECT_MAX).collect())
        .collect()
}

async fn numstat(checkout: &Checkout, from: &str, head: &str) -> AppResult<Vec<Value>> {
    let stats = checkout
        .listing(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--numstat",
            "--no-renames",
            "-z",
            from,
            head,
            "--",
        ])
        .await?;
    Ok(parse_stats(&stats))
}

pub(super) fn parse_stats(stats: &str) -> Vec<Value> {
    stats.split('\0').filter_map(|line| {
        let mut fields = line.splitn(3, '\t');
        let additions = fields.next()?;
        let deletions = fields.next()?;
        let path = fields.next()?;
        if path.is_empty() { return None; }
        Some(json!({"path":path,"status":"modified","additions":additions.parse::<u64>().unwrap_or(0),"deletions":deletions.parse::<u64>().unwrap_or(0)}))
    }).take(500).collect()
}

/// Whether a thread branch at `branch_head` moved past an approved `head` only by Studio's
/// own merge of its base: the merge worker then still lands `head`.
pub(in crate::source) async fn merged_onto(
    checkout: &Checkout,
    branch_head: &str,
    head: &str,
    base_branch: &str,
    thread: Uuid,
) -> bool {
    reconcile::merged_onto(checkout, branch_head, head, base_branch, thread).await
}

#[cfg(test)]
#[path = "our_git_tests.rs"]
pub(crate) mod integration_tests;

#[cfg(test)]
#[path = "our_git_follow_tests.rs"]
mod follow_tests;
#[cfg(test)]
#[path = "our_git_raise_tests.rs"]
mod raise_tests;
#[cfg(test)]
#[path = "our_git_rejected_tests.rs"]
mod rejected_tests;

#[cfg(test)]
#[path = "our_git_pool_tests.rs"]
mod pool_tests;

#[cfg(test)]
#[path = "our_git_landed_tests.rs"]
mod landed_tests;

#[cfg(test)]
mod tests {
    use super::*;
    /// A conflict says who acts next: the reader accepts the change, Studio's ask of the
    /// thread is under way, or the thread can't start again and the change is rejected.
    #[test]
    fn a_conflict_names_the_step_that_moves_the_change_on() {
        let paths = ["owner.rs".to_owned()];
        let said = |next: Next| (next.reason(), conflict_blocker("main", &paths, &next));
        for work in ["ready", "completed"] {
            assert!(Next::Accept(Some(work.into())).accepts());
            let (reason, text) = said(Next::Accept(Some(work.into())));
            assert_eq!(reason, "conflict");
            assert!(
                text.contains(
                    "in owner.rs. Accept the change, and Hamster starts the thread again"
                ),
                "{text}"
            );
        }
        assert!(!Next::Accept(Some("stopped".into())).accepts());
        assert!(
            !Next::Asked(Asked::Now).accepts(),
            "an accepted change is not accepted twice"
        );
        let (_, stopped) = said(Next::Accept(Some("stopped".into())));
        assert!(
            stopped.contains("takes no more messages. Reject the change and start the work again")
                && !stopped.contains("Accept the change"),
            "{stopped}"
        );
        let (reason, asked) = said(Next::Asked(Asked::Now));
        assert_eq!(reason, "resolving");
        assert!(
            asked.contains("Hamster asked the thread to merge main and resolve the conflicts"),
            "{asked}"
        );
        let (reason, unresolved) = said(Next::Asked(Asked::Before));
        assert_eq!(reason, "unresolved");
        assert!(
            unresolved.contains("finished without resolving them"),
            "{unresolved}"
        );
        let (reason, later) = said(Next::Asked(Asked::Later(
            "The thread failed. Open the thread and retry it.".into(),
        )));
        assert_eq!(reason, "unresolved");
        assert!(
            later.ends_with(
                "resolve the conflicts yet. The thread failed. Open the thread and retry it."
            ),
            "{later}"
        );
    }

    #[test]
    fn a_change_keeps_its_commit_subjects_as_one_line_each() {
        assert_eq!(
            subjects("\nfeat(studio): the thread page tells its story\nfix: review\n"),
            [
                "feat(studio): the thread page tells its story",
                "fix: review"
            ]
        );
        assert!(subjects("").is_empty());
        assert_eq!(subjects(&"a".repeat(300))[0].len(), 200);
    }
    #[test]
    fn file_stats_keep_spaces_and_binary_files() {
        let files = parse_stats("4\t2\tfile with spaces.rs\0-\t-\timage.png\0");
        assert_eq!(files[0]["path"], "file with spaces.rs");
        assert_eq!(files[0]["additions"], 4);
        assert_eq!(files[1]["additions"], 0);
    }
    #[test]
    fn a_raised_change_is_settled_with_its_merge_not_marked_stale() {
        let raised_change = project_submission(&json!({
            "id": Uuid::new_v4(),
            "thread": Uuid::new_v4(),
            "state": "pending",
            "head": "a".repeat(40),
            "sourceBranch": "maxtuzz/fix",
        }));
        let clean = Landing::Tree("tree".into());
        let conflict = Landing::Conflict(vec!["file.txt".into()]);
        assert!(matches!(
            placement(&raised_change, false, true, Some(&clean)),
            Placement::Raised(_)
        ));
        assert!(matches!(
            placement(&raised_change, false, true, Some(&conflict)),
            Placement::Raised(_)
        ));
        assert!(matches!(
            placement(&raised_change, false, true, Some(&Landing::Merged)),
            Placement::Raised(_)
        ));
        // No landing yet: do not clear approval. The caller reads the merge and calls again.
        assert!(matches!(
            placement(&raised_change, false, true, None),
            Placement::Same
        ));
        assert!(matches!(
            placement(&raised_change, true, false, None),
            Placement::Stale { head_moved: true }
        ));
        let mut thread_change = project_submission(&json!({
            "id": Uuid::new_v4(),
            "thread": Uuid::new_v4(),
            "state": "pending",
            "head": "b".repeat(40),
        }));
        assert!(matches!(
            placement(&thread_change, false, true, None),
            Placement::Stale { head_moved: false }
        ));
        stale(&mut thread_change, false).unwrap();
        assert!(!thread_change.can_approve && !thread_change.can_review);
    }

    #[test]
    fn a_submission_is_not_a_successful_build() {
        let change = project_submission(
            &json!({"id":Uuid::new_v4(),"thread":Uuid::new_v4(),"state":"pending","head":"a".repeat(40)}),
        );
        assert!(change.can_approve);
        assert!(change.checks.is_empty());
        assert_eq!(change.state, "pending");
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_thread_repositories_batches_all_threads_in_one_query() -> anyhow::Result<()> {
        studio_db::test_util::isolated("our_git_batch_repos", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO projects(id,org_id,slug,name) VALUES($1,$2,'batch-project','Batch project')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;

            let repo_id = Uuid::new_v4().to_string();
            let mut thread_ids = Vec::new();
            for i in 0..5 {
                let thread = Uuid::new_v4();
                thread_ids.push(thread);
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                    .bind(thread)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let repos = serde_json::to_value(vec![
                    RepositoryBinding {
                        provider: crate::source::Provider::OurGit,
                        repository_id: repo_id.clone(),
                        full_name: "acme/app".into(),
                        base_branch: "main".into(),
                        remote: Some("http://127.0.0.1/git/acme/app.git".into()),
                    },
                    RepositoryBinding {
                        provider: crate::source::Provider::Github,
                        repository_id: format!("gh-{i}"),
                        full_name: "acme/gh".into(),
                        base_branch: "main".into(),
                        remote: None,
                    },
                ])?;
                sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
                    .bind(thread)
                    .bind(project)
                    .bind(repos)
                    .execute(&pool)
                    .await?;
            }

            let empty = thread_repositories(&state.pool, org, project, &[]).await?;
            assert!(empty.is_empty());

            let batched = thread_repositories(&state.pool, org, project, &thread_ids).await?;
            assert_eq!(batched.len(), 5);
            for id in &thread_ids {
                let bindings = batched.get(id).expect("thread present").as_ref().unwrap();
                assert_eq!(bindings.len(), 1);
                assert_eq!(bindings[0].repository_id, repo_id);
                assert_eq!(bindings[0].provider, crate::source::Provider::OurGit);
            }
            Ok(())
        })
        .await
    }
}
