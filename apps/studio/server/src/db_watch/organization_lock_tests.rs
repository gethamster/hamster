use super::*;
use sqlx::Executor;
use std::sync::{Arc, Mutex};
use tracing::instrument::WithSubscriber;

const APPLICATION: &str = "studio-organization-lock-test";
const TRACE: &str = "0123456789abcdef0123456789abcdef";

fn session(pid: i32, doing: Doing) -> Session {
    Session {
        pid,
        began: DateTime::UNIX_EPOCH,
        open: Duration::from_millis(200),
        doing,
        hold: None,
    }
}

/// What each finding says: the backend, what it does, and whether that is over.
fn said(findings: &[Finding]) -> Vec<(i32, Doing, bool)> {
    findings
        .iter()
        .map(|f| (f.session.pid, f.session.doing, f.over))
        .collect()
}

#[test]
fn a_long_hold_is_reported_once_and_once_more_when_it_is_over() {
    use Doing::Holds;
    let start = Instant::now();
    let at = |millis| start + Duration::from_millis(millis);
    let mut watch = Watch::default();
    let mut look = |millis, sessions: Vec<Session>| said(&watch.compare(sessions, at(millis)));
    assert!(look(0, vec![session(1, Holds), session(2, Holds)]).is_empty());
    assert!(look(1500, vec![session(1, Holds), session(2, Holds)]).is_empty());
    // The second one ended before two seconds were over, so nothing is said of it.
    assert_eq!(look(2000, vec![session(1, Holds)]), [(1, Holds, false)]);
    assert!(look(2500, vec![session(1, Holds)]).is_empty(), "said once");
    assert_eq!(look(3000, vec![]), [(1, Holds, true)]);
    assert!(look(3500, vec![]).is_empty());
}

#[test]
fn a_wait_and_the_hold_after_it_are_counted_apart() {
    use Doing::{Holds, WaitsFor};
    let start = Instant::now();
    let at = |millis| start + Duration::from_millis(millis);
    let mut watch = Watch::default();
    let mut look = |millis, doing| said(&watch.compare(vec![session(1, doing)], at(millis)));
    assert!(look(0, WaitsFor).is_empty());
    assert_eq!(look(2500, WaitsFor), [(1, WaitsFor, false)]);
    assert_eq!(look(3000, Holds), [(1, WaitsFor, true)]);
    assert!(look(4500, Holds).is_empty());
    assert_eq!(look(5200, Holds), [(1, Holds, false)]);
}

#[test]
fn another_transaction_on_the_same_connection_starts_anew() {
    let start = Instant::now();
    let mut watch = Watch::default();
    watch.compare(vec![session(1, Doing::Holds)], start);
    let next = Session {
        began: DateTime::UNIX_EPOCH + chrono::Duration::seconds(2),
        ..session(1, Doing::Holds)
    };
    let found = watch.compare(vec![next], start + Duration::from_millis(2500));
    assert!(found.is_empty(), "{found:?}");
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().expect("log buffer"))
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// The lines about the transaction of `part`.
fn of<'a>(lines: &'a [String], part: &str) -> Vec<&'a String> {
    let part = format!("part=\"{part}\"");
    lines.iter().filter(|line| line.contains(&part)).collect()
}

