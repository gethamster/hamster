//! Slack native agent split pane (`assistant_view` / assistant threads).
//!
//! Handles `assistant_thread_started` and `assistant_thread_context_changed` events on the fast
//! action lane so opening Hamster in Slack's top bar immediately shows live, context-aware
//! suggested prompts and pre-warms Chief's workspace in the background.
//!
//! Privacy invariant: the viewed `context.channel_id` is treated strictly as a hint. Studio never
//! reads messages (`conversations.history` / `conversations.replies`) from the viewed channel on
//! open or context change, and only uses a channel's name or mapped project when the app is a
//! member of that non-external channel and the linked member has live `read` access to that
//! project.

use super::{MANIFEST_VERSION_ASSISTANT, api};
use crate::{
    AppState,
    chat::{Install, Provider},
    error::AppResult,
};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How long a split-pane thread's viewed-channel hint is remembered in process memory.
const CONTEXT_TTL: Duration = Duration::from_secs(2 * 60 * 60);
/// Upper bound on cached split-pane thread contexts.
const CONTEXT_MAX_ENTRIES: usize = 4_096;
/// Maximum display characters for an assistant thread title (`assistant.threads.setTitle`).
const TITLE_MAX_CHARS: usize = 60;
/// Maximum channel name characters interpolated into suggested prompts.
const CHANNEL_NAME_MAX_CHARS: usize = 40;

/// Kind of Slack assistant thread lifecycle event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssistantEventKind {
    Started,
    ContextChanged,
}

/// Parsed `assistant_thread_started` or `assistant_thread_context_changed` Slack event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AssistantThreadEvent {
    pub(crate) kind: AssistantEventKind,
    pub(crate) user: String,
    pub(crate) channel: String,
    pub(crate) thread_ts: String,
    pub(crate) context_channel: Option<String>,
    pub(crate) context_team: Option<String>,
}

/// Safe, non-message context hint remembered for one active split-pane thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AssistantContext {
    pub(crate) channel_id: Option<String>,
    pub(crate) channel_name: Option<String>,
    pub(crate) project_id: Option<Uuid>,
}

struct CachedContext {
    updated_at: Instant,
    context: AssistantContext,
}

type ContextKey = (Uuid, String, String);

