//! Chat-platform-agnostic thread card state descriptors, hosted 32×32 status icon assets,
//! and Slack Block Kit parent-card rendering designed for near-1:1 visual parity with future
//! Microsoft Teams Adaptive Cards.
//!
//! Layout contract (2-line footprint on both Slack and Teams):
//! - Line 1: bold hyperlinked thread title (`section` mrkdwn in Slack; `TextBlock` link in Teams).
//! - Line 2: 16×16 status icon + state label (bold when active, muted when terminal) +
//!   optional waiting/starter metadata (`context` block with `image` + `mrkdwn` in Slack;
//!   `ColumnSet` with 16px `Image` + `TextBlock` in Teams).
//!
//! When the instance has no public HTTPS origin that chat proxies can fetch, rendering degrades
//! cleanly by omitting the `image` element and prefixing the state's Unicode `fallback_glyph`.

use crate::{AppState, chat::thread_list};
use axum::{
    Router,
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

/// Public unauthenticated route prefix serving immutable 32×32@2x status icon PNGs.
pub(crate) const STATE_ICON_ROUTE_PREFIX: &str = "/api/v1/chat/assets/thread-state";

/// Maximum characters allowed in a Slack Block Kit `section` or `context` mrkdwn text field.
const SLACK_BLOCK_TEXT_MAX: usize = 3000;

/// Canonical thread card state shared across chat platforms (Slack Block Kit, Teams Adaptive Cards).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ThreadCardState {
    Working,
    InReview,
    ChangeReady,
    Paused,
    Held,
    Blocked,
    Failed,
    Done,
    Stopped,
    Closed,
}

/// Visual emphasis for line 2's state label.
///
/// Active states render bold so live work stands out while scanning a channel; terminal states
/// stay muted so finished or closed threads recede visually.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateEmphasis {
    Active,
    Muted,
}

/// Semantic visual tone for a thread state, aligned with Studio web UI's Threads list
/// status palette (`apps/studio/web/src/ThreadTable.tsx`, `components/StatusPill.tsx`,
/// `components/LoadingPulse.tsx`, and `index.css`):
/// - `InProgress`: neutral `--muted-foreground` (`#74716E`) for active work in progress.
/// - `Waiting`: `--info` (`oklch(0.55 0.2 255)` / `#006DE2`) for work a person still has to move.
/// - `Attention`: `--warning` (`oklch(0.75 0.18 55)` / `#FF8918`) for stuck/failed/blocked work.
/// - `Done`: `--success` (`oklch(0.62 0.19 145)` / `#11A22F`) for work that landed.
/// - `Ended`: `--muted-foreground` (`#74716E`) for work that stopped or closed without landing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateTone {
    InProgress,
    Waiting,
    Attention,
    Done,
    Ended,
}

impl StateTone {
    /// Hex left-accent bar color for Slack `chat.unfurl` cards, matching Studio web UI's
    /// Threads list status palette.
    #[must_use]
    pub(crate) const fn accent_hex(self) -> &'static str {
        match self {
            Self::InProgress | Self::Ended => "#74716E",
            Self::Waiting => "#006DE2",
            Self::Attention => "#FF8918",
            Self::Done => "#11A22F",
        }
    }
}

/// Platform-agnostic visual metadata for a [`ThreadCardState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StateDescriptor {
    pub state: ThreadCardState,
    pub label: &'static str,
    pub icon_key: &'static str,
    pub emphasis: StateEmphasis,
    pub tone: StateTone,
    pub fallback_glyph: &'static str,
}

impl ThreadCardState {
    /// Every canonical thread card state, useful for exhaustive tests and asset verification.
    pub(crate) const ALL: [Self; 10] = [
        Self::Working,
        Self::InReview,
        Self::ChangeReady,
        Self::Paused,
        Self::Held,
        Self::Blocked,
        Self::Failed,
        Self::Done,
        Self::Stopped,
        Self::Closed,
    ];

