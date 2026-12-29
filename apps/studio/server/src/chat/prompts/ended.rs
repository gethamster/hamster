//! A Chief question that ended before the person answered it (its session ended, its thread moved
//! on, or the person dismissed it; see `questions`). Its card may still show buttons in Slack. A
//! click or typed choice on it is never refused: in the thread that asked, the answer carries the
//! conversation on as a follow-up, and the card says so plainly. Any other words there are an
//! ordinary message, not an answer. A question that only its Slack thread stopped following
//! ([`is_over`]) takes no answer from Slack: typed words are a message, and a click says so.

use super::{Prompt, chosen, prompt_options, settle, show_prompt_outcome, touch_summary, worker};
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

/// What the person is told beside the [`ENDED`] card, where a message carries the conversation on.
const NOT_SENT: &str = "This question ended, so your answer was not sent. Send it as a message in this thread to carry on.";

/// As [`NOT_SENT`], where Slack cannot carry the conversation on.
const NOT_SENT_HERE: &str = "This question ended, so your answer was not sent.";

/// The card's note when only its Slack thread stopped following the question: it is still open.
const UNFOLLOWED: &str = "Slack stopped following this question after 24 hours. Answer it in Hamster, or send your answer as a message in this thread.";

/// As [`UNFOLLOWED`], where Slack cannot carry the conversation on.
const UNFOLLOWED_HERE: &str =
    "Slack stopped following this question after 24 hours. Answer it in Hamster.";

/// What the person is told beside the [`UNFOLLOWED`] card.
const NOT_TAKEN: &str =
    "Your answer was not sent. Answer in Hamster, or send it as a message in this thread.";

/// As [`NOT_TAKEN`], where Slack cannot carry the conversation on.
const NOT_TAKEN_HERE: &str = "Your answer was not sent. Answer in Hamster.";

/// Whether `prompt` is an open Chief question that can no longer be answered.
pub(super) async fn is_ended(state: &AppState, prompt: &Prompt) -> AppResult<bool> {
    if prompt.kind != "discovery_input" || prompt.state != "open" {
        return Ok(false);
    }
    questions::closed(&state.pool, prompt.target, &prompt.request).await
}

/// Whether `prompt`'s Slack thread no longer waits for its answer: the question ended, or the
/// thread stopped following the ask that asked it (its limit passed, or a new ask took over).
pub(super) async fn is_over(state: &AppState, prompt: &Prompt) -> AppResult<bool> {
    if prompt.kind != "discovery_input" || prompt.state != "open" {
        return Ok(false);
    }
    if is_ended(state, prompt).await? {
        return Ok(true);
    }
    if prompt.detail["inThread"] != true {
        return Ok(false);
    }
    // An in-thread question keeps the thread it was asked in as its `message_ts`.
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_prompts p JOIN chat_asks a ON a.install_id=p.install_id \
           AND a.conversation_id=p.conversation_id AND a.thread_id=p.message_ts \
         WHERE p.id=$1 AND (a.invocation_id<>p.target_id OR a.state='failed'))",
    )
    .bind(prompt.id)
    .fetch_one(&state.pool)
    .await?)
}

/// Whether `text` names one of the choices `prompt` offers, so it is clearly meant for it.
pub(super) fn names_choice(prompt: &Prompt, text: &str) -> bool {
    chosen(prompt_options(&prompt.detail), text).is_some()
}

/// Lets a message that is not an answer to the question behind `prompt` go on as an ordinary one.
/// The card of an ended question then says that it ended, and its ask waits for nothing. A
/// question that can still be answered in Hamster keeps its card.
pub(super) async fn pass_by(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    event_id: &str,
) -> AppResult<()> {
    if !is_ended(state, prompt).await? {
        return Ok(());
    }
    sqlx::query(
        "UPDATE chat_asks SET state='answered',updated_at=now() \
         WHERE install_id=$1 AND invocation_id=$2 AND state='waiting'",
    )
    .bind(prompt.install)
    .bind(prompt.target)
    .execute(&state.pool)
    .await?;
    close_card(state, install, prompt, event_id, ENDED).await
}

/// Refuses a click on the card of a question its thread stopped following: the thread would not
/// show what Chief says to the answer. The card closes and says where the question can still be
/// answered, nothing goes to the agent, and the person is told the returned sentence.
pub(super) async fn refuse_click(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    event_id: &str,
) -> AppResult<&'static str> {
    let (card, sentence) = if carries_on(prompt) {
        (UNFOLLOWED, NOT_TAKEN)
    } else {
        (UNFOLLOWED_HERE, NOT_TAKEN_HERE)
    };
    close_card(state, install, prompt, event_id, card).await?;
    Ok(sentence)
}

