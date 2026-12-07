//! Slack card rendering registry and generic link fallback for unified [`crate::cards::Descriptor`].
//!
//! Every [`CardKind`] declares an explicit Slack [`SurfaceMode`] (`Native` or `LinkOnly`) via
//! [`slack_mode`]. Any kind without a dedicated interactive Slack widget renders as `summary`
//! plus a single safe `open_link` button (or `summary` + Markdown link on pre-interactivity apps).

use crate::cards::{CardKind, Descriptor, SurfaceMode};
use serde_json::Value;

/// Exhaustive Slack rendering mode per [`CardKind`].
///
/// Adding a variant to [`CardKind`] requires explicitly choosing `Native` or `LinkOnly` here
/// (and updating `apps/studio/server/src/cards/parity.json`).
pub const fn slack_mode(kind: CardKind) -> SurfaceMode {
    match kind {
        CardKind::Decision
        | CardKind::Thread
        | CardKind::Threads
        | CardKind::Message
        | CardKind::Question
        | CardKind::Notice => SurfaceMode::Native,
        CardKind::Decisions
        | CardKind::Guidance
        | CardKind::Capture
        | CardKind::Source
        | CardKind::Change => SurfaceMode::LinkOnly,
    }
}

/// Builds a safe Slack `open_link` button from any [`Descriptor`]'s link fallback.
pub(crate) fn fallback_action(descriptor: &Descriptor) -> Option<super::slack::AskActionButton> {
    let link = descriptor.safe_link()?;
    Some(super::slack::AskActionButton {
        action_id: "open_link",
        label: link.label.trim().to_owned(),
        url: link.url.trim().to_owned(),
    })
}

/// Builds a safe Slack `open_link` button from an untyped JSON `card` payload that carries
/// `{ "link": { "url": "https://...", "label": "..." } }`.
pub(crate) fn fallback_action_from_json(card: &Value) -> Option<super::slack::AskActionButton> {
    let link = Descriptor::fallback_link_from_json(card)?;
    Some(super::slack::AskActionButton {
        action_id: "open_link",
        label: link.label,
        url: link.url,
    })
}

/// Generic Slack Block Kit rendering (`summary` + one `open_link` button) for any [`Descriptor`].
pub fn fallback_blocks(descriptor: &Descriptor) -> Option<Vec<Value>> {
    let action = fallback_action(descriptor)?;
    let summary = descriptor.summary.trim();
    if summary.is_empty() {
        return None;
    }
    super::slack::ask_reply_blocks(summary, &[], Some(&action), None)
}

/// Plain-text / Markdown fallback (`summary` + Markdown link) for pre-interactivity Slack apps
/// or refused Block Kit payloads.
pub fn fallback_text(descriptor: &Descriptor) -> String {
    let summary = descriptor.summary.trim();
    match descriptor.safe_link() {
        Some(link) => format!("{summary}\n\n[{}]({})", link.label.trim(), link.url.trim()),
        None => summary.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::CardLink;
    use serde_json::json;

    #[test]
    fn fallback_action_from_json_rejects_non_http_urls() {
        let unsafe_card = json!({
            "kind": "decision",
            "link": {"url": "javascript:alert(1)", "label": "Open"}
        });
        assert!(fallback_action_from_json(&unsafe_card).is_none());

        let safe_card = json!({
            "kind": "decision",
            "link": {"url": "https://foundry.tryhamster.dev/knowledge/doc-1", "label": "Review in Hamster"}
        });
        let button = fallback_action_from_json(&safe_card).expect("safe link builds button");
        assert_eq!(button.action_id, "open_link");
        assert_eq!(button.label, "Review in Hamster");
        assert_eq!(button.url, "https://foundry.tryhamster.dev/knowledge/doc-1");
    }

    #[test]
    fn fallback_blocks_and_text_render_summary_and_link() {
        let descriptor = Descriptor::v1(
            CardKind::Guidance,
            "Project guidance",
            "Three accepted decisions apply before building.",
            CardLink {
                url: "https://foundry.tryhamster.dev/#knowledge".into(),
                label: "Read guidance in Hamster".into(),
            },
        );
        let blocks = fallback_blocks(&descriptor).expect("blocks rendered");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "markdown");
        assert_eq!(blocks[1]["type"], "actions");
        assert_eq!(blocks[1]["elements"][0]["action_id"], "open_link");
        assert_eq!(
            blocks[1]["elements"][0]["url"],
            "https://foundry.tryhamster.dev/#knowledge"
        );

        let text = fallback_text(&descriptor);
        assert_eq!(
            text,
            "Three accepted decisions apply before building.\n\n[Read guidance in Hamster](https://foundry.tryhamster.dev/#knowledge)"
        );
    }
}
