//! Coordination of checks-only Verdict work for one review.
//!
//! A running check cannot be cancelled safely: its evidence remains historical. Requests
//! received during it collapse into one desired head, which is reconsidered when it ends.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub head: String,
    pub freeze: String,
}

#[derive(Default, Debug)]
pub(super) struct Lifecycle {
    running: Option<Target>,
    desired: Option<Target>,
}

impl Lifecycle {
    /// Record the latest requested target. Closed reviews never retain queued work.
    pub fn request(&mut self, review_open: bool, target: Target) -> Option<Target> {
        if !review_open {
            self.desired = None;
            return None;
        }
        if self.running.as_ref() == Some(&target) {
            // A return to the running head supersedes an intermediate request too.
            self.desired = None;
            return None;
        }
        if self.running.is_some() {
            self.desired = Some(target);
            return None;
        }
        self.running = Some(target.clone());
        Some(target)
    }

    /// Finish only the actual running target; stale completions cannot release another job.
    pub fn finish(&mut self, review_open: bool, target: &Target) -> Option<Target> {
        if self.running.as_ref() != Some(target) {
            return None;
        }
        self.running = None;
        let desired = self.desired.take();
        if !review_open {
            return None;
        }
        if let Some(next) = desired {
            self.running = Some(next.clone());
            Some(next)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(head: &str) -> Target {
        Target {
            head: head.into(),
            freeze: "original-freeze".into(),
        }
    }

    #[test]
    fn verdict_refresh_slow_two_advances() {
        let mut jobs = Lifecycle::default();
        let first = target("first");
        assert_eq!(jobs.request(true, first.clone()), Some(first.clone()));
        assert_eq!(jobs.request(true, target("middle")), None);
        assert_eq!(jobs.request(true, target("latest")), None);
        assert_eq!(jobs.finish(true, &first), Some(target("latest")));
        assert_eq!(jobs.finish(true, &first), None);
        assert_eq!(jobs.finish(true, &target("latest")), None);
    }

    #[test]
    fn verdict_refresh_review_ended() {
        let mut jobs = Lifecycle::default();
        let first = target("first");
        assert_eq!(jobs.request(true, first.clone()), Some(first.clone()));
        assert_eq!(jobs.request(true, target("next")), None);
        assert_eq!(jobs.finish(false, &first), None);
        assert_eq!(jobs.request(false, target("later")), None);
        assert_eq!(jobs.finish(true, &first), None);
    }
}

/// Keep the latest requested head for a submission, without changing a check already running.
/// The submission row is locked by the caller, so the requested head is the current review head.
pub(super) async fn queue(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO verdict_refresh_jobs(submission_id,desired_head,freeze_id) VALUES($1,$2,$3) \
         ON CONFLICT (submission_id) DO UPDATE SET desired_head=EXCLUDED.desired_head, \
         freeze_id=EXCLUDED.freeze_id,updated_at=now()",
    )
    .bind(submission)
    .bind(&target.head)
    .bind(&target.freeze)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Queue the actual pending head against the original trusted pre-coding freeze. This is
/// called while the submission update is locked, so an older request cannot overwrite a
/// newer head. No new freeze is created here.
pub(super) async fn queue_current(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    let target: Option<(String, String)> = sqlx::query_as(
        "SELECT s.head_sha, f.operation_id FROM source_submissions s \
         JOIN team_work w ON w.thread_id=s.thread_id \
         JOIN project_variables v ON v.project_id=s.project_id AND v.name='VERDICT_MODE' \
           AND v.environment='' AND v.kind='variable' AND v.value IN ('report','enforce') \
         JOIN team_validation_runs f ON f.thread_id=s.thread_id \
           AND f.operation_id='scope-freeze:' || (w.scope_binding->'scope'->>'contentSha256') \
           AND f.command->>0='/sandbox/.system-agent/bin/oss-verdict' \
           AND f.command->>1='freeze' AND f.exit_code=0 AND f.missing_toolchain IS NULL \
           AND f.environment->'verdictTrusted'='true'::jsonb \
           AND f.environment->>'verdictScope'=w.scope_binding->'scope'->>'contentSha256' \
           AND f.environment->>'verdictRevision'=w.scope_binding->>'revision' \
           AND length(f.environment->>'verdictStoreSha256')=64 \
         WHERE s.id=$1 AND s.state='pending' AND w.state='completed' \
           AND jsonb_typeof(w.scope_binding->'verdictContract')='object' FOR UPDATE OF s",
    )
    .bind(submission)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((head, freeze)) = target {
        queue(tx, submission, &Target { head, freeze }).await?;
        Ok(true)
    } else {
        Ok(false)
    }
}
