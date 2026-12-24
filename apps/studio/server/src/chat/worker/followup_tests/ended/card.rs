//! The card of a question that nobody answered, once Studio reports that its ask changed. It never
//! says "Answered in Hamster".
use super::*;
use crate::integrations::conversations::questions;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Case {
    /// The report that the ask failed arrives after a refused press, and the person presses again.
    PressedAgain,
    /// The question ended, and the conversation went on in Hamster.
    FinishedElsewhere,
    /// Chief put the question aside for other words, and asked another one.
    PutAside,
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_the_card_of_an_ended_question_keeps_its_buttons() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(super::Case::Card(Case::PressedAgain)))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_the_card_of_an_ended_question_never_says_answered() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(super::Case::Card(Case::FinishedElsewhere)))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_the_card_of_a_question_put_aside_never_says_answered() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(super::Case::Card(Case::PutAside)))
}

/// Studio's report about the ask reaches the person whose card the question is on. Only the
/// question `shade` is open in it.
async fn ask_changed(asked: &Asked<'_>, change: &str) -> anyhow::Result<()> {
    let grant_id = sqlx::query_scalar(
        "SELECT connection_id FROM chat_links WHERE external_user_id='U_OTHER' AND revoked_at IS NULL",
    )
    .fetch_one(asked.pool)
    .await?;
    let subscription = crate::system_mcp::events::store::Subscription {
        id: Uuid::new_v4().to_string(),
        grant_id,
        event: "discovery.updated".into(),
        arguments: json!({}),
        url: String::new(),
        secret: String::new(),
        previous_secret: None,
        auth_header: None,
        observed_through: chrono::Utc::now(),
        created_at: chrono::Utc::now(),
        origin: "chat".into(),
        batch: false,
    };
    let event = json!({"name":"discovery.updated","eventId":change,"data":{"change":change,"status":change,"invocationId":asked.conversation,"inputRequests":{"shade":{}}}});
    let reached =
        crate::chat::prompts::record(asked.state, &subscription, &event.to_string()).await?;
    assert!(reached, "the person gets this report");
    Ok(())
}

pub(super) async fn exercise(case: Case, asked: &Asked<'_>) -> anyhow::Result<()> {
    match case {
        Case::PressedAgain => {
            asked.harness.end_sessions();
            asked.press("press").await?;
            assert_eq!(asked.event("press").await?, ("failed".into(), 1));
            assert!(asked.said().contains("Try clicking again"));
            ask_changed(asked, "failed").await?;
            assert_eq!(asked.card().await?.0, "open", "it can be clicked again");
            asked.press("again").await?;
            asked.done("again").await?;
            let (state, note) = asked.card().await?;
            assert_eq!(state, "closed");
            assert!(note.unwrap().contains("went to the agent as a follow-up"));
            assert_eq!(asked.senders("Green").await?, [asked.other]);
            return Ok(());
        }
        Case::FinishedElsewhere => {
            questions::end(
                asked.pool,
                asked.conversation,
                "color",
                questions::Ending::ChangeMerged,
            )
            .await?;
            ask_changed(asked, "completed").await?;
        }
        Case::PutAside => {
            let session: String = sqlx::query_scalar(
                "SELECT harness_session_id FROM agent_conversations WHERE id=$1",
            )
            .bind(asked.conversation)
            .fetch_one(asked.pool)
            .await?;
            asked.harness.emit(
                &session,
                json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color","outcome":"ignored"}]}}),
            );
            sqlx::query("UPDATE chat_asks SET next_check_at=now()")
                .execute(asked.pool)
                .await?;
            assert!(next_answer(asked.state).await?);
            ask_changed(asked, "input_required").await?;
        }
    }
    let (state, note) = asked.card().await?;
    assert_eq!(state, "closed");
    assert!(note.unwrap().contains("can no longer be answered here"));
    Ok(())
}