    /// Resolves the canonical card state from a thread's `phase` and live [`thread_list::ParentMeta`].
    #[must_use]
    pub(crate) fn resolve(phase: &str, meta: &thread_list::ParentMeta) -> Self {
        let change = meta.change.as_deref();
        let state = meta.state.as_deref();
        let has_waiting = meta
            .waiting_on
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty());

        if meta.closed || phase == "closed" {
            Self::Closed
        } else if phase == "released" || change == Some("merged") {
            Self::Done
        } else if has_waiting || change == Some("question") {
            Self::Paused
        } else if change == Some("joined") {
            Self::Working
        } else if change == Some("blocked") || state == Some("blocked") {
            Self::Blocked
        } else if change == Some("failed") || state == Some("failed") {
            Self::Failed
        } else if change == Some("stopped") || state == Some("stopped") {
            Self::Stopped
        } else if change == Some("completed") || state == Some("completed") {
            Self::Done
        } else if change == Some("held") {
            Self::Held
        } else if change == Some("submitted") {
            Self::InReview
        } else if change == Some("available") {
            Self::ChangeReady
        } else {
            Self::Working
        }
    }

    /// Returns the platform-agnostic visual descriptor for this state.
    #[must_use]
    pub(crate) const fn descriptor(self) -> StateDescriptor {
        match self {
            Self::Working => StateDescriptor {
                state: self,
                label: "Working",
                icon_key: "working",
                emphasis: StateEmphasis::Active,
                tone: StateTone::InProgress,
                fallback_glyph: "●",
            },
            Self::InReview => StateDescriptor {
                state: self,
                label: "In review",
                icon_key: "in-review",
                emphasis: StateEmphasis::Active,
                tone: StateTone::Waiting,
                fallback_glyph: "◉",
            },
            Self::ChangeReady => StateDescriptor {
                state: self,
                label: "Change ready",
                icon_key: "change-ready",
                emphasis: StateEmphasis::Active,
                tone: StateTone::Waiting,
                fallback_glyph: "◈",
            },
            Self::Paused => StateDescriptor {
                state: self,
                label: "Paused",
                icon_key: "paused",
                emphasis: StateEmphasis::Active,
                tone: StateTone::Waiting,
                fallback_glyph: "⏸",
            },
            Self::Held => StateDescriptor {
                state: self,
                label: "Held",
                icon_key: "held",
                emphasis: StateEmphasis::Active,
                tone: StateTone::Attention,
                fallback_glyph: "◐",
            },
            Self::Blocked => StateDescriptor {
                state: self,
                label: "Blocked",
                icon_key: "blocked",
                emphasis: StateEmphasis::Active,
                tone: StateTone::Attention,
                fallback_glyph: "▲",
            },
            Self::Failed => StateDescriptor {
                state: self,
                label: "Failed",
                icon_key: "failed",
                emphasis: StateEmphasis::Active,
                tone: StateTone::Attention,
                fallback_glyph: "✕",
            },
            Self::Done => StateDescriptor {
                state: self,
                label: "Done",
                icon_key: "done",
                emphasis: StateEmphasis::Muted,
                tone: StateTone::Done,
                fallback_glyph: "✓",
            },
            Self::Stopped => StateDescriptor {
                state: self,
                label: "Stopped",
                icon_key: "stopped",
                emphasis: StateEmphasis::Muted,
                tone: StateTone::Ended,
                fallback_glyph: "■",
            },
            Self::Closed => StateDescriptor {
                state: self,
                label: "Closed",
                icon_key: "closed",
                emphasis: StateEmphasis::Muted,
                tone: StateTone::Ended,
                fallback_glyph: "⊘",
            },
        }
    }

    /// Maps an `icon_key` (without `.png`) back to its [`ThreadCardState`].
    #[must_use]
    pub(crate) fn from_icon_key(key: &str) -> Option<Self> {
        match key {
            "working" => Some(Self::Working),
            "in-review" => Some(Self::InReview),
            "change-ready" => Some(Self::ChangeReady),
            "paused" => Some(Self::Paused),
            "held" => Some(Self::Held),
            "blocked" => Some(Self::Blocked),
            "failed" => Some(Self::Failed),
            "done" => Some(Self::Done),
            "stopped" => Some(Self::Stopped),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }

    /// Returns the embedded 32×32 (2× retina for 16×16) PNG bytes for this state.
    #[must_use]
    pub(crate) const fn icon_png(self) -> &'static [u8] {
        match self {
            Self::Working => include_bytes!("thread_card/icons/working.png"),
            Self::InReview => include_bytes!("thread_card/icons/in-review.png"),
            Self::ChangeReady => include_bytes!("thread_card/icons/change-ready.png"),
            Self::Paused => include_bytes!("thread_card/icons/paused.png"),
            Self::Held => include_bytes!("thread_card/icons/held.png"),
            Self::Blocked => include_bytes!("thread_card/icons/blocked.png"),
            Self::Failed => include_bytes!("thread_card/icons/failed.png"),
            Self::Done => include_bytes!("thread_card/icons/done.png"),
            Self::Stopped => include_bytes!("thread_card/icons/stopped.png"),
            Self::Closed => include_bytes!("thread_card/icons/closed.png"),
        }
    }
}

