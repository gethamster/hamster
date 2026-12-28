//! PostgreSQL contract probe: a message being sent holds its thread's environment row, and its
//! send needs the organization row on another connection. A sandbox call that holds the
//! organization row must therefore never wait for the environment: PostgreSQL cannot see that
//! cycle, and everyone in the organization waits behind it.
use super::help_dispatch_tests::{Fixture, scenario};
use super::*;
use crate::integrations::conversations::fake_harness::Harness;
use sqlx::PgPool;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// The advisory lock a send waits for just before it reserves its operation.
const RESERVING: i64 = 7_300_222;
/// Far longer than either side needs when neither waits for the other.
const ENOUGH: Duration = Duration::from_secs(15);

impl Fixture {
    async fn queue(&self, text: &str) -> anyhow::Result<Uuid> {
        let delivery = Uuid::new_v4();
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,$3)")
            .bind(delivery)
            .bind(self.thread)
            .bind(text)
            .execute(&self.pool)
            .await?;
        Ok(delivery)
    }

    /// A delivery's state, attempts and failure code.
    async fn delivery(&self, id: Uuid) -> sqlx::Result<(String, i32, Option<String>)> {
        sqlx::query_as("SELECT state,attempts,failure_code FROM team_deliveries WHERE id=$1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
    }

    /// The thread's sandbox calls `operation`.
    async fn sandbox(&self, operation: &'static str, mut args: Value) -> anyhow::Result<Value> {
        let (binding, conversation, actor, grant): (Uuid, Uuid, Uuid, Uuid) = sqlx::query_as("SELECT b.id,w.conversation_id,w.actor_id,w.grant_id FROM team_work w JOIN team_delivery_bindings b ON b.thread_id=w.thread_id WHERE w.thread_id=$1")
            .bind(self.thread)
            .fetch_one(&self.pool)
            .await?;
        let context = ExecutionContext {
            conversation_id: Some(conversation),
            external_grant_id: Some(grant),
            ..crate::intelligence::browser_context(&self.state, actor, self.org, Some(self.thread))
                .await?
        };
        args["_minionBinding"] = json!(binding);
        Ok(Box::pin(native(&self.state, &context, operation, args)).await?)
    }

    /// Sends a message and, between its admission and its operation's reservation, has the
    /// sandbox call `operation`: the order in which each once waited for the other. Returns
    /// the call's answer once both are through and the message reached the agent once.
    async fn call_during_send(
        &self,
        harness: &Harness,
        operation: &'static str,
        args: Value,
    ) -> anyhow::Result<Value> {
        let text = format!("Sent during {operation}.");
        let delivery = self.queue(&text).await?;
        let mut reserving = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(RESERVING)
            .execute(&mut *reserving)
            .await?;
        let mut sending = tokio::spawn({
            let state = self.state.clone();
            async move { dispatch_one(&state).await }
        });
        waiting(&self.pool).await?;
        let mut call = tokio::spawn({
            let fixture = self.clone();
            async move { fixture.sandbox(operation, args).await }
        });
        let answer = tokio::time::timeout(ENOUGH, &mut call).await;
        reserving.commit().await?;
        let sent = tokio::time::timeout(ENOUGH, &mut sending).await;
        if answer.is_err() || sent.is_err() {
            // PostgreSQL ends neither wait, and both would keep the schema from being dropped.
            sqlx::query("SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock'")
                .execute(&self.pool)
                .await?;
            anyhow::bail!(
                "{operation} answered during the send: {}; the message was sent: {}",
                answer.is_ok(),
                sent.is_ok()
            );
        }
        assert!(sent???, "the message is sent");
        assert_eq!(
            self.delivery(delivery).await?,
            ("delivered".into(), 1, None)
        );
        assert_eq!(received(harness, &text), 1, "{operation}");
        answer??
    }
}

/// How often the agent took a message reading `text`.
fn received(harness: &Harness, text: &str) -> usize {
    let messages = harness.messages.lock().unwrap();
    messages
        .iter()
        .filter(|message| message["message"].to_string().contains(text))
        .count()
}

