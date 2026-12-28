//! Ends Studio when its main pool stands still, so that the service manager starts it again.
//!
//! Tasks that hold every connection and never go on leave a Studio that is alive and answers
//! nobody. `/healthz` touches nothing, and `/readyz` cannot tell a busy pool from a dead one, so
//! nothing else restarts it. The sign is that for [`STANDS_STILL`] every connection was in use and
//! none was handed out, although Studio's own loops ask for one every second. A pool that is only
//! overloaded still hands them out: no statement runs longer than
//! [`STATEMENT_LIMIT`](super::STATEMENT_LIMIT). A database that is slow or away is not that sign,
//! and a restart would not help it: the watcher's own connection must get answers all that time.
use super::holders::Holder;
use sqlx::postgres::PgPoolOptions;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use system_service_lifecycle::shutdown::Shutdown;
use tokio::time::Instant;

/// How long the pool hands out nothing before Studio ends.
const STANDS_STILL: Duration = Duration::from_secs(10 * 60);
/// How long Studio must have served before it ends itself, so it does so at most once in that
/// time and never while it starts. Before that it only reports.
const SERVED: Duration = Duration::from_secs(30 * 60);
/// How long the orderly stop may take. Longer than open requests get to finish by default
/// (25 s) and the last telemetry write together.
const STOP_LIMIT: Duration = Duration::from_secs(60);
/// The longest time between two looks that still counts as watching.
const UNWATCHED: Duration = Duration::from_secs(30);

/// Joins the main pool, the watcher that sees it stand still, and the process that then stops.
#[derive(Clone)]
pub struct Restart(Arc<Inner>);

struct Inner {
    /// Connections the pool handed out so far.
    given: AtomicU64,
    serving: OnceLock<Instant>,
    asked: tokio::sync::watch::Sender<bool>,
    stands_still: Duration,
    served: Duration,
}

impl Default for Restart {
    fn default() -> Self {
        Self::after(STANDS_STILL, SERVED)
    }
}

impl Restart {
    pub(super) fn after(stands_still: Duration, served: Duration) -> Self {
        Self(Arc::new(Inner {
            given: AtomicU64::new(0),
            serving: OnceLock::new(),
            asked: tokio::sync::watch::Sender::new(false),
            stands_still,
            served,
        }))
    }

    /// `options` of [`pool_options_with`](super::pool_options_with) for a pool whose handed out
    /// connections are counted.
    pub fn count(&self, options: PgPoolOptions) -> PgPoolOptions {
        let (new, reused) = (self.0.clone(), self.0.clone());
        options
            .after_connect(move |conn, _| {
                new.given.fetch_add(1, Ordering::Relaxed);
                Box::pin(super::opened(conn))
            })
            .before_acquire(move |conn, meta| {
                reused.given.fetch_add(1, Ordering::Relaxed);
                Box::pin(super::check_before_acquire(conn, meta))
            })
    }

    /// Studio answers requests from now on.
    pub fn serving(&self) {
        let _ = self.0.serving.set(Instant::now());
    }

    /// Whether Studio stops because of this, so it must end with an error.
    pub fn is_asked(&self) -> bool {
        *self.0.asked.borrow()
    }

    pub(super) fn ask(&self) {
        self.0.asked.send_replace(true);
    }

    /// Stops at `signal`, or when the pool stands still. The second stop has a limit of its own,
    /// because what holds the connections may also hold up the stop.
    pub fn or(&self, signal: Shutdown) -> Shutdown {
        self.or_after(signal, || {
            // A thread, so it works also when the runtime cannot stop.
            std::thread::spawn(|| {
                std::thread::sleep(STOP_LIMIT);
                std::process::exit(1);
            });
        })
    }

    fn or_after(&self, signal: Shutdown, limit: impl FnOnce() + Send + 'static) -> Shutdown {
        let (shutdown, stop) = Shutdown::manual();
        let mut asked = self.0.asked.subscribe();
        let asked = async move {
            // Without a sender nobody can ask any more.
            if asked.wait_for(|asked| *asked).await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::spawn(async move {
            tokio::select! {
                () = signal.requested() => {}
                () = asked => limit(),
            }
            stop();
        });
        shutdown
    }
}

/// What to do about a pool that stands still.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Due {
    /// Studio has not served long enough to end.
    Report,
    End,
}

/// The time the pool has stood still.
#[derive(Default)]
pub(super) struct Standstill {
    since: Option<Instant>,
    given: u64,
    looked: Option<Instant>,
    reported: bool,
}

impl Standstill {
    /// What is due at `now`, when the database just answered. `full` says whether every
    /// connection of the pool is in use.
    pub(super) fn look(&mut self, restart: &Restart, full: bool, now: Instant) -> Option<Due> {
        let given = restart.0.given.load(Ordering::Relaxed);
        let unwatched = self
            .looked
            .is_some_and(|at| now.duration_since(at) > UNWATCHED);
        self.looked = Some(now);
        if !full || given != self.given || unwatched {
            self.since = None;
        }
        self.given = given;
        if !full {
            return None;
        }
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < restart.0.stands_still {
            return None;
        }
        let served = restart
            .0
            .serving
            .get()
            .is_some_and(|at| now.duration_since(*at) >= restart.0.served);
        if served {
            Some(Due::End)
        } else if self.reported {
            None
        } else {
            Some(Due::Report)
        }
    }

    /// The database did not answer: the time starts again.
    pub(super) fn unanswered(&mut self) {
        self.since = None;
    }

