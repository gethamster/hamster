//! Delivery notices in the chat thread that started a delivery.
//!
//! One status card follows each delivery. A question is its own message under it.
mod asked;
pub(super) mod review;
mod review_ask;

use crate::chat::status::Status;
use adam_channel_slack::card::{CardChild, CardElement, TextStyle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::{Install, Provider};
use crate::AppState;
use crate::error::AppResult;
use crate::team_work::status::CloseReason;

fn is_notice(change: &str) -> bool {
    matches!(
        change,
        "started"
            | "progress"
            | "ready"
            | "answered"
            | "approved"
            | "held"
            | "question"
            | "blocked"
            | "failed"
            | "available"
            | "submitted"
            | "completed"
            | "merged"
            | "rejected"
            | "stopped"
    )
}

/// The card's stage name, status, and fallback status line for a change.
/// Fixed words, never the event summary, which carries a raw link.
fn stage(change: &str, data: &Value) -> (&'static str, Option<Status>, &'static str) {
    match change {
        "progress" if data["sandboxQueue"] == true => {
            ("Queued", Some(Status::Queued), "waiting for a sandbox.")
        }
        "started" | "progress" => ("Working", Some(Status::InProgress), "work is in progress."),
        "ready" => (
            "Waiting",
            Some(Status::Waiting),
            "it waits for a reply in this thread.",
        ),
        "question" => (
            "Question",
            Some(Status::Waiting),
            "the delivery has a question for you. Reply in this thread to answer it.",
        ),
        "answered" => (
            "Working",
            Some(Status::InProgress),
            "the question has an answer.",
        ),
        "blocked" => (
            "Blocked",
            Some(Status::Attention),
            "the delivery is blocked and needs a retry.",
        ),
        "completed" => ("Done", Some(Status::Done), "the work is finished."),
        "stopped" => ("Stopped", Some(Status::Ended), "the delivery was stopped."),
        "closed" => match data["closedAs"].as_str().map(CloseReason::parse) {
            Some(CloseReason::Finished) => (
                CloseReason::Finished.label(),
                Some(Status::Done),
                "the thread is finished.",
            ),
            reason => (
                reason.map_or("Closed", CloseReason::label),
                Some(Status::Ended),
                "the thread is closed.",
            ),
        },
        "reopened" => ("Reopened", None, "the thread was reopened."),
        "available" => (
            "Change ready",
            Some(Status::Waiting),
            "a change is ready. Submit it for review.",
        ),
        "submitted" => (
            "In review",
            Some(Status::Waiting),
            "a change is ready for review.",
        ),
        "approved" => ("Approved", Some(Status::Done), "the change is approved."),
        "rejected" => ("Rejected", Some(Status::Ended), "the change was rejected."),
        "merged" => ("Merged", Some(Status::Done), "the change is merged."),
        "held" if data["sourceChange"]["heldReason"] == "conflict" => (
            "Held",
            Some(Status::Attention),
            "the change conflicts with its base branch.",
        ),
        "held" => (
            "Held",
            Some(Status::Attention),
            "the change is held until its branch is up to date.",
        ),
        _ => ("Failed", Some(Status::Attention), "the delivery failed."),
    }
}

/// Collapses whitespace/newlines and strips raw `http(s)://` URLs from live progress text.
fn sanitize_progress(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|token| {
            let lower = token.to_ascii_lowercase();
            !lower.contains("http://") && !lower.contains("https://")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn words(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// The heading: the change's own title, else the thread's (decision a3558439).
fn heading(data: &Value) -> &str {
    words(&data["sourceChange"]["title"])
        .or_else(|| words(&data["title"]))
        .unwrap_or("A delivery")
}

/// The plain text a notification and a client without cards show: what happened, no link.
pub(crate) fn fallback(change: &str, data: &Value, muted: bool) -> String {
    let line = match stage(change, data).2 {
        _ if change == "progress" && data["sandboxQueue"] == true => {
            words(&data["progress"]).unwrap_or("waiting for a sandbox.")
        }
        // A reply typed under a mute is dropped, so it isn't asked for.
        _ if muted && change == "question" => "the delivery has a question for you.",
        line => line,
    };
    cut(&format!("{}: {line}", heading(data)), 300)
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars().take(max - 1).collect::<String>() + "…"
}

/// The live card's memory, kept per origin thread: where the card is, the stages it showed, when
/// it was last edited, and the notices already handled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CardState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
    /// The questions offered on this specific message, cleared on the next stage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<review::Version>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lifecycle: Option<review::LifecycleState>,
    /// The open question's own message, closed when work moves on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<asked::Asked>,
    /// (stage, unix seconds), oldest first.
    #[serde(default)]
    pub timeline: Vec<(String, i64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<i64>,
    /// Recent notice keys: one event seen by several subscriptions is handled once.
    #[serde(default)]
    pub seen: Vec<String>,
    /// The key of the card shown at the link (`show_now`), until another notice follows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linked: Option<String>,
}

/// Notice keys kept; more than the changes one sweep can report for a delivery.
const SEEN: usize = 16;
/// Stages the context line keeps: the first and the latest ones.
const TIMELINE: usize = 6;
/// A recurring edit (progress) closer than this to the last edit is skipped.
pub(crate) const EDIT_GAP_SECONDS: i64 = 5;

impl CardState {
    /// Whether `key` was already handled.
    pub fn seen(&self, key: &str) -> bool {
        self.seen.iter().any(|seen| seen == key)
    }

    /// Records `key` for `change` at `now`. A progress key is forgotten when another change
    /// arrives, so work that resumes after a question shows as working again.
    pub fn record(&mut self, change: &str, key: &str, data: &Value, now: i64) {
        self.questions.clear();
        // An event read before the link can arrive after the link's card. It is shown, so the
        // later event that says what that card said is news again.
        if let Some(linked) = self.linked.take_if(|linked| linked.as_str() != key) {
            self.seen.retain(|seen| *seen != linked);
        }
        if change == "question" {
            // A later question can return to the same working status.
            self.seen.retain(|seen| !seen.starts_with("answered:"));
            self.questions.extend(
                data["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|q| q["id"].as_str()?.parse::<Uuid>().ok()),
            );
        }
        if change != "progress" || data["sandboxQueue"] == true {
            self.seen.retain(|seen| !seen.starts_with("progress:"));
        }
        self.seen.push(key.to_owned());
        let drop = self.seen.len().saturating_sub(SEEN);
        self.seen.drain(..drop);
        let (name, _, _) = stage(change, data);
        if self.timeline.last().map(|(last, _)| last.as_str()) != Some(name) {
            self.timeline.push((name.to_owned(), now));
            // Keep the first stage and the latest ones; never two of the same side by side.
            while self.timeline.len() > TIMELINE
                || self.timeline.len() > 1 && self.timeline[0].0 == self.timeline[1].0
            {
                self.timeline.remove(1);
            }
        }
    }

    /// Whether a recurring edit is too soon after the last one to send.
    pub fn throttled(&self, change: &str, now: i64) -> bool {
        change == "progress"
            && self.ts.is_some()
            && self
                .edited
                .is_some_and(|edited| now - edited < EDIT_GAP_SECONDS)
    }
}

fn first_question(data: &Value) -> Option<&str> {
    data["questions"]
        .as_array()
        .and_then(|questions| questions.first())
        .and_then(|question| words(&question["question"]))
}

/// Ask for a reply without repeating the status, title or link in the conversation.
pub(super) fn question_prompt(provider: Provider, data: &Value) -> CardElement {
    let mut children = Vec::new();
    if let Some(question) = first_question(data) {
        let plain = super::slack::markdown::strip_quote_indents(&cut(question, 1000));
        let origin = words(&data["studioUrl"]).and_then(Provider::studio_origin);
        children.push(CardChild::Text {
            content: provider.escape_keeping_studio_links(&plain, origin.as_deref()),
            style: TextStyle::Plain,
        });
    }
    children.push(CardChild::Text {
        content: "Reply in this thread to answer.".to_owned(),
        style: TextStyle::Plain,
    });
    CardElement {
        title: None,
        subtitle: None,
        children,
    }
}

#[cfg(test)]
pub(crate) fn card(
    provider: Provider,
    change: &str,
    data: &Value,
    state: &CardState,
    starter: Option<&str>,
    is_dm: bool,
) -> CardElement {
    card_with_sync(provider, change, data, state, starter, is_dm, None)
}

pub(crate) fn card_with_sync(
    provider: Provider,
    change: &str,
    data: &Value,
    state: &CardState,
    starter: Option<&str>,
    is_dm: bool,
    sync_link: Option<&super::thread_list::SyncThreadLink>,
) -> CardElement {
    let (stage_name, status, line) = stage(change, data);
    let label = format!("*{stage_name}*");
    let stage_label = match status {
        Some(status) => status.label(&label),
        None => label,
    };
    let status_line = match change {
        "started" | "progress" => {
            let progress = words(&data["progress"])
                .map(sanitize_progress)
                .filter(|cleaned| !cleaned.is_empty());
            match progress {
                Some(cleaned) => {
                    let limit = if data["sandboxQueue"] == true {
                        320
                    } else {
                        180
                    };
                    format!("{stage_label} — {}", provider.escape(&cut(&cleaned, limit)))
                }
                None if change == "started" => {
                    format!("{stage_label} — Starting delivery…")
                }
                None => stage_label,
            }
        }
        "submitted" => stage_label,
        // Who stopped it, and why when they said: "Stopped by Max, taking over locally."
        "stopped" if words(&data["stoppedBy"]).is_some() => {
            let reason = words(&data["stoppedReason"])
                .map(|reason| format!(", {}", provider.escape(&cut(&lowered(reason), 120))))
                .unwrap_or_default();
            format!(
                "{stage_label} — Stopped by {}{reason}.",
                provider.mention(words(&data["stoppedBy"]).unwrap_or_default())
            )
        }
        "question" => format!("{stage_label} — {}", asked::waiting_line()),
        // It waits on the person who started it, who answers by replying here.
        "ready" if starter.is_some() && !is_dm => format!(
            "{stage_label} — Waiting for a reply from {} in this thread.",
            provider.mention(starter.unwrap_or_default())
        ),
        _ => format!("{stage_label} — {}", capitalized(line)),
    };
    let mut children = vec![CardChild::Text {
        content: format!(
            "*{}*\n{status_line}",
            provider.escape(&cut(heading(data), 200))
        ),
        style: TextStyle::Plain,
    }];
    if let Some(url) = words(&data["sourceChange"]["studioUrl"]) {
        children.push(CardChild::Link {
            url: url.into(),
            label: "Full change".into(),
        });
    } else if matches!(change, "blocked" | "failed" | "held" | "question")
        && let Some(url) = words(&data["studioUrl"])
    {
        children.push(CardChild::Link {
            url: url.into(),
            label: "View thread".into(),
        });
    }
    let footer = footer(
        provider, change, stage_name, data, state, starter, is_dm, sync_link,
    );
    if !footer.is_empty() {
        children.push(CardChild::Text {
            content: footer,
            style: TextStyle::Muted,
        });
    }
    CardElement {
        title: None,
        subtitle: None,
        children,
    }
}

/// A reason that follows a comma: "Taking over locally." reads "taking over locally". An
/// acronym ("CI is red") keeps its capital; a name that starts the reason does not.
fn lowered(reason: &str) -> String {
    let reason = reason.trim().trim_end_matches('.');
    let mut chars = reason.chars();
    match (chars.next(), chars.next()) {
        (Some(first), Some(second)) if first.is_uppercase() && second.is_lowercase() => {
            first.to_lowercase().chain(reason.chars().skip(1)).collect()
        }
        _ => reason.to_owned(),
    }
}

fn capitalized(line: &str) -> String {
    let mut chars = line.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Single muted context footer combining non-redundant metadata (short commit SHA, repository or
/// parent thread title, `Started by` in shared channels), compact stage timeline, and optional
/// 2-way synced Slack thread + Studio links.
#[allow(clippy::too_many_arguments)]
fn footer(
    provider: Provider,
    change: &str,
    stage_name: &str,
    data: &Value,
    state: &CardState,
    starter: Option<&str>,
    is_dm: bool,
    sync_link: Option<&super::thread_list::SyncThreadLink>,
) -> String {
    let source_change = &data["sourceChange"];
    let mut parts = Vec::new();
    let sha = if change == "merged" || data["change"] == "merged" {
        words(&source_change["mergeSha"]).or_else(|| words(&source_change["headSha"]))
    } else {
        words(&source_change["headSha"])
    };
    if let Some(sha) = sha {
        parts.push(provider.escape(&sha.chars().take(7).collect::<String>()));
    }
    if let Some(repository) = words(&data["repository"]) {
        parts.push(provider.escape(&cut(repository, 100)));
    } else if let (Some(_), Some(thread)) = (words(&source_change["title"]), words(&data["title"]))
        && thread != heading(data)
    {
        parts.push(provider.escape(&cut(thread, 150)));
    }
    let single_same_stage = state.timeline.len() == 1 && state.timeline[0].0 == stage_name;
    let shared_starter = (!is_dm).then_some(starter).flatten();
    if single_same_stage {
        let at = state.timeline[0].1;
        if let Some(user) = shared_starter {
            parts.push(format!("Started by {}", provider.mention(user)));
            parts.push(provider.time(at));
        } else {
            parts.push(format!("Started {}", provider.time(at)));
        }
    } else {
        if let Some(user) = shared_starter {
            parts.push(format!("Started by {}", provider.mention(user)));
        }
        for (name, at) in &state.timeline {
            parts.push(format!("{name} {}", provider.time(*at)));
        }
    }
    if let Some(sync) = sync_link {
        if !sync.permalink.trim().is_empty() {
            parts.push(format!("<{}|Follow in Slack>", sync.permalink));
        }
        if !sync.studio_url.trim().is_empty() {
            parts.push(format!(
                "<{}|Open in {}>",
                sync.studio_url,
                studio_core::PRODUCT_NAME
            ));
        }
    }
    parts.join(" · ")
}

/// Completion and submission can arrive in either order. When completion already
/// carries the pending change, use its review key and never overwrite it with Done.
fn notice_change(data: &Value) -> &str {
    let change = data["change"].as_str().unwrap_or("");
    if matches!(change, "completed" | "progress")
        && data["sourceChange"]["state"] == "pending"
        && words(&data["sourceChange"]["headSha"]).is_some()
    {
        return "submitted";
    }
    change
}

/// Where a completed delivery stands by its stored pull request links: `submitted` while one is
/// open, else `merged`, else `completed`; and when that last moved. `None` without a completed
/// delivery or a link. The links say this for every reader; only an admin's event carries the
/// pull request itself.
async fn linked_stage(
    pool: &sqlx::PgPool,
    thread: Uuid,
) -> AppResult<Option<(String, chrono::DateTime<chrono::Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT CASE WHEN bool_or(x.merged_at IS NULL AND x.closed_at IS NULL) THEN 'submitted' \
           WHEN bool_or(x.merged_at IS NOT NULL) THEN 'merged' ELSE 'completed' END, max(x.updated_at) \
         FROM thread_external_changes x JOIN team_work w ON w.thread_id=x.thread_id AND w.state='completed' \
         WHERE x.thread_id=$1 HAVING count(*)>0",
    )
    .bind(thread)
    .fetch_optional(pool)
    .await?)
}

/// Moves the cards of a completed delivery to where its stored pull request links stand, when no
/// `thread.updated` says it to their reader. It shows the thread's title only, never the pull
/// request: whoever this event was read for may see more than the conversation may.
pub(super) async fn settle(state: &AppState, delivery: Uuid) -> AppResult<()> {
    let Some((change, at)) = linked_stage(&state.pool, delivery).await? else {
        return Ok(());
    };
    let title: Option<String> =
        sqlx::query_scalar("SELECT title FROM workspace_threads WHERE id=$1")
            .bind(delivery)
            .fetch_optional(&state.pool)
            .await?;
    let data = serde_json::json!({"threadId": delivery, "title": title, "change": change});
    // Only a card that already shows another end of the same work moves: never a closed or
    // reopened one, and never one that already says this, with more detail.
    let now = stage(&change, &data).0;
    let from: Vec<&str> = ["Done", "In review", "Merged"]
        .into_iter()
        .filter(|name| *name != now)
        .collect();
    let key = format!("{change}:settled:{}", at.timestamp_micros());
    show_in_origins(state, delivery, &change, &key, &data, Onto::After(&from)).await
}

/// Shows where `delivery` stands now, as `connection` reads it, in a chat thread that has no card
/// for it yet: what happened before the link reached no card, and no event brings it again. An
/// event that arrives meanwhile is newer than this reading, and its card stays.
pub(super) async fn show_now(
    state: &AppState,
    connection: Uuid,
    project: Uuid,
    delivery: Uuid,
) -> AppResult<()> {
    match crate::system_mcp::events::thread_now(state, connection, project, delivery).await? {
        Some(data) => show_update(state, &data, Onto::NoCard).await,
        None => Ok(()),
    }
}

// Ordinary progress edits share a key for a whole stage. A changed queue
// explanation must reach the same card, even just after a generic wait.
fn notice_key(change: &str, data: &Value) -> String {
    if change == "progress" && data["sandboxQueue"] == true {
        let message = data["progress"].as_str().unwrap_or_default();
        return format!("progress:queue:{}", super::link::digest(message));
    }
    super::worker::bridge_key(change, data)
}

/// Show a thread update once per origin, even when several subscriptions report it.
pub async fn deliver(state: &AppState, body: &str) -> AppResult<()> {
    let event: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if event["name"] != "thread.updated" {
        return Ok(());
    }
    show_update(state, &event["data"], Onto::Any).await
}

async fn show_update(state: &AppState, data: &Value, onto: Onto<'_>) -> AppResult<()> {
    let change = notice_change(data);
    if !is_notice(change) {
        return Ok(());
    }
    let Some(delivery) = data["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(());
    };
    let mut change = change.to_owned();
    let mut data = data.clone();
    if matches!(change.as_str(), "completed" | "merged")
        && let Some((linked, _)) = linked_stage(&state.pool, delivery).await?
        && linked != change
        && linked != "completed"
    {
        // The event did not say this about its own change, so the card names no pull request.
        data["sourceChange"] = Value::Null;
        change = linked;
    }
    let key = notice_key(&change, &data);
    show_in_origins(state, delivery, &change, &key, &data, onto).await
}

/// The chat threads of a delivery that a notice is for.
#[derive(Clone, Copy)]
enum Onto<'a> {
    Any,
    /// Those whose card's latest stage is one of these.
    After(&'a [&'a str]),
    /// Those that have no card yet.
    NoCard,
}

/// Shows one notice in each conversation that started `delivery` and that it is for.
async fn show_in_origins(
    state: &AppState,
    delivery: Uuid,
    change: &str,
    key: &str,
    data: &Value,
    onto: Onto<'_>,
) -> AppResult<()> {
    for mut origin in origins(&state.pool, delivery, key, onto).await? {
        let Some(install) = super::install(state, origin.install).await? else {
            continue;
        };
        if change == "question" {
            origin.muted = muted(&state.pool, &origin).await;
            // A name that cannot be read never holds the question back: it is asked unnamed.
            origin.respondents = respondents(&state.pool, origin.install, data)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, %delivery, "question posted without naming who it waits on");
                    Vec::new()
                });
        }
        if matches!(change, "submitted" | "held") {
            match review::load(state, &install, &origin, delivery, data).await {
                Ok(review) => origin.review = review,
                Err(error) => {
                    tracing::warn!(%error, %delivery, "delivery review limited to its link")
                }
            }
        } else if review::has_controls(change) {
            match review::load_controls(state, &install, &origin, delivery, change, data).await {
                Ok(controls) => origin.controls = controls,
                Err(error) => {
                    tracing::warn!(%error, %delivery, "delivery lifecycle controls skipped")
                }
            }
        }
        if !origin.external {
            match super::thread_list::ensure_sync_link(
                state,
                &install,
                delivery,
                Some(&origin.conversation),
                origin.external,
            )
            .await
            {
                Ok(sync_link) => origin.sync_link = sync_link,
                Err(error) => {
                    tracing::warn!(%error, %delivery, "delivery notice sync thread link skipped")
                }
            }
        }
        let stopped;
        let data = if change == "stopped" {
            stopped = with_stopper(&state.pool, origin.install, delivery, data)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, %delivery, "stopped card does not name who stopped it");
                    data.clone()
                });
            &stopped
        } else {
            data
        };
        let now = chrono::Utc::now().timestamp();
        if !handle(&state.pool, &install, &origin, change, key, data, now).await? {
            continue;
        }
        if change == "question"
            && let Some(id) = data["questions"]
                .as_array()
                .and_then(|questions| questions.first())
                .and_then(|question| question["id"].as_str())
                .and_then(|id| Uuid::parse_str(id).ok())
        {
            sqlx::query(
                "UPDATE intelligence_channel_threads SET open_question=$3 WHERE connection_id=$1 AND thread_key=$2",
            )
            .bind(origin.install)
            .bind(&origin.key)
            .bind(id)
            .execute(&state.pool)
            .await?;
        }
    }
    Ok(())
}

