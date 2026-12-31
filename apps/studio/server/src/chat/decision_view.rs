//! In-Slack expanded decision/proposal reader (`views.open` / `views.update`).
//!
//! Slack has no Web API to open the native `assistant_view` split pane from a `block_actions`
//! button click, so clicking a decision/proposal card button (`open_decision`) opens a full
//! Block Kit Modal immediately inside Slack via `views.open` (and updates it in place via
//! `views.update` when a decider clicks **Accept**, **Accept & build**, or **Reject**).
//!
//! Enforces the same fail-closed audience rules as decision cards and Flexpane:
//! - Unlinked readers see only the sign-in line and a native Block Kit Link button.
//! - Unauthorized or cross-org readers see only a generic access line (never title or summary).
//! - Authorized readers see the full proposal (title, current state, summary/rationale, full
//!   choice/body with native Markdown and table blocks, versions, reviewers/deciders, and
//!   in-place **Accept** / **Accept & build** / **Reject** actions for eligible deciders).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
    knowledge_files::{self, okf::Status},
    team_work, thread_conversation,
};

use super::{
    Install,
    slack::{self, api, markdown},
    worker::{FlexpaneGrant, flexpane_grant_for_project},
};

/// Generalized `action_id` prefix for opening any knowledge document (decisions, proposals,
/// guidance, references, research, lessons, notes) in the in-Slack document modal.
/// Multi-button replies suffix `:1`, `:2`, ... so every button in a Slack message keeps a
/// unique `action_id` (Slack rejects duplicate `action_id`s with `invalid_blocks`).
pub(crate) const OPEN_DOCUMENT_ACTION_ID: &str = "open_document";
/// Whether `action_id` opens the in-Slack knowledge document modal (`open_decision`,
/// `open_document`, or `open_document:<n>`).
#[must_use]
pub(crate) fn is_open_document_action_id(action_id: &str) -> bool {
    action_id == slack::OPEN_DECISION_ACTION_ID
        || action_id.starts_with("open_decision:")
        || action_id == OPEN_DOCUMENT_ACTION_ID
        || action_id.starts_with("open_document:")
}
/// Maximum inline knowledge-document read buttons attached under a Chief answer or ambient reply.
pub(crate) const MAX_INLINE_DOC_BUTTONS: usize = 3;
/// Modal action: accept the proposal at its reviewed revision.
pub(crate) const DECISION_VIEW_ACCEPT_ACTION_ID: &str = "decision_view_accept";
/// Modal action: accept the proposal and queue cloud delivery on its contributing thread.
pub(crate) const DECISION_VIEW_ACCEPT_BUILD_ACTION_ID: &str = "decision_view_accept_build";
/// Modal action: reject the proposal at its reviewed revision.
pub(crate) const DECISION_VIEW_REJECT_ACTION_ID: &str = "decision_view_reject";

/// Slack modal title max length (`plain_text`).
const MODAL_TITLE_MAX: usize = 24;
/// Slack `header` block max length (`plain_text`).
const HEADER_MAX: usize = 150;
/// Slack modal max block count.
const MODAL_MAX_BLOCKS: usize = 100;
/// Conservative UTF-16 budget for the proposal body `markdown` blocks inside a modal, leaving
/// room for summary, versions, and reviewers `markdown` blocks well within Slack's 12,000 limit.
const BODY_MARKDOWN_MAX_UTF16: usize = 9_000;
/// Maximum historical version entries displayed in the modal.
const MAX_VERSIONS_SHOWN: usize = 5;
/// Maximum authority receipt entries displayed in the modal.
const MAX_RECEIPTS_SHOWN: usize = 5;

/// Parsed target reference carried on an `open_decision` button value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecisionRef {
    /// Explicit `(project_id, doc_id)` pair (with optional revision hint).
    ProjectDoc { project_id: Uuid, doc_id: Uuid },
    /// Bare UUID: may be a `chat_prompts.id` (proposal card prompt) or a `doc_id`.
    BareId(Uuid),
}

/// Parses an `open_decision` button value. Accepts:
/// - `<project_id>:<doc_id>`
/// - `<project_id>:<doc_id>:<revision>`
/// - `<doc_id>` or `<prompt_id>` (bare UUID)
/// - `<origin>/projects/<project_id>/knowledge/<doc_id>` (knowledge URL)
#[must_use]
pub(crate) fn parse_open_decision_value(value: &str) -> Option<DecisionRef> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(id) = Uuid::parse_str(trimmed) {
        return Some(DecisionRef::BareId(id));
    }
    if let Some(target) = parse_knowledge_url_ref(trimmed) {
        return Some(target);
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.as_slice() {
        [proj, doc] => Some(DecisionRef::ProjectDoc {
            project_id: Uuid::parse_str(proj).ok()?,
            doc_id: Uuid::parse_str(doc).ok()?,
        }),
        [proj, doc, rev] => {
            let _ = Uuid::parse_str(rev).ok()?;
            Some(DecisionRef::ProjectDoc {
                project_id: Uuid::parse_str(proj).ok()?,
                doc_id: Uuid::parse_str(doc).ok()?,
            })
        }
        _ => None,
    }
}

/// Extracts a [`DecisionRef`] from a Hamster proposal/knowledge URL:
/// - `/projects/{project}/knowledge/{doc}` -> `ProjectDoc`
/// - `/projects/{project}/knowledge?doc={doc}` -> `ProjectDoc`
/// - `/#knowledge&project={project}&doc={doc}` -> `ProjectDoc`
/// - `/#thread={thread}&doc={doc}` -> `BareId(doc)`
fn parse_knowledge_url_ref(url: &str) -> Option<DecisionRef> {
    if let Some((project_id, doc_id)) = parse_knowledge_url_ids(url) {
        return Some(DecisionRef::ProjectDoc { project_id, doc_id });
    }
    if let Some((_, fragment)) = url.split_once('#') {
        for (k, v) in url::form_urlencoded::parse(fragment.as_bytes()) {
            if k == "doc"
                && let Ok(doc_id) = Uuid::parse_str(v.trim())
            {
                return Some(DecisionRef::BareId(doc_id));
            }
        }
    }
    None
}

/// Extracts `(project_id, doc_id)` from a Hamster knowledge URL:
/// - `/projects/{project}/knowledge/{doc}`
/// - `/#knowledge&project={project}&doc={doc}`
/// - `/projects/{project}/knowledge?doc={doc}`
fn parse_knowledge_url_ids(url: &str) -> Option<(Uuid, Uuid)> {
    if let Some((_, after)) = url.split_once("/projects/")
        && let Some((proj_str, rest)) = after.split_once("/knowledge")
    {
        let project_id = Uuid::parse_str(proj_str).ok()?;
        if let Some(after_slash) = rest.strip_prefix('/') {
            let doc_str = after_slash
                .split(['?', '#', '/'])
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            return Some((project_id, Uuid::parse_str(doc_str).ok()?));
        }
        if let Some(query) = rest.strip_prefix('?') {
            for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
                if k == "doc"
                    && let Ok(doc_id) = Uuid::parse_str(v.trim())
                {
                    return Some((project_id, doc_id));
                }
            }
        }
    }
    if let Some((_, fragment)) = url.split_once('#') {
        let mut is_knowledge = false;
        let mut project = None;
        let mut doc = None;
        for (k, v) in url::form_urlencoded::parse(fragment.as_bytes()) {
            match k.as_ref() {
                "knowledge" => is_knowledge = true,
                "project" => project = Uuid::parse_str(v.trim()).ok(),
                "doc" => doc = Uuid::parse_str(v.trim()).ok(),
                _ => {}
            }
        }
        if is_knowledge && let (Some(p), Some(d)) = (project, doc) {
            return Some((p, d));
        }
    }
    None
}

/// Action taken from inside the open decision modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionModalAction {
    Accept,
    AcceptAndBuild,
    Reject,
}

impl DecisionModalAction {
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::AcceptAndBuild => "accept_build",
            Self::Reject => "reject",
        }
    }

    #[must_use]
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "accept" => Some(Self::Accept),
            "accept_build" => Some(Self::AcceptAndBuild),
            "reject" => Some(Self::Reject),
            _ => None,
        }
    }

    #[must_use]
    pub(crate) fn from_action_id(action_id: &str) -> Option<Self> {
        match action_id {
            DECISION_VIEW_ACCEPT_ACTION_ID => Some(Self::Accept),
            DECISION_VIEW_ACCEPT_BUILD_ACTION_ID => Some(Self::AcceptAndBuild),
            DECISION_VIEW_REJECT_ACTION_ID => Some(Self::Reject),
            _ => None,
        }
    }
}

/// Parses optional Slack source thread coordinates from modal `private_metadata` (`{"c","t"}`).
#[must_use]
pub(crate) fn parse_modal_source_metadata(raw: Option<&str>) -> Option<(String, String)> {
    let parsed: Value = serde_json::from_str(raw?.trim()).ok()?;
    let channel = parsed.get("c")?.as_str()?.trim();
    let thread_ts = parsed.get("t")?.as_str()?.trim();
    if channel.is_empty() || thread_ts.is_empty() {
        return None;
    }
    Some((channel.to_owned(), thread_ts.to_owned()))
}

/// Formats the concise non-quoted Slack thread follow-up posted after Accept & build starts cloud
/// delivery from the decision modal.
#[must_use]
pub(crate) fn format_thread_followup(
    sync_link: Option<&super::thread_list::SyncThreadLink>,
    studio_url: &str,
) -> String {
    let product = studio_core::PRODUCT_NAME;
    match sync_link {
        Some(sync) => format!(
            "Accepted. Cloud delivery queued on this thread. · <{}|Follow in Slack> · <{}|Open in {product}>",
            sync.permalink, sync.studio_url
        ),
        None => format!(
            "Accepted. Cloud delivery queued on this thread. · <{studio_url}|Open in {product}>"
        ),
    }
}

