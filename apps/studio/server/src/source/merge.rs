//! Reconcile durable Source approvals; managed Releases is never a prerequisite.
use super::{
    Provider,
    git::Checkout,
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
        super::export::run(&state)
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

pub(super) async fn reconcile(state: &AppState) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let Some(row)=sqlx::query("SELECT s.*,p.org_id FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.state='approved' ORDER BY s.updated_at FOR UPDATE OF s SKIP LOCKED LIMIT 1")
        .fetch_optional(&mut *tx).await? else {return Ok(())};
    let id: Uuid = row.get("id");
    match reconcile_submission(state, &mut tx, row).await {
        Ok(()) => tx.commit().await.map_err(Into::into),
        Err(error) => {
            tx.rollback().await?;
            // An unavailable repository must not block approvals for the other
            // repositories. Keep the approved inputs so this one can retry.
            sqlx::query(
                "UPDATE source_submissions SET updated_at=now() WHERE id=$1 AND state='approved'",
            )
            .bind(id)
            .execute(&state.pool)
            .await?;
            Err(error)
        }
    }
}

async fn reconcile_submission(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: sqlx::postgres::PgRow,
) -> AppResult<()> {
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
    super::require_repository_access_in(
        state,
        tx,
        row.get("approved_by"),
        org,
        project,
        &binding,
        "git_merge",
    )
    .await?;
    submissions::require_live(tx, org, project, &binding).await?;
    let checkout = Checkout::fetch(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &submissions::branch(thread, source_branch.clone()),
    )
    .await?;
    let base: String = row.get("base_sha");
    let head: String = row.get("head_sha");
    let tree: String = row.get("tree_sha");
    let date: DateTime<Utc> = row.get("approved_at");
    let actual = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let merge: Option<String> = row.get("merge_sha");
    if let Some(merge) = merge {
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
            if actual != base {
                hold(tx, id).await?;
                return Ok(());
            }
            let rebuilt = commit(&checkout, &base, &head, &tree, id, date).await?;
            if rebuilt != merge {
                return Err(AppError::Conflict(
                    "Retained merge identity does not match its approved inputs.".into(),
                ));
            }
            // The lease checks the approved base atomically. The commit is a
            // fast-forward, so the host's branch protections remain in force.
            checkout
                .run(
                    &[
                        "push",
                        "--porcelain",
                        &format!(
                            "--force-with-lease=refs/heads/{}:{base}",
                            binding.base_branch
                        ),
                        "origin",
                        &format!("{merge}:refs/heads/{}", binding.base_branch),
                    ],
                    None,
                    None,
                )
                .await?;
        }
        revisions::record(
            &state.pool,
            project,
            &Observation {
                provider: Provider::OurGit,
                repository_id: binding.repository_id.clone(),
                branch_ref: format!("refs/heads/{}", binding.base_branch),
                commit_sha: merge.clone(),
                tree_sha: tree,
                approval_reference: format!("our_git:{id}"),
                merged_at: date,
            },
        )
        .await?;
        sqlx::query("UPDATE source_submissions SET state='merged',updated_at=now() WHERE id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        let approver: Option<Uuid> =
            sqlx::query_scalar("SELECT approved_by FROM source_submissions WHERE id=$1")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        crate::thread_conversation::record_change(tx, id, "merged", approver).await?;
        // A member's raised branch is not the thread's delivery: its merge ends no work.
        if source_branch.is_none() {
            crate::team_work::end_merged_in_tx(
                tx,
                project,
                crate::team_work::MergedChange::Submission(thread),
            )
            .await?;
        }
    } else {
        if actual != base {
            hold(tx, id).await?;
            return Ok(());
        }
        let current = checkout
            .run(&["rev-parse", "refs/heads/submission"], None, None)
            .await?;
        if current != head {
            hold(tx, id).await?;
            return Ok(());
        }
        let merge = commit(&checkout, &base, &head, &tree, id, date).await?;
        // Commit identity is durable on this tick; push happens on the next.
        sqlx::query("UPDATE source_submissions SET merge_sha=$2,updated_at=now() WHERE id=$1")
            .bind(id)
            .bind(merge)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
async fn hold(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE source_submissions SET state='held',updated_at=now() WHERE id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
async fn commit(
    checkout: &Checkout,
    base: &str,
    head: &str,
    tree: &str,
    id: Uuid,
    date: DateTime<Utc>,
) -> AppResult<String> {
    checkout
        .run(&["merge-base", "--is-ancestor", base, head], None, None)
        .await?;
    let actual = checkout
        .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
        .await?;
    if actual != tree {
        return Err(AppError::Conflict("Approved source tree changed.".into()));
    }
    checkout
        .run(
            &["commit-tree", tree, "-p", base, "-p", head],
            Some(&format!("Merge approved Source submission {id}\n")),
            Some(&date.to_rfc3339()),
        )
        .await
}
