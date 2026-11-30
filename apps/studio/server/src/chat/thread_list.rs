//! The private Slack channel an install uses as its thread list.

use super::setup;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

pub(crate) async fn channel(pool: &PgPool, install: Uuid) -> AppResult<Option<String>> {
    let stored: Option<Option<String>> = sqlx::query_scalar(
        "SELECT thread_list_channel FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install)
    .fetch_optional(pool)
    .await?;
    Ok(stored.flatten())
}

pub(crate) async fn set_channel(
    pool: &PgPool,
    install: Uuid,
    channel: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_installs SET thread_list_channel=$2, updated_at=now() \
         WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install)
    .bind(channel)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn is_list_channel(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
) -> AppResult<bool> {
    Ok(channel(pool, install).await?.as_deref() == Some(conversation))
}

pub(crate) struct Parent {
    pub channel_id: String,
    pub parent_ts: String,
    pub parent_body_hash: String,
}

pub(crate) async fn row(pool: &PgPool, install: Uuid, resource: Uuid) -> AppResult<Option<Parent>> {
    let Some(record) = sqlx::query(
        "SELECT channel_id, parent_ts, parent_body_hash FROM slack_thread_list_rows \
         WHERE install_id=$1 AND resource_id=$2",
    )
    .bind(install)
    .bind(resource)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(Parent {
        channel_id: record.get("channel_id"),
        parent_ts: record.get("parent_ts"),
        parent_body_hash: record.get("parent_body_hash"),
    }))
}

pub(crate) async fn upsert_row(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    channel_id: &str,
    parent_ts: &str,
    parent_body_hash: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO slack_thread_list_rows(install_id,resource_id,channel_id,parent_ts,parent_body_hash) \
         VALUES($1,$2,$3,$4,$5) \
         ON CONFLICT (install_id, resource_id) DO UPDATE SET \
           retired_channel=CASE WHEN slack_thread_list_rows.channel_id IS DISTINCT FROM EXCLUDED.channel_id \
             OR slack_thread_list_rows.parent_ts IS DISTINCT FROM EXCLUDED.parent_ts \
             THEN slack_thread_list_rows.channel_id ELSE slack_thread_list_rows.retired_channel END, \
           retired_parent_ts=CASE WHEN slack_thread_list_rows.channel_id IS DISTINCT FROM EXCLUDED.channel_id \
             OR slack_thread_list_rows.parent_ts IS DISTINCT FROM EXCLUDED.parent_ts \
             THEN slack_thread_list_rows.parent_ts ELSE slack_thread_list_rows.retired_parent_ts END, \
           channel_id=EXCLUDED.channel_id, parent_ts=EXCLUDED.parent_ts, \
           parent_body_hash=EXCLUDED.parent_body_hash, updated_at=now()",
    )
    .bind(install)
    .bind(resource)
    .bind(channel_id)
    .bind(parent_ts)
    .bind(parent_body_hash)
    .execute(pool)
    .await?;
    Ok(())
}

/// `true` the first time this activity is copied. A replay returns `false`.
pub(crate) async fn remember_event(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    event_key: &str,
) -> AppResult<bool> {
    let inserted: Option<i32> = sqlx::query_scalar(
        "INSERT INTO slack_thread_list_events(install_id,resource_id,event_key) VALUES($1,$2,$3) \
         ON CONFLICT DO NOTHING RETURNING 1",
    )
    .bind(install)
    .bind(resource)
    .bind(event_key)
    .fetch_optional(pool)
    .await?;
    Ok(inserted.is_some())
}

pub(crate) fn body_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Internal phase names. A parent never shows these: the second line is a status sentence
/// a person can read, or it is absent.
const PHASE_WORDS: &[&str] = &[
    "discovery",
    "building",
    "prototype",
    "review",
    "released",
    "closed",
];

/// Normalizes a thread title for a Slack list parent.
pub(crate) fn parent_title(title: &str) -> &str {
    match title.trim() {
        "" => "Thread",
        other => other,
    }
}

fn thread_url(state: &AppState, thread_id: Uuid) -> String {
    format!(
        "{}/#thread={thread_id}",
        super::public_origin(state).trim_end_matches('/')
    )
}

/// The channel parent message: the title once, `Closed` or `Released` when applicable, and
/// `Open in Hamster` as a clickable link. Status summaries belong in thread replies, never on
/// the top-level parent.
pub(crate) fn channel_parent(title: &str, phase: &str, url_or_summary: &str) -> String {
    let url = extract_studio_url(url_or_summary);
    let body = with_status(parent_title(title), phase);
    let link = url.map(|url| format!("[{}]({url})", crate::chat::surface::label("openInStudio")));
    let reserve = link
        .as_ref()
        .map(|line| line.chars().count() + 1)
        .unwrap_or(0);
    let room = SLACK_FIT.saturating_sub(reserve).max(1);
    let mut text = fit_slack(&slack_safe(&body), room);
    if let Some(link) = link {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&link);
    }
    text
}

fn is_valid_studio_url(url: &str) -> bool {
    let http = url.starts_with("https://") || url.starts_with("http://");
    http && !url.contains(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']'))
}

fn extract_studio_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if is_valid_studio_url(trimmed) {
        return Some(trimmed.to_owned());
    }
    split_studio_link(input).1
}

/// Pulls `Open in Hamster: <url>` off the end so the address can be a link or omitted from
/// thread replies. Anything else stays in the status.
fn split_studio_link(summary: &str) -> (String, Option<String>) {
    let marker = format!("{}: ", crate::chat::surface::label("openInStudio"));
    let Some(at) = summary.rfind(&marker) else {
        return (summary.to_owned(), None);
    };
    let url = summary[at + marker.len()..].trim();
    if !is_valid_studio_url(url) {
        return (summary.to_owned(), None);
    }
    (summary[..at].trim().to_owned(), Some(url.to_owned()))
}

/// Parses a leading `"…"` or `“…”` segment, returning `(quoted, rest_after_closing_quote)`.
fn strip_quoted_prefix(text: &str) -> Option<(&str, &str)> {
    if let Some(rest) = text.strip_prefix('“') {
        let end = rest.find('”')?;
        Some((&rest[..end], &rest[end + '”'.len_utf8()..]))
    } else if let Some(rest) = text.strip_prefix('"') {
        let end = rest.find('"')?;
        Some((&rest[..end], &rest[end + 1..]))
    } else {
        None
    }
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut line = first.to_uppercase().collect::<String>();
    line.extend(chars);
    line
}

/// Drops a leading quoted copy of `title`, including `On “<title>”, ` and
/// `The change on “<title>” `. A cut title ends with `…` and still counts.
pub(crate) fn without_repeated_title(title: &str, summary: &str) -> String {
    let summary = summary.trim();
    if let Some(after_on) = summary.strip_prefix("On ")
        && let Some((quoted, after)) = strip_quoted_prefix(after_on)
        && repeats_title(title, quoted)
    {
        let after = after
            .trim_start()
            .strip_prefix(',')
            .unwrap_or(after)
            .trim_start();
        return capitalize_first(after);
    }
    if let Some(after_prefix) = summary.strip_prefix("The change on ")
        && let Some((quoted, after)) = strip_quoted_prefix(after_prefix)
        && repeats_title(title, quoted)
    {
        let after = after.trim_start();
        return if after.is_empty() {
            String::new()
        } else {
            format!("The change {after}")
        };
    }
    if let Some((quoted, after)) = strip_quoted_prefix(summary)
        && repeats_title(title, quoted)
    {
        return capitalize_first(after.trim_start());
    }
    summary.to_owned()
}

/// `thread.updated` changes already mirrored by `thread.activity` (or title-only renames).
/// Skipping these avoids posting a second reply under the parent for the same event.
fn status_covered_by_activity(change: &str) -> bool {
    matches!(
        change,
        "title" | "submitted" | "merged" | "completed" | "failed" | "stopped"
    )
}

/// Distinct `thread.updated` status reply for inside the Slack thread, with the repeated
/// thread title and trailing `Open in Hamster` link stripped. Returns `None` when the event
/// has no distinct status line or is already covered by `thread.activity`.
pub(crate) fn status_reply_line(title: &str, data: &Value) -> Option<String> {
    let change = data["change"].as_str().unwrap_or("");
    if status_covered_by_activity(change) {
        return None;
    }
    let summary = data["summary"].as_str().unwrap_or("");
    let (status, _) = split_studio_link(summary);
    let line = without_repeated_title(title, &status);
    let line = line.trim();
    if line.is_empty()
        || line == title.trim()
        || PHASE_WORDS
            .iter()
            .any(|word| line.eq_ignore_ascii_case(word))
    {
        return None;
    }
    Some(line.to_owned())
}

/// Dedup key in `slack_thread_list_events` for a `thread.updated` status reply. Keying on
/// the normalized reply line deduplicates across both retries and multiple subscriptions.
pub(crate) fn status_reply_key(line: &str) -> String {
    format!("status:{}", body_hash(line))
}

fn repeats_title(title: &str, quoted: &str) -> bool {
    let title = title.trim();
    let quoted = quoted.trim();
    if title.is_empty() || quoted.is_empty() {
        return false;
    }
    let bare = quoted.trim_end_matches(['.', '…']);
    if title.eq_ignore_ascii_case(bare) {
        return true;
    }
    quoted.ends_with('…')
        && bare.chars().count() >= 40
        && title
            .to_ascii_lowercase()
            .starts_with(&bare.to_ascii_lowercase())
}

/// What to do with the list parent already stored for this thread.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParentWrite<'a> {
    /// The message in this channel already says this.
    Same(&'a str),
    /// Edit that message. A title change stays on this `ts`; it does not post another parent.
    Edit(&'a str),
    /// Nothing in this channel yet, or the stored row belongs to another channel.
    Post,
}

pub(crate) fn parent_write<'a>(
    stored_channel: Option<&'a str>,
    stored_ts: Option<&'a str>,
    stored_hash: Option<&str>,
    list_channel: &str,
    next_hash: &str,
) -> ParentWrite<'a> {
    match (stored_channel, stored_ts) {
        (Some(channel), Some(ts)) if channel == list_channel => {
            if stored_hash == Some(next_hash) {
                ParentWrite::Same(ts)
            } else {
                ParentWrite::Edit(ts)
            }
        }
        _ => ParentWrite::Post,
    }
}

