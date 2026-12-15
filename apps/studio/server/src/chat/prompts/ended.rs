//! A Chief question that ended before the person answered it (its session ended, its thread moved
//! on, or the person dismissed it; see `questions`). Its card may still show buttons in Slack. A
//! click or reply on it is never refused: in the thread that asked, the answer carries the
//! conversation on as a follow-up, and the card says so plainly.

use super::{Prompt, settle, show_prompt_outcome, touch_summary, worker};
use crate::{
    AppState,
    agent_access::Grant,
    chat::{Install, Message},
    error::AppResult,
    integrations::conversations::questions,
};
use serde_json::json;

/// The card's note once the answer went on as a follow-up.
pub(super) const CARRIED_ON: &str =
    "This question ended before it was answered. Your answer went to the agent as a follow-up.";

/// The card's note when the question ended and this card cannot send a follow-up.
pub(super) const ENDED: &str =
    "This question ended before it was answered, so it can no longer be answered here.";

/// Whether `prompt` is an open Chief question that can no longer be answered.
pub(super) async fn is_ended(state: &AppState, prompt: &Prompt) -> AppResult<bool> {
    if prompt.kind != "discovery_input" || prompt.state != "open" {
        return Ok(false);
    }
    questions::closed(&state.pool, prompt.target, &prompt.request).await
}

/// Whether an ended `prompt`'s answer can carry its conversation on from Slack: it was asked in
/// the Slack thread of the person's own ask. A teammate's question belongs to the asker's
/// conversation, and a Studio-started ask is answered in Studio.
fn carries_on(prompt: &Prompt) -> bool {
    prompt.detail["inThread"] == true
        && prompt.detail["teammateAsk"] != true
        && prompt.detail["notify"] != true
}

/// The words a button answer is sent with: the question it answers, then the chosen label.
pub(super) fn button_follow_up(prompt: &Prompt, answer: &str) -> String {
    let question = prompt.detail["card"]["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    match question {
        Some(question) => format!("My answer to your question \"{question}\": {answer}"),
        None => answer.to_owned(),
    }
}

/// Settles the ended `prompt` and carries `words` on as a follow-up in the thread that asked it.
/// `message` is the person's click or reply (a reply's files go with the follow-up). Returns
/// the sentence to tell the person: empty when the card and the follow-up already say it all.
pub(super) async fn carry_on(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    prompt: &Prompt,
    message: &Message,
    words: &str,
    event_id: &str,
) -> AppResult<String> {
    let carried = carries_on(prompt);
    let note = if carried { CARRIED_ON } else { ENDED };
    let outcome = json!({
        "note": note,
        "ended": true,
        "event": event_id,
        "at": chrono::Utc::now().timestamp(),
    });
    if settle(&state.pool, prompt.id, "closed", outcome).await? {
        touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
    } else {
        // Settled by another click or reply at the same moment: that one carries it on. A
        // retry of this same event goes on, so a failed send is not lost.
        let settled_by: Option<String> =
            sqlx::query_scalar("SELECT detail->'outcome'->>'event' FROM chat_prompts WHERE id=$1")
                .bind(prompt.id)
                .fetch_one(&state.pool)
                .await?;
        if settled_by.as_deref() != Some(event_id) {
            return Ok(String::new());
        }
    }
    if let Err(error) = show_prompt_outcome(state, install, prompt.id).await {
        tracing::warn!(prompt = %prompt.id, %error, "ended question card not updated");
    }
    if !carried {
        return Ok(note.to_owned());
    }
    // An in-thread question keeps the thread it was asked in as its `message_ts`.
    let thread: Option<String> =
        sqlx::query_scalar("SELECT message_ts FROM chat_prompts WHERE id=$1")
            .bind(prompt.id)
            .fetch_one(&state.pool)
            .await?;
    let follow_up = Message {
        thread: thread.unwrap_or_else(|| message.thread.clone()),
        in_thread: true,
        text: words.to_owned(),
        ..message.clone()
    };
    if worker::carry_on(state, install, &follow_up, grant, prompt.target, event_id).await? {
        Ok(String::new())
    } else {
        Ok(ENDED.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn prompt(detail: serde_json::Value) -> Prompt {
        Prompt {
            id: Uuid::nil(),
            install: Uuid::nil(),
            user: "U1".into(),
            kind: "discovery_input".into(),
            target: Uuid::nil(),
            request: "r1".into(),
            detail,
            state: "open".into(),
        }
    }

    #[test]
    fn a_button_answer_names_the_question_it_answers() {
        let asked = prompt(json!({"card": {"title": "Edwin threads: owned or waiting on him?"}}));
        assert_eq!(
            button_follow_up(&asked, "Threads Edwin owns"),
            "My answer to your question \"Edwin threads: owned or waiting on him?\": Threads Edwin owns"
        );
        assert_eq!(button_follow_up(&prompt(json!({})), "Both"), "Both");
    }

    #[test]
    fn only_the_persons_own_thread_question_carries_on() {
        assert!(carries_on(&prompt(json!({"inThread": true}))));
        assert!(!carries_on(&prompt(
            json!({"inThread": true, "teammateAsk": true})
        )));
        assert!(!carries_on(&prompt(
            json!({"inThread": true, "notify": true})
        )));
        assert!(!carries_on(&prompt(json!({}))));
    }
}
