//! A team workspace that waits to start keeps its sandbox, and so its files. An agent
//! update stops the sandbox and starts it again; between 17 and 20 December 2026 a full
//! cluster did not take it back within the provider's 30 minute deadline 25 times,
//! across eight workspaces, and the owner created a new, empty sandbox each time. No
//! room and a slow start say nothing about the sandbox, so they are waited out, however
//! long that takes. A thread's sandbox waits by the same record (`delivery/start_wait.rs`).
use crate::sandbox_owner::backoff::{self, StartWait};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A wait for room shorter than this is an ordinary start: a new node takes about a
/// minute. Past it, Studio says that the workspace waits for room.
const ORDINARY: Duration = Duration::from_secs(90);

/// How long the provider takes at most from its last word that no node takes the sandbox
/// until it says that the start sleeps. One that is starting for longer than that has a
/// node.
const FALLS_ASLEEP: Duration = Duration::from_secs(120);

struct Wait {
    since: Instant,
    /// What it last waited for. A start deadline that passes while the cluster has no
    /// room for it keeps that reason.
    cause: StartWait,
    /// When the provider last said that no node takes it.
    refused: Option<Instant>,
    /// Starts in a row that ended in a timeout or were refused after one.
    ended: u32,
    /// Whether an alert told about this wait.
    alerted: bool,
    /// When Studio was last told that it waits for a machine (`machine_report`).
    told: Option<Instant>,
}

/// The team workspaces and threads waiting to start, by project or thread.
#[derive(Default)]
pub(in crate::sandbox_owner) struct StartWaits(HashMap<String, Wait>);

impl StartWaits {
    /// Notes a failed convergence that is a wait to start. Any other failure is not one.
    pub(in crate::sandbox_owner) fn note(
        &mut self,
        project: &str,
        error: &anyhow::Error,
        now: Instant,
    ) {
        let ended = error.downcast_ref::<StartWait>();
        let cause = match ended {
            Some(cause) => *cause,
            None if backoff::awaiting_capacity(error) => StartWait::Room,
            None => return,
        };
        let wait = self.0.entry(project.to_owned()).or_insert(Wait {
            since: now,
            cause,
            refused: None,
            ended: 0,
            alerted: false,
            told: None,
        });
        wait.cause = cause;
        wait.ended += u32::from(ended.is_some());
        if backoff::capacity_refused(error) {
            wait.refused = Some(now);
        }
    }

    /// Whether a sandbox that is starting is still the one no node took a moment ago,
    /// whose start the provider is putting to sleep.
    pub(in crate::sandbox_owner) fn falls_asleep(&self, project: &str, now: Instant) -> bool {
        self.for_room(project)
            && self
                .0
                .get(project)
                .and_then(|wait| wait.refused)
                .is_some_and(|at| now.saturating_duration_since(at) < FALLS_ASLEEP)
    }

    /// The wait of a sandbox whose start sleeps and could not be repeated.
    pub(in crate::sandbox_owner) fn asleep(&self, project: &str) -> anyhow::Error {
        if self.for_room(project) {
            backoff::still_no_capacity()
        } else {
            StartWait::Slow.into()
        }
    }

    /// Whether the workspace waits for room rather than for a slow start.
    pub(in crate::sandbox_owner) fn for_room(&self, project: &str) -> bool {
        self.0
            .get(project)
            .is_some_and(|wait| wait.cause == StartWait::Room)
    }