/// A thread that already lives in another Slack channel keeps its transcript there.
pub(crate) fn copies_activity(origin_channel: Option<&str>, list_channel: &str) -> bool {
    origin_channel.is_none_or(|channel| channel == list_channel)
}

/// Whether this event is a timeline transcript entry (`thread.activity`) rather than a
/// `thread.updated` status notice. Both may post replies under the parent; only activity
/// carries transcript attribution, body quotes, and media attachments.
pub(crate) fn posts_transcript(name: &str) -> bool {
    name == "thread.activity"
}

/// Timeline kinds that belong in the list channel: only allowlisted primary kinds.
pub(crate) fn mirrors_timeline_kind(change: &str) -> bool {
    crate::thread_conversation::mirrors_kind(change)
}

/// Whether a `thread.activity` event belongs in the list channel, including `outcome` state.
pub(crate) fn mirrors_timeline_event(change: &str, data: &Value) -> bool {
    crate::thread_conversation::mirrors_entry(change, data)
}

/// The ask already lives in this parent thread, so its own posts are the transcript.
pub(crate) fn already_in_parent(
    origin_channel: Option<&str>,
    origin_thread: Option<&str>,
    list_channel: &str,
    parent_ts: &str,
) -> bool {
    origin_channel == Some(list_channel) && origin_thread == Some(parent_ts)
}