/// Queued `chat_events` envelope for clicking an `open_decision` button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenDecisionClick {
    pub(crate) user: String,
    pub(crate) trigger_id: String,
    pub(crate) target: DecisionRef,
    pub(crate) source_channel: Option<String>,
    pub(crate) source_thread_ts: Option<String>,
}

impl OpenDecisionClick {
    pub(crate) const KIND: &'static str = "open_decision";

    #[must_use]
    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"].as_str() != Some(Self::KIND) {
            return None;
        }
        let user = envelope["user"].as_str()?.trim();
        let trigger_id = envelope["triggerId"].as_str()?.trim();
        if user.is_empty() || trigger_id.is_empty() {
            return None;
        }
        let target = if let (Some(p), Some(d)) = (
            envelope["projectId"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok()),
            envelope["docId"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok()),
        ) {
            DecisionRef::ProjectDoc {
                project_id: p,
                doc_id: d,
            }
        } else {
            let bare = envelope["bareId"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())?;
            DecisionRef::BareId(bare)
        };
        let source_channel = envelope["sourceChannel"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let source_thread_ts = envelope["sourceThreadTs"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some(Self {
            user: user.to_owned(),
            trigger_id: trigger_id.to_owned(),
            target,
            source_channel,
            source_thread_ts,
        })
    }

    #[must_use]
    pub(crate) fn to_envelope(
        user: &str,
        trigger_id: &str,
        target: &DecisionRef,
        team: &str,
        source: Option<(&str, &str)>,
    ) -> Value {
        let mut obj = json!({
            "kind": Self::KIND,
            "user": user,
            "triggerId": trigger_id,
            "team": team,
        });
        match target {
            DecisionRef::ProjectDoc { project_id, doc_id } => {
                obj["projectId"] = json!(project_id);
                obj["docId"] = json!(doc_id);
            }
            DecisionRef::BareId(id) => {
                obj["bareId"] = json!(id);
            }
        }
        if let Some((channel, thread_ts)) = source {
            obj["sourceChannel"] = json!(channel);
            obj["sourceThreadTs"] = json!(thread_ts);
        }
        obj
    }
}

/// Queued `chat_events` envelope for clicking Accept / Accept & build / Reject inside the modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecisionViewActionClick {
    pub(crate) user: String,
    pub(crate) view_id: String,
    pub(crate) action: DecisionModalAction,
    pub(crate) project_id: Uuid,
    pub(crate) doc_id: Uuid,
    pub(crate) revision: Uuid,
    pub(crate) thread_id: Option<Uuid>,
    pub(crate) source_channel: Option<String>,
    pub(crate) source_thread_ts: Option<String>,
}

impl DecisionViewActionClick {
    pub(crate) const KIND: &'static str = "decision_view_action";

    #[must_use]
    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"].as_str() != Some(Self::KIND) {
            return None;
        }
        let user = envelope["user"].as_str()?.trim();
        let view_id = envelope["viewId"].as_str()?.trim();
        if user.is_empty() || view_id.is_empty() {
            return None;
        }
        let action = DecisionModalAction::parse(envelope["action"].as_str()?)?;
        let project_id = Uuid::parse_str(envelope["projectId"].as_str()?).ok()?;
        let doc_id = Uuid::parse_str(envelope["docId"].as_str()?).ok()?;
        let revision = Uuid::parse_str(envelope["revision"].as_str()?).ok()?;
        let thread_id = envelope["threadId"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok());
        let source_channel = envelope["sourceChannel"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let source_thread_ts = envelope["sourceThreadTs"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some(Self {
            user: user.to_owned(),
            view_id: view_id.to_owned(),
            action,
            project_id,
            doc_id,
            revision,
            thread_id,
            source_channel,
            source_thread_ts,
        })
    }

    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn to_envelope(
        user: &str,
        view_id: &str,
        action: DecisionModalAction,
        project_id: Uuid,
        doc_id: Uuid,
        revision: Uuid,
        thread_id: Option<Uuid>,
        team: &str,
        source: Option<(&str, &str)>,
    ) -> Value {
        let mut obj = json!({
            "kind": Self::KIND,
            "user": user,
            "viewId": view_id,
            "action": action.as_str(),
            "projectId": project_id,
            "docId": doc_id,
            "revision": revision,
            "team": team,
        });
        if let Some(tid) = thread_id {
            obj["threadId"] = json!(tid);
        }
        if let Some((channel, thread_ts)) = source {
            obj["sourceChannel"] = json!(channel);
            obj["sourceThreadTs"] = json!(thread_ts);
        }
        obj
    }
}

/// Parses a modal button value: `<project_id>:<doc_id>:<revision>` or
/// `<project_id>:<doc_id>:<revision>:<thread_id>`.
#[must_use]
pub(crate) fn parse_modal_action_value(value: &str) -> Option<(Uuid, Uuid, Uuid, Option<Uuid>)> {
    let parts: Vec<&str> = value.trim().split(':').collect();
    match parts.as_slice() {
        [p, d, r] => Some((
            Uuid::parse_str(p).ok()?,
            Uuid::parse_str(d).ok()?,
            Uuid::parse_str(r).ok()?,
            None,
        )),
        [p, d, r, t] => Some((
            Uuid::parse_str(p).ok()?,
            Uuid::parse_str(d).ok()?,
            Uuid::parse_str(r).ok()?,
            Some(Uuid::parse_str(t).ok()?),
        )),
        _ => None,
    }
}

/// Extracts up to [`MAX_INLINE_DOC_BUTTONS`] unique Hamster knowledge document links from
/// Markdown (`[Title](url)`) or Slack mrkdwn (`<url|Title>`) text outside fenced code blocks,
/// returning `(label, target)` pairs so replies can attach in-Slack "Read: …" buttons.
#[must_use]
pub(crate) fn extract_knowledge_links(text: &str) -> Vec<(String, DecisionRef)> {
    let mut found: Vec<(String, DecisionRef)> = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut rest = line;
        while !rest.is_empty() && found.len() < MAX_INLINE_DOC_BUTTONS {
            // Skip inline code spans (`...`).
            if let Some(bt) = rest.find('`')
                && rest[..bt].find('[').is_none()
                && rest[..bt].find('<').is_none()
            {
                let after = &rest[bt + 1..];
                if let Some(close) = after.find('`') {
                    rest = &after[close + 1..];
                    continue;
                }
                break;
            }
            let md_pos = rest.find('[');
            let slack_pos = rest.find('<');
            if let Some(open) = md_pos
                && slack_pos.is_none_or(|s| open < s)
            {
                let tail = &rest[open + 1..];
                if let Some(mid) = tail.find("](")
                    && !tail[..mid].contains(['[', ']'])
                    && let Some(close) = tail[mid + 2..].find(')')
                {
                    let label = tail[..mid].trim();
                    let url = tail[mid + 2..mid + 2 + close].trim();
                    push_unique_doc_link(&mut found, label, url);
                    rest = &tail[mid + 2 + close + 1..];
                    continue;
                }
                rest = tail;
            } else if let Some(open) = slack_pos {
                let tail = &rest[open + 1..];
                if let Some(close) = tail.find('>') {
                    let inner = &tail[..close];
                    let (url, label) = match inner.split_once('|') {
                        Some((u, l)) => (u.trim(), l.trim()),
                        None => (inner.trim(), ""),
                    };
                    if url.starts_with("https://") || url.starts_with("http://") {
                        push_unique_doc_link(&mut found, label, url);
                    }
                    rest = &tail[close + 1..];
                    continue;
                }
                rest = tail;
            } else {
                break;
            }
        }
    }
    found
}

fn push_unique_doc_link(found: &mut Vec<(String, DecisionRef)>, raw_label: &str, url: &str) {
    if found.len() >= MAX_INLINE_DOC_BUTTONS {
        return;
    }
    let Some(target) = parse_open_decision_value(url) else {
        return;
    };
    if found.iter().any(|(_, existing)| existing == &target) {
        return;
    }
    let clean_label = raw_label
        .trim()
        .trim_matches('`')
        .trim_matches('*')
        .trim_matches('_')
        .trim();
    let label = if clean_label.is_empty()
        || clean_label.starts_with("http://")
        || clean_label.starts_with("https://")
    {
        "Read document".to_owned()
    } else {
        slack::cut(&format!("Read: {clean_label}"), 75)
    };
    found.push((label, target));
}

/// Serializes a [`DecisionRef`] into a Slack button `value` string.
#[must_use]
pub(crate) fn encode_target_value(target: &DecisionRef) -> String {
    match target {
        DecisionRef::ProjectDoc { project_id, doc_id } => format!("{project_id}:{doc_id}"),
        DecisionRef::BareId(id) => id.to_string(),
    }
}

/// Builds a Slack Block Kit button that opens any knowledge document inside Slack.
#[must_use]
pub(crate) fn read_document_button(target: &DecisionRef, label: &str, action_id: &str) -> Value {
    let text = slack::cut(label.trim(), 75);
    json!({
        "type": "button",
        "action_id": action_id,
        "text": {
            "type": "plain_text",
            "text": if text.is_empty() { "Read document".to_owned() } else { text },
        },
        "value": encode_target_value(target),
    })
}

/// Rendered knowledge document data for the Slack Block Kit modal (decisions, proposals,
/// guidance, references, research, lessons, notes — pure data -> view).
#[derive(Debug, Clone)]
pub(crate) struct DecisionModalData {
    pub(crate) project_id: Uuid,
    pub(crate) doc_id: Uuid,
    pub(crate) revision: Uuid,
    pub(crate) project_name: String,
    pub(crate) title: String,
    pub(crate) kind_label: String,
    pub(crate) state_label: String,
    pub(crate) is_proposed: bool,
    pub(crate) is_revision: bool,
    pub(crate) applies_to: Vec<String>,
    pub(crate) summary: Option<String>,
    pub(crate) body: String,
    pub(crate) versions: Vec<String>,
    pub(crate) reviewers: Vec<String>,
    pub(crate) receipts: Vec<String>,
    pub(crate) can_approve: bool,
    pub(crate) link_warning: Option<String>,
    pub(crate) build_thread: Option<(Uuid, String)>,
    pub(crate) canonical_url: String,
    pub(crate) status_note: Option<String>,
    pub(crate) sync_link: Option<super::thread_list::SyncThreadLink>,
    pub(crate) source_channel: Option<String>,
    pub(crate) source_thread_ts: Option<String>,
}

