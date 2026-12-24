//! Per-subject retry pacing for failed lifecycle work.
//!
//! System keeps a failed request pending, so the owner sees it on every poll.
//! Each retry spends a gateway mutation admission, and the gateway bounds the
//! pending admissions per principal; an unpaced retry loop exhausts that bound.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const FIRST: Duration = Duration::from_secs(5);
const CAP: Duration = Duration::from_secs(30 * 60);
/// The longest delay before a lost environment is brought up again. A boot takes
/// minutes, so a longer delay only leaves the person waiting on a healthy node.
const LOSS_CAP: Duration = Duration::from_secs(5 * 60);
/// Consecutive failed attempts, and consecutive counted losses with no healthy
/// answer between them, after which the owner stops trying by itself. The failed
/// attempts reach the 30 minute cap on the ninth, so this is about an hour.
pub(super) const MAX_FAILURES: u32 = 10;
pub(super) const MAX_LOSSES: u32 = 8;

pub(super) struct Backoff {
    subjects: HashMap<String, (u32, Instant)>,
    /// Subjects whose failure retrying cannot fix, with the desired state they failed in.
    /// The signal in force when the person last asked for a retry is in the key's value.
    parked: HashMap<String, (String, String)>,
    /// When each subject was last parked (`lapse`).
    parked_at: HashMap<String, Instant>,
    /// The latest `resumeRequestedAt` Studio reported per subject (see `observe`).
    asked: HashMap<String, String>,
    /// The latest `providerRevision` Studio reported per subject (see `observe_providers`).
    providers: HashMap<String, String>,
    /// Consecutive counted losses per subject. A successful attempt does not clear
    /// them, because a boot that is reported lost minutes later is a success of the
    /// attempt that started it; only a healthy answer from the agent does.
    losses: HashMap<String, u32>,
    /// The longest delay between two attempts.
    cap: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::capped(CAP)
    }
}

/// The owner ran out of something a retry cannot bring back: sandbox names for this
/// thread, or attempts at a move that keeps failing the same way. The subject parks
/// instead of looping (hosted thread 9a777758 retried a refused copy 877 times, then
/// ran past its names 256 times, from 28 Nov 2026).
#[derive(Debug)]
pub(super) struct Exhausted(pub String);

impl std::fmt::Display for Exhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Exhausted {}

/// Whether the gateway's answer to this error will stay the same on a retry: it
/// refused the request itself (policy or permission), or the request is malformed.
/// Other errors, including connection loss and rate limits, are transient.
pub(super) fn permanent(error: &anyhow::Error) -> bool {
    if error.downcast_ref::<Exhausted>().is_some() {
        return true;
    }
    error.downcast_ref::<tonic::Status>().is_some_and(|status| {
        matches!(
            status.code(),
            tonic::Code::PermissionDenied | tonic::Code::InvalidArgument
        )
    })
}

/// Only a safe classification crosses the owner lifecycle API.
pub(super) fn failure_class(error: &anyhow::Error) -> &'static str {
    if let Some(wait) = error.downcast_ref::<StartWait>() {
        return match wait {
            StartWait::Room => "capacity",
            StartWait::Slow => "provisioning_timeout",
            StartWait::DiskLost => "startup_failed",
        };
    }
    match error
        .downcast_ref::<tonic::Status>()
        .map(tonic::Status::code)
    {
        Some(tonic::Code::ResourceExhausted) => "capacity",
        Some(tonic::Code::PermissionDenied | tonic::Code::Unauthenticated) => "access_denied",
        Some(tonic::Code::DeadlineExceeded) => "provisioning_timeout",
        Some(tonic::Code::Unavailable) => "unavailable",
        _ if refused_by_caller(error) => "unavailable",
        _ => "startup_failed",
    }
}

/// Whether the gateway or Access declined the call for its own reasons (an admission
/// or rate limit, or an overloaded or unreachable service) rather than anything about
/// the sandbox. Such a failure is retried under backoff and is never evidence that the
/// sandbox cannot serve (see `Owner::counted_losses`).
pub(super) fn refused_by_caller(error: &anyhow::Error) -> bool {
    // Every OpenShell refusal carries the marker (`openshell::rpc::status_error`), and
    // `downcast_ref` also finds it attached as context.
    error
        .downcast_ref::<crate::openshell::rpc::CallerRefused>()
        .is_some()
}

