//! Unified server-side card descriptor vocabulary across MCP Card View, Studio Web Chief,
//! and Slack.
//!
//! Each surface keeps its own renderer registry and native UI, while sharing one typed
//! descriptor contract (`CardKind`, `Descriptor`, `Action`), one `summary` + `link` fallback,
//! and one exhaustive parity guard test (`parity.json`) so a new card kind cannot ship on
//! one surface without an explicit native renderer or safe link fallback on the others.
//!
//! Hard invariants:
//! - Member permission (`Action::allowed`) and surface trust (`Action::needs`) are separate.
//!   A surface drops any action whose trust class it cannot prove and falls back to `link`.
//! - Execution always re-checks the acting member's grant; a descriptor is never authorization.
//! - Secrets (one-time approvals, media `data:` URLs, member-scoped media links, OAuth tokens)
//!   never ride in a descriptor; they stay in widget-only `_meta` or per-surface side channels.

pub mod chief;

use crate::system_mcp::mcp_apps;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current wire version of [`Descriptor`]. Additive fields stay within version 1.
pub const DESCRIPTOR_VERSION: u8 = 1;

/// Widget-only `_meta` keys that must never appear inside a model- or chat-visible [`Descriptor`].
pub const FORBIDDEN_META_KEYS: &[&str] = &[
    mcp_apps::CARD_META,
    mcp_apps::MEDIA_META,
    mcp_apps::approvals::APPROVAL_META,
    mcp_apps::SIGN_IN_META,
];

/// Every card kind known across MCP Card View, Studio Web Chief, and Slack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    Decisions,
    Decision,
    Thread,
    Threads,
    Guidance,
    Capture,
    Message,
    Question,
    Source,
    Change,
    Notice,
}

impl CardKind {
    /// Exhaustive list of every registered card kind, used by parity guard tests.
    pub const ALL: [CardKind; 11] = [
        CardKind::Decisions,
        CardKind::Decision,
        CardKind::Thread,
        CardKind::Threads,
        CardKind::Guidance,
        CardKind::Capture,
        CardKind::Message,
        CardKind::Question,
        CardKind::Source,
        CardKind::Change,
        CardKind::Notice,
    ];

    /// Canonical wire name of this card kind.
    pub const fn name(self) -> &'static str {
        match self {
            CardKind::Decisions => "decisions",
            CardKind::Decision => "decision",
            CardKind::Thread => "thread",
            CardKind::Threads => "threads",
            CardKind::Guidance => "guidance",
            CardKind::Capture => "capture",
            CardKind::Message => "message",
            CardKind::Question => "question",
            CardKind::Source => "source",
            CardKind::Change => "change",
            CardKind::Notice => "notice",
        }
    }

    /// Parses a wire card kind name, including compatibility aliases (`"github"` -> [`CardKind::Source`]).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "decisions" => Some(CardKind::Decisions),
            "decision" => Some(CardKind::Decision),
            "thread" => Some(CardKind::Thread),
            "threads" => Some(CardKind::Threads),
            "guidance" => Some(CardKind::Guidance),
            "capture" => Some(CardKind::Capture),
            "message" => Some(CardKind::Message),
            "question" => Some(CardKind::Question),
            "source" | "github" => Some(CardKind::Source),
            "change" => Some(CardKind::Change),
            "notice" | "incident" => Some(CardKind::Notice),
            _ => None,
        }
    }

    /// Maps an existing Slack DM prompt kind (`chat::prompts`) onto the unified [`CardKind`].
    pub fn from_prompt_kind(raw: &str) -> Option<Self> {
        match raw.trim() {
            "discovery_input" | "thread_question" => Some(CardKind::Question),
            "proposal" | "decision" | "review" => Some(CardKind::Decision),
            "message" => Some(CardKind::Message),
            "comment_mention" => Some(CardKind::Thread),
            "approval" => Some(CardKind::Change),
            "notice" | "summary" => Some(CardKind::Notice),
            other => Self::parse(other),
        }
    }
}

impl From<mcp_apps::Kind> for CardKind {
    fn from(kind: mcp_apps::Kind) -> Self {
        match kind {
            mcp_apps::Kind::Decisions => CardKind::Decisions,
            mcp_apps::Kind::Decision => CardKind::Decision,
            mcp_apps::Kind::Capture => CardKind::Capture,
            mcp_apps::Kind::Thread => CardKind::Thread,
            mcp_apps::Kind::Threads => CardKind::Threads,
            mcp_apps::Kind::Guidance => CardKind::Guidance,
            mcp_apps::Kind::Message => CardKind::Message,
            mcp_apps::Kind::Source => CardKind::Source,
            mcp_apps::Kind::Question => CardKind::Question,
            mcp_apps::Kind::Incident => CardKind::Notice,
        }
    }
}

