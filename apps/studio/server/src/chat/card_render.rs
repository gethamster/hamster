//! Slack card rendering registry and generic link fallback for unified [`crate::cards::Descriptor`].
//!
//! Every [`CardKind`] declares an explicit Slack [`SurfaceMode`] (`Native` or `LinkOnly`) via
//! [`slack_mode`]. Any kind without a dedicated interactive Slack widget renders as `summary`
//! plus a single safe `open_link` button (or `summary` + Markdown link on pre-interactivity apps).

pub(super) mod verdict;

use crate::cards::{CardKind, CardLink, Descriptor, SurfaceMode};
use crate::chat::status::Status;
use serde_json::{Value, json};
use std::collections::HashSet;
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

/// Maximum selectable GitHub repositories rendered inline as Slack Block Kit checkboxes.
/// Larger lists or multi-account setups fall back to the 1-click Source settings button.
pub(crate) const SOURCE_INLINE_MAX_REPOS: usize = 10;

/// Maximum compact bulleted rows rendered in a Slack Block Kit read card (`decisions`,
/// `threads`, `guidance`). Larger lists link directly to Hamster.
pub(crate) const READ_CARD_MAX_ROWS: usize = 5;

/// Block ID on the assistant split-pane status table's inline actions row.
/// Clicks originating from this block post a concise thread reply confirmation instead of
/// overwriting the multi-row status `table` block.
pub(crate) const ASSISTANT_STATUS_ACTIONS_BLOCK_ID: &str = "assistant_status_actions";

/// Maximum data rows rendered in a Slack native `table` block for split-pane status replies.
pub(crate) const STATUS_TABLE_MAX_ROWS: usize = 8;

/// Slack Block Kit plain-text button and `static_select` option label limit.
const SLACK_BUTTON_LABEL_MAX: usize = 75;

/// Slack Block Kit `static_select` option `value` byte limit.
const SLACK_OPTION_VALUE_MAX: usize = 150;

/// Slack Block Kit maximum options allowed in a `static_select` element.
pub(crate) const SLACK_SELECT_MAX_OPTIONS: usize = 100;

/// Slack Block Kit maximum blocks allowed in a single message.
pub(crate) const SLACK_MAX_BLOCKS: usize = 50;

/// Exhaustive Slack rendering mode per [`CardKind`].
///
/// Adding a variant to [`CardKind`] requires explicitly choosing `Native` or `LinkOnly` here
/// (and updating `apps/studio/server/src/cards/parity.json`).
pub const fn slack_mode(kind: CardKind) -> SurfaceMode {
    match kind {
        CardKind::Decisions
        | CardKind::Decision
        | CardKind::Thread
        | CardKind::Threads
        | CardKind::Guidance
        | CardKind::Message
        | CardKind::Question
        | CardKind::Source
        | CardKind::Notice => SurfaceMode::Native,
        CardKind::Capture | CardKind::Change => SurfaceMode::LinkOnly,
    }
}

/// One GitHub repository option rendered in a Slack inline Source picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceRepoOption {
    pub(crate) full_name: String,
    pub(crate) selected: bool,
    pub(crate) private: bool,
}

/// Compact inline GitHub repository picker for Slack Block Kit (≤10 repos on a single account).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourcePicker {
    pub(crate) project_id: Uuid,
    pub(crate) account: String,
    pub(crate) repositories: Vec<SourceRepoOption>,
    pub(crate) settings_url: String,
    pub(crate) settings_label: String,
}

/// Builds a Slack inline [`SourcePicker`] from a `source.repositories` response when:
/// - the project uses GitHub and the member can configure it (`canConfigure == true`),
/// - there are 1..=[`SOURCE_INLINE_MAX_REPOS`] reachable repositories,
/// - all repositories belong to a single GitHub account/installation (no account switching needed),
/// - and the fallback Source settings link is a safe HTTP(S) URL.
///
/// Returns `None` in all other cases so callers keep the 1-click **Connect GitHub** /
/// **Open Source settings** Block Kit button fallback.
pub(crate) fn source_picker_from_list(
    project_id: Uuid,
    listed: &Value,
    settings_url: String,
    settings_label: String,
) -> Option<SourcePicker> {
    if listed["provider"].as_str() != Some("github") || listed["canConfigure"] != true {
        return None;
    }
    let link = CardLink {
        url: settings_url.trim().to_owned(),
        label: settings_label.trim().to_owned(),
    };
    if !link.is_safe_http() {
        return None;
    }
    let available = listed.get("available").and_then(Value::as_array)?;
    if available.is_empty() || available.len() > SOURCE_INLINE_MAX_REPOS {
        return None;
    }
    let mut accounts = HashSet::new();
    let mut installations = HashSet::new();
    let mut account_label = String::new();
    let mut repositories = Vec::with_capacity(available.len());
    for item in available {
        let full_name = item["fullName"].as_str()?.trim();
        if full_name.is_empty()
            || full_name.len() > super::slack::SOURCE_VALUE_MAX
            || !full_name.contains('/')
        {
            return None;
        }
        let account = item["account"].as_str().map(str::trim).unwrap_or_default();
        if !account.is_empty() {
            accounts.insert(account.to_ascii_lowercase());
            if account_label.is_empty() {
                account_label = account.to_owned();
            }
        }
        if let Some(inst) = item["installationId"].as_i64() {
            installations.insert(inst);
        }
        repositories.push(SourceRepoOption {
            full_name: full_name.to_owned(),
            selected: item["selected"].as_bool().unwrap_or(false),
            private: item["private"].as_bool().unwrap_or(false),
        });
    }
    if accounts.len() > 1 || installations.len() > 1 {
        return None;
    }
    Some(SourcePicker {
        project_id,
        account: account_label,
        repositories,
        settings_url: link.url,
        settings_label: link.label,
    })
}

fn plain_text_cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Renders compact Slack Block Kit blocks (`section` header + `checkboxes` + `Save` & `Open` buttons)
/// for an inline [`SourcePicker`].
pub(crate) fn source_picker_blocks(picker: &SourcePicker) -> Vec<Value> {
    let header_text = if picker.account.is_empty() {
        "*GitHub repositories* — select repositories for this project:".to_owned()
    } else {
        format!(
            "*GitHub repositories* ({}) — select repositories for this project:",
            super::thread_list::mrkdwn_escape_text(&picker.account)
        )
    };
    let make_option = |repo: &SourceRepoOption| {
        let label = if repo.private {
            format!("{} (private)", repo.full_name)
        } else {
            repo.full_name.clone()
        };
        json!({
            "text": {"type": "plain_text", "text": plain_text_cut(&label, 75)},
            "value": repo.full_name,
        })
    };
    let options: Vec<Value> = picker.repositories.iter().map(make_option).collect();
    let initial_options: Vec<Value> = picker
        .repositories
        .iter()
        .filter(|repo| repo.selected)
        .map(make_option)
        .collect();
    let mut checkboxes = json!({
        "type": "checkboxes",
        "action_id": super::slack::SOURCE_REPOS_CHECKBOXES_ACTION_ID,
        "options": options,
    });
    if !initial_options.is_empty() {
        checkboxes["initial_options"] = Value::Array(initial_options);
    }
    vec![
        json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": header_text},
        }),
        json!({
            "type": "actions",
            "block_id": super::slack::SOURCE_REPOS_BLOCK_ID,
            "elements": [checkboxes],
        }),
        json!({
            "type": "actions",
            "elements": [
                {
                    "type": "button",
                    "action_id": super::slack::SOURCE_REPOS_SAVE_ACTION_ID,
                    "style": "primary",
                    "text": {"type": "plain_text", "text": "Save repositories"},
                    "value": picker.project_id.to_string(),
                },
                {
                    "type": "button",
                    "action_id": "open_link",
                    "text": {"type": "plain_text", "text": plain_text_cut(&picker.settings_label, 75)},
                    "url": picker.settings_url,
                },
            ],
        }),
    ]
}

/// Renders updated Slack Block Kit blocks after a member saves their repository selection inline.
pub(crate) fn source_saved_blocks(saved_repos: &[String], settings_url: &str) -> Vec<Value> {
    let names = saved_repos
        .iter()
        .map(|r| {
            format!(
                "`{}`",
                super::thread_list::mrkdwn_escape_text(r).replace('`', "'")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let summary = if names.is_empty() {
        "*Saved project repositories.*".to_owned()
    } else {
        format!("*Saved project repositories:* {names}")
    };
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": Status::Done.label(&summary)},
    })];
    let link = CardLink {
        url: settings_url.trim().to_owned(),
        label: format!("Open Source settings in {PRODUCT_NAME}"),
    };
    if link.is_safe_http() {
        blocks.push(json!({
            "type": "actions",
            "elements": [{
                "type": "button",
                "action_id": "open_link",
                "text": {"type": "plain_text", "text": plain_text_cut(&link.label, 75)},
                "url": link.url,
            }],
        }));
    }
    blocks
}

/// Renders safe Slack Block Kit error blocks when an inline repository save fails or is refused.
pub(crate) fn source_error_blocks(message: &str, settings_url: &str) -> Vec<Value> {
    let text = format!(
        "{} Could not save project repositories. {}",
        Status::Attention.icon(),
        super::thread_list::mrkdwn_escape_text(message.trim())
    );
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": text},
    })];
    let link = CardLink {
        url: settings_url.trim().to_owned(),
        label: format!("Open Source settings in {PRODUCT_NAME}"),
    };
    if link.is_safe_http() {
        blocks.push(json!({
            "type": "actions",
            "elements": [{
                "type": "button",
                "action_id": "open_link",
                "text": {"type": "plain_text", "text": plain_text_cut(&link.label, 75)},
                "url": link.url,
            }],
        }));
    }
    blocks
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
    super::slack::ask_reply_blocks(summary, &[], Some(&action), None, None)
}

/// Sanitizes link label text for Slack Markdown `[label](url)` fallbacks:
/// flattens newlines/tabs to spaces, strips control characters, neutralizes Slack mrkdwn
/// specials (`&`, `<`, `>`, `<!channel>`, `@channel`, `|`), and escapes `[` and `]`.
pub(crate) fn sanitize_markdown_link_label(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    super::thread_list::mrkdwn_escape_text(&collapsed)
        .replace('|', "¦")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

/// Plain-text / Markdown fallback (`summary` + Markdown link) for pre-interactivity Slack apps
/// or refused Block Kit payloads.
pub fn fallback_text(descriptor: &Descriptor) -> String {
    let summary = descriptor.summary.trim();
    match descriptor.safe_link() {
        Some(link) => {
            let label = sanitize_markdown_link_label(&link.label);
            if label.is_empty() {
                summary.to_owned()
            } else {
                format!("{summary}\n\n[{label}]({})", link.url.trim())
            }
        }
        None => summary.to_owned(),
    }
}

fn mrkdwn_inline(raw: &str, max_chars: usize) -> String {
    let collapsed = raw
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let cut = plain_text_cut(&collapsed, max_chars);
    super::thread_list::mrkdwn_escape_text(&cut)
        .replace('|', "¦")
        .replace('*', "∗")
}

fn mrkdwn_row_title(title: &str, url: Option<&str>) -> String {
    let label = mrkdwn_inline(title, 120);
    if let Some(candidate) = url {
        let link = CardLink {
            url: candidate.trim().to_owned(),
            label: "Open".to_owned(),
        };
        if link.is_safe_http() {
            return format!("<{}|{}>", link.url, label);
        }
    }
    label
}

/// Compact lookup cards can also have descriptive labels with no lifecycle state.
fn lifecycle_label(state: &str, label: &str) -> String {
    let status = match state.to_ascii_lowercase().as_str() {
        "working" | "active" | "building" | "in progress" | "merging" | "running" | "retrying"
        | "fixing" => Status::InProgress,
        "awaiting review" | "in review" | "proposed" | "waiting" | "needs you" | "paused"
        | "change ready" | "changes requested" => Status::Waiting,
        "approved" | "accepted" | "approved & merged" | "merged" | "done" | "completed"
        | "answered" => Status::Done,
        "stopped" | "closed" | "rejected" | "withdrawn" | "retired" | "cancelled" => Status::Ended,
        "failed" | "blocked" | "held" => Status::Attention,
        _ => return label.to_owned(),
    };
    status.label(label)
}

fn badge_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let titled = match chars.next() {
        Some(first) => format!(
            "{}{}",
            first.to_uppercase(),
            chars.as_str().to_ascii_lowercase()
        ),
        None => String::new(),
    };
    mrkdwn_inline(&titled, 32)
}

