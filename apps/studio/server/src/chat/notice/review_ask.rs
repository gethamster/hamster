//! A review that waits on one named person is its own message under the status card.
//! Max, 18 Dec 2026: "@Eyal Review it here." linked to the Slack thread it was posted in, and
//! came after the change had merged. Now the status card is the only status, and the person
//! who must act gets one message naming them, with what changed, its evidence and size, and
//! the actions themselves. Once they decide, or the review ends, it shrinks to one line.
use crate::chat::status::Status;
use adam_channel_slack::card::{
    ActionsChild, ButtonElement, ButtonStyle, CardChild, CardElement, LinkButtonElement, TextStyle,
};
use serde_json::Value;

use super::{asked::Asked, cut, review::Review};
use crate::chat::{Install, Provider, slack};

/// What the status card says while the review waits on `user`.
pub(super) fn waiting_line(provider: Provider, user: &str) -> String {
    format!("Waiting for a review from {}.", provider.mention(user))
}

/// Whether `change` ends a review that was asked for: a decision, a new version, a hold or
/// the end of the work. Progress, a reply or the delivery finishing its turn do not.
pub(super) fn ends_review(change: &str) -> bool {
    matches!(
        change,
        "submitted" | "held" | "approved" | "merged" | "rejected" | "stopped" | "closed"
    )
}

/// The evidence line: whether the change carries the evidence its checks ask for.
pub(super) fn evidence(detail: &Value) -> &'static str {
    match detail["evidenceCheck"]["state"].as_str() {
        Some("attached") => "Evidence attached.",
        Some("notRequired") => "No evidence needed.",
        _ => "Evidence missing.",
    }
}

/// The size line, so the reviewer can weigh the risk before opening it.
/// A member's change detail lists its files with their line counts; a status summary has
/// the totals instead.
pub(super) fn size(detail: &Value) -> String {
    let listed = detail["files"].as_array();
    let total = |key: &str| {
        detail[key].as_u64().unwrap_or_else(|| {
            listed
                .into_iter()
                .flatten()
                .filter_map(|file| file[key].as_u64())
                .sum()
        })
    };
    let files = detail["fileCount"]
        .as_u64()
        .unwrap_or_else(|| listed.map_or(0, |files| files.len() as u64));
    let noun = if files == 1 { "file" } else { "files" };
    format!(
        "{files} {noun}, +{} −{}.",
        total("additions"),
        total("deletions")
    )
}

/// The review message for `user`, and the line it keeps once closed.
pub(super) fn message(install: &Install, review: &Review, user: &str) -> (CardElement, String) {
    let provider = install.provider;
    let title = format!("*{}*", provider.escape(&cut(&review.title, 200)));
    let mut lead = format!(
        "{} {title} is ready for your review.",
        provider.mention(user)
    );
    if let Some(summary) = &review.summary {
        lead.push('\n');
        lead.push_str(&provider.escape(summary));
    }
    let mut children = vec![
        CardChild::Text {
            content: Status::Waiting.label(&lead),
            style: TextStyle::Plain,
        },
        CardChild::Text {
            content: format!("{} {}", review.evidence, review.size),
            style: TextStyle::Muted,
        },
    ];
    let mut actions = Vec::new();
    if install.app_version >= slack::MANIFEST_VERSION_ACTIONS {
        let button = |id: &str, label: &str, style| {
            ActionsChild::Button(ButtonElement {
                id: id.into(),
                label: label.into(),
                value: Some(review.version.token.to_string()),
                style,
                visible_to: None,
            })
        };
        if review.approve {
            actions.push(button(
                super::review::APPROVE,
                "Approve and merge",
                Some(ButtonStyle::Primary),
            ));
        }
        actions.push(button(super::review::REQUEST, "Request changes", None));
    }
    if let Some(url) = &review.url {
        actions.push(ActionsChild::LinkButton(LinkButtonElement {
            id: None,
            url: url.clone(),
            label: "Open change in Hamster".into(),
            style: None,
            visible_to: None,
        }));
    }
    if !actions.is_empty() {
        children.push(CardChild::Actions { children: actions });
    }
    let card = CardElement {
        title: None,
        subtitle: None,
        children,
    };
    (card, title)
}

/// The notification text of the review message, naming the person it waits on.
pub(super) fn notification(provider: Provider, review: &Review, user: &str) -> String {
    format!(
        "{} {} is ready for your review.",
        provider.mention(user),
        provider.escape(&cut(&review.title, 200))
    )
}

/// The one line a decided review message keeps: who decided and how.
pub(super) fn decided(provider: Provider, asked: &Asked, approve: bool, user: &str) -> CardElement {
    let verb = if approve {
        "Approved"
    } else {
        "Changes requested"
    };
    let status = if approve {
        Status::Done
    } else {
        Status::Waiting
    };
    one_line(&format!(
        "{} {} · {verb} by {}.",
        status.icon(),
        asked.text,
        provider.mention(user)
    ))
}

pub(super) fn one_line(content: &str) -> CardElement {
    CardElement {
        title: None,
        subtitle: None,
        children: vec![CardChild::Text {
            content: content.to_owned(),
            style: TextStyle::Plain,
        }],
    }
}
