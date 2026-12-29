//! The same state has the same mark on every Slack card. Keep the label readable on its own.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    InProgress,
    Queued,
    Waiting,
    Attention,
    Done,
    Ended,
}

/// Home draws these marks into the pulse image because its embedded font is Latin-only.
#[derive(Clone, Copy)]
pub(super) enum PulseGlyph {
    Dot,
    Bubble,
    Check,
}

impl Status {
    /// Hex left-accent bar color for Slack `chat.unfurl` cards, matching Studio web UI's
    /// Threads list status palette.
    #[must_use]
    pub(super) const fn accent_hex(self) -> &'static str {
        match self {
            Self::InProgress | Self::Queued | Self::Ended => "#74716E",
            Self::Waiting => "#006DE2",
            Self::Attention => "#FF8918",
            Self::Done => "#11A22F",
        }
    }

    pub(super) const fn marks(self) -> (&'static str, Option<PulseGlyph>) {
        match self {
            Self::InProgress | Self::Queued => ("●", Some(PulseGlyph::Dot)),
            Self::Waiting => ("💬", Some(PulseGlyph::Bubble)),
            Self::Done => ("✓", Some(PulseGlyph::Check)),
            Self::Ended => ("■", None),
            Self::Attention => ("⚠️", None),
        }
    }

    pub(super) const fn icon(self) -> &'static str {
        self.marks().0
    }

    pub(super) fn label(self, label: &str) -> String {
        format!("{} {label}", self.icon())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{Provider, notice, slack};
    use serde_json::json;

    fn check_card(change: &str, status: Status, expected: &str) {
        let card = notice::card(
            Provider::Slack,
            change,
            &json!({"title": "Export", "sandboxQueue": status == Status::Queued}),
            &notice::CardState::default(),
            None,
            false,
        );
        let blocks = slack::card_blocks(&card, slack::MANIFEST_VERSION_ACTIONS);
        let line = blocks[0]["text"]["text"]
            .as_str()
            .unwrap()
            .lines()
            .nth(1)
            .unwrap();
        let heading = line.split(" — ").next().unwrap();
        assert_eq!(heading, expected);
        assert_eq!(heading.split_once(' ').unwrap().0, status.icon());
    }

    #[test]
    fn running() {
        check_card("progress", Status::InProgress, "● *Working*");
        check_card("answered", Status::InProgress, "● *Working*");
    }

    #[test]
    fn queued() {
        check_card("progress", Status::Queued, "● *Queued*");
    }

    #[test]
    fn waiting() {
        check_card("ready", Status::Waiting, "💬 *Waiting*");
        check_card("submitted", Status::Waiting, "💬 *In review*");
    }

    #[test]
    fn succeeded() {
        check_card("approved", Status::Done, "✓ *Approved*");
        check_card("merged", Status::Done, "✓ *Merged*");
    }

    #[test]
    fn stopped() {
        check_card("stopped", Status::Ended, "■ *Stopped*");
        check_card("rejected", Status::Ended, "■ *Rejected*");
    }

    #[test]
    fn blocked() {
        check_card("blocked", Status::Attention, "⚠️ *Blocked*");
        check_card("failed", Status::Attention, "⚠️ *Failed*");
    }

    #[test]
    fn cards_use_only_shared_status_icons() {
        // Catch both Unicode marks and Slack :shortcodes: at the point of authorship.
        // User text is never inspected. Attachments and reactions are content.
        let mark = regex::Regex::new(
            r#"[\x{23f0}-\x{23ff}\x{25a0}-\x{27bf}\x{1f000}-\x{1faff}]|[" *]:[a-z][a-z_0-9+-]*:[ "*]"#,
        ).unwrap();
        for (name, source) in [
            ("delivery", include_str!("notice.rs")),
            ("question", include_str!("notice/asked.rs")),
            ("review", include_str!("notice/review.rs")),
            ("review request", include_str!("notice/review_ask.rs")),
            ("thread", include_str!("thread_card.rs")),
            ("preview", include_str!("unfurl.rs")),
            ("lookup", include_str!("card_render.rs")),
            ("verdict", include_str!("card_render/verdict.rs")),
            ("prompt", include_str!("slack.rs")),
            ("summary", include_str!("prompts.rs")),
            (
                "setup",
                include_str!("slack/views/telemetry_setup/watch.rs"),
            ),
            ("updates", include_str!("slack/update_notice.rs")),
            ("share", include_str!("slack/views/share.rs")),
            ("handoff", include_str!("slack/views/prototype_handoff.rs")),
            (
                "cloud",
                include_str!("slack/views/prototype_handoff/cloud.rs"),
            ),
            ("home", include_str!("slack/views/home/blocks.rs")),
            ("needs", include_str!("slack/views/home/needs.rs")),
            ("facts", include_str!("slack/views/home/data.rs")),
            ("pulse", include_str!("slack/views/home/charts.rs")),
            ("chief", include_str!("worker.rs")),
            ("plan", include_str!("worker/streaming.rs")),
        ] {
            for line in source.lines().take_while(|l| !l.ends_with("mod tests {")) {
                if !line.trim_start().starts_with("//") {
                    for found in mark.find_iter(line) {
                        assert!(
                            matches!(found.as_str(), "📎" | "👍"),
                            "{name} uses a literal status mark in {line}"
                        );
                    }
                }
            }
        }
    }
}