/// Shows and records one notice for one origin. `false` when it was already handled.
///
/// One notice at a time posts a chat thread's first card, across every Studio: another that
/// arrives while Slack still answers waits, then finds that card and edits it. The lock holds no
/// pooled connection ([`crate::db_lock::Exclusive`]), and a holder that dies lets it go.
async fn handle(
    pool: &sqlx::PgPool,
    install: &Install,
    origin: &Origin,
    change: &str,
    key: &str,
    data: &Value,
    now: i64,
) -> AppResult<bool> {
    let carded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM intelligence_channel_threads WHERE connection_id=$1 AND thread_key=$2 AND resource_id=$3 AND notice_card->>'ts' IS NOT NULL)",
    )
    .bind(origin.install)
    .bind(&origin.key)
    .bind(origin.delivery)
    .fetch_one(pool)
    .await?;
    if carded {
        return claim_and_show(pool, install, origin, change, key, data, now).await;
    }
    let lock = crate::db_lock::Exclusive::take(
        pool,
        &format!("studio.delivery-card:{}:{}", origin.install, origin.key),
        super::thread_list::CARD_LOCK_WAIT,
    )
    .await?;
    let shown = claim_and_show(pool, install, origin, change, key, data, now).await;
    if let Err(error) = lock.release().await {
        tracing::warn!(%error, "delivery card lock ended with its connection");
    }
    shown
}

