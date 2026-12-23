//! An empty workspace that takes over from one whose sandbox cannot serve again. The old
//! disk is kept unless no agent ever started on it, so a cause that breaks every new
//! sandbox (for example a bad workspace image) must not leave a disk every 15 minutes:
//! takeovers that follow each other wait longer each time, and are reported.
use super::UNSTARTABLE_AFTER;
use crate::sandbox_owner::{Owner, Record, workspace::image};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

/// A takeover this soon after the last one belongs to the same series.
const SERIES: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest a failing workspace waits for its next takeover: about six a day.
const LONGEST_PAUSE: Duration = Duration::from_secs(4 * 60 * 60);
/// The takeover of a series that is reported as a repeated one, once.
const REPEATED: u32 = 2;

/// The takeovers of a workspace that followed each other within [`SERIES`].
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Takeovers {
    pub count: u32,
    /// When the last one happened, in Unix seconds.
    pub last: u64,
}

impl Takeovers {
    /// Time since the last takeover; none when the series is over, or when the clock went
    /// back behind it.
    fn running(self, now: u64) -> Option<Duration> {
        now.checked_sub(self.last)
            .map(Duration::from_secs)
            .filter(|since| *since < SERIES)
    }

    fn next(prior: Option<Self>, now: u64) -> Self {
        let count = prior
            .filter(|prior| prior.running(now).is_some())
            .map_or(0, |prior| prior.count);
        Self {
            count: count.saturating_add(1),
            last: now,
        }
    }

    /// 30 minutes after the first takeover, doubling to [`LONGEST_PAUSE`].
    fn pause(self) -> Duration {
        UNSTARTABLE_AFTER
            .saturating_mul(1 << self.count.min(16))
            .min(LONGEST_PAUSE)
    }
}

/// Whether a workspace that keeps failing may be replaced now, given its last takeovers.
pub(super) fn due(record: &Record) -> bool {
    due_at(record.takeovers, image::now())
}

fn due_at(prior: Option<Takeovers>, now: u64) -> bool {
    prior.is_none_or(|prior| {
        prior
            .running(now)
            .is_none_or(|since| since >= prior.pause())
    })
}

/// The series a workspace created now belongs to. Taking over from a sandbox that never
/// booted (its launch failed) is one more try of the same takeover.
pub(super) fn series(prior: Option<&Record>) -> Option<Takeovers> {
    let prior = prior?;
    if booted(prior) {
        Some(Takeovers::next(prior.takeovers, image::now()))
    } else {
        prior.takeovers
    }
}

/// Whether a boot of the sandbox began. An agent may have run in it.
fn booted(record: &Record) -> bool {
    record.agent_digest.is_some() || record.generation.is_some()
}

impl Owner {
    /// Reports a workspace that starts empty in place of `prior`, whose sandbox booted.
    pub(super) fn report_takeover(&self, key: &str, prior: Option<&Record>, record: &Record) {
        let Some(prior) = prior.filter(|prior| booted(prior)) else {
            return;
        };
        let name = &record.name;
        let project = key.strip_prefix("workspace:").unwrap_or(key);
        let count = record.takeovers.map_or(1, |takeovers| takeovers.count);
        self.store
            .record(json!({"event": "workspace_replaced_empty", "subject": key,
            "sandboxName": name, "replacedName": prior.name,
            "replacedSandboxId": prior.sandbox_id, "agentNeverStarted": prior.never_started,
            "takeovers": count}));
        if !prior.never_started {
            self.alerts.send(
                "workspace_replaced_empty",
                key,
                &format!(
                    "project {project}: an empty team workspace ({name}) takes over from sandbox {}, whose files were not copied; its disk is not deleted",
                    prior.name
                ),
            );
        }
        if count == REPEATED {
            self.alerts.send(
                "workspace_replaced_repeatedly",
                key,
                &format!(
                    "project {project}: an empty team workspace took over twice within a day, now {name} from sandbox {}, so new sandboxes fail too. Check the installed workspace image and agent release. Until one works, it is replaced again after longer and longer pauses, up to 4 hours; every disk an agent started on is kept",
                    prior.name
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a pause, a sandbox that breaks after its agent started left 96 disks a day.
    #[test]
    fn a_workspace_that_keeps_breaking_is_replaced_less_and_less_often() {
        let quarter = UNSTARTABLE_AFTER.as_secs();
        let (mut series, mut taken) = (None, vec![]);
        for now in (quarter..=2 * SERIES.as_secs()).step_by(quarter as usize) {
            if due_at(series, now) {
                series = Some(Takeovers::next(series, now));
                taken.push(now / 60);
            }
        }
        assert_eq!(taken[..6], [15, 45, 105, 225, 465, 705]);
        assert!(taken.len() <= 16, "two days: {taken:?}");
        assert_eq!(series.unwrap().count as usize, taken.len());
    }

    #[test]
    fn a_takeover_a_day_later_starts_a_new_series() {
        let day = SERIES.as_secs();
        let last = Some(Takeovers { count: 9, last: 10 });
        assert!(!due_at(last, 11));
        assert!(due_at(last, 10 + day));
        assert_eq!(Takeovers::next(last, 10 + day).count, 1);
        assert!(due_at(last, 9), "a clock that went back holds nothing");
    }
}