/// An attempt that ended in a wait the owner expects to pass: a deletion the
/// provider is still carrying out, or a name it has just freed. The next attempt
/// follows after `delay` and the wait is not counted as a failure, so a replacement
/// interrupted by an owner restart does not double its retry delay at every step.
#[derive(Debug)]
pub(super) struct Waiting {
    pub delay: Duration,
    pub state: &'static str,
}

impl std::fmt::Display for Waiting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.state)
    }
}

impl std::error::Error for Waiting {}

/// The longest an attempt waits after Access refused it because the tenant's calls
/// for the minute are spent. The refusal spends nothing and ends when the minute
/// does, so the wait does not grow with each refusal.
const RATE_LIMITED: Duration = Duration::from_secs(20);

/// The delay an attempt asked for when it ended in an expected wait: its own, or
/// 10 to 20 s after a rate-limit refusal, spread so that the subjects refused in
/// one minute do not all return in the same second of the next.
pub(super) fn waiting(error: &anyhow::Error) -> Option<Duration> {
    waiting_with(error, jitter())
}

const NO_CAPACITY: &str = "sandbox has no schedulable capacity";

/// An existing sandbox is waiting for a scheduler node, not reporting a failed start.
#[derive(Debug)]
struct CapacityWait {
    /// Whether the provider just said so. Between two starts nothing asks for a node, so
    /// it says nothing, and the wait goes on.
    said: bool,
    /// How soon the sandbox is looked at or started again.
    pause: Duration,
}

impl std::fmt::Display for CapacityWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(NO_CAPACITY)
    }
}

pub(super) fn no_capacity(context: &str) -> anyhow::Error {
    capacity_wait(context, true, CAPACITY_POLL)
}

/// The start of a sandbox that found no node is being put to sleep. It is only looked at,
/// until the provider says that it sleeps.
pub(super) fn falling_asleep() -> anyhow::Error {
    capacity_wait("OpenShell placement returned", false, CAPACITY_POLL)
}

/// A sandbox that waited for a node has no start under way that asks for one: its start
/// sleeps, or the provider's deadline ended it, and the next was refused.
/// It is started again after `RESTART_PAUSE`, which does not grow, because the cluster
/// adds no node for a sandbox that does not ask for one.
pub(super) fn still_no_capacity() -> anyhow::Error {
    capacity_wait("OpenShell start returned", false, RESTART_PAUSE)
}

fn capacity_wait(context: &str, said: bool, pause: Duration) -> anyhow::Error {
    crate::openshell::rpc::status_error(context, &tonic::Status::resource_exhausted(NO_CAPACITY))
        .context(CapacityWait { said, pause })
}

/// Whether the provider just said that no node takes the sandbox.
pub(super) fn capacity_refused(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<CapacityWait>()
        .is_some_and(|wait| wait.said)
}

/// A start of a team workspace or a thread's sandbox ended without it starting. The
/// sandbox and its disk are kept and started again after a delay that doubles from 5 s to
/// 5 minutes and never parks (`workspace/start_wait.rs`, `delivery/start_wait.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartWait {
    /// The cluster had no room for it, or the gateway is at a limit of its own.
    Room,
    /// It did not start in time.
    Slow,
    /// The volume behind its disk no longer exists. That is looked at again before a
    /// fresh sandbox takes over.
    DiskLost,
}

impl std::fmt::Display for StartWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Room => "no room to start the sandbox yet; the same sandbox is started again",
            Self::Slow => "the sandbox did not start in time; the same sandbox is started again",
            Self::DiskLost => "the volume behind the sandbox's disk no longer exists",
        })
    }
}

impl std::error::Error for StartWait {}

/// Marks a refusal because the gateway is at a limit of its own (its sandboxes, its open
/// requests) as a wait for room. It says nothing about the sandbox and ends when others
/// end, so it never counts towards a park. A spent rate limit has its own short wait.
pub(super) fn limit_is_a_wait(error: anyhow::Error) -> anyhow::Error {
    let limited = error
        .downcast_ref::<tonic::Status>()
        .is_some_and(|status| status.code() == tonic::Code::ResourceExhausted);
    if limited && !awaiting_capacity(&error) && error.downcast_ref::<StartWait>().is_none() {
        return error.context(StartWait::Room);
    }
    error
}

