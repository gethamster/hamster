//! Bound-sandbox completion of one checks-only review attempt, and the end of checks whose
//! sandbox is deleted.
use super::*;
use crate::source::changes::verdict_refresh::{self, NO_SANDBOX, Target};
use std::time::Duration;

/// Whether completed `thread` has no sandbox left to run a check in, and so never will: it is
/// deleted, or the owner is about to delete it (`minion::want`) because it is known to be gone
/// (`preview::GONE`) or gave its place to a new thread (`capacity`). A stopped sandbox whose
/// wake only waits for a place is none of these, however long it waits. `requested` without a
/// sandbox is what an earlier Studio left behind (`settle_checks_without_sandbox`). Locks the
/// environment, so the answer holds until the caller commits.
pub(crate) async fn check_has_no_sandbox(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> Result<bool, sqlx::Error> {
    let none: Option<bool> = sqlx::query_scalar(&format!(
        "SELECT e.phase='retired' OR (e.phase='requested' AND e.sandbox_id IS NULL) \
         OR (e.phase IN ('suspended','lost') AND (e.retire_reason IS NOT NULL OR {})) \
         FROM team_delivery_environments e WHERE e.thread_id=$1 FOR UPDATE",
        preview::GONE
    ))
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(none == Some(true))
}

/// Ends each check of `threads` that still waits, because their sandbox is deleted. The caller
/// holds their environments. Checks that already say why they failed keep their reason.
pub(super) async fn end_waiting(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    threads: &[Uuid],
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE verdict_refresh_jobs j SET failure=$2,updated_at=now() FROM source_submissions s WHERE s.id=j.submission_id AND s.thread_id=ANY($1) AND j.failure IS NULL")
        .bind(threads)
        .bind(NO_SANDBOX)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// How long Studio waits before it tries a failed `settle` again.
const SETTLE_RETRY: Duration = Duration::from_secs(60);

/// Ends the checks that waited for a sandbox Studio never allows. Before a queued check looked
/// for its sandbox (`verdict_refresh::queue_current`), it asked for a new one when the old one
/// was deleted. Studio places none for completed work, so the thread stayed `requested` and its
/// check read "running" for ever. Studio runs this once after each start; a start that finds
/// none changes nothing. It is no migration, because the release build refuses one that
/// rewrites rows.
pub async fn settle_checks_without_sandbox(state: AppState) {
    loop {
        match settle(&state.pool).await {
            Ok(threads) => {
                if !threads.is_empty() {
                    tracing::info!(?threads, "Ended Verdict checks whose sandbox was deleted");
                }
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "Ending Verdict checks whose sandbox was deleted pending");
                tokio::time::sleep(SETTLE_RETRY).await;
            }
        }
    }
}

/// One pass, and the threads it changed. It takes a thread only when all three hold:
///
/// - its work is `completed`: work about to get a sandbox is `queued` before its environment
///   asks for one (`place_in_tx`, `base_conflict`), and only `completed` work is refused here;
/// - its environment is `requested`: a start under way is `starting`, a kept one `suspended`;
/// - its environment names no sandbox, so nothing is left to stop or delete.
///
/// Both rows are locked and read again under the lock, so work that starts again at the same
/// moment is left alone. If it starts right after, its delivery asks for a sandbox anew
/// (`minion::admission_ready`). Of the thread's checks only those without a result end.
pub(super) async fn settle(pool: &sqlx::PgPool) -> AppResult<Vec<Uuid>> {
    let mut tx = pool.begin().await?;
    let threads: Vec<Uuid> = sqlx::query_scalar(
        "SELECT e.thread_id FROM team_delivery_environments e \
         JOIN team_work w ON w.thread_id=e.thread_id \
         WHERE w.state='completed' AND e.phase='requested' AND e.sandbox_id IS NULL \
         ORDER BY e.thread_id FOR UPDATE OF w,e",
    )
    .fetch_all(&mut *tx)
    .await?;
    if threads.is_empty() {
        return Ok(threads);
    }
    sqlx::query("UPDATE team_delivery_environments SET phase='retired',updated_at=now() WHERE thread_id=ANY($1)")
        .bind(&threads)
        .execute(&mut *tx)
        .await?;
    end_waiting(&mut tx, &threads).await?;
    tx.commit().await?;
    Ok(threads)
}

/// Why the sandbox could not get the commit to check ready, as people read it on the change.
/// The sandbox names only the `cause`, never Git's own words, which can hold an address. An
/// agent from before causes names none.
fn checkout_failure(cause: Option<&str>) -> &'static str {
    match cause {
        Some("changed_files") => {
            "The delivery sandbox holds files that were never committed, so the check did not run. Hamster left them as they are. Someone must look at those files before the check can run."
        }
        Some("access") => {
            "The delivery sandbox was refused access to the repository, so it could not fetch the latest commit. Check that the person who started this work can read the repository. Then try again."
        }
        Some("credential") => {
            "The delivery sandbox had no sign-in for the repository, so it could not fetch the latest commit. Try again in a few minutes."
        }
        Some("fetch") => {
            "The delivery sandbox could not fetch the latest commit from the repository. Try again in a few minutes."
        }
        Some("git") => {
            "Git could not open the latest commit in the delivery sandbox, so the check did not run. Someone must look at the sandbox before the check can run."
        }
        _ => {
            "The review checkout could not be verified. Try again after checking repository access."
        }
    }
}