/// Renders a clean, compact Slack Block Kit read card (header/summary + up to 5 bulleted rows
/// with standing/stage badges + a single `open_link` button) for `decisions`, `threads`, and
/// `guidance` descriptors.
///
/// Strictly respects accepted decision `622a688a`: read cards never include approve, merge, or
/// decide buttons — only a single safe `open_link` button to Hamster.
pub fn read_card_blocks(card: &Value) -> Option<Vec<Value>> {
    let kind = card.get("kind")?.as_str().and_then(CardKind::parse)?;
    if !matches!(
        kind,
        CardKind::Decisions | CardKind::Threads | CardKind::Guidance
    ) {
        return None;
    }
    let link = Descriptor::fallback_link_from_json(card)?;
    let default_title = match kind {
        CardKind::Decisions => "Decisions",
        CardKind::Threads => "Threads",
        CardKind::Guidance => "Project guidance",
        _ => return None,
    };
    let title = card
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_title);
    let status = card
        .pointer("/status/label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let summary = card
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut header = format!("*{}*", mrkdwn_inline(title, 140));
    if let Some(status_label) = status {
        header.push_str(&format!(" · {}", mrkdwn_inline(status_label, 48)));
    }
    if let Some(summary_text) = summary {
        header.push('\n');
        header.push_str(&mrkdwn_inline(summary_text, 240));
    }

    let data = card.get("data");
    let mut rows: Vec<String> = Vec::new();
    let mut total_count = 0usize;

    match kind {
        CardKind::Decisions => {
            if let Some(items) = data.and_then(|d| d.get("items")).and_then(Value::as_array) {
                total_count = data
                    .and_then(|d| d.get("total"))
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(items.len())
                    .max(items.len());
                for item in items.iter().take(READ_CARD_MAX_ROWS) {
                    let row_title = item["title"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Untitled decision");
                    let standing = item["standing"].as_str().unwrap_or("proposed");
                    let group_cue = match item["group"].as_str() {
                        Some("mine") => Some("Waiting on you"),
                        Some("waitingOnOthers") => Some("Waiting on teammates"),
                        _ => None,
                    };
                    let mut line = format!(
                        "• {} — *{}*",
                        mrkdwn_row_title(row_title, item["studioUrl"].as_str()),
                        badge_label(standing),
                    );
                    if let Some(cue) = group_cue {
                        line.push_str(&format!(" · {cue}"));
                    }
                    rows.push(line);
                }
            }
        }
        CardKind::Threads => {
            if let Some(items) = data.and_then(|d| d.get("items")).and_then(Value::as_array) {
                total_count = data
                    .and_then(|d| d.get("total"))
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(items.len())
                    .max(items.len());
                for item in items.iter().take(READ_CARD_MAX_ROWS) {
                    let row_title = item["title"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Untitled thread");
                    let state = item["state"].as_str().unwrap_or("active");
                    let phase = item["phase"]
                        .as_str()
                        .map(str::trim)
                        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(state));
                    let mut line = format!(
                        "• {} — *{}*",
                        mrkdwn_row_title(row_title, item["studioUrl"].as_str()),
                        badge_label(state),
                    );
                    if let Some(stage) = phase {
                        line.push_str(&format!(" · {}", mrkdwn_inline(stage, 48)));
                    }
                    rows.push(line);
                }
            }
        }
        CardKind::Guidance => {
            let decisions = data
                .and_then(|d| d.get("decisions"))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let methods = data
                .and_then(|d| d.get("methods"))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let proposals = data
                .and_then(|d| d.get("openProposals").or_else(|| d.get("proposals")))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let questions = data
                .and_then(|d| d.get("openQuestions").or_else(|| d.get("questions")))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let gaps = data
                .and_then(|d| d.get("gaps"))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let d_total = data
                .and_then(|d| d.get("decisionsCount"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(decisions.len())
                .max(decisions.len());
            let m_total = data
                .and_then(|d| d.get("methodsCount"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(methods.len())
                .max(methods.len());
            let p_total = data
                .and_then(|d| {
                    d.get("openProposalsCount")
                        .or_else(|| d.get("proposalsCount"))
                })
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(proposals.len())
                .max(proposals.len());
            let q_total = data
                .and_then(|d| {
                    d.get("openQuestionsCount")
                        .or_else(|| d.get("questionsCount"))
                })
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(questions.len())
                .max(questions.len());
            let g_total = data
                .and_then(|d| d.get("gapsCount"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(gaps.len())
                .max(gaps.len());
            let l_total = data
                .and_then(|d| d.get("lessonsCount"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(0);
            total_count = d_total + m_total + p_total + q_total + g_total;

            let push_guidance = |rows: &mut Vec<String>, item: &Value, tag: &str| {
                if rows.len() >= READ_CARD_MAX_ROWS {
                    return;
                }
                let row_title = item["title"]
                    .as_str()
                    .or_else(|| item["question"].as_str())
                    .or_else(|| item["summary"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(tag);
                let mut line = format!(
                    "• {} — *{}*",
                    mrkdwn_row_title(row_title, item["studioUrl"].as_str()),
                    tag,
                );
                if let Some(why) = item["why"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    line.push_str(&format!(" · {}", mrkdwn_inline(why, 100)));
                }
                rows.push(line);
            };
            for item in decisions {
                push_guidance(&mut rows, item, "Decision");
            }
            for item in methods {
                push_guidance(&mut rows, item, "Method");
            }
            for item in proposals {
                push_guidance(&mut rows, item, "Open proposal");
            }
            for item in questions {
                push_guidance(&mut rows, item, "Open question");
            }
            for item in gaps {
                push_guidance(&mut rows, item, "Gap");
            }

            let mut extra_counts = Vec::new();
            if p_total > 0 && proposals.is_empty() {
                let noun = if p_total == 1 {
                    "open proposal"
                } else {
                    "open proposals"
                };
                extra_counts.push(format!("{p_total} {noun}"));
            }
            if q_total > 0 && questions.is_empty() {
                let noun = if q_total == 1 {
                    "open question"
                } else {
                    "open questions"
                };
                extra_counts.push(format!("{q_total} {noun}"));
            }
            if g_total > 0 && gaps.is_empty() {
                let noun = if g_total == 1 { "gap" } else { "gaps" };
                extra_counts.push(format!("{g_total} {noun}"));
            }
            if l_total > 0 {
                let noun = if l_total == 1 { "lesson" } else { "lessons" };
                extra_counts.push(format!("{l_total} {noun}"));
            }
            if !extra_counts.is_empty() {
                rows.push(format!("• Also: {}", extra_counts.join(" · ")));
            }
        }
        _ => return None,
    }

    if rows.is_empty() && total_count == 0 {
        return None;
    }

    let mut body = header;
    if !rows.is_empty() {
        body.push('\n');
        body.push_str(&rows.join("\n"));
    }
    let overflow = total_count.saturating_sub(rows.len());
    if overflow > 0 && !rows.is_empty() {
        body.push_str(&format!("\n_+{overflow} more in {PRODUCT_NAME}_"));
    }

    let bounded = super::slack::api::bounded_section(&body);
    let button_label = plain_text_cut(link.label.trim(), SLACK_BUTTON_LABEL_MAX);
    Some(vec![
        json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": bounded},
        }),
        json!({
            "type": "actions",
            "elements": [{
                "type": "button",
                "action_id": "open_link",
                "text": {"type": "plain_text", "text": button_label},
                "url": link.url,
            }],
        }),
    ])
}

/// Typed convenience wrapper over [`read_card_blocks`] for a [`Descriptor`].
pub fn read_card_blocks_for_descriptor(descriptor: &Descriptor) -> Option<Vec<Value>> {
    let value = serde_json::to_value(descriptor).ok()?;
    read_card_blocks(&value)
}

fn action_allowed(card: &Value, id: &str) -> bool {
    card.get("actions")
        .and_then(Value::as_array)
        .is_some_and(|actions| {
            actions
                .iter()
                .any(|a| a["id"].as_str() == Some(id) && a["allowed"].as_bool() == Some(true))
        })
}

fn action_arg_str<'a>(card: &'a Value, action_id: &str, key: &str) -> Option<&'a str> {
    card.get("actions")
        .and_then(Value::as_array)?
        .iter()
        .find(|a| a["id"].as_str() == Some(action_id))
        .and_then(|a| a["arguments"].get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn non_empty_str(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn safe_open_button(link: &CardLink, action_id: &str) -> Value {
    json!({
        "type": "button",
        "action_id": action_id,
        "text": {"type": "plain_text", "text": plain_text_cut(link.label.trim(), SLACK_BUTTON_LABEL_MAX)},
        "url": link.url,
    })
}

/// Renders a compact native Slack Block Kit card for a single `CardKind::Decision` hit on a Chief
/// reply: title + standing badge, project/path metadata, concise rationale (quote-free), and
/// inline `Accept` / `Reject` (when permitted at an exact revision), `Read proposal` / `Read in
/// Slack` (in-Slack modal), and `Open in Hamster`.
pub fn decision_card_blocks(card: &Value, default_project_id: Option<Uuid>) -> Option<Vec<Value>> {
    let kind = card.get("kind")?.as_str().and_then(CardKind::parse)?;
    if kind != CardKind::Decision {
        return None;
    }
    let link = Descriptor::fallback_link_from_json(card)?;
    let data = card.get("data");
    let title = non_empty_str(&card["title"])
        .or_else(|| data.and_then(|d| non_empty_str(&d["title"])))
        .unwrap_or("Decision");
    let standing = data
        .and_then(|d| non_empty_str(&d["standing"]))
        .unwrap_or("proposed");
    let status_label = card
        .pointer("/status/label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| mrkdwn_inline(s, 48))
        .unwrap_or_else(|| badge_label(standing));

    let mut body = format!(
        "*{}* · {}",
        mrkdwn_inline(title, 140),
        lifecycle_label(&status_label, &status_label)
    );

    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(project) = data.and_then(|d| non_empty_str(&d["projectName"])) {
        meta_parts.push(mrkdwn_inline(project, 60));
    }
    if let Some(path) = data.and_then(|d| non_empty_str(&d["path"])) {
        let safe_path = mrkdwn_inline(path, 80).replace('`', "'");
        meta_parts.push(format!("`{safe_path}`"));
    }
    if !meta_parts.is_empty() {
        body.push('\n');
        body.push_str(&meta_parts.join(" · "));
    }

    if let Some(rationale) = data
        .and_then(|d| non_empty_str(&d["rationale"]))
        .or_else(|| non_empty_str(&card["summary"]))
    {
        body.push('\n');
        body.push_str(&mrkdwn_inline(rationale, 320));
    }

    let doc_id = data
        .and_then(|d| non_empty_str(&d["id"]))
        .and_then(|s| Uuid::parse_str(s).ok());
    let revision = data
        .and_then(|d| non_empty_str(&d["revision"]))
        .and_then(|s| Uuid::parse_str(s).ok());
    let project_id = data
        .and_then(|d| non_empty_str(&d["projectId"]))
        .and_then(|s| Uuid::parse_str(s).ok())
        .or(default_project_id);

    let is_proposed = standing.eq_ignore_ascii_case("proposed");
    let mut elements: Vec<Value> = Vec::new();
    if is_proposed
        && action_allowed(card, "accept")
        && let (Some(pid), Some(did), Some(rev)) = (project_id, doc_id, revision)
    {
        let value = format!("{pid}:{did}:{rev}");
        elements.push(json!({
            "type": "button",
            "action_id": super::slack::CHIEF_CARD_DECISION_ACCEPT_ACTION_ID,
            "style": "primary",
            "text": {"type": "plain_text", "text": "Accept"},
            "value": value,
        }));
        elements.push(json!({
            "type": "button",
            "action_id": super::slack::CHIEF_CARD_DECISION_REJECT_ACTION_ID,
            "style": "danger",
            "text": {"type": "plain_text", "text": "Reject"},
            "value": value,
        }));
    }
    if let Some(did) = doc_id {
        let open_value = match (project_id, revision) {
            (Some(pid), Some(rev)) => format!("{pid}:{did}:{rev}"),
            (Some(pid), None) => format!("{pid}:{did}"),
            (None, _) => did.to_string(),
        };
        let label = if is_proposed {
            "Read proposal"
        } else {
            "Read in Slack"
        };
        elements.push(json!({
            "type": "button",
            "action_id": super::slack::OPEN_DECISION_ACTION_ID,
            "text": {"type": "plain_text", "text": label},
            "value": open_value,
        }));
    }
    elements.push(safe_open_button(&link, "open_link"));

    let bounded = super::slack::api::bounded_section(&body);
    Some(vec![
        json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": bounded},
        }),
        json!({
            "type": "actions",
            "elements": elements,
        }),
    ])
}

/// Renders the settled in-place Slack Block Kit card after an inline Accept / Reject click on a
/// Chief reply Decision card.
pub(crate) fn decision_settled_blocks(
    title: &str,
    outcome_label: &str,
    actor_user_id: &str,
    open_value: Option<&str>,
    link_url: Option<&str>,
) -> Vec<Value> {
    let heading = mrkdwn_inline(title, 140);
    let body = format!(
        "*{heading}* · {} by <@{actor_user_id}>",
        lifecycle_label(
            outcome_label,
            &format!("*{}*", mrkdwn_inline(outcome_label, 48))
        )
    );
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": super::slack::api::bounded_section(&body)},
    })];
    let mut elements = Vec::new();
    if let Some(val) = open_value.filter(|v| !v.is_empty()) {
        elements.push(json!({
            "type": "button",
            "action_id": super::slack::OPEN_DECISION_ACTION_ID,
            "text": {"type": "plain_text", "text": "Read in Slack"},
            "value": val,
        }));
    }
    if let Some(url) = link_url {
        let link = CardLink {
            url: url.trim().to_owned(),
            label: format!("Open in {PRODUCT_NAME}"),
        };
        if link.is_safe_http() {
            elements.push(safe_open_button(&link, "open_link"));
        }
    }
    if !elements.is_empty() {
        blocks.push(json!({
            "type": "actions",
            "elements": elements,
        }));
    }
    blocks
}

/// Renders a compact native Slack Block Kit card for a single `CardKind::Thread` hit on a Chief
/// reply.
pub fn thread_card_blocks(card: &Value) -> Option<Vec<Value>> {
    let kind = card.get("kind")?.as_str().and_then(CardKind::parse)?;
    if kind != CardKind::Thread {
        return None;
    }
    let link = Descriptor::fallback_link_from_json(card)?;
    let data = card.get("data");
    let title = non_empty_str(&card["title"])
        .or_else(|| data.and_then(|d| non_empty_str(&d["title"])))
        .unwrap_or("Thread");
    let state = data
        .and_then(|d| non_empty_str(&d["state"]))
        .unwrap_or("active");
    let status_label = card
        .pointer("/status/label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| mrkdwn_inline(s, 48))
        .unwrap_or_else(|| badge_label(state));
    let phase = data
        .and_then(|d| non_empty_str(&d["phase"]))
        .filter(|p| !p.eq_ignore_ascii_case(state) && !p.eq_ignore_ascii_case(&status_label));

    let mut body = format!(
        "*{}* · {}",
        mrkdwn_inline(title, 140),
        lifecycle_label(&status_label, &status_label)
    );
    if let Some(stage) = phase {
        body.push_str(&format!(" · {}", mrkdwn_inline(stage, 48)));
    }
    if let Some(project) = data.and_then(|d| non_empty_str(&d["projectName"])) {
        body.push_str(&format!("\n{}", mrkdwn_inline(project, 60)));
    }
    if let Some(progress) = data
        .and_then(|d| non_empty_str(&d["progress"]))
        .or_else(|| non_empty_str(&card["summary"]))
    {
        body.push('\n');
        // A failure can name the Settings pages that repair it, on the instance the card opens.
        let origin = url::Url::parse(&link.url)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default();
        body.push_str(&crate::system_mcp::links::linkify_settings(
            &mrkdwn_inline(progress, 280),
            &origin,
        ));
    }

    let mut elements = vec![safe_open_button(&link, "open_link")];
    if let Some(change_url) = data.and_then(|d| non_empty_str(&d["changeUrl"])) {
        let change_link = CardLink {
            url: change_url.to_owned(),
            label: "Review change".into(),
        };
        if change_link.is_safe_http() && change_link.url != link.url {
            elements.push(safe_open_button(&change_link, "open_change_link"));
        }
    }

    let bounded = super::slack::api::bounded_section(&body);
    Some(vec![
        json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": bounded},
        }),
        json!({
            "type": "actions",
            "elements": elements,
        }),
    ])
}

/// Renders a compact native Slack Block Kit card for a single `CardKind::Change` hit on a Chief
/// reply: title + status badge, branch/diff stats/evidence/short headSha, compact file list, and
/// permission-gated `Approve and merge` / `Request changes` (pinned to exact `headSha`) + `Open in
/// Hamster`.
pub fn change_card_blocks(card: &Value, default_project_id: Option<Uuid>) -> Option<Vec<Value>> {
    let kind = card.get("kind")?.as_str().and_then(CardKind::parse)?;
    if kind != CardKind::Change {
        return None;
    }
    let link = Descriptor::fallback_link_from_json(card)?;
    let data = card.get("data");
    let title = non_empty_str(&card["title"])
        .or_else(|| data.and_then(|d| non_empty_str(&d["title"])))
        .unwrap_or("Change");
    let status_label = card
        .pointer("/status/label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| mrkdwn_inline(s, 48))
        .unwrap_or_else(|| {
            data.and_then(|d| non_empty_str(&d["status"]))
                .map(badge_label)
                .unwrap_or_else(|| "Awaiting review".to_owned())
        });

    let mut body = format!(
        "*{}* · {}",
        mrkdwn_inline(title, 140),
        lifecycle_label(&status_label, &status_label)
    );

    let mut meta: Vec<String> = Vec::new();
    if let Some(branch) =
        data.and_then(|d| non_empty_str(&d["branch"]).or_else(|| non_empty_str(&d["headBranch"])))
    {
        let safe_branch = mrkdwn_inline(branch, 60).replace('`', "'");
        meta.push(format!("`{safe_branch}`"));
    }

    let files_arr = data.and_then(|d| d.get("files")).and_then(Value::as_array);
    let file_count = data
        .and_then(|d| d["fileCount"].as_u64())
        .or_else(|| files_arr.map(|f| f.len() as u64))
        .filter(|&n| n > 0);
    let additions = data.and_then(|d| d["additions"].as_u64()).or_else(|| {
        files_arr
            .filter(|f| f.iter().any(|item| item["additions"].as_u64().is_some()))
            .map(|f| f.iter().filter_map(|item| item["additions"].as_u64()).sum())
    });
    let deletions = data.and_then(|d| d["deletions"].as_u64()).or_else(|| {
        files_arr
            .filter(|f| f.iter().any(|item| item["deletions"].as_u64().is_some()))
            .map(|f| f.iter().filter_map(|item| item["deletions"].as_u64()).sum())
    });
    if let Some(n) = file_count {
        let plural = if n == 1 { "" } else { "s" };
        match (additions, deletions) {
            (Some(a), Some(d)) => meta.push(format!("{n} file{plural} · +{a} −{d}")),
            _ => meta.push(format!("{n} file{plural}")),
        }
    }
    if let Some(merge_status) = data.and_then(|d| non_empty_str(&d["mergeStatus"])) {
        meta.push(mrkdwn_inline(merge_status, 32));
    }
    let head_sha = data
        .and_then(|d| non_empty_str(&d["headSha"]))
        .or_else(|| action_arg_str(card, "approve", "headSha"));
    if let Some(sha) = head_sha {
        let short_sha: String = sha.chars().take(7).collect();
        meta.push(format!("head `{}`", short_sha.replace('`', "")));
    }
    if let Some(ev_count) = data
        .and_then(|d| {
            d["evidenceCount"]
                .as_u64()
                .or_else(|| d["evidenceCheck"]["count"].as_u64())
        })
        .filter(|&n| n > 0)
    {
        meta.push(format!("Evidence attached ({ev_count})"));
    }
    if !meta.is_empty() {
        body.push('\n');
        body.push_str(&meta.join(" · "));
    }

    if let Some(files) = files_arr.filter(|f| !f.is_empty()) {
        let mut names: Vec<String> = files
            .iter()
            .take(3)
            .filter_map(|f| {
                f.as_str()
                    .or_else(|| f["path"].as_str())
                    .or_else(|| f["name"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|p| {
                        let base = p.rsplit('/').next().unwrap_or(p);
                        format!("`{}`", mrkdwn_inline(base, 40).replace('`', "'"))
                    })
            })
            .collect();
        if files.len() > 3 {
            names.push(format!("_+{} more_", files.len() - 3));
        }
        if !names.is_empty() {
            body.push('\n');
            body.push_str(&names.join(" · "));
        }
    } else if let Some(summary) = non_empty_str(&card["summary"]) {
        body.push('\n');
        body.push_str(&mrkdwn_inline(summary, 240));
    }

    let change_id = data
        .and_then(|d| non_empty_str(&d["changeId"]).or_else(|| non_empty_str(&d["id"])))
        .or_else(|| action_arg_str(card, "approve", "changeId"));
    let project_id = data
        .and_then(|d| non_empty_str(&d["projectId"]))
        .and_then(|s| Uuid::parse_str(s).ok())
        .or(default_project_id);
    let can_approve = data
        .and_then(|d| d["canApprove"].as_bool())
        .unwrap_or_else(|| action_allowed(card, "approve"));

    let mut elements = Vec::new();
    if can_approve && let (Some(pid), Some(cid), Some(sha)) = (project_id, change_id, head_sha) {
        let value = format!("{pid}:{cid}:{sha}");
        if value.len() <= 256 {
            elements.push(json!({
                "type": "button",
                "action_id": super::slack::CHIEF_CARD_CHANGE_APPROVE_ACTION_ID,
                "style": "primary",
                "text": {"type": "plain_text", "text": "Approve and merge"},
                "value": value,
            }));
            elements.push(json!({
                "type": "button",
                "action_id": super::slack::CHIEF_CARD_CHANGE_REJECT_ACTION_ID,
                "style": "danger",
                "text": {"type": "plain_text", "text": "Request changes"},
                "value": value,
            }));
        }
    }
    elements.push(safe_open_button(&link, "open_link"));

    let bounded = super::slack::api::bounded_section(&body);
    Some(vec![
        json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": bounded},
        }),
        json!({
            "type": "actions",
            "elements": elements,
        }),
    ])
}

/// Column layout mode for the Slack assistant split-pane native `table` status card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusTableMode {
    /// "What's waiting on me": `# | Item | Type` (drops redundant "Waiting on you" status).
    WaitingOnMe,
    /// "Status for #channel": `# | Item | Status`.
    ChannelStatus,
}

/// One row in the Slack assistant split-pane native `table` status card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatusTableRow {
    pub(crate) title: String,
    pub(crate) url: Option<String>,
    /// Third column text: `Type` in [`StatusTableMode::WaitingOnMe`] (`Proposal`, `Change`,
    /// `Question`, `Thread`) or `Status` in [`StatusTableMode::ChannelStatus`].
    pub(crate) detail: String,
}

/// One fail-closed quick action for a row in the split-pane status `table`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StatusQuickAction {
    AcceptDecision {
        row_number: usize,
        title: String,
        project_id: Uuid,
        doc_id: Uuid,
        revision: Uuid,
    },
    ReviewDecision {
        row_number: usize,
        title: String,
        project_id: Uuid,
        doc_id: Uuid,
        revision: Option<Uuid>,
    },
    ApproveChange {
        row_number: usize,
        title: String,
        project_id: Uuid,
        change_id: String,
        head_sha: String,
    },
}

/// Decoded option value from the split-pane status table's `static_select` dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedStatusSelectAction {
    AcceptDecision { row_number: usize, value: String },
    ApproveChange { row_number: usize, value: String },
    ReviewDecision { row_number: usize, value: String },
}

impl ParsedStatusSelectAction {
    pub(crate) fn row_number(&self) -> usize {
        match self {
            Self::AcceptDecision { row_number, .. }
            | Self::ApproveChange { row_number, .. }
            | Self::ReviewDecision { row_number, .. } => *row_number,
        }
    }

    fn to_single_button(&self) -> Value {
        match self {
            Self::AcceptDecision { row_number, value } => json!({
                "type": "button",
                "action_id": super::slack::CHIEF_CARD_DECISION_ACCEPT_ACTION_ID,
                "style": "primary",
                "text": {"type": "plain_text", "text": plain_text_cut(&format!("Accept #{row_number}"), SLACK_BUTTON_LABEL_MAX)},
                "value": value,
            }),
            Self::ApproveChange { row_number, value } => json!({
                "type": "button",
                "action_id": super::slack::CHIEF_CARD_CHANGE_APPROVE_ACTION_ID,
                "style": "primary",
                "text": {"type": "plain_text", "text": plain_text_cut(&format!("Approve #{row_number}"), SLACK_BUTTON_LABEL_MAX)},
                "value": value,
            }),
            Self::ReviewDecision { row_number, value } => json!({
                "type": "button",
                "action_id": super::slack::OPEN_DECISION_ACTION_ID,
                "text": {"type": "plain_text", "text": plain_text_cut(&format!("Review #{row_number}"), SLACK_BUTTON_LABEL_MAX)},
                "value": value,
            }),
        }
    }
}

/// Parses a `static_select` option value emitted by [`assistant_status_blocks`].
/// Expected format: `<accept|approve|review>:<row_number>:<existing_action_value>`.
#[must_use]
pub(crate) fn parse_status_select_value(raw: &str) -> Option<ParsedStatusSelectAction> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > SLACK_OPTION_VALUE_MAX {
        return None;
    }
    let (kind, rest) = trimmed.split_once(':')?;
    let (row_str, payload) = rest.split_once(':')?;
    let row_number = row_str.parse::<usize>().ok().filter(|&n| n >= 1)?;
    let payload = payload.trim();
    if payload.is_empty() {
        return None;
    }
    match kind {
        "accept" => Some(ParsedStatusSelectAction::AcceptDecision {
            row_number,
            value: payload.to_owned(),
        }),
        "approve" => Some(ParsedStatusSelectAction::ApproveChange {
            row_number,
            value: payload.to_owned(),
        }),
        "review" => Some(ParsedStatusSelectAction::ReviewDecision {
            row_number,
            value: payload.to_owned(),
        }),
        _ => None,
    }
}