/// Explicit reason why a surface should draw a card instead of answering in words alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawReason {
    /// The person must act (decide, approve, answer, connect an account, acknowledge).
    Act,
    /// The person asked to open one named thing whose live state matters more than a summary.
    Open,
    /// A live status edited in place (delivery status, capture progress).
    Live,
}

/// Trust class a surface must prove before rendering an interactive action button.
/// Ordered from lowest (`Read`) to highest (`Merge`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustNeed {
    Read,
    Answer,
    Decide,
    Merge,
}

/// Visual emphasis for an action control.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStyle {
    Primary,
    Secondary,
    Danger,
}

/// Optional status pill on a card descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardStatus {
    pub label: String,
    pub tone: String,
}

/// Direct link fallback carried by every card descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardLink {
    pub url: String,
    pub label: String,
}

impl CardLink {
    /// Returns `true` when the link has a non-empty label and a valid `http://` or `https://` URL
    /// with a non-empty host and no control characters, whitespace, or Slack/Markdown link delimiters.
    pub fn is_safe_http(&self) -> bool {
        let label = self.label.trim();
        let url = self.url.trim();
        if label.is_empty() || url.is_empty() {
            return false;
        }
        if url.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, '<' | '>' | '|' | '(' | ')')
        }) {
            return false;
        }
        let Ok(parsed) = url::Url::parse(url) else {
            return false;
        };
        matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some_and(|host| !host.is_empty())
    }
}

/// One action offered by a card. Execution always re-checks the member's grant on the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Action {
    pub id: String,
    pub label: String,
    pub style: ActionStyle,
    pub operation: String,
    #[serde(default)]
    pub arguments: Value,
    /// Surface trust level required to render this action interactively.
    pub needs: TrustNeed,
    /// Whether the acting member currently has permission to execute this operation.
    pub allowed: bool,
}

/// Unified server-side card descriptor shared across MCP Card View, Studio Web Chief, and Slack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    pub kind: CardKind,
    pub v: u8,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<CardStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw: Option<DrawReason>,
    pub link: CardLink,
    pub summary: String,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
}

impl Descriptor {
    /// Builds a v1 descriptor with required fallback fields (`summary` and `link`).
    pub fn v1(
        kind: CardKind,
        title: impl Into<String>,
        summary: impl Into<String>,
        link: CardLink,
    ) -> Self {
        Self {
            kind,
            v: DESCRIPTOR_VERSION,
            title: title.into(),
            status: None,
            draw: None,
            link,
            summary: summary.into(),
            data: Value::Object(Default::default()),
            actions: Vec::new(),
        }
    }

    pub fn with_draw(mut self, draw: DrawReason) -> Self {
        self.draw = Some(draw);
        self
    }

    pub fn with_status(mut self, label: impl Into<String>, tone: impl Into<String>) -> Self {
        self.status = Some(CardStatus {
            label: label.into(),
            tone: tone.into(),
        });
        self
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }

    pub fn with_actions(mut self, actions: Vec<Action>) -> Self {
        self.actions = actions;
        self
    }

    /// Returns the actions this surface may draw: both member permission (`allowed`) and
    /// surface trust (`surface_trust >= action.needs`) must hold.
    pub fn actions_for_surface(&self, surface_trust: TrustNeed) -> Vec<&Action> {
        self.actions
            .iter()
            .filter(|action| action.allowed && surface_trust >= action.needs)
            .collect()
    }

    /// Returns the safe HTTP link fallback when both label and URL are valid.
    pub fn safe_link(&self) -> Option<&CardLink> {
        self.link.is_safe_http().then_some(&self.link)
    }

    /// Extracts a safe fallback `(label, url)` from an untyped JSON `card` payload when it
    /// carries `link: { label, url }`.
    pub fn fallback_link_from_json(card: &Value) -> Option<CardLink> {
        let link = card.get("link")?;
        let url = link.get("url")?.as_str()?.trim();
        let label = link
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Open in Hamster");
        let parsed = CardLink {
            url: url.to_owned(),
            label: label.to_owned(),
        };
        parsed.is_safe_http().then_some(parsed)
    }
}

/// How a surface renders a given [`CardKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceMode {
    /// Dedicated interactive widget or native card on this surface.
    Native,
    /// Safe summary + direct link fallback on this surface.
    LinkOnly,
}

