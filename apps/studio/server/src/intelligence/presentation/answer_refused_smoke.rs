//! An answer that was refused before it was sent never happened: the person reads the real reason
//! and the question is open again. An answer that may have reached the agent stays recorded. Real
//! PostgreSQL and owning commands; the harness is a mock.
use super::*;

impl Asked {
    /// Whether nothing of an answer to `question` is recorded.
    async fn unanswered(&self, question: &str) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar("SELECT num_nulls(reply_operation_id,reply_value,replied_by,replied_at)=4 AND state='pending' FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id=$2")
            .bind(self.conversation)
            .bind(question)
            .fetch_one(&self.fixture.state.pool)
            .await?)
    }

    /// Holds the batch as another Studio does while it sends. An answer waits until this ends.
    async fn hold_batch(&self) -> anyhow::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut other = self.fixture.state.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!(
                "native-batch:{}:launch-questions",
                self.conversation
            ))
            .execute(&mut *other)
            .await?;
        Ok(other)
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_refused_before_it_is_sent_can_be_given_again() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_refused_again", again).await
}

async fn again(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool.clone(), &["date"]).await?;
    // Another Studio holds the batch, so this answer waits between its check and its send.
    let other = asked.hold_batch().await?;
    let mut answer = std::pin::pin!(asked.answer(0, "date"));
    let waits = tokio::time::timeout(QUIET, &mut answer).await;
    assert!(waits.is_err(), "the answer waits: {waits:?}");
    // Meanwhile someone who reads the thread leaves the team.
    let reader = asked.fixture.members[4];
    sqlx::query(WITHDRAW).bind(reader).execute(&pool).await?;
    other.commit().await?;

    let refused = answer.await;
    assert!(
        matches!(&refused, Err(AppError::Conflict(reason)) if reason == "The audience changed."),
        "the person reads the real reason: {refused:?}"
    );
    assert!(asked.sent().is_empty(), "{:?}", asked.sent());
    assert_eq!(asked.operation("date").await?.as_deref(), Some("rejected"));
    assert!(asked.unanswered("date").await?);

    // The reader is back, and a teammate gives the answer.
    sqlx::query("UPDATE memberships SET active=true WHERE user_id=$1")
        .bind(reader)
        .execute(&pool)
        .await?;
    assert_eq!(asked.open().await?, 1);
    assert_eq!(asked.answer(1, "date").await?["state"], "submitted");
    assert_eq!(asked.sent().len(), 1, "{:?}", asked.sent());
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_teammate_can_repeat_an_answer_refused_by_an_access_change() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("answer_refused_teammate", teammate).await
}

/// The question is older than the access change, and the teammate did not start the conversation.
async fn teammate(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool.clone(), &["date"]).await?;
    let elsewhere = asked.fixture.plain().await?;
    let other = asked.hold_batch().await?;
    let mut answer = std::pin::pin!(asked.answer(1, "date"));
    let waits = tokio::time::timeout(QUIET, &mut answer).await;
    assert!(waits.is_err(), "the answer waits: {waits:?}");
    // Meanwhile somebody else's access to another thread changes.
    asked.withdraw_comment(5, elsewhere).await?;
    other.commit().await?;

    let refused = answer.await;
    assert!(
        matches!(&refused, Err(AppError::Conflict(reason)) if reason == AUTHORITY_CHANGED),
        "{refused:?}"
    );
    assert!(asked.sent().is_empty(), "{:?}", asked.sent());
    assert!(asked.unanswered("date").await?);

    // The teammate presses again, which is a new request of the page.
    let given = reply_as(
        &asked.fixture.state,
        asked.fixture.members[1],
        asked.conversation,
        Reply {
            input_request_id: "date".into(),
            operation_id: "answer-date-again".into(),
            value: json!({"text":"For the date"}),
        },
    )
    .await?;
    assert_eq!(given["state"], "submitted");
    assert_eq!(asked.sent().len(), 1, "{:?}", asked.sent());
    let by: Option<Uuid> = sqlx::query_scalar(
        "SELECT replied_by FROM intelligence_native_inputs WHERE conversation_id=$1",
    )
    .bind(asked.conversation)
    .fetch_one(&pool)
    .await?;
    assert_eq!(by, Some(asked.fixture.members[1]));
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_the_agent_refuses_for_now_is_sent_later() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_refused_for_now", for_now).await
}

