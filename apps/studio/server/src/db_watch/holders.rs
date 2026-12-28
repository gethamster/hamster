//! Who holds Studio's database connections: which part of Studio took each one and when, what
//! it runs, and who it waits behind. A connection held outside a transaction looks idle to
//! Postgres, so Studio keeps its own ledger of what it handed out.
//!
//! sqlx tells its hooks how old a connection is, not which one it is. The ledger learns the
//! backend's pid when a connection opens, keeps the opening times at least [`APART`] from each
//! other, and so finds the connection by its age without a query on the caller's path.
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The least time between two connections' opening times.
const APART: Duration = Duration::from_millis(2);
/// Characters of a statement a report shows.
const STATEMENT: usize = 300;

pub(super) static LEDGER: Ledger = Ledger {
    entries: Mutex::new(Vec::new()),
    opening: tokio::sync::Mutex::const_new(None),
};

pub(super) struct Ledger {
    entries: Mutex<Vec<Entry>>,
    /// When the newest connection opened. Held while one opens, so their times stay apart.
    opening: tokio::sync::Mutex<Option<Instant>>,
}

struct Entry {
    pid: i32,
    opened: Instant,
    held: Option<Hold>,
}

/// A connection in use.
#[derive(Debug, Clone)]
pub(super) struct Hold {
    pub part: Arc<str>,
    /// The trace of the request it was taken in; none in a job of Studio's own.
    trace: Option<Arc<str>>,
    pub since: Instant,
}

impl Hold {
    fn now() -> Self {
        Self {
            part: studio_core::db_pool::current_part(),
            trace: studio_core::onboarding::current_trace(),
            since: Instant::now(),
        }
    }

    /// The request's trace, or nothing.
    pub(super) fn trace(&self) -> &str {
        self.trace.as_deref().unwrap_or("")
    }

    /// The part and, for a request, its trace.
    fn named(&self) -> String {
        match &self.trace {
            Some(trace) => format!("{}, trace {trace}", self.part),
            None => self.part.to_string(),
        }
    }
}

impl Ledger {
    /// Backend `pid` just opened, for the caller.
    pub(super) async fn opened(&self, pid: i32) {
        let mut newest = self.opening.lock().await;
        if newest.is_some_and(|at| at.elapsed() < APART) {
            tokio::time::sleep(APART).await;
        }
        let opened = Instant::now();
        *newest = Some(opened);
        let mut entries = self.entries();
        entries.retain(|entry| entry.pid != pid);
        entries.push(Entry {
            pid,
            opened,
            held: Some(Hold::now()),
        });
    }

    /// The caller took the pooled connection that is `age` old.
    pub(super) fn acquired(&self, age: Duration) {
        let Some(opened) = Instant::now().checked_sub(age) else {
            return;
        };
        let mut entries = self.entries();
        let entry = entries
            .iter_mut()
            .filter(|entry| entry.opened <= opened)
            .max_by_key(|entry| entry.opened);
        // One already in use would be a mismatch: rather no name than a wrong one.
        if let Some(entry) = entry.filter(|entry| entry.held.is_none()) {
            entry.held = Some(Hold::now());
        }
    }

    /// Backend `pid` went back to its pool.
    pub(super) fn released(&self, pid: i32) {
        if let Some(entry) = self.entries().iter_mut().find(|entry| entry.pid == pid) {
            entry.held = None;
        }
    }

    /// Who holds backend `pid`.
    pub(super) fn hold(&self, pid: i32) -> Option<Hold> {
        self.entries()
            .iter()
            .find(|entry| entry.pid == pid)
            .and_then(|entry| entry.held.clone())
    }