async fn claim_and_show(
    pool: &sqlx::PgPool,
    install: &Install,
    origin: &Origin,
    change: &str,
    key: &str,
    data: &Value,
    now: i64,
) -> AppResult<bool> {
    let Some((before, mut card)) = claim(pool, origin, change, key, data, now).await? else {
        return Ok(false);
    };
    if let Err(error) = show(install, origin, change, data, &mut card, now).await {
        // Release the event for retry, retaining a new message if only its prompt failed.
        let (mut previous, last) = before;
        previous.ts = card.ts;
        save(pool, origin, &previous, last.as_deref()).await?;
        return Err(error);
    }
    save(pool, origin, &card, Some(key)).await?;
    Ok(true)
}

/// The chat threads that started `delivery`, with the chat user who started each.
async fn origins(
    pool: &sqlx::PgPool,
    delivery: Uuid,
    key: &str,
    onto: Onto<'_>,
) -> AppResult<Vec<Origin>> {
    let first = matches!(onto, Onto::NoCard);
    let after = match onto {
        Onto::After(stages) => Some(stages),
        Onto::Any | Onto::NoCard => None,
    };
    let rows = sqlx::query(
        "SELECT t.connection_id, t.thread_key, t.origin_channel, t.origin_thread, t.external, (SELECT l.external_user_id FROM chat_links l WHERE l.install_id=t.connection_id AND l.actor_id=t.initiating_actor_id AND l.revoked_at IS NULL ORDER BY l.created_at DESC LIMIT 1) AS starter FROM intelligence_channel_threads t WHERE t.resource_id=$1 AND t.origin_channel IS NOT NULL AND t.origin_thread IS NOT NULL AND NOT coalesce((t.notice_card->'seen') ? $2,false) AND ($3::text[] IS NULL OR t.notice_card->'timeline'->-1->>0 = ANY($3)) AND NOT ($4 AND t.notice_card->>'ts' IS NOT NULL)",
    )
    .bind(delivery)
    .bind(key)
    .bind(after)
    .bind(first)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Origin {
            delivery,
            first,
            install: row.get("connection_id"),
            key: row.get("thread_key"),
            conversation: row.get("origin_channel"),
            thread: row.get("origin_thread"),
            external: row.get("external"),
            starter: row.get("starter"),
            respondents: Vec::new(),
            muted: false,
            review: None,
            controls: None,
            sync_link: None,
        })
        .collect())
}

