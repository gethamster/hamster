//! The card of a question that nobody answered, once Studio reports that its ask changed. It never
//! says "Answered in Hamster".
use super::*;
use crate::integrations::conversations::questions;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Case {
    /// The report that the ask failed arrives after a refused press, and the person presses again.
    PressedAgain,
    /// The question ended, and the conversation went on in Hamster.
    FinishedElsewhere,
    /// Chief put the question aside for other words, and asked another one.
    PutAside,
    /// The question ended, and the card is drawn while the pressed answer is still on its way.
    DrawnMidway,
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

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_the_card_says_the_answer_went_on_though_it_was_drawn_before() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(super::Case::Card(Case::DrawnMidway)))
}

/// What the card says in Slack after its latest edit since the question ended.
fn latest_edit(asked: &Asked<'_>) -> String {
    let posted = asked.posted.lock().unwrap();
    posted
        .iter()
        .filter(|fields| fields.contains_key("edited"))
        .map(|fields| format!("{fields:?}"))
        .rfind(|card| card.contains("This question ended before it was answered"))
        .unwrap_or_default()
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
        Case::DrawnMidway => {
            questions::end(
                asked.pool,
                asked.conversation,
                "color",
                questions::Ending::ChangeMerged,
            )
            .await?;
            asked.harness.hold_next.store(true, Ordering::SeqCst);
            let midway = async {
                asked.harness.held.notified().await;
                let mut drawn = Ok(true);
                while matches!(drawn, Ok(true)) {
                    drawn = crate::chat::prompts::show_next(asked.state).await;
                }
                let card = latest_edit(asked);
                asked.harness.release.notify_one();
                drawn.map(|_| card)
            };
            let (pressed, midway) = tokio::join!(
                asked.press("press"),
                tokio::time::timeout(Duration::from_secs(10), midway)
            );
            pressed?;
            let midway = midway??;
            assert!(
                midway.contains("can no longer be answered here"),
                "{midway}"
            );
            asked.done("press").await?;
            assert_eq!(asked.senders("Green").await?, [asked.other]);
            let card = latest_edit(asked);
            assert!(card.contains("went to the agent as a follow-up"), "{card}");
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