/// Looks as often as Studio's watcher does, until it is dropped.
async fn keep_looking(conn: &mut sqlx::PgConnection) -> anyhow::Result<()> {
    let mut watch = Watch::default();
    loop {
        watch.look(conn, APPLICATION).await?;
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// Locks the organization's row as `part` does in a request, and keeps it for `long`.
async fn keep(pool: sqlx::PgPool, part: &str, long: Duration) -> anyhow::Result<()> {
    let request = studio_core::onboarding::Context {
        onboarding_session_id: "session".into(),
        request_id: "request".into(),
        trace_id: TRACE.into(),
        traceparent: format!("00-{TRACE}-0123456789abcdef-01"),
        made_traceparent: false,
    };
    let work = async {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT id FROM organizations WHERE 'person@example.com'<>'' FOR UPDATE")
            .execute(&mut *tx)
            .await?;
        tokio::time::sleep(long).await;
        tx.rollback().await?;
        anyhow::Ok(())
    };
    studio_core::onboarding::scope(request, studio_core::db_pool::part(part, work)).await
}

/// One transaction keeps the row for about four seconds and another waits behind it: both are
/// named with their route and trace. A short one before them is not.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_long_hold_of_the_organization_is_logged_with_its_route_and_trace()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("organization_lock", 2).await?;
    let result = async {
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Lock','lock')")
            .bind(uuid::Uuid::new_v4())
            .execute(&scratch.pool())
            .await?;
        let pool = super::super::pool_options(4)
            .connect_with(scratch.options().application_name(APPLICATION))
            .await?;
        let mut watcher = scratch.pool().acquire().await?;
        watcher.execute("SET application_name='watcher'").await?;
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let looks = keep_looking(&mut watcher).with_subscriber(subscriber);
        let work = async {
            keep(pool.clone(), "GET /short", Duration::from_millis(700)).await?;
            let holder = keep(pool.clone(), "POST /holder", Duration::from_secs(4));
            let waiter = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                keep(pool.clone(), "nightly waiter", Duration::ZERO).await
            };
            tokio::try_join!(holder, waiter)?;
            // Time for the look that finds both gone.
            tokio::time::sleep(LOOK_EVERY * 3).await;
            anyhow::Ok(())
        };
        tokio::select! {
            looked = looks => looked?,
            worked = work => worked?,
        }
        pool.close().await;
        let lines = captured.lines();
        for (part, doing) in [("POST /holder", "holds"), ("nightly waiter", "waits for")] {
            let said = of(&lines, part);
            anyhow::ensure!(said.len() == 2, "{part}: {lines:#?}");
            for line in &said {
                anyhow::ensure!(line.contains(TRACE), "without its trace: {line}");
                anyhow::ensure!(line.contains(&format!("doing=\"{doing}\"")), "{line}");
            }
            anyhow::ensure!(said[0].contains("or waits for it, for long"));
            anyhow::ensure!(said[1].contains("is over"));
        }
        let waiter = of(&lines, "nightly waiter")[0];
        anyhow::ensure!(
            waiter.contains("POST /holder"),
            "who it waits behind is missing: {waiter}"
        );
        anyhow::ensure!(of(&lines, "GET /short").is_empty(), "{lines:#?}");
        anyhow::ensure!(
            lines
                .iter()
                .all(|line| !line.contains("person@example.com")),
            "a value is in the log: {lines:#?}"
        );
        Ok(())
    }
    .await;
    scratch.drop().await?;
    result
}

/// A read that waits its turn in the line in front of the row is seen as waiting, though the
/// row's own lock is not what it waits for.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_wait_in_the_line_in_front_of_the_organization_is_seen() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("organization_line", 2).await?;
    let result = async {
        let org = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Line','line')")
            .bind(org)
            .execute(&scratch.pool())
            .await?;
        let pool = super::super::pool_options(4)
            .connect_with(scratch.options().application_name(APPLICATION))
            .await?;
        let mut watcher = scratch.pool().acquire().await?;
        let mut change = pool.begin().await?;
        crate::authz::lock_organization(&mut change, org).await?;
        let reading = tokio::spawn({
            let pool = pool.clone();
            async move {
                let mut tx = pool.begin().await?;
                crate::authz::share_organization(&mut tx, org).await
            }
        });
        // It waits in the line for a second at most, and at the row after that.
        let seen = tokio::time::timeout(Duration::from_millis(900), async {
            loop {
                let sessions = read(&mut watcher, APPLICATION).await?;
                let waits = |doing| sessions.iter().filter(|s| s.doing == doing).count();
                if (waits(Doing::Holds), waits(Doing::WaitsFor)) == (1, 1) {
                    return Ok::<_, sqlx::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        change.rollback().await?;
        anyhow::ensure!(reading.await??.is_some(), "the read found no organization");
        pool.close().await;
        seen??;
        Ok(())
    }
    .await;
    scratch.drop().await?;
    result
}
