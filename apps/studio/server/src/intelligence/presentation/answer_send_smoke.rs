//! While an answer is on its way to a slow agent, nothing waits for it: not the organization's
//! row, not a pooled connection, not an access change. Its batch still has one sender, also
//! next to an older Studio. Real PostgreSQL and owning commands; the harness is a mock.
use super::answer_sources_smoke::{Fixture, WITHDRAW};
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Long enough for a wrong send to arrive, short enough to wait for each time.
const QUIET: Duration = Duration::from_millis(700);

struct Asked {
    fixture: Fixture,
    harness: Harness,
    actor: Uuid,
    conversation: Uuid,
    server: tokio::task::JoinHandle<()>,
    _environment: Environment,
}

impl Asked {
    /// Chief asked two questions together, and both answers are recorded, as `reply_in` does
    /// before it delivers them.
    async fn seed(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let _environment = Environment::capture();
        let fixture = Fixture::seed(pool).await?;
        let (state, actor) = (&fixture.state, fixture.members[0]);
        let harness = Harness::default();
        let (runtime, server) = harness.serve().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({fixture.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let conversation = conversations::ensure(
            state,
            actor,
            fixture.org,
            Some(fixture.thread),
            None,
            &Uuid::new_v4().to_string(),
        )
        .await?;
        conversations::send(state, actor, conversation, "ask-launch", "Plan the launch.").await?;
        let delivery = harness.events("session-1")[0]["meta"]["deliveryIds"].clone();
        let question = |id: &str| json!({"requestId":id,"kind":"question","prompt":"When should we launch?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":id,"input":{}}});
        harness.emit(
            "session-1",
            json!({"type":"input.requested","meta":{"id":"launch-questions","deliveryIds":delivery},"data":{"requests":[question("date"),question("time")]}}),
        );
        assert_eq!(channel_requests(state, actor, conversation).await?.len(), 2);
        sqlx::query("UPDATE intelligence_native_inputs SET reply_operation_id='answer-'||input_request_id,reply_value=jsonb_build_object('text','For the '||input_request_id),replied_by=$2,replied_at=now() WHERE conversation_id=$1")
            .bind(conversation).bind(actor)
            .execute(&state.pool).await?;
        Ok(Self {
            fixture,
            harness,
            actor,
            conversation,
            server,
            _environment,
        })
    }

    /// Delivers the recorded answer to `question`.
    async fn deliver(&self, question: &str) -> AppResult<Value> {
        let state = &self.fixture.state;
        let conversation =
            conversations::load(state, self.actor, self.conversation, "comment").await?;
        let context = input_context(state, self.actor, &conversation, conversation.steers).await?;
        let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id=$2")
            .bind(self.conversation).bind(question)
            .fetch_one(&state.pool).await?;
        let response = json!({"requestId":question,"text":format!("For the {question}")});
        dispatch_reply(
            state,
            &context,
            &conversation,
            &row,
            &format!("answer-{question}"),
            &response,
        )
        .await
    }

    /// What the agent got after the first message, one entry for each send.
    fn sent(&self) -> Vec<Value> {
        self.harness.messages.lock().unwrap()[1..].to_vec()
    }

    async fn states(&self) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT state FROM intelligence_native_inputs WHERE conversation_id=$1",
        )
        .bind(self.conversation)
        .fetch_all(&self.fixture.state.pool)
        .await?)
    }

    /// Waits until the agent has the answer in hand and has not taken it yet.
    async fn on_its_way(&self) -> anyhow::Result<()> {
        Ok(tokio::time::timeout(Duration::from_secs(20), self.harness.held.notified()).await?)
    }
}