/// Whether `origin` is a publicly fetchable HTTPS origin that external chat image proxies
/// (Slack, Microsoft Teams) can reach.
#[must_use]
pub(crate) fn is_public_asset_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    !matches!(
        lower.as_str(),
        "" | "localhost" | "127.0.0.1" | "0.0.0.0" | "::1" | "[::1]"
    ) && !lower.ends_with(".localhost")
        && !lower.ends_with(".local")
}

/// Builds the public HTTPS URL for a state's 16×16 (32×32@2x) PNG icon, or `None` when the
/// instance does not have a publicly fetchable HTTPS origin.
#[must_use]
pub(crate) fn state_icon_url(public_origin: &str, state: ThreadCardState) -> Option<String> {
    if !is_public_asset_origin(public_origin) {
        return None;
    }
    let origin = public_origin.trim().trim_end_matches('/');
    let key = state.descriptor().icon_key;
    Some(format!("{origin}{STATE_ICON_ROUTE_PREFIX}/{key}.png"))
}

/// Platform-agnostic view model for a 2-line parent thread card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThreadCard {
    pub title: String,
    pub url: Option<String>,
    pub state: ThreadCardState,
    pub project: Option<String>,
    pub waiting_on: Option<String>,
    pub starter: Option<String>,
    pub icon_url: Option<String>,
}

fn first_name(name: &str) -> &str {
    name.split_whitespace().next().unwrap_or(name)
}

fn mrkdwn_link_label(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    thread_list::mrkdwn_escape_text(&collapsed).replace('|', "¦")
}

fn fit_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

impl ThreadCard {
    /// Builds a [`ThreadCard`] from thread metadata and an optional public origin for icon URLs.
    #[must_use]
    pub(crate) fn from_thread(
        title: &str,
        phase: &str,
        url_or_summary: &str,
        meta: &thread_list::ParentMeta,
        public_origin: Option<&str>,
    ) -> Self {
        let state = ThreadCardState::resolve(phase, meta);
        let project = meta
            .project_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let waiting_on = meta
            .waiting_on
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let starter = meta
            .starter
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let icon_url = public_origin.and_then(|origin| state_icon_url(origin, state));

        Self {
            title: thread_list::parent_title(title).to_owned(),
            url: thread_list::extract_studio_url(url_or_summary),
            state,
            project,
            waiting_on,
            starter,
            icon_url,
        }
    }

    /// Returns the state's visual descriptor.
    #[must_use]
    pub(crate) const fn descriptor(&self) -> StateDescriptor {
        self.state.descriptor()
    }

