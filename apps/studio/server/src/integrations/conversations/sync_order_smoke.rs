//! The background copy takes one conversation a turn. With many active conversations a finished
//! answer must not wait for all of them, and none of them may be left out for it.

use super::fake_harness::Harness;
use super::send_pool_smoke::World;
use super::*;
use sqlx::PgPool;
use std::sync::atomic::Ordering;

/// Conversations that were active within the hour and have nothing new to copy.
const QUIET: usize = 30;
/// Turns a conversation with new words may wait: it is due two seconds after its last copy, and
/// then goes first at the latest one turn later.
const SOON: usize = 3;

struct Copies {
    world: World,
    state: AppState,
    quiet: Vec<Uuid>,
}

impl Copies {
    /// Studio with `QUIET` conversations whose turns are finished and copied.
    async fn start(pool: PgPool) -> anyhow::Result<Self> {
        let world = World::start(pool).await?;
        world.harness.scripted.store(true, Ordering::SeqCst);
        let state = world.studio(4).await?;
        let mut quiet = Vec::with_capacity(QUIET);
        for index in 0..QUIET {
            let (id, session) = open(&world, &state, &format!("quiet-{index}")).await?;
            finish(&world.harness, &session);
            quiet.push(id);
        }
        let copied = transcripts::backfill(&state).await?;
        assert_eq!(copied.conversations, QUIET as u64, "{copied:?}");
        let copies = Self {
            world,
            state,
            quiet,
        };
        copies.rest().await?;
        Ok(copies)
    }

    /// The quiet conversations were last active ten minutes ago, and their next copy is due.
    async fn rest(&self) -> anyhow::Result<()> {
        sqlx::query("UPDATE conversation_sessions SET last_activity_at=now()-interval '10 minutes',synced_at=now()-interval '30 minutes' WHERE conversation_id=ANY($1)")
            .bind(&self.quiet)
            .execute(&self.world.pool)
            .await?;
        Ok(())
    }

    /// One turn of the background copy, and the second that passes before the next one.
    async fn turn(&self) -> anyhow::Result<()> {
        let reads = || self.world.harness.bounded_reads.load(Ordering::SeqCst);
        let before = reads();
        assert!(
            transcripts::sync_due(&self.state).await?,
            "a conversation is due"
        );
        assert!(reads() <= before + 1, "a turn reads one conversation");
        sqlx::query("UPDATE conversation_sessions SET synced_at=synced_at-interval '1 second'")
            .execute(&self.world.pool)
            .await?;
        Ok(())
    }

    /// Turns until Studio has `count` events of `kind` from the conversation.
    async fn turns_until(&self, id: Uuid, kind: &str, count: i64) -> anyhow::Result<usize> {
        for turns in 1..=2 * QUIET + SOON {
            self.turn().await?;
            if self.stored(id, kind).await? >= count {
                return Ok(turns);
            }
        }
        anyhow::bail!("{kind} was never copied")
    }

    async fn stored(&self, id: Uuid, kind: &str) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1 AND event->>'type'=$2")
            .bind(id)
            .bind(kind)
            .fetch_one(&self.world.pool)
            .await?)
    }

    /// Quiet conversations that had no turn since [`Self::rest`].
    async fn left_out(&self) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar("SELECT count(*) FROM conversation_sessions WHERE conversation_id=ANY($1) AND synced_at<now()-interval '20 minutes'")
            .bind(&self.quiet)
            .fetch_one(&self.world.pool)
            .await?)
    }
}

/// Opens a conversation and sends its first message, whose turn then runs. Its session.
async fn open(world: &World, state: &AppState, name: &str) -> anyhow::Result<(Uuid, String)> {
    let id = world.conversation(state, None, name).await?;
    let session = world.send(state, id, name, "Begin").await?;
    Ok((id, session))
}

/// The agent finishes the session's turn.
fn finish(harness: &Harness, session: &str) {
    harness.emit(
        session,
        json!({"type":"message.completed","data":{"message":"Done.","turnId":0}}),
    );
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and local harness, no model calls"]
async fn postgres_a_finished_answer_is_copied_soon_beside_many_active_conversations()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("sync_order_answer", finished_answer).await
}

async fn finished_answer(pool: PgPool) -> anyhow::Result<()> {
    let copies = Copies::start(pool).await?;
    let (id, session) = open(&copies.world, &copies.state, "busy").await?;
    let started = copies.turns_until(id, "message.received", 1).await?;
    assert!(started <= SOON, "the message waited {started} turns");
    // The first copy came while the turn was still running, so the answer needs another one.
    assert_eq!(copies.stored(id, "message.completed").await?, 0);
    finish(&copies.world.harness, &session);
    let finished = copies.turns_until(id, "message.completed", 1).await?;
    assert!(finished <= SOON, "the answer waited {finished} turns");
    copies.state.pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and local harness, no model calls"]
async fn postgres_a_busy_conversation_leaves_no_other_out() -> anyhow::Result<()> {
    studio_db::test_util::isolated("sync_order_round", full_round).await
}

async fn full_round(pool: PgPool) -> anyhow::Result<()> {
    let copies = Copies::start(pool).await?;
    let (id, session) = open(&copies.world, &copies.state, "busy").await?;
    copies.turns_until(id, "message.received", 1).await?;
    copies.rest().await?;
    // The busy conversation has new words at every turn for as long as the round lasts.
    let step = json!({"type":"step.completed","data":{"turnId":0}});
    for turn in 1..=2 * QUIET {
        copies.world.harness.emit(&session, step.clone());
        copies.turn().await?;
        let behind = turn as i64 - copies.stored(id, "step.completed").await?;
        assert!(behind <= SOON as i64, "turn {turn}: {behind} steps behind");
    }
    assert_eq!(copies.left_out().await?, 0, "every conversation had a turn");
    copies.state.pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and local harness, no model calls"]
async fn postgres_quiet_conversations_use_every_turn_when_none_is_busy() -> anyhow::Result<()> {
    studio_db::test_util::isolated("sync_order_quiet", quiet_round).await
}

async fn quiet_round(pool: PgPool) -> anyhow::Result<()> {
    let copies = Copies::start(pool).await?;
    for _ in 0..QUIET {
        copies.turn().await?;
    }
    assert_eq!(copies.left_out().await?, 0, "no turn was lost");
    copies.state.pool.close().await;
    Ok(())
}
