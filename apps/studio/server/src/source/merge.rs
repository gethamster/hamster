//! Reconcile durable Source approvals; managed Releases is never a prerequisite.
use super::{
    Provider,
    git::Checkout,
    landing::{Landing, landing},
    revisions::{self, Observation},
    submissions,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use sqlx::Row;
use uuid::Uuid;

pub async fn run(state: AppState) {
    // Approved merges never wait behind a slow pass over delivery threads.
    tokio::join!(
        merges(&state),
        current_threads(&state),
        super::export::run(&state),
        super::changes::our_git::patch::run_cleanup(&state)
    );
}

async fn merges(state: &AppState) {
    let mut ticks = tokio::time::interval(std::time::Duration::from_secs(2));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = reconcile(state).await {
            tracing::warn!(%error,"Our Git source merge remains pending");
        }
    }
}

/// Every 30 seconds, bring settled delivery threads up to date with their base.
async fn current_threads(state: &AppState) {
    let mut ticks = tokio::time::interval(std::time::Duration::from_secs(30));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = super::changes::reconcile_threads(state).await {
            tracing::warn!(%error, "Some delivery threads could not be brought up to date");
        }
    }
}

/// Merge one approved submission. The row is locked only to claim it and, at the end, to
/// write what happened: Git is fetched and pushed with no database connection held, so a
/// slow Our Git never holds the pool. The write applies only when the row is still what was
/// read; another replica that got there first wins, and its push lease kept the base right.
pub(super) async fn reconcile(state: &AppState) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let Some(row)=sqlx::query("SELECT s.*,p.org_id FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.state='approved' ORDER BY s.updated_at FOR UPDATE OF s SKIP LOCKED LIMIT 1")
        .fetch_optional(&mut *tx).await? else {return Ok(())};
    // Claimed: the next pick takes another approval first, so an unavailable repository
    // does not block approvals for the other repositories.
    sqlx::query("UPDATE source_submissions SET updated_at=now() WHERE id=$1")
        .bind(row.get::<Uuid, _>("id"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (id, inputs) = (row.get("id"), Inputs::of(&row));
    let write = reconcile_submission(state, row).await?;
    apply(state, id, &inputs, write).await
}

/// What the merge worker read from an approved row. Its write applies only while these hold.
pub(super) struct Inputs {
    pub head: String,
    pub merge: Option<String>,
}

impl Inputs {
    fn of(row: &sqlx::postgres::PgRow) -> Self {
        Self {
            head: row.get("head_sha"),
            merge: row.get("merge_sha"),
        }
    }
}

/// What to record for an approved submission after its Git work.
pub(super) enum Write {
    /// Keep this merge commit; it is pushed on the next tick.
    Keep(String),
    /// Hold the change, naming these conflicting paths.
    Hold(Vec<String>),
    /// Return the change for approval: the project enforces Verdict, and the change's Verdict
    /// no longer allows the merge.
    Refuse,
    /// The base already held the approved head before Studio merged it: the same work
    /// landed another way, so the change is recorded merged with no merge of its own.
    Landed,
    /// The merge commit is on the base: the change merged.
    Merged {
        project: Uuid,
        thread: Uuid,
        raised: bool,
    },
}

async fn reconcile_submission(state: &AppState, row: sqlx::postgres::PgRow) -> AppResult<Write> {
    let id: Uuid = row.get("id");
    let project: Uuid = row.get("project_id");
    let thread: Uuid = row.get("thread_id");
    let org = row.get("org_id");
    // A change raised from a member's branch is merged from that branch, never written to.
    let source_branch: Option<String> = row.get("source_branch");
    let binding = submissions::recorded_repository(
        state,
        org,
        project,
        thread,
        Some(row.get("repository_id")),
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    super::require_repository_access_in(
        &state.sharing_revision(),
        &mut tx,
        row.get("approved_by"),
        org,
        project,
        &binding,
        "git_merge",
    )
    .await?;
    submissions::require_live(&mut tx, org, project, &binding).await?;
    tx.commit().await?;
    let checkout = Checkout::fetch(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &submissions::branch(thread, source_branch.clone()),
    )
    .await?;
    let head: String = row.get("head_sha");
    let tree: String = row.get("tree_sha");
    let date: DateTime<Utc> = row.get("approved_at");
    let actual = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let merge: Option<String> = row.get("merge_sha");
    let Some(merge) = merge else {
        let current = checkout
            .run(&["rev-parse", "refs/heads/submission"], None, None)
            .await?;
        // A thread Studio brought up to date while the change was approved moved on only by
        // its own merge of the base; the approved head still lands as it is.
        let moved_on = current != head
            && (source_branch.is_some()
                || !super::changes::our_git::merged_onto(
                    &checkout,
                    &current,
                    &head,
                    &binding.base_branch,
                    thread,
                )
                .await);
        if moved_on {
            // A thread that moved on from a head its base already holds has nothing left
            // to merge for this change.
            let landed = checkout
                .exit(&["merge-base", "--is-ancestor", &head, &actual], None, None)
                .await?
                .0
                == 0;
            if landed {
                return Ok(Write::Landed);
            }
            return Ok(Write::Hold(Vec::new()));
        }
        // A base that moved after the change was frozen is merged with it, as long as the
        // two don't conflict: the approved head is what lands, whatever the base is now.
        return Ok(
            match commit(&checkout, &actual, &head, &tree, id, date).await? {
                // Commit identity is durable on this tick; push happens on the next.
                Built::Commit(merge) => Write::Keep(merge),
                Built::Landed => Write::Landed,
                Built::Held(paths) => Write::Hold(paths),
            },
        );
    };
    // A merge that landed before the base moved on is already applied.
    let applied = actual == merge
        || checkout
            .exit(
                &["merge-base", "--is-ancestor", &merge, &actual],
                None,
                None,
            )
            .await?
            .0
            == 0;
    if !applied {
        // Rebuild the merge on the base as it is now. The same base gives the same
        // commit. A base that moved since the merge was made gives a new commit, which is
        // kept on this tick and pushed on the next, like the first one.
        match commit(&checkout, &actual, &head, &tree, id, date).await? {
            Built::Held(paths) => return Ok(Write::Hold(paths)),
            Built::Landed => return Ok(Write::Landed),
            Built::Commit(rebuilt) if rebuilt != merge => return Ok(Write::Keep(rebuilt)),
            Built::Commit(_) => {}
        }
        // Every merge is pushed here, so this is the last read of its Verdict.
        let approver = row.get("approved_by");
        if super::changes::verdict_blocks_merge(state, approver, org, project, id, &head).await? {
            return Ok(Write::Refuse);
        }
        // The lease checks the base atomically. The commit's first parent is that base,
        // so the host's branch protections remain in force.
        checkout
            .run(
                &[
                    "push",
                    "--porcelain",
                    &format!(
                        "--force-with-lease=refs/heads/{}:{actual}",
                        binding.base_branch
                    ),
                    "origin",
                    &format!("{merge}:refs/heads/{}", binding.base_branch),
                ],
                None,
                None,
            )
            .await?;
        studio_identity::auth::bump_our_git_refs(&state.pool, &binding.full_name).await;
    }
    // The tree that landed: the approved head's own, or its merge with a base that moved.
    let landed = checkout
        .run(&["rev-parse", &format!("{merge}^{{tree}}")], None, None)
        .await
        .unwrap_or(tree);
    // Recording a landed commit again is a no-op, so this needs no lock.
    revisions::record(
        &state.pool,
        project,
        &Observation {
            provider: Provider::OurGit,
            repository_id: binding.repository_id.clone(),
            branch_ref: format!("refs/heads/{}", binding.base_branch),
            commit_sha: merge.clone(),
            tree_sha: landed,
            approval_reference: format!("our_git:{id}"),
            merged_at: date,
        },
    )
    .await?;
    Ok(Write::Merged {
        project,
        thread,
        raised: source_branch.is_some(),
    })
}

/// Record `write` for submission `id`, unless the row changed since `inputs` were read: then
/// another merge worker already recorded it, and this one does nothing.
pub(super) async fn apply(
    state: &AppState,
    id: Uuid,
    inputs: &Inputs,
    write: Write,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let unchanged: Option<Uuid> = sqlx::query_scalar("SELECT thread_id FROM source_submissions WHERE id=$1 AND state='approved' AND head_sha=$2 AND merge_sha IS NOT DISTINCT FROM $3 FOR UPDATE")
        .bind(id).bind(&inputs.head).bind(&inputs.merge).fetch_optional(&mut *tx).await?;
    let Some(submission_thread) = unchanged else {
        tracing::info!(%id, "Another merge worker recorded this approved change first");
        return Ok(());
    };
    let should_wake_export = !matches!(write, Write::Keep(_));
    let merged_thread = match &write {
        Write::Merged { thread, .. } => Some(*thread),
        Write::Landed | Write::Hold(_) | Write::Refuse => Some(submission_thread),
        Write::Keep(_) => None,
    };
    match write {
        Write::Keep(merge) => keep(&mut tx, id, &merge).await?,
        Write::Hold(paths) => hold(&mut tx, id, &paths).await?,
        Write::Refuse => {
            sqlx::query(
                "UPDATE source_submissions SET state='pending',approved_by=NULL,approved_at=NULL,merge_sha=NULL,updated_at=now() WHERE id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            // One entry per refused merge: a change can return more than once at one head.
            crate::thread_conversation::record_change_keyed(
                &mut tx,
                id,
                "updated",
                None,
                serde_json::json!({"returned": true}),
                inputs.merge.as_deref(),
            )
            .await?;
        }
        Write::Landed => {
            super::changes::our_git::landed::record(&mut tx, id).await?;
        }
        Write::Merged {
            project,
            thread,
            raised,
        } => {
            sqlx::query(
                "UPDATE source_submissions SET state='merged',updated_at=now() WHERE id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            let approver: Option<Uuid> =
                sqlx::query_scalar("SELECT approved_by FROM source_submissions WHERE id=$1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            crate::workspace::scope::clear_changes(&mut tx, &[id]).await?;
            crate::thread_conversation::record_change(&mut tx, id, "merged", approver).await?;
            // A member's raised branch is not the thread's delivery: its merge ends no work.
            if !raised {
                crate::team_work::end_merged_in_tx(
                    &mut tx,
                    project,
                    crate::team_work::MergedChange::Submission(thread),
                )
                .await?;
            }
        }
    }
    tx.commit().await?;
    if should_wake_export {
        super::export::wake();
    }
    if should_wake_export {
        crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
        if let Some(thread) = merged_thread {
            crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
        }
    }
    Ok(())
}
async fn keep(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    merge: &str,
) -> AppResult<()> {
    sqlx::query("UPDATE source_submissions SET merge_sha=$2,updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(merge)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
/// Hold an approved change. A raised change keeps the paths that conflict with its base on its
/// record, so its reads name them.
async fn hold(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    paths: &[String],
) -> AppResult<()> {
    sqlx::query("UPDATE source_submissions SET state='held',file_stats=CASE WHEN source_branch IS NOT NULL AND cardinality($2::text[])>0 THEN COALESCE(file_stats,'{}'::jsonb)||jsonb_build_object('conflicts',to_jsonb($2::text[])) ELSE file_stats END,updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(paths)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
/// What merging the approved head into the base gives.
enum Built {
    /// The merge commit to push.
    Commit(String),
    /// The head conflicts with the base in these paths: the change is held, and its read
    /// names why.
    Held(Vec<String>),
    /// The base already contains the head: there is nothing to merge.
    Landed,
}

/// The merge commit of `base` and the approved `head`. Its tree is the head's own when the
/// head contains the base, and their clean merge when the base moved on. The same inputs
/// always give the same commit.
async fn commit(
    checkout: &Checkout,
    base: &str,
    head: &str,
    tree: &str,
    id: Uuid,
    date: DateTime<Utc>,
) -> AppResult<Built> {
    let actual = checkout
        .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
        .await?;
    if actual != tree {
        return Err(AppError::Conflict("Approved source tree changed.".into()));
    }
    let landed = match landing(checkout, base, head).await? {
        Landing::Tree(landed) => landed,
        Landing::Merged => return Ok(Built::Landed),
        Landing::Conflict(paths) => return Ok(Built::Held(paths)),
    };
    checkout
        .run(
            &["commit-tree", &landed, "-p", base, "-p", head],
            Some(&format!("Merge approved Source submission {id}\n")),
            Some(&date.to_rfc3339()),
        )
        .await
        .map(Built::Commit)
}