    fn metadata_parts(&self, escape_mrkdwn: bool) -> Vec<String> {
        let escape = |s: &str| {
            if escape_mrkdwn {
                thread_list::mrkdwn_escape_text(s)
            } else {
                s.to_owned()
            }
        };
        let mut parts = Vec::new();
        if let Some(project) = self.project.as_deref() {
            parts.push(escape(project));
        }
        if self.state == ThreadCardState::Paused
            && let Some(waiting) = self.waiting_on.as_deref()
        {
            parts.push(format!("Waiting on {}", escape(waiting)));
        }
        if let Some(starter) = self.starter.as_deref() {
            let display = if self.state == ThreadCardState::Paused
                && self.waiting_on.as_deref() == Some(starter)
            {
                first_name(starter)
            } else {
                starter
            };
            parts.push(format!("Started by {}", escape(display)));
        }
        parts
    }

    /// Plain status line used for legacy text fallback and notification previews
    /// (e.g. `Paused · Waiting on Max Tuzzolino · Started by Max`).
    #[must_use]
    pub(crate) fn plain_status_line(&self) -> String {
        let mut parts = vec![self.descriptor().label.to_owned()];
        parts.extend(self.metadata_parts(true));
        parts.join(" · ")
    }

    /// Clean plain-text summary passed as Slack's top-level `text` alongside `blocks`,
    /// used in push notifications, mobile previews, and search snippets.
    #[must_use]
    pub(crate) fn notification_text(&self) -> String {
        let mut parts = vec![self.descriptor().label.to_owned()];
        parts.extend(self.metadata_parts(false));
        format!("{} — {}", self.title, parts.join(" · "))
    }

    /// Legacy 2-line Slack mrkdwn fallback used only if Slack refuses Block Kit blocks.
    #[must_use]
    pub(crate) fn slack_fallback_text(&self) -> String {
        let status_line = self.plain_status_line();
        let reserve = status_line.chars().count()
            + 1
            + self
                .url
                .as_ref()
                .map(|url| url.chars().count() + 5) // *<url|...>*
                .unwrap_or(2);
        let room = thread_list::SLACK_FIT.saturating_sub(reserve).max(1);
        let label = fit_chars(&mrkdwn_link_label(&self.title), room);
        let line1 = match &self.url {
            Some(url) => format!("*<{url}|{label}>*"),
            None => format!("*{label}*"),
        };
        format!("{line1}\n{status_line}")
    }

    /// Renders Line 2's mrkdwn for Slack's `context` block:
    /// bold state label when [`StateEmphasis::Active`], plain muted text when [`StateEmphasis::Muted`].
    #[must_use]
    fn slack_context_mrkdwn(&self, include_fallback_glyph: bool) -> String {
        let desc = self.descriptor();
        let styled_label = match desc.emphasis {
            StateEmphasis::Active => format!("*{}*", desc.label),
            StateEmphasis::Muted => desc.label.to_owned(),
        };
        let mut parts = vec![styled_label];
        parts.extend(self.metadata_parts(true));
        let body = parts.join(" · ");
        let line = if include_fallback_glyph {
            format!("{} {body}", desc.fallback_glyph)
        } else {
            body
        };
        fit_chars(&line, SLACK_BLOCK_TEXT_MAX)
    }