/// Minimal fail-closed modal shown when the Slack reader is not linked to Hamster.
/// Leaks zero document title, summary, or project information.
#[must_use]
pub(crate) fn render_unlinked_modal(link_url: Option<&str>) -> Value {
    let product = studio_core::product_name!();
    let mut blocks = vec![json!({
        "type": "section",
        "text": {
            "type": "mrkdwn",
            "text": format!("Sign in and link your {product} account to read this document."),
        },
    })];
    if let Some(url) = link_url.map(str::trim).filter(|u| !u.is_empty()) {
        blocks.push(json!({
            "type": "actions",
            "elements": [{
                "type": "button",
                "action_id": "open_link",
                "style": "primary",
                "text": {"type": "plain_text", "text": format!("Link {product}")},
                "url": url,
            }],
        }));
    }
    json!({
        "type": "modal",
        "title": {"type": "plain_text", "text": "Sign in"},
        "close": {"type": "plain_text", "text": "Close"},
        "blocks": blocks,
    })
}

/// Minimal fail-closed modal shown when the Slack reader lacks permission or the document does
/// not belong to this install's organization. Leaks zero document metadata.
#[must_use]
pub(crate) fn render_unauthorized_modal() -> Value {
    let product = studio_core::product_name!();
    json!({
        "type": "modal",
        "title": {"type": "plain_text", "text": "Document"},
        "close": {"type": "plain_text", "text": "Close"},
        "blocks": [{
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": format!("Sign in to {product} or ask an admin for access to read this document."),
            },
        }],
    })
}

/// Renders any knowledge document (decision, proposal, guidance, reference, research, lesson,
/// note) as a Slack Block Kit modal. Never emits quote indents (`>` or `rich_text_quote`),
/// respects Slack's 24-char title, 100-block, and 12,000 UTF-16 markdown limits, shows decide
/// buttons only where the reader can decide, and keeps "Open in Hamster" as a small secondary
/// link in the footer context line.
#[must_use]
pub(crate) fn render_decision_modal(data: &DecisionModalData) -> Value {
    let product = studio_core::product_name!();
    let modal_title = if data.is_proposed {
        "Proposal"
    } else if !data.kind_label.trim().is_empty() {
        data.kind_label.trim()
    } else {
        "Document"
    };
    let modal_title = slack::cut(modal_title, MODAL_TITLE_MAX);

    let mut blocks: Vec<Value> = Vec::new();

    // 1. Full document title in a header block.
    let header_title = slack::cut(data.title.trim(), HEADER_MAX);
    if !header_title.is_empty() {
        blocks.push(json!({
            "type": "header",
            "text": {"type": "plain_text", "text": header_title},
        }));
    }

    // 2. Current state, project, and thread cue in a compact context row.
    let mut meta_parts = vec![format!("*{}*", slack::escaped(&data.state_label))];
    if !data.kind_label.is_empty()
        && !data
            .state_label
            .eq_ignore_ascii_case(data.kind_label.as_str())
    {
        meta_parts.push(slack::escaped(&data.kind_label));
    }
    if !data.project_name.trim().is_empty() {
        meta_parts.push(slack::escaped(data.project_name.trim()));
    }
    if let Some((_, thread_title)) = &data.build_thread {
        let clean_title = slack::cut(thread_title.trim(), 80);
        if !clean_title.is_empty() {
            meta_parts.push(format!("Thread: {}", slack::escaped(&clean_title)));
        }
    }
    blocks.push(json!({
        "type": "context",
        "elements": [{"type": "mrkdwn", "text": meta_parts.join(" · ")}],
    }));

    // 2b. Optional `applies_to` scope cue (useful for guidance, lessons, references, and scopes).
    if !data.applies_to.is_empty() {
        let scopes = data
            .applies_to
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .take(6)
            .map(slack::escaped)
            .collect::<Vec<_>>();
        if !scopes.is_empty() {
            blocks.push(json!({
                "type": "context",
                "elements": [{"type": "mrkdwn", "text": format!("Applies to: {}", scopes.join(", "))}],
            }));
        }
    }

    // 3. Optional status / settlement note (e.g. after Accept or Accept & build).
    if let Some(note) = data
        .status_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let clean = markdown::strip_quote_indents(note);
        blocks.push(json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": format!("*Status:* {}", slack::escaped(&clean))},
        }));
    }
    if let Some(sync) = &data.sync_link {
        let mut links = Vec::new();
        if !sync.permalink.trim().is_empty() {
            links.push(format!("<{}|Follow in Slack>", sync.permalink));
        }
        if !sync.studio_url.trim().is_empty() {
            links.push(format!("<{}|Open in {product}>", sync.studio_url));
        }
        if !links.is_empty() {
            blocks.push(json!({
                "type": "context",
                "elements": [{
                    "type": "mrkdwn",
                    "text": links.join(" · "),
                }],
            }));
        }
    }

    // 4. Summary / rationale section (when present).
    let mut used_md_utf16 = 0usize;
    if let Some(summary) = data
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let clean = markdown::strip_quote_indents(summary);
        let md = format!("**Summary**\n{clean}");
        let len = adam_channel_slack::limits::js_length(&md);
        if len <= 1_500 {
            used_md_utf16 += len;
            blocks.push(json!({"type": "markdown", "text": md}));
        } else {
            let cut = markdown::truncate_markdown_utf16(&md, 1_500);
            used_md_utf16 += adam_channel_slack::limits::js_length(&cut);
            blocks.push(json!({"type": "markdown", "text": cut}));
        }
    }

    // 5. Full choice / proposal body rendered with native `markdown` and `table` blocks.
    let body_trimmed = markdown::strip_quote_indents(data.body.trim());
    let mut body_truncated = false;
    if !body_trimmed.is_empty() {
        blocks.push(json!({"type": "divider"}));
        let budget = BODY_MARKDOWN_MAX_UTF16
            .min(api::MARKDOWN_TEXT_MAX.saturating_sub(used_md_utf16 + 2_000));
        let body_blocks = if let Some(rendered) =
            markdown::render_native_markdown_and_table_blocks(&body_trimmed, budget)
        {
            rendered
        } else {
            body_truncated = true;
            let truncated = markdown::truncate_markdown_utf16(&body_trimmed, budget);
            markdown::render_native_markdown_and_table_blocks(&truncated, budget).unwrap_or_else(
                || {
                    vec![json!({
                        "type": "section",
                        "text": {"type": "mrkdwn", "text": api::bounded_section(&markdown::gfm_to_slack_mrkdwn(&truncated))},
                    })]
                },
            )
        };
        for block in body_blocks {
            if block["type"] == "markdown"
                && let Some(text) = block["text"].as_str()
            {
                used_md_utf16 += adam_channel_slack::limits::js_length(text);
            }
            blocks.push(block);
        }
        if body_truncated {
            blocks.push(json!({
                "type": "context",
                "elements": [{
                    "type": "mrkdwn",
                    "text": format!("Truncated to fit Slack. <{}|Read full text in {product}>", data.canonical_url),
                }],
            }));
        }
    }

    // 6. Reviewers / deciders and decision receipts (plain text, zero quote indents).
    let mut details_sections: Vec<String> = Vec::new();
    if !data.reviewers.is_empty() {
        let names = data
            .reviewers
            .iter()
            .map(|n| slack::escaped(n))
            .collect::<Vec<_>>()
            .join(", ");
        details_sections.push(format!("*Reviewers:* {names}"));
    }
    if !data.receipts.is_empty() {
        let mut lines = vec!["*Decision history*".to_owned()];
        for receipt in data.receipts.iter().take(MAX_RECEIPTS_SHOWN) {
            lines.push(format!("• {}", markdown::strip_quote_indents(receipt)));
        }
        details_sections.push(lines.join("\n"));
    }
    if !data.versions.is_empty() {
        let mut lines = vec!["*Versions*".to_owned()];
        for version in data.versions.iter().take(MAX_VERSIONS_SHOWN) {
            lines.push(format!("• {}", markdown::strip_quote_indents(version)));
        }
        details_sections.push(lines.join("\n"));
    }
    if !details_sections.is_empty() {
        blocks.push(json!({"type": "divider"}));
        for section_text in details_sections {
            blocks.push(json!({
                "type": "section",
                "text": {"type": "mrkdwn", "text": api::bounded_section(&section_text)},
            }));
        }
    }

    if let Some(warning) = &data.link_warning {
        blocks.push(json!({
            "type": "context",
            "elements": [{"type": "plain_text", "text": warning}],
        }));
    }

    // 7. Interactive decision buttons for eligible deciders on pending proposals.
    if data.can_approve && !data.is_revision && !body_truncated && data.revision != Uuid::nil() {
        let mut elements = Vec::new();
        let base_value = format!("{}:{}:{}", data.project_id, data.doc_id, data.revision);
        if let Some((thread_id, _)) = &data.build_thread {
            elements.push(json!({
                "type": "button",
                "action_id": DECISION_VIEW_ACCEPT_BUILD_ACTION_ID,
                "style": "primary",
                "text": {"type": "plain_text", "text": "Accept & build"},
                "value": format!("{base_value}:{thread_id}"),
            }));
            elements.push(json!({
                "type": "button",
                "action_id": DECISION_VIEW_ACCEPT_ACTION_ID,
                "text": {"type": "plain_text", "text": "Accept"},
                "value": base_value,
            }));
        } else {
            elements.push(json!({
                "type": "button",
                "action_id": DECISION_VIEW_ACCEPT_ACTION_ID,
                "style": "primary",
                "text": {"type": "plain_text", "text": "Accept"},
                "value": base_value,
            }));
        }
        elements.push(json!({
            "type": "button",
            "action_id": DECISION_VIEW_REJECT_ACTION_ID,
            "style": "danger",
            "text": {"type": "plain_text", "text": "Reject"},
            "value": format!("{}:{}:{}", data.project_id, data.doc_id, data.revision),
        }));
        blocks.push(json!({"type": "divider"}));
        blocks.push(json!({"type": "actions", "elements": elements}));
    } else if data.is_proposed && data.is_revision && data.can_approve {
        blocks.push(json!({
            "type": "context",
            "elements": [{
                "type": "mrkdwn",
                "text": format!(
                    "This proposal revises an accepted document. <{}|Review the diff in {product}>",
                    data.canonical_url
                ),
            }],
        }));
    }

    // 8. Small secondary link footer (never a primary button).
    let _ = used_md_utf16;
    if !data.canonical_url.trim().is_empty() {
        blocks.push(json!({
            "type": "context",
            "elements": [{
                "type": "mrkdwn",
                "text": format!("<{}|Open in {product}>", data.canonical_url),
            }],
        }));
    }

    if blocks.len() > MODAL_MAX_BLOCKS {
        let footer = blocks.pop();
        blocks.truncate(MODAL_MAX_BLOCKS - usize::from(footer.is_some()));
        if let Some(f) = footer {
            blocks.push(f);
        }
    }

    let mut modal = json!({
        "type": "modal",
        "title": {"type": "plain_text", "text": modal_title},
        "close": {"type": "plain_text", "text": "Close"},
        "blocks": blocks,
    });
    if let (Some(channel), Some(thread_ts)) = (
        data.source_channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        data.source_thread_ts
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        modal["private_metadata"] = json!(json!({"c": channel, "t": thread_ts}).to_string());
    }
    modal
}