/// Extracts the 1-based row number from a single-item status button label such as `"Accept #1"`
/// or `"Approve #2"`.
#[must_use]
pub(crate) fn parse_row_number_from_button_label(label: &str) -> Option<usize> {
    let (_, rest) = label.rsplit_once('#')?;
    rest.trim().parse::<usize>().ok().filter(|&n| n >= 1)
}

struct EncodedStatusAction {
    parsed: ParsedStatusSelectAction,
    option_text: String,
    option_value: String,
}

fn encode_status_action(action: &StatusQuickAction) -> Option<EncodedStatusAction> {
    let (kind_prefix, row_number, title, payload) = match action {
        StatusQuickAction::AcceptDecision {
            row_number,
            title,
            project_id,
            doc_id,
            revision,
        } => (
            "accept",
            *row_number,
            title.as_str(),
            format!("{project_id}:{doc_id}:{revision}"),
        ),
        StatusQuickAction::ReviewDecision {
            row_number,
            title,
            project_id,
            doc_id,
            revision,
        } => {
            let payload = match revision {
                Some(rev) => format!("{project_id}:{doc_id}:{rev}"),
                None => format!("{project_id}:{doc_id}"),
            };
            ("review", *row_number, title.as_str(), payload)
        }
        StatusQuickAction::ApproveChange {
            row_number,
            title,
            project_id,
            change_id,
            head_sha,
        } => {
            let cid = change_id.trim();
            let sha = head_sha.trim();
            if cid.is_empty() || sha.is_empty() {
                return None;
            }
            (
                "approve",
                *row_number,
                title.as_str(),
                format!("{project_id}:{cid}:{sha}"),
            )
        }
    };
    if row_number == 0 {
        return None;
    }
    let option_value = format!("{kind_prefix}:{row_number}:{payload}");
    if option_value.len() > SLACK_OPTION_VALUE_MAX {
        return None;
    }
    let parsed = parse_status_select_value(&option_value)?;
    let clean_title = sanitize_table_cell(title, SLACK_BUTTON_LABEL_MAX);
    let display_title = if clean_title.is_empty() {
        "Untitled".to_owned()
    } else {
        clean_title
    };
    let option_text = plain_text_cut(
        &format!("#{row_number} · {display_title}"),
        SLACK_BUTTON_LABEL_MAX,
    );
    Some(EncodedStatusAction {
        parsed,
        option_text,
        option_value,
    })
}

