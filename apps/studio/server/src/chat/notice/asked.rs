//! A delivery question is its own message under the status card (decision 7278ff6c, revising
//! 37c306d3). Max, 18 Dec 2026: the question used to be edited into the status card, so the
//! next stage edited it away, and the line that named him only linked to that card. Now the
//! question names the people it waits on, carries its answers as buttons, and stays where it
//! was asked; the status card only says who it waits on.
use crate::chat::status::Status;
use adam_channel_slack::card::{CardChild, CardElement, TextStyle};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{address, cut, heading, mentions};
use crate::chat::{Install, Provider};

/// The open question's own message, and what it says once closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Asked {
    pub ts: String,
    /// The title and question, kept to show after its buttons are gone.
    pub text: String,
    /// A review that waits on one person rather than a question; it stays open until the
    /// review ends (`review_ask::ends_review`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review: bool,
}

pub(super) const REPLY: &str = "Or reply in this thread to answer.";
const WAITING: &str = "Waiting for an answer.";

/// The status line while a question is open: who it waits on, without the question itself.
pub(super) fn waiting_line() -> &'static str {
    WAITING
}

/// Names the people the open question waits on in the status card's line.
pub(super) fn waiting_on(provider: Provider, respondents: &[String], card: &mut CardElement) {
    if respondents.is_empty() {
        return;
    }
    if let Some(CardChild::Text { content, .. }) = card.children.first_mut() {
        let named = format!(
            "Waiting for an answer from {}.",
            mentions(provider, respondents)
        );
        *content = content.replace(WAITING, &named);
    }
}

/// The question as its own message: the people it waits on, the title and question, its
/// answers as buttons (or a private form), and that a reply in the thread answers too, unless
/// the thread is `muted`. `None` when this app cannot show answer controls; the plain prompt is
/// asked instead.
pub(super) fn message(
    install: &Install,
    data: &Value,
    respondents: &[String],
    muted: bool,
) -> Option<(CardElement, String)> {
    let provider = install.provider;
    let mut card = CardElement {
        title: None,
        subtitle: None,
        children: vec![CardChild::Text {
            content: format!("*{}*", provider.escape(&cut(heading(data), 200))),
            style: TextStyle::Plain,
        }],
    };
    if !crate::chat::slack::views::question::render(install, data, &mut card) {
        return None;
    }
    let text = match card.children.first() {
        Some(CardChild::Text { content, .. }) => content.clone(),
        _ => String::new(),
    };
    address(provider, respondents, &mut card);
    if !muted {
        card.children.push(CardChild::Text {
            content: REPLY.to_owned(),
            style: TextStyle::Muted,
        });
    }
    Some((card, text))
}

/// The notification text of the question message, naming who it waits on.
pub(super) fn notification(provider: Provider, data: &Value, respondents: &[String]) -> String {
    let title = provider.escape(&cut(heading(data), 200));
    if respondents.is_empty() {
        format!("{title} needs an answer.")
    } else {
        format!(
            "{} {title} needs an answer.",
            mentions(provider, respondents)
        )
    }
}

/// The question message once it is answered or work moved on: no buttons, and never the
/// answer itself, which may have been given privately.
pub(super) fn closed(asked: &Asked, change: &str) -> CardElement {
    if asked.review {
        let state = match change {
            "approved" => "Approved.",
            "merged" => "Merged.",
            "rejected" => "Closed without merging.",
            _ => "No longer waiting on a review.",
        };
        let state = match change {
            "approved" | "merged" => Status::Done.label(state),
            "rejected" | "stopped" | "closed" => Status::Ended.label(state),
            _ => state.to_owned(),
        };
        return super::review_ask::one_line(&format!("{} · {state}", asked.text));
    }
    let state = if change == "answered" {
        Status::Done.label("Answered.")
    } else {
        "No longer open.".to_owned()
    };
    CardElement {
        title: None,
        subtitle: None,
        children: vec![
            CardChild::Text {
                content: asked.text.clone(),
                style: TextStyle::Plain,
            },
            CardChild::Text {
                content: state,
                style: TextStyle::Muted,
            },
        ],
    }
}