/// Slack blockquote for a body line: `> quoted words`.
fn blockquote_body(body: &str) -> String {
    body.lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The copy under the parent, said to the whole channel: who did what and their words. The
/// event's `summary` is written to one follower ("on a thread you follow"), so it is not used.
/// When both are set, attribution is one italic line and the body is blockquoted so the list
/// reads as a transcript snippet, not a log label with a colon.
pub(crate) fn transcript_line(data: &Value) -> Option<String> {
    let text = |key: &str| {
        data[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    match (text("line"), text("body")) {
        (Some(line), Some(body)) => Some(format!("_{line}_\n{}", blockquote_body(body))),
        (Some(line), None) => Some(line.to_owned()),
        (None, Some(body)) => Some(blockquote_body(body)),
        (None, None) => None,
    }
}

/// Closed and released threads do not gain a parent until they are open again.
pub(crate) fn opens_parent(phase: &str, exists: bool) -> bool {
    exists || !matches!(phase, "released" | "closed")
}

/// A closed or released thread that already has a parent says so in words. Internal phase
/// names stay out of [`parent_text`].
pub(crate) fn with_status(text: &str, phase: &str) -> String {
    let word = match phase {
        "closed" => "Closed",
        "released" => "Released",
        _ => return text.to_owned(),
    };
    if text.lines().any(|line| line == word) {
        text.to_owned()
    } else {
        format!("{text}\n{word}")
    }
}

/// Slack's markdown field stays under this, with room for the cut mark.
const SLACK_FIT: usize = 3_000;

/// Cuts `text` to `max` characters and ends a cut with `…`. The thread in Studio keeps
/// the rest.
pub(crate) fn fit_slack(text: &str, max: usize) -> String {
    let max = max.max(1);
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let keep = max - 1;
    let mut cut: String = text.chars().take(keep).collect();
    cut.push('…');
    cut
}

/// Typed words that would mention someone or become a link. Our own links are added after this.
pub(crate) fn slack_safe(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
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
        }
        if c == ']' && chars.get(i + 1) == Some(&'(') {
            out.push(']');
            out.push('\u{200b}');
            i += 1;
            continue;
        }
        // Slack's markdown decodes `&lt;`, so a broadcast has to be broken as well as encoded.
        // A zero-width space after `<` or `:` keeps `<!channel>`, `<@U…>` and `https://` from
        // becoming a mention or a link when the entities are turned back into characters.
        if c == ':' && chars.get(i + 1) == Some(&'/') && chars.get(i + 2) == Some(&'/') {
            out.push(':');
            out.push('\u{200b}');
            i += 1;
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;\u{200b}"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// A member link Slack can fetch. Links are minted on the instance origin, which is often
/// localhost; Slack fetches the same path on the public host. Other URLs stay as they are.
pub(crate) fn for_slack(public_origin: &str, url: &str) -> String {
    let Ok(public) = url::Url::parse(public_origin) else {
        return url.to_owned();
    };
    let Ok(mut link) = url::Url::parse(url) else {
        return url.to_owned();
    };
    if !link.path().starts_with("/m/") {
        return url.to_owned();
    }
    if link.set_scheme(public.scheme()).is_err() {
        return url.to_owned();
    }
    if let Some(host) = public.host_str()
        && link.set_host(Some(host)).is_err()
    {
        return url.to_owned();
    }
    let _ = link.set_port(public.port());
    link.to_string()
}

/// Rewrites member-link targets in markdown so a person in Slack can open them.
pub(crate) fn slack_member_urls(public_origin: &str, text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("](") {
        out.push_str(&rest[..start + 2]);
        rest = &rest[start + 2..];
        if let Some(end) = rest.find(')') {
            out.push_str(&for_slack(public_origin, &rest[..end]));
            out.push(')');
            rest = &rest[end + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// A Studio link that still opens after a member link expires.
pub(crate) fn studio_media_line(origin: &str, id: &str, label: &str) -> String {
    let origin = origin.trim_end_matches('/');
    let label: String = label
        .chars()
        .filter(|c| !"[]()".contains(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let label = if label.is_empty() { "File" } else { &label };
    format!("\n[{}]({origin}/api/v1/media/{id})", slack_safe(label))
}

const STOP_NOT_IN: &str = "The app is not in this channel, so sync cannot post. In Slack, invite it with /invite, then save the channel again.";
const STOP_ARCHIVED: &str =
    "This channel is archived, so sync cannot post. Unarchive it, or choose another channel.";
const STOP_PUBLIC: &str = "This channel is public. Choose a private channel the app is in.";
const SAVE_NOT_IN: &str = "The app has to be in the channel. Invite it with /invite, then refresh.";
const SAVE_OUTSIDE: &str = "Choose a channel in this workspace. Direct messages and channels shared outside it cannot stay in sync.";

/// Why posting to this channel should stop, from a Slack error. `None` for a limit or any
/// other refusal, which is retried or reported, not treated as a dead channel.
pub(crate) fn posting_problem(error: &str) -> Option<&'static str> {
    if error.contains("not_in_channel") || error.contains("channel_not_found") {
        Some(STOP_NOT_IN)
    } else if error.contains("is_archived") {
        Some(STOP_ARCHIVED)
    } else {
        None
    }
}

pub(crate) fn activity_key(event: &Value) -> String {
    let data = &event["data"];
    let key = if let Some(entry) = data["entryId"].as_str().filter(|id| !id.is_empty()) {
        entry.to_owned()
    } else if let Some(id) = event["eventId"].as_str().filter(|id| !id.is_empty()) {
        id.to_owned()
    } else {
        format!(
            "{}:{}:{}:{}",
            event["name"].as_str().unwrap_or(""),
            data["change"].as_str().unwrap_or(""),
            data["threadId"].as_str().unwrap_or(""),
            data["summary"].as_str().unwrap_or("")
        )
    };
    key.chars().take(256).collect()
}

/// Where a Slack parent sits relative to the list channel in use now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParentPlace {
    /// The list still posts under this message.
    Current(Uuid),
    /// The list moved, or this message was replaced. A reply here is not a comment.
    Retired(Uuid),
}

pub(crate) async fn resource_for_parent(
    pool: &PgPool,
    install: Uuid,
    channel_id: &str,
    parent_ts: &str,
) -> AppResult<Option<ParentPlace>> {
    let Some(record) = sqlx::query(
        "SELECT resource_id, channel_id=$2 AND parent_ts=$3 AS current \
         FROM slack_thread_list_rows \
         WHERE install_id=$1 AND ((channel_id=$2 AND parent_ts=$3) \
            OR (retired_channel=$2 AND retired_parent_ts=$3))",
    )
    .bind(install)
    .bind(channel_id)
    .bind(parent_ts)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let resource: Uuid = record.get("resource_id");
    let current: bool = record.get("current");
    Ok(Some(if current {
        ParentPlace::Current(resource)
    } else {
        ParentPlace::Retired(resource)
    }))
}

/// Projects one bridge event into each install's thread-list channel. Origin posts are unchanged.
pub(crate) async fn project(state: &AppState, body: &str) -> AppResult<()> {
    let event: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let name = event["name"].as_str().unwrap_or("");
    if name != "thread.updated" && name != "thread.activity" {
        return Ok(());
    }
    let data = &event["data"];
    let Some(thread_id) = data["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(());
    };
    let Some(record) = sqlx::query(
        "SELECT t.title, t.phase, r.org_id FROM resources r \
         JOIN workspace_threads t ON t.id=r.id WHERE r.id=$1",
    )
    .bind(thread_id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(());
    };
    let title: String = record.get("title");
    let phase: String = record.get("phase");
    let org: Uuid = record.get("org_id");
    // The parent stays scannable: title, Closed/Released when applicable, and Open in Hamster.
    // Status updates and activity quotes go inside the thread as replies.
    let text = channel_parent(&title, &phase, &thread_url(state, thread_id));
    let installs = sqlx::query(
        "SELECT id FROM chat_installs \
         WHERE org_id=$1 AND provider='slack' AND revoked_at IS NULL \
           AND thread_list_channel IS NOT NULL",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    for install_id in installs {
        let install_id: Uuid = install_id.get("id");
        let Some(install) = super::install(state, install_id).await? else {
            continue;
        };
        let Some(list_channel) = channel(&state.pool, install.id).await? else {
            continue;
        };
        if let Err(error) = show_in_list(
            state,
            &install,
            &list_channel,
            thread_id,
            &title,
            &phase,
            &text,
            &event,
        )
        .await
        {
            // One install must not stop the others. A dead channel is not retried. A transient
            // Slack failure is tried again on a later sweep, and the reply key stops a second post.
            if posting_problem(&error.to_string()).is_some()
                || super::slack::api::lost_thread(&error)
            {
                tracing::warn!(%error, install = %install.id, "thread list skipped a post");
            } else {
                tracing::warn!(%error, install = %install.id, "thread list will retry a post");
                enqueue_retry(install.id, body);
            }
        }
    }
    Ok(())
}

/// A list post Slack refused for a moment. The sweep tries it again. The process keeps this
/// list; a restart does not, and the next change to the thread posts the current text.
struct PendingPost {
    at: std::time::Instant,
    attempts: u8,
    install: Uuid,
    body: String,
}

fn pending_posts() -> &'static std::sync::Mutex<Vec<PendingPost>> {
    static PENDING: std::sync::OnceLock<std::sync::Mutex<Vec<PendingPost>>> =
        std::sync::OnceLock::new();
    PENDING.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn enqueue_retry(install: Uuid, body: &str) {
    let Ok(mut pending) = pending_posts().lock() else {
        return;
    };
    if pending
        .iter()
        .any(|post| post.install == install && post.body == body)
    {
        return;
    }
    if pending.len() >= 64 {
        pending.remove(0);
    }
    pending.push(PendingPost {
        at: std::time::Instant::now() + std::time::Duration::from_secs(15),
        attempts: 1,
        install,
        body: body.to_owned(),
    });
}

/// Posts any list update Slack refused for a moment. One install's failure does not stop the rest.
pub(crate) async fn retry_pending(state: &AppState) {
    let due = {
        let Ok(mut pending) = pending_posts().lock() else {
            return;
        };
        let now = std::time::Instant::now();
        let mut due = Vec::new();
        let mut later = Vec::new();
        for post in pending.drain(..) {
            if post.at <= now {
                due.push(post);
            } else {
                later.push(post);
            }
        }
        *pending = later;
        due
    };
    for post in due {
        if post.attempts >= 5 {
            tracing::warn!(
                install = %post.install,
                "thread list dropped a post after repeated Slack failures"
            );
            continue;
        }
        // `project` keeps a transient failure on the queue at attempt 1. Count this try on top.
        if let Err(error) = project(state, &post.body).await {
            tracing::warn!(%error, install = %post.install, "thread list will retry a post");
        }
        let Ok(mut pending) = pending_posts().lock() else {
            continue;
        };
        let Some(index) = pending
            .iter()
            .position(|item| item.install == post.install && item.body == post.body)
        else {
            continue;
        };
        let attempts = post.attempts + 1;
        if attempts >= 5 {
            pending.remove(index);
            tracing::warn!(
                install = %post.install,
                "thread list dropped a post after repeated Slack failures"
            );
            continue;
        }
        pending[index].attempts = attempts;
        pending[index].at =
            std::time::Instant::now() + std::time::Duration::from_secs(15 * u64::from(attempts));
    }
}

async fn show_in_list(
    state: &AppState,
    install: &super::Install,
    list_channel: &str,
    thread_id: Uuid,
    title: &str,
    phase: &str,
    text: &str,
    event: &Value,
) -> AppResult<()> {
    let is_activity = posts_transcript(event["name"].as_str().unwrap_or(""));
    if is_activity {
        let change = event["data"]["change"].as_str().unwrap_or("");
        if !mirrors_timeline_event(change, &event["data"]["data"]) {
            return Ok(());
        }
    }
    if let Some(problem) = channel_stopped(&install.token, list_channel).await? {
        tracing::info!(problem, "thread list is not posting");
        return Ok(());
    }
    // The private channel is the audience. Read access matters when someone replies,
    // not when this parent is posted. A public channel already stopped above.
    let existing = row(&state.pool, install.id, thread_id).await?;
    if !opens_parent(phase, existing.is_some()) {
        return Ok(());
    }
    let hash = body_hash(text);
    let parent_ts = match parent_write(
        existing.as_ref().map(|stored| stored.channel_id.as_str()),
        existing.as_ref().map(|stored| stored.parent_ts.as_str()),
        existing
            .as_ref()
            .map(|stored| stored.parent_body_hash.as_str()),
        list_channel,
        &hash,
    ) {
        ParentWrite::Same(ts) => ts.to_owned(),
        ParentWrite::Edit(ts) => {
            let edited = super::slack::api::update_blocks(
                &install.token,
                list_channel,
                ts,
                text,
                Vec::new(),
            )
            .await?;
            if edited {
                upsert_row(&state.pool, install.id, thread_id, list_channel, ts, &hash).await?;
                ts.to_owned()
            } else {
                fresh_parent(state, install, list_channel, thread_id, text, &hash).await?
            }
        }
        ParentWrite::Post => {
            fresh_parent(state, install, list_channel, thread_id, text, &hash).await?
        }
    };
    let (line, images, key) = if is_activity {
        let Some(line) = transcript_line(&event["data"]) else {
            return Ok(());
        };
        let line = fit_slack(&slack_safe(&line), SLACK_FIT);
        let (mut images, other) = activity_images(state, install, &event["data"]).await;
        // Member links are minted on the instance origin. Slack fetches and shows the public host.
        let public = super::public_origin(state);
        for image in &mut images {
            image.url = for_slack(&public, &image.url);
        }
        let other = slack_member_urls(&public, &other);
        // The permanent Hamster media link stays in the text while the 24h preview URL
        // goes only on Slack's inline image block.
        let line = reply_text(&line, &images, &other);
        (line, images, activity_key(event))
    } else {
        let Some(status) = status_reply_line(title, &event["data"]) else {
            return Ok(());
        };
        let key = status_reply_key(&status);
        let line = fit_slack(&slack_safe(&status), SLACK_FIT);
        (line, Vec::new(), key)
    };
    let origin = sqlx::query(
        "SELECT origin_channel, origin_thread FROM intelligence_channel_threads \
         WHERE connection_id=$1 AND resource_id=$2 AND origin_channel IS NOT NULL \
         LIMIT 1",
    )
    .bind(install.id)
    .bind(thread_id)
    .fetch_optional(&state.pool)
    .await?;
    let origin_channel = origin
        .as_ref()
        .map(|row| row.get::<String, _>("origin_channel"));
    let origin_thread = origin
        .as_ref()
        .and_then(|row| row.get::<Option<String>, _>("origin_thread"));
    if !copies_activity(origin_channel.as_deref(), list_channel)
        || already_in_parent(
            origin_channel.as_deref(),
            origin_thread.as_deref(),
            list_channel,
            &parent_ts,
        )
    {
        return Ok(());
    }
    let already: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM slack_thread_list_events \
         WHERE install_id=$1 AND resource_id=$2 AND event_key=$3",
    )
    .bind(install.id)
    .bind(thread_id)
    .bind(&key)
    .fetch_optional(&state.pool)
    .await?;
    if already.is_some() {
        return Ok(());
    }
    if let Err(error) = post_reply(install, list_channel, &parent_ts, &line, &images).await {
        if super::slack::api::lost_thread(&error) {
            // The parent is gone. One new parent, then the reply under it. Not again.
            let parent_ts =
                fresh_parent(state, install, list_channel, thread_id, text, &hash).await?;
            post_reply(install, list_channel, &parent_ts, &line, &images).await?;
        } else if posting_problem(&error.to_string()).is_some() {
            tracing::warn!(%error, "thread list stopped posting");
            return Ok(());
        } else {
            return Err(error);
        }
    }
    remember_event(&state.pool, install.id, thread_id, &key).await?;
    Ok(())
}

async fn post_reply(
    install: &super::Install,
    channel: &str,
    parent_ts: &str,
    text: &str,
    images: &[super::media::Image],
) -> AppResult<()> {
    if let Some(blocks) = super::slack::transcript_image_blocks(text, images) {
        match super::slack::api::post_in_thread_mrkdwn(
            &install.token,
            channel,
            parent_ts,
            text,
            blocks,
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(error) if super::slack::refused_blocks(&error) => {
                tracing::warn!(%error, "thread list image posted as a link");
            }
            Err(error) => return Err(error),
        }
    }
    super::slack::api::post_in_thread_mrkdwn(&install.token, channel, parent_ts, text, Vec::new())
        .await
}

/// `Some` when the channel is public, archived, or the app is not in it. Posting stops.
async fn channel_stopped(token: &str, channel: &str) -> AppResult<Option<&'static str>> {
    match super::slack::api::call(token, "conversations.info", json!({ "channel": channel })).await
    {
        Err(error) => match posting_problem(&error.to_string()) {
            Some(problem) => Ok(Some(problem)),
            None => Err(error),
        },
        Ok(info) => Ok(channel_stop(&info["channel"])),
    }
}

fn channel_stop(channel: &Value) -> Option<&'static str> {
    if channel["is_private"] != json!(true) && channel["is_mpim"] != json!(true) {
        Some(STOP_PUBLIC)
    } else if channel["is_archived"] == json!(true) {
        Some(STOP_ARCHIVED)
    } else if channel["is_member"] == json!(false) {
        Some(STOP_NOT_IN)
    } else {
        None
    }
}

pub(crate) const LIST_FEED_CLIENT: &str = "slack-thread-list";

/// Extracts `<id>` from a member-scoped media URL (`/m/<id>/...`).
fn media_id_from_member_url(url: &str) -> Option<&str> {
    let after_scheme = url.find("://").map(|i| &url[i + 3..]).unwrap_or(url);
    let path_start = after_scheme.find('/')?;
    let rest = after_scheme[path_start..].strip_prefix("/m/")?;
    let id = rest.split('/').next()?;
    (!id.is_empty()).then_some(id)
}

fn has_studio_media_link(other: &str, member_url: &str) -> bool {
    media_id_from_member_url(member_url)
        .is_some_and(|id| other.contains(&format!("/api/v1/media/{id})")))
}

fn media_fallback_label(kind: &str) -> &'static str {
    match kind {
        "image" => "Image",
        "video" => "Video",
        _ => "File",
    }
}

/// The reply under the parent: the words, permanent Hamster media links (or a fallback
/// preview link when no `/api/v1/media/<id>` link is present), then videos and other files.
/// Slack shows an image from its inline `image` block; the permanent link stays in the text
/// so the reply still links to the full file even when the block is refused or the 24h
/// preview expires.
pub(crate) fn reply_text(line: &str, images: &[super::media::Image], other: &str) -> String {
    let mut text = line.to_owned();
    for image in images {
        if has_studio_media_link(other, &image.url) {
            continue;
        }
        let label = if image.caption.trim().is_empty() {
            "Image"
        } else {
            image.caption.trim()
        };
        text.push_str(&format!("\n[{label}]({})", image.url));
    }
    text.push_str(other);
    text
}

/// Media ids on an activity payload that the read has not turned into links yet.
/// Ids already issued on `media` are left out. A comment often carries them only as
/// `data.mediaIds`, or as `media` items that name an id and nothing to open.
pub(crate) fn unexpanded_media_ids(data: &Value) -> Vec<String> {
    let mut linked = Vec::new();
    let mut pending = Vec::new();
    let push = |into: &mut Vec<String>, id: &str| {
        let id = id.trim();
        if id.is_empty() || into.iter().any(|kept| kept == id) {
            return;
        }
        into.push(id.to_owned());
    };
    if let Some(items) = data["media"].as_array() {
        for item in items {
            if item["access"] == json!(false) {
                continue;
            }
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            let has_link = item["previewUrl"]
                .as_str()
                .is_some_and(|url| !url.is_empty())
                || item["url"].as_str().is_some_and(|url| !url.is_empty());
            if has_link {
                push(&mut linked, id);
            } else {
                push(&mut pending, id);
            }
        }
    }
    for list in [&data["mediaIds"], &data["data"]["mediaIds"]] {
        let Some(ids) = list.as_array() else {
            continue;
        };
        for id in ids {
            let Some(id) = id.as_str() else {
                continue;
            };
            if linked.iter().any(|kept| kept == id) {
                continue;
            }
            push(&mut pending, id);
        }
    }
    for id in crate::thread_conversation::marked_media(data["body"].as_str().unwrap_or("")) {
        let id = id.to_string();
        if linked.iter().any(|kept| kept == &id) {
            continue;
        }
        push(&mut pending, &id);
    }
    pending
}

/// Images to show inline, and a link line for the other media on the same entry.
/// `data` is the activity payload: `media` is what the read already issued, and `data.mediaIds`
/// names the items when that list has no links yet.
pub(crate) fn timeline_media(data: &Value) -> (Vec<super::media::Image>, String) {
    let mut images = Vec::new();
    let mut other = String::new();
    let Some(items) = data["media"].as_array() else {
        return (images, other);
    };
    for item in items {
        if item["access"] == json!(false) {
            continue;
        }
        let caption = item["caption"].as_str().unwrap_or("").trim();
        let preview = item["previewUrl"].as_str().filter(|url| !url.is_empty());
        let url = item["url"].as_str().filter(|url| !url.is_empty());
        let video = item["kind"] == "video";
        if !video && let Some(shown) = preview.or(url) {
            images.push(super::media::Image {
                url: shown.to_owned(),
                caption: caption.to_owned(),
            });
            continue;
        }
        // Items with an id get their permanent `/api/v1/media/<id>` link in `activity_images`
        // so videos and other files are not linked twice.
        if item["id"].as_str().is_some_and(|id| !id.trim().is_empty()) {
            continue;
        }
        let Some(url) = url.or(preview) else {
            continue;
        };
        let label = if caption.is_empty() {
            if video { "Video" } else { "File" }
        } else {
            caption
        };
        other.push_str(&format!("\n[{label}]({url})"));
    }
    (images, other)
}

/// Inline images and permanent Hamster links collected directly from an activity payload's
/// `media` array (before DB expansion of `unexpanded_media_ids`).
fn activity_media_from_payload(
    origin: &str,
    data: &Value,
) -> (Vec<super::media::Image>, String, Vec<String>) {
    let (images, mut other) = timeline_media(data);
    let mut studio_ids = Vec::new();
    let mut push_studio = |other: &mut String, id: &str, label: &str| {
        if id.is_empty() || studio_ids.iter().any(|kept: &String| kept == id) {
            return;
        }
        studio_ids.push(id.to_owned());
        other.push_str(&studio_media_line(origin, id, label));
    };
    if let Some(items) = data["media"].as_array() {
        for item in items {
            if item["access"] == json!(false) {
                continue;
            }
            // An item with no link is expanded below, which adds the permanent link once.
            let has_link = item["previewUrl"]
                .as_str()
                .is_some_and(|url| !url.is_empty())
                || item["url"].as_str().is_some_and(|url| !url.is_empty());
            if !has_link {
                continue;
            }
            if let Some(id) = item["id"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                let caption = item["caption"].as_str().unwrap_or("").trim();
                let label = if caption.is_empty() {
                    media_fallback_label(item["kind"].as_str().unwrap_or(""))
                } else {
                    caption
                };
                push_studio(&mut other, id, label);
            }
        }
    }
    drop(push_studio);
    (images, other, studio_ids)
}

/// Inline images and other-file links for one timeline entry.
async fn activity_images(
    state: &AppState,
    install: &super::Install,
    data: &Value,
) -> (Vec<super::media::Image>, String) {
    let origin = super::public_origin(state);
    let (mut images, mut other, mut studio_ids) = activity_media_from_payload(&origin, data);
    let ids: Vec<Uuid> = unexpanded_media_ids(data)
        .iter()
        .filter_map(|id| Uuid::parse_str(id).ok())
        .collect();
    if ids.is_empty() {
        return (images, other);
    }
    let Some(connection) = list_connection(&state.pool, install.id)
        .await
        .ok()
        .flatten()
    else {
        return (images, other);
    };
    let Ok(grant) = crate::agent_access::home_grant(state, connection).await else {
        return (images, other);
    };
    let Ok(links) = crate::media::issue_member_links(state, grant.id, &ids).await else {
        tracing::warn!(install = %install.id, "thread-list media links not issued");
        return (images, other);
    };
    let rows: Vec<(Uuid, String, String, String)> = match sqlx::query_as(
        "SELECT id, kind, media_type, caption FROM media WHERE id=ANY($1) AND state='ready'",
    )
    .bind(&ids)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, install = %install.id, "thread-list media not read");
            return (images, other);
        }
    };
    let inline_types = ["image/png", "image/jpeg", "image/gif"];
    for (id, kind, media_type, caption) in rows {
        let Some(link) = links.iter().find(|link| link.media_id == id) else {
            continue;
        };
        let caption = caption.trim();
        let label = if caption.is_empty() {
            media_fallback_label(&kind)
        } else {
            caption
        };
        if kind != "video"
            && let Some(url) = link.preview_url.clone().or_else(|| {
                inline_types
                    .contains(&media_type.as_str())
                    .then(|| link.url.clone())
            })
        {
            images.push(super::media::Image {
                url,
                caption: caption.to_owned(),
            });
        }
        let id_str = id.to_string();
        if !studio_ids.iter().any(|kept| kept == &id_str) {
            studio_ids.push(id_str.clone());
            other.push_str(&studio_media_line(&origin, &id_str, label));
        }
    }
    (images, other)
}

async fn list_connection(pool: &PgPool, install: Uuid) -> AppResult<Option<Uuid>> {
    let stored: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT thread_list_connection FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install)
    .fetch_optional(pool)
    .await?;
    Ok(stored.flatten())
}

pub(crate) async fn ensure_list_feed(
    state: &AppState,
    install_id: Uuid,
    actor: Uuid,
    project: Option<Uuid>,
) -> AppResult<()> {
    let Some(project) = project else {
        return Ok(());
    };
    if let Some(connection) = list_connection(&state.pool, install_id).await? {
        if let Ok(grant) = crate::agent_access::home_grant(state, connection).await {
            if grant.project_id == project {
                return crate::system_mcp::events::thread_list_feed::ensure(state).await;
            }
            drop_list_feed(state, install_id).await?;
        }
    }
    let grant = crate::agent_access::create_internal(
        state,
        actor,
        project,
        LIST_FEED_CLIENT,
        "Slack two-way sync",
    )
    .await?;
    sqlx::query(
        "UPDATE chat_installs SET thread_list_connection=$2, updated_at=now() \
         WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install_id)
    .bind(grant.id)
    .execute(&state.pool)
    .await?;
    crate::system_mcp::events::thread_list_feed::ensure(state).await
}

async fn drop_list_feed(state: &AppState, install_id: Uuid) -> AppResult<()> {
    let Some(connection) = list_connection(&state.pool, install_id).await? else {
        return Ok(());
    };
    crate::system_mcp::events::thread_list_feed::remove(&state.pool, &[connection]).await?;
    let mut conn = state.pool.acquire().await?;
    crate::agent_access::end_internal(&mut conn, connection, LIST_FEED_CLIENT).await?;
    sqlx::query(
        "UPDATE chat_installs SET thread_list_connection=NULL, updated_at=now() \
         WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn fresh_parent(
    state: &AppState,
    install: &super::Install,
    list_channel: &str,
    thread_id: Uuid,
    text: &str,
    hash: &str,
) -> AppResult<String> {
    let (_, ts) =
        super::slack::api::post_blocks(&install.token, list_channel, None, text, Vec::new())
            .await?;
    upsert_row(&state.pool, install.id, thread_id, list_channel, &ts, hash).await?;
    Ok(ts)
}

/// Admin route: read or set the install's thread-list channel. A null channel turns it off.
pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/chat/{provider}/thread-list",
        get(show).put(set),
    )
}

#[derive(Deserialize)]
struct ChannelInput {
    channel: Option<String>,
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install_id = active_install(&state.pool, org, provider).await?;
    let stored = channel(&state.pool, install_id).await?;
    let loaded = match super::install(&state, install_id).await? {
        Some(install) => {
            let channels = super::slack::private_channels(&install.token).await;
            Some((install, channels))
        }
        None => None,
    };
    let (options, options_error, problem, unlinked) = match loaded {
        Some((install, Ok(channels))) => {
            let options = json!(
                channels
                    .into_iter()
                    .map(|(id, name)| json!({"id": id, "name": name}))
                    .collect::<Vec<_>>()
            );
            let (problem, unlinked) = channel_notice(&state, &install, stored.as_deref()).await?;
            (options, None, problem, unlinked)
        }
        Some((install, Err(error))) => {
            let (problem, unlinked) = channel_notice(&state, &install, stored.as_deref()).await?;
            (json!([]), Some(error.to_string()), problem, unlinked)
        }
        None => (json!([]), None, None, 0),
    };
    let mut body = json!({ "channel": stored, "options": options, "unlinked": unlinked });
    if let Some(error) = options_error {
        body["optionsError"] = json!(error);
    }
    if let Some(problem) = problem {
        body["problem"] = json!(problem);
    }
    Ok(Json(body))
}

/// The settings sentence for the selected channel, and how many people there are not linked.
/// Bots and the app are not counted. `None` for the sentence when the channel can post.
async fn channel_notice(
    state: &AppState,
    install: &super::Install,
    channel_id: Option<&str>,
) -> AppResult<(Option<String>, i64)> {
    let Some(channel_id) = channel_id else {
        return Ok((None, 0));
    };
    if let Some(problem) = channel_stopped(&install.token, channel_id).await? {
        return Ok((Some(problem.to_owned()), 0));
    }
    Ok((None, unlinked_humans(state, install, channel_id).await?))
}

async fn unlinked_humans(
    state: &AppState,
    install: &super::Install,
    channel_id: &str,
) -> AppResult<i64> {
    let Some(members) = install
        .provider
        .private_members(install, channel_id, 100)
        .await?
    else {
        return Ok(0);
    };
    let mut count = 0i64;
    for member in members {
        if member == install.app_user_id {
            continue;
        }
        let linked: Option<Uuid> = sqlx::query_scalar(
            "SELECT actor_id FROM chat_links WHERE install_id=$1 AND external_user_id=$2 \
             AND revoked_at IS NULL LIMIT 1",
        )
        .bind(install.id)
        .bind(&member)
        .fetch_optional(&state.pool)
        .await?;
        if linked.is_some() {
            continue;
        }
        if install.provider.is_bot(install, &member).await? {
            continue;
        }
        count += 1;
    }
    Ok(count)
}

/// `true` the first time this person is told that a reply here is not a comment.
pub(crate) async fn claim_stop_note(pool: &PgPool, install: Uuid, user: &str) -> AppResult<bool> {
    let key: String = format!("stopped:{user}").chars().take(256).collect();
    remember_event(pool, install, Uuid::nil(), &key).await
}

/// The list parent `dead_ts` is gone. Posts the thread's current title as a new parent
/// and returns its ts. `None` when this message was not a list parent.
pub(crate) async fn reopen_parent(
    state: &AppState,
    install: &super::Install,
    channel_id: &str,
    dead_ts: &str,
) -> AppResult<Option<String>> {
    let Some(ParentPlace::Current(resource) | ParentPlace::Retired(resource)) =
        resource_for_parent(&state.pool, install.id, channel_id, dead_ts).await?
    else {
        return Ok(None);
    };
    let Some(record) =
        sqlx::query("SELECT t.title, t.phase FROM workspace_threads t WHERE t.id=$1")
            .bind(resource)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(None);
    };
    let title: String = record.get("title");
    let phase: String = record.get("phase");
    let text = channel_parent(&title, &phase, &thread_url(state, resource));
    let hash = body_hash(&text);
    let ts = fresh_parent(state, install, channel_id, resource, &text, &hash).await?;
    Ok(Some(ts))
}