/// Until a send waits for `RESERVING`.
async fn waiting(pool: &PgPool) -> anyhow::Result<()> {
    for _ in 0..500 {
        if sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND wait_event='advisory')")
            .fetch_one(pool)
            .await?
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    anyhow::bail!("the send never reached its reservation")
}

/// Makes every send wait for `RESERVING` just before it reserves its operation.
async fn pause_reservations(pool: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "CREATE FUNCTION hold_reservation() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN PERFORM pg_advisory_xact_lock({RESERVING}); RETURN NEW; END $$"
    ))
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TRIGGER hold_reservation BEFORE INSERT ON backend_operations FOR EACH ROW \
         WHEN (NEW.operation_id LIKE 'team:%') EXECUTE FUNCTION hold_reservation()",
    )
    .execute(pool)
    .await
    .map(drop)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_verdict_claim_never_waits_for_a_message_being_sent() -> anyhow::Result<()> {
    scenario("claim_during_send", |f, harness| async move {
        pause_reservations(&f.pool).await?;
        let answer = f
            .call_during_send(&harness, "team.verdict_refresh.claim", json!({}))
            .await?;
        assert_eq!(answer, json!({"job":null}), "no check now; it asks again");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_sandbox_report_never_waits_for_a_message_being_sent() -> anyhow::Result<()> {
    scenario("report_during_send", |f, harness| async move {
        pause_reservations(&f.pool).await?;
        f.call_during_send(
            &harness,
            "team.coding",
            json!({"operationId":"code-1","attemptId":"att-1","harness":"claude","nativeSessionId":"s-1","turn":1,"state":"running","generation":1}),
        )
        .await?;
        let at = chrono::Utc::now().timestamp();
        f.call_during_send(
            &harness,
            "team.validation",
            json!({"operationId":"check-1","generation":1,"command":["cargo","check"],"exitCode":0,"revisions":{},"environment":{},"outputTail":"","startedAt":at,"finishedAt":at}),
        )
        .await?;
        let recorded: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM team_coding_attempts WHERE thread_id=$1),(SELECT count(*) FROM team_validation_runs WHERE thread_id=$1)")
            .bind(f.thread)
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(recorded, (1, 1), "both reports are kept");
        Ok(())
    })
    .await
}

/// An agent that never answers: the dispatch ends at its limit, lets the thread go and sends
/// the same message again, which the agent takes once.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_send_past_its_limit_lets_the_thread_go_and_delivers_once() -> anyhow::Result<()>
{
    scenario("send_limit", |f, harness| async move {
        let text = "Sent to a silent agent.";
        let delivery = f.queue(text).await?;
        harness.hold_next.store(true, Ordering::SeqCst);
        let limit = Duration::from_secs(5);
        let (sent, held) = tokio::join!(
            tokio::time::timeout(limit + ENOUGH, dispatch_one_within(&f.state, limit)),
            tokio::time::timeout(ENOUGH, harness.held.notified()),
        );
        held?;
        let sent = sent?;
        assert!(matches!(sent, Err(AppError::Unavailable(_))), "{sent:?}");
        assert_eq!(
            f.delivery(delivery).await?,
            ("queued".into(), 1, Some("transport_unavailable".into()))
        );
        sqlx::query(
            "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE NOWAIT",
        )
        .bind(f.thread)
        .execute(&f.pool)
        .await?;

        // The retry is due and the first send's reservation has lapsed.
        sqlx::query("UPDATE team_deliveries SET next_attempt_at=now() WHERE id=$1")
            .bind(delivery)
            .execute(&f.pool)
            .await?;
        sqlx::query("UPDATE backend_operations SET lease_until=now()-interval '1 second' WHERE operation_id=$1")
            .bind(format!("team:{delivery}"))
            .execute(&f.pool)
            .await?;
        assert!(dispatch_one(&f.state).await?, "the message is sent again");
        assert_eq!(f.delivery(delivery).await?, ("delivered".into(), 2, None));
        assert_eq!(received(&harness, text), 1);
        Ok(())
    })
    .await
}