/// The delay before start `ended + 1` of a sandbox whose last `ended` starts ended
/// without it starting.
pub(super) fn start_again_in(ended: u32) -> Duration {
    doubled(ended, LOSS_CAP).mul_f64(0.5 + 0.5 * jitter())
}

/// 5 s for the first failure, doubling to `cap`.
fn doubled(failures: u32, cap: Duration) -> Duration {
    FIRST
        .saturating_mul(1u32 << failures.saturating_sub(1).min(16))
        .min(cap)
}

/// How soon a sandbox that waits for a node is looked at again. The provider is
/// adding a node, which takes about a minute, so the wait is steady, not doubled:
/// a doubled wait slept through the node's arrival (a hosted team, 2026-11-13: ready
/// 20 s into a 60 s wait). Nothing bounds the wait: the sandbox is kept.
/// ponytail: one lookup per waiting sandbox every 5 s; lengthen it if a cluster
/// that stays full makes these lookups a load on Access.
const CAPACITY_POLL: Duration = Duration::from_secs(5);
/// How soon a sandbox that waits for a node is started again when nothing of it asks for
/// one (`still_no_capacity`).
const RESTART_PAUSE: Duration = Duration::from_secs(15);

/// How the journal names an attempt's outcome. A sandbox that waits for a node is
/// the owner's own expected wait, not a refusal: it is journaled as
/// `waiting_for_capacity` with the plain reason, without the `CallerRefused` text
/// ("declined by the gateway or Access") its error carries for classification.
pub(super) fn journal_outcome(error: &anyhow::Error) -> (&'static str, String) {
    if awaiting_capacity(error) {
        return ("waiting_for_capacity", NO_CAPACITY.to_owned());
    }
    if error.downcast_ref::<StartWait>().is_some() {
        return ("waiting_to_start", format!("{error:#}"));
    }
    ("failed", format!("{error:#}"))
}

pub(super) fn awaiting_capacity(error: &anyhow::Error) -> bool {
    error.downcast_ref::<CapacityWait>().is_some()
}

fn waiting_with(error: &anyhow::Error, unit: f64) -> Option<Duration> {
    if let Some(waiting) = error.downcast_ref::<Waiting>() {
        return Some(waiting.delay);
    }
    if let Some(wait) = error.downcast_ref::<CapacityWait>() {
        return Some(wait.pause);
    }
    crate::openshell::rpc::rate_limited(error)
        .then(|| RATE_LIMITED.mul_f64(0.5 + 0.5 * unit.clamp(0.0, 1.0)))
}

impl Backoff {
    /// A backoff whose delay doubles from 5s to `cap`.
    pub(super) fn capped(cap: Duration) -> Self {
        Self {
            subjects: HashMap::new(),
            parked: HashMap::new(),
            parked_at: HashMap::new(),
            asked: HashMap::new(),
            providers: HashMap::new(),
            losses: HashMap::new(),
            cap,
        }
    }

    /// Whether the subject's previous failure has waited out its delay.
    pub(super) fn ready(&self, subject: &str, now: Instant) -> bool {
        self.subjects
            .get(subject)
            .is_none_or(|(_, retry_at)| now >= *retry_at)
    }

    /// How long until the subject's previous failure has waited out its delay.
    pub(super) fn retry_in(&self, subject: &str, now: Instant) -> Duration {
        self.subjects
            .get(subject)
            .map_or(Duration::ZERO, |(_, retry_at)| {
                retry_at.saturating_duration_since(now)
            })
    }

    /// Whether a permanent failure stopped the subject in this desired state.
    /// A new state (a different `state` token) gets one more attempt.
    pub(super) fn parked(&self, subject: &str, state: &str) -> bool {
        self.parked
            .get(subject)
            .is_some_and(|(parked, _)| parked == state)
    }

    /// Notes the retry request Studio reports for the subject: the time of the
    /// person's last retry or message, or empty. An older Studio reports none.
    pub(super) fn observe(&mut self, subject: &str, asked: &str) {
        if self.asked.get(subject).is_none_or(|seen| seen != asked) {
            self.asked.insert(subject.to_owned(), asked.to_owned());
        }
    }