/// Sanitizes plain text for Slack `table` cells (`raw_text` or `rich_text` link text):
/// strips control characters, collapses whitespace, neutralizes broadcast mentions
/// (`@channel`, `@here`, `@everyone`, `<!channel>`, `<!here>`, `<!everyone>`, `<!subteam`),
/// and bounds display length.
fn sanitize_table_cell(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = collapsed.chars().collect();
    let mut out = String::with_capacity(collapsed.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '@' {
            let rest: String = chars[i + 1..]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase();
            let word = ["channel", "here", "everyone"]
                .into_iter()
                .find(|word| rest.starts_with(word));
            if let Some(word) = word {
                let after = chars.get(i + 1 + word.len()).copied();
                if after.is_none_or(|ch| !ch.is_ascii_alphanumeric()) {
                    out.push('@');
                    out.push('\u{200b}');
                    i += 1;
                    continue;
                }
            }
        } else if c == '<' && chars.get(i + 1) == Some(&'!') {
            out.push('<');
            out.push('\u{200b}');
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    plain_text_cut(&out, max_chars)
}

fn build_status_select(options: Vec<Value>) -> Value {
    json!({
        "type": "static_select",
        "action_id": super::slack::ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID,
        "placeholder": {"type": "plain_text", "text": "Accept item…"},
        "options": options,
    })
}

/// Renders a Slack Block Kit split-pane status reply:
/// - Section header (+ optional subtitle)
/// - One native Slack `"type": "table"` block (3 compact columns: `# | Item | Type` for
///   [`StatusTableMode::WaitingOnMe`] or `# | Item | Status` for [`StatusTableMode::ChannelStatus`],
///   capped at [`STATUS_TABLE_MAX_ROWS`] data rows)
/// - Single-row adaptive `"type": "actions"` bar (`block_id: "assistant_status_actions"`):
///   - N == 0 actionable items: `[Open in Hamster]`
///   - N == 1 actionable item: `[Accept #1]` / `[Approve #1]` / `[Review #1]` + `[Open in Hamster]`
///   - N >= 2 actionable items: native `static_select` (`"Accept item…"`) + `[Open in Hamster]`
pub(crate) fn assistant_status_blocks(
    heading: &str,
    subtitle: Option<&str>,
    note: Option<&str>,
    mode: StatusTableMode,
    rows: &[StatusTableRow],
    actions: &[StatusQuickAction],
    studio_url: Option<&str>,
) -> Vec<Value> {
    let mut header = format!("*{}*", mrkdwn_inline(heading, 140));
    if let Some(sub) = subtitle.map(str::trim).filter(|s| !s.is_empty()) {
        header.push('\n');
        header.push_str(&mrkdwn_inline(sub, 240));
    }
    if let Some(note) = note {
        header.push('\n');
        header.push_str(&mrkdwn_inline(note, 240));
    } else if rows.is_empty() {
        header.push_str("\nAll caught up — nothing waiting on you right now.");
    }
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": super::slack::api::bounded_section(&header)},
    })];

    if !rows.is_empty() {
        let third_col_header = match mode {
            StatusTableMode::WaitingOnMe => "Type",
            StatusTableMode::ChannelStatus => "Status",
        };
        let mut table_rows = Vec::with_capacity(rows.len().min(STATUS_TABLE_MAX_ROWS) + 1);
        table_rows.push(json!([
            {"type": "raw_text", "text": "#"},
            {"type": "raw_text", "text": "Item"},
            {"type": "raw_text", "text": third_col_header},
        ]));
        for (idx, row) in rows.iter().take(STATUS_TABLE_MAX_ROWS).enumerate() {
            let safe_title = {
                let s = sanitize_table_cell(&row.title, 80);
                if s.is_empty() {
                    "Untitled".to_owned()
                } else {
                    s
                }
            };
            let item_cell = if let Some(candidate) = row.url.as_deref() {
                let link = CardLink {
                    url: candidate.trim().to_owned(),
                    label: safe_title.clone(),
                };
                if link.is_safe_http() {
                    json!({
                        "type": "rich_text",
                        "elements": [{
                            "type": "rich_text_section",
                            "elements": [{
                                "type": "link",
                                "url": link.url,
                                "text": safe_title,
                            }],
                        }],
                    })
                } else {
                    json!({"type": "raw_text", "text": safe_title})
                }
            } else {
                json!({"type": "raw_text", "text": safe_title})
            };
            let safe_detail = {
                let s = sanitize_table_cell(&row.detail, 36);
                if s.is_empty() { "—".to_owned() } else { s }
            };
            table_rows.push(json!([
                {"type": "raw_text", "text": (idx + 1).to_string()},
                item_cell,
                {"type": "raw_text", "text": safe_detail},
            ]));
        }
        blocks.push(json!({
            "type": "table",
            "column_settings": [
                {"align": "left", "is_wrapped": false},
                {"align": "left", "is_wrapped": true},
                {"align": "left", "is_wrapped": true},
            ],
            "rows": table_rows,
        }));
    }

    let encoded: Vec<EncodedStatusAction> = actions
        .iter()
        .filter_map(encode_status_action)
        .take(SLACK_SELECT_MAX_OPTIONS)
        .collect();

    let mut elements: Vec<Value> = Vec::with_capacity(2);
    match encoded.as_slice() {
        [] => {}
        [single] => {
            elements.push(single.parsed.to_single_button());
        }
        many => {
            let options: Vec<Value> = many
                .iter()
                .map(|item| {
                    json!({
                        "text": {"type": "plain_text", "text": item.option_text},
                        "value": item.option_value,
                    })
                })
                .collect();
            elements.push(build_status_select(options));
        }
    }

    if let Some(url) = studio_url {
        let link = CardLink {
            url: url.trim().to_owned(),
            label: format!("Open in {PRODUCT_NAME}"),
        };
        if link.is_safe_http() {
            elements.push(safe_open_button(&link, "open_link"));
        }
    }
    if !elements.is_empty() {
        blocks.push(json!({
            "type": "actions",
            "block_id": ASSISTANT_STATUS_ACTIONS_BLOCK_ID,
            "elements": elements,
        }));
    }

    blocks.truncate(SLACK_MAX_BLOCKS);
    blocks
}