/// Closes `prompt`'s card with `note`.
async fn close_card(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    event_id: &str,
    note: &str,
) -> AppResult<()> {
    let mut outcome = outcome(event_id);
    outcome["note"] = json!(note);
    if settle(&state.pool, prompt.id, "closed", outcome).await? {
        touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
    }
    if let Err(error) = show_prompt_outcome(state, install, prompt.id).await {
        tracing::warn!(prompt = %prompt.id, %error, "ended question card not updated");
    }
    Ok(())
}

/// A typed `message` under the ended `prompt`: a choice it offered carries the conversation on
/// (`carry_on`, with the sentence to tell the person); `None` when the words are an ordinary
/// message.
pub(super) async fn reply(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    prompt: &Prompt,
    message: &Message,
    event_id: &str,
) -> AppResult<Option<String>> {
    if names_choice(prompt, &message.text) {
        return carry_on(
            state,
            install,
            grant,
            prompt,
            message,
            &message.text,
            event_id,
        )
        .await
        .map(Some);
    }
    if is_ended(state, prompt).await? {
        pass_by(state, install, prompt, event_id).await?;
    } else {
        // The agent refused a teammate's answer to a private question: only their card closes.
        close_card(state, install, prompt, event_id, ENDED).await?;
    }
    Ok(None)
}

/// How an ended question's card is settled: with the plain ending.
fn outcome(event_id: &str) -> serde_json::Value {
    json!({
        "note": ENDED,
        "ended": true,
        "event": event_id,
        "at": chrono::Utc::now().timestamp(),
    })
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
/// `message` is the person's click or typed choice (its files go with the follow-up). Returns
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
    // Settling claims the card (a second click or reply stops here). Its note starts as the
    // plain ending and says the answer went on only once the follow-up was actually sent.
    if settle(&state.pool, prompt.id, "closed", outcome(event_id)).await? {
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
    let carries = carries_on(prompt);
    let sent =
        carries && follow_up(state, install, grant, prompt, message, words, event_id).await?;
    let (card, reply) = notes(sent, carries);
    if sent {
        sqlx::query("UPDATE chat_prompts SET detail=jsonb_set(detail,'{outcome,note}',to_jsonb($2::text)) WHERE id=$1")
            .bind(prompt.id)
            .bind(card)
            .execute(&state.pool)
            .await?;
    }
    if let Err(error) = show_prompt_outcome(state, install, prompt.id).await {
        tracing::warn!(prompt = %prompt.id, %error, "ended question card not updated");
    }
    Ok(reply.to_owned())
}

/// What the card says and what the person is told, once it is known whether the answer went on
/// as a follow-up (`carries`: a message in this thread can still carry it on). The two never
/// disagree and never repeat each other: the card says the question ended, the person hears what
/// became of their answer.
fn notes(sent: bool, carries: bool) -> (&'static str, &'static str) {
    match (sent, carries) {
        (true, _) => (CARRIED_ON, ""),
        (false, true) => (ENDED, NOT_SENT),
        (false, false) => (ENDED, NOT_SENT_HERE),
    }
}

/// Sends `words` as a follow-up in the thread that asked the ended `prompt`. `Ok(false)` when
/// nothing was sent, for example while a turn is already running in that thread.
async fn follow_up(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    prompt: &Prompt,
    message: &Message,
    words: &str,
    event_id: &str,
) -> AppResult<bool> {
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
    worker::carry_on(state, install, &follow_up, grant, prompt.target, event_id).await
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
    fn a_follow_up_that_was_not_sent_never_reads_as_carried_on() {
        // `worker::carry_on` returned Ok(false), e.g. a turn already running in the thread.
        assert_eq!(notes(false, true), (ENDED, NOT_SENT));
        assert_eq!(notes(true, true), (CARRIED_ON, ""));
        // A teammate's question, or one asked in Hamster: no step that Slack cannot take.
        assert_eq!(notes(false, false), (ENDED, NOT_SENT_HERE));
    }

    #[test]
    fn a_question_slack_stopped_following_names_the_limit_and_never_reads_as_ended() {
        let limit = format!("after {} hours", worker::ASK_LIMIT_HOURS);
        for card in [UNFOLLOWED, UNFOLLOWED_HERE] {
            assert!(card.contains(&limit) && !card.contains("ended"), "{card}");
        }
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
