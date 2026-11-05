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
    let mut ticks = tokio::time::interval(std::time::Duration::from_secs(2));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = reconcile(&state).await {
            tracing::warn!(%error,"Our Git source merge remains pending");
        }
    }
}

pub(super) async fn reconcile(state: &AppState) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let Some(row)=sqlx::query("SELECT s.*,p.org_id FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.state='approved' ORDER BY s.updated_at FOR UPDATE OF s SKIP LOCKED LIMIT 1")
        .fetch_optional(&mut *tx).await? else {return Ok(())};
    let id: Uuid = row.get("id");
    let project: Uuid = row.get("project_id");
    let thread: Uuid = row.get("thread_id");
    let binding = submissions::repository(state, row.get("org_id"), project, thread).await?;
    let checkout = Checkout::fetch(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &format!("threads/{thread}"),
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
        if actual != merge {
            if actual != base {
                hold(&mut tx, id).await?;
                tx.commit().await?;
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
            .execute(&mut *tx)
            .await?;
        // The merged commit is the new default branch: rebuild the project's
        // snapshot (or start one when the merge holds a recipe).
        let has_recipe = checkout
            .run(
                &["cat-file", "-e", &format!("{merge}:{}", super::RECIPE)],
                None,
                None,
            )
            .await
            .is_ok();
        if let Err(error) = crate::project_snapshots::source_changed(
            &state.pool,
            project,
            &binding.repository_id,
            &merge,
            has_recipe,
        )
        .await
        {
            tracing::warn!(%error, %project, "snapshot rebuild was not queued after a merge");
        }
    } else {
        if actual != base {
            hold(&mut tx, id).await?;
            tx.commit().await?;
            return Ok(());
        }
        let current = checkout
            .run(&["rev-parse", "refs/heads/submission"], None, None)
            .await?;
        if current != head {
            hold(&mut tx, id).await?;
            tx.commit().await?;
            return Ok(());
        }
        let merge = commit(&checkout, &base, &head, &tree, id, date).await?;
        // Commit identity is durable on this tick; push happens on the next.
        sqlx::query("UPDATE source_submissions SET merge_sha=$2,updated_at=now() WHERE id=$1")
            .bind(id)
            .bind(merge)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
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