/// Time budget to resolve the full decision modal before exchanging `trigger_id` with a
/// placeholder `"Loading proposal…"` modal and swapping in the loaded view via `views.update`.
const OPEN_FAST_PATH_BUDGET: std::time::Duration = std::time::Duration::from_millis(120);

fn render_loading_modal() -> Value {
    json!({
        "type": "modal",
        "title": {"type": "plain_text", "text": "Proposal"},
        "close": {"type": "plain_text", "text": "Close"},
        "blocks": [{
            "type": "section",
            "text": {"type": "mrkdwn", "text": "Loading proposal…"},
        }],
    })
}

fn render_unavailable_modal() -> Value {
    json!({
        "type": "modal",
        "title": {"type": "plain_text", "text": "Proposal"},
        "close": {"type": "plain_text", "text": "Close"},
        "blocks": [{
            "type": "section",
            "text": {"type": "mrkdwn", "text": "Could not load this proposal right now. Try again in a moment."},
        }],
    })
}

/// Dispatches an `open_decision` button click immediately from ingress without queuing through
/// `chat_events`, so Slack's 3-second `trigger_id` window is never spent waiting on a busy queue.
pub(crate) fn dispatch_open(state: &AppState, install_id: Uuid, click: OpenDecisionClick) {
    let state = state.clone();
    tokio::spawn(async move {
        let install = match super::install(&state, install_id).await {
            Ok(Some(install)) => install,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%install_id, %error, "decision modal install load failed");
                return;
            }
        };
        if let Err(error) = handle_open(&state, &install, click).await {
            tracing::warn!(%install_id, %error, "decision modal was not displayed");
        }
    });
}

async fn resolve_open_view(
    state: &AppState,
    install: &Install,
    click: &OpenDecisionClick,
) -> AppResult<Option<Value>> {
    let Some(install_org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(None);
    };

    // Unlinked readers always get the sign-in line + native Link button before we reveal whether
    // a document ID exists in this organization.
    let Some(actor_id) = super::audience::linked_actor(state, install.id, &click.user).await?
    else {
        let link_url = super::link::offer(state, install.id, &click.user, None)
            .await
            .ok()
            .flatten();
        return Ok(Some(render_unlinked_modal(link_url.as_deref())));
    };

    let Some((project_id, doc_id)) =
        resolve_target(state, install.id, install_org_id, actor_id, &click.target).await?
    else {
        return Ok(Some(render_unauthorized_modal()));
    };

    let grant = match flexpane_grant_for_project(state, install.id, &click.user, project_id).await?
    {
        FlexpaneGrant::Granted(grant) => grant,
        FlexpaneGrant::Unlinked => {
            let link_url = super::link::offer(state, install.id, &click.user, None)
                .await
                .ok()
                .flatten();
            return Ok(Some(render_unlinked_modal(link_url.as_deref())));
        }
        FlexpaneGrant::NoAccess => {
            return Ok(Some(render_unauthorized_modal()));
        }
    };

    let public_origin = super::public_origin(state);
    let view = match load_decision_modal_data(
        state,
        install_org_id,
        &grant,
        &public_origin,
        project_id,
        doc_id,
        None,
        None,
        click.source_channel.as_deref(),
        click.source_thread_ts.as_deref(),
    )
    .await?
    {
        Some(data) => render_decision_modal(&data),
        None => render_unauthorized_modal(),
    };
    Ok(Some(view))
}

/// Handles an `open_decision` button click: verifies audience rules fail-closed and opens the
/// full proposal modal inside Slack via `views.open`.
///
/// Exchanges `trigger_id` within [`OPEN_FAST_PATH_BUDGET`] (120ms): if the modal data resolves
/// locally in time it opens directly in one request; otherwise it opens a neutral
/// `"Loading proposal…"` placeholder immediately via fast-fail `views.open` and updates the
/// open modal in place via `views.update` once loading completes, eliminating the 3s
/// `expired_trigger_id` cliff.
pub(crate) async fn handle_open(
    state: &AppState,
    install: &Install,
    click: OpenDecisionClick,
) -> AppResult<bool> {
    let started = std::time::Instant::now();
    let pending = resolve_open_view(state, install, &click);
    tokio::pin!(pending);
    let ready = tokio::time::timeout(OPEN_FAST_PATH_BUDGET, &mut pending)
        .await
        .ok();
    match ready {
        Some(Ok(Some(view))) => {
            let opened = api::views_open(&install.token, &click.trigger_id, view).await?;
            tracing::info!(
                install = %install.id,
                deferred = false,
                elapsed_ms = started.elapsed().as_millis(),
                "Slack decision modal opened"
            );
            Ok(opened)
        }
        Some(Ok(None)) => Ok(false),
        Some(Err(error)) => Err(error),
        None => {
            let Some(opened) =
                api::views_open_response(&install.token, &click.trigger_id, render_loading_modal())
                    .await?
            else {
                return Ok(false);
            };
            tracing::info!(
                install = %install.id,
                deferred = true,
                elapsed_ms = started.elapsed().as_millis(),
                "Slack decision modal placeholder opened"
            );
            let Some(view_id) = opened["view"]["id"].as_str().filter(|s| !s.is_empty()) else {
                return Ok(false);
            };
            let hash = opened["view"]["hash"].as_str().filter(|s| !s.is_empty());
            let view = match pending.await {
                Ok(Some(view)) => view,
                Ok(None) => render_unauthorized_modal(),
                Err(error) => {
                    let _ = api::views_update_with_hash(
                        &install.token,
                        view_id,
                        hash,
                        render_unavailable_modal(),
                    )
                    .await;
                    return Err(error);
                }
            };
            let updated = api::views_update_with_hash(&install.token, view_id, hash, view).await?;
            tracing::info!(
                install = %install.id,
                elapsed_ms = started.elapsed().as_millis(),
                "Slack decision modal ready"
            );
            Ok(updated)
        }
    }
}