async fn set(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<ChannelInput>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install_id = active_install(&state.pool, org, provider).await?;
    let chosen = match input.channel.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(id)
            if (1..=256).contains(&id.chars().count()) && !id.contains(char::is_whitespace) =>
        {
            Some(id)
        }
        Some(_) => {
            return Err(AppError::Invalid(
                "Choose a channel, or leave it empty to turn sync off.".into(),
            ));
        }
    };
    let previous = channel(&state.pool, install_id).await?;
    if let Some(id) = chosen {
        let Some(install) = super::install(&state, install_id).await? else {
            return Err(AppError::NotFound);
        };
        let info = match super::slack::api::call(
            &install.token,
            "conversations.info",
            json!({ "channel": id }),
        )
        .await
        {
            Err(error) => match save_refusal_from_error(&error.to_string()) {
                Some(reason) => return Err(AppError::Invalid(reason.into())),
                None => return Err(error),
            },
            Ok(info) => info,
        };
        if let Some(reason) = save_refusal(&info["channel"]) {
            return Err(AppError::Invalid(reason.into()));
        }
        set_channel(&state.pool, install_id, chosen).await?;
        ensure_list_feed(&state, install_id, user.user_id, install.project_id).await?;
        if welcomes_list(previous.as_deref(), id) {
            let _ = super::slack::api::post(
                &install.token,
                id,
                None,
                "This channel stays in sync both ways. Each open thread gets a message. Reply under it to comment. Mention me to ask.",
            )
            .await;
        }
    } else {
        drop_list_feed(&state, install_id).await?;
        set_channel(&state.pool, install_id, None).await?;
    }
    Ok(Json(json!({ "channel": chosen })))
}