/// Whether a mute covers this thread, or may: one that can't be read counts as a mute, so the
/// question still goes out but asks for no typed reply.
async fn muted(pool: &sqlx::PgPool, origin: &Origin) -> bool {
    super::channels::muted(pool, origin.install, &origin.conversation, &origin.thread)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "question posted without knowing whether its thread is muted");
            true
        })
}

/// One chat thread that started a delivery.
struct Origin {
    /// The delivery this chat thread follows. A thread that follows a newer one by now is not it.
    delivery: Uuid,
    /// The notice may only be the thread's first card.
    first: bool,
    install: Uuid,
    key: String,
    conversation: String,
    thread: String,
    external: bool,
    starter: Option<String>,
    /// The chat users the delivery's questions wait on, for the members who linked this app:
    /// the question names them, so it reaches them in the conversation it is asked in.
    respondents: Vec<String>,
    /// The channel or thread is muted, or its mute can't be read: a reply typed there could be
    /// dropped and never answer.
    muted: bool,
    review: Option<review::Review>,
    controls: Option<review::Controls>,
    sync_link: Option<super::thread_list::SyncThreadLink>,
}

/// Records `key` as handled for this origin, under a row lock. `None` when it was handled
/// already, when it is a recurring edit too soon after the last, when it may only be the first
/// card and there is one, or when the thread follows another delivery by now. Otherwise the state
/// before (to release the claim) and after.
async fn claim(
    pool: &sqlx::PgPool,
    origin: &Origin,
    change: &str,
    key: &str,
    data: &Value,
    now: i64,
) -> AppResult<Option<((CardState, Option<String>), CardState)>> {
    let mut tx = pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT notice_card, last_notice FROM intelligence_channel_threads WHERE connection_id=$1 AND thread_key=$2 AND resource_id=$3 FOR UPDATE",
    )
    .bind(origin.install)
    .bind(&origin.key)
    .bind(origin.delivery)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let card: CardState = row
        .get::<Option<Value>, _>("notice_card")
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    let last: Option<String> = row.get("last_notice");
    if card.seen(key)
        || (origin.first && card.ts.is_some())
        || last.as_deref() == Some(key)
        || (data["sandboxQueue"] != true && card.throttled(change, now))
    {
        return Ok(None);
    }
    let mut next = card.clone();
    next.record(change, key, data, now);
    if origin.first {
        next.linked = Some(key.to_owned());
    }
    write(&mut *tx, origin, &next, Some(key)).await?;
    tx.commit().await?;
    Ok(Some(((card, last), next)))
}