    /// Renders the 2-line parent card as Slack Block Kit blocks:
    /// - Block 0 (`section`): bold clickable title link
    /// - Block 1 (`context`): 16×16 hosted status icon `image` (when `icon_url` is present) +
    ///   status `mrkdwn` (with Unicode `fallback_glyph` prefix when `icon_url` is absent)
    #[must_use]
    pub(crate) fn slack_blocks(&self) -> Vec<Value> {
        let reserve = self
            .url
            .as_ref()
            .map(|url| url.chars().count() + 5) // *<url|...>*
            .unwrap_or(2);
        let room = SLACK_BLOCK_TEXT_MAX.saturating_sub(reserve).max(1);
        let label = fit_chars(&mrkdwn_link_label(&self.title), room);
        let title_mrkdwn = match &self.url {
            Some(url) => format!("*<{url}|{label}>*"),
            None => format!("*{label}*"),
        };

        let mut context_elements = Vec::with_capacity(2);
        let include_fallback_glyph = if let Some(icon_url) = &self.icon_url {
            context_elements.push(json!({
                "type": "image",
                "image_url": icon_url,
                "alt_text": self.descriptor().label,
            }));
            false
        } else {
            true
        };
        context_elements.push(json!({
            "type": "mrkdwn",
            "text": self.slack_context_mrkdwn(include_fallback_glyph),
        }));

        vec![
            json!({
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": title_mrkdwn,
                }
            }),
            json!({
                "type": "context",
                "elements": context_elements,
            }),
        ]
    }

    /// Renders this card as a single Slack `chat.unfurl` attachment entry (`{ color, blocks }`)
    /// sharing the exact 2-line Block Kit layout used by mirrored thread roots.
    #[must_use]
    pub(crate) fn slack_unfurl_entry(&self) -> Value {
        json!({
            "color": self.descriptor().tone.accent_hex(),
            "blocks": self.slack_blocks(),
        })
    }

    /// Stable content hash of the rendered Block Kit card so `slack_thread_list_rows` skips
    /// redundant `chat.update` calls while upgrading legacy plain-text rows in place.
    #[must_use]
    pub(crate) fn render_hash(&self) -> String {
        let payload = json!({
            "v": 2,
            "text": self.notification_text(),
            "blocks": self.slack_blocks(),
        });
        thread_list::body_hash(&payload.to_string())
    }
}

/// Public unauthenticated route serving static 32×32@2x status icon PNGs for chat cards.
pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/chat/assets/thread-state/{file}",
        get(serve_state_icon),
    )
}