/// Why saving this channel fails. `None` when a private channel the app is in can be saved.
fn save_refusal(channel: &Value) -> Option<&'static str> {
    if channel["is_private"] != json!(true) && channel["is_mpim"] != json!(true) {
        return Some(STOP_PUBLIC);
    }
    if channel["is_archived"] == json!(true) || channel["is_member"] == json!(false) {
        return Some(SAVE_NOT_IN);
    }
    if !super::slack::in_this_workspace(channel) {
        return Some(SAVE_OUTSIDE);
    }
    None
}

fn save_refusal_from_error(error: &str) -> Option<&'static str> {
    posting_problem(error).map(|_| SAVE_NOT_IN)
}

/// Welcome only the first time a channel becomes the list. Saving the same channel again,
/// including one an app update copied onto the new install, stays quiet.
fn welcomes_list(previous: Option<&str>, chosen: &str) -> bool {
    previous != Some(chosen)
}

async fn active_install(pool: &PgPool, org: Uuid, provider: super::Provider) -> AppResult<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::chat::{Install, Provider};
    use std::sync::Arc;

    async fn slack_thread_list_store_exercise(pool: &PgPool) -> anyhow::Result<()> {
        let (_, install) = super::super::worker::tests::install(pool).await?;
        assert!(channel(pool, install).await?.is_none());
        assert!(!is_list_channel(pool, install, "C1").await?);
        set_channel(pool, install, Some("C1")).await?;
        assert_eq!(channel(pool, install).await?.as_deref(), Some("C1"));
        assert!(is_list_channel(pool, install, "C1").await?);
        set_channel(pool, install, None).await?;
        assert!(channel(pool, install).await?.is_none());

        set_channel(pool, install, Some("C9")).await?;
        let resource = Uuid::new_v4();
        assert!(row(pool, install, resource).await?.is_none());
        upsert_row(pool, install, resource, "C9", "1.1", "h1").await?;
        let stored = row(pool, install, resource).await?.expect("row");
        assert_eq!(stored.parent_ts, "1.1");
        upsert_row(pool, install, resource, "C9", "1.1", "h2").await?;
        assert_eq!(
            row(pool, install, resource)
                .await?
                .expect("row")
                .parent_body_hash,
            "h2"
        );
        assert!(remember_event(pool, install, resource, "e1").await?);
        assert!(!remember_event(pool, install, resource, "e1").await?);
        Ok(())
    }

    /// Store and ingress checks each get their own migrated schema; they run together so the
    /// suite does not wait on two serial migration passes.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
    async fn slack_thread_list_postgres_parallel() -> anyhow::Result<()> {
        tokio::try_join!(
            studio_db::test_util::isolated("slack_thread_list_store", |pool| async move {
                slack_thread_list_store_exercise(&pool).await
            }),
            studio_db::test_util::isolated("chat_list_reply", |pool| async move {
                super::super::ingress::slack_thread_list_ingress_exercise(&pool).await
            }),
        )?;
        Ok(())
    }

    #[test]
    fn a_carried_thread_list_channel_does_not_welcome_again() {
        assert!(!welcomes_list(Some("C9"), "C9"));
        assert!(welcomes_list(None, "C9"));
        assert!(welcomes_list(Some("C1"), "C9"));
    }

    #[test]
    fn slack_thread_list_unit_transcript_and_keys() {
        assert!(copies_activity(None, "C9"));
        assert!(copies_activity(Some("C9"), "C9"));
        assert!(!copies_activity(Some("C1"), "C9"));
        assert!(posts_transcript("thread.activity"));
        assert!(!posts_transcript("thread.updated"));
        assert!(mirrors_timeline_kind("comment"));
        assert!(mirrors_timeline_kind("media"));
        assert!(mirrors_timeline_kind("change"));
        assert!(mirrors_timeline_kind("revision"));
        assert!(mirrors_timeline_kind("review_requested"));
        assert!(mirrors_timeline_kind("shared"));
        assert!(mirrors_timeline_kind("outcome"));
        for excluded in [
            "idle",
            "review_withdrawn",
            "joined",
            "participant_added",
            "participant_removed",
            "nudge",
            "message",
            "proposal",
            "decision",
            "picked_up",
            "unknown_kind",
        ] {
            assert!(
                !mirrors_timeline_kind(excluded),
                "{excluded} must not mirror to Slack"
            );
            assert!(
                !mirrors_timeline_event(excluded, &json!({})),
                "{excluded} event must not mirror to Slack"
            );
        }
        for state in crate::thread_conversation::MIRROR_OUTCOME_STATES {
            assert!(
                mirrors_timeline_event("outcome", &json!({"state": state})),
                "outcome state {state} must mirror to Slack"
            );
        }
        assert!(!mirrors_timeline_event("outcome", &json!({})));
        assert!(!mirrors_timeline_event(
            "outcome",
            &json!({"state": "unknown_state"})
        ));
        assert!(already_in_parent(Some("C9"), Some("1.1"), "C9", "1.1"));
        assert!(!already_in_parent(Some("C9"), Some("2.2"), "C9", "1.1"));
        assert!(!already_in_parent(Some("C1"), Some("1.1"), "C9", "1.1"));
        assert!(!opens_parent("released", false));
        assert!(!opens_parent("closed", false));
        assert!(opens_parent("building", false));
        assert!(opens_parent("released", true));
        assert_eq!(parent_title(""), "Thread");
        assert_eq!(parent_title("  Checkout  "), "Checkout");
        let notice = "“Qualify Docker” started work. Open in Hamster: https://foundry.tryhamster.dev/#thread=1";
        assert_eq!(
            channel_parent("Qualify Docker", "building", notice),
            "Qualify Docker\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=1)",
            "parent message must contain only Title + Open in Hamster, never the status summary"
        );
        assert_eq!(
            channel_parent(
                "Qualify Docker",
                "building",
                "https://foundry.tryhamster.dev/#thread=1",
            ),
            "Qualify Docker\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=1)"
        );
        assert_eq!(
            channel_parent(
                "Emit change events",
                "released",
                "“Emit change events” finished, including “Delivery result”. Open in Hamster: https://foundry.tryhamster.dev/#thread=2",
            ),
            "Emit change events\nReleased\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=2)"
        );
        assert_eq!(
            channel_parent(
                "Emit change events",
                "closed",
                "https://foundry.tryhamster.dev/#thread=2",
            ),
            "Emit change events\nClosed\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=2)"
        );
        let shown = channel_parent("Qualify Docker", "building", notice);
        assert!(!shown.contains("Started work"));
        assert!(shown.contains("[Open in Hamster](https://foundry.tryhamster.dev/#thread=1)"));

        // Status replies strip repeated titles and trailing Open in Hamster links.
        assert_eq!(
            status_reply_line(
                "Qualify Docker",
                &json!({
                    "change": "started",
                    "summary": notice
                })
            )
            .as_deref(),
            Some("Started work.")
        );
        assert_eq!(
            status_reply_line(
                "Slack 2-way sync",
                &json!({
                    "change": "held",
                    "summary": "On “Slack 2-way sync”, “Fix merge” needs attention before it can merge. Open in Hamster: https://foundry.tryhamster.dev/#thread=1"
                })
            )
            .as_deref(),
            Some("“Fix merge” needs attention before it can merge.")
        );
        assert_eq!(
            status_reply_line(
                "Slack 2-way sync",
                &json!({
                    "change": "held",
                    "summary": "On \"Slack 2-way sync\", \"Fix merge\" conflicts with main. Submit it for review, and Hamster starts its thread again to merge main and resolve the conflicts."
                })
            )
            .as_deref(),
            Some("\"Fix merge\" conflicts with main. Submit it for review, and Hamster starts its thread again to merge main and resolve the conflicts.")
        );
        assert_eq!(
            status_reply_line(
                "Slack 2-way sync",
                &json!({
                    "change": "held",
                    "summary": "The change on “Slack 2-way sync” needs attention before it can merge."
                })
            )
            .as_deref(),
            Some("The change needs attention before it can merge.")
        );
        assert_eq!(
            status_reply_line(
                "Slack 2-way sync",
                &json!({
                    "change": "held",
                    "summary": "“Slack 2-way sync” conflicts with main. Submit it for review, and Hamster starts its thread again to merge main and resolve the conflicts."
                })
            )
            .as_deref(),
            Some("Conflicts with main. Submit it for review, and Hamster starts its thread again to merge main and resolve the conflicts.")
        );
        assert_eq!(
            status_reply_line(
                "A very long thread title that gets truncated in standalone notices",
                &json!({
                    "change": "held",
                    "summary": "On “A very long thread title that gets truncated in…”, “Fix merge” needs attention before it can merge."
                })
            )
            .as_deref(),
            Some("“Fix merge” needs attention before it can merge.")
        );
        // Events already mirrored by thread.activity (and title renames) do not post a second reply.
        for covered in [
            "title",
            "submitted",
            "merged",
            "completed",
            "failed",
            "stopped",
        ] {
            assert_eq!(
                status_reply_line(
                    "Slack 2-way sync",
                    &json!({
                        "change": covered,
                        "summary": "On “Slack 2-way sync”, “Fix merge” was merged."
                    })
                ),
                None,
                "thread.updated change={covered} must not duplicate thread.activity"
            );
        }
        assert_eq!(
            status_reply_key("Started work."),
            status_reply_key("Started work.")
        );
        assert_ne!(
            status_reply_key("Started work."),
            status_reply_key("Conflicts with main.")
        );

        let before = channel_parent(
            "Quiet time should say it is minutes",
            "discovery",
            "https://foundry.tryhamster.dev/#thread=3",
        );
        let after = channel_parent(
            "Quiet time should say minutes, and confirm on save",
            "discovery",
            "https://foundry.tryhamster.dev/#thread=3",
        );
        assert_eq!(
            before,
            "Quiet time should say it is minutes\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=3)"
        );
        assert_eq!(
            after,
            "Quiet time should say minutes, and confirm on save\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=3)"
        );
        assert_eq!(
            parent_write(
                Some("C9"),
                Some("1.1"),
                Some(&body_hash(&before)),
                "C9",
                &body_hash(&after),
            ),
            ParentWrite::Edit("1.1")
        );
        assert_eq!(
            parent_write(
                Some("C9"),
                Some("1.1"),
                Some(&body_hash(&after)),
                "C9",
                &body_hash(&after),
            ),
            ParentWrite::Same("1.1")
        );
        assert!(!crate::system_mcp::events::thread_list_feed::title_renamed(
            None, &after,
        ));
        assert!(crate::system_mcp::events::thread_list_feed::title_renamed(
            Some(r#"{"state":"queued"}"#),
            &after,
        ));
        let recorded = crate::system_mcp::events::thread_list_feed::with_title(
            r#"{"state":"queued"}"#,
            &before,
        );
        assert!(crate::system_mcp::events::thread_list_feed::title_renamed(
            Some(&recorded),
            &after,
        ));
        assert!(!crate::system_mcp::events::thread_list_feed::title_renamed(
            Some(&recorded),
            &before,
        ));
        assert_eq!(body_hash("Checkout"), body_hash("Checkout"));
        assert_ne!(body_hash("Checkout"), body_hash("Hidden"));
        let event = json!({"name": "thread.activity", "data": {"entryId": "e1", "threadId": "t"}});
        assert_eq!(activity_key(&event), "e1");
        let by_event = json!({
            "eventId": "evt",
            "id": "not-the-event",
            "name": "thread.activity",
            "data": {"threadId": "t", "summary": "s"}
        });
        assert_eq!(activity_key(&by_event), "evt");
        let comment = json!({
            "line": "Demo teammate commented",
            "body": " Looks good ",
            "summary": "Demo teammate commented (on a thread you follow). “Looks good”"
        });
        assert_eq!(
            transcript_line(&comment).as_deref(),
            Some("_Demo teammate commented_\n> Looks good")
        );
        assert_eq!(
            transcript_line(&json!({
                "line": "Edwin commented on the thread",
                "body": "line one\nline two"
            }))
            .as_deref(),
            Some("_Edwin commented on the thread_\n> line one\n> line two")
        );
        assert_eq!(
            transcript_line(&json!({"line": "Ann joined"})).as_deref(),
            Some("Ann joined")
        );
        assert_eq!(transcript_line(&json!({"summary": "s"})), None);
        let (images, other) = timeline_media(&json!({
            "media": [
                {"kind": "image", "caption": "The minutes field", "access": true,
                 "url": "https://studio.example/m/original", "previewUrl": "https://studio.example/m/preview"},
                {"kind": "video", "caption": "Saving it", "access": true,
                 "url": "https://studio.example/m/video"},
                {"kind": "image", "caption": "Hidden", "access": false,
                 "url": "https://studio.example/m/secret"}
            ]
        }));
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].url, "https://studio.example/m/preview");
        assert_eq!(images[0].caption, "The minutes field");
        assert_eq!(other, "\n[Saving it](https://studio.example/m/video)");
        assert!(
            timeline_media(&json!({"data": {"mediaIds": ["x"]}}))
                .0
                .is_empty()
        );
        let media_id = "11111111-1111-1111-1111-111111111111";
        let comment = json!({
            "line": "Edwin commented on the thread with an image",
            "body": "the quiet hours",
            "data": {"mediaIds": [media_id]}
        });
        assert!(timeline_media(&comment).0.is_empty());
        assert_eq!(unexpanded_media_ids(&comment), vec![media_id.to_owned()]);
        let image = super::super::media::Image {
            url: "https://studio.example/m/preview".into(),
            caption: String::new(),
        };
        assert_eq!(
            reply_text("Edwin commented on the thread with an image", &[image], ""),
            "Edwin commented on the thread with an image\n[Image](https://studio.example/m/preview)"
        );
        assert_eq!(
            reply_text(
                "Edwin commented",
                &[],
                "\n[Saving it](https://studio.example/m/video)"
            ),
            "Edwin commented\n[Saving it](https://studio.example/m/video)"
        );
    }

    #[test]
    fn a_public_channel_is_refused() {
        let public = json!({
            "is_channel": true,
            "is_private": false,
            "is_member": true,
            "is_archived": false
        });
        let private = json!({
            "is_channel": true,
            "is_private": true,
            "is_member": true,
            "is_archived": false
        });
        assert_eq!(save_refusal(&public), Some(STOP_PUBLIC));
        assert_eq!(channel_stop(&public), Some(STOP_PUBLIC));
        assert_eq!(
            STOP_PUBLIC,
            "This channel is public. Choose a private channel the app is in."
        );
        assert_eq!(
            save_refusal(&private),
            None,
            "a private channel the app is in can be saved"
        );
        assert_eq!(channel_stop(&private), None);
        let missing = json!({"is_channel": true, "is_private": true, "is_member": false});
        assert_eq!(save_refusal(&missing), Some(SAVE_NOT_IN));
        assert_eq!(channel_stop(&missing), Some(STOP_NOT_IN));
        assert_eq!(
            save_refusal_from_error("Slack refused conversations.info (not_in_channel)."),
            Some(SAVE_NOT_IN)
        );
        let archived = json!({
            "is_channel": true,
            "is_private": true,
            "is_member": true,
            "is_archived": true
        });
        assert_eq!(save_refusal(&archived), Some(SAVE_NOT_IN));
        assert_eq!(
            save_refusal_from_error("Slack refused conversations.info (is_archived)."),
            Some(SAVE_NOT_IN)
        );
        assert_eq!(
            SAVE_NOT_IN,
            "The app has to be in the channel. Invite it with /invite, then refresh."
        );
    }

    #[test]
    fn slack_thread_list_unit_edges() {
        assert_eq!(with_status("Quiet time", "discovery"), "Quiet time");
        assert_eq!(with_status("Quiet time", "closed"), "Quiet time\nClosed");
        assert_eq!(
            with_status("Quiet time", "released"),
            "Quiet time\nReleased"
        );
        assert_eq!(
            with_status("Quiet time\nClosed", "closed"),
            "Quiet time\nClosed"
        );
        assert!(!opens_parent("closed", false));
        assert!(opens_parent("closed", true));
        let mention =
            slack_safe("Ship <!channel> now <@U123> <#C123> @here @channel [docs](https://x.test)");
        assert!(!mention.contains("<!channel>"));
        assert!(!mention.contains("<@U123>"));
        assert!(!mention.contains("<#C123>"));
        assert!(!mention.contains("@here"));
        assert!(!mention.contains("@channel"));
        assert!(!mention.contains("]("));
        assert!(mention.contains("&lt;\u{200b}"));
        assert!(mention.contains(":\u{200b}//"));
        assert_eq!(slack_safe("Quiet time"), "Quiet time");
        assert_eq!(fit_slack("short", 10), "short");
        assert_eq!(fit_slack("abcdefghij", 4), "abc…");
        assert_eq!(
            posting_problem("Slack refused conversations.info (not_in_channel)."),
            Some(STOP_NOT_IN)
        );
        assert_eq!(
            posting_problem("Slack refused conversations.info (is_archived)."),
            Some(STOP_ARCHIVED)
        );
        assert_eq!(
            posting_problem("Slack refused chat.postMessage (ratelimited)."),
            None
        );
        assert_eq!(
            studio_media_line("https://studio.example/", "abc", "The minutes"),
            "\n[The minutes](https://studio.example/api/v1/media/abc)"
        );
        assert!(studio_media_line("https://studio.example", "abc", "<!channel>").contains("&lt;"));
        let public = "https://chat.example";
        assert_eq!(
            for_slack(public, "http://localhost:31765/m/abc/preview/1/sig"),
            "https://chat.example/m/abc/preview/1/sig"
        );
        assert_eq!(
            for_slack(public, "https://chat.example/api/v1/media/abc"),
            "https://chat.example/api/v1/media/abc"
        );
        assert_eq!(
            slack_member_urls(
                public,
                "\n[Image](http://127.0.0.1:31800/m/abc/original/1/sig)"
            ),
            "\n[Image](https://chat.example/m/abc/original/1/sig)"
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
    async fn slack_thread_list_postgres_retired_parent() -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_thread_list_retired", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            let resource = Uuid::new_v4();
            upsert_row(&pool, install, resource, "C9", "1.1", "h1").await?;
            assert!(matches!(
                resource_for_parent(&pool, install, "C9", "1.1").await?,
                Some(ParentPlace::Current(id)) if id == resource
            ));
            upsert_row(&pool, install, resource, "C2", "2.2", "h2").await?;
            assert!(matches!(
                resource_for_parent(&pool, install, "C2", "2.2").await?,
                Some(ParentPlace::Current(_))
            ));
            assert!(matches!(
                resource_for_parent(&pool, install, "C9", "1.1").await?,
                Some(ParentPlace::Retired(id)) if id == resource
            ));
            assert!(claim_stop_note(&pool, install, "U1").await?);
            assert!(!claim_stop_note(&pool, install, "U1").await?);
            Ok(())
        })
        .await
    }

    /// `STUDIO_SLACK_API_URL` stub. Channel ids select the audience:
    /// `CREAD` reader plus an unlinked human, `CSPLIT` reader plus a linked non-reader,
    /// `CNONE` only the linked non-reader, `CUNLINK` an unlinked human and a bot,
    /// `CPUB` a public channel.
    async fn stub_slack_audience() -> (
        String,
        Arc<std::sync::Mutex<Vec<(String, std::collections::HashMap<String, String>)>>>,
    ) {
        let calls: Arc<std::sync::Mutex<Vec<(String, std::collections::HashMap<String, String>)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let app = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let recorded = Arc::clone(&recorded);
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                if matches!(method.as_str(), "chat.postMessage" | "chat.update") {
                    let fields: std::collections::HashMap<String, String> =
                        url::form_urlencoded::parse(body.as_bytes())
                            .into_owned()
                            .collect();
                    recorded.lock().unwrap().push((method.clone(), fields));
                }
                let members: &[&str] = if body.contains("CREAD") {
                    &["UBOT", "UREADER", "USTRANGER"]
                } else if body.contains("CSPLIT") {
                    &["UBOT", "UBLOCKED", "UREADER"]
                } else if body.contains("CNONE") {
                    &["UBOT", "UBLOCKED"]
                } else if body.contains("CUNLINK") {
                    &["UBOT", "USTRANGER", "UOTHERBOT"]
                } else {
                    &[]
                };
                let response = match method.as_str() {
                    "conversations.info" => json!({
                        "ok": true,
                        "channel": {
                            "is_private": !body.contains("CPUB"),
                            "is_archived": false,
                            "is_mpim": false,
                            "is_member": true
                        }
                    }),
                    "conversations.members" => json!({"ok": true, "members": members}),
                    "users.info" => {
                        let bot = body.contains("UBOT") || body.contains("UOTHERBOT");
                        json!({"ok": true, "user": {"is_bot": bot}})
                    }
                    "chat.update" | "chat.postMessage" => {
                        json!({"ok": true, "channel": "C9", "ts": "1.1"})
                    }
                    _ => json!({"ok": true}),
                };
                Json(response)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("stub bind");
        let url = format!("http://{}", listener.local_addr().expect("stub addr"));
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("stub slack");
        });
        (url, calls)
    }

    pub(crate) async fn test_state(pool: sqlx::PgPool) -> AppState {
        AppState {
            pool: pool.clone(),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse().expect("bind"),
                database_url: "test-only".into(),
                public_origin: "http://localhost".into(),
                web_dir: "/nonexistent".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: Some("thread-list-audience".into()),
                installation: "thread-list-test".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            authz: Arc::new(crate::authz::Authorization::new(pool).await.expect("authz")),
        }
    }

    /// The private channel sees the real title + Open in Hamster link on the parent, and
    /// distinct `thread.updated` status updates land as deduplicated thread replies without
    /// duplicating `thread.activity`. A public channel still does not list.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_audience_hides() -> anyhow::Result<()> {
        let (url, calls) = stub_slack_audience().await;
        // SAFETY: ignored test owns the process; env is set before other threads read it.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
        studio_db::test_util::isolated("slack_thread_list_audience", |pool| async move {
            let (_org, install_id) = super::super::worker::tests::install(&pool).await?;
            let state = test_state(pool.clone()).await;
            let install = Install {
                id: install_id,
                provider: Provider::Slack,
                app_user_id: "UBOT".into(),
                token: "xoxb-test".into(),
                project_id: None,
                app_version: super::super::slack::MANIFEST_VERSION_ACTIONS,
            };
            let thread_link = "https://foundry.tryhamster.dev/#thread=1";
            let visible = channel_parent("Checkout", "building", thread_link);
            let visible_hash = body_hash(&visible);
            let held_event = json!({
                "eventId": "evt-1",
                "name": "thread.updated",
                "data": {
                    "change": "held",
                    "summary": format!(
                        "On “Checkout”, “Fix merge” conflicts with main. Submit it for review. Open in Hamster: {thread_link}"
                    )
                }
            });

            // Linked reader plus an unlinked human: clean parent + status reply under parent_ts.
            let readable = Uuid::new_v4();
            calls.lock().unwrap().clear();
            show_in_list(
                &state, &install, "CREAD", readable, "Checkout", "building", &visible, &held_event,
            )
            .await?;
            assert_eq!(
                row(&pool, install_id, readable)
                    .await?
                    .expect("parent posted")
                    .parent_body_hash,
                visible_hash,
                "an unlinked human does not hide the title"
            );
            {
                let posted = calls.lock().unwrap();
                assert_eq!(
                    posted.len(),
                    2,
                    "expected parent post + 1 status reply: {posted:?}"
                );
                assert_eq!(posted[0].0, "chat.postMessage");
                assert!(!posted[0].1.contains_key("thread_ts"));
                assert_eq!(
                    posted[0].1.get("markdown_text").map(String::as_str),
                    Some("Checkout\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=1)"),
                    "parent message must be Title + Open in Hamster only"
                );
                assert_eq!(posted[1].0, "chat.postMessage");
                assert_eq!(posted[1].1.get("thread_ts").map(String::as_str), Some("1.1"));
                assert_eq!(
                    posted[1].1.get("text").map(String::as_str),
                    Some("“Fix merge” conflicts with main. Submit it for review."),
                    "status reply must strip repeated title and Open in Hamster link"
                );
            }

            // Re-sending the same status update (even with a different eventId) is a no-op.
            calls.lock().unwrap().clear();
            let replay_event = json!({
                "eventId": "evt-2",
                "name": "thread.updated",
                "data": {
                    "change": "held",
                    "summary": "On “Checkout”, “Fix merge” conflicts with main. Submit it for review."
                }
            });
            show_in_list(
                &state,
                &install,
                "CREAD",
                readable,
                "Checkout",
                "building",
                &visible,
                &replay_event,
            )
            .await?;
            assert!(
                calls.lock().unwrap().is_empty(),
                "duplicate status update must not edit parent or post a second reply"
            );

            // A thread.updated event covered by thread.activity (merged) updates parent for
            // Released phase but does NOT post a duplicate status reply.
            calls.lock().unwrap().clear();
            let released = channel_parent("Checkout", "released", thread_link);
            let merged_event = json!({
                "eventId": "evt-3",
                "name": "thread.updated",
                "data": {
                    "change": "merged",
                    "summary": format!("On “Checkout”, “Fix merge” was merged. Open in Hamster: {thread_link}")
                }
            });
            show_in_list(
                &state,
                &install,
                "CREAD",
                readable,
                "Checkout",
                "released",
                &released,
                &merged_event,
            )
            .await?;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(
                    posted.len(),
                    1,
                    "merged updates parent to Released only, without duplicating thread.activity reply: {posted:?}"
                );
                assert_eq!(posted[0].0, "chat.update");
                assert_eq!(
                    posted[0].1.get("markdown_text").map(String::as_str),
                    Some("Checkout\nReleased\n[Open in Hamster](https://foundry.tryhamster.dev/#thread=1)")
                );
            }

            // Two linked members, only one can read: the real parent.
            let split = Uuid::new_v4();
            show_in_list(
                &state, &install, "CSPLIT", split, "Checkout", "building", &visible, &held_event,
            )
            .await?;
            assert_eq!(
                row(&pool, install_id, split)
                    .await?
                    .expect("split parent")
                    .parent_body_hash,
                visible_hash,
                "a linked member without read does not hide the title"
            );

            // No linked member can read: still the real parent, including a new one.
            let secret = Uuid::new_v4();
            let quiet = channel_parent("Quiet", "building", thread_link);
            show_in_list(
                &state,
                &install,
                "CNONE",
                secret,
                "Quiet",
                "building",
                &quiet,
                &held_event,
            )
            .await?;
            assert_eq!(
                row(&pool, install_id, secret)
                    .await?
                    .expect("posted with no linked reader")
                    .parent_body_hash,
                body_hash(&quiet)
            );

            // A parent previously rewritten to Hidden gets the clean Title + Open in Hamster back.
            for (ts, hidden) in [
                (
                    "9.9",
                    "Hidden. Someone in this channel cannot read this thread.",
                ),
                (
                    "9.8",
                    "Hidden. No linked member of this channel can read this thread.",
                ),
            ] {
                let restored = Uuid::new_v4();
                upsert_row(&pool, install_id, restored, "CNONE", ts, &body_hash(hidden)).await?;
                show_in_list(
                    &state,
                    &install,
                    "CNONE",
                    restored,
                    "Checkout",
                    "building",
                    &visible,
                    &held_event,
                )
                .await?;
                assert_eq!(
                    row(&pool, install_id, restored)
                        .await?
                        .expect("title back")
                        .parent_body_hash,
                    visible_hash,
                    "the next update replaces a Hidden parent"
                );
            }

            // No linked humans: still the real parent.
            let unlinked = Uuid::new_v4();
            show_in_list(
                &state,
                &install,
                "CUNLINK",
                unlinked,
                "Checkout",
                "building",
                &visible,
                &held_event,
            )
            .await?;
            assert_eq!(
                row(&pool, install_id, unlinked)
                    .await?
                    .expect("unlinked channel still lists")
                    .parent_body_hash,
                visible_hash
            );

            // A public channel still does not list.
            let public = Uuid::new_v4();
            show_in_list(
                &state, &install, "CPUB", public, "Checkout", "building", &visible, &held_event,
            )
            .await?;
            assert!(row(&pool, install_id, public).await?.is_none());
            Ok(())
        })
        .await
    }
    #[test]
    fn image_and_video_replies_emit_one_permanent_link_and_keep_preview_on_block() {
        let origin = "https://foundry.tryhamster.dev";
        let image_id = "11111111-1111-1111-1111-111111111111";
        let video_id = "22222222-2222-2222-2222-222222222222";
        let preview_url = format!("http://localhost:31765/m/{image_id}/preview/999/sig");
        let public_preview_url = format!("{origin}/m/{image_id}/preview/999/sig");
        let data = json!({
            "media": [
                {
                    "id": image_id,
                    "kind": "image",
                    "caption": "Before: held change stays held",
                    "access": true,
                    "url": format!("http://localhost:31765/m/{image_id}/original/999/sig"),
                    "previewUrl": preview_url,
                },
                {
                    "id": video_id,
                    "kind": "video",
                    "caption": "Walkthrough",
                    "access": true,
                    "url": format!("http://localhost:31765/m/{video_id}/original/999/sig"),
                }
            ]
        });

        let (mut images, other, _) = activity_media_from_payload(origin, &data);
        for image in &mut images {
            image.url = for_slack(origin, &image.url);
        }
        let other = slack_member_urls(origin, &other);
        let text = reply_text("Max added an image to the thread:", &images, &other);

        // Exactly one link for the image (permanent /api/v1/media/<id>) and one for the video.
        let image_perm = format!("{origin}/api/v1/media/{image_id}");
        let video_perm = format!("{origin}/api/v1/media/{video_id}");
        assert_eq!(text.matches(&image_perm).count(), 1);
        assert_eq!(text.matches(&video_perm).count(), 1);
        assert!(
            !text.contains("/m/"),
            "expiring /m/ URLs must not duplicate permanent links in reply text: {text}"
        );
        assert_eq!(
            text,
            format!(
                "Max added an image to the thread:\n[Before: held change stays held]({image_perm})\n[Walkthrough]({video_perm})"
            )
        );

        // Inline image block still uses the 24h /m/<id>/preview/... URL.
        let blocks = super::super::slack::transcript_image_blocks(&text, &images)
            .expect("inline image blocks");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "section");
        assert_eq!(
            blocks[0]["text"]["text"]
                .as_str()
                .unwrap_or("")
                .matches(&image_perm)
                .count(),
            1
        );
        assert!(
            !blocks[0]["text"]["text"]
                .as_str()
                .unwrap_or("")
                .contains("/m/")
        );
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["image_url"], public_preview_url);
        assert_eq!(blocks[1]["alt_text"], "Before: held change stays held");

        // Legacy/fallback image without an id still falls back to linking image.url in text.
        let fallback_img = super::super::media::Image {
            url: format!("{origin}/m/33333333-3333-3333-3333-333333333333/preview/999/sig"),
            caption: "Legacy shot".into(),
        };
        let fallback_text = reply_text("Posted", &[fallback_img.clone()], "");
        assert_eq!(
            fallback_text,
            format!("Posted\n[Legacy shot]({})", fallback_img.url)
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_aged_thread_list_connection_renews_and_stays_subscribed()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_thread_list_renew", |pool| async move {
            let state = test_state(pool.clone()).await;
            let owner = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Owner',$2)")
                .bind(owner)
                .bind(format!("{owner}@example.test"))
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Sync',$3)")
                .bind(project)
                .bind(org)
                .bind(format!("sync-{project}"))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
            let install_id = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT','token-ref',8,$3,'C9')")
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;

            ensure_list_feed(&state, install_id, owner, Some(project)).await?;
            let connection = list_connection(&pool, install_id)
                .await?
                .expect("thread_list_connection created");
            let subs = || async {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat-thread-list'",
                )
                .bind(connection)
                .fetch_one(&pool)
                .await
            };
            assert_eq!(subs().await?, 2);

            // Simulate a connection approaching its 30-day TTL (5 days left).
            sqlx::query("UPDATE agent_connections SET expires_at = now() + interval '5 days' WHERE id=$1")
                .bind(connection)
                .execute(&pool)
                .await?;
            crate::system_mcp::events::thread_list_feed::ensure(&state).await?;
            let extended: bool = sqlx::query_scalar(
                "SELECT expires_at > now() + interval '25 days' FROM agent_connections WHERE id=$1",
            )
            .bind(connection)
            .fetch_one(&pool)
            .await?;
            assert!(extended, "expiring thread_list_connection should renew");
            assert_eq!(subs().await?, 2);

            // Simulate a connection that already passed 30 days without being revoked.
            sqlx::query("UPDATE agent_connections SET expires_at = now() - interval '1 day' WHERE id=$1")
                .bind(connection)
                .execute(&pool)
                .await?;
            crate::system_mcp::events::thread_list_feed::ensure(&state).await?;
            let revived: bool = sqlx::query_scalar(
                "SELECT expires_at > now() + interval '25 days' FROM agent_connections WHERE id=$1",
            )
            .bind(connection)
            .fetch_one(&pool)
            .await?;
            assert!(revived, "aged unrevoked thread_list_connection should renew");
            assert!(crate::agent_access::home_grant(&state, connection).await.is_ok());
            assert_eq!(subs().await?, 2);

            // Turning off two-way sync revokes the connection and ensure() must not revive it.
            drop_list_feed(&state, install_id).await?;
            set_channel(&pool, install_id, None).await?;
            crate::system_mcp::events::thread_list_feed::ensure(&state).await?;
            let revoked: bool = sqlx::query_scalar(
                "SELECT revoked_at IS NOT NULL FROM agent_connections WHERE id=$1",
            )
            .bind(connection)
            .fetch_one(&pool)
            .await?;
            assert!(revoked);
            assert_eq!(subs().await?, 0);
            Ok(())
        })
        .await
    }
}