    /// Notes the provider revision Studio reports for the subject. A parked subject
    /// whose providers changed gets one more attempt: a revoked or unselected
    /// provider is a permanent refusal only until the selection changes again.
    pub(super) fn observe_providers(&mut self, subject: &str, revision: &str) {
        let changed = self
            .providers
            .insert(subject.to_owned(), revision.to_owned())
            .is_some_and(|seen| seen != revision);
        if changed && self.parked.remove(subject).is_some() {
            self.losses.remove(subject);
            self.subjects.remove(subject);
        }
    }

    /// Stops retrying the subject until its desired state changes or the person asks
    /// again: a retry request newer than the one seen now resumes it.
    pub(super) fn park(&mut self, subject: &str, state: &str) {
        let asked = self.asked.get(subject).cloned().unwrap_or_default();
        self.park_asked(subject, state, asked);
    }

    /// Parks after a loss, which clears Studio's retry request: the next one is new.
    pub(super) fn park_after_loss(&mut self, subject: &str, state: &str) {
        self.park_asked(subject, state, String::new());
    }

    fn park_asked(&mut self, subject: &str, state: &str, asked: String) {
        self.parked_at.insert(subject.to_owned(), Instant::now());
        self.subjects.remove(subject);
        self.parked
            .insert(subject.to_owned(), (state.to_owned(), asked));
    }

    /// Ends the subject's park once it is older than `after`, with a full set of
    /// attempts, as a new desired state would. True when it ended one. A team
    /// workspace has no person to ask for a retry, so its park must lapse: parked in
    /// memory with no sandbox serving, hosted p3380c waited for a retry that never
    /// came after a passing federation error (30 Nov 2026). The same holds for a thread
    /// in any state but lost and wanted: Studio passes on no retry for it.
    pub(super) fn lapse(&mut self, subject: &str, now: Instant, after: Duration) -> bool {
        let lapsed = self.parked.contains_key(subject)
            && self
                .parked_at
                .get(subject)
                .is_none_or(|at| now.saturating_duration_since(*at) >= after);
        if lapsed {
            self.parked.remove(subject);
            self.parked_at.remove(subject);
            self.losses.remove(subject);
            self.subjects.remove(subject);
        }
        lapsed
    }

    /// A desired state other than the one the subject was parked in, or a new retry
    /// request from the person, starts it over with a full set of attempts.
    pub(super) fn resume_if_changed(&mut self, subject: &str, state: &str) {
        let asked = self.asked.get(subject).map_or("", String::as_str);
        if self
            .parked
            .get(subject)
            .is_some_and(|(parked, then)| parked != state || then != asked)
        {
            self.parked.remove(subject);
            self.losses.remove(subject);
            self.subjects.remove(subject);
        }
    }

    /// A loss report already stopped restarts. Settling that same poll or failed
    /// readiness wait must not reopen it or advertise another immediate attempt.
    pub(super) fn stopped_after_losses(&self, subject: &str) -> bool {
        self.losses
            .get(subject)
            .is_some_and(|losses| *losses >= MAX_LOSSES)
            && self.parked.contains_key(subject)
    }

    /// The subject's failed attempts in a row.
    pub(super) fn attempts(&self, subject: &str) -> u32 {
        self.subjects
            .get(subject)
            .map_or(0, |(failures, _)| *failures)
    }

    /// Whether the subject has failed `MAX_FAILURES` attempts in a row.
    pub(super) fn exhausted(&self, subject: &str) -> bool {
        self.subjects
            .get(subject)
            .is_some_and(|(failures, _)| *failures >= MAX_FAILURES)
    }

    /// Records a counted loss and returns the losses in a row and the delay before
    /// the environment is brought up again: 5s doubling to 5 minutes, jittered.
    pub(super) fn lost(&mut self, subject: &str, now: Instant) -> (u32, Duration) {
        self.lost_with(subject, now, jitter())
    }

    fn lost_with(&mut self, subject: &str, now: Instant, unit: f64) -> (u32, Duration) {
        let streak = self.losses.get(subject).copied().unwrap_or(0) + 1;
        self.losses.insert(subject.to_owned(), streak);
        let full = doubled(streak, LOSS_CAP);
        let delay = full.mul_f64(0.5 + 0.5 * unit.clamp(0.0, 1.0));
        (streak, self.wait(subject, now, delay))
    }

