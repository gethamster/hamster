//! Text typed in Hamster while Chief's question waits in the Slack thread. Chief puts the
//! question aside and may ask another one in the same turn: the thread shows that one too, with
//! what Chief said before it.
use super::*;

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_question_after_text_from_hamster_reaches_the_thread() -> anyhow::Result<()> {
    shared_question(Scenario::Again)
}

pub(super) async fn exercise(
    asked: ended::Asked<'_>,
    session: &str,
    question: impl Fn(&str, &str),
) -> anyhow::Result<()> {
    let state = asked.state;
    sqlx::query("UPDATE chat_events SET state='done' WHERE event_id='queued'")
        .execute(asked.pool)
        .await?;
    asked.posted.lock().unwrap().clear();
    let posts = |words: &str| {
        let posted = asked.posted.lock().unwrap();
        posted
            .iter()
            // An update of a card names the message it changes.
            .filter(|fields| !fields.contains_key("ts") && format!("{fields:?}").contains(words))
            .count()
    };
    let read = async || -> anyhow::Result<String> {
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(asked.pool)
            .await?;
        assert!(next_answer(state).await?);
        Ok(sqlx::query_scalar("SELECT state FROM chat_asks")
            .fetch_one(asked.pool)
            .await?)
    };
    crate::integrations::conversations::send(
        state,
        asked.member,
        asked.conversation,
        "hamster-text",
        "Also tell me what 4 plus 5 is",
    )
    .await?;
    follow_hamster_turn(state, asked.conversation, "hamster-text").await?;
    // The thread is read before Chief has put its first question aside.
    assert_eq!(read().await?, "waiting");
    assert_eq!(posts("Which color?"), 0, "it is on its card already");

    asked.harness.emit(
        session,
        json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color","outcome":"ignored"}]}}),
    );
    asked.harness.emit(
        session,
        json!({"type":"message.completed","data":{"message":"4 plus 5 is 9."}}),
    );
    question(session, "shade");
    read().await?;
    assert_eq!(read().await?, "waiting");
    assert_eq!(posts("4 plus 5 is 9."), 1, "{:?}", asked.posted.lock());
    assert_eq!(posts("Which color?"), 1, "{:?}", asked.posted.lock());
    let card: bool = sqlx::query_scalar(
        "SELECT detail ? 'cardTs' FROM chat_prompts WHERE target_id=$1 AND request_id='shade' AND state='open'",
    )
    .bind(asked.conversation)
    .fetch_one(asked.pool)
    .await?;
    assert!(card, "it can be answered in the thread");

    // Later reads leave it at that.
    assert_eq!(read().await?, "waiting");
    assert_eq!(read().await?, "waiting");
    assert_eq!(posts("Which color?"), 1);
    Ok(())
}