fn both_answers(sent: &[Value]) {
    assert_eq!(sent.len(), 1, "the batch is sent once: {sent:?}");
    let mut questions: Vec<&str> = sent[0]["inputResponses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|response| response["requestId"].as_str())
        .collect();
    questions.sort_unstable();
    assert_eq!(questions, ["date", "time"], "{sent:?}");
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_on_its_way_to_a_slow_agent_keeps_nobody_waiting() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("answer_send_slow", slow).await
}

async fn slow(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::seed(pool.clone()).await?;
    asked.harness.hold_next.store(true, Ordering::SeqCst);
    let meanwhile = async {
        asked.on_its_way().await?;
        // Nothing of this Studio holds a pooled connection while the agent takes its time.
        let mut busy = usize::MAX;
        for _ in 0..40 {
            busy = pool.size() as usize - pool.num_idle();
            if busy == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let mut guarded = pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='2s'")
            .execute(&mut *guarded)
            .await?;
        let organization = sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(asked.fixture.org)
            .execute(&mut *guarded)
            .await;
        // The person who answered loses access now, and that does not wait either.
        let withdrawn = match &organization {
            Ok(_) => Some(
                sqlx::query(WITHDRAW)
                    .bind(asked.actor)
                    .execute(&mut *guarded)
                    .await,
            ),
            Err(_) => None,
        };
        let changed = match (&organization, &withdrawn) {
            (Ok(_), Some(Ok(_))) => guarded.commit().await.is_ok(),
            _ => false,
        };
        let early = asked.sent().len();
        asked.harness.release.notify_one();
        anyhow::Ok((busy, organization.is_ok(), changed, early))
    };
    let (delivered, meanwhile) = tokio::join!(asked.deliver("date"), meanwhile);
    let (busy, organization, changed, early) = meanwhile?;
    assert_eq!(busy, 0, "pooled connections held during the call");
    assert!(organization, "the organization's row was held");
    assert!(changed, "the access change waited");
    assert_eq!(early, 0, "the agent had not taken the answer yet");
    // The answer was allowed when it was sent: it arrives once, with its batch.
    assert_eq!(delivered?["state"], "submitted");
    both_answers(&asked.sent());
    assert_eq!(asked.states().await?, ["submitted"]);
    // From now on the withdrawn person is refused.
    assert!(asked.deliver("time").await.is_err());
    both_answers(&asked.sent());
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_two_last_answers_at_once_are_sent_once() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_send_twice", twice).await
}

async fn twice(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::seed(pool).await?;
    asked.harness.hold_next.store(true, Ordering::SeqCst);
    let second = async {
        asked.on_its_way().await?;
        let mut second = std::pin::pin!(asked.deliver("time"));
        let waits = tokio::time::timeout(QUIET, &mut second).await.is_err();
        let early = asked.sent().len();
        asked.harness.release.notify_one();
        let receipt = if waits { Some(second.await?) } else { None };
        anyhow::Ok((early, receipt))
    };
    let (first, second) = tokio::join!(asked.deliver("date"), second);
    let (early, second) = second?;
    assert_eq!(early, 0, "nothing passed the answer on its way");
    let second = second.expect("the second answer waits for the first");
    assert_eq!(first?["state"], "submitted");
    assert_eq!(second["state"], "submitted");
    assert!(
        second["receipt"].is_null(),
        "it went with the first: {second}"
    );
    both_answers(&asked.sent());
    assert_eq!(asked.states().await?, ["submitted"]);
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_waits_for_an_older_studio_that_sends_its_batch() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_send_older", older).await
}

async fn older(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::seed(pool.clone()).await?;
    // An older Studio keeps the batch's lock in its transaction until its agent has answered.
    let mut other = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "native-batch:{}:launch-questions",
            asked.conversation
        ))
        .execute(&mut *other)
        .await?;
    let mut answer = std::pin::pin!(asked.deliver("date"));
    assert!(
        tokio::time::timeout(QUIET, &mut answer).await.is_err(),
        "the answer waits"
    );
    assert!(asked.sent().is_empty());
    sqlx::query("UPDATE intelligence_native_inputs SET state='submitted' WHERE conversation_id=$1")
        .bind(asked.conversation)
        .execute(&mut *other)
        .await?;
    other.commit().await?;
    assert_eq!(answer.await?["state"], "submitted");
    assert!(asked.sent().is_empty(), "the older Studio sent it");
    asked.server.abort();
    Ok(())
}
