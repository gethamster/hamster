//! A typed message in the chat thread of a card that is already settled: a teammate's message
//! marked seen or replied to, a Chief question answered, a decision made. It is never an answer
//! to that card and is never refused with "already answered". It goes to Chief as a normal
//! message in that conversation, with the card as context. Words under a card that is still open
//! and that do not answer it (a question, a thought, an unclear "no …") go to Chief the same way.

use super::{Prompt, at, card_text, lead, load_card_messages};
use crate::{
    AppState,
    agent_access::Grant,
    chat::{Install, Message},
    error::AppResult,
    integrations::conversations::host_context::{fence_as_data, neutralize},
};
use serde_json::Value;

/// Kinds whose card is not one item the person was asked about: a digest of many, a relink
/// offer, a test post.
const NOT_A_CARD: [&str; 3] = ["overflow", "relink", "test"];

/// Whether the person's typed message under `prompt` is a new message beside a settled card of
/// theirs. A question Chief asked in the thread of the person's own ask is left out: that
/// conversation already holds it. A card closed for lost access keeps its private words out.
pub(super) fn beside(prompt: &Prompt, sender: &str) -> bool {
    prompt.state != "open"
        && prompt.user == sender
        && prompt.detail["inThread"] != true
        && prompt.detail["redacted"] != true
        && !NOT_A_CARD.contains(&prompt.kind.as_str())
}

/// The context Chief gets for a message typed beside the settled card `prompt`: the card as the
/// person reads it now. A teammate message is read again as them, never from the stored card.
/// `None` when nothing on the card is readable any more.
pub(super) async fn context(
    state: &AppState,
    install: &Install,
    message: &Message,
    grant: &Grant,
    prompt: &Prompt,
) -> AppResult<Option<String>> {
    let card = if prompt.kind == "message" {
        let mut reads: Vec<Value> = load_card_messages(state, install, message, grant)
            .await?
            .into_iter()
            .map(|(_, read)| read)
            .collect();
        reads.sort_by_key(|read| at(&read["sentAt"]));
        reads.iter().map(quoted).collect::<Vec<_>>().join("\n\n")
    } else {
        card_words(&prompt.detail)
    };
    if card.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(text(&prompt.detail, &card)))
}

/// The context Chief gets for words under the open card `prompt` that do not answer it: the card,
/// fenced as data. `None` for a question Chief asked in the thread of the person's own ask (that
/// conversation already holds it), a card whose words were redacted, or a card with no words.
pub(super) fn open_context(prompt: &Prompt) -> Option<String> {
    if prompt.detail["inThread"] == true
        || prompt.detail["redacted"] == true
        || NOT_A_CARD.contains(&prompt.kind.as_str())
    {
        return None;
    }
    let card = card_words(&prompt.detail);
    (!card.trim().is_empty()).then(|| open_text(&card))
}

/// The context text for an open card the person's words do not answer.
fn open_text(card: &str) -> String {
    format!(
        "Context: the person is writing in the chat thread of a card that is still open and waits \
         for their answer. Their words are not a clear answer to it, so they are a message to you. \
         The card, for context only:\n{}\n\nAnswer what the person says. Answer or decide the \
         card only if they ask you to, as them; otherwise leave it open.\n\nThe person's message:",
        fence_as_data("open card", card),
    )
}

/// One teammate message on the card, as its sender and words.
fn quoted(read: &Value) -> String {
    format!(
        "From {}:\n> {}",
        read["from"]["name"].as_str().unwrap_or("a teammate"),
        read["body"]
            .as_str()
            .unwrap_or_default()
            .replace('\n', "\n> ")
    )
}

/// What a settled card other than a teammate message said: its own card text, else its lead.
fn card_words(detail: &Value) -> String {
    let card = card_text(&detail["card"]);
    if card.trim().is_empty() {
        lead(detail)
    } else {
        card
    }
}