/// Checked-in parity matrix (`apps/studio/server/src/cards/parity.json`).
pub const PARITY_JSON: &str = include_str!("parity.json");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, HashSet};

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ParityTable {
        version: u8,
        kinds: BTreeMap<String, ParityRow>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ParityRow {
        mcp_card_view: SurfaceMode,
        studio_web_chief: SurfaceMode,
        slack: SurfaceMode,
        draw: DrawReason,
        #[serde(default)]
        aliases: Vec<String>,
    }

    fn fixture_for(kind: CardKind) -> Descriptor {
        let base = "https://foundry.tryhamster.com";
        let link = |path: &str, label: &str| CardLink {
            url: format!("{base}{path}"),
            label: label.to_owned(),
        };
        match kind {
            CardKind::Decisions => Descriptor::v1(
                kind,
                "Open decisions",
                "Two proposals are waiting for a decision.",
                link("/#knowledge", "Open Knowledge in Hamster"),
            )
            .with_draw(DrawReason::Open),
            CardKind::Decision => Descriptor::v1(
                kind,
                "Unified card descriptor parity",
                "Proposal waiting for a decision.",
                link("/knowledge/doc-1", "Review decision in Hamster"),
            )
            .with_draw(DrawReason::Act)
            .with_status("Proposed", "attention")
            .with_actions(vec![Action {
                id: "accept".into(),
                label: "Accept".into(),
                style: ActionStyle::Primary,
                operation: "knowledge.decide".into(),
                arguments: json!({"documentId": "doc-1", "action": "accept"}),
                needs: TrustNeed::Decide,
                allowed: true,
            }]),
            CardKind::Thread => Descriptor::v1(
                kind,
                "Card parity P0",
                "Thread is in progress with one open change.",
                link("/threads/t-1", "Open thread in Hamster"),
            )
            .with_draw(DrawReason::Open),
            CardKind::Threads => Descriptor::v1(
                kind,
                "Active threads",
                "Three threads are active in this project.",
                link("/#threads", "Open Threads in Hamster"),
            )
            .with_draw(DrawReason::Open),
            CardKind::Guidance => Descriptor::v1(
                kind,
                "Project guidance",
                "Three accepted decisions apply before building.",
                link("/#knowledge", "Read guidance in Hamster"),
            )
            .with_draw(DrawReason::Open),
            CardKind::Capture => Descriptor::v1(
                kind,
                "Capturing decision",
                "Chief is drafting the decision note.",
                link("/#chief", "Open in Hamster"),
            )
            .with_draw(DrawReason::Live),
            CardKind::Message => Descriptor::v1(
                kind,
                "Message from a teammate",
                "Teammate left a note about the rollout.",
                link("/#messages", "Reply in Hamster"),
            )
            .with_draw(DrawReason::Act)
            .with_actions(vec![Action {
                id: "ack".into(),
                label: "Got it".into(),
                style: ActionStyle::Secondary,
                operation: "messages.respond".into(),
                arguments: json!({"messageId": "m-1", "acknowledge": true}),
                needs: TrustNeed::Answer,
                allowed: true,
            }]),
            CardKind::Question => Descriptor::v1(
                kind,
                "Chief has a question",
                "Choose whether to keep approvals link-only in Slack DMs.",
                link("/#chief", "Answer in Hamster"),
            )
            .with_draw(DrawReason::Act)
            .with_actions(vec![Action {
                id: "opt-1".into(),
                label: "Keep link-only".into(),
                style: ActionStyle::Primary,
                operation: "chief.update".into(),
                arguments: json!({"answer": "Keep link-only"}),
                needs: TrustNeed::Answer,
                allowed: true,
            }]),
            CardKind::Source => Descriptor::v1(
                kind,
                "Connect source repositories",
                "Connect GitHub or choose project repositories.",
                link(
                    "/#settings/projects/p-1/source",
                    "Connect GitHub in Hamster",
                ),
            )
            .with_draw(DrawReason::Act),
            CardKind::Change => Descriptor::v1(
                kind,
                "Review change",
                "Change is ready for review and approval.",
                link("/threads/t-1", "Review in Hamster"),
            )
            .with_draw(DrawReason::Act)
            .with_actions(vec![Action {
                id: "approve".into(),
                label: "Approve and merge".into(),
                style: ActionStyle::Primary,
                operation: "changes.approve".into(),
                arguments: json!({"changeId": "c-1"}),
                needs: TrustNeed::Merge,
                allowed: true,
            }]),
            CardKind::Notice => Descriptor::v1(
                kind,
                "Delivery status",
                "Delivery finished and raised a change for review.",
                link("/threads/t-1", "Open in Hamster"),
            )
            .with_draw(DrawReason::Live),
        }
    }

    fn contains_forbidden_key(value: &Value) -> Option<&'static str> {
        match value {
            Value::Object(map) => {
                for (k, v) in map {
                    if let Some(found) = FORBIDDEN_META_KEYS.iter().find(|&&bad| bad == k) {
                        return Some(found);
                    }
                    if let Some(found) = contains_forbidden_key(v) {
                        return Some(found);
                    }
                }
                None
            }
            Value::Array(items) => items.iter().find_map(contains_forbidden_key),
            _ => None,
        }
    }

    /// Exhaustive kind-coverage parity guard required by accepted decision `ac929cc7` condition 3:
    /// every registered `CardKind` must have an explicit row in `cards/parity.json`, a matching
    /// Slack rendering mode (`Native` or `LinkOnly`), a non-empty `summary` and safe `link`
    /// fallback, and zero widget-only secret `_meta` keys.
    #[test]
    fn every_card_kind_has_parity_entry_slack_mode_and_safe_fallback() {
        let table: ParityTable =
            serde_json::from_str(PARITY_JSON).expect("cards/parity.json must parse");
        assert_eq!(table.version, 1);

        let mut seen_names = HashSet::new();
        for kind in CardKind::ALL {
            let name = kind.name();
            assert!(seen_names.insert(name), "duplicate CardKind name: {name}");
            assert_eq!(CardKind::parse(name), Some(kind));

            let row = table
                .kinds
                .get(name)
                .unwrap_or_else(|| panic!("cards/parity.json is missing CardKind `{name}`"));

            // Slack must explicitly declare Native or LinkOnly in code, matching parity.json.
            let slack_mode = crate::chat::card_render::slack_mode(kind);
            assert_eq!(
                slack_mode, row.slack,
                "Slack mode mismatch for `{name}` between chat::card_render and parity.json"
            );

            // Every alias declared in parity.json must parse back to this kind.
            for alias in &row.aliases {
                assert_eq!(
                    CardKind::parse(alias),
                    Some(kind),
                    "alias `{alias}` in parity.json must parse to `{name}`"
                );
            }

            // Every kind must have a non-empty summary, safe link fallback, and no forbidden meta keys.
            let descriptor = fixture_for(kind);
            assert_eq!(descriptor.v, DESCRIPTOR_VERSION);
            assert!(
                !descriptor.title.trim().is_empty(),
                "empty title for `{name}`"
            );
            assert!(
                !descriptor.summary.trim().is_empty(),
                "empty summary for `{name}`"
            );
            assert!(
                descriptor.safe_link().is_some(),
                "unsafe or empty link fallback for `{name}`"
            );
            assert_eq!(
                descriptor.draw,
                Some(row.draw),
                "draw reason mismatch for `{name}`"
            );

            let serialized = serde_json::to_value(&descriptor).expect("descriptor serializes");
            assert_eq!(
                contains_forbidden_key(&serialized),
                None,
                "descriptor for `{name}` leaked forbidden widget-only _meta key"
            );

            // Generic Slack link fallback must work for every kind.
            let action = crate::chat::card_render::fallback_action(&descriptor)
                .unwrap_or_else(|| panic!("Slack fallback_action returned None for `{name}`"));
            assert_eq!(action.action_id, "open_link");
            assert!(!action.label.is_empty());
            assert!(action.url.starts_with("https://"));

            let blocks = crate::chat::card_render::fallback_blocks(&descriptor)
                .unwrap_or_else(|| panic!("Slack fallback_blocks returned None for `{name}`"));
            assert!(!blocks.is_empty(), "empty fallback blocks for `{name}`");
            let plain = crate::chat::card_render::fallback_text(&descriptor);
            assert!(
                plain.contains(&descriptor.summary),
                "fallback text missing summary"
            );
            assert!(
                plain.contains(&descriptor.link.url),
                "fallback text missing url"
            );

            // Sanity-check that parity.json names valid modes for all three surfaces.
            let _ = (row.mcp_card_view, row.studio_web_chief);
        }

        // Guard against stale/unknown kinds in parity.json.
        for key in table.kinds.keys() {
            assert!(
                seen_names.contains(key.as_str()),
                "cards/parity.json contains unknown kind `{key}` not in CardKind::ALL"
            );
        }
    }

    #[test]
    fn mcp_apps_kinds_map_into_unified_card_kind_and_are_native_in_mcp() {
        let table: ParityTable = serde_json::from_str(PARITY_JSON).unwrap();
        let mcp_kinds = [
            mcp_apps::Kind::Decisions,
            mcp_apps::Kind::Decision,
            mcp_apps::Kind::Capture,
            mcp_apps::Kind::Thread,
            mcp_apps::Kind::Threads,
            mcp_apps::Kind::Guidance,
            mcp_apps::Kind::Message,
            mcp_apps::Kind::Source,
            mcp_apps::Kind::Question,
            mcp_apps::Kind::Incident,
        ];
        for mcp_kind in mcp_kinds {
            let unified = CardKind::from(mcp_kind);
            assert_eq!(CardKind::parse(mcp_kind.name()), Some(unified));
            assert_eq!(
                table.kinds[unified.name()].mcp_card_view,
                SurfaceMode::Native,
                "MCP kind `{}` should be native in parity.json",
                unified.name()
            );
        }
    }

    #[test]
    fn member_permission_and_surface_trust_stay_separate() {
        let descriptor = Descriptor::v1(
            CardKind::Decision,
            "Decision",
            "Proposal waiting for a decision.",
            CardLink {
                url: "https://foundry.tryhamster.com/knowledge/doc-1".into(),
                label: "Review in Hamster".into(),
            },
        )
        .with_actions(vec![
            Action {
                id: "accept".into(),
                label: "Accept".into(),
                style: ActionStyle::Primary,
                operation: "knowledge.decide".into(),
                arguments: json!({}),
                needs: TrustNeed::Decide,
                allowed: true,
            },
            Action {
                id: "merge".into(),
                label: "Approve and merge".into(),
                style: ActionStyle::Primary,
                operation: "changes.approve".into(),
                arguments: json!({}),
                needs: TrustNeed::Merge,
                allowed: false,
            },
        ]);

        // Unpinned / read-only surface drops `Decide` even though the member is allowed.
        assert!(descriptor.actions_for_surface(TrustNeed::Read).is_empty());
        assert!(descriptor.actions_for_surface(TrustNeed::Answer).is_empty());

        // Trusted decide surface gets `accept`, still drops `merge` because `allowed == false`.
        let decide_actions = descriptor.actions_for_surface(TrustNeed::Decide);
        assert_eq!(decide_actions.len(), 1);
        assert_eq!(decide_actions[0].id, "accept");

        // Even a Merge-trusted surface drops `merge` when `allowed == false`.
        let merge_actions = descriptor.actions_for_surface(TrustNeed::Merge);
        assert_eq!(merge_actions.len(), 1);
        assert_eq!(merge_actions[0].id, "accept");
    }

    #[test]
    fn prompt_kinds_map_to_unified_card_kinds() {
        assert_eq!(
            CardKind::from_prompt_kind("discovery_input"),
            Some(CardKind::Question)
        );
        assert_eq!(
            CardKind::from_prompt_kind("thread_question"),
            Some(CardKind::Question)
        );
        assert_eq!(
            CardKind::from_prompt_kind("proposal"),
            Some(CardKind::Decision)
        );
        assert_eq!(
            CardKind::from_prompt_kind("review"),
            Some(CardKind::Decision)
        );
        assert_eq!(
            CardKind::from_prompt_kind("message"),
            Some(CardKind::Message)
        );
        assert_eq!(
            CardKind::from_prompt_kind("comment_mention"),
            Some(CardKind::Thread)
        );
        assert_eq!(
            CardKind::from_prompt_kind("approval"),
            Some(CardKind::Change)
        );
        assert_eq!(CardKind::from_prompt_kind("notice"), Some(CardKind::Notice));
        assert_eq!(CardKind::from_prompt_kind("github"), Some(CardKind::Source));
    }

    #[test]
    fn card_link_is_safe_http_rejects_malformed_control_whitespace_and_delimiter_urls() {
        let link = |url: &str| CardLink {
            url: url.to_owned(),
            label: "Open in Hamster".to_owned(),
        };
        assert!(link("https://foundry.tryhamster.com/threads/t-1").is_safe_http());
        assert!(link("http://127.0.0.1:8080/#knowledge").is_safe_http());

        for bad in [
            "",
            "https://",
            "http://",
            "javascript:alert(1)",
            "ftp://example.com/file",
            "https://foundry.tryhamster.com/a b",
            "https://foundry.tryhamster.com/a\nb",
            "https://foundry.tryhamster.com/a\rb",
            "https://foundry.tryhamster.com/a\tb",
            "https://foundry.tryhamster.com/a\0b",
            "https://foundry.tryhamster.com/a\x7fb",
            "https://foundry.tryhamster.com/<tag>",
            "https://foundry.tryhamster.com/a|b",
            "https://foundry.tryhamster.com/a(b)",
            "https://foundry.tryhamster.com/a)b",
        ] {
            assert!(
                !link(bad).is_safe_http(),
                "expected CardLink::is_safe_http to reject {bad:?}"
            );
        }
    }
}
