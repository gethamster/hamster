//! Transactions that keep the organization's row, or wait for it, longer than [`LONG`]. Every
//! access check locks that row until its transaction ends, so one slow transaction holds up
//! everyone in the organization, for seconds that the look at long transactions is too rare to
//! see.
//!
//! PostgreSQL shows the lock without a query on the caller's path. A transaction that locked a
//! row of a table keeps a row-level mode on the table until it ends, and one that waits for a
//! row also has a lock on the row's tuple. One that waits its turn in the line in front of the
//! row (`authz::share_organization`) waits for the advisory lock that is the line. A look costs
//! one short query.
use super::{
    LOOK_EVERY,
    holders::{Hold, LEDGER, blockers, without_values},
};
use chrono::{DateTime, Utc};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// A lock kept, or waited for, longer than this is logged.
pub(super) const LONG: Duration = Duration::from_secs(2);

/// What a transaction does with the organization's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doing {
    Holds,
    WaitsFor,
}

impl Doing {
    fn words(self) -> &'static str {
        match self {
            Self::Holds => "holds",
            Self::WaitsFor => "waits for",
        }
    }
}

/// A transaction at the organization's row, at one look.
#[derive(Debug, Clone)]
struct Session {
    pid: i32,
    began: DateTime<Utc>,
    /// How long the transaction has been open.
    open: Duration,
    doing: Doing,
    hold: Option<Hold>,
}

/// A transaction that has done the same thing at the row since `since`.
struct Seen {
    session: Session,
    since: Instant,
    reported: bool,
}

/// What a look found worth a line.
#[derive(Debug)]
struct Finding {
    session: Session,
    lasted: Duration,
    over: bool,
}

/// The transactions at the organization's row since the last look.
#[derive(Default)]
pub(super) struct Watch {
    seen: HashMap<(i32, DateTime<Utc>), Seen>,
}

impl Watch {
    /// Looks once over `conn`, the watcher's own connection, and logs each transaction of
    /// `application` that has held the row or waited for it longer than [`LONG`]: once when it
    /// is found, and once when it is over.
    pub(super) async fn look(
        &mut self,
        conn: &mut sqlx::PgConnection,
        application: &str,
    ) -> Result<(), sqlx::Error> {
        let sessions = read(conn, application).await?;
        for finding in self.compare(sessions, Instant::now()) {
            log(conn, &finding).await?;
        }
        Ok(())
    }

    /// Takes in what one look found, and returns what became long or is over since the last.
    fn compare(&mut self, sessions: Vec<Session>, now: Instant) -> Vec<Finding> {
        let mut before = std::mem::take(&mut self.seen);
        let mut findings = Vec::new();
        for session in sessions {
            let key = (session.pid, session.began);
            // It may have come to the row at any moment since the last look.
            let at_most = session.open.min(LOOK_EVERY);
            let same = match before.remove(&key) {
                Some(seen) if seen.session.doing == session.doing => Some(seen),
                Some(seen) => {
                    findings.extend(seen.over(now));
                    None
                }
                None => None,
            };
            let mut seen = same.unwrap_or_else(|| Seen {
                since: now.checked_sub(at_most).unwrap_or(now),
                session,
                reported: false,
            });
            let lasted = now.duration_since(seen.since);
            if !seen.reported && lasted > LONG {
                seen.reported = true;
                findings.push(Finding {
                    session: seen.session.clone(),
                    lasted,
                    over: false,
                });
            }
            self.seen.insert(key, seen);
        }
        findings.extend(before.into_values().filter_map(|seen| seen.over(now)));
        findings
    }
}

impl Seen {
    /// The end of a wait or a hold, when its beginning was reported.
    fn over(self, now: Instant) -> Option<Finding> {
        self.reported.then(|| Finding {
            lasted: now.duration_since(self.since),
            session: self.session,
            over: true,
        })
    }
}

/// Every transaction of `application` that holds a row of the organizations, or waits for one.
async fn read(
    conn: &mut sqlx::PgConnection,
    application: &str,
) -> Result<Vec<Session>, sqlx::Error> {
    // `AccessShareLock` is a plain read, which locks no row.
    let rows: Vec<(i32, DateTime<Utc>, f64, bool)> = sqlx::query_as(
        "SELECT a.pid,a.xact_start,\
         greatest(extract(epoch FROM clock_timestamp()-a.xact_start),0)::float8,\
         bool_or(l.locktype='tuple' OR NOT l.granted) \
         FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid \
         WHERE l.database=(SELECT oid FROM pg_database WHERE datname=current_database()) \
         AND (l.relation=to_regclass('organizations') AND l.mode<>'AccessShareLock' \
         OR l.locktype='advisory' AND l.classid=$2::int4::oid AND l.objsubid=2) \
         AND a.application_name=$1 AND a.xact_start IS NOT NULL \
         GROUP BY a.pid,a.xact_start",
    )
    .bind(application)
    .bind(crate::authz::ORGANIZATION_LINE)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(pid, began, open, waits)| Session {
            pid,
            began,
            open: Duration::try_from_secs_f64(open).unwrap_or_default(),
            doing: if waits { Doing::WaitsFor } else { Doing::Holds },
            hold: LEDGER.hold(pid),
        })
        .collect())
}

/// A session as PostgreSQL shows it: its state, what it waits for, its statement and the
/// sessions it waits behind.
type Now = (Option<String>, String, Option<String>, Vec<i32>);

/// One line for `finding`: the route or job, the trace and how long, never a value.
async fn log(conn: &mut sqlx::PgConnection, finding: &Finding) -> Result<(), sqlx::Error> {
    let session = &finding.session;
    let part = session.hold.as_ref().map_or("unknown", |hold| &*hold.part);
    let trace = session.hold.as_ref().map_or("", Hold::trace);
    let doing = session.doing.words();
    let secs = finding.lasted.as_secs_f64();
    if finding.over {
        tracing::warn!(
            pid = session.pid,
            part,
            trace,
            doing,
            secs,
            "A long hold of the organization's lock, or a long wait for it, is over"
        );
        return Ok(());
    }
    // What it does now, and who it waits behind. It may have ended since the look.
    let now: Option<Now> = sqlx::query_as(
        "SELECT state,concat_ws(':',wait_event_type,wait_event),left(query,4000),\
         CASE WHEN wait_event_type='Lock' THEN pg_blocking_pids(pid) ELSE '{}' END \
         FROM pg_stat_activity WHERE pid=$1 AND xact_start=$2",
    )
    .bind(session.pid)
    .bind(session.began)
    .fetch_optional(&mut *conn)
    .await?;
    let (state, wait, statement, blocking) = now.unwrap_or_default();
    let blocked_by = blockers(conn, &blocking).await?;
    tracing::warn!(
        pid = session.pid,
        part,
        trace,
        doing,
        secs,
        state = state.as_deref().unwrap_or("ended"),
        wait,
        statement = without_values(statement.as_deref().unwrap_or("")),
        blocked_by = blocked_by.as_deref().unwrap_or(""),
        "A transaction holds the organization's lock, or waits for it, for long"
    );
    Ok(())
}

#[cfg(test)]
#[path = "organization_lock_tests.rs"]
mod tests;
