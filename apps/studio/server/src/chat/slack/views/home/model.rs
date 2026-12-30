//! What Home shows, read from live records before any Slack shape is chosen.
use super::charts::{Kind, STAGES};
use crate::chat::status::Status;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Person {
    pub(super) id: Option<Uuid>,
    pub(super) name: String,
}

/// What a row's primary button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Primary {
    /// Opens the read-only review modal for this row.
    Review,
    /// Opens Hamster at the row's link (answering stays there).
    Link(&'static str),
    /// Opens the in-Slack decision form for a proposed decision.
    Decide,
    /// Opens the in-Slack reply form for a message or a mention.
    Reply,
    /// Acknowledges a teammate message that names no thread.
    GotIt,
}

/// The Needs you group a row belongs to, in the order Home shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Group {
    Decisions,
    Questions,
    Reviews,
    Threads,
    Messages,
}

impl Group {
    pub(super) const ALL: [Group; 5] = [
        Group::Decisions,
        Group::Questions,
        Group::Reviews,
        Group::Threads,
        Group::Messages,
    ];

    pub(super) fn of(kind: Kind) -> Self {
        match kind {
            Kind::Question => Self::Questions,
            Kind::Change => Self::Reviews,
            Kind::Thread => Self::Threads,
            Kind::Message => Self::Messages,
            _ => Self::Decisions,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Decisions => "Decisions",
            Self::Questions => "Questions",
            Self::Reviews => "Reviews",
            Self::Threads => "Threads",
            Self::Messages => "Messages",
        }
    }