async fn serve_state_icon(Path(file): Path<String>) -> Response {
    let Some(key) = file.strip_suffix(".png") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(state) = ThreadCardState::from_icon_key(key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        state.icon_png(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[test]
    fn every_state_has_valid_descriptor_and_png_asset() {
        const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
        for state in ThreadCardState::ALL {
            let desc = state.descriptor();
            assert_eq!(desc.state, state);
            assert!(desc.tone.accent_hex().starts_with('#'));
            assert_eq!(desc.tone.accent_hex().len(), 7);
            let card = ThreadCard {
                title: "Example".into(),
                url: Some("https://foundry.tryhamster.dev/threads/1".into()),
                state,
                project: Some("System".into()),
                waiting_on: None,
                starter: Some("Edwin Chow".into()),
                icon_url: None,
            };
            let entry = card.slack_unfurl_entry();
            assert_eq!(entry["color"], desc.tone.accent_hex());
            assert_eq!(entry["blocks"], Value::Array(card.slack_blocks()));
            assert!(!desc.label.is_empty());
            assert!(!desc.icon_key.is_empty());
            assert!(!desc.fallback_glyph.is_empty());
            assert_eq!(
                ThreadCardState::from_icon_key(desc.icon_key),
                Some(state),
                "round-trip failed for {}",
                desc.icon_key
            );
            let bytes = state.icon_png();
            assert!(
                bytes.starts_with(PNG_MAGIC),
                "icon {} is not a valid PNG",
                desc.icon_key
            );
            assert!(
                bytes.len() < 10_000,
                "icon {} should stay compact (got {} bytes)",
                desc.icon_key,
                bytes.len()
            );
        }
    }

    #[test]
    fn emphasis_distinguishes_active_from_terminal_states() {
        for active in [
            ThreadCardState::Working,
            ThreadCardState::InReview,
            ThreadCardState::ChangeReady,
            ThreadCardState::Paused,
            ThreadCardState::Held,
            ThreadCardState::Blocked,
            ThreadCardState::Failed,
        ] {
            assert_eq!(
                active.descriptor().emphasis,
                StateEmphasis::Active,
                "{active:?} should be Active"
            );
        }
        for muted in [
            ThreadCardState::Done,
            ThreadCardState::Stopped,
            ThreadCardState::Closed,
        ] {
            assert_eq!(
                muted.descriptor().emphasis,
                StateEmphasis::Muted,
                "{muted:?} should be Muted"
            );
        }
    }

    #[test]
    fn tones_match_studio_web_threads_list_status_palette() {
        assert_eq!(
            ThreadCardState::Working.descriptor().tone,
            StateTone::InProgress
        );
        for waiting in [
            ThreadCardState::Paused,
            ThreadCardState::InReview,
            ThreadCardState::ChangeReady,
        ] {
            assert_eq!(waiting.descriptor().tone, StateTone::Waiting);
        }
        for attention in [
            ThreadCardState::Held,
            ThreadCardState::Blocked,
            ThreadCardState::Failed,
        ] {
            assert_eq!(attention.descriptor().tone, StateTone::Attention);
        }
        assert_eq!(ThreadCardState::Done.descriptor().tone, StateTone::Done);
        for ended in [ThreadCardState::Stopped, ThreadCardState::Closed] {
            assert_eq!(ended.descriptor().tone, StateTone::Ended);
        }
    }

    #[test]
    fn public_asset_origin_accepts_https_hosts_and_rejects_local_or_http() {
        assert!(is_public_asset_origin("https://foundry.tryhamster.dev"));
        assert!(is_public_asset_origin("https://foundry.tryhamster.dev/"));
        assert!(!is_public_asset_origin("http://foundry.tryhamster.dev"));
        assert!(!is_public_asset_origin("http://localhost:8080"));
        assert!(!is_public_asset_origin("https://localhost:8443"));
        assert!(!is_public_asset_origin("https://app.localhost"));
        assert!(!is_public_asset_origin("https://127.0.0.1:8443"));
        assert!(!is_public_asset_origin("https://[::1]:8443"));
        assert!(!is_public_asset_origin(""));
        assert!(!is_public_asset_origin("not-a-url"));
    }

    #[test]
    fn slack_blocks_render_hosted_icon_and_active_vs_muted_emphasis() {
        let origin = "https://foundry.tryhamster.dev";
        let url = "https://foundry.tryhamster.dev/#thread=1";

        // Active state: Working -> bold state label + hosted icon
        let working_meta = thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            ..Default::default()
        };
        let working = ThreadCard::from_thread(
            "Qualify Docker",
            "building",
            url,
            &working_meta,
            Some(origin),
        );
        let blocks = working.slack_blocks();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "section");
        assert_eq!(
            blocks[0]["text"]["text"],
            format!("*<{url}|Qualify Docker>*")
        );
        assert_eq!(blocks[1]["type"], "context");
        let elems = blocks[1]["elements"].as_array().unwrap();
        assert_eq!(elems.len(), 2);
        assert_eq!(elems[0]["type"], "image");
        assert_eq!(
            elems[0]["image_url"],
            "https://foundry.tryhamster.dev/api/v1/chat/assets/thread-state/working.png"
        );
        assert_eq!(elems[0]["alt_text"], "Working");
        assert_eq!(elems[1]["type"], "mrkdwn");
        assert_eq!(elems[1]["text"], "*Working* · Started by Max Tuzzolino");

        // Active state with waiting_on: Paused -> bold state label + Waiting on + first name dedup
        let paused_meta = thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            waiting_on: Some("Max Tuzzolino".into()),
            change: Some("question".into()),
            ..Default::default()
        };
        let paused = ThreadCard::from_thread(
            "Qualify Docker",
            "building",
            url,
            &paused_meta,
            Some(origin),
        );
        let paused_elems = paused.slack_blocks()[1]["elements"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            paused_elems[0]["image_url"],
            "https://foundry.tryhamster.dev/api/v1/chat/assets/thread-state/paused.png"
        );
        assert_eq!(
            paused_elems[1]["text"],
            "*Paused* · Waiting on Max Tuzzolino · Started by Max"
        );

        // Active state: In review
        let review_meta = thread_list::ParentMeta {
            starter: Some("Edwin Chow".into()),
            change: Some("submitted".into()),
            ..Default::default()
        };
        let review = ThreadCard::from_thread(
            "Emit change events",
            "review",
            url,
            &review_meta,
            Some(origin),
        );
        let review_elems = review.slack_blocks()[1]["elements"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            review_elems[0]["image_url"],
            "https://foundry.tryhamster.dev/api/v1/chat/assets/thread-state/in-review.png"
        );
        assert_eq!(
            review_elems[1]["text"],
            "*In review* · Started by Edwin Chow"
        );

        // Active state: Blocked
        let blocked_meta = thread_list::ParentMeta {
            starter: Some("Edwin Chow".into()),
            state: Some("blocked".into()),
            ..Default::default()
        };
        let blocked =
            ThreadCard::from_thread("Fix OAuth", "building", url, &blocked_meta, Some(origin));
        let blocked_elems = blocked.slack_blocks()[1]["elements"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            blocked_elems[0]["image_url"],
            "https://foundry.tryhamster.dev/api/v1/chat/assets/thread-state/blocked.png"
        );
        assert_eq!(
            blocked_elems[1]["text"],
            "*Blocked* · Started by Edwin Chow"
        );

        // Terminal state: Done -> unbolded/muted state label + green check icon
        let done = ThreadCard::from_thread(
            "Emit change events",
            "released",
            url,
            &working_meta,
            Some(origin),
        );
        let done_elems = done.slack_blocks()[1]["elements"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            done_elems[0]["image_url"],
            "https://foundry.tryhamster.dev/api/v1/chat/assets/thread-state/done.png"
        );
        assert_eq!(done_elems[1]["text"], "Done · Started by Max Tuzzolino");

        // Terminal state: Closed -> unbolded/muted state label + gray closed icon
        let closed_meta = thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            closed: true,
            ..Default::default()
        };
        let closed = ThreadCard::from_thread(
            "Emit change events",
            "closed",
            url,
            &closed_meta,
            Some(origin),
        );
        let closed_elems = closed.slack_blocks()[1]["elements"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            closed_elems[0]["image_url"],
            "https://foundry.tryhamster.dev/api/v1/chat/assets/thread-state/closed.png"
        );
        assert_eq!(closed_elems[1]["text"], "Closed · Started by Max Tuzzolino");
    }

    #[test]
    fn slack_blocks_degrade_cleanly_without_public_https_origin() {
        let url = "http://localhost:8080/#thread=1";
        let meta = thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            ..Default::default()
        };

        // Missing or localhost public_origin omits the image element and uses fallback_glyph.
        for origin in [None, Some(""), Some("http://localhost:8080")] {
            let working = ThreadCard::from_thread("Qualify Docker", "building", url, &meta, origin);
            let blocks = working.slack_blocks();
            assert_eq!(blocks.len(), 2);
            let elems = blocks[1]["elements"].as_array().unwrap();
            assert_eq!(
                elems.len(),
                1,
                "must omit image element for origin {origin:?}"
            );
            assert_eq!(elems[0]["type"], "mrkdwn");
            assert_eq!(elems[0]["text"], "● *Working* · Started by Max Tuzzolino");

            let done = ThreadCard::from_thread("Qualify Docker", "released", url, &meta, origin);
            let done_elems = done.slack_blocks()[1]["elements"]
                .as_array()
                .unwrap()
                .clone();
            assert_eq!(done_elems.len(), 1);
            assert_eq!(done_elems[0]["text"], "✓ Done · Started by Max Tuzzolino");
        }
    }

    #[test]
    fn render_hash_changes_across_states_and_differs_from_legacy_mrkdwn_hash() {
        let origin = "https://foundry.tryhamster.dev";
        let url = "https://foundry.tryhamster.dev/#thread=1";
        let meta = thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            ..Default::default()
        };
        let working =
            ThreadCard::from_thread("Qualify Docker", "building", url, &meta, Some(origin));
        let done = ThreadCard::from_thread("Qualify Docker", "released", url, &meta, Some(origin));
        assert_ne!(working.render_hash(), done.render_hash());
        // Must differ from the legacy plain-text hash so existing Slack rows upgrade in place.
        assert_ne!(
            working.render_hash(),
            thread_list::body_hash(&working.slack_fallback_text())
        );
    }

    #[test]
    fn joined_change_reopens_done_card_without_overriding_closed_or_paused() {
        let done_rejoined = thread_list::ParentMeta {
            state: Some("completed".into()),
            change: Some("joined".into()),
            ..Default::default()
        };
        assert_eq!(
            ThreadCardState::resolve("discovery", &done_rejoined),
            ThreadCardState::Working
        );

        let closed = thread_list::ParentMeta {
            closed: true,
            change: Some("joined".into()),
            ..Default::default()
        };
        assert_eq!(
            ThreadCardState::resolve("closed", &closed),
            ThreadCardState::Closed
        );

        let paused = thread_list::ParentMeta {
            waiting_on: Some("Edwin Chow".into()),
            change: Some("joined".into()),
            ..Default::default()
        };
        assert_eq!(
            ThreadCardState::resolve("discovery", &paused),
            ThreadCardState::Paused
        );
    }

    #[tokio::test]
    async fn asset_route_serves_all_state_pngs_and_rejects_unknown_keys() {
        let app: Router = Router::new().route(
            "/api/v1/chat/assets/thread-state/{file}",
            get(serve_state_icon),
        );

        for state in ThreadCardState::ALL {
            let key = state.descriptor().icon_key;
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("{STATE_ICON_ROUTE_PREFIX}/{key}.png"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "failed for {key}");
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE).unwrap(),
                "image/png"
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "public, max-age=31536000, immutable"
            );
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            assert_eq!(&body[..], state.icon_png());
        }

        for bad in ["unknown.png", "working", "working.svg", "../icon.png"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("{STATE_ICON_ROUTE_PREFIX}/{bad}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NOT_FOUND,
                "expected 404 for {bad}"
            );
        }
    }

    #[test]
    fn multi_project_card_includes_project_name_and_changes_render_hash() {
        let single_meta = thread_list::ParentMeta {
            starter: Some("Edwin Chow".into()),
            ..Default::default()
        };
        let multi_meta = thread_list::ParentMeta {
            project_name: Some("Platform".into()),
            starter: Some("Edwin Chow".into()),
            ..Default::default()
        };
        let single = ThreadCard::from_thread(
            "Roll out ingress defaults",
            "discovery",
            "https://foundry.tryhamster.dev/#thread=1",
            &single_meta,
            Some("https://foundry.tryhamster.dev"),
        );
        let multi = ThreadCard::from_thread(
            "Roll out ingress defaults",
            "discovery",
            "https://foundry.tryhamster.dev/#thread=1",
            &multi_meta,
            Some("https://foundry.tryhamster.dev"),
        );
        assert_eq!(
            single.notification_text(),
            "Roll out ingress defaults — Working · Started by Edwin Chow"
        );
        assert_eq!(
            multi.notification_text(),
            "Roll out ingress defaults — Working · Platform · Started by Edwin Chow"
        );
        let blocks = multi.slack_blocks();
        assert_eq!(
            blocks[1]["elements"][1]["text"],
            "*Working* · Platform · Started by Edwin Chow"
        );
        assert_ne!(single.render_hash(), multi.render_hash());
    }
}
