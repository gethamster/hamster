//! An approval among people who read without a pause gets its turn.
use super::Fixture;
use crate::error::AppError;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// How long one check keeps the organization's row.
const HOLD: Duration = Duration::from_millis(200);
/// Checks that overlap, so that at every moment at least one of them has the row.
const READERS: u32 = 4;
/// An approval waits only for the checks before it, so it is far below this.
const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_an_approval_gets_its_turn_in_a_stream_of_reads() -> anyhow::Result<()> {
    studio_db::test_util::isolated("approval_turn", approval_in_a_stream).await
}

/// PostgreSQL lets a new share of a row pass a change that waits for it. Without the line in
/// front of the row, the approval here waits for as long as people read.
async fn approval_in_a_stream(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool).await?;
    let (thread, head) = fixture.thread("turn.md").await?;
    let id = fixture.submit(thread, &head, "pending").await?;
    let over = Arc::new(AtomicBool::new(false));
    let checks = Arc::new(AtomicUsize::new(0));
    let readers: Vec<_> = (0..READERS)
        .map(|nth| {
            let (over, checks) = (over.clone(), checks.clone());
            let (pool, authz) = (fixture.pool.clone(), fixture.state.authz.sharing_revision());
            let (actor, org, project) = (fixture.actor, fixture.org, fixture.project);
            tokio::spawn(async move {
                tokio::time::sleep(HOLD / READERS * nth).await;
                while !over.load(SeqCst) {
                    let mut tx = pool.begin().await?;
                    authz
                        .check_in_tx(&mut tx, actor, org, project, "git_read")
                        .await?;
                    checks.fetch_add(1, SeqCst);
                    tokio::time::sleep(HOLD).await;
                    tx.commit().await?;
                }
                Ok::<_, AppError>(())
            })
        })
        .collect();
    tokio::time::sleep(HOLD * 3).await;
    let before = checks.load(SeqCst);
    let at = Instant::now();
    let approved = tokio::time::timeout(LIMIT, fixture.approve(id, &head)).await;
    let waited = at.elapsed();
    tokio::time::sleep(HOLD * 3).await;
    let after = checks.load(SeqCst);
    over.store(true, SeqCst);
    for reader in readers {
        reader
            .await?
            .map_err(|error| anyhow::anyhow!("a read failed: {error}"))?;
    }
    println!("MEASURE an approval in a stream of reads: {waited:?}, {before} then {after} reads");
    // One after the other, three checks fit into the time before the approval.
    anyhow::ensure!(before > 4, "reads waited for each other: {before}");
    match approved {
        Err(_) => anyhow::bail!("the approval still waited after {LIMIT:?} of reads"),
        Ok(answer) => answer.map_err(|error| anyhow::anyhow!("approve: {error}"))?,
    };
    anyhow::ensure!(fixture.row(id).await?.0 == "approved");
    anyhow::ensure!(after > before, "reads stopped after the approval");
    fixture.server.abort();
    Ok(())
}
