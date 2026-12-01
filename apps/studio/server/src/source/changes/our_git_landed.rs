//! Open changes whose exact head is already on their base branch.
//!
//! The same work can land through another submission of its thread, or through a merge
//! outside Studio. The first change then has nothing left to merge, review or reject, so it
//! is recorded merged and leaves the changes that wait on a person. Submitting and raising
//! refuse a head the base already holds, so an open change reaches this state only after it
//! was opened.
use super::metadata;
use crate::{AppState, error::AppResult, source::submissions};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use uuid::Uuid;

/// Record the open submission `id` merged: its head is on its base. Returns whether it was
/// still open. A thread's own submission ends the thread's work as a merge does; a change a
/// member raised from their branch ends none.
pub(in crate::source) async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> AppResult<bool> {
    record_with(tx, id, serde_json::Value::Null).await
}

/// The change that already carried the content of the open submission `id`, when one merged
/// before it: the latest other merged change of its repository.
pub(super) async fn carrier(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar("SELECT c.id FROM source_submissions s JOIN source_submissions c ON c.repository_id=s.repository_id AND c.id<>s.id AND c.state='merged' WHERE s.id=$1 ORDER BY c.updated_at DESC LIMIT 1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?)
}

/// Record the open submission `id` merged with nothing left to merge: bringing it up to date
/// left an empty diff against its base, so its content reached the base through another
/// change. The entry on its thread carries a note that names that change.
pub(super) async fn record_emptied(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> AppResult<bool> {
    let note = match carrier(tx, id).await? {
        Some(other) => format!(
            "Nothing left to merge: the base branch already holds this change's content, carried by submission:{other}."
        ),
        None => {
            "Nothing left to merge: the base branch already holds this change's content.".into()
        }
    };
    record_with(tx, id, serde_json::json!({"note": note})).await
}

async fn record_with(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    extra: serde_json::Value,
) -> AppResult<bool> {
    let row: Option<(Uuid, Uuid, bool, Option<Uuid>)> = sqlx::query_as("UPDATE source_submissions SET state='merged',file_stats=file_stats-'conflicts',updated_at=now() WHERE id=$1 AND state IN ('pending','held','approved') RETURNING project_id,thread_id,source_branch IS NOT NULL,approved_by")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some((project, thread, raised, approver)) = row else {
        return Ok(false);
    };
    crate::thread_conversation::record_change_with(tx, id, "merged", approver, extra).await?;
    if !raised {
        crate::team_work::end_merged_in_tx(
            tx,
            project,
            crate::team_work::MergedChange::Submission(thread),
        )
        .await?;
    }
    tracing::info!(%id, %thread, "Recorded an open change merged: its head is already on its base");
    Ok(true)
}

/// An open change the pass reads.
#[derive(sqlx::FromRow)]
struct Open {
    id: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
    head: String,
}

/// The base tip each open change was last found missing from, so a pass reads it again only
/// after the base moves.
static CHECKED: LazyLock<Mutex<HashMap<Uuid, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn checked(id: Uuid, base: &str) -> bool {
    CHECKED
        .lock()
        .is_ok_and(|all| all.get(&id).is_some_and(|seen| seen == base))
}

fn remember(id: Uuid, base: &str) {
    if let Ok(mut all) = CHECKED.lock() {
        if all.len() >= 4096 {
            all.clear();
        }
        all.insert(id, base.to_owned());
    }
}

/// One pass over every open change of an active project: each whose head its base already
/// holds is recorded merged. Read from commit metadata, without a checkout. A repository
/// that can't be read leaves its changes for the next pass.
pub(super) async fn pass(state: &AppState) -> AppResult<()> {
    let open: Vec<Open> = sqlx::query_as("SELECT s.id,p.org_id AS org,s.project_id AS project,s.thread_id AS thread,s.repository_id AS repository,s.head_sha AS head FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.state IN ('pending','held') AND p.archived_at IS NULL ORDER BY s.repository_id,s.updated_at DESC")
        .fetch_all(&state.pool)
        .await?;
    for repository in open.chunk_by(|a, b| a.repository == b.repository) {
        if let Err(error) = settle(state, repository).await {
            tracing::debug!(repository = %repository[0].repository, %error, "Open changes could not be compared with their base");
        }
    }
    Ok(())
}

/// Settle the open changes of one repository.
async fn settle(state: &AppState, open: &[Open]) -> AppResult<()> {
    let first = &open[0];
    let binding = submissions::repository(
        state,
        first.org,
        first.project,
        first.thread,
        Some(first.repository),
    )
    .await?;
    let tip = metadata::heads(&binding, &[binding.base_branch.as_str()]).await?;
    let Some(base) = tip.get(&binding.base_branch) else {
        return Ok(());
    };
    let heads: HashMap<Uuid, String> = open
        .iter()
        .filter(|change| !checked(change.id, base))
        .map(|change| (change.id, change.head.clone()))
        .collect();
    if heads.is_empty() {
        return Ok(());
    }
    // One head the history can't place leaves the others to be read on their own.
    let found = match metadata::commits(&state.pool, &binding, heads.clone()).await {
        Ok(found) => found,
        Err(_) => {
            let mut found = HashMap::new();
            for (id, head) in heads {
                if let Ok(one) =
                    metadata::commits(&state.pool, &binding, HashMap::from([(id, head)])).await
                {
                    found.extend(one);
                }
            }
            found
        }
    };
    for (id, branch) in found {
        if branch.state != metadata::State::Merged {
            remember(id, &branch.base);
            continue;
        }
        let mut tx = state.pool.begin().await?;
        let unchanged: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM source_submissions WHERE id=$1 AND head_sha=$2 FOR UPDATE",
        )
        .bind(id)
        .bind(&branch.head)
        .fetch_optional(&mut *tx)
        .await?;
        if unchanged.is_some() {
            record(&mut tx, id).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}
