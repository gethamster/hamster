use super::{AppError, AppResult, Change};
use crate::{
    AppState,
    source::{RepositoryBinding, git::Checkout, submissions},
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "our_git_metadata.rs"]
mod metadata;
#[path = "our_git_reconcile.rs"]
pub(super) mod reconcile;

pub(super) async fn recorded(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Change>> {
    let rows: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',s.id,'thread',s.thread_id,'head',s.head_sha,'base',s.base_sha,'merge',s.merge_sha,'state',s.state,'repositoryId',s.repository_id,'repository',g.full_name,'baseBranch',g.base_branch,'title',COALESCE(w.title,r.data->>'title',s.thread_id::text),'author',u.name,'url',(SELECT x.url FROM source_export_pulls x WHERE x.repository_id=s.repository_id AND x.thread_id=s.thread_id)) FROM source_submissions s JOIN projects p ON p.id=s.project_id JOIN resources r ON r.id=s.thread_id JOIN our_git_repositories g ON g.id=s.repository_id JOIN users u ON u.id=s.requested_by LEFT JOIN workspace_threads w ON w.id=s.thread_id WHERE s.project_id=$1 AND p.org_id=$2 ORDER BY s.updated_at DESC LIMIT 50")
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
    let results = list_threads(state, actor, org, project, threads).await;
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(item)
                if item.state != "merged"
                    && item.head_sha != item.base_sha.clone().unwrap_or_default() =>
            {
                if !changes.iter().any(|existing| {
                    existing.thread_id == item.thread_id
                        && existing.repository_id == item.repository_id
                        && existing.head_sha == item.head_sha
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
    for (thread, title) in threads {
        match submissions::repositories(state, org, project, thread).await {
            Ok(bindings) => {
                let mut tx = match state.pool.begin().await {
                    Ok(tx) => tx,
                    Err(error) => {
                        results.push(Err(error.into()));
                        continue;
                    }
                };
                for binding in bindings {
                    let access = crate::source::require_repository_access_in(
                        state, &mut tx, actor, org, project, &binding, "git_read",
                    )
                    .await;
                    match access {
                        Ok(()) => {}
                        Err(AppError::Forbidden | AppError::NotFound) => continue,
                        Err(error) => {
                            results.push(Err(error));
                            continue;
                        }
                    }
                    match submissions::require_live(&mut tx, org, project, &binding).await {
                        Ok(()) => {
                            if let Some((_, threads)) =
                                groups.iter_mut().find(|(repo, _)| *repo == binding)
                            {
                                threads.push((thread, title.clone()));
                            } else {
                                groups.push((binding, vec![(thread, title.clone())]));
                            }
                        }
                        Err(AppError::Forbidden) => {}
                        Err(error) => results.push(Err(error)),
                    }
                }
            }
            Err(error) => results.push(Err(error)),
        }
    }
    let fetched = stream::iter(groups)
        .map(|(binding, threads)| async move {
            tokio::time::timeout(std::time::Duration::from_secs(12), async {
                let ids: Vec<_> = threads.iter().map(|(id, _)| *id).collect();
                let mut branches = metadata::branches(&binding, &ids).await?;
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
    Change {
        id: format!("submission:{}", row["id"].as_str().unwrap_or_default()),
        provider: "our_git".into(),
        title: text(row, "title"),
        repository_id: text(row, "repositoryId"),
        repository: text(row, "repository"),
        branch: format!("threads/{}", row["thread"].as_str().unwrap_or_default()),
        base_branch: text(row, "baseBranch"),
        head_sha: text(row, "head"),
        base_sha: Some(text(row, "base")),
        thread_id: thread,
        // The copy of this change as a pull request on the export target's host.
        url: row["url"].as_str().map(str::to_owned),
        author: row["author"].as_str().map(str::to_owned),
        state: state.into(),
        merge_sha: row["merge"].as_str().map(str::to_owned),
        blockers: if state == "held" {
            vec!["The base branch moved after approval. Studio brings the thread up to date and returns it for approval unless the two conflict.".into()]
        } else {
            Vec::new()
        },
        can_review: state == "pending",
        can_approve: state == "pending",
        can_reject: matches!(state, "pending" | "held"),
        latest_change_id: None,
        held_reason: None,
        checks: Vec::new(),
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
    let row: Value = sqlx::query_scalar("SELECT jsonb_build_object('id',s.id,'thread',s.thread_id,'head',s.head_sha,'base',s.base_sha,'merge',s.merge_sha,'state',s.state,'repositoryId',s.repository_id,'repository',g.full_name,'baseBranch',g.base_branch,'title',COALESCE(w.title,r.data->>'title',s.thread_id::text),'author',u.name,'url',(SELECT x.url FROM source_export_pulls x WHERE x.repository_id=s.repository_id AND x.thread_id=s.thread_id)) FROM source_submissions s JOIN projects p ON p.id=s.project_id JOIN resources r ON r.id=s.thread_id JOIN our_git_repositories g ON g.id=s.repository_id JOIN users u ON u.id=s.requested_by LEFT JOIN workspace_threads w ON w.id=s.thread_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3")
        .bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    Ok(project_submission(&row))
}

/// What became of a held change whose reader asked Studio to bring its thread up to date.
enum Hold {
    /// The thread now contains its base, at this merge commit.
    Released(String),
    /// Still held: the reason, and the blocker that says what happens next.
    Kept(Option<(&'static str, String)>),
}

/// Bring a held change's thread up to date for the reader who is waiting on it. `checkout`
/// holds the base and the thread, and comes back with the merge commit when one was made.
async fn release(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    binding: &RepositoryBinding,
    checkout: Checkout,
) -> (Option<Checkout>, Hold) {
    let base = &binding.base_branch;
    let (checkout, update) =
        reconcile::bring_up_to_date_now(state, org, project, thread, binding, checkout).await;
    let hold = match update {
        Ok(reconcile::Update::Tried(reconcile::Merge::Clean { commit, .. })) => {
            Hold::Released(commit)
        }
        Ok(reconcile::Update::Tried(reconcile::Merge::Conflict(paths))) => {
            // Finished work takes no more messages, so only open work can be asked to merge.
            let finished =
                sqlx::query_scalar::<_, String>("SELECT state FROM team_work WHERE thread_id=$1")
                    .bind(thread)
                    .fetch_optional(&state.pool)
                    .await
                    .is_ok_and(|work| matches!(work.as_deref(), Some("completed" | "stopped")));
            Hold::Kept(Some(("conflict", conflict_blocker(base, &paths, finished))))
        }
        Ok(reconcile::Update::Working) => Hold::Kept(Some((
            "working",
            format!(
                "{base} moved after this thread started. Studio brings the thread up to date when its current turn ends."
            ),
        ))),
        // An approved submission belongs to the merge worker, which holds or lands it.
        Ok(reconcile::Update::Tried(reconcile::Merge::Current | reconcile::Merge::Merged)) => {
            Hold::Kept(None)
        }
        Err(error) => {
            tracing::warn!(%thread, %error, "A held thread could not be brought up to date for its reader");
            Hold::Kept(Some((
                "unavailable",
                format!(
                    "{base} moved after this thread started, and Studio could not bring the thread up to date. Refresh to try again."
                ),
            )))
        }
    };
    (checkout, hold)
}

fn kept(mut change: Change, reason: &str, blocker: String) -> Change {
    change.held_reason = Some(reason.into());
    change.blockers = vec![blocker];
    change
}

pub(super) async fn submission(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    detail: bool,
) -> AppResult<Change> {
    let mut change = recorded_submission(state, org, project, id).await?;
    // A held submission waits for nothing its reader can do, so the read brings its thread
    // up to date and returns it for approval instead of leaving that to the next pass.
    if detail
        && change.state == "held"
        && let Some(thread) = change.thread_id
        && let Ok(repository) = change.repository_id.parse::<Uuid>()
        && let Ok(binding) =
            submissions::repository(state, org, project, thread, Some(repository)).await
        && let Some(remote) = binding.remote.as_deref()
        && let Some(checkout) =
            Checkout::fetch_if_exists(remote, &binding.base_branch, &change.branch).await?
    {
        match release(state, org, project, thread, &binding, checkout)
            .await
            .1
        {
            Hold::Released(_) => change = recorded_submission(state, org, project, id).await?,
            Hold::Kept(Some((reason, blocker))) => change = kept(change, reason, blocker),
            Hold::Kept(None) => {}
        }
    }
    // A rejected change's thread branch is retired; its record stands without a diff.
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
        let checkout = Checkout::fetch(
            binding.remote.as_deref().ok_or(AppError::Forbidden)?,
            &binding.base_branch,
            &change.branch,
        )
        .await?;
        attach_diff(&mut change, &checkout).await?;
        let current_base = checkout
            .run(&["rev-parse", "refs/heads/base"], None, None)
            .await?;
        let current_head = checkout
            .run(&["rev-parse", "refs/heads/submission"], None, None)
            .await?;
        if change.state == "pending"
            && (current_head != change.head_sha || Some(&current_base) != change.base_sha.as_ref())
        {
            change.can_approve = false;
            change.can_review = false;
            change.latest_change_id = Some(format!(
                "thread:{}:{}",
                change.thread_id.ok_or(AppError::NotFound)?,
                change.repository_id
            ));
            change.blockers.push(
                "Source changed since this review was submitted. Review the new revision.".into(),
            );
        }
    }
    Ok(change)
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
    if !detail || change.state != "held" {
        return Ok(change);
    }
    // A held change can be neither reviewed nor submitted, so the read brings the thread
    // up to date itself instead of leaving its reader to wait for the next pass.
    match release(state, org, project, thread, &binding, checkout).await {
        (Some(checkout), Hold::Released(commit)) => {
            read_thread(&checkout, binding, thread, title, &commit, true).await
        }
        (_, Hold::Kept(Some((reason, blocker)))) => Ok(kept(change, reason, blocker)),
        _ => Ok(change),
    }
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

/// A held thread that can't be brought up to date: where it conflicts and what to do next.
fn conflict_blocker(base_branch: &str, paths: &[String], finished: bool) -> String {
    let listed = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    let more = paths.len().saturating_sub(5);
    let where_ = match (listed.is_empty(), more) {
        (true, _) => String::new(),
        (false, 0) => format!(" in {listed}"),
        (false, more) => format!(" in {listed} and {more} more"),
    };
    if finished {
        return format!(
            "This thread conflicts with the current {base_branch}{where_}. The thread has finished and takes no more messages. Reject the change and start the work again in a new thread."
        );
    }
    format!(
        "This thread conflicts with the current {base_branch}{where_}. Ask the thread to merge {base_branch}, resolve the conflicts and push again, or reject the change."
    )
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
        merge_sha: None,
        blockers: Vec::new(),
        can_review: true,
        can_approve: false,
        can_reject: true,
        latest_change_id: None,
        held_reason: None,
        checks: Vec::new(),
        files: None,
        diff: None,
    };
    match branch.state {
        metadata::State::Merged => {
            change.state = "merged".into();
            change.can_review = false;
            change.can_reject = false;
        }
        metadata::State::Held => {
            change.state = "held".into();
            change.can_review = false;
            change.blockers.push(format!(
                "{} moved after this thread started. Studio brings the thread up to date automatically unless they conflict.",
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
    let current = change.base_sha.as_deref().ok_or(AppError::NotFound)?;
    let merge_base = checkout
        .run(&["merge-base", current, &change.head_sha], None, None)
        .await?;
    let base = merge_base.as_str();
    let diff = checkout
        .run(
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                base,
                &change.head_sha,
                "--",
            ],
            None,
            None,
        )
        .await?;
    let stats = checkout
        .run(
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--numstat",
                "--no-renames",
                "-z",
                base,
                &change.head_sha,
                "--",
            ],
            None,
            None,
        )
        .await?;
    change.files = Some(parse_stats(&stats));
    change.diff = Some(diff);
    Ok(())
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

#[cfg(test)]
#[path = "our_git_tests.rs"]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::*;
    /// Finished work takes no more messages, so its conflict is not something to ask it about.
    #[test]
    fn a_conflict_names_a_step_the_thread_can_still_take() {
        let paths = ["owner.rs".to_owned()];
        let open = conflict_blocker("main", &paths, false);
        assert!(
            open.contains("in owner.rs. Ask the thread to merge main"),
            "{open}"
        );
        let finished = conflict_blocker("main", &paths, true);
        assert!(
            finished.contains("takes no more messages. Reject the change and start the work again"),
            "{finished}"
        );
    }

    #[test]
    fn file_stats_keep_spaces_and_binary_files() {
        let files = parse_stats("4\t2\tfile with spaces.rs\0-\t-\timage.png\0");
        assert_eq!(files[0]["path"], "file with spaces.rs");
        assert_eq!(files[0]["additions"], 4);
        assert_eq!(files[1]["additions"], 0);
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
}