    /// The one label a group's buttons carry, naming what the button opens.
    pub(super) fn button(self) -> &'static str {
        match self {
            Self::Decisions => "Decide",
            Self::Questions => "Answer",
            Self::Reviews | Self::Threads => "Review",
            Self::Messages => "Reply",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Row {
    /// Stable within a person's Home: what Snooze and Review name.
    pub(super) key: String,
    pub(super) kind: Kind,
    pub(super) title: String,
    pub(super) person: Option<Person>,
    /// What the person row is doing: "waiting", "asked", "mentioned you", "merged".
    pub(super) role: &'static str,
    pub(super) at: Option<chrono::DateTime<chrono::Utc>>,
    pub(super) facts: Vec<String>,
    pub(super) url: String,
    pub(super) primary: Option<Primary>,
    pub(super) thread: Option<Uuid>,
    pub(super) change: Option<String>,
    pub(super) document: Option<(Uuid, Uuid)>,
    /// Index into [`STAGES`] for work in flight.
    pub(super) stage: Option<usize>,
    pub(super) status: Option<Status>,
    /// For a thread the member may close: whether it is closed now (its menu offers Reopen).
    pub(super) closable: Option<bool>,
    /// Images and pages attached to the row's thread or change, shown as its preview.
    pub(super) evidence: usize,
    /// The thread the row is on: its title and its Hamster page.
    pub(super) on: Option<(String, String)>,
    /// A short word for what the row is, such as "looped you in" or "FYI".
    pub(super) tag: Option<&'static str>,
    /// A message older than 14 days: folded into one line on Needs you, its state unchanged.
    pub(super) older: bool,
    /// A change's head commit when Home read it: what Approve & merge approves.
    pub(super) head: Option<String>,
    /// Whether the member can request changes from here: never on a GitHub pull request.
    pub(super) can_reject: bool,
}

impl Row {
    pub(super) fn new(key: String, kind: Kind, title: &str, url: String) -> Self {
        Self {
            key,
            kind,
            title: title.trim().to_owned(),
            person: None,
            role: "",
            at: None,
            facts: Vec::new(),
            url,
            primary: None,
            thread: None,
            change: None,
            document: None,
            stage: None,
            status: None,
            closable: None,
            evidence: 0,
            on: None,
            tag: None,
            older: false,
            head: None,
            can_reject: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Teammate {
    pub(super) person: Person,
    pub(super) building: usize,
    pub(super) reviewing: usize,
    pub(super) shipped: usize,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Snapshot {
    pub(super) needs: Vec<Row>,
    pub(super) building: Vec<Row>,
    pub(super) shipped: Vec<Row>,
    pub(super) mine: Vec<Row>,
    pub(super) team: Vec<Teammate>,
    /// Whether every source of "needs you" answered.
    pub(super) complete: bool,
}

impl Snapshot {
    /// What waits on the member now: Needs you without messages folded after 14 days. The
    /// pulse, the tab label and the tab's top line all count this.
    pub(super) fn waiting(&self) -> impl Iterator<Item = &Row> {
        self.needs.iter().filter(|r| !r.older)
    }

    /// Returns a view of this snapshot with any snoozed row keys removed, leaving
    /// `team`, `complete`, and the underlying unsnoozed snapshot untouched.
    pub(super) fn without_snoozed(&self, snoozed: &std::collections::HashSet<String>) -> Self {
        if snoozed.is_empty() {
            return self.clone();
        }
        let keep = |rows: &[Row]| {
            rows.iter()
                .filter(|r| !snoozed.contains(&r.key))
                .cloned()
                .collect()
        };
        Self {
            needs: keep(&self.needs),
            building: keep(&self.building),
            shipped: keep(&self.shipped),
            mine: keep(&self.mine),
            team: self.team.clone(),
            complete: self.complete,
        }
    }
}

/// Which of Shape, Build, Review and Live a thread's stage words belong to, and whether its
/// work stopped and needs someone.
pub(super) fn stage_of(stage: &str, state: &str) -> (usize, bool) {
    let stage_l = stage.to_ascii_lowercase();
    let stalled = state == "Needs you"
        && ["failed", "paused", "cancelled", "attention", "restricted"]
            .iter()
            .any(|w| stage_l.contains(w));
    let index = if stage_l.contains("merged") || stage_l.contains("released") {
        3
    } else if stage_l.contains("review") || stage_l.contains("held") || stage_l.contains("merging")
    {
        2
    } else if stage_l.contains("shape") || stage == "Open" {
        0
    } else {
        1
    };
    (index.min(STAGES.len() - 1), stalled)
}

/// The step a listed thread is at, and whether it stalled there. A change its checks stop is
/// still in review.
pub(super) fn thread_step(thread: &serde_json::Value) -> (usize, bool) {
    let (stage, stalled) = stage_of(
        thread["stage"].as_str().unwrap_or("Open"),
        thread["state"].as_str().unwrap_or(""),
    );
    let checks = thread["teamWork"]["attention"]["waitingFor"]["kind"] == "change_checks";
    (if checks { 2 } else { stage }, stalled)
}

/// A stage alone cannot distinguish waiting for review from a merge in progress.
pub(super) fn thread_status(
    thread: &serde_json::Value,
    stage: usize,
    stalled: bool,
) -> Option<Status> {
    if stage == 3 {
        Some(Status::Done)
    } else if thread["teamWork"]["attention"]["status"]["key"] == "closed"
        || thread["state"] == "Done"
    {
        None
    } else if stalled {
        Some(Status::Attention)
    } else if thread["state"] == "Needs you" {
        Some(Status::Waiting)
    } else if thread["state"] == "Working" || stage != 0 {
        Some(Status::InProgress)
    } else {
        None
    }
}

/// "4 min", "3 h", "2 d": how long ago `at` was.
pub(super) fn age(at: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> String {
    let minutes = (now - at).num_minutes().max(0);
    match minutes {
        0 => "just now".to_owned(),
        1..=59 => format!("{minutes} min"),
        60..=2879 => format!("{} h", minutes / 60),
        _ => format!("{} d", minutes / 1440),
    }
}

/// "4 min ago" (or "just now").
pub(super) fn ago(at: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> String {
    match age(at, now).as_str() {
        "just now" => "just now".to_owned(),
        other => format!("{other} ago"),
    }
}

/// "updated 4 min ago" (or "updated just now").
pub(super) fn freshness(
    at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    format!("updated {}", ago(at, now))
}

/// Coarse relative age for chart PNGs: buckets `< 1 h` so the PNG SHA-256 stays stable across
/// minute ticks (exact relative ages stay in Slack mrkdwn text via [`age`]).
pub(super) fn chart_age(
    at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let minutes = (now - at).num_minutes().max(0);
    match minutes {
        0..=59 => "< 1 h".to_owned(),
        60..=2879 => format!("{} h", minutes / 60),
        _ => format!("{} d", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_words_map_to_four_steps() {
        assert_eq!(stage_of("Shape the idea", "Open"), (0, false));
        assert_eq!(stage_of("In progress", "Working"), (1, false));
        assert_eq!(stage_of("Execution failed", "Needs you"), (1, true));
        assert_eq!(stage_of("Review the change", "Needs you"), (2, false));
        assert_eq!(stage_of("Merging the change", "Working"), (2, false));
        let stopped = serde_json::json!({"stage":"Checks failed","state":"Needs you",
            "teamWork":{"attention":{"waitingFor":{"kind":"change_checks"}}}});
        assert_eq!(thread_step(&stopped), (2, true));
        assert_eq!(stage_of("Merged", "Done"), (3, false));
    }

    #[test]
    fn chart_ages_coarse_bucket_under_one_hour_while_text_ages_stay_exact() {
        let now = chrono::Utc::now();
        for mins in [0, 1, 4, 30, 59] {
            let at = now - chrono::Duration::minutes(mins);
            assert_eq!(chart_age(at, now), "< 1 h", "mins={mins}");
        }
        assert_eq!(chart_age(now - chrono::Duration::minutes(60), now), "1 h");
        assert_eq!(chart_age(now - chrono::Duration::hours(5), now), "5 h");
        assert_eq!(chart_age(now - chrono::Duration::days(3), now), "3 d");
        // Exact mrkdwn ages stay minute-accurate.
        assert_eq!(age(now - chrono::Duration::minutes(4), now), "4 min");
        assert_eq!(
            freshness(now - chrono::Duration::minutes(4), now),
            "updated 4 min ago"
        );
    }

    #[test]
    fn ages_read_short() {
        let now = chrono::Utc::now();
        assert_eq!(age(now, now), "just now");
        assert_eq!(age(now - chrono::Duration::minutes(4), now), "4 min");
        assert_eq!(age(now - chrono::Duration::hours(5), now), "5 h");
        assert_eq!(age(now - chrono::Duration::days(3), now), "3 d");
        assert_eq!(ago(now, now), "just now");
        assert_eq!(ago(now - chrono::Duration::hours(5), now), "5 h ago");
        assert_eq!(freshness(now, now), "updated just now");
        assert_eq!(
            freshness(now - chrono::Duration::minutes(4), now),
            "updated 4 min ago"
        );
    }
}