    /// Forgets every connection but `open`: a connection closed while in use is never released.
    fn keep(&self, open: &[i32]) {
        // One that opened after `open` was read is not in it yet.
        self.entries().retain(|entry| {
            open.contains(&entry.pid) || entry.opened.elapsed() < Duration::from_secs(60)
        });
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A Studio connection in use.
#[derive(Debug)]
pub(super) struct Holder {
    pub pid: i32,
    /// The part of Studio that took it, when known.
    pub part: Option<Arc<str>>,
    pub trace: Option<Arc<str>>,
    pub held_secs: f64,
    pub in_transaction: bool,
    pub state: String,
    /// How long it has been in that state.
    pub state_secs: f64,
    pub wait: String,
    /// The statement it runs, or ran last, without its values.
    pub statement: String,
    pub blocked_by: Option<String>,
}

impl Holder {
    /// What it does and for how long, without its statement.
    pub(super) fn doing(&self) -> String {
        format!(
            "pid {}: {} for {:.0} s, waits for {}, taken {:.0} s ago by {}",
            self.pid,
            self.state,
            self.state_secs,
            if self.wait.is_empty() {
                "nothing"
            } else {
                &self.wait
            },
            self.held_secs,
            self.part.as_deref().unwrap_or("unknown"),
        )
    }
}

/// A session another one waits behind.
#[derive(sqlx::FromRow)]
struct Blocker {
    pid: i32,
    application_name: Option<String>,
    state: Option<String>,
    query: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Backend {
    pid: i32,
    state: Option<String>,
    wait: Option<String>,
    transaction_secs: Option<f64>,
    state_secs: Option<f64>,
    query: String,
    blocking: Vec<i32>,
}

/// Every connection of `application` in use, longest held first. Read over `conn`, the
/// watcher's own connection, so a full pool cannot hold it back.
pub(super) async fn read(
    conn: &mut sqlx::PgConnection,
    application: &str,
) -> Result<Vec<Holder>, sqlx::Error> {
    let backends: Vec<Backend> = sqlx::query_as(
        "SELECT a.pid,a.state,concat_ws(':',a.wait_event_type,a.wait_event) AS wait,\
         extract(epoch FROM clock_timestamp()-a.xact_start)::float8 AS transaction_secs,\
         extract(epoch FROM clock_timestamp()-a.state_change)::float8 AS state_secs,\
         left(a.query,4000) AS query,\
         CASE WHEN a.wait_event_type='Lock' THEN pg_blocking_pids(a.pid) ELSE '{}' END AS blocking \
         FROM pg_stat_activity a WHERE a.datname=current_database() AND a.application_name=$1 \
         AND a.pid<>pg_backend_pid()",
    )
    .bind(application)
    .fetch_all(&mut *conn)
    .await?;
    LEDGER.keep(&backends.iter().map(|b| b.pid).collect::<Vec<_>>());
    let mut holders = Vec::new();
    for backend in backends {
        let hold = LEDGER.hold(backend.pid);
        let busy = backend
            .state
            .as_deref()
            .is_some_and(|state| state != "idle");
        if hold.is_none() && !busy {
            continue;
        }
        holders.push(Holder {
            pid: backend.pid,
            held_secs: hold.as_ref().map_or_else(
                || {
                    backend
                        .transaction_secs
                        .or(backend.state_secs)
                        .unwrap_or(0.0)
                },
                |hold| hold.since.elapsed().as_secs_f64(),
            ),
            trace: hold.as_ref().and_then(|hold| hold.trace.clone()),
            part: hold.map(|hold| hold.part),
            in_transaction: backend.transaction_secs.is_some(),
            state: backend.state.unwrap_or_default(),
            state_secs: backend.state_secs.unwrap_or(0.0),
            wait: backend.wait.unwrap_or_default(),
            statement: without_values(&backend.query),
            blocked_by: blockers(conn, &backend.blocking).await?,
        });
    }
    holders.sort_by(|a, b| b.held_secs.total_cmp(&a.held_secs));
    Ok(holders)
}

/// The sessions `pids`, Studio's or not, with the last statement of each.
pub(super) async fn blockers(
    conn: &mut sqlx::PgConnection,
    pids: &[i32],
) -> Result<Option<String>, sqlx::Error> {
    if pids.is_empty() {
        return Ok(None);
    }
    let sessions: Vec<Blocker> = sqlx::query_as(
        "SELECT pid,application_name,state,left(query,4000) AS query FROM pg_stat_activity WHERE pid=ANY($1) ORDER BY xact_start",
    )
    .bind(pids)
    .fetch_all(conn)
    .await?;
    let named: Vec<String> = sessions
        .into_iter()
        .map(|session| {
            let part = LEDGER
                .hold(session.pid)
                .map(|hold| format!("{}, ", hold.named()))
                .unwrap_or_default();
            format!(
                "pid {} ({}, {part}{}): {}",
                session.pid,
                session.application_name.unwrap_or_default(),
                session.state.unwrap_or_default(),
                without_values(&session.query.unwrap_or_default())
            )
        })
        .collect();
    Ok(Some(named.join("; ")))
}

/// Logs one line for the shortage and one for each holder.
pub(super) fn log(pool: &sqlx::PgPool, holders: &[Holder]) {
    tracing::error!(
        size = pool.size(),
        idle = pool.num_idle(),
        max = pool.options().get_max_connections(),
        held = holders.len(),
        waiting_for_a_lock = holders.iter().filter(|h| h.blocked_by.is_some()).count(),
        "No database connection is free"
    );
    for holder in holders {
        tracing::warn!(
            pid = holder.pid,
            part = holder.part.as_deref().unwrap_or("unknown"),
            trace = holder.trace.as_deref().unwrap_or(""),
            held_secs = holder.held_secs,
            in_transaction = holder.in_transaction,
            state = holder.state,
            state_secs = holder.state_secs,
            wait = holder.wait,
            statement = holder.statement,
            blocked_by = holder.blocked_by.as_deref().unwrap_or(""),
            "Holds a database connection"
        );
    }
}

/// `sql` with every literal replaced by `?` and every comment left out, on one line and cut
/// short. Bound values are never in it; what is left out is what a statement, or a person's
/// `psql`, wrote out. A quoted name is kept only when it is a plain one.
pub(super) fn without_values(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() && out.chars().count() < STATEMENT {
        let here = chars[at];
        let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
        let after_word = at > 0 && word(chars[at - 1]);
        if let Some(end) = end_of_comment(&chars, at) {
            at = end;
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else if here == '"' {
            let end = end_of_name(&chars, at);
            let name = &chars[at + 1..(end - 1).max(at + 1)];
            if name.iter().all(|c| c.is_ascii_alphabetic() || *c == '_') {
                out.extend(&chars[at..end]);
            } else {
                out.push_str("\"?\"");
            }
            at = end;
        } else if here == '\'' {
            at = end_of_quoted(&chars, at);
            out.push('?');
        } else if let Some(end) = end_of_dollar_quoted(&chars, at).filter(|_| !after_word) {
            at = end;
            out.push('?');
        } else if here.is_ascii_digit() && !after_word {
            while at < chars.len() && (chars[at].is_ascii_alphanumeric() || chars[at] == '.') {
                at += 1;
            }
            out.push('?');
        } else if here.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            at += 1;
        } else {
            out.push(here);
            at += 1;
        }
    }
    out.trim().chars().take(STATEMENT).collect()
}

/// Past the comment that opens at `start`, if one does. A `/* */` comment can hold others.
fn end_of_comment(chars: &[char], start: usize) -> Option<usize> {
    let pair = |at: usize| (chars.get(at).copied(), chars.get(at + 1).copied());
    match pair(start) {
        (Some('-'), Some('-')) => Some(
            chars[start..]
                .iter()
                .position(|c| matches!(c, '\n' | '\r'))
                .map_or(chars.len(), |found| start + found),
        ),
        (Some('/'), Some('*')) => {
            let (mut at, mut depth) = (start + 2, 1);
            while at < chars.len() && depth > 0 {
                match pair(at) {
                    (Some('/'), Some('*')) => (at, depth) = (at + 2, depth + 1),
                    (Some('*'), Some('/')) => (at, depth) = (at + 2, depth - 1),
                    _ => at += 1,
                }
            }
            Some(at)
        }
        _ => None,
    }
}

/// Past the `"name"` that opens at `start`; past the end when it was cut off.
fn end_of_name(chars: &[char], start: usize) -> usize {
    let mut at = start + 1;
    while at < chars.len() {
        match chars[at] {
            '"' if chars.get(at + 1) == Some(&'"') => at += 2,
            '"' => return at + 1,
            _ => at += 1,
        }
    }
    chars.len()
}

/// Past the literal that opens at `start`; past the end when it was cut off. A backslash
/// escapes a quote only in an `E''` literal, and in the parts that continue it after a line
/// break.
fn end_of_quoted(chars: &[char], start: usize) -> usize {
    let escapes = start > 0
        && matches!(chars[start - 1], 'e' | 'E')
        && (start < 2 || !(chars[start - 2].is_alphanumeric() || chars[start - 2] == '_'));
    let mut at = start + 1;
    while at < chars.len() {
        match chars[at] {
            '\\' if escapes => at += 2,
            '\'' if chars.get(at + 1) == Some(&'\'') => at += 2,
            '\'' => match continued(chars, at + 1).filter(|_| escapes) {
                Some(next) => at = next + 1,
                None => return at + 1,
            },
            _ => at += 1,
        }
    }
    chars.len()
}

/// Where the literal that ended before `at` goes on: at a quote after white space or comments
/// with a line break among them.
fn continued(chars: &[char], mut at: usize) -> Option<usize> {
    let mut line_break = false;
    loop {
        let here = *chars.get(at)?;
        if here.is_whitespace() {
            line_break |= matches!(here, '\n' | '\r');
            at += 1;
        } else if let Some(end) = end_of_comment(chars, at) {
            at = end;
        } else {
            return (here == '\'' && line_break).then_some(at);
        }
    }
}

/// Past the `$tag$…$tag$` literal that opens at `start`, if one does. `$1` is a parameter.
fn end_of_dollar_quoted(chars: &[char], start: usize) -> Option<usize> {
    if chars[start] != '$' {
        return None;
    }
    let mut end = start + 1;
    while chars
        .get(end)
        .is_some_and(|c| c.is_alphabetic() || *c == '_' || (end > start + 1 && c.is_numeric()))
    {
        end += 1;
    }
    if chars.get(end) != Some(&'$') {
        return None;
    }
    let tag = &chars[start..=end];
    let body = end + 1;
    Some(
        chars[body..]
            .windows(tag.len())
            .position(|window| window == tag)
            .map_or(chars.len(), |found| body + found + tag.len()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reported_statement_has_no_values() {
        for (sql, shown) in [
            (
                "SELECT name FROM users\n  WHERE email='max@example.com' AND id=$1 LIMIT 20",
                "SELECT name FROM users WHERE email=? AND id=$1 LIMIT ?",
            ),
            (
                "SELECT 'it''s', E'a\\'b', $$body$$, $x$ 'y' $x$, t1.c2 FROM t1",
                "SELECT ?, E?, ?, ?, t1.c2 FROM t1",
            ),
            (
                "SELECT 1 WHERE path='C:\\' AND name='Max'",
                "SELECT ? WHERE path=? AND name=?",
            ),
            ("SELECT 'cut off in the mid", "SELECT ?"),
            (
                "UPDATE t SET n=-3.5e7,\"col 9\"=1",
                "UPDATE t SET n=-?,\"?\"=?",
            ),
            (
                "SELECT 1 -- it's for max@example.com\nFROM t WHERE a='x@example.com'",
                "SELECT ? FROM t WHERE a=?",
            ),
            (
                "/* don't /* nested ' */ still ' */ SELECT a--b'\n, 'x@example.com'/**/'y'",
                "SELECT a , ? ?",
            ),
            ("SELECT a /* cut off, isn't it", "SELECT a"),
            (
                "SELECT \"it's\", 'x@example.com' AS \"max@example.com\", \"plain_name\"",
                "SELECT \"?\", ? AS \"?\", \"plain_name\"",
            ),
            (
                "SELECT E'a' -- b\n 'c\\'max@example.com', 'd'",
                "SELECT E?, ?",
            ),
            ("SELECT \"date\"$$x@example.com$$", "SELECT \"date\"?"),
            ("SELECT \"cut off max@example.com", "SELECT \"?\""),
            (
                "SELECT '--', '/*', a-1, b/2, c*3",
                "SELECT ?, ?, a-?, b/?, c*?",
            ),
        ] {
            assert_eq!(without_values(sql), shown);
        }
        assert!(without_values(&"a".repeat(9000)).len() <= STATEMENT);
    }

    #[tokio::test]
    async fn the_ledger_names_a_connection_by_its_age() {
        let ledger = Ledger {
            entries: Mutex::new(Vec::new()),
            opening: tokio::sync::Mutex::const_new(None),
        };
        // Opened at once, as a burst of requests does.
        for pid in 1..=8 {
            ledger.opened(pid).await;
        }
        let opened: Vec<Instant> = ledger.entries().iter().map(|e| e.opened).collect();
        for pid in 1..=8 {
            ledger.released(pid);
            assert!(ledger.hold(pid).is_none());
        }
        for (pid, opened) in (1..=8).zip(&opened) {
            studio_core::db_pool::part(format!("part {pid}"), async {
                ledger.acquired(opened.elapsed());
            })
            .await;
        }
        for pid in 1..=8 {
            assert_eq!(
                ledger.hold(pid).map(|hold| hold.part.to_string()),
                Some(format!("part {pid}"))
            );
        }
        // A closed connection is forgotten once it is old enough to have been listed.
        ledger.keep(&[1]);
        assert!(ledger.hold(8).is_some(), "just opened");
    }
}