    /// The agent answered: the losses before it are history.
    pub(super) fn recovered(&mut self, subject: &str) {
        self.losses.remove(subject);
    }

    /// Records a failure and returns the delay before the next attempt:
    /// 5s doubling to the cap (30 minutes by default), jittered into its upper half.
    pub(super) fn failed(&mut self, subject: &str, now: Instant) -> Duration {
        self.failed_with(subject, now, jitter())
    }

    fn failed_with(&mut self, subject: &str, now: Instant, unit: f64) -> Duration {
        let failures = self.subjects.get(subject).map_or(0, |(n, _)| *n) + 1;
        let full = doubled(failures, self.cap);
        let delay = full.mul_f64(0.5 + 0.5 * unit.clamp(0.0, 1.0));
        // A failed readiness wait also reports a counted loss. Its attempt
        // failure must not shorten the longer recovery delay recorded by lose.
        let delay = if self.losses.contains_key(subject) {
            delay.max(self.retry_in(subject, now))
        } else {
            delay
        };
        self.subjects
            .insert(subject.to_owned(), (failures, now + delay));
        delay
    }

    /// Paces the next attempt after an expected wait, keeping the subject's failures.
    pub(super) fn wait(&mut self, subject: &str, now: Instant, delay: Duration) -> Duration {
        let failures = self.subjects.get(subject).map_or(0, |(n, _)| *n);
        self.subjects
            .insert(subject.to_owned(), (failures, now + delay));
        delay
    }

    /// Backdates the subject's park, as if it had begun `by` earlier.
    #[cfg(test)]
    pub(super) fn age_park(&mut self, subject: &str, by: Duration) {
        if let Some(at) = self.parked_at.get_mut(subject) {
            *at -= by;
        }
    }

    /// Ends the subject's current delay, as if it had passed, keeping its failures.
    #[cfg(test)]
    pub(super) fn elapse(&mut self, subject: &str) {
        if let Some((_, retry_at)) = self.subjects.get_mut(subject) {
            *retry_at = Instant::now();
        }
    }

    pub(super) fn succeeded(&mut self, subject: &str) {
        // Reporting a loss is itself a successful convergence. Only a healthy
        // agent answer (recovered) ends its recovery delay and loss park.
        if self.losses.contains_key(subject) {
            return;
        }
        self.subjects.remove(subject);
        self.parked.remove(subject);
    }
}