async fn save(
    pool: &sqlx::PgPool,
    origin: &Origin,
    card: &CardState,
    last: Option<&str>,
) -> AppResult<()> {
    write(pool, origin, card, last).await
}

async fn write<'e>(
    db: impl sqlx::PgExecutor<'e>,
    origin: &Origin,
    card: &CardState,
    last: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE intelligence_channel_threads SET notice_card=$3, last_notice=$4 WHERE connection_id=$1 AND thread_key=$2 AND resource_id=$5",
    )
    .bind(origin.install)
    .bind(&origin.key)
    .bind(serde_json::to_value(card).unwrap_or(Value::Null))
    .bind(last)
    .bind(origin.delivery)
    .execute(db)
    .await?;
    Ok(())
}

/// `data` with the linked chat user who stopped the delivery, and the reason they gave.
async fn with_stopper(
    pool: &sqlx::PgPool,
    install: Uuid,
    thread: Uuid,
    data: &Value,
) -> AppResult<Value> {
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT (SELECT l.external_user_id FROM chat_links l WHERE l.install_id=$2 AND l.actor_id=e.actor_id \
           AND l.revoked_at IS NULL ORDER BY l.created_at DESC LIMIT 1), e.data->>'reason' \
         FROM thread_activity e WHERE e.thread_id=$1 AND e.kind='outcome' AND e.data->>'state'='stopped' \
         ORDER BY e.created_at DESC LIMIT 1",
    )
    .bind(thread)
    .bind(install)
    .fetch_optional(pool)
    .await?;
    let mut data = data.clone();
    if let Some((Some(user), reason)) = row {
        data["stoppedBy"] = Value::String(user);
        if let Some(reason) = reason {
            data["stoppedReason"] = Value::String(reason);
        }
    }
    Ok(data)
}

