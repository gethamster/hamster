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