/// A uniform value in [0, 1) from the process's random source.
pub(super) fn jitter() -> f64 {
    (uuid::Uuid::new_v4().as_u128() as u64 >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Foundry, 2026-11-11: an owner restart left each replacement a target to delete.
    /// "Deletion still in flight" and "deletion confirmed" were counted as failures,
    /// so the fresh target was created four minutes after a one-minute deletion.
    #[test]
    fn an_expected_wait_keeps_its_own_delay_and_adds_no_failure() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        assert_eq!(backoff.failed_with("p", now, 1.0), Duration::from_secs(5));
        let waiting = anyhow::Error::from(Waiting {
            delay: Duration::from_secs(10),
            state: "recorded sandbox deletion is still in flight",
        });
        assert_eq!(
            format!("{waiting:#}"),
            "recorded sandbox deletion is still in flight"
        );
        assert!(!permanent(&waiting) && !refused_by_caller(&waiting));
        for _ in 0..6 {
            let delay = super::waiting(&waiting).unwrap();
            assert_eq!(backoff.wait("p", now, delay), Duration::from_secs(10));
            assert!(!backoff.ready("p", now + Duration::from_secs(9)));
            assert!(backoff.ready("p", now + Duration::from_secs(10)));
        }
        assert_eq!(backoff.wait("p", now, Duration::ZERO), Duration::ZERO);
        assert!(backoff.ready("p", now));
        // The next real failure is the second, not the ninth.
        assert_eq!(backoff.failed_with("p", now, 1.0), Duration::from_secs(10));
        assert!(super::waiting(&anyhow::anyhow!("sandbox command exited 74: ")).is_none());
        // A sandbox that waits for a node is looked at again at a steady pace.
        let capacity = no_capacity("OpenShell workspace placement returned");
        assert_eq!(failure_class(&capacity), "capacity");
        for _ in 0..6 {
            let delay = super::waiting(&capacity).unwrap();
            assert_eq!(backoff.wait("p", now, delay), CAPACITY_POLL);
        }
    }

    /// Foundry, 2026-11-11: an owner restart spent the tenant's 120 calls in 20 s.
    /// Each workspace was then refused four times and waited 4, 8, 15 and 33 s, the
    /// last one past the start of the next minute.
    #[test]
    fn a_rate_limit_refusal_waits_a_steady_time_and_adds_no_failure() {
        let refused = crate::openshell::rpc::status_error(
            "OpenShell lookup returned",
            &tonic::Status::internal(
                r#"HTTP 429 Too Many Requests: {"error":{"code":"rate_limited"}}"#,
            ),
        );
        assert!(refused_by_caller(&refused) && !permanent(&refused));
        assert_eq!(waiting_with(&refused, 0.0), Some(Duration::from_secs(10)));
        assert_eq!(waiting_with(&refused, 1.0), Some(Duration::from_secs(20)));
        let mut backoff = Backoff::default();
        let now = Instant::now();
        for _ in 0..8 {
            let delay = super::waiting(&refused).unwrap();
            assert!(delay >= Duration::from_secs(10) && delay <= RATE_LIMITED);
            backoff.wait("p", now, delay);
        }
        // The first real failure after them is still the first.
        assert_eq!(backoff.failed_with("p", now, 1.0), Duration::from_secs(5));
        // Another refusal by the caller's side, such as a failing proxy, still backs off.
        let proxy = crate::openshell::rpc::status_error(
            "OpenShell access returned",
            &tonic::Status::internal("HTTP 502 Bad Gateway: "),
        );
        assert!(refused_by_caller(&proxy) && super::waiting(&proxy).is_none());
    }

    #[test]
    fn failures_double_to_a_cap_and_success_resets() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        assert!(backoff.ready("p", now));
        let delays: Vec<_> = (0..12)
            .map(|_| backoff.failed_with("p", now, 1.0))
            .collect();
        assert_eq!(delays[0], Duration::from_secs(5));
        assert_eq!(delays[1], Duration::from_secs(10));
        assert_eq!(delays[8], Duration::from_secs(1280));
        assert_eq!(delays[9], CAP);
        assert_eq!(delays[11], CAP);
        assert!(!backoff.ready("p", now + CAP - Duration::from_secs(1)));
        assert!(backoff.ready("p", now + CAP));
        assert!(
            backoff.ready("other", now),
            "subjects back off independently"
        );
        backoff.succeeded("p");
        assert!(backoff.ready("p", now));
        assert_eq!(
            backoff.failed_with("p", now, 0.0),
            Duration::from_millis(2500)
        );
    }

    #[test]
    fn a_permanent_failure_parks_until_the_desired_state_changes() {
        let returned = |status: tonic::Status| {
            crate::openshell::rpc::status_error("OpenShell access returned", &status)
        };
        assert!(permanent(&returned(tonic::Status::permission_denied(
            "policy refused"
        ))));
        assert!(permanent(&returned(tonic::Status::invalid_argument("bad"))));
        // A caller's own context over the refusal, as the workspace helper check adds,
        // keeps both readings.
        let helper = |status| returned(status).context("OpenShell guest workspace helper check");
        assert!(permanent(&helper(tonic::Status::permission_denied(
            "policy"
        ))));
        assert!(refused_by_caller(&helper(
            tonic::Status::resource_exhausted("limit")
        )));
        for transient in [
            tonic::Status::resource_exhausted("429"),
            tonic::Status::unavailable("down"),
            tonic::Status::failed_precondition("replay"),
        ] {
            assert!(!permanent(&returned(transient)));
        }
        assert!(!permanent(&anyhow::anyhow!("sandbox did not start")));

        let mut backoff = Backoff::default();
        backoff.park("t", "requested:3");
        assert!(backoff.parked("t", "requested:3"));
        assert!(!backoff.parked("t", "requested:4"), "a new state is tried");
        assert!(!backoff.parked("other", "requested:3"));
        backoff.succeeded("t");
        assert!(!backoff.parked("t", "requested:3"));
    }

    /// A thread restarted every 3 minutes for 6 hours: each boot was a successful
    /// attempt, so the failure backoff reset and the next boot started at once.
    #[test]
    fn consecutive_losses_back_off_and_park_and_a_new_state_resumes() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        let delays: Vec<_> = (0..MAX_LOSSES)
            .map(|_| backoff.lost_with("t", now, 1.0))
            .collect();
        let secs: Vec<_> = delays.iter().map(|(_, d)| d.as_secs()).collect();
        assert_eq!(secs, [5, 10, 20, 40, 80, 160, 300, 300]);
        assert_eq!(delays[7].0, MAX_LOSSES);
        // A successful attempt in between does not forget the losses.
        backoff.succeeded("t");
        assert_eq!(backoff.lost_with("t", now, 1.0).0, MAX_LOSSES + 1);
        backoff.park("t", "lost:4");
        backoff.resume_if_changed("t", "lost:4");
        assert!(backoff.parked("t", "lost:4"), "the same state stays parked");
        backoff.resume_if_changed("t", "requested:4");
        assert!(!backoff.parked("t", "lost:4"));
        assert_eq!(
            backoff.lost_with("t", now, 1.0).0,
            1,
            "a new state starts over"
        );
        // A healthy answer ends the streak.
        backoff.recovered("t");
        assert_eq!(backoff.lost_with("t", now, 1.0).0, 1);
    }

    #[test]
    fn loss_pacing_survives_success_and_readiness_failure() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        backoff.lost_with("w", now, 1.0);
        backoff.lost_with("w", now, 1.0);
        backoff.succeeded("w");
        assert_eq!(backoff.retry_in("w", now), Duration::from_secs(10));
        assert_eq!(backoff.failed_with("w", now, 1.0), Duration::from_secs(10));
        assert!(!backoff.ready("w", now + Duration::from_secs(9)));
        assert!(backoff.ready("w", now + Duration::from_secs(10)));
        for _ in 2..MAX_LOSSES {
            backoff.lost_with("w", now, 1.0);
        }
        backoff.park_after_loss("w", "lost:3");
        backoff.succeeded("w");
        assert!(backoff.stopped_after_losses("w"));
        assert!(backoff.parked("w", "lost:3"));
        backoff.recovered("w");
        backoff.succeeded("w");
        assert!(!backoff.parked("w", "lost:3"));
        assert_eq!(backoff.retry_in("w", now), Duration::ZERO);
    }

    /// A person's retry or message reaches the owner as a new `resumeRequestedAt`.
    #[test]
    fn a_parked_workspace_lapses_without_anyone_asking() {
        let mut backoff = Backoff::default();
        backoff.park("w", "lost:93");
        let now = Instant::now();
        let after = Duration::from_secs(15 * 60);
        assert!(!backoff.lapse("w", now, after), "a fresh park holds");
        assert!(backoff.parked("w", "lost:93"));
        assert!(backoff.lapse("w", now + after, after));
        assert!(
            !backoff.parked("w", "lost:93"),
            "the same state is tried again"
        );
        assert!(backoff.ready("w", now + after));
        assert!(
            !backoff.lapse("w", now + after, after),
            "nothing left to lapse"
        );
    }

    #[test]
    fn a_parked_subject_resumes_when_the_person_asks_again() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        for _ in 0..MAX_LOSSES {
            backoff.lost_with("t", now, 1.0);
        }
        // Studio cleared its request when it recorded the loss, so none is reported.
        backoff.observe("t", "");
        backoff.park_after_loss("t", "lost:4");
        backoff.resume_if_changed("t", "lost:4");
        assert!(backoff.parked("t", "lost:4"), "still parked, no request");
        backoff.observe("t", "2026-11-14T01:00:00Z");
        backoff.resume_if_changed("t", "lost:4");
        assert!(!backoff.parked("t", "lost:4"), "the request resumes it");
        assert_eq!(
            backoff.lost_with("t", now, 1.0).0,
            1,
            "with a full set of tries"
        );
        // A park after failed attempts keeps the request that led to it: the same one
        // does not resume it, a newer one does.
        backoff.park("t", "requested:4");
        backoff.observe("t", "2026-11-14T01:00:00Z");
        backoff.resume_if_changed("t", "requested:4");
        assert!(backoff.parked("t", "requested:4"));
        backoff.observe("t", "2026-11-14T02:00:00Z");
        backoff.resume_if_changed("t", "requested:4");
        assert!(!backoff.parked("t", "requested:4"));
        // An older Studio reports nothing, so only a state change resumes.
        backoff.observe("old", "");
        backoff.park("old", "lost:1");
        backoff.resume_if_changed("old", "lost:1");
        assert!(backoff.parked("old", "lost:1"));
    }

    /// Foundry hosted, 27 Nov 2026: a team workspace's saved create listed an OpenRouter
    /// connection that was later unselected; Studio refused it and the owner parked the
    /// workspace for good. A provider change gives it one more attempt.
    #[test]
    fn a_parked_subject_resumes_when_its_providers_change() {
        let mut backoff = Backoff::default();
        backoff.observe_providers("w", "7");
        backoff.park("w", "requested:3");
        backoff.observe_providers("w", "7");
        assert!(
            backoff.parked("w", "requested:3"),
            "the same providers stay parked"
        );
        backoff.observe_providers("w", "8");
        assert!(
            !backoff.parked("w", "requested:3"),
            "a provider change resumes it"
        );
        // A first report is not a change.
        backoff.park("x", "requested:1");
        backoff.observe_providers("x", "2");
        assert!(backoff.parked("x", "requested:1"));
    }

    #[test]
    fn failed_attempts_are_exhausted_after_the_bound() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        for _ in 0..MAX_FAILURES - 1 {
            backoff.failed_with("t", now, 1.0);
        }
        assert!(!backoff.exhausted("t"));
        backoff.failed_with("t", now, 1.0);
        assert!(backoff.exhausted("t"));
    }

    #[test]
    fn a_workspace_that_did_not_start_is_started_again_after_a_growing_delay() {
        let room = anyhow::Error::from(StartWait::Room);
        let slow = anyhow::Error::from(StartWait::Slow);
        assert_eq!(failure_class(&StartWait::DiskLost.into()), "startup_failed");
        assert_eq!(failure_class(&room), "capacity");
        assert_eq!(failure_class(&slow), "provisioning_timeout");
        assert_eq!(journal_outcome(&slow).0, "waiting_to_start");
        assert!(!permanent(&room) && !refused_by_caller(&room));
        let refused = |status: tonic::Status| {
            limit_is_a_wait(crate::openshell::rpc::status_error(
                "start returned",
                &status,
            ))
        };
        let limited = refused(tonic::Status::resource_exhausted("too many sandboxes"));
        assert_eq!(limited.downcast_ref::<StartWait>(), Some(&StartWait::Room));
        assert!(!permanent(&limited));
        assert!(journal_outcome(&limited).1.contains("too many sandboxes"));
        let other = refused(tonic::Status::failed_precondition("stop the sandbox"));
        assert!(other.downcast_ref::<StartWait>().is_none());
        let node = limit_is_a_wait(no_capacity("lookup returned"));
        assert!(awaiting_capacity(&node) && node.downcast_ref::<StartWait>().is_none());
        let within = |ended, seconds| {
            let delay = start_again_in(ended);
            let full = Duration::from_secs(seconds);
            assert!(delay >= full / 2 && delay <= full, "{ended}: {delay:?}");
        };
        for (ended, seconds) in [(1, 5), (2, 10), (3, 20), (6, 160), (7, 300), (500, 300)] {
            within(ended, seconds);
        }
    }

    #[test]
    fn jitter_stays_in_unit_range() {
        for _ in 0..1000 {
            let value = jitter();
            assert!((0.0..1.0).contains(&value));
        }
    }

    #[test]
    fn a_wait_for_a_node_is_journaled_as_a_wait_not_a_refusal() {
        let error = no_capacity("OpenShell placement returned");
        let (event, reason) = journal_outcome(&error);
        assert_eq!(
            (event, reason.as_str()),
            ("waiting_for_capacity", NO_CAPACITY)
        );
        // Classification still sees the refusal marker and the capacity class.
        assert!(refused_by_caller(&error));
        assert_eq!(failure_class(&error), "capacity");
        let (event, reason) = journal_outcome(&anyhow::anyhow!("sandbox command exited 74"));
        assert_eq!(
            (event, reason.as_str()),
            ("failed", "sandbox command exited 74")
        );
    }
}