/// The linked chat users of the members the delivery's questions wait on, in question order.
async fn respondents(pool: &sqlx::PgPool, install: Uuid, data: &Value) -> AppResult<Vec<String>> {
    let mut members: Vec<Uuid> = Vec::new();
    for member in data["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| q["respondentId"].as_str()?.parse::<Uuid>().ok())
    {
        if !members.contains(&member) {
            members.push(member);
        }
    }
    if members.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(
        "SELECT u.external_user_id FROM unnest($2::uuid[]) WITH ORDINALITY AS m(actor_id, n) \
         CROSS JOIN LATERAL (SELECT external_user_id FROM chat_links l WHERE l.install_id=$1 \
           AND l.actor_id=m.actor_id AND l.revoked_at IS NULL ORDER BY l.created_at DESC LIMIT 1) u \
         ORDER BY m.n",
    )
    .bind(install)
    .bind(&members)
    .fetch_all(pool)
    .await?)
}

fn mentions(provider: Provider, respondents: &[String]) -> String {
    respondents
        .iter()
        .map(|user| provider.mention(user))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Names the members a question waits on at the start of its message, so a new post reaches
/// them. The first child is the card's mrkdwn section (its title and status), where a mention
/// renders as the person's name, as the footer's "Started by" does.
fn address(provider: Provider, respondents: &[String], card: &mut CardElement) {
    if !respondents.is_empty()
        && let Some(CardChild::Text { content, .. }) = card.children.first_mut()
    {
        *content = format!("{} {content}", mentions(provider, respondents));
    }
}

/// An edit failure must never cause a second status post. Only replace a card Slack
/// reports as gone or no longer editable.
async fn show(
    install: &Install,
    origin: &Origin,
    change: &str,
    data: &Value,
    card: &mut CardState,
    now: i64,
) -> AppResult<()> {
    let provider = install.provider;
    let mut live = self::card_with_sync(
        provider,
        change,
        data,
        card,
        origin.starter.as_deref(),
        provider.private_conversation(&origin.conversation),
        origin.sync_link.as_ref(),
    );
    if change == "question" {
        asked::waiting_on(provider, &origin.respondents, &mut live);
    }
    // A review that waits on the starter is asked in its own message; the card only says so.
    let reviewer = origin
        .review
        .as_ref()
        .filter(|review| change == "submitted" && review.notify)
        .zip(origin.starter.as_deref());
    if let Some((_, user)) = reviewer
        && let Some(CardChild::Text { content, .. }) = live.children.first_mut()
    {
        content.push_str(" — ");
        content.push_str(&review_ask::waiting_line(provider, user));
    }
    let text = fallback(change, data, origin.muted);
    card.review = origin.review.as_ref().map(|review| {
        if reviewer.is_none() {
            review.render(&mut live, install);
        }
        review.version.clone()
    });
    card.lifecycle = origin.controls.as_ref().map(|controls| {
        controls.render(&mut live, install);
        controls.state.clone()
    });
    let verdict = origin
        .review
        .as_ref()
        .filter(|_| reviewer.is_none())
        .and_then(|review| review.verdict.as_ref());
    let text = verdict.map_or(text.as_str(), |status| status.text.as_str());
    let blocks = || {
        let mut blocks = super::slack::card_blocks(&live, install.app_version);
        if let Some(status) = verdict {
            // Keep the pinned review controls and delivery history on the original message.
            let at = blocks
                .iter()
                .position(|block| block["type"] == "actions")
                .unwrap_or(blocks.len());
            blocks.splice(at..at, status.blocks.iter().cloned());
        }
        blocks
    };
    let edited = match card.ts.as_deref() {
        Some(ts) => {
            provider
                .update_card(install, &origin.conversation, ts, blocks(), text)
                .await?
        }
        None => false,
    };
    if !edited {
        let ts = provider
            .post_card(
                install,
                &origin.conversation,
                Some(&origin.thread),
                blocks(),
                text,
            )
            .await?;
        card.ts = Some(ts);
    }
    card.edited = Some(now);
    // Whatever comes next, a new question included, the last question's buttons go. A review
    // stays open until the review itself ends.
    if let Some(previous) = card
        .asked
        .take_if(|asked| !asked.review || change == "question" || review_ask::ends_review(change))
        && let Err(error) = provider
            .update_card(
                install,
                &origin.conversation,
                &previous.ts,
                super::slack::card_blocks(&asked::closed(&previous, change), install.app_version),
                text,
            )
            .await
    {
        tracing::warn!(%error, "could not close the earlier delivery question");
    }
    if change == "question" {
        let respondents = &origin.respondents;
        let notification = asked::notification(provider, data, respondents);
        match asked::message(install, data, respondents, origin.muted) {
            Some((message, closed)) => {
                // A new message alerts the people it names; an edit would be silent.
                let ts = provider
                    .post_card(
                        install,
                        &origin.conversation,
                        Some(&origin.thread),
                        super::slack::card_blocks(&message, install.app_version),
                        &notification,
                    )
                    .await?;
                card.asked = Some(asked::Asked {
                    ts,
                    text: closed,
                    review: false,
                });
            }
            None => {
                let mut prompt = question_prompt(provider, data);
                if origin.muted {
                    // No request for a reply, which could be dropped.
                    prompt.children.pop();
                    if prompt.children.is_empty() {
                        prompt.children.push(CardChild::Text {
                            content: asked::notification(provider, data, &[]),
                            style: TextStyle::Plain,
                        });
                    }
                }
                address(provider, respondents, &mut prompt);
                provider
                    .post_card(
                        install,
                        &origin.conversation,
                        Some(&origin.thread),
                        super::slack::card_blocks(&prompt, install.app_version),
                        &notification,
                    )
                    .await?;
            }
        }
    }
    if let Some((review, user)) = reviewer {
        // A new message alerts the person it names; the card's edit is silent.
        let (message, title) = review_ask::message(install, review, user);
        let ts = provider
            .post_card(
                install,
                &origin.conversation,
                Some(&origin.thread),
                super::slack::card_blocks(&message, install.app_version),
                &review_ask::notification(provider, review, user),
            )
            .await?;
        card.asked = Some(asked::Asked {
            ts,
            text: title,
            review: true,
        });
    }
    Ok(())
}

/// Refreshes an existing live delivery card in place after a Slack lifecycle button click.
async fn refresh_from_action(
    pool: &sqlx::PgPool,
    install: &Install,
    origin: &Origin,
    change: &str,
    key: &str,
    data: &Value,
    card: &mut CardState,
    now: i64,
) -> AppResult<()> {
    // A press is newer than any reading: what the link's card said stays handled.
    card.linked = None;
    card.record(change, key, data, now);
    show(install, origin, change, data, card, now).await?;
    save(pool, origin, card, Some(key)).await
}

#[cfg(test)]
mod tests;
