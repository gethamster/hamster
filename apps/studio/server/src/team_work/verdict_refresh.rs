//! Bound-sandbox completion of one checks-only review attempt.
use super::*;
use crate::source::changes::verdict_refresh::{self, Target};

pub(super) async fn complete(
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
            Some("checkout") => {
                "The review checkout could not be verified. Try again after checking repository access."
            }
            Some("interrupted") => "The Verdict check was interrupted. Try again.",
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