/// The repository refused the sandbox of work whose starter may read it: the sandbox had no
/// sign-in that the repository takes. Only the starter's access was looked up.
const NO_SIGN_IN: &str = "The delivery sandbox had no sign-in for the repository, so it could not fetch the latest commit. This is a fault in Hamster. The person who started this work can read the repository. You do not need to change anything.";

/// Whether the person who started the work may read the repository of `submission`. Only the
/// sandbox that reports its check waits for this.
async fn starter_reads(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding: &minion::Binding,
    submission: Uuid,
) -> AppResult<bool> {
    let (project, repository): (Uuid, Uuid) =
        sqlx::query_as("SELECT project_id,repository_id FROM source_submissions WHERE id=$1")
            .bind(submission)
            .fetch_one(&mut **tx)
            .await?;
    let (actor, org) = (binding.actor, binding.org);
    let read = crate::source::require_our_git_access_in(
        state, tx, actor, org, project, repository, "git_read",
    );
    match read.await {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) async fn complete(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<()> {
    let submission = id(args, "submissionId")?;
    let attempt = id(args, "attemptId")?;
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT j.running_head,j.running_freeze_id FROM verdict_refresh_jobs j \
         JOIN source_submissions s ON s.id=j.submission_id \
         WHERE s.thread_id=$1 AND j.submission_id=$2 AND j.running_attempt=$3 \
           AND j.running_binding=$4 FOR UPDATE OF s,j",
    )
    .bind(binding.thread)
    .bind(submission)
    .bind(attempt)
    .bind(binding.id)
    .fetch_optional(&mut **tx)
    .await?;
    let (head, freeze) =
        row.ok_or_else(|| AppError::Conflict("This Verdict check is no longer active.".into()))?;
    let target = Target { head, freeze };
    let record = &args["record"];
    if record.is_null() {
        let reason = match args["failure"].as_str() {
            Some("checkout") => match args["cause"].as_str() {
                Some("access") if starter_reads(state, tx, binding, submission).await? => {
                    NO_SIGN_IN
                }
                cause => checkout_failure(cause),
            },
            Some("interrupted") => verdict_refresh::INTERRUPTED,
            Some("freeze") => {
                "The original frozen contract is unavailable in the delivery sandbox."
            }
            _ => "The Verdict check could not run. Try again after checking the delivery sandbox.",
        };
        verdict_refresh::fail_claim(tx, submission, &target, attempt, reason).await?;
        return Ok(());
    }
    let directory = record["environment"]["workingDirectory"]
        .as_str()
        .unwrap_or_default();
    if record["operationId"] != format!("verdict-refresh:{attempt}")
        || record["command"][0] != "/sandbox/.system-agent/bin/oss-verdict"
        || record["command"][1] != "run"
        || record["command"][2] != "--contract"
        || record["revisions"][directory]["commit"] != target.head
        || record["revisions"][directory]["dirty"] != false
    {
        return Err(AppError::Conflict(
            "The Verdict evidence does not match the claimed review revision.".into(),
        ));
    }
    validation::record(tx, binding, record).await?;
    let trusted: Option<bool> = sqlx::query_scalar("SELECT environment->'verdictTrusted'='true'::jsonb FROM team_validation_runs WHERE thread_id=$1 AND operation_id=$2")
        .bind(binding.thread).bind(format!("verdict-refresh:{attempt}"))
        .fetch_optional(&mut **tx).await?;
    if trusted != Some(true) {
        verdict_refresh::fail_claim(
            tx,
            submission,
            &target,
            attempt,
            "The original frozen contract could not be verified.",
        )
        .await?;
    } else {
        verdict_refresh::finish_claim(tx, submission, &target, attempt).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::checkout_failure;

    /// Each cause the sandbox names reads differently, and an agent that names none, or one
    /// this Studio does not know, keeps the general words.
    #[test]
    fn a_checkout_failure_names_its_cause() {
        let general = checkout_failure(None);
        assert_eq!(checkout_failure(Some("later-cause")), general);
        let named: std::collections::BTreeSet<_> =
            ["changed_files", "access", "credential", "fetch", "git"]
                .into_iter()
                .map(|cause| checkout_failure(Some(cause)))
                .collect();
        assert_eq!(named.len(), 5);
        assert!(!named.contains(general));
        assert!(named.iter().all(|words| words.chars().count() <= 500));
    }
}