    /// Why the workspace waits, for an operator's alert; empty when it does not.
    pub(in crate::sandbox_owner) fn reason(&self, project: &str) -> &'static str {
        match self.0.get(project).map(|wait| wait.cause) {
            Some(StartWait::Room) => ", its own sandbox waits for room",
            Some(StartWait::Slow) => ", its own sandbox does not start in time",
            Some(StartWait::DiskLost) => ", the volume behind its disk no longer exists",
            None => "",
        }
    }

    /// Starts in a row that ended without the workspace starting.
    pub(in crate::sandbox_owner) fn ended(&self, project: &str) -> u32 {
        self.0.get(project).map_or(0, |wait| wait.ended)
    }

    /// Whether people should be told that the workspace waits, and why.
    pub(in crate::sandbox_owner) fn shown(&self, project: &str, now: Instant) -> bool {
        self.0.get(project).is_some_and(|wait| {
            wait.ended > 0 || now.saturating_duration_since(wait.since) >= ORDINARY
        })
    }

    /// What a wait of at least `after` is for and how long it has lasted, once per wait.
    pub(in crate::sandbox_owner) fn alert_due(
        &mut self,
        subject: &str,
        now: Instant,
        after: Duration,
    ) -> Option<(StartWait, Duration)> {
        let wait = self.0.get_mut(subject)?;
        let waited = now.saturating_duration_since(wait.since);
        if wait.alerted || waited < after {
            return None;
        }
        wait.alerted = true;
        Some((wait.cause, waited))
    }

    /// What Studio should hear now about a wait for a free machine: `Some(true)` every
    /// `every` while people should be told of it, `Some(false)` once when the sandbox waits
    /// for something else by now.
    pub(in crate::sandbox_owner) fn machine_report(
        &mut self,
        subject: &str,
        now: Instant,
        every: Duration,
    ) -> Option<bool> {
        let waits = self.for_room(subject) && self.shown(subject, now);
        let wait = self.0.get_mut(subject)?;
        match wait.told {
            Some(at) if waits && now.saturating_duration_since(at) < every => return None,
            None if !waits => return None,
            _ => wait.told = waits.then_some(now),
        }
        Some(waits)
    }

    /// The workspace's sandbox started, or nothing wants it to.
    pub(in crate::sandbox_owner) fn over(&mut self, project: &str) {
        self.0.remove(project);
    }

    /// Backdates a wait, as if it had begun `by` earlier.
    #[cfg(test)]
    pub(in crate::sandbox_owner) fn age(&mut self, project: &str, by: Duration) {
        if let Some(wait) = self.0.get_mut(project) {
            wait.since -= by;
            wait.refused = wait.refused.map(|at| at - by);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_for_room_is_shown_after_an_ordinary_start_and_keeps_its_reason() {
        let mut waits = StartWaits::default();
        let now = Instant::now();
        waits.note("p", &anyhow::anyhow!("sandbox command exited 74"), now);
        assert!(!waits.shown("p", now + ORDINARY), "not a wait to start");
        waits.note("p", &backoff::no_capacity("lookup returned"), now);
        assert!(waits.for_room("p"));
        assert!(!waits.shown("p", now + ORDINARY / 2));
        assert!(waits.shown("p", now + ORDINARY));
        // Its start deadline passed while it waited: the reason stays, at once shown.
        let ended = StartWait::Room.into();
        waits.note("p", &ended, now);
        assert!(waits.shown("p", now) && waits.for_room("p"));
        assert_eq!(waits.ended("p"), 1);
        assert_eq!(waits.alert_due("p", now + ORDINARY, 2 * ORDINARY), None);
        assert_eq!(
            waits.alert_due("p", now + 2 * ORDINARY, 2 * ORDINARY),
            Some((StartWait::Room, 2 * ORDINARY))
        );
        assert_eq!(waits.alert_due("p", now + 9 * ORDINARY, ORDINARY), None);
        waits.over("p");
        assert!(!waits.shown("p", now + ORDINARY) && !waits.for_room("p"));
    }

    #[test]
    fn a_wait_for_a_machine_is_told_again_each_minute_and_its_end_once() {
        let mut waits = StartWaits::default();
        let (now, minute) = (Instant::now(), Duration::from_secs(60));
        assert_eq!(waits.machine_report("t", now, minute), None);
        waits.note("t", &backoff::no_capacity("lookup returned"), now);
        assert_eq!(waits.machine_report("t", now, minute), None, "ordinary");
        let shown = now + ORDINARY;
        assert_eq!(waits.machine_report("t", shown, minute), Some(true));
        assert_eq!(waits.machine_report("t", shown + minute / 2, minute), None);
        let later = shown + minute;
        assert_eq!(waits.machine_report("t", later, minute), Some(true));
        // A machine took it, and it starts slowly there.
        waits.note("t", &StartWait::Slow.into(), later);
        assert_eq!(waits.machine_report("t", later, minute), Some(false));
        assert_eq!(waits.machine_report("t", later + 2 * minute, minute), None);
    }

    #[test]
    fn a_wait_for_room_goes_on_while_nothing_asks_for_it() {
        let mut waits = StartWaits::default();
        let now = Instant::now();
        assert!(!waits.falls_asleep("p", now));
        waits.note("p", &backoff::no_capacity("lookup returned"), now);
        for seconds in [15, 60, 105] {
            let later = now + Duration::from_secs(seconds);
            assert!(waits.falls_asleep("p", later));
            // Only the provider's own word counts, so that this ends.
            waits.note("p", &backoff::still_no_capacity(), later);
        }
        assert!(!waits.falls_asleep("p", now + FALLS_ASLEEP));
        assert!(waits.for_room("p"));
        assert_eq!(waits.ended("p"), 0);
        assert!(backoff::awaiting_capacity(&waits.asleep("p")));
        // A node took it, and it starts slowly there.
        waits.note("p", &StartWait::Slow.into(), now);
        assert!(!waits.falls_asleep("p", now));
        assert!(!backoff::awaiting_capacity(&waits.asleep("p")));
    }
}