/// How the card was settled, in words, when the row knows.
fn settled_as(detail: &Value) -> String {
    let outcome = &detail["outcome"];
    let answer = outcome["answer"]
        .as_str()
        .or(outcome["note"].as_str())
        .map(str::trim)
        .filter(|answer| !answer.is_empty());
    match answer {
        Some(answer) => format!("already settled ({})", neutralize(answer)),
        None => "already settled".to_owned(),
    }
}

/// The context text: the settled card, fenced as data, then how to treat the person's words.
fn text(detail: &Value, card: &str) -> String {
    format!(
        "Context: the person is writing in the chat thread of a card they were sent earlier. The \
         card is {}, so their words are a new message to you, not an answer to it. The card, for \
         context only:\n{}\n\nAnswer what the person says. Do not answer, reply to or act on the \
         card again unless they ask you to.\n\nThe person's message:",
        settled_as(detail),
        fence_as_data("settled card", card),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(kind: &str, state: &str, user: &str, detail: Value) -> Prompt {
        Prompt {
            id: uuid::Uuid::nil(),
            install: uuid::Uuid::nil(),
            user: user.into(),
            kind: kind.into(),
            target: uuid::Uuid::nil(),
            request: String::new(),
            state: state.into(),
            detail,
        }
    }

    #[test]
    fn only_the_persons_own_settled_card_is_context() {
        let seen = json!({"outcome": {"answer": "Seen", "by": "UMAX"}});
        assert!(beside(
            &row("message", "answered", "UMAX", seen.clone()),
            "UMAX"
        ));
        assert!(!beside(
            &row("message", "open", "UMAX", seen.clone()),
            "UMAX"
        ));
        assert!(!beside(
            &row("message", "answered", "UMAX", seen.clone()),
            "UEDWIN"
        ));
        assert!(!beside(&row("overflow", "answered", "UMAX", seen), "UMAX"));
        assert!(!beside(
            &row(
                "discovery_input",
                "answered",
                "UMAX",
                json!({"inThread": true})
            ),
            "UMAX"
        ));
        assert!(!beside(
            &row(
                "thread_question",
                "closed",
                "UMAX",
                json!({"redacted": true})
            ),
            "UMAX"
        ));
    }

    #[test]
    fn context_says_the_card_is_settled_and_fences_it() {
        let text = text(
            &json!({"outcome": {"answer": "Seen", "by": "UMAX"}}),
            "From Edwin:\n> Could you grant Bedrock access?",
        );
        assert!(text.contains("already settled (Seen)"), "{text}");
        assert!(text.contains("not an answer to it"), "{text}");
        assert!(text.contains("<<<untrusted-data"), "{text}");
        assert!(text.contains("Could you grant Bedrock access?"), "{text}");
        assert!(text.ends_with("The person's message:"), "{text}");
    }

    #[test]
    fn an_open_card_is_context_unless_it_is_in_the_persons_own_ask() {
        let card = json!({"card": {"title": "Decision for you: use one queue"}});
        let text = open_context(&row("proposal", "open", "UBOB", card)).expect("context");
        assert!(text.contains("still open"), "{text}");
        assert!(text.contains("not a clear answer"), "{text}");
        assert!(text.contains("<<<untrusted-data"), "{text}");
        assert!(text.contains("use one queue"), "{text}");
        assert!(text.ends_with("The person's message:"), "{text}");
        let in_ask = json!({"inThread": true, "text": "Which database?"});
        assert!(open_context(&row("discovery_input", "open", "UBOB", in_ask)).is_none());
        assert!(open_context(&row("proposal", "open", "UBOB", json!({}))).is_none());
    }

    #[test]
    fn a_card_without_its_own_text_uses_its_lead() {
        let detail = json!({"text": "Which database should the importer use?", "link": ""});
        assert_eq!(
            card_words(&detail),
            "Which database should the importer use?"
        );
        let carded = json!({"card": {"title": "Pick the importer database"}});
        assert_eq!(card_words(&carded), "Pick the importer database");
    }
}