/// Updates an existing split-pane status message's Block Kit blocks in place after a fail-closed
/// Accept or Approve completes:
/// - Preserves the `table` block and marks the acted row's 3rd column as `outcome_label`
///   (`"Accepted"` / `"Approved"`).
/// - Updates the `"Waiting on you (<n>)"` header count if present.
/// - Updates the single-row `assistant_status_actions` bar so the `static_select` drops the acted
///   option, shrinks to `[Accept #<row>]` / `[Approve #<row>]` when 1 option remains, or keeps
///   only `[Open in Hamster]` when 0 actionable items remain.
pub(crate) fn update_assistant_status_blocks_after_action(
    blocks: &[Value],
    acted_row: Option<usize>,
    selected_option_value: Option<&str>,
    acted_action_value: &str,
    outcome_label: &str,
) -> Option<Vec<Value>> {
    if blocks.is_empty() {
        return None;
    }
    let mut updated = blocks.to_vec();
    let mut resolved_row = acted_row;
    if resolved_row.is_none()
        && let Some(raw_opt) = selected_option_value
        && let Some(parsed) = parse_status_select_value(raw_opt)
    {
        resolved_row = Some(parsed.row_number());
    }

    let mut found_actions = false;
    for block in &mut updated {
        if block.get("type").and_then(Value::as_str) == Some("actions")
            && block.get("block_id").and_then(Value::as_str)
                == Some(ASSISTANT_STATUS_ACTIONS_BLOCK_ID)
        {
            found_actions = true;
            let existing = block
                .get("elements")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let open_link = existing
                .iter()
                .find(|el| el.get("action_id").and_then(Value::as_str) == Some("open_link"))
                .cloned();
            let mut new_elements: Vec<Value> = Vec::with_capacity(2);

            if let Some(select) = existing.iter().find(|el| {
                el.get("type").and_then(Value::as_str) == Some("static_select")
                    && el.get("action_id").and_then(Value::as_str)
                        == Some(super::slack::ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID)
            }) {
                let remaining: Vec<Value> = select
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|opts| {
                        opts.iter()
                            .filter(|opt| {
                                let opt_val =
                                    opt.get("value").and_then(Value::as_str).unwrap_or_default();
                                if let Some(sel_val) = selected_option_value
                                    && opt_val == sel_val
                                {
                                    return false;
                                }
                                if let Some(parsed) = parse_status_select_value(opt_val) {
                                    let same_payload = match &parsed {
                                        ParsedStatusSelectAction::AcceptDecision {
                                            value, ..
                                        }
                                        | ParsedStatusSelectAction::ApproveChange {
                                            value, ..
                                        }
                                        | ParsedStatusSelectAction::ReviewDecision {
                                            value, ..
                                        } => value == acted_action_value,
                                    };
                                    if same_payload {
                                        if resolved_row.is_none() {
                                            resolved_row = Some(parsed.row_number());
                                        }
                                        return false;
                                    }
                                }
                                true
                            })
                            .take(SLACK_SELECT_MAX_OPTIONS)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();

                match remaining.as_slice() {
                    [] => {}
                    [single] => {
                        if let Some(val) = single.get("value").and_then(Value::as_str)
                            && let Some(parsed) = parse_status_select_value(val)
                        {
                            new_elements.push(parsed.to_single_button());
                        }
                    }
                    _ => {
                        new_elements.push(build_status_select(remaining));
                    }
                }
            }
            // If it was a single action button (N == 1), it is now settled so 0 actions remain.

            if let Some(open_btn) = open_link {
                new_elements.push(open_btn);
            }
            block["elements"] = Value::Array(new_elements);
        }
    }

    if !found_actions {
        return None;
    }

    let safe_outcome = {
        let s = sanitize_table_cell(outcome_label, 36);
        if s.is_empty() { "Done".to_owned() } else { s }
    };

    let mut resolved_pending_row = false;
    for block in &mut updated {
        if block.get("type").and_then(Value::as_str) == Some("table")
            && let Some(table_rows) = block.get_mut("rows").and_then(Value::as_array_mut)
        {
            if let Some(target_row) = resolved_row {
                let target_str = target_row.to_string();
                for row in table_rows.iter_mut().skip(1) {
                    if let Some(cells) = row.as_array_mut()
                        && cells.len() >= 3
                        && cells[0].get("text").and_then(Value::as_str) == Some(target_str.as_str())
                    {
                        resolved_pending_row = !matches!(
                            cells[2]["text"].as_str(),
                            Some("Accepted" | "Approved" | "Rejected")
                        );
                        cells[2] = json!({"type": "raw_text", "text": safe_outcome});
                        break;
                    }
                }
            }
        }
    }

    if resolved_pending_row
        && let Some(first) = updated.first_mut()
        && first.get("type").and_then(Value::as_str) == Some("section")
        && let Some(text) = first.pointer("/text/text").and_then(Value::as_str)
        && let Some(rest) = text.strip_prefix("*Waiting on you (")
        && let Some((count, tail)) = rest.split_once(")*")
        && let Ok(pending) = count.trim_end_matches('+').parse::<usize>()
    {
        let plus = if count.ends_with('+') { "+" } else { "" };
        let pending = pending.saturating_sub(1);
        let updated_header = format!("*Waiting on you ({pending}{plus})*{tail}");
        first["text"]["text"] = Value::String(super::slack::api::bounded_section(&updated_header));
    }

    // Remove empty actions blocks (when no open_link existed and 0 actions remain).
    updated.retain(|block| {
        !(block.get("type").and_then(Value::as_str) == Some("actions")
            && block
                .get("elements")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty))
    });
    updated.truncate(SLACK_MAX_BLOCKS);
    Some(updated)
}

/// Renders the settled in-place Slack Block Kit card after an inline Approve / Request changes
/// click on a Chief reply Change card.
pub(crate) fn change_settled_blocks(
    title: &str,
    outcome_label: &str,
    actor_user_id: &str,
    link_url: Option<&str>,
) -> Vec<Value> {
    let heading = mrkdwn_inline(title, 140);
    let body = format!(
        "*{heading}* · {} by <@{actor_user_id}>",
        lifecycle_label(
            outcome_label,
            &format!("*{}*", mrkdwn_inline(outcome_label, 48))
        )
    );
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": super::slack::api::bounded_section(&body)},
    })];
    if let Some(url) = link_url {
        let link = CardLink {
            url: url.trim().to_owned(),
            label: format!("Open in {PRODUCT_NAME}"),
        };
        if link.is_safe_http() {
            blocks.push(json!({
                "type": "actions",
                "elements": [safe_open_button(&link, "open_link")],
            }));
        }
    }
    blocks
}

/// Renders a compact native Slack Block Kit card for a single `CardKind::Message` hit on a Chief
/// reply, with an inline `Got it` acknowledge button when permitted.
pub fn message_card_blocks(card: &Value) -> Option<Vec<Value>> {
    let kind = card.get("kind")?.as_str().and_then(CardKind::parse)?;
    if kind != CardKind::Message {
        return None;
    }
    let link = Descriptor::fallback_link_from_json(card)?;
    let data = card.get("data");
    let title = non_empty_str(&card["title"]).unwrap_or("Teammate message");
    let status_label = card
        .pointer("/status/label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| mrkdwn_inline(s, 32));
    let mut header = format!("*{}*", mrkdwn_inline(title, 100));
    if let Some(person) = data.and_then(|d| non_empty_str(&d["recipient"])) {
        header.push_str(&format!(" · {}", mrkdwn_inline(person, 60)));
    } else if let Some(status) = status_label {
        header.push_str(&format!(" · {status}"));
    }

    let mut body = header;
    if let Some(msg_body) = data
        .and_then(|d| non_empty_str(&d["body"]))
        .or_else(|| non_empty_str(&card["summary"]))
    {
        body.push('\n');
        body.push_str(&mrkdwn_inline(msg_body, 600));
    }

    let msg_id = data
        .and_then(|d| non_empty_str(&d["messageId"]))
        .or_else(|| action_arg_str(card, "ack", "messageId"))
        .and_then(|s| Uuid::parse_str(s).ok());
    let mut elements = Vec::new();
    if action_allowed(card, "ack")
        && let Some(id) = msg_id
    {
        elements.push(json!({
            "type": "button",
            "action_id": super::slack::CHIEF_CARD_MESSAGE_ACK_ACTION_ID,
            "style": "primary",
            "text": {"type": "plain_text", "text": "Got it"},
            "value": id.to_string(),
        }));
    }
    elements.push(safe_open_button(&link, "open_link"));

    let bounded = super::slack::api::bounded_section(&body);
    Some(vec![
        json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": bounded},
        }),
        json!({
            "type": "actions",
            "elements": elements,
        }),
    ])
}

/// Renders the settled in-place Slack Block Kit card after clicking `Got it` on a Chief reply
/// Message card.
pub(crate) fn message_acked_blocks(
    title: &str,
    actor_user_id: &str,
    link_url: Option<&str>,
) -> Vec<Value> {
    let heading = mrkdwn_inline(title, 140);
    let body = format!(
        "*{heading}* · {} *Seen* by <@{actor_user_id}>",
        Status::Done.icon()
    );
    let mut blocks = vec![json!({
        "type": "section",
        "text": {"type": "mrkdwn", "text": super::slack::api::bounded_section(&body)},
    })];
    if let Some(url) = link_url {
        let link = CardLink {
            url: url.trim().to_owned(),
            label: format!("Open in {PRODUCT_NAME}"),
        };
        if link.is_safe_http() {
            blocks.push(json!({
                "type": "actions",
                "elements": [safe_open_button(&link, "open_link")],
            }));
        }
    }
    blocks
}

/// Renders a compact native Slack Block Kit card for any supported Chief reply `card` descriptor:
/// list read cards (`decisions`, `threads`, `guidance`) and single-hit interactive cards
/// (`decision`, `thread`, `change`, `message`).
pub fn chief_reply_card_blocks(
    card: &Value,
    default_project_id: Option<Uuid>,
) -> Option<Vec<Value>> {
    let kind = card.get("kind")?.as_str().and_then(CardKind::parse)?;
    match kind {
        CardKind::Decisions | CardKind::Threads | CardKind::Guidance => read_card_blocks(card),
        CardKind::Decision => decision_card_blocks(card, default_project_id),
        CardKind::Thread => thread_card_blocks(card),
        CardKind::Change => change_card_blocks(card, default_project_id),
        CardKind::Message => message_card_blocks(card),
        CardKind::Question | CardKind::Source | CardKind::Notice | CardKind::Capture => None,
    }
}

/// The first sentence of `text`, or all of it. A stop ends a sentence only before a space and
/// outside a Markdown link, so an address or a link's title is never cut.
fn first_sentence(text: &str) -> &str {
    // Open brackets, then whether an address `(…)` or a Slack link `<https://…|title>` is open.
    let (mut label, mut address, mut angle) = (0usize, false, false);
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next = chars.peek().map(|(_, c)| *c);
        match c {
            '[' => label += 1,
            ']' => {
                label = label.saturating_sub(1);
                address = label == 0 && next == Some('(');
            }
            ')' => address = false,
            '<' => angle = text[at..].starts_with("<http"),
            '>' => angle = false,
            '.' | '!' | '?'
                if label == 0 && !address && !angle && next.is_none_or(char::is_whitespace) =>
            {
                return text[..=at].trim();
            }
            _ => {}
        }
    }
    text
}