/// Handles an in-modal Accept / Accept & build / Reject click, updating the open modal in place
/// via `views.update`.
pub(crate) async fn handle_action(
    state: &AppState,
    install: &Install,
    click: DecisionViewActionClick,
    event_id: &str,
) -> AppResult<bool> {
    let Some(install_org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(false);
    };

    let project_org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(click.project_id)
        .fetch_optional(&state.pool)
        .await?;
    if project_org != Some(install_org_id) {
        let _ =
            api::views_update(&install.token, &click.view_id, render_unauthorized_modal()).await;
        return Ok(true);
    }

    let grant = match flexpane_grant_for_project(state, install.id, &click.user, click.project_id)
        .await?
    {
        FlexpaneGrant::Granted(grant) => grant,
        FlexpaneGrant::Unlinked => {
            let link_url = super::link::offer(state, install.id, &click.user, None)
                .await
                .ok()
                .flatten();
            let _ = api::views_update(
                &install.token,
                &click.view_id,
                render_unlinked_modal(link_url.as_deref()),
            )
            .await;
            return Ok(true);
        }
        FlexpaneGrant::NoAccess => {
            let _ = api::views_update(&install.token, &click.view_id, render_unauthorized_modal())
                .await;
            return Ok(true);
        }
    };

    let public_origin = super::public_origin(state);

    // Re-check pending-revision guard (`REVISES`): never blindly approve a diff from Slack.
    if let Ok(graph) = knowledge_files::current_graph(state, grant.actor_id, click.project_id).await
        && graph
            .outgoing(click.doc_id)
            .any(|edge| edge.rel == knowledge_files::okf::REVISES)
    {
        let note = format!(
            "This proposal revises an accepted document. Open it in {} to review the diff and decide.",
            studio_core::product_name!()
        );
        refresh_modal_best_effort(
            state,
            install,
            install_org_id,
            &grant,
            &public_origin,
            &click,
            Some(&note),
            None,
        )
        .await;
        return Ok(true);
    }

    // For Accept & build, validate the contributing thread and build permissions before deciding.
    let build_target = if click.action == DecisionModalAction::AcceptAndBuild {
        match verify_build_target(state, &grant, click.doc_id, click.thread_id).await {
            Ok(target) => Some(target),
            Err(note) => {
                refresh_modal_best_effort(
                    state,
                    install,
                    install_org_id,
                    &grant,
                    &public_origin,
                    &click,
                    Some(&note),
                    None,
                )
                .await;
                return Ok(true);
            }
        }
    } else {
        None
    };

    let decision_verb = match click.action {
        DecisionModalAction::Accept | DecisionModalAction::AcceptAndBuild => "accept",
        DecisionModalAction::Reject => "reject",
    };
    let operation = format!("chat:decision_view:{event_id}");
    match super::prompts::decide_proposal(
        state,
        &grant,
        click.doc_id,
        click.revision,
        decision_verb,
        String::new(),
        &operation,
    )
    .await
    {
        Ok(result) => {
            super::unfurl::mark_dirty(&state.pool, "knowledge", click.doc_id).await;
            let mut started_thread: Option<Uuid> = None;
            let status_note = if let Some((thread_id, thread_title)) = build_target {
                let replayed = result["replayed"] == true || result["unchanged"] == true;
                if replayed {
                    Some("Already accepted.".to_owned())
                } else {
                    let result_rev = result["revision"]
                        .as_str()
                        .and_then(|s| Uuid::parse_str(s).ok())
                        .unwrap_or(click.revision);
                    let (note, started) = start_cloud_build_after_accept(
                        state,
                        &grant,
                        thread_id,
                        &thread_title,
                        click.doc_id,
                        result_rev,
                    )
                    .await;
                    if started {
                        started_thread = Some(thread_id);
                    }
                    Some(note)
                }
            } else if click.action == DecisionModalAction::Accept {
                Some("Accepted.".to_owned())
            } else {
                Some("Rejected.".to_owned())
            };
            let source = click
                .source_channel
                .as_deref()
                .zip(click.source_thread_ts.as_deref());
            let mut sync_link: Option<super::thread_list::SyncThreadLink> = None;
            if let Some(thread_id) = started_thread {
                let source_external = match source {
                    Some((channel, _)) => {
                        super::audience::conversation_is_external(install, channel).await
                    }
                    None => false,
                };
                sync_link = match super::thread_list::ensure_sync_link(
                    state,
                    install,
                    thread_id,
                    source.map(|(channel, _)| channel),
                    source_external,
                )
                .await
                {
                    Ok(link) => link,
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            %thread_id,
                            "failed to resolve Slack sync thread link after decision modal build"
                        );
                        None
                    }
                };
                if let Some((channel, thread_ts)) = source
                    && !source_external
                {
                    let studio_url =
                        super::thread_list::thread_url_for_origin(&public_origin, thread_id);
                    let reply = format_thread_followup(sync_link.as_ref(), &studio_url);
                    if let Err(error) =
                        api::post_in_thread_raw_mrkdwn(&install.token, channel, thread_ts, &reply)
                            .await
                    {
                        tracing::warn!(
                            %error,
                            %thread_id,
                            channel,
                            "failed to post decision build follow-up in Slack thread"
                        );
                    }
                }
            }
            refresh_modal_best_effort(
                state,
                install,
                install_org_id,
                &grant,
                &public_origin,
                &click,
                status_note.as_deref(),
                sync_link.as_ref(),
            )
            .await;
            Ok(true)
        }
        Err(AppError::Forbidden | AppError::NotFound) => {
            let note = "You cannot decide this proposal. Ask a project admin for approve access.";
            refresh_modal_best_effort(
                state,
                install,
                install_org_id,
                &grant,
                &public_origin,
                &click,
                Some(note),
                None,
            )
            .await;
            Ok(true)
        }
        Err(AppError::Conflict(msg) | AppError::Invalid(msg)) => {
            refresh_modal_best_effort(
                state,
                install,
                install_org_id,
                &grant,
                &public_origin,
                &click,
                Some(&msg),
                None,
            )
            .await;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

async fn verify_build_target(
    state: &AppState,
    grant: &crate::agent_access::Grant,
    doc_id: Uuid,
    expected_thread: Option<Uuid>,
) -> Result<(Uuid, String), String> {
    let Some((origin_thread, title)) =
        thread_conversation::document_thread_summary(state, grant.actor_id, grant.org_id, doc_id)
            .await
            .map_err(|_| {
                "Could not verify the proposal thread. Try again in a moment.".to_owned()
            })?
    else {
        return Err("This proposal has no thread to build on. Use Accept instead.".to_owned());
    };
    if let Some(expected) = expected_thread
        && expected != origin_thread
    {
        return Err(
            "This proposal's thread changed. Reopen the proposal before building.".to_owned(),
        );
    }
    let project_rights = state
        .authz
        .permissions(
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            &["approve", "edit", "execute"],
        )
        .await
        .map_err(|_| "Could not verify build permissions. Try again in a moment.".to_owned())?;
    if !project_rights.allows("approve")
        || !project_rights.allows("edit")
        || !project_rights.allows("execute")
    {
        return Err("Cloud delivery needs permission. Ask a project admin for access.".to_owned());
    }
    let thread_rights = state
        .authz
        .permissions(
            grant.actor_id,
            grant.org_id,
            origin_thread,
            &["execute", "comment"],
        )
        .await
        .map_err(|_| "Could not verify thread permissions. Try again in a moment.".to_owned())?;
    if !thread_rights.allows("execute") || !thread_rights.allows("comment") {
        return Err(
            "Cloud delivery needs thread permission. Ask a project admin for access.".to_owned(),
        );
    }
    Ok((origin_thread, title))
}

async fn start_cloud_build_after_accept(
    state: &AppState,
    grant: &crate::agent_access::Grant,
    thread_id: Uuid,
    thread_title: &str,
    doc_id: Uuid,
    revision: Uuid,
) -> (String, bool) {
    let scoped = AppState {
        authz: Arc::new(
            state
                .authz
                .within_project(grant.org_id, grant.project_id, grant.id),
        ),
        ..state.clone()
    };
    let key = format!("decision-build:{revision}");
    let brief = format!(
        "Implement the decision I just accepted on this thread. Verify the result and raise the change here. \
         Read knowledge/{doc_id} at revision {revision} and follow the accepted document if it replaced this proposal."
    );
    match team_work::start_in_thread(&scoped, grant, thread_id, &key, thread_title, &brief, None)
        .await
    {
        Ok(team_work::ThreadStart::Started) => (
            "Accepted. Cloud delivery queued on this thread.".to_owned(),
            true,
        ),
        Ok(team_work::ThreadStart::AlreadyHasWork) => (
            "Accepted. This thread already has a delivery, so no second build started.".to_owned(),
            false,
        ),
        Ok(team_work::ThreadStart::MemberLacks(_)) => (
            "Accepted. Cloud delivery needs permission; ask a project admin for access.".to_owned(),
            false,
        ),
        Err(error) => {
            tracing::warn!(%thread_id, %error, "cloud delivery after Slack modal accept not confirmed");
            (
                "Accepted. Cloud delivery could not be confirmed; check the thread before starting again."
                    .to_owned(),
                false,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn refresh_modal_best_effort(
    state: &AppState,
    install: &Install,
    install_org_id: Uuid,
    grant: &crate::agent_access::Grant,
    public_origin: &str,
    click: &DecisionViewActionClick,
    note: Option<&str>,
    sync_link: Option<&super::thread_list::SyncThreadLink>,
) {
    if let Ok(Some(data)) = load_decision_modal_data(
        state,
        install_org_id,
        grant,
        public_origin,
        click.project_id,
        click.doc_id,
        note,
        sync_link,
        click.source_channel.as_deref(),
        click.source_thread_ts.as_deref(),
    )
    .await
    {
        let view = render_decision_modal(&data);
        if let Err(error) = api::views_update(&install.token, &click.view_id, view).await {
            tracing::warn!(%error, doc = %click.doc_id, "Slack decision modal refresh failed");
        }
    }
}

/// Resolves a `DecisionRef` to `(project_id, doc_id)` strictly inside `install_org_id`.
async fn resolve_target(
    state: &AppState,
    install_id: Uuid,
    install_org_id: Uuid,
    actor_id: Uuid,
    target: &DecisionRef,
) -> AppResult<Option<(Uuid, Uuid)>> {
    match *target {
        DecisionRef::ProjectDoc { project_id, doc_id } => {
            let project_org: Option<Uuid> =
                sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
                    .bind(project_id)
                    .fetch_optional(&state.pool)
                    .await?;
            if project_org != Some(install_org_id) {
                return Ok(None);
            }
            Ok(Some((project_id, doc_id)))
        }
        DecisionRef::BareId(id) => {
            // 1. Check whether `id` is a `chat_prompts.id` for a proposal card on this install.
            if let Some(row) = sqlx::query(
                "SELECT target_id, detail FROM chat_prompts \
                 WHERE id=$1 AND install_id=$2 AND kind='proposal'",
            )
            .bind(id)
            .bind(install_id)
            .fetch_optional(&state.pool)
            .await?
            {
                let doc_id: Uuid = row.get("target_id");
                let detail: Value = row.get("detail");
                if let Some(project_id) = prompt_detail_project(&detail) {
                    let project_org: Option<Uuid> =
                        sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
                            .bind(project_id)
                            .fetch_optional(&state.pool)
                            .await?;
                    if project_org == Some(install_org_id) {
                        return Ok(Some((project_id, doc_id)));
                    }
                }
                if let Some(project_id) =
                    find_doc_project_in_org(state, install_org_id, actor_id, doc_id).await?
                {
                    return Ok(Some((project_id, doc_id)));
                }
            }
            // 2. Otherwise treat `id` as a `doc_id` and look up its project within `install_org_id`.
            if let Some(project_id) =
                find_doc_project_in_org(state, install_org_id, actor_id, id).await?
            {
                return Ok(Some((project_id, id)));
            }
            Ok(None)
        }
    }
}

fn prompt_detail_project(detail: &Value) -> Option<Uuid> {
    if let Some(id) = detail["project"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
    {
        return Some(id);
    }
    detail["link"]
        .as_str()
        .and_then(parse_knowledge_url_ids)
        .map(|(proj, _)| proj)
}

async fn find_doc_project_in_org(
    state: &AppState,
    org_id: Uuid,
    actor_id: Uuid,
    doc_id: Uuid,
) -> AppResult<Option<Uuid>> {
    if let Some(proj) = sqlx::query_scalar::<_, Uuid>(
        "SELECT kp.project_id \
         FROM knowledge_file_proposals kp \
         JOIN projects p ON p.id = kp.project_id \
         WHERE kp.file_id = $1 AND p.org_id = $2 \
         LIMIT 1",
    )
    .bind(doc_id)
    .bind(org_id)
    .fetch_optional(&state.pool)
    .await?
    {
        return Ok(Some(proj));
    }
    if let Some(proj) = sqlx::query_scalar::<_, Uuid>(
        "SELECT a.project_id \
         FROM knowledge_file_acceptances a \
         JOIN projects p ON p.id = a.project_id \
         WHERE a.file_id = $1 AND p.org_id = $2 \
         ORDER BY a.accepted_at DESC \
         LIMIT 1",
    )
    .bind(doc_id)
    .bind(org_id)
    .fetch_optional(&state.pool)
    .await?
    {
        return Ok(Some(proj));
    }
    // Check chat_prompts linking this document within this org's installs.
    let rows = sqlx::query(
        "SELECT cp.detail \
         FROM chat_prompts cp \
         JOIN chat_installs i ON i.id = cp.install_id \
         WHERE cp.target_id = $1 AND cp.kind = 'proposal' AND i.org_id = $2 \
         ORDER BY cp.created_at DESC \
         LIMIT 5",
    )
    .bind(doc_id)
    .bind(org_id)
    .fetch_all(&state.pool)
    .await?;
    for row in rows {
        let detail: Value = row.get("detail");
        if let Some(proj) = prompt_detail_project(&detail) {
            let proj_org: Option<Uuid> =
                sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
                    .bind(proj)
                    .fetch_optional(&state.pool)
                    .await?;
            if proj_org == Some(org_id) {
                return Ok(Some(proj));
            }
        }
    }
    // Fallback for non-decision knowledge documents (guidance, references, research, lessons,
    // notes) referenced by bare `doc_id`: check readable projects with published knowledge in
    // `org_id` under the viewer's own read authority.
    let project_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT p.id \
         FROM projects p \
         JOIN knowledge_file_heads h ON h.project_id = p.id \
         WHERE p.org_id = $1 AND p.archived_at IS NULL \
         ORDER BY p.created_at DESC \
         LIMIT 25",
    )
    .bind(org_id)
    .fetch_all(&state.pool)
    .await?;
    for proj in project_ids {
        if let Ok(graph) = knowledge_files::current_graph(state, actor_id, proj).await
            && graph.nodes.contains_key(&doc_id)
        {
            return Ok(Some(proj));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn load_decision_modal_data(
    state: &AppState,
    install_org_id: Uuid,
    grant: &crate::agent_access::Grant,
    public_origin: &str,
    project_id: Uuid,
    doc_id: Uuid,
    status_note: Option<&str>,
    sync_link: Option<&super::thread_list::SyncThreadLink>,
    source_channel: Option<&str>,
    source_thread_ts: Option<&str>,
) -> AppResult<Option<DecisionModalData>> {
    let Some((org_id, project_name)): Option<(Uuid, String)> =
        sqlx::query_as("SELECT org_id, name FROM projects WHERE id=$1")
            .bind(project_id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(None);
    };
    if org_id != install_org_id {
        return Ok(None);
    }

    let graph = match knowledge_files::current_graph(state, grant.actor_id, project_id).await {
        Ok(graph) => graph,
        Err(_) => return Ok(None),
    };
    let Some(node) = graph.nodes.get(&doc_id) else {
        return Ok(None);
    };

    let (title, kind_label, state_label, is_proposed, applies_to, summary, body, decider_ids) =
        match &node.concept {
            Some(concept) => {
                let kind = capitalize(&concept.kind);
                let (state_label, is_proposed) = match concept.status {
                    Some(Status::Accepted) => ("Accepted".to_owned(), false),
                    Some(Status::Proposed) => ("Proposed".to_owned(), true),
                    Some(Status::Rejected) => ("Rejected".to_owned(), false),
                    Some(Status::Superseded) => ("Superseded".to_owned(), false),
                    Some(Status::Retired) => ("Archived".to_owned(), false),
                    None => (kind.clone(), false),
                };
                let title = if concept.title.trim().is_empty() {
                    node.path.clone()
                } else {
                    concept.title.trim().to_owned()
                };
                (
                    title,
                    kind,
                    state_label,
                    is_proposed,
                    concept.applies_to.clone(),
                    concept.rationale.clone(),
                    concept.body.clone(),
                    concept.deciders.clone(),
                )
            }
            None => (
                node.path.clone(),
                "Document".to_owned(),
                "Document".to_owned(),
                false,
                Vec::new(),
                None,
                node.content.clone(),
                Vec::new(),
            ),
        };

    let is_revision = graph
        .outgoing(doc_id)
        .any(|edge| edge.rel == knowledge_files::okf::REVISES);

    let can_approve = if is_proposed {
        knowledge_files::can_approve(state, grant.actor_id, org_id, project_id, doc_id).await?
    } else {
        false
    };

    // Check contributing thread + build eligibility for Accept & build.
    let origin_thread =
        thread_conversation::document_thread_summary(state, grant.actor_id, org_id, doc_id)
            .await
            .ok()
            .flatten();
    let build_thread = if can_approve && !is_revision {
        if let Some((tid, ttitle)) = origin_thread {
            let eligible =
                can_build_on_thread(state, grant.actor_id, org_id, project_id, tid).await;
            eligible.then_some((tid, ttitle))
        } else {
            None
        }
    } else {
        None
    };

    // Resolve named deciders / reviewers to display names.
    let reviewers = resolve_reviewer_names(&state.pool, &decider_ids).await;

    // Load authority receipts (who accepted/rejected/retired, when, and plain-text rationale).
    let receipts = match knowledge_files::acceptance::receipts(state, project_id, doc_id).await {
        Ok(val) => format_receipts(&val),
        Err(_) => Vec::new(),
    };

    // Load recent versions best-effort via native_history.
    let exec_ctx = ExecutionContext {
        organization_id: org_id,
        actor_id: grant.actor_id,
        initiating_actor_id: grant.actor_id,
        conversation_id: None,
        audience: vec![grant.actor_id],
        project_id: Some(project_id),
        resource_id: Some(project_id),
        policy_revision: 1,
        external_grant_id: Some(grant.id),
        capabilities: vec!["knowledge.get".into()],
    };
    let versions = match knowledge_files::native_history(state, &exec_ctx, doc_id, None).await {
        Ok(val) => format_versions(&val),
        Err(_) => Vec::new(),
    };

    let canonical_url = super::unfurl::knowledge_url_for_origin(public_origin, project_id, doc_id);

    Ok(Some(DecisionModalData {
        project_id,
        doc_id,
        revision: graph.revision,
        project_name,
        title,
        kind_label,
        state_label,
        is_proposed,
        is_revision,
        applies_to,
        summary,
        body,
        versions,
        reviewers,
        receipts,
        can_approve,
        link_warning: graph.link_warning(doc_id),
        build_thread,
        canonical_url,
        status_note: status_note.map(str::to_owned),
        sync_link: sync_link.cloned(),
        source_channel: source_channel.map(str::to_owned),
        source_thread_ts: source_thread_ts.map(str::to_owned),
    }))
}

async fn can_build_on_thread(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    thread_id: Uuid,
) -> bool {
    let Ok(project_rights) = state
        .authz
        .permissions(
            actor_id,
            org_id,
            project_id,
            &["approve", "edit", "execute"],
        )
        .await
    else {
        return false;
    };
    if !project_rights.allows("approve")
        || !project_rights.allows("edit")
        || !project_rights.allows("execute")
    {
        return false;
    }
    let Ok(thread_rights) = state
        .authz
        .permissions(actor_id, org_id, thread_id, &["execute", "comment"])
        .await
    else {
        return false;
    };
    if !thread_rights.allows("execute") || !thread_rights.allows("comment") {
        return false;
    }
    let has_work: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1)")
            .bind(thread_id)
            .fetch_one(&state.pool)
            .await
            .unwrap_or(true);
    !has_work
}

async fn resolve_reviewer_names(pool: &sqlx::PgPool, decider_ids: &[String]) -> Vec<String> {
    let uuids: Vec<Uuid> = decider_ids
        .iter()
        .filter_map(|raw| Uuid::parse_str(raw.trim()).ok())
        .collect();
    if uuids.is_empty() {
        return Vec::new();
    }
    let rows: Vec<(Uuid, String)> = sqlx::query_as("SELECT id, name FROM users WHERE id = ANY($1)")
        .bind(&uuids)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    let by_id: HashMap<Uuid, String> = rows.into_iter().collect();
    uuids
        .into_iter()
        .filter_map(|id| by_id.get(&id).cloned())
        .filter(|name| !name.trim().is_empty())
        .collect()
}

fn format_receipts(receipts: &Value) -> Vec<String> {
    let Some(items) = receipts.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .take(MAX_RECEIPTS_SHOWN)
        .filter_map(|item| {
            let action = match item["action"].as_str()? {
                "accept" => "Accepted",
                "reject" => "Rejected",
                "retire" => "Archived",
                other => other,
            };
            let actor = item["actor"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("A member");
            let when = item["at"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| format!(" on {}", dt.format("%Y-%m-%d")))
                .unwrap_or_default();
            let rationale = item["rationale"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|r| {
                    format!(
                        " — {}",
                        slack::escaped(&slack::cut(&markdown::strip_quote_indents(r), 160))
                    )
                })
                .unwrap_or_default();
            Some(format!(
                "{action} by {}{when}{rationale}",
                slack::escaped(actor)
            ))
        })
        .collect()
}

fn format_versions(history: &Value) -> Vec<String> {
    let Some(items) = history.as_array() else {
        return Vec::new();
    };
    let total = items.len();
    items
        .iter()
        .enumerate()
        .take(MAX_VERSIONS_SHOWN)
        .map(|(idx, entry)| {
            let num = total.saturating_sub(idx);
            let when = entry["createdAt"]
                .as_str()
                .or_else(|| entry["at"].as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "Recorded".to_owned());
            let by = entry["actor"]
                .as_str()
                .or_else(|| entry["author"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|name| format!(" · {}", slack::escaped(name)))
                .unwrap_or_default();
            let status = entry["status"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|st| format!(" · {}", capitalize(st)))
                .unwrap_or_default();
            format!("v{num} · {when}{by}{status}")
        })
        .collect()
}

fn capitalize(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().collect::<String>();
    out.extend(chars);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::slack::api::SLACK_API_URL_LOCK;
    use axum::{Router, routing::post};
    use std::sync::Mutex;

    #[test]
    fn parses_all_open_decision_value_formats() {
        let p = Uuid::new_v4();
        let d = Uuid::new_v4();
        let r = Uuid::new_v4();
        assert_eq!(
            parse_open_decision_value(&format!("{p}:{d}")),
            Some(DecisionRef::ProjectDoc {
                project_id: p,
                doc_id: d
            })
        );
        assert_eq!(
            parse_open_decision_value(&format!("{p}:{d}:{r}")),
            Some(DecisionRef::ProjectDoc {
                project_id: p,
                doc_id: d
            })
        );
        assert_eq!(
            parse_open_decision_value(&d.to_string()),
            Some(DecisionRef::BareId(d))
        );
        assert_eq!(
            parse_open_decision_value(&format!(
                "https://foundry.tryhamster.com/projects/{p}/knowledge/{d}"
            )),
            Some(DecisionRef::ProjectDoc {
                project_id: p,
                doc_id: d
            })
        );
        assert_eq!(
            parse_open_decision_value(&format!(
                "https://foundry.tryhamster.com/#knowledge&project={p}&doc={d}"
            )),
            Some(DecisionRef::ProjectDoc {
                project_id: p,
                doc_id: d
            })
        );
        assert_eq!(
            parse_open_decision_value(&format!(
                "https://foundry.tryhamster.com/#thread={r}&doc={d}"
            )),
            Some(DecisionRef::BareId(d))
        );
        assert_eq!(parse_open_decision_value("not-a-valid-ref"), None);
    }

    #[test]
    fn decision_modal_shows_full_proposal_actions_and_never_emits_quote_indents() {
        let project_id = Uuid::new_v4();
        let doc_id = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let thread_id = Uuid::new_v4();
        let data = DecisionModalData {
            project_id,
            doc_id,
            revision,
            project_name: "oss-system".into(),
            title: "Use Slack native formatting and split pane".into(),
            kind_label: "Decision".into(),
            state_label: "Proposed".into(),
            is_proposed: true,
            is_revision: false,
            applies_to: Vec::new(),
            summary: Some("> Quoted summary from notes".into()),
            body: "## Choice\n\n> Adopt native markdown and table blocks.\n\n| Surface | Format |\n| --- | --- |\n| Answers | Native markdown + table |\n| Split pane | Assistant thread |".into(),
            versions: vec!["v2 · 2026-12-15 10:00 UTC · Max · Proposed".into(), "v1 · 2026-12-14 09:00 UTC · Edwin".into()],
            reviewers: vec!["Max Tuzzolino".into(), "Edwin Chow".into()],
            receipts: vec!["Accepted by Edwin Chow on 2026-12-14 — > Looks solid".into()],
            can_approve: true,
            link_warning: Some("1 link in this document does not open: notes/gone.md.".into()),
            build_thread: Some((thread_id, "Slack, reimagined".into())),
            canonical_url: format!("https://foundry.tryhamster.com/projects/{project_id}/knowledge/{doc_id}"),
            status_note: None,
            sync_link: None,
            source_channel: None,
            source_thread_ts: None,
        };

        let view = render_decision_modal(&data);
        assert_eq!(view["type"], "modal");
        assert_eq!(view["title"]["text"], "Proposal");
        assert!(view["title"]["text"].as_str().unwrap().chars().count() <= MODAL_TITLE_MAX);
        // Zero quote indents anywhere in the rendered modal payload.
        assert_eq!(
            markdown::find_quote_indent(&json!({"view": view})),
            None,
            "modal must never emit quote indents: {view}"
        );

        let blocks = view["blocks"].as_array().unwrap();
        assert!(blocks.len() <= MODAL_MAX_BLOCKS);
        assert!(blocks.iter().any(|b| b["type"] == "header"));
        assert!(blocks.iter().any(|b| b["type"] == "table"));
        assert!(blocks.iter().any(|b| b["type"] == "markdown"));

        // Action row has Accept & build (primary), Accept, and Reject (danger).
        let actions = blocks
            .iter()
            .find(|b| b["type"] == "actions")
            .expect("decider actions block");
        let elements = actions["elements"].as_array().unwrap();
        let action_ids: Vec<&str> = elements
            .iter()
            .filter_map(|e| e["action_id"].as_str())
            .collect();
        assert_eq!(
            action_ids,
            vec![
                DECISION_VIEW_ACCEPT_BUILD_ACTION_ID,
                DECISION_VIEW_ACCEPT_ACTION_ID,
                DECISION_VIEW_REJECT_ACTION_ID
            ]
        );
        assert_eq!(elements[0]["style"], "primary");
        assert_eq!(elements[2]["style"], "danger");

        // Open in Hamster stays a small secondary context link, never a button.
        let serialized = view.to_string();
        assert!(serialized.contains("Max Tuzzolino, Edwin Chow"));
        assert!(serialized.contains("v2 · 2026-12-15"));
        assert!(serialized.contains("1 link in this document does not open: notes/gone.md."));
        assert!(serialized.contains("Open in "));
        assert!(!elements.iter().any(|e| e["action_id"] == "open_link"));
    }

    #[test]
    fn non_decision_knowledge_document_modal_shows_full_content_without_decide_actions() {
        let project_id = Uuid::new_v4();
        let doc_id = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let data = DecisionModalData {
            project_id,
            doc_id,
            revision,
            project_name: "oss-system".into(),
            title: "Slack latency benchmark methodology".into(),
            kind_label: "Research".into(),
            state_label: "Research".into(),
            is_proposed: false,
            is_revision: false,
            applies_to: vec!["apps/studio/server/src/chat/".into(), "slack".into()],
            summary: Some("How we measure Chief-in-Slack latency end to end.".into()),
            body: "## Findings\n\n| Step | P50 |\n| --- | ---: |\n| Ingress | 14ms |\n| First token | 820ms |".into(),
            versions: vec!["v1 · 2026-12-15 10:00 UTC · Max".into()],
            reviewers: Vec::new(),
            receipts: Vec::new(),
            can_approve: false,
            link_warning: None,
            build_thread: None,
            canonical_url: format!("https://foundry.tryhamster.com/projects/{project_id}/knowledge/{doc_id}"),
            status_note: None,
            sync_link: None,
            source_channel: None,
            source_thread_ts: None,
        };
        let view = render_decision_modal(&data);
        assert_eq!(view["title"]["text"], "Research");
        assert_eq!(markdown::find_quote_indent(&json!({"view": view})), None);
        let blocks = view["blocks"].as_array().unwrap();
        assert!(
            !blocks.iter().any(|b| b["type"] == "actions"),
            "non-decision documents must never render decide action buttons: {view}"
        );
        let serialized = view.to_string();
        assert!(serialized.contains("Applies to: apps/studio/server/src/chat/, slack"));
        assert!(serialized.contains("First token"));
        assert!(serialized.contains("Open in "));
    }

    #[test]
    fn extract_knowledge_links_finds_markdown_and_slack_links_and_deduplicates() {
        let p = Uuid::new_v4();
        let d1 = Uuid::new_v4();
        let d2 = Uuid::new_v4();
        let t = Uuid::new_v4();
        let text = format!(
            "See [Slack formatting decision](https://foundry.tryhamster.com/projects/{p}/knowledge/{d1}), \
             repeat [same doc](https://foundry.tryhamster.com/#knowledge&project={p}&doc={d1}), \
             and <https://foundry.tryhamster.com/#thread={t}&doc={d2}|Latency research>. \
             Ignore [thread link](https://foundry.tryhamster.com/threads/{t}) and \
             `[code](https://foundry.tryhamster.com/projects/{p}/knowledge/{t})`.\n\
             ```\n[fenced](https://foundry.tryhamster.com/projects/{p}/knowledge/{t})\n```"
        );
        let links = extract_knowledge_links(&text);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].0, "Read: Slack formatting decision");
        assert_eq!(
            links[0].1,
            DecisionRef::ProjectDoc {
                project_id: p,
                doc_id: d1
            }
        );
        assert_eq!(links[1].0, "Read: Latency research");
        assert_eq!(links[1].1, DecisionRef::BareId(d2));
    }

    #[test]
    fn unlinked_and_unauthorized_modals_leak_zero_metadata() {
        let unlinked = render_unlinked_modal(Some("https://studio.example/link/abc"));
        assert_eq!(
            markdown::find_quote_indent(&json!({"view": unlinked})),
            None
        );
        let unlinked_str = unlinked.to_string();
        assert!(unlinked_str.contains("Sign in and link"));
        assert!(unlinked_str.contains("https://studio.example/link/abc"));

        let unauth = render_unauthorized_modal();
        assert_eq!(markdown::find_quote_indent(&json!({"view": unauth})), None);
        assert!(unauth.to_string().contains("Sign in to"));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL"]
    async fn postgres_open_decision_modal_enforces_audience_fail_closed() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_decision_view_audience", |pool| async move {
            let state = super::super::thread_list::tests::test_state(pool.clone()).await;
            let owner = Uuid::new_v4();
            let outsider = Uuid::new_v4();
            for (uid, name) in [(owner, "Owner"), (outsider, "Outsider")] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(uid)
                    .bind(name)
                    .execute(&pool)
                    .await?;
            }
            let org_id = state.authz.bootstrap_org(owner).await?;
            let mut tx = pool.begin().await?;
            let other_org = state.authz.personal_org_in_tx(&mut tx, outsider).await?;
            assert_ne!(other_org, org_id);
            let project_id = Uuid::new_v4();
            let other_project = Uuid::new_v4();
            for (pid, oid, name, slug, creator) in [
                (project_id, org_id, "Proj", "proj-dv", owner),
                (other_project, other_org, "OtherProj", "other-proj-dv", outsider),
            ] {
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                    .bind(pid)
                    .bind(oid)
                    .bind(name)
                    .bind(slug)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                    .bind(pid)
                    .bind(oid)
                    .bind(creator)
                    .execute(&mut *tx)
                    .await?;
                state.authz.grant_owner_in_tx(&mut tx, oid, pid, creator).await?;
            }
            tx.commit().await?;

            let install_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                 VALUES($1,$2,'slack','T_DV','U_BOT','tok',14,$3)",
            )
            .bind(install_id)
            .bind(org_id)
            .bind(project_id)
            .execute(&pool)
            .await?;

            // Link `outsider` to Slack user `U_OUTSIDER` on this install (no access to `project_id`).
            let outsider_grant = crate::agent_access::create_internal(
                &state,
                outsider,
                other_project,
                "slack",
                "Slack outsider",
            )
            .await?;
            sqlx::query(
                "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                 VALUES($1,$2,'U_OUTSIDER',$3,$4)",
            )
            .bind(Uuid::new_v4())
            .bind(install_id)
            .bind(outsider)
            .bind(outsider_grant.id)
            .execute(&pool)
            .await?;

            let captured: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
            let cap_clone = captured.clone();
            let app = Router::new().route(
                "/views.open",
                post(move |axum::Json(body): axum::Json<Value>| {
                    let cap = cap_clone.clone();
                    async move {
                        cap.lock().unwrap().push(("views.open".into(), body));
                        axum::Json(json!({"ok": true}))
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let server = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });

            let _guard = SLACK_API_URL_LOCK.lock().await;
            let prior_url = std::env::var("STUDIO_SLACK_API_URL").ok();
            unsafe {
                std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            }

            let install = Install {
                id: install_id,
                provider: super::super::Provider::Slack,
                app_user_id: "U_BOT".into(),
                token: "xoxb-test".into(),
                app_version: 14,
                managed: true,
            };
            let doc_id = Uuid::new_v4();

            // 1. Unlinked user gets ONLY the sign-in line + native Link button.
            let ok_unlinked = handle_open(
                &state,
                &install,
                OpenDecisionClick {
                    user: "U_UNLINKED".into(),
                    trigger_id: "trig-1".into(),
                    target: DecisionRef::ProjectDoc { project_id, doc_id },
                    source_channel: None,
                    source_thread_ts: None,
                },
            )
            .await?;
            assert!(ok_unlinked);

            // 2. Linked user without access to `project_id` gets ONLY the access line.
            let ok_unauth = handle_open(
                &state,
                &install,
                OpenDecisionClick {
                    user: "U_OUTSIDER".into(),
                    trigger_id: "trig-2".into(),
                    target: DecisionRef::ProjectDoc { project_id, doc_id },
                    source_channel: None,
                    source_thread_ts: None,
                },
            )
            .await?;
            assert!(ok_unauth);

            // 3. Cross-org project ID fails closed too.
            let ok_cross = handle_open(
                &state,
                &install,
                OpenDecisionClick {
                    user: "U_OUTSIDER".into(),
                    trigger_id: "trig-3".into(),
                    target: DecisionRef::ProjectDoc {
                        project_id: other_project,
                        doc_id,
                    },
                    source_channel: None,
                    source_thread_ts: None,
                },
            )
            .await?;
            assert!(ok_cross);

            match prior_url {
                Some(v) => unsafe { std::env::set_var("STUDIO_SLACK_API_URL", v) },
                None => unsafe { std::env::remove_var("STUDIO_SLACK_API_URL") },
            }
            server.abort();

            let calls = captured.lock().unwrap();
            assert_eq!(calls.len(), 3);
            assert_eq!(calls[0].1["trigger_id"], "trig-1");
            assert_eq!(calls[0].1["view"]["title"]["text"], "Sign in");
            assert!(calls[0].1["view"].to_string().contains("Link "));
            assert_eq!(markdown::find_quote_indent(&calls[0].1), None);

            assert_eq!(calls[1].1["trigger_id"], "trig-2");
            assert_eq!(calls[1].1["view"]["title"]["text"], "Document");
            assert!(calls[1].1["view"].to_string().contains("Sign in to"));
            assert_eq!(markdown::find_quote_indent(&calls[1].1), None);

            assert_eq!(calls[2].1["trigger_id"], "trig-3");
            assert_eq!(calls[2].1["view"]["title"]["text"], "Document");
            assert_eq!(markdown::find_quote_indent(&calls[2].1), None);

            Ok(())
        })
        .await
    }

    #[test]
    fn decision_modal_sync_link_metadata_and_thread_followup_are_unescaped_and_quote_free() {
        let project_id = Uuid::new_v4();
        let doc_id = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let thread_id = Uuid::new_v4();
        let studio_url = format!("https://foundry.tryhamster.com/threads/{thread_id}");
        let sync = super::super::thread_list::SyncThreadLink {
            channel_id: "CSYNC".into(),
            parent_ts: "1700.0001".into(),
            permalink: "https://slack.com/archives/CSYNC/p17000001".into(),
            studio_url: studio_url.clone(),
        };

        let data = DecisionModalData {
            project_id,
            doc_id,
            revision,
            project_name: "oss-system".into(),
            title: "Share synced thread link".into(),
            kind_label: "Decision".into(),
            state_label: "Accepted".into(),
            is_proposed: false,
            is_revision: false,
            applies_to: Vec::new(),
            summary: None,
            body: "Decision body".into(),
            versions: Vec::new(),
            reviewers: Vec::new(),
            receipts: Vec::new(),
            can_approve: false,
            link_warning: None,
            build_thread: None,
            canonical_url: format!(
                "https://foundry.tryhamster.com/projects/{project_id}/knowledge/{doc_id}"
            ),
            status_note: Some("Accepted. Cloud delivery queued on this thread.".into()),
            sync_link: Some(sync.clone()),
            source_channel: Some("C_KICKOFF".into()),
            source_thread_ts: Some("1700.0042".into()),
        };

        let view = render_decision_modal(&data);
        let meta = parse_modal_source_metadata(view["private_metadata"].as_str());
        assert_eq!(meta, Some(("C_KICKOFF".to_owned(), "1700.0042".to_owned())));
        let serialized = view.to_string();
        assert!(
            serialized.contains("<https://slack.com/archives/CSYNC/p17000001|Follow in Slack>"),
            "{serialized}"
        );
        assert!(
            serialized.contains(&format!("<{studio_url}|Open in ")),
            "{serialized}"
        );
        assert!(
            !serialized.contains("&lt;") && !serialized.contains("&gt;"),
            "{serialized}"
        );
        assert_eq!(markdown::find_quote_indent(&json!({"view": view})), None);

        // Thread follow-up with sync link.
        let with_sync = format_thread_followup(Some(&sync), &studio_url);
        assert!(
            with_sync.contains("<https://slack.com/archives/CSYNC/p17000001|Follow in Slack>"),
            "{with_sync}"
        );
        assert!(
            with_sync.contains(&format!("<{studio_url}|Open in ")),
            "{with_sync}"
        );
        assert!(
            !with_sync.contains("&lt;") && !with_sync.contains("&gt;"),
            "{with_sync}"
        );
        assert_eq!(
            markdown::find_quote_indent(&json!({"text": with_sync})),
            None
        );

        // Thread follow-up when source_channel == list_channel (sync_link is None).
        let without_sync = format_thread_followup(None, &studio_url);
        assert!(!without_sync.contains("Follow in Slack"), "{without_sync}");
        assert!(
            without_sync.contains(&format!("<{studio_url}|Open in ")),
            "{without_sync}"
        );
        assert!(
            !without_sync.contains("&lt;") && !without_sync.contains("&gt;"),
            "{without_sync}"
        );
        assert_eq!(
            markdown::find_quote_indent(&json!({"text": without_sync})),
            None
        );

        // Envelopes preserve source coordinates and remain backwards-compatible without them.
        let open_env = OpenDecisionClick::to_envelope(
            "U1",
            "trig-1",
            &DecisionRef::ProjectDoc { project_id, doc_id },
            "T1",
            Some(("C_KICKOFF", "1700.0042")),
        );
        let parsed_open = OpenDecisionClick::of(&open_env).expect("open click");
        assert_eq!(parsed_open.source_channel.as_deref(), Some("C_KICKOFF"));
        assert_eq!(parsed_open.source_thread_ts.as_deref(), Some("1700.0042"));

        let action_env = DecisionViewActionClick::to_envelope(
            "U1",
            "V1",
            DecisionModalAction::AcceptAndBuild,
            project_id,
            doc_id,
            revision,
            Some(thread_id),
            "T1",
            Some(("C_KICKOFF", "1700.0042")),
        );
        let parsed_action = DecisionViewActionClick::of(&action_env).expect("action click");
        assert_eq!(parsed_action.source_channel.as_deref(), Some("C_KICKOFF"));
        assert_eq!(parsed_action.source_thread_ts.as_deref(), Some("1700.0042"));
    }
}