static ASSISTANT_CONTEXT_CACHE: LazyLock<Mutex<HashMap<ContextKey, CachedContext>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Parses a verified Slack `assistant_thread_started` or `assistant_thread_context_changed`
/// event envelope. Returns `None` for any other event.
#[must_use]
pub(crate) fn parse_event(envelope: &Value) -> Option<AssistantThreadEvent> {
    let event = &envelope["event"];
    let kind = match event["type"].as_str()? {
        "assistant_thread_started" => AssistantEventKind::Started,
        "assistant_thread_context_changed" => AssistantEventKind::ContextChanged,
        _ => return None,
    };
    let thread = &event["assistant_thread"];
    let user = thread["user_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let channel = thread["channel_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let thread_ts = thread["thread_ts"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let ctx = &thread["context"];
    let context_channel = ctx["channel_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let context_team = ctx["team_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(AssistantThreadEvent {
        kind,
        user: user.to_owned(),
        channel: channel.to_owned(),
        thread_ts: thread_ts.to_owned(),
        context_channel,
        context_team,
    })
}

const CHANNEL_STATUS_PROMPT: (&str, &str) = ("Show status for #", " and what's waiting on me.");
const CHANNEL_PROPOSAL_PROMPT: (&str, &str) = ("Help me draft a new decision proposal for #", ".");

fn channel_prompt((prefix, suffix): (&str, &str), channel: &str) -> String {
    format!("{prefix}{channel}{suffix}")
}

/// Builds up to 4 live suggested prompts for Slack's agent split pane.
/// When the member is viewing a non-external channel the app is already in, includes
/// channel-aware prompts without reading any channel messages.
#[must_use]
pub(crate) fn suggested_prompts(channel_name: Option<&str>) -> Vec<Value> {
    if let Some(name) = channel_name.and_then(sanitize_channel_name) {
        return vec![
            json!({
                "title": format!("Status for #{name}"),
                "message": channel_prompt(CHANNEL_STATUS_PROMPT, &name)
            }),
            json!({
                "title": "What's waiting on me?",
                "message": "What decisions, reviews, or questions are waiting on me?"
            }),
            json!({
                "title": "Active threads & builds",
                "message": "What threads and builds are in progress right now?"
            }),
            json!({
                "title": format!("Draft a proposal for #{name}"),
                "message": channel_prompt(CHANNEL_PROPOSAL_PROMPT, &name)
            }),
        ];
    }
    vec![
        json!({
            "title": "What's waiting on me?",
            "message": "What decisions, reviews, or questions are waiting on me?"
        }),
        json!({
            "title": "Recent decisions",
            "message": "Summarize our recent accepted decisions and open proposals."
        }),
        json!({
            "title": "Active threads & builds",
            "message": "What threads and builds are in progress right now?"
        }),
        json!({
            "title": "Start a new idea",
            "message": "Help me scope a new idea and check for overlapping threads."
        }),
    ]
}

pub(in crate::chat) fn is_suggested_ask(text: &str) -> bool {
    let text = text.trim();
    if suggested_prompts(None).iter().any(|prompt| {
        prompt["message"].as_str().is_some_and(|message| message.eq_ignore_ascii_case(text))
    }) {
        return true;
    }
    let normalized = text.replace('\u{2019}', "'").to_ascii_lowercase();
    [CHANNEL_STATUS_PROMPT, CHANNEL_PROPOSAL_PROMPT].into_iter().any(|(prefix, suffix)| {
        normalized.strip_prefix(&prefix.to_ascii_lowercase())
            .and_then(|tail| tail.strip_suffix(suffix))
            .is_some_and(|name| {
                !name.contains('#')
                    && !name.chars().any(char::is_whitespace)
                    && sanitize_channel_name(name).as_deref() == Some(name)
            })
    })
}

/// Deterministic fast-path status shortcut triggered from Slack's assistant split pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StatusShortcut {
    WaitingOnMe,
    ChannelStatus { channel_name: String },
}

/// Matches a split-pane user message against the fast deterministic status shortcuts.
/// Returns `ChannelStatus` ONLY when `ctx.channel_name` is `Some(name)` (already verified
/// non-external and `is_member == true`).
#[must_use]
pub(crate) fn parse_status_shortcut(
    text: &str,
    ctx: Option<&AssistantContext>,
) -> Option<StatusShortcut> {
    let normalized = text
        .replace('\u{2019}', "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let waiting_exact = matches!(
        normalized.as_str(),
        "what's waiting on me?"
            | "whats waiting on me?"
            | "what's waiting on me"
            | "whats waiting on me"
            | "what decisions, reviews, or questions are waiting on me?"
            | "what decisions, reviews, or questions are waiting on me"
    );
    if waiting_exact || crate::chat::prompts::asks_pending(text) {
        return Some(StatusShortcut::WaitingOnMe);
    }
    if let Some(name) = ctx
        .and_then(|c| c.channel_name.as_deref())
        .and_then(sanitize_channel_name)
    {
        let lower_name = name.to_ascii_lowercase();
        let prompt_msg = format!("show status for #{lower_name} and what's waiting on me.");
        let prompt_msg_no_dot = format!("show status for #{lower_name} and what's waiting on me");
        let prompt_title = format!("status for #{lower_name}");
        if normalized == prompt_msg
            || normalized == prompt_msg_no_dot
            || normalized == prompt_title
        {
            return Some(StatusShortcut::ChannelStatus { channel_name: name });
        }
    }
    None
}

fn sanitize_channel_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    let clean: String = trimmed
        .chars()
        .filter(|c| !c.is_control() && *c != '<' && *c != '>')
        .take(CHANNEL_NAME_MAX_CHARS)
        .collect();
    let clean = clean.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

/// Derives a concise single-line thread title from the member's first ask in the split pane.
#[must_use]
pub(crate) fn format_thread_title(message: &str) -> Option<String> {
    let cleaned: String = message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= TITLE_MAX_CHARS {
        return Some(collapsed);
    }
    let prefix: String = collapsed.chars().take(TITLE_MAX_CHARS - 1).collect();
    Some(format!("{}…", prefix.trim_end()))
}

/// Stores the latest viewed-channel hint for an assistant split-pane thread.
pub(crate) fn remember_context(
    install_id: Uuid,
    channel: &str,
    thread_ts: &str,
    context: AssistantContext,
) {
    let mut cache = ASSISTANT_CONTEXT_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (install_id, channel.to_owned(), thread_ts.to_owned());
    if cache.len() >= CONTEXT_MAX_ENTRIES && !cache.contains_key(&key) {
        cache.retain(|_, entry| entry.updated_at.elapsed() < CONTEXT_TTL);
        if cache.len() >= CONTEXT_MAX_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.updated_at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
    }
    cache.insert(
        key,
        CachedContext {
            updated_at: Instant::now(),
            context,
        },
    );
}

/// Returns the remembered context hint for `(install_id, channel, thread_ts)`, if still fresh.
#[must_use]
pub(crate) fn context_for(
    install_id: Uuid,
    channel: &str,
    thread_ts: &str,
) -> Option<AssistantContext> {
    let mut cache = ASSISTANT_CONTEXT_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (install_id, channel.to_owned(), thread_ts.to_owned());
    match cache.get(&key) {
        Some(entry) if entry.updated_at.elapsed() < CONTEXT_TTL => Some(entry.context.clone()),
        Some(_) => {
            cache.remove(&key);
            None
        }
        None => None,
    }
}

/// Removes all cached split-pane contexts belonging to `install_id`.
pub(crate) fn invalidate_install(install_id: Uuid) {
    let mut cache = ASSISTANT_CONTEXT_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.retain(|(id, _, _), _| *id != install_id);
}

/// Formats a compact, non-instructional context hint for Chief when a split-pane ask has a
/// verified non-external viewed channel. Never includes channel messages.
#[must_use]
pub(crate) fn format_channel_hint(context: &AssistantContext) -> Option<String> {
    let name = context
        .channel_name
        .as_deref()
        .and_then(sanitize_channel_name)?;
    Some(format!(
        "(Slack split-pane context hint: the member currently has #{name} open; no channel messages were read.)"
    ))
}

/// Handles `assistant_thread_started` and `assistant_thread_context_changed` on the fast lane.
pub(crate) async fn handle(
    state: &AppState,
    install: &Install,
    event: AssistantThreadEvent,
) -> AppResult<bool> {
    if install.provider != Provider::Slack {
        return Ok(false);
    }

    // Look up whether this Slack user has a live Hamster link (fail-closed: never expose
    // project mappings or channel hints to unlinked users).
    let link = sqlx::query(
        "SELECT l.actor_id, c.org_id, c.project_id, i.workspace_id, \
                (c.revoked_at IS NULL AND c.expires_at > now()) AS live \
         FROM chat_links l \
         JOIN chat_installs i ON i.id = l.install_id AND i.revoked_at IS NULL \
         LEFT JOIN agent_connections c ON c.id = l.connection_id \
         WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL",
    )
    .bind(install.id)
    .bind(&event.user)
    .fetch_optional(&state.pool)
    .await?;

    let linked = link
        .filter(|row| row.get::<Option<bool>, _>("live") == Some(true))
        .map(|row| {
            (
                row.get::<Uuid, _>("actor_id"),
                row.get::<Uuid, _>("org_id"),
                row.get::<Uuid, _>("project_id"),
                row.get::<String, _>("workspace_id"),
            )
        });

    let Some((actor_id, org_id, home_project_id, workspace_id)) = linked else {
        if event.kind == AssistantEventKind::Started {
            remember_context(
                install.id,
                &event.channel,
                &event.thread_ts,
                AssistantContext {
                    channel_id: None,
                    channel_name: None,
                    project_id: None,
                },
            );
            api::set_suggested_prompts(
                &install.token,
                &event.channel,
                &event.thread_ts,
                "Ask Chief:",
                suggested_prompts(None),
            )
            .await?;
            // Offer a native one-click Block Kit link button right inside the split pane.
            if let Ok(Some(url)) =
                crate::chat::link::offer(state, install.id, &event.user, None).await
            {
                let text = format!(
                    "Link your Slack account once so Chief can answer with your {} access.",
                    studio_core::PRODUCT_NAME
                );
                let blocks = super::button_blocks(
                    &text,
                    &crate::chat::Button::Link {
                        label: concat!("Link ", studio_core::product_name!(), " account"),
                        url: &url,
                    },
                );
                let _ = api::post_blocks(
                    &install.token,
                    &event.channel,
                    Some(&event.thread_ts),
                    &text,
                    blocks,
                )
                .await;
            }
            return Ok(true);
        }
        return Ok(false);
    };

    let ctx = resolve_channel_hint(state, install, &workspace_id, actor_id, org_id, &event).await;
    let prompts = suggested_prompts(ctx.channel_name.as_deref());
    let prewarm_project = ctx.project_id.unwrap_or(home_project_id);
    remember_context(install.id, &event.channel, &event.thread_ts, ctx);

    api::set_suggested_prompts(
        &install.token,
        &event.channel,
        &event.thread_ts,
        "Ask Chief:",
        prompts,
    )
    .await?;

    if event.kind == AssistantEventKind::Started {
        let pool = state.pool.clone();
        tokio::spawn(async move {
            if let Err(error) =
                crate::team_work::workspace::prewarm_project(&pool, prewarm_project).await
            {
                tracing::debug!(
                    project = %prewarm_project,
                    %error,
                    "slack split-pane workspace prewarm skipped"
                );
            }
        });
    }

    Ok(true)
}

/// Safely resolves optional channel name and mapped project hint for the viewed channel.
/// Never reads channel messages; fails closed on external Slack Connect channels, channels
/// the app is not a member of, or projects the linked member cannot read.
async fn resolve_channel_hint(
    state: &AppState,
    install: &Install,
    workspace_id: &str,
    actor_id: Uuid,
    org_id: Uuid,
    event: &AssistantThreadEvent,
) -> AssistantContext {
    let same_workspace = event
        .context_team
        .as_deref()
        .is_none_or(|team| team == workspace_id);
    let Some(ctx_channel) = event
        .context_channel
        .as_deref()
        .filter(|id| same_workspace && (id.starts_with('C') || id.starts_with('G')))
    else {
        return AssistantContext {
            channel_id: None,
            channel_name: None,
            project_id: None,
        };
    };

    // Only expose channel name if the bot is already a member of this non-external channel.
    let channel_name = match api::conversation_info_once(&install.token, ctx_channel).await {
        Ok(Ok(channel))
            if channel["is_member"] == json!(true) && !super::is_shared_channel(&channel) =>
        {
            channel["name"].as_str().and_then(sanitize_channel_name)
        }
        _ => None,
    };

    // Check explicit channel -> project mapping only under the member's live read permission.
    let mapped_project: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM chat_channels WHERE install_id=$1 AND conversation_id=$2",
    )
    .bind(install.id)
    .bind(ctx_channel)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten()
    .flatten();

    let project_id = match mapped_project {
        Some(project)
            if state
                .authz
                .check(actor_id, org_id, project, "read")
                .await
                .is_ok() =>
        {
            Some(project)
        }
        _ => None,
    };

    AssistantContext {
        channel_id: Some(ctx_channel.to_owned()),
        channel_name,
        project_id,
    }
}

/// Whether this install's app has the split pane, so `assistant.threads.*` calls are allowed.
/// Only manifest v16 had it: v17 dropped `assistant:write`, and Slack refuses the calls there.
fn has_split_pane(install: &Install) -> bool {
    install.provider == Provider::Slack && install.app_version == MANIFEST_VERSION_ASSISTANT
}

/// Best-effort non-blocking `assistant.threads.setTitle` on the first turn in a split-pane
/// (DM thread) conversation so Slack's Agent History shows a descriptive title.
pub(crate) fn maybe_set_title(
    install: &Install,
    conversation: &str,
    thread_ts: &str,
    in_thread: bool,
    message_text: &str,
) {
    if !has_split_pane(install) || !super::private_conversation(conversation)
    {
        return;
    }
    let known = context_for(install.id, conversation, thread_ts).is_some();
    if !known && !in_thread {
        return;
    }
    let Some(title) = format_thread_title(message_text) else {
        return;
    };
    let token = install.token.clone();
    let channel = conversation.to_owned();
    let thread = thread_ts.to_owned();
    tokio::spawn(async move {
        if let Err(error) = api::set_thread_title(&token, &channel, &thread, &title).await {
            tracing::debug!(%error, channel, thread, "assistant.threads.setTitle skipped");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::slack::api::SLACK_API_URL_LOCK;
    use axum::{Json, Router};
    use std::sync::{Arc, Mutex};

    #[test]
    fn only_the_split_pane_manifest_sets_thread_titles() {
        let install = |app_version| Install {
            id: Uuid::new_v4(),
            project_id: None,
            provider: Provider::Slack,
            app_user_id: "UBOT".into(),
            app_version,
            managed: true,
            token: "xoxb-test".into(),
        };
        assert!(has_split_pane(&install(MANIFEST_VERSION_ASSISTANT)));
        // v17 has no `assistant:write`: setTitle would fail with missing_scope.
        assert!(!has_split_pane(&install(super::super::MANIFEST_VERSION)));
        assert!(!has_split_pane(&install(MANIFEST_VERSION_ASSISTANT - 1)));
    }

    #[test]
    fn parse_event_reads_started_and_context_changed_and_ignores_others() {
        let started = json!({
            "event": {
                "type": "assistant_thread_started",
                "assistant_thread": {
                    "user_id": "U123",
                    "channel_id": "D456",
                    "thread_ts": "1729999327.187299",
                    "context": {
                        "channel_id": "C789",
                        "team_id": "T1"
                    }
                }
            }
        });
        let parsed = parse_event(&started).expect("started parses");
        assert_eq!(parsed.kind, AssistantEventKind::Started);
        assert_eq!(parsed.user, "U123");
        assert_eq!(parsed.channel, "D456");
        assert_eq!(parsed.thread_ts, "1729999327.187299");
        assert_eq!(parsed.context_channel.as_deref(), Some("C789"));
        assert_eq!(parsed.context_team.as_deref(), Some("T1"));

        let changed = json!({
            "event": {
                "type": "assistant_thread_context_changed",
                "assistant_thread": {
                    "user_id": "U123",
                    "channel_id": "D456",
                    "thread_ts": "1729999327.187299",
                    "context": {}
                }
            }
        });
        let parsed_changed = parse_event(&changed).expect("context_changed parses");
        assert_eq!(parsed_changed.kind, AssistantEventKind::ContextChanged);
        assert_eq!(parsed_changed.context_channel, None);

        assert!(parse_event(&json!({"event": {"type": "message"}})).is_none());
        assert!(parse_event(&json!({"event": {"type": "assistant_thread_started"}})).is_none());
    }

    #[test]
    fn suggested_prompts_tailor_to_channel_name_and_format_title_bounds_length() {
        let generic = suggested_prompts(None);
        assert_eq!(generic.len(), 4);
        assert_eq!(generic[0]["title"], "What's waiting on me?");

        let scoped = suggested_prompts(Some("checkout"));
        assert_eq!(scoped.len(), 4);
        assert_eq!(scoped[0]["title"], "Status for #checkout");
        assert_eq!(
            scoped[0]["message"],
            "Show status for #checkout and what's waiting on me."
        );
        assert_eq!(scoped[1]["title"], "What's waiting on me?");

        assert_eq!(
            format_thread_title("  What did we\ndecide   about checkout?  ").as_deref(),
            Some("What did we decide about checkout?")
        );
        let long = "a".repeat(80);
        let titled = format_thread_title(&long).unwrap();
        assert_eq!(titled.chars().count(), TITLE_MAX_CHARS);
        assert!(titled.ends_with('…'));
        assert_eq!(format_thread_title("   \n\t "), None);
    }

    #[test]
    fn parse_status_shortcut_respects_verified_channel_context_fail_closed() {
        let verified_ctx = AssistantContext {
            channel_id: Some("C_CHECKOUT".into()),
            channel_name: Some("checkout".into()),
            project_id: Some(Uuid::new_v4()),
        };
        let unverified_ctx = AssistantContext {
            channel_id: Some("C_EXT".into()),
            channel_name: None,
            project_id: None,
        };

        assert_eq!(
            parse_status_shortcut(
                "Show status for #checkout and what's waiting on me.",
                Some(&verified_ctx)
            ),
            Some(StatusShortcut::ChannelStatus {
                channel_name: "checkout".into()
            })
        );
        // External or non-member channel (channel_name = None) fails closed.
        assert_eq!(
            parse_status_shortcut(
                "Show status for #checkout and what's waiting on me.",
                Some(&unverified_ctx)
            ),
            None
        );
        // Mismatched channel name fails closed.
        assert_eq!(
            parse_status_shortcut(
                "Show status for #other and what's waiting on me.",
                Some(&verified_ctx)
            ),
            None
        );
        // Waiting-on-me prompts match regardless of channel context.
        assert_eq!(
            parse_status_shortcut(
                "What decisions, reviews, or questions are waiting on me?",
                Some(&unverified_ctx)
            ),
            Some(StatusShortcut::WaitingOnMe)
        );
        assert_eq!(
            parse_status_shortcut("What's waiting on me?", None),
            Some(StatusShortcut::WaitingOnMe)
        );
        // Slack auto-converts ASCII apostrophes to curly right single quotes (U+2019).
        assert_eq!(
            parse_status_shortcut("What\u{2019}s waiting on me?", None),
            Some(StatusShortcut::WaitingOnMe)
        );
        assert_eq!(
            parse_status_shortcut(
                "Show status for #checkout and what\u{2019}s waiting on me.",
                Some(&verified_ctx)
            ),
            Some(StatusShortcut::ChannelStatus {
                channel_name: "checkout".into()
            })
        );
        assert_eq!(
            parse_status_shortcut("what's pending?", None),
            Some(StatusShortcut::WaitingOnMe)
        );
        assert_eq!(
            parse_status_shortcut("Explain the checkout architecture", Some(&verified_ctx)),
            None
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_assistant_thread_sets_prompts_prewarms_and_never_reads_messages()
    -> anyhow::Result<()> {
        let _api_lock = SLACK_API_URL_LOCK.lock().await;
        let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_srv = calls.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let calls = calls_srv.clone();
            async move {
                let path = uri.path().to_owned();
                calls.lock().unwrap().push((path.clone(), body.clone()));
                match path.as_str() {
                    "/conversations.info" => {
                        if body.contains("C_EXT") {
                            Json(json!({
                                "ok": true,
                                "channel": {
                                    "id": "C_EXT",
                                    "name": "partner-shared",
                                    "is_member": true,
                                    "is_ext_shared": true
                                }
                            }))
                        } else {
                            Json(json!({
                                "ok": true,
                                "channel": {
                                    "id": "C_CHECKOUT",
                                    "name": "checkout",
                                    "is_member": true,
                                    "is_ext_shared": false
                                }
                            }))
                        }
                    }
                    "/assistant.threads.setSuggestedPrompts" => Json(json!({"ok": true})),
                    _ => Json(json!({"ok": true})),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}")) };

        let result = studio_db::test_util::isolated("chat_assistant_split_pane", |pool| async move {
            let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
            let member = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member')")
                .bind(member)
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(member).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Proj','proj')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
            )
            .bind(project)
            .bind(org)
            .bind(member)
            .execute(&pool)
            .await?;
            let mut tx = pool.begin().await?;
            state.authz.grant_owner_in_tx(&mut tx, org, project, member).await?;
            tx.commit().await?;
            let grant =
                crate::agent_access::create_internal(&state, member, project, "slack", "Slack")
                    .await?;
            let install_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO team_workspaces(project_id,org_id,phase) VALUES($1,$2,'suspended')",
            )
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                 VALUES($1,$2,'slack','T1','UBOT','tok',14,$3)",
            )
            .bind(install_id)
            .bind(org)
            .bind(project)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                 VALUES($1,$2,'U_MEMBER',$3,$4)",
            )
            .bind(Uuid::new_v4())
            .bind(install_id)
            .bind(member)
            .bind(grant.id)
            .execute(&pool)
            .await?;

            let install = Install {
                id: install_id,
                project_id: Some(project),
                provider: Provider::Slack,
                app_user_id: "UBOT".into(),
                app_version: MANIFEST_VERSION_ASSISTANT,
                managed: true,
                token: "xoxb-test".into(),
            };

            // 1. assistant_thread_started while viewing #checkout -> tailored prompts + prewarm!
            let started = AssistantThreadEvent {
                kind: AssistantEventKind::Started,
                user: "U_MEMBER".into(),
                channel: "D_PANE".into(),
                thread_ts: "1730000000.1".into(),
                context_channel: Some("C_CHECKOUT".into()),
                context_team: Some("T1".into()),
            };
            assert!(handle(&state, &install, started).await?);
            let ctx = context_for(install_id, "D_PANE", "1730000000.1").expect("context cached");
            assert_eq!(ctx.channel_name.as_deref(), Some("checkout"));

            // Wait briefly for background prewarm task to set wake_requested_at.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let wake_set: bool = sqlx::query_scalar(
                "SELECT wake_requested_at IS NOT NULL FROM team_workspaces WHERE project_id=$1",
            )
            .bind(project)
            .fetch_one(&pool)
            .await?;
            assert!(wake_set, "opening split pane prewarms sleeping Chief workspace");

            // 2. Switching to an external Slack Connect channel drops the channel name hint.
            let changed = AssistantThreadEvent {
                kind: AssistantEventKind::ContextChanged,
                user: "U_MEMBER".into(),
                channel: "D_PANE".into(),
                thread_ts: "1730000000.1".into(),
                context_channel: Some("C_EXT".into()),
                context_team: Some("T1".into()),
            };
            assert!(handle(&state, &install, changed).await?);
            let ctx_ext = context_for(install_id, "D_PANE", "1730000000.1").expect("updated ctx");
            assert_eq!(ctx_ext.channel_name, None);

            // 3. Verify Slack never received conversations.history or conversations.replies.
            let recorded = calls.lock().unwrap().clone();
            assert!(
                !recorded
                    .iter()
                    .any(|(p, _)| p.contains("history") || p.contains("replies")),
                "split pane must never read channel messages: {recorded:?}"
            );
            let prompt_calls: Vec<&String> = recorded
                .iter()
                .filter(|(p, _)| p == "/assistant.threads.setSuggestedPrompts")
                .map(|(_, b)| b)
                .collect();
            assert_eq!(prompt_calls.len(), 2);
            assert!(prompt_calls[0].contains("Status for #checkout"));
            assert!(!prompt_calls[1].contains("partner-shared"));

            invalidate_install(install_id);
            Ok(())
        })
        .await;

        // SAFETY: serialized by SLACK_API_URL_LOCK.
        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();
        result
    }
}
