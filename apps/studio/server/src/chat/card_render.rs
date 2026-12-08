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
        | CardKind::Source
        | CardKind::Notice => SurfaceMode::Native,
        CardKind::Decisions
        | CardKind::Guidance
        | CardKind::Capture
        | CardKind::Change => SurfaceMode::LinkOnly,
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
    let summary = if saved_repos.is_empty() {
        "*Project repositories updated* — cleared connected GitHub repositories.".to_owned()
    } else {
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
    super::slack::ask_reply_blocks(summary, &[], Some(&action), None)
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
}
