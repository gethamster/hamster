//! Slack card rendering registry and generic link fallback for unified [`crate::cards::Descriptor`].
//!
//! Every [`CardKind`] declares an explicit Slack [`SurfaceMode`] (`Native` or `LinkOnly`) via
//! [`slack_mode`]. Any kind without a dedicated interactive Slack widget renders as `summary`
//! plus a single safe `open_link` button (or `summary` + Markdown link on pre-interactivity apps).

use crate::cards::{CardKind, CardLink, Descriptor, SurfaceMode};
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

/// Slack Block Kit plain-text button label limit.
const SLACK_BUTTON_LABEL_MAX: usize = 75;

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
        if full_name.is_empty() || full_name.len() > super::slack::SOURCE_VALUE_MAX || !full_name.contains('/') {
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
        "text": {"type": "mrkdwn", "text": summary},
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
        "Could not save project repositories. {}",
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

fn badge_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let titled = match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str().to_ascii_lowercase()),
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
    if !matches!(kind, CardKind::Decisions | CardKind::Threads | CardKind::Guidance) {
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
            total_count = d_total + m_total;

            let push_guidance = |rows: &mut Vec<String>, item: &Value, tag: &str| {
                if rows.len() >= READ_CARD_MAX_ROWS {
                    return;
                }
                let row_title = item["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(tag);
                let mut line = format!(
                    "• {} — *{}*",
                    mrkdwn_row_title(row_title, item["studioUrl"].as_str()),
                    tag,
                );
                if let Some(why) = item["why"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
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

    #[test]
    fn fallback_text_escapes_slack_and_markdown_delimiters_in_label() {
        let descriptor = Descriptor::v1(
            CardKind::Decision,
            "Decision",
            "Proposal waiting.",
            CardLink {
                url: "https://foundry.tryhamster.dev/knowledge/doc-1".into(),
                label: "Review [now] <!channel> | A & B\nNext".into(),
            },
        );
        let text = fallback_text(&descriptor);
        assert!(!text.contains("<!channel>"), "must neutralize broadcast mention: {text}");
        assert!(!text.contains("[now]"), "must escape markdown brackets: {text}");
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
                url: "https://foundry.tryhamster.dev/doc\n(evil)".into(),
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
        let settings_url = format!("https://foundry.tryhamster.dev/#settings/projects/{project_id}/source");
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
        assert_eq!(blocks[1]["block_id"], super::super::slack::SOURCE_REPOS_BLOCK_ID);
        assert_eq!(blocks[1]["elements"][0]["type"], "checkboxes");
        assert_eq!(
            blocks[1]["elements"][0]["action_id"],
            super::super::slack::SOURCE_REPOS_CHECKBOXES_ACTION_ID
        );
        assert_eq!(blocks[1]["elements"][0]["options"].as_array().unwrap().len(), 2);
        assert_eq!(blocks[1]["elements"][0]["initial_options"].as_array().unwrap().len(), 1);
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
        let url = format!("https://foundry.tryhamster.dev/#settings/projects/{project_id}/source");

        // > 10 repos -> None
        let eleven: Vec<Value> = (0..11)
            .map(|i| json!({"fullName": format!("acme/repo-{i}"), "account": "acme", "installationId": 1, "selected": false}))
            .collect();
        assert!(source_picker_from_list(
            project_id,
            &json!({"provider": "github", "canConfigure": true, "available": eleven}),
            url.clone(),
            "Open".into(),
        )
        .is_none());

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
        let url = "https://foundry.tryhamster.dev/#settings/projects/p-1/source";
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
                        format!("https://foundry.tryhamster.dev/knowledge/doc-{i}")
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
                "url": "https://foundry.tryhamster.dev/#knowledge",
                "label": "Open Knowledge in Hamster with an intentionally very long button label exceeding seventy five characters"
            },
            "data": {"items": decision_items, "total": 7}
        });
        let blocks = read_card_blocks(&decisions_card).expect("decisions read card");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "section");
        let mrkdwn = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(mrkdwn.chars().count() <= 3000);
        assert!(!mrkdwn.contains("<!channel>"), "must escape broadcast mention: {mrkdwn}");
        assert!(!mrkdwn.contains("javascript:alert"), "must reject unsafe row URL: {mrkdwn}");
        assert!(mrkdwn.contains("Decision 1"), "{mrkdwn}");
        assert!(mrkdwn.contains("Decision 5"), "{mrkdwn}");
        assert!(!mrkdwn.contains("Decision 6"), "must cap at 5 rows: {mrkdwn}");
        assert!(mrkdwn.contains("+2 more"), "{mrkdwn}");
        assert!(mrkdwn.contains("*Proposed* · Waiting on you"), "{mrkdwn}");
        // Strictly link-only (622a688a): only one open_link button, <= 75 chars.
        let elements = blocks[1]["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0]["action_id"], "open_link");
        assert!(elements[0]["text"]["text"].as_str().unwrap().chars().count() <= 75);

        // 2. threads: renders stage/state badges and safe links.
        let threads_card = json!({
            "kind": "threads",
            "title": "Threads",
            "status": {"label": "2 threads", "tone": "neutral"},
            "summary": "2 thread(s) in this project.",
            "link": {"url": "https://foundry.tryhamster.dev/#threads", "label": "Open in Hamster"},
            "data": {
                "items": [
                    {"id": "t-1", "title": "Card parity P2", "state": "running", "phase": "delivery", "studioUrl": "https://foundry.tryhamster.dev/threads/t-1"},
                    {"id": "t-2", "title": "Auth cleanup", "state": "waiting", "studioUrl": "https://foundry.tryhamster.dev/threads/t-2"}
                ],
                "total": 2
            }
        });
        let thread_blocks = read_card_blocks(&threads_card).expect("threads read card");
        let thread_text = thread_blocks[0]["text"]["text"].as_str().unwrap();
        assert!(thread_text.contains("<https://foundry.tryhamster.dev/threads/t-1|Card parity P2> — *Running* · delivery"), "{thread_text}");
        assert!(thread_text.contains("*Waiting*"), "{thread_text}");
        assert_eq!(thread_blocks[1]["elements"][0]["action_id"], "open_link");

        // 3. guidance: combines decisions + methods up to 5 rows.
        let guidance_card = json!({
            "kind": "guidance",
            "title": "Project guidance",
            "status": {"label": "1 decision · 1 method", "tone": "info"},
            "summary": "1 decision(s) and 1 method(s) apply before building.",
            "link": {"url": "https://foundry.tryhamster.dev/#knowledge", "label": "Read guidance in Hamster"},
            "data": {
                "decisions": [{"id": "d-1", "title": "Card parity", "why": "Shared descriptor", "studioUrl": "https://foundry.tryhamster.dev/knowledge/d-1"}],
                "methods": [{"id": "m-1", "title": "Verified delivery", "why": "Ship with proof"}],
                "decisionsCount": 1,
                "methodsCount": 1
            }
        });
        let guidance_blocks = read_card_blocks(&guidance_card).expect("guidance read card");
        let guidance_text = guidance_blocks[0]["text"]["text"].as_str().unwrap();
        assert!(guidance_text.contains("Card parity> — *Decision* · Shared descriptor"), "{guidance_text}");
        assert!(guidance_text.contains("Verified delivery — *Method* · Ship with proof"), "{guidance_text}");
        assert_eq!(guidance_blocks[1]["elements"][0]["action_id"], "open_link");

        // 4. Non-read kinds and unsafe card links return None.
        assert!(read_card_blocks(&json!({
            "kind": "change",
            "title": "Approve change",
            "link": {"url": "https://foundry.tryhamster.dev/threads/t-1", "label": "Review"}
        })).is_none());
        assert!(read_card_blocks(&json!({
            "kind": "decisions",
            "title": "Bad link",
            "link": {"url": "javascript:alert(1)", "label": "Open"}
        })).is_none());

        // 5. Empty list cards return None so they never post as trailing empty Slack boxes.
        assert!(read_card_blocks(&json!({
            "kind": "threads",
            "title": "Threads",
            "status": {"label": "0 threads", "tone": "neutral"},
            "summary": "No threads found.",
            "link": {"url": "https://foundry.tryhamster.dev/#threads", "label": "Open in Hamster"},
            "data": {"items": [], "total": 0}
        })).is_none());
        assert!(read_card_blocks(&json!({
            "kind": "decisions",
            "title": "Decisions",
            "status": {"label": "All caught up", "tone": "success"},
            "summary": "No open decisions right now.",
            "link": {"url": "https://foundry.tryhamster.dev/#knowledge", "label": "Open in Hamster"},
            "data": {"items": [], "total": 0}
        })).is_none());
        assert!(read_card_blocks(&json!({
            "kind": "guidance",
            "title": "Project guidance",
            "status": {"label": "No binding rules", "tone": "info"},
            "summary": "No accepted decisions or methods apply to this request.",
            "link": {"url": "https://foundry.tryhamster.dev/#knowledge", "label": "Open in Hamster"},
            "data": {"decisions": [], "methods": [], "decisionsCount": 0, "methodsCount": 0}
        })).is_none());
    }
}
