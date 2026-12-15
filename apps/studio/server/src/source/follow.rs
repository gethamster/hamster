//! A change raised from a member's branch follows that branch (decision ee25dd77, rule 3.5).
//! When the branch of a pending or held change moves, by a fast-forward or by a push that
//! rewrote its history, the same change moves to the new head by itself: its id, title and
//! description stay, its diff, counts and merge check are read at the new head, and an
//! approval of the earlier head is dropped. Its reviewers and the thread's followers hear of
//! it once per head. A deleted branch leaves the change where it was. Studio still never
//! writes to the branch, and approval still names the exact head (`submissions::approve_as`).
use super::{git::Checkout, raise, submissions};
use crate::{AppState, error::AppResult};
use serde_json::json;
use uuid::Uuid;

/// What a change was at before it followed its branch.
#[derive(sqlx::FromRow)]
struct Open {
    thread: Uuid,
    requested_by: Uuid,
    repository: Uuid,
    branch: String,
    head: String,
    subject: Option<String>,
    subject_from: Option<String>,
}

/// Move raised change `id` to the head its branch has now, when the change is pending or held
/// and its branch moved. Returns whether it moved. A branch that is gone, that holds no commits
/// beyond its base any more, or that cannot be read leaves the change as it is.
pub(crate) async fn follow(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<bool> {
    let open: Option<Open> = sqlx::query_as("SELECT s.thread_id AS thread,s.requested_by,s.repository_id AS repository,s.source_branch AS branch,s.head_sha AS head,s.file_stats->>'subject' AS subject,s.file_stats->>'subjectFrom' AS subject_from FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3 AND p.archived_at IS NULL AND s.state IN ('pending','held') AND s.source_branch IS NOT NULL")
        .bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?;
    let Some(open) = open else {
        return Ok(false);
    };
    let binding =
        submissions::repository(state, org, project, open.thread, Some(open.repository)).await?;
    let Some(remote) = binding.remote.as_deref() else {
        return Ok(false);
    };
    let Some(checkout) =
        Checkout::fetch_if_exists(remote, &binding.base_branch, &open.branch).await?
    else {
        // A deleted branch keeps its change at the head it had.
        return Ok(false);
    };
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/submission"], None, None)
        .await?;
    if head == open.head {
        return Ok(false);
    }
    // A fast-forward keeps the earlier head in the branch; a rewrite (a force push) does not,
    // and its earlier head may not even be fetched.
    let rewritten = !matches!(
        checkout
            .exit(
                &["merge-base", "--is-ancestor", &open.head, &head],
                None,
                None
            )
            .await,
        Ok((0, _))
    );
    let others =
        super::changes::our_git::others(state, open.thread, open.repository, &open.branch).await?;
    // The raiser's own title stays; a change named by its commits is named by them again.
    let title = open
        .subject
        .as_deref()
        .filter(|_| open.subject_from.as_deref() == Some(super::changes::our_git::RAISER));
    let frozen = match raise::freeze_in(
        state,
        &binding,
        &open.branch,
        &checkout,
        (base, head),
        &others,
        title,
    )
    .await
    {
        Ok(frozen) => frozen,
        Err(error) => {
            tracing::info!(%id, %error, "A raised change did not follow its branch");
            return Ok(false);
        }
    };
    // Trial merges take the same mirror lease.
    drop(checkout);
    let moved = record(state, id, &open.head, rewritten, frozen).await?;
    if moved {
        crate::workspace::scope::on_raise(state, open.requested_by, org, project, open.thread, id)
            .await;
    }
    Ok(moved)
}

/// Write the change at its new head, once: only when it is still open at `previous`, so two
/// readers that saw the same push record one move. Drops an approval of the earlier head and
/// tells its reviewers and the thread's followers.
async fn record(
    state: &AppState,
    id: Uuid,
    previous: &str,
    rewritten: bool,
    frozen: raise::Frozen,
) -> AppResult<bool> {
    let mut tx = state.pool.begin().await?;
    let thread_id: Option<Uuid> = sqlx::query_scalar("UPDATE source_submissions SET head_pushed_at=now(),base_sha=$3,head_sha=$4,tree_sha=$5,state=$6,file_stats=$7,merge_sha=NULL,approved_by=NULL,approved_at=NULL,updated_at=now() WHERE id=$1 AND head_sha=$2 AND state IN ('pending','held') AND source_branch IS NOT NULL RETURNING thread_id")
        .bind(id).bind(previous).bind(&frozen.base).bind(&frozen.head).bind(&frozen.tree)
        .bind(frozen.state).bind(&frozen.file_stats)
        .fetch_optional(&mut *tx).await?;
    let Some(thread_id) = thread_id else {
        return Ok(false);
    };
    crate::thread_conversation::record_change_moved(&mut tx, id, previous, rewritten).await?;
    tx.commit().await?;
    super::export::wake();
    crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
    Ok(true)
}

/// The refusal to approve a raised change at a head it has moved past: it names the head to
/// approve now, and the call that approves it.
pub(crate) fn moved_on(id: Uuid, branch: &str, head: &str) -> crate::error::AppError {
    crate::error::AppError::ConflictWithRecovery {
        message: format!("{branch} moved to {head}. Approve that head."),
        recovery: format!(
            "Read the change again to see what changed, then approve submission:{id} at head {head}."
        ),
    }
}

/// The heads a change was at before its current one, oldest first, from its thread
/// conversation, which records each head it was raised at or moved to once. `rewritten` says
/// the push that moved the change off that head rewrote the branch's history.
pub(crate) async fn previous_heads(
    state: &AppState,
    org: Uuid,
    id: Uuid,
    current: &str,
) -> AppResult<Vec<serde_json::Value>> {
    let rows: Vec<(String, bool, chrono::DateTime<chrono::Utc>)> = sqlx::query_as("SELECT data->>'headSha',bool_or(COALESCE((data->>'rewritten')::boolean,false)),min(created_at) FROM thread_activity WHERE org_id=$1 AND subject_kind='change' AND subject_id=$2 AND data->>'state' IN ('raised','updated') AND data ? 'headSha' GROUP BY 1 ORDER BY 3 LIMIT 100")
        .bind(org)
        .bind(format!("submission:{id}"))
        .fetch_all(&state.pool)
        .await?;
    Ok(heads(rows, current))
}

/// [`previous_heads`] from the recorded heads, oldest first, each with whether a push rewrote
/// history to reach it.
fn heads(
    rows: Vec<(String, bool, chrono::DateTime<chrono::Utc>)>,
    current: &str,
) -> Vec<serde_json::Value> {
    rows.iter()
        .enumerate()
        .filter(|(_, (head, _, _))| head != current)
        .map(|(index, (head, _, at))| {
            let rewritten = rows.get(index + 1).is_some_and(|(_, rewrote, _)| *rewrote);
            json!({"headSha": head, "at": at, "rewritten": rewritten})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_heads_say_which_push_rewrote_history() {
        let at = chrono::Utc::now();
        let rows = vec![
            ("a".to_owned(), false, at),
            ("b".to_owned(), false, at),
            ("c".to_owned(), true, at),
        ];
        let listed = heads(rows, "c");
        assert_eq!(listed.len(), 2);
        assert_eq!(
            (
                listed[0]["headSha"].as_str(),
                listed[0]["rewritten"].as_bool()
            ),
            (Some("a"), Some(false))
        );
        assert_eq!(
            (
                listed[1]["headSha"].as_str(),
                listed[1]["rewritten"].as_bool()
            ),
            (Some("b"), Some(true))
        );
    }

    #[test]
    fn a_stale_approval_names_the_head_to_approve() {
        let id = Uuid::nil();
        match moved_on(id, "max/x", "abc") {
            crate::error::AppError::ConflictWithRecovery { message, recovery } => {
                assert_eq!(message, "max/x moved to abc. Approve that head.");
                assert!(recovery.contains("at head abc"), "{recovery}");
            }
            other => panic!("{other:?}"),
        }
    }
}