    /// Logs the one report about it.
    pub(super) fn report(
        &mut self,
        due: &Due,
        pool: &sqlx::PgPool,
        holders: &[Holder],
        now: Instant,
    ) {
        self.reported = true;
        let secs = self
            .since
            .map_or(0, |since| now.duration_since(since).as_secs());
        let next = match due {
            Due::Report => "Studio started too recently to restart itself",
            Due::End => "Studio stops so that it is started again",
        };
        // Error reporting keeps the message and `error`, and cuts them; the log keeps it all.
        let error = join(holders, Holder::doing);
        let connections = join(holders, |holder| {
            format!(
                "{}, statement: {}, blocked by: {}",
                holder.doing(),
                holder.statement,
                holder.blocked_by.as_deref().unwrap_or("nothing")
            )
        });
        tracing::error!(
            size = pool.size(),
            idle = pool.num_idle(),
            max = pool.options().get_max_connections(),
            secs,
            error,
            connections,
            "No database connection was handed out for a long time. {next}"
        );
    }
}

fn join(holders: &[Holder], text: impl Fn(&Holder) -> String) -> String {
    holders.iter().map(text).collect::<Vec<_>>().join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOK: Duration = super::super::WATCH_EVERY;

    fn served_since(start: Instant) -> Restart {
        let restart = Restart::default();
        restart.0.serving.set(start).expect("not serving yet");
        restart
    }

    /// Looks every five seconds from `from` for `lasting`, and returns when something was due.
    fn looks(
        standstill: &mut Standstill,
        restart: &Restart,
        from: Instant,
        lasting: Duration,
        mut each: impl FnMut(&mut Standstill, Duration),
    ) -> Vec<(Duration, Due)> {
        let mut found = Vec::new();
        let mut at = Duration::ZERO;
        while at <= lasting {
            if let Some(due) = standstill.look(restart, true, from + at) {
                standstill.reported = true;
                found.push((at, due));
            }
            each(standstill, at);
            at += LOOK;
        }
        found
    }

    #[test]
    fn a_pool_that_stands_still_for_ten_minutes_ends_a_studio_that_served_for_thirty() {
        let start = Instant::now();
        let restart = served_since(start);
        let from = start + SERVED;
        let found = looks(
            &mut Standstill::default(),
            &restart,
            from,
            STANDS_STILL,
            |_, _| {},
        );
        assert_eq!(found, [(STANDS_STILL, Due::End)]);
    }

    #[test]
    fn a_younger_studio_reports_once_and_ends_only_when_it_is_old_enough() {
        let start = Instant::now();
        let restart = served_since(start);
        let found = looks(
            &mut Standstill::default(),
            &restart,
            start,
            SERVED,
            |_, _| {},
        );
        assert_eq!(found, [(STANDS_STILL, Due::Report), (SERVED, Due::End)]);

        let starting = Restart::default();
        let found = looks(
            &mut Standstill::default(),
            &starting,
            start,
            SERVED * 4,
            |_, _| {},
        );
        assert_eq!(
            found,
            [(STANDS_STILL, Due::Report)],
            "it does not serve yet"
        );
    }

    #[test]
    fn a_connection_handed_out_in_between_starts_the_time_again() {
        let start = Instant::now();
        let restart = served_since(start);
        let given = STANDS_STILL - LOOK;
        let found = looks(
            &mut Standstill::default(),
            &restart,
            start + SERVED,
            STANDS_STILL * 2,
            |_, at| {
                if at == given {
                    restart.0.given.fetch_add(1, Ordering::Relaxed);
                }
            },
        );
        // The next look sees it, and the time starts there.
        assert_eq!(
            found.first().map(|(at, _)| *at),
            Some(given + LOOK + STANDS_STILL)
        );

        let mut standstill = Standstill::default();
        let from = start + SERVED;
        assert_eq!(standstill.look(&restart, true, from), None);
        let later = from + STANDS_STILL;
        assert_eq!(standstill.look(&restart, false, later), None, "one is free");
        assert_eq!(standstill.look(&restart, true, later + LOOK), None);
    }

    #[test]
    fn a_database_that_does_not_answer_starts_the_time_again() {
        let start = Instant::now();
        let restart = served_since(start);
        let from = start + SERVED;
        let found = looks(
            &mut Standstill::default(),
            &restart,
            from,
            STANDS_STILL * 6,
            |standstill, at| {
                if at.as_secs() % 300 == 0 {
                    standstill.unanswered();
                }
            },
        );
        assert!(found.is_empty(), "{found:?}");

        // Nor does time count in which nobody looked, for example while the machine slept.
        let mut standstill = Standstill::default();
        assert_eq!(standstill.look(&restart, true, from), None);
        assert_eq!(standstill.look(&restart, true, from + STANDS_STILL), None);
    }

    #[tokio::test]
    async fn a_standstill_stops_the_process_as_a_signal_does() {
        let (signal, _never) = Shutdown::manual();
        let restart = Restart::default();
        let (limited, limit) = std::sync::mpsc::channel();
        let shutdown = restart.or_after(signal, move || limited.send(()).expect("listening"));
        assert!(!restart.is_asked());
        restart.ask();
        shutdown.requested().await;
        assert!(restart.is_asked());
        assert!(limit.try_recv().is_ok(), "the stop has a limit");

        let (signal, terminate) = Shutdown::manual();
        let restart = Restart::default();
        let shutdown = restart.or_after(signal, || panic!("a signal needs no other limit"));
        terminate();
        shutdown.requested().await;
        assert!(!restart.is_asked(), "a stop by a signal is no error");
    }
}