/// Compacts Chief's prose lead-in when a native Slack Block Kit card renders directly below it,
/// avoiding double-verbosity where Chief repeats every card field (`Title:`, `Standing:`, `Why:`,
/// `Path:`, or bulleted item dumps) verbatim above the card.
///
/// Short replies (<= 240 chars, single paragraph, no bullet lists) are returned unchanged.
pub(crate) fn compact_lead_for_card(text: &str, card: &Value) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_list_or_fields = trimmed.lines().any(|line| {
        let l = line.trim_start();
        l.starts_with("- ")
            || l.starts_with("* ")
            || l.starts_with("• ")
            || l.starts_with("**Title:")
            || l.starts_with("**Standing:")
            || l.starts_with("**Why:")
            || l.starts_with("**Path:")
            || l.starts_with("**Status:")
            || l.starts_with("Title:")
            || l.starts_with("Standing:")
            || l.starts_with("Why:")
            || l.starts_with("Path:")
    });
    let card_title = non_empty_str(&card["title"]).unwrap_or_default();
    let repeats_title = card_title.len() >= 12
        && trimmed
            .to_ascii_lowercase()
            .contains(&card_title.to_ascii_lowercase());
    let multi_paragraph = trimmed.contains("\n\n");

    if trimmed.chars().count() <= 240 && !has_list_or_fields && !multi_paragraph {
        return trimmed.to_owned();
    }
    if !has_list_or_fields && !repeats_title {
        return trimmed.to_owned();
    }

    // Extract the first non-empty lead line (skipping markdown heading markers or field dumps).
    let first_line = trimmed
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("- ")
                && !line.starts_with("* ")
                && !line.starts_with("• ")
                && !line.starts_with("**Title:")
                && !line.starts_with("**Standing:")
                && !line.starts_with("**Why:")
                && !line.starts_with("**Path:")
                && !line.starts_with("Title:")
                && !line.starts_with("Standing:")
        })
        .map(|line| line.trim_start_matches('#').trim())
        .filter(|line| !line.is_empty());

    if let Some(lead) = first_line {
        // Keep up to the first sentence when the first paragraph is itself long.
        let candidate = if lead.chars().count() > 220 {
            first_sentence(lead)
        } else {
            lead
        };
        // A cut link opens nothing, so a lead with one stays whole.
        if candidate.contains("://") {
            return candidate.to_owned();
        }
        return plain_text_cut(candidate, 240);
    }

    match card
        .get("kind")
        .and_then(Value::as_str)
        .and_then(CardKind::parse)
    {
        Some(CardKind::Decision) => "Here's the decision:".to_owned(),
        Some(CardKind::Decisions) => "Here are the decisions:".to_owned(),
        Some(CardKind::Thread) => "Here's the thread:".to_owned(),
        Some(CardKind::Threads) => "Here are the threads:".to_owned(),
        Some(CardKind::Change) => "Here's the change:".to_owned(),
        Some(CardKind::Guidance) => "Here's the project guidance:".to_owned(),
        Some(CardKind::Message) => "Here's the message:".to_owned(),
        _ => plain_text_cut(trimmed, 240),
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
            "link": {"url": "https://foundry.tryhamster.com/knowledge/doc-1", "label": "Review in Hamster"}
        });
        let button = fallback_action_from_json(&safe_card).expect("safe link builds button");
        assert_eq!(button.action_id, "open_link");
        assert_eq!(button.label, "Review in Hamster");
        assert_eq!(button.url, "https://foundry.tryhamster.com/knowledge/doc-1");
    }

    #[test]
    fn fallback_blocks_and_text_render_summary_and_link() {
        let descriptor = Descriptor::v1(
            CardKind::Guidance,
            "Project guidance",
            "Three accepted decisions apply before building.",
            CardLink {
                url: "https://foundry.tryhamster.com/#knowledge".into(),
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
            "https://foundry.tryhamster.com/#knowledge"
        );

        let text = fallback_text(&descriptor);
        assert_eq!(
            text,
            "Three accepted decisions apply before building.\n\n[Read guidance in Hamster](https://foundry.tryhamster.com/#knowledge)"
        );
    }

    #[test]
    fn fallback_text_escapes_slack_and_markdown_delimiters_in_label() {
        let descriptor = Descriptor::v1(
            CardKind::Decision,
            "Decision",
            "Proposal waiting.",
            CardLink {
                url: "https://foundry.tryhamster.com/knowledge/doc-1".into(),
                label: "Review [now] <!channel> | A & B\nNext".into(),
            },
        );
        let text = fallback_text(&descriptor);
        assert!(
            !text.contains("<!channel>"),
            "must neutralize broadcast mention: {text}"
        );
        assert!(
            !text.contains("[now]"),
            "must escape markdown brackets: {text}"
        );
        assert!(!text.contains('|'), "must neutralize pipe: {text}");
        assert!(text.contains("&amp;"), "must escape ampersand: {text}");
        assert!(text.contains("&lt;\u{200b}!channel&gt;"), "{text}");
        assert!(text.contains("\\[now\\]"), "{text}");
        assert!(
            !text.split("\n\n").nth(1).unwrap_or_default().contains('\n'),
            "must flatten newlines inside link label: {text}"
        );

        // Unsafe URL with delimiter or newline omits the link entirely.
        let unsafe_url = Descriptor::v1(
            CardKind::Decision,
            "Decision",
            "Proposal waiting.",
            CardLink {
                url: "https://foundry.tryhamster.com/doc\n(evil)".into(),
                label: "Review".into(),
            },
        );
        assert_eq!(fallback_text(&unsafe_url), "Proposal waiting.");
    }

    #[test]
    fn source_picker_renders_checkboxes_and_save_button_for_single_account_up_to_ten_repos() {
        let project_id = Uuid::new_v4();
        let listed = json!({
            "provider": "github",
            "canConfigure": true,
            "available": [
                {"fullName": "acme/api", "account": "acme", "installationId": 42, "private": true, "selected": true},
                {"fullName": "acme/web", "account": "acme", "installationId": 42, "private": false, "selected": false}
            ]
        });
        let settings_url =
            format!("https://foundry.tryhamster.com/#settings/projects/{project_id}/source");
        let picker = source_picker_from_list(
            project_id,
            &listed,
            settings_url.clone(),
            "Open Source settings in Hamster".into(),
        )
        .expect("single-account <=10 repos builds inline picker");
        let blocks = source_picker_blocks(&picker);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["type"], "section");
        assert_eq!(blocks[1]["type"], "actions");
        assert_eq!(
            blocks[1]["block_id"],
            super::super::slack::SOURCE_REPOS_BLOCK_ID
        );
        assert_eq!(blocks[1]["elements"][0]["type"], "checkboxes");
        assert_eq!(
            blocks[1]["elements"][0]["action_id"],
            super::super::slack::SOURCE_REPOS_CHECKBOXES_ACTION_ID
        );
        assert_eq!(
            blocks[1]["elements"][0]["options"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            blocks[1]["elements"][0]["initial_options"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            blocks[1]["elements"][0]["initial_options"][0]["value"],
            "acme/api"
        );
        assert_eq!(
            blocks[2]["elements"][0]["action_id"],
            super::super::slack::SOURCE_REPOS_SAVE_ACTION_ID
        );
        assert_eq!(blocks[2]["elements"][0]["value"], project_id.to_string());
        assert_eq!(blocks[2]["elements"][1]["action_id"], "open_link");
        assert_eq!(blocks[2]["elements"][1]["url"], settings_url);
    }

    #[test]
    fn source_picker_falls_back_when_over_ten_repos_multi_account_or_unpermitted() {
        let project_id = Uuid::new_v4();
        let url = format!("https://foundry.tryhamster.com/#settings/projects/{project_id}/source");

        // > 10 repos -> None
        let eleven: Vec<Value> = (0..11)
            .map(|i| json!({"fullName": format!("acme/repo-{i}"), "account": "acme", "installationId": 1, "selected": false}))
            .collect();
        assert!(
            source_picker_from_list(
                project_id,
                &json!({"provider": "github", "canConfigure": true, "available": eleven}),
                url.clone(),
                "Open".into(),
            )
            .is_none()
        );

        // Multiple accounts -> None
        assert!(source_picker_from_list(
            project_id,
            &json!({
                "provider": "github",
                "canConfigure": true,
                "available": [
                    {"fullName": "acme/a", "account": "acme", "installationId": 1, "selected": false},
                    {"fullName": "beta/b", "account": "beta", "installationId": 2, "selected": false}
                ]
            }),
            url.clone(),
            "Open".into(),
        )
        .is_none());

        // No permission -> None
        assert!(source_picker_from_list(
            project_id,
            &json!({
                "provider": "github",
                "canConfigure": false,
                "available": [{"fullName": "acme/a", "account": "acme", "installationId": 1, "selected": false}]
            }),
            url.clone(),
            "Open".into(),
        )
        .is_none());

        // Unsafe URL -> None
        assert!(source_picker_from_list(
            project_id,
            &json!({
                "provider": "github",
                "canConfigure": true,
                "available": [{"fullName": "acme/a", "account": "acme", "installationId": 1, "selected": false}]
            }),
            "javascript:alert(1)".into(),
            "Open".into(),
        )
        .is_none());
    }

    #[test]
    fn source_saved_and_error_blocks_escape_mrkdwn_and_keep_safe_link() {
        let url = "https://foundry.tryhamster.com/#settings/projects/p-1/source";
        let saved = source_saved_blocks(&["acme/web<!channel>".into()], url);
        let saved_text = saved[0]["text"]["text"].as_str().unwrap();
        assert!(!saved_text.contains("<!channel>"));
        assert_eq!(saved[1]["elements"][0]["action_id"], "open_link");

        let err = source_error_blocks("Access denied <!here>", url);
        let err_text = err[0]["text"]["text"].as_str().unwrap();
        assert!(!err_text.contains("<!here>"));
        assert_eq!(err[1]["elements"][0]["action_id"], "open_link");
    }

    #[test]
    fn read_card_blocks_renders_decisions_threads_and_guidance_within_slack_limits() {
        // 1. decisions: caps at 5 rows, shows overflow, escapes mrkdwn, only open_link button.
        let decision_items: Vec<Value> = (1..=7)
            .map(|i| {
                json!({
                    "id": format!("doc-{i}"),
                    "title": format!("Decision {i} <!channel> | A & B"),
                    "standing": if i == 1 { "proposed" } else { "accepted" },
                    "group": if i == 1 { "mine" } else { "recent" },
                    "studioUrl": if i == 2 {
                        "javascript:alert(1)".to_owned()
                    } else {
                        format!("https://foundry.tryhamster.com/knowledge/doc-{i}")
                    }
                })
            })
            .collect();
        let decisions_card = json!({
            "kind": "decisions",
            "title": "Decisions",
            "status": {"label": "1 waiting on you", "tone": "attention"},
            "summary": "1 decision(s) waiting on your input.",
            "link": {
                "url": "https://foundry.tryhamster.com/#knowledge",
                "label": "Open Knowledge in Hamster with an intentionally very long button label exceeding seventy five characters"
            },
            "data": {"items": decision_items, "total": 7}
        });
        let blocks = read_card_blocks(&decisions_card).expect("decisions read card");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "section");
        let mrkdwn = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(mrkdwn.chars().count() <= 3000);
        assert!(
            !mrkdwn.contains("<!channel>"),
            "must escape broadcast mention: {mrkdwn}"
        );
        assert!(
            !mrkdwn.contains("javascript:alert"),
            "must reject unsafe row URL: {mrkdwn}"
        );
        assert!(mrkdwn.contains("Decision 1"), "{mrkdwn}");
        assert!(mrkdwn.contains("Decision 5"), "{mrkdwn}");
        assert!(
            !mrkdwn.contains("Decision 6"),
            "must cap at 5 rows: {mrkdwn}"
        );
        assert!(mrkdwn.contains("+2 more"), "{mrkdwn}");
        assert!(mrkdwn.contains("*Proposed* · Waiting on you"), "{mrkdwn}");
        // Strictly link-only (622a688a): only one open_link button, <= 75 chars.
        let elements = blocks[1]["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0]["action_id"], "open_link");
        assert!(
            elements[0]["text"]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= 75
        );

        // 2. threads: renders stage/state badges and safe links.
        let threads_card = json!({
            "kind": "threads",
            "title": "Threads",
            "status": {"label": "2 threads", "tone": "neutral"},
            "summary": "2 thread(s) in this project.",
            "link": {"url": "https://foundry.tryhamster.com/#threads", "label": "Open in Hamster"},
            "data": {
                "items": [
                    {"id": "t-1", "title": "Card parity P2", "state": "running", "phase": "delivery", "studioUrl": "https://foundry.tryhamster.com/threads/t-1"},
                    {"id": "t-2", "title": "Auth cleanup", "state": "waiting", "studioUrl": "https://foundry.tryhamster.com/threads/t-2"}
                ],
                "total": 2
            }
        });
        let thread_blocks = read_card_blocks(&threads_card).expect("threads read card");
        let thread_text = thread_blocks[0]["text"]["text"].as_str().unwrap();
        assert!(
            thread_text.contains(
                "<https://foundry.tryhamster.com/threads/t-1|Card parity P2> — *Running* · delivery"
            ),
            "{thread_text}"
        );
        assert!(thread_text.contains("*Waiting*"), "{thread_text}");
        assert_eq!(thread_blocks[1]["elements"][0]["action_id"], "open_link");

        // 3. guidance: combines decisions + methods up to 5 rows.
        let guidance_card = json!({
            "kind": "guidance",
            "title": "Project guidance",
            "status": {"label": "1 decision · 1 method", "tone": "info"},
            "summary": "1 decision(s) and 1 method(s) apply before building.",
            "link": {"url": "https://foundry.tryhamster.com/#knowledge", "label": "Read guidance in Hamster"},
            "data": {
                "decisions": [{"id": "d-1", "title": "Card parity", "why": "Shared descriptor", "studioUrl": "https://foundry.tryhamster.com/knowledge/d-1"}],
                "methods": [{"id": "m-1", "title": "Verified delivery", "why": "Ship with proof"}],
                "decisionsCount": 1,
                "methodsCount": 1
            }
        });
        let guidance_blocks = read_card_blocks(&guidance_card).expect("guidance read card");
        let guidance_text = guidance_blocks[0]["text"]["text"].as_str().unwrap();
        assert!(
            guidance_text.contains("Card parity> — *Decision* · Shared descriptor"),
            "{guidance_text}"
        );
        assert!(
            guidance_text.contains("Verified delivery — *Method* · Ship with proof"),
            "{guidance_text}"
        );
        assert_eq!(guidance_blocks[1]["elements"][0]["action_id"], "open_link");

        // 4. Non-read kinds and unsafe card links return None.
        assert!(
            read_card_blocks(&json!({
                "kind": "change",
                "title": "Approve change",
                "link": {"url": "https://foundry.tryhamster.com/threads/t-1", "label": "Review"}
            }))
            .is_none()
        );
        assert!(
            read_card_blocks(&json!({
                "kind": "decisions",
                "title": "Bad link",
                "link": {"url": "javascript:alert(1)", "label": "Open"}
            }))
            .is_none()
        );

        // 5. Empty list cards return None so they never post as trailing empty Slack boxes.
        assert!(read_card_blocks(&json!({
            "kind": "threads",
            "title": "Threads",
            "status": {"label": "0 threads", "tone": "neutral"},
            "summary": "No threads found.",
            "link": {"url": "https://foundry.tryhamster.com/#threads", "label": "Open in Hamster"},
            "data": {"items": [], "total": 0}
        })).is_none());
        assert!(read_card_blocks(&json!({
            "kind": "decisions",
            "title": "Decisions",
            "status": {"label": "All caught up", "tone": "success"},
            "summary": "No open decisions right now.",
            "link": {"url": "https://foundry.tryhamster.com/#knowledge", "label": "Open in Hamster"},
            "data": {"items": [], "total": 0}
        })).is_none());
        assert!(read_card_blocks(&json!({
            "kind": "guidance",
            "title": "Project guidance",
            "status": {"label": "No binding rules", "tone": "info"},
            "summary": "No accepted decisions or methods apply to this request.",
            "link": {"url": "https://foundry.tryhamster.com/#knowledge", "label": "Open in Hamster"},
            "data": {"decisions": [], "methods": [], "decisionsCount": 0, "methodsCount": 0}
        })).is_none());
    }

    #[test]
    fn guidance_card_surfaces_all_five_sections_and_stays_link_only() {
        let card = json!({
            "kind": "guidance",
            "title": "Project guidance",
            "status": {"label": "1 decision · 1 method", "tone": "info"},
            "summary": "Guidance for System.",
            "link": {"url": "https://foundry.tryhamster.com/#knowledge", "label": "Open in Hamster"},
            "data": {
                "decisions": [{"title": "Private channels only"}],
                "methods": [{"title": "Use Forge for Rust builds"}],
                "openProposals": [{"title": "Slack Alignment channel"}],
                "openQuestionsCount": 1,
                "gapsCount": 2,
                "lessonsCount": 3
            }
        });
        let blocks = read_card_blocks(&card).expect("guidance 5-section card");
        let text = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(
            text.contains("Private channels only — *Decision*"),
            "{text}"
        );
        assert!(
            text.contains("Use Forge for Rust builds — *Method*"),
            "{text}"
        );
        assert!(
            text.contains("Slack Alignment channel — *Open proposal*"),
            "{text}"
        );
        assert!(text.contains("1 open question"), "{text}");
        assert!(text.contains("2 gaps"), "{text}");
        assert!(text.contains("3 lessons"), "{text}");
        let elements = blocks[1]["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0]["action_id"], "open_link");
    }

    #[test]
    fn decision_change_thread_and_message_cards_render_inline_actions_with_acl_guards() {
        let project_id = Uuid::new_v4();
        let doc_id = Uuid::new_v4();
        let rev_id = Uuid::new_v4();
        let msg_id = Uuid::new_v4();

        // 1. Decision card: proposed + allowed -> Accept, Reject, Read proposal, Open in Hamster.
        let decision = json!({
            "kind": "decision",
            "title": "Chief answers records questions from one ranked search",
            "status": {"label": "Proposed", "tone": "attention"},
            "summary": "AND-matching forced 30 retries.",
            "link": {"url": "https://foundry.tryhamster.com/projects/p/knowledge/d", "label": "Open in Hamster"},
            "data": {
                "id": doc_id.to_string(),
                "revision": rev_id.to_string(),
                "projectId": project_id.to_string(),
                "projectName": "System",
                "path": "decisions/chief-ranked-search.md",
                "standing": "proposed",
                "rationale": "AND-matching forced 30 retries."
            },
            "actions": [
                {"id": "accept", "label": "Accept", "allowed": true},
                {"id": "reject", "label": "Reject", "allowed": true}
            ]
        });
        let blocks = chief_reply_card_blocks(&decision, Some(project_id)).expect("decision card");
        assert_eq!(blocks.len(), 2);
        let text = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(text.contains("Chief answers records questions"), "{text}");
        assert!(text.contains("decisions/chief-ranked-search.md"), "{text}");
        let els = blocks[1]["elements"].as_array().unwrap();
        assert_eq!(els.len(), 4);
        assert_eq!(
            els[0]["action_id"],
            super::super::slack::CHIEF_CARD_DECISION_ACCEPT_ACTION_ID
        );
        assert_eq!(
            els[1]["action_id"],
            super::super::slack::CHIEF_CARD_DECISION_REJECT_ACTION_ID
        );
        assert_eq!(
            els[2]["action_id"],
            super::super::slack::OPEN_DECISION_ACTION_ID
        );
        assert_eq!(els[2]["text"]["text"], "Read proposal");
        assert_eq!(els[3]["action_id"], "open_link");

        // Unpermitted decider -> no Accept/Reject, keeps Read proposal + Open in Hamster.
        let mut unpermitted = decision.clone();
        unpermitted["actions"][0]["allowed"] = json!(false);
        let blocks_ro =
            chief_reply_card_blocks(&unpermitted, Some(project_id)).expect("ro decision");
        let els_ro = blocks_ro[1]["elements"].as_array().unwrap();
        assert_eq!(els_ro.len(), 2);
        assert_eq!(
            els_ro[0]["action_id"],
            super::super::slack::OPEN_DECISION_ACTION_ID
        );
        assert_eq!(els_ro[1]["action_id"], "open_link");

        // 2. Change card: with headSha + canApprove -> Approve and merge + Request changes + Open.
        let change = json!({
            "kind": "change",
            "title": "Show merged GitHub PRs in web thread timeline",
            "status": {"label": "Awaiting review", "tone": "attention"},
            "summary": "Adds PR timeline events.",
            "link": {"url": "https://foundry.tryhamster.com/threads/t-1", "label": "Open in Hamster"},
            "data": {
                "changeId": "chg-42",
                "headSha": "ade6b6b999999",
                "branch": "chowed/github-pr-timeline-parity",
                "fileCount": 8,
                "additions": 244,
                "deletions": 31,
                "mergeStatus": "Merge clean",
                "evidenceCount": 5,
                "canApprove": true,
                "files": [
                    {"path": "apps/studio/web/src/thread-timeline.mjs"},
                    {"path": "apps/studio/web/src/change-title.mjs"},
                    {"path": "apps/studio/web/src/TimelineEventLine.tsx"},
                    {"path": "apps/studio/web/src/extra.tsx"}
                ]
            }
        });
        let c_blocks = chief_reply_card_blocks(&change, Some(project_id)).expect("change card");
        let c_text = c_blocks[0]["text"]["text"].as_str().unwrap();
        assert!(c_text.contains("8 files · +244 −31"), "{c_text}");
        assert!(c_text.contains("head `ade6b6b`"), "{c_text}");
        assert!(c_text.contains("Evidence attached (5)"), "{c_text}");
        assert!(c_text.contains("`thread-timeline.mjs`"), "{c_text}");
        assert!(c_text.contains("+1 more"), "{c_text}");
        let c_els = c_blocks[1]["elements"].as_array().unwrap();
        assert_eq!(c_els.len(), 3);
        assert_eq!(
            c_els[0]["action_id"],
            super::super::slack::CHIEF_CARD_CHANGE_APPROVE_ACTION_ID
        );
        assert_eq!(
            c_els[1]["action_id"],
            super::super::slack::CHIEF_CARD_CHANGE_REJECT_ACTION_ID
        );
        assert_eq!(c_els[2]["action_id"], "open_link");

        // 3. Thread card with changeUrl -> Open in Hamster + Review change.
        let thread = json!({
            "kind": "thread",
            "title": "Slack native cards",
            "status": {"label": "Running", "tone": "info"},
            "summary": "Implementing Block Kit cards.",
            "link": {"url": "https://foundry.tryhamster.com/threads/t-1", "label": "Open in Hamster"},
            "data": {
                "id": Uuid::new_v4().to_string(),
                "state": "running",
                "phase": "delivery",
                "changeUrl": "https://foundry.tryhamster.com/threads/t-1#change"
            }
        });
        let t_blocks = chief_reply_card_blocks(&thread, Some(project_id)).expect("thread card");
        let t_els = t_blocks[1]["elements"].as_array().unwrap();
        assert_eq!(t_els.len(), 2);
        assert_eq!(t_els[0]["action_id"], "open_link");
        assert_eq!(t_els[1]["action_id"], "open_change_link");

        // 4. Message card with ack allowed -> Got it + Open in Hamster.
        let message = json!({
            "kind": "message",
            "title": "Teammate message",
            "status": {"label": "Message", "tone": "info"},
            "summary": "Please take fixes #2 and #3.",
            "link": {"url": "https://foundry.tryhamster.com/#messages", "label": "Open in Hamster"},
            "data": {"messageId": msg_id.to_string(), "recipient": "Max", "body": "Please take fixes #2 and #3."},
            "actions": [{"id": "ack", "label": "Got it", "allowed": true}]
        });
        let m_blocks = chief_reply_card_blocks(&message, Some(project_id)).expect("message card");
        let m_els = m_blocks[1]["elements"].as_array().unwrap();
        assert_eq!(m_els.len(), 2);
        assert_eq!(
            m_els[0]["action_id"],
            super::super::slack::CHIEF_CARD_MESSAGE_ACK_ACTION_ID
        );
        assert_eq!(m_els[0]["text"]["text"], "Got it");
        assert_eq!(m_els[0]["value"], msg_id.to_string());
        assert_eq!(m_els[1]["action_id"], "open_link");
    }

    #[test]
    fn a_thread_without_a_model_links_both_settings_pages_on_its_slack_card() {
        let card = crate::cards::chief::descriptor_for_capability(
            "workspace.context",
            &json!({
                "id": Uuid::new_v4(),
                "title": "Checkout",
                "phase": "delivery",
                "teamWork": {
                    "state": "failed",
                    "progress": format!(
                        "Delivery execution failed: {}",
                        studio_core::error::ModelRefusal::ThreadHasNoModel.sentence()
                    ),
                },
            }),
            "https://studio.example",
            None,
        )
        .expect("a thread has a card");
        let blocks = thread_card_blocks(&json!(card)).expect("the card renders");
        let text = blocks[0]["text"]["text"].as_str().unwrap();
        for link in [
            "<https://studio.example/#settings/personal-inference?tab=connections|Settings → Personal → Inference → Connections>",
            "<https://studio.example/#settings/instance-inference?tab=models|Settings → Instance → Inference → Models>",
        ] {
            assert!(text.contains(link), "{text}");
        }
        assert!(text.contains("ask an admin"), "{text}");
    }

    #[test]
    fn compact_lead_for_card_trims_verbose_field_dumps_and_preserves_concise_replies() {
        let card = json!({
            "kind": "decision",
            "title": "Chief answers records questions from one ranked search"
        });
        let short = "Here's Max's open search-ranking proposal — ready for your decision:";
        assert_eq!(compact_lead_for_card(short, &card), short);

        let wall = "Here is the proposed decision from Max on ranked search:\n\n**Title:** Chief answers records questions from one ranked search\n**Standing:** Proposed\n**Why:** A 5-day onboarding summary took 9 min.\n**Path:** decisions/chief-ranked-search.md";
        assert_eq!(
            compact_lead_for_card(wall, &card),
            "Here is the proposed decision from Max on ranked search:"
        );

        // The Foundry reply that ended at "https://foundry.".
        let link = "[Send the Platform dashboard's errors, traces and logs to Hamster. All of them](https://foundry.tryhamster.com/projects/00000000-0000-0000-0000-000000000001/threads/00000000-0000-0000-0000-000000000002)";
        let saved =
            format!("Saved to **Platform** — thread: {link}. It has not started.\n\n- one\n- two");
        assert_eq!(
            compact_lead_for_card(&saved, &card),
            format!("Saved to **Platform** — thread: {link}.")
        );
        for whole in [
            "Saved as [Fix [auth] login. Retry](https://a.example/t).",
            "Saved as <https://a.example/t|Fix login. Retry>.",
        ] {
            assert_eq!(first_sentence(&format!("{whole} Next. Then more.")), whole);
        }
    }

    #[test]
    fn assistant_status_blocks_renders_compact_numbered_table_and_adaptive_action_bar() {
        let project = Uuid::new_v4();
        let mut rows = Vec::new();
        for i in 0..10 {
            rows.push(StatusTableRow {
                title: format!(
                    "Item {i} {}",
                    if i == 0 {
                        "with an intentionally very long proposal title that exceeds Slack's seventy-five character option label limit"
                    } else {
                        "short"
                    }
                ),
                url: if i == 0 {
                    Some(format!(
                        "https://studio.example/projects/{project}/knowledge/{i}"
                    ))
                } else if i == 1 {
                    Some("javascript:alert(1)".to_owned())
                } else {
                    None
                },
                detail: if i == 0 {
                    "Waiting on @channel <!here>".to_owned()
                } else {
                    "Open".to_owned()
                },
            });
        }
        let mut actions = Vec::new();
        // Invalid ApproveChange (empty head_sha) and >150-byte value must be skipped.
        actions.push(StatusQuickAction::ApproveChange {
            row_number: 1,
            title: "Skip empty sha".into(),
            project_id: project,
            change_id: "submission:abc".into(),
            head_sha: String::new(),
        });
        actions.push(StatusQuickAction::ApproveChange {
            row_number: 2,
            title: "Skip long value".into(),
            project_id: project,
            change_id: "x".repeat(120),
            head_sha: "deadbeef".into(),
        });
        // Add 105 valid actions to verify the 100-option Slack static_select cap.
        for i in 1..=105 {
            actions.push(StatusQuickAction::AcceptDecision {
                row_number: i,
                title: format!("Proposal {i} {}", "very long title ".repeat(6)),
                project_id: project,
                doc_id: Uuid::new_v4(),
                revision: Uuid::new_v4(),
            });
        }

        // 1. ChannelStatus mode: `# | Item | Status`, N >= 2 -> static_select + open_link on 1 row.
        let blocks = assistant_status_blocks(
            "Status for #checkout",
            Some("Waiting on you."),
            None,
            StatusTableMode::ChannelStatus,
            &rows,
            &actions,
            Some("https://studio.example/#knowledge"),
        );
        assert_eq!(blocks.len(), 3);
        assert!(blocks.len() <= SLACK_MAX_BLOCKS);
        assert_eq!(blocks[0]["type"], "section");
        assert_eq!(blocks[1]["type"], "table");
        assert_eq!(blocks[1]["column_settings"].as_array().unwrap().len(), 3);
        assert_eq!(blocks[1]["column_settings"][0]["is_wrapped"], false);
        assert_eq!(blocks[1]["column_settings"][1]["is_wrapped"], true);

        // Header + 8 capped data rows = 9 rows total.
        let table_rows = blocks[1]["rows"].as_array().unwrap();
        assert_eq!(table_rows.len(), STATUS_TABLE_MAX_ROWS + 1);
        assert_eq!(table_rows[0][0]["text"], "#");
        assert_eq!(table_rows[0][1]["text"], "Item");
        assert_eq!(table_rows[0][2]["text"], "Status");
        assert_eq!(table_rows[1][0]["text"], "1");
        assert_eq!(table_rows[8][0]["text"], "8");

        // Row 0 has safe HTTP URL -> rich_text link; row 1 has javascript: -> raw_text fallback.
        assert_eq!(table_rows[1][1]["type"], "rich_text");
        assert_eq!(
            table_rows[1][1]["elements"][0]["elements"][0]["type"],
            "link"
        );
        assert_eq!(table_rows[2][1]["type"], "raw_text");

        // Broadcast mentions neutralized in raw_text cells.
        let status0 = table_rows[1][2]["text"].as_str().unwrap();
        assert!(!status0.contains("@channel") && !status0.contains("<!here>"));

        // Single-row actions block: static_select (capped at 100 options, <=75 char text, <=150 byte value) + open_link.
        assert_eq!(blocks[2]["type"], "actions");
        assert_eq!(blocks[2]["block_id"], ASSISTANT_STATUS_ACTIONS_BLOCK_ID);
        let els = blocks[2]["elements"].as_array().unwrap();
        assert_eq!(els.len(), 2);
        assert_eq!(els[0]["type"], "static_select");
        assert_eq!(
            els[0]["action_id"],
            super::super::slack::ASSISTANT_STATUS_ACTION_SELECT_ACTION_ID
        );
        assert_eq!(els[0]["placeholder"]["text"], "Accept item…");
        let opts = els[0]["options"].as_array().unwrap();
        assert_eq!(opts.len(), SLACK_SELECT_MAX_OPTIONS);
        for opt in opts {
            let label = opt["text"]["text"].as_str().unwrap();
            let val = opt["value"].as_str().unwrap();
            assert!(
                label.chars().count() <= SLACK_BUTTON_LABEL_MAX,
                "option label exceeds 75 chars: {label}"
            );
            assert!(
                val.len() <= SLACK_OPTION_VALUE_MAX,
                "option value exceeds 150 bytes: {val}"
            );
            assert!(label.starts_with('#'), "option must include row #: {label}");
        }
        assert_eq!(els[1]["action_id"], "open_link");
        let unique_ids: HashSet<&str> =
            els.iter().filter_map(|e| e["action_id"].as_str()).collect();
        assert_eq!(
            unique_ids.len(),
            els.len(),
            "every Slack action_id must be unique"
        );

        // 2. WaitingOnMe mode with N == 1 decision -> `# | Item | Type`, `[Accept #1]` + `[Open in Hamster]`.
        let one_row = vec![StatusTableRow {
            title: "Use Postgres advisory locks".into(),
            url: Some("https://studio.example/projects/p/knowledge/d".into()),
            detail: "Proposal".into(),
        }];
        let one_action = vec![StatusQuickAction::AcceptDecision {
            row_number: 1,
            title: "Use Postgres advisory locks".into(),
            project_id: project,
            doc_id: Uuid::new_v4(),
            revision: Uuid::new_v4(),
        }];
        let one_blocks = assistant_status_blocks(
            "Waiting on you (1)",
            None,
            None,
            StatusTableMode::WaitingOnMe,
            &one_row,
            &one_action,
            Some("https://studio.example/#knowledge"),
        );
        let one_table = one_blocks[1]["rows"].as_array().unwrap();
        assert_eq!(one_table[0][0]["text"], "#");
        assert_eq!(one_table[0][1]["text"], "Item");
        assert_eq!(one_table[0][2]["text"], "Type");
        assert_eq!(one_table[1][2]["text"], "Proposal");
        let one_els = one_blocks[2]["elements"].as_array().unwrap();
        assert_eq!(one_els.len(), 2);
        assert_eq!(one_els[0]["type"], "button");
        assert_eq!(one_els[0]["text"]["text"], "Accept #1");
        assert_eq!(
            one_els[0]["action_id"],
            super::super::slack::CHIEF_CARD_DECISION_ACCEPT_ACTION_ID
        );
        assert_eq!(one_els[1]["action_id"], "open_link");

        // 3. WaitingOnMe mode with N == 1 change -> `[Approve #1]` + `[Open in Hamster]`.
        let change_action = vec![StatusQuickAction::ApproveChange {
            row_number: 1,
            title: "Fix retry loop".into(),
            project_id: project,
            change_id: "chg-1".into(),
            head_sha: "deadbeef".into(),
        }];
        let change_blocks = assistant_status_blocks(
            "Waiting on you (1)",
            None,
            None,
            StatusTableMode::WaitingOnMe,
            &[StatusTableRow {
                title: "Fix retry loop".into(),
                url: None,
                detail: "Change".into(),
            }],
            &change_action,
            Some("https://studio.example/#knowledge"),
        );
        assert_eq!(
            change_blocks[2]["elements"][0]["text"]["text"],
            "Approve #1"
        );
        assert_eq!(
            change_blocks[2]["elements"][0]["action_id"],
            super::super::slack::CHIEF_CARD_CHANGE_APPROVE_ACTION_ID
        );

        // 4. N == 0 actionable items -> only `[Open in Hamster]`, no table when rows empty.
        let empty = assistant_status_blocks(
            "Waiting on you",
            None,
            None,
            StatusTableMode::WaitingOnMe,
            &[],
            &[],
            Some("https://studio.example/#knowledge"),
        );
        assert!(empty.iter().all(|b| b["type"] != "table"));
        assert!(
            empty[0]["text"]["text"]
                .as_str()
                .unwrap()
                .contains("All caught up")
        );
        let empty_els = empty[1]["elements"].as_array().unwrap();
        assert_eq!(empty_els.len(), 1);
        assert_eq!(empty_els[0]["action_id"], "open_link");
    }

    #[test]
    fn update_assistant_status_blocks_shrinks_dropdown_to_button_to_open_link() {
        let project = Uuid::new_v4();
        let d1 = Uuid::new_v4();
        let r1 = Uuid::new_v4();
        let d2 = Uuid::new_v4();
        let r2 = Uuid::new_v4();
        let d3 = Uuid::new_v4();
        let r3 = Uuid::new_v4();

        let rows = vec![
            StatusTableRow {
                title: "First proposal".into(),
                url: None,
                detail: "Proposal".into(),
            },
            StatusTableRow {
                title: "Second proposal".into(),
                url: None,
                detail: "Proposal".into(),
            },
            StatusTableRow {
                title: "Third proposal".into(),
                url: None,
                detail: "Proposal".into(),
            },
        ];
        let actions = vec![
            StatusQuickAction::AcceptDecision {
                row_number: 1,
                title: "First proposal".into(),
                project_id: project,
                doc_id: d1,
                revision: r1,
            },
            StatusQuickAction::AcceptDecision {
                row_number: 2,
                title: "Second proposal".into(),
                project_id: project,
                doc_id: d2,
                revision: r2,
            },
            StatusQuickAction::AcceptDecision {
                row_number: 3,
                title: "Third proposal".into(),
                project_id: project,
                doc_id: d3,
                revision: r3,
            },
        ];
        let initial = assistant_status_blocks(
            "Waiting on you (3)",
            None,
            None,
            StatusTableMode::WaitingOnMe,
            &rows,
            &actions,
            Some("https://studio.example/#knowledge"),
        );

        // Step 1: Accept #1 from static_select -> 2 options remain in static_select, row 1 = Accepted.
        let sel1 = format!("accept:1:{project}:{d1}:{r1}");
        let val1 = format!("{project}:{d1}:{r1}");
        let after_1 = update_assistant_status_blocks_after_action(
            &initial,
            Some(1),
            Some(&sel1),
            &val1,
            "Accepted",
        )
        .expect("after 1");
        assert_eq!(after_1[0]["text"]["text"], "*Waiting on you (2)*");
        assert_eq!(after_1[1]["rows"][1][2]["text"], "Accepted");
        assert_eq!(after_1[1]["rows"][2][2]["text"], "Proposal");
        assert_eq!(after_1[2]["elements"][0]["type"], "static_select");
        assert_eq!(
            after_1[2]["elements"][0]["options"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(after_1[2]["elements"][1]["action_id"], "open_link");

        // Step 2: Accept #2 from static_select -> 1 option remains -> shrinks to `[Accept #3]` button!
        let sel2 = format!("accept:2:{project}:{d2}:{r2}");
        let val2 = format!("{project}:{d2}:{r2}");
        let after_2 = update_assistant_status_blocks_after_action(
            &after_1,
            Some(2),
            Some(&sel2),
            &val2,
            "Accepted",
        )
        .expect("after 2");
        assert_eq!(after_2[0]["text"]["text"], "*Waiting on you (1)*");
        assert_eq!(after_2[1]["rows"][1][2]["text"], "Accepted");
        assert_eq!(after_2[1]["rows"][2][2]["text"], "Accepted");
        assert_eq!(after_2[1]["rows"][3][2]["text"], "Proposal");
        assert_eq!(after_2[2]["elements"][0]["type"], "button");
        assert_eq!(after_2[2]["elements"][0]["text"]["text"], "Accept #3");
        assert_eq!(
            after_2[2]["elements"][0]["action_id"],
            super::super::slack::CHIEF_CARD_DECISION_ACCEPT_ACTION_ID
        );
        assert_eq!(
            after_2[2]["elements"][0]["value"],
            format!("{project}:{d3}:{r3}")
        );
        assert_eq!(after_2[2]["elements"][1]["action_id"], "open_link");

        // Step 3: Click `[Accept #3]` -> 0 actionable items remain -> only `[Open in Hamster]`.
        let val3 = format!("{project}:{d3}:{r3}");
        let after_3 =
            update_assistant_status_blocks_after_action(&after_2, Some(3), None, &val3, "Accepted")
                .expect("after 3");
        assert_eq!(after_3[0]["text"]["text"], "*Waiting on you (0)*");
        assert_eq!(after_3[1]["rows"][3][2]["text"], "Accepted");
        let final_els = after_3[2]["elements"].as_array().unwrap();
        assert_eq!(final_els.len(), 1);
        assert_eq!(final_els[0]["action_id"], "open_link");
    }
}