async fn for_now(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool, &["date"]).await?;
    asked.harness.conflict_next.store(true, Ordering::SeqCst);
    let given = asked.answer(0, "date").await;
    assert!(
        matches!(&given, Err(AppError::Unavailable(reason)) if reason == SAVED),
        "{given:?}"
    );
    assert!(asked.sent().is_empty(), "{:?}", asked.sent());
    assert_eq!(asked.operation("date").await?.as_deref(), Some("unknown"));
    assert!(!asked.unanswered("date").await?, "the answer is saved");

    asked.age("date").await?;
    asked.open().await?;
    asked.outcome("date", "complete").await?;
    assert_eq!(asked.sent().len(), 1, "{:?}", asked.sent());

    // Slack, the page and connected agents repeat the same answer after this refusal.
    asked.answer(0, "date").await?;
    assert_eq!(asked.sent().len(), 1, "{:?}", asked.sent());
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_repeating_an_answer_the_agent_refused_for_now_sends_it_once() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("answer_refused_repeated", repeated).await
}

async fn repeated(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool, &["date"]).await?;
    asked.harness.conflict_next.store(true, Ordering::SeqCst);
    let given = asked.answer(0, "date").await;
    assert!(
        matches!(&given, Err(AppError::Unavailable(reason)) if reason == SAVED),
        "{given:?}"
    );

    asked.answer(0, "date").await?;
    asked.answer(0, "date").await?;
    assert_eq!(asked.sent().len(), 1, "{:?}", asked.sent());
    assert_eq!(asked.operation("date").await?.as_deref(), Some("complete"));
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_question_whose_answer_was_refused_earlier_is_told_as_ended()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_refused_earlier", earlier).await
}

/// An earlier Studio marked the answer as refused and left it at that.
async fn earlier(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool.clone(), &["date"]).await?;
    let state = &asked.fixture.state;
    asked.refused("date").await?;
    sqlx::query("UPDATE backend_operations SET state='rejected' WHERE org_id=$1 AND operation_id='answer-date'")
        .bind(asked.fixture.org)
        .execute(&pool)
        .await?;
    asked.age("date").await?;

    assert_eq!(asked.open().await?, 0);
    let ended = questions::ended(&pool, asked.conversation, asked.actor).await?;
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["ending"], "answer_not_sent");
    asked.nothing_sent().await;
    conversations::send(
        state,
        asked.actor,
        asked.conversation,
        "again",
        "On Monday.",
    )
    .await?;
    let sent = asked.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].to_string().contains("On Monday."), "{sent:?}");
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_question_of_a_replaced_session_is_told_as_ended() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_refused_replaced", replaced).await
}

/// The answer's outcome is unknown, and the conversation has no current session.
async fn replaced(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool.clone(), &["date"]).await?;
    let state = &asked.fixture.state;
    asked.refused("date").await?;
    transcripts::end(&pool, asked.conversation, "session-1", "sandbox_replaced").await?;

    let conversation = conversations::load(state, asked.actor, asked.conversation, "read").await?;
    assert!(conversation.session.is_none());
    let cards = native_inputs(state, asked.actor, &conversation).await?;
    assert!(cards.is_empty(), "{cards:?}");
    let ended = questions::ended(&pool, asked.conversation, asked.actor).await?;
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["ending"], "session_ended");
    asked.nothing_sent().await;
    asked.server.abort();
    Ok(())
}
