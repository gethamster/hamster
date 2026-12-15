//! Delivery notices in the chat thread that started a delivery.
//!
//! Each delivery has one live status card in that thread, posted at its first notice and edited
//! in place as the delivery moves. An edit notifies nobody, so an event that needs a person or
//! closes the loop is also posted as its own short card. The card is a fixed template in adam's
//! card vocabulary; a provider supplies only its conventions (escaping, mentions, times) and the
//! rendering (decision f02c7a99).
use adam_channel_slack::card::{
    ActionsChild, ButtonStyle, CardChild, CardElement, LinkButtonElement, TextStyle,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::{Install, Provider};
use crate::AppState;
use crate::error::AppResult;

/// What one `thread.updated` change does in the chat thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// Only the live card changes.
    Edit,
    /// The live card changes, and a short card is posted that notifies the thread.
    Post,
}

/// The route of a change, or `None` when it is not a notice at all.
pub(crate) fn route(change: &str) -> Option<Route> {
    match change {
        "started" | "progress" | "ready" | "answered" | "approved" | "held" => Some(Route::Edit),
        "question" | "blocked" | "failed" | "available" | "submitted" | "completed" | "merged"
        | "stopped" => Some(Route::Post),
        _ => None,
    }
}

/// The card's stage name, tone-matched status dot, and fallback status line for a change.
/// Fixed words, never the event summary, which carries a raw link.
/// Tone dots: ⚪ active/ended, 🔵 waiting/question/review, 🟠 held/blocked/failed, 🟢 done/merged.
fn stage(change: &str, data: &Value) -> (&'static str, &'static str, &'static str) {
    match change {
        "started" | "progress" => ("Working", "⚪", "work is in progress."),
        "ready" => ("Waiting", "🔵", "it waits for your next message."),
        "question" => (
            "Question",
            "🔵",
            "the delivery has a question for you. Reply in this thread to answer it.",
        ),
        "answered" => ("Working", "⚪", "the question has an answer."),
        "blocked" => (
            "Blocked",
            "🟠",
            "the delivery is blocked and needs a retry.",
        ),
        "completed" => ("Done", "🟢", "the work is finished."),
        "stopped" => ("Stopped", "⚪", "the delivery was stopped."),
        "available" => (
            "Change ready",
            "🔵",
            "a change is ready. Submit it for review.",
        ),
        "submitted" => ("In review", "🔵", "a change is ready for review."),
        "approved" => ("Approved", "🟢", "the change is approved."),
        "merged" => ("Merged", "🟢", "the change is merged."),
        "held" if data["sourceChange"]["heldReason"] == "conflict" => {
            ("Held", "🟠", "the change conflicts with its base branch.")
        }
        "held" => (
            "Held",
            "🟠",
            "the change is held until its branch is up to date.",
        ),
        _ => ("Failed", "🟠", "the delivery failed."),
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
pub(crate) fn fallback(change: &str, data: &Value) -> String {
    let (_, _, line) = stage(change, data);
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
    /// (stage, unix seconds), oldest first.
    #[serde(default)]
    pub timeline: Vec<(String, i64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<i64>,
    /// Recent notice keys: one event seen by several subscriptions is handled once.
    #[serde(default)]
    pub seen: Vec<String>,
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
        if change != "progress" {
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

/// The compact card for a change. `full` is the live card, with the single muted context footer
/// carrying metadata and timeline; otherwise the short card posted for one event. For `"question"`,
/// the posted short notice is a lightweight conversational prompt (quoted question + reply hint)
/// while the live card stays a compact status summary without repeating the question body.
/// `starter` is the chat user who started the work (omitted when `is_dm` is true).
pub(crate) fn card(
    provider: Provider,
    change: &str,
    data: &Value,
    state: &CardState,
    starter: Option<&str>,
    is_dm: bool,
    full: bool,
) -> CardElement {
    if change == "question" && !full {
        let mut children = Vec::new();
        if let Some(question) = first_question(data) {
            children.push(CardChild::Text {
                content: format!("> {}", provider.escape(&cut(question, 1000))),
                style: TextStyle::Plain,
            });
        }
        children.push(CardChild::Text {
            content: "Reply in this thread to answer.".to_owned(),
            style: TextStyle::Plain,
        });
        return CardElement {
            title: None,
            subtitle: None,
            children,
        };
    }
    let (stage_name, dot, line) = stage(change, data);
    let status_line = match change {
        "started" | "progress" => {
            let progress = words(&data["progress"])
                .map(sanitize_progress)
                .filter(|cleaned| !cleaned.is_empty());
            match progress {
                Some(cleaned) => {
                    format!(
                        "{dot} *{stage_name}* — {}",
                        provider.escape(&cut(&cleaned, 180))
                    )
                }
                None if change == "started" => {
                    format!("{dot} *{stage_name}* — Starting delivery…")
                }
                None => format!("{dot} *{stage_name}*"),
            }
        }
        "question" => format!("{dot} *{stage_name}* — Waiting for your answer."),
        _ => format!("{dot} *{stage_name}* — {}", capitalized(line)),
    };
    let mut children = vec![CardChild::Text {
        content: format!(
            "*{}*\n{status_line}",
            provider.escape(&cut(heading(data), 200))
        ),
        style: TextStyle::Plain,
    }];
    let buttons = buttons(change, data);
    if !buttons.is_empty() {
        children.push(CardChild::Actions { children: buttons });
    }
    if full {
        let footer = footer(provider, change, stage_name, data, state, starter, is_dm);
        if !footer.is_empty() {
            children.push(CardChild::Text {
                content: footer,
                style: TextStyle::Muted,
            });
        }
    }
    CardElement {
        title: None,
        subtitle: None,
        children,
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
/// parent thread title, `Started by` in shared channels) and the compact stage timeline.
fn footer(
    provider: Provider,
    change: &str,
    stage_name: &str,
    data: &Value,
    state: &CardState,
    starter: Option<&str>,
    is_dm: bool,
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
    parts.join(" · ")
}

/// The change link while it waits for review, and the Studio link.
fn buttons(change: &str, data: &Value) -> Vec<ActionsChild> {
    let link = |id: &str, url: &str, label: &str, style: Option<ButtonStyle>| {
        ActionsChild::LinkButton(LinkButtonElement {
            id: Some(id.into()),
            url: url.into(),
            label: label.into(),
            style,
            visible_to: None,
        })
    };
    let mut buttons = Vec::new();
    if let Some(url) = words(&data["sourceChange"]["studioUrl"]) {
        let waiting = matches!(change, "available" | "submitted");
        let label = if waiting {
            super::surface::label("reviewChangeInStudio")
        } else {
            "Review the change"
        };
        buttons.push(link(
            "notice_review",
            url,
            label,
            waiting.then_some(ButtonStyle::Primary),
        ));
    }
    if let Some(url) = words(&data["studioUrl"]) {
        buttons.push(link(
            "notice_open",
            url,
            super::surface::label("openInStudio"),
            None,
        ));
    }
    buttons
}

/// Shows one `thread.updated` event in each chat thread that started that delivery: edits the
/// live card (posting it first when there is none), and posts a short card when the change needs
/// a person or closes the loop. The notice is claimed before anything is sent, so a crash never
/// sends it twice; a post the provider refuses releases the claim for the next event.
pub async fn deliver(state: &AppState, body: &str) -> AppResult<()> {
    let event: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if event["name"] != "thread.updated" {
        return Ok(());
    }
    let data = &event["data"];
    let change = data["change"].as_str().unwrap_or("");
    let Some(route) = route(change) else {
        return Ok(());
    };
    let Some(delivery) = data["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(());
    };
    let key = super::worker::bridge_key(change, data);
    for origin in origins(&state.pool, delivery).await? {
        let Some(install) = super::install(state, origin.install).await? else {
            continue;
        };
        let now = chrono::Utc::now().timestamp();
        if !handle(
            &state.pool,
            &install,
            &origin,
            route,
            change,
            &key,
            data,
            now,
        )
        .await?
        {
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

/// Claims, shows and records one notice for one origin. `false` when it was already handled.
#[allow(clippy::too_many_arguments)]
async fn handle(
    pool: &sqlx::PgPool,
    install: &Install,
    origin: &Origin,
    route: Route,
    change: &str,
    key: &str,
    data: &Value,
    now: i64,
) -> AppResult<bool> {
    let Some((before, mut card)) = claim(pool, origin, change, key, data, now).await? else {
        return Ok(false);
    };
    if let Err(error) = show(install, origin, route, change, data, &mut card, now).await {
        save(pool, origin, &before.0, before.1.as_deref()).await?;
        return Err(error);
    }
    save(pool, origin, &card, Some(key)).await?;
    Ok(true)
}

/// The chat threads that started `delivery`, with the chat user who started each.
async fn origins(pool: &sqlx::PgPool, delivery: Uuid) -> AppResult<Vec<Origin>> {
    let rows = sqlx::query(
        "SELECT t.connection_id, t.thread_key, t.origin_channel, t.origin_thread, (SELECT l.external_user_id FROM chat_links l WHERE l.install_id=t.connection_id AND l.actor_id=t.initiating_actor_id AND l.revoked_at IS NULL ORDER BY l.created_at DESC LIMIT 1) AS starter FROM intelligence_channel_threads t WHERE t.resource_id=$1 AND t.origin_channel IS NOT NULL AND t.origin_thread IS NOT NULL",
    )
    .bind(delivery)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Origin {
            install: row.get("connection_id"),
            key: row.get("thread_key"),
            conversation: row.get("origin_channel"),
            thread: row.get("origin_thread"),
            starter: row.get("starter"),
        })
        .collect())
}

/// One chat thread that started a delivery.
struct Origin {
    install: Uuid,
    key: String,
    conversation: String,
    thread: String,
    starter: Option<String>,
}

/// Records `key` as handled for this origin, under a row lock. `None` when it was handled
/// already, or when it is a recurring edit too soon after the last. Otherwise the state before
/// (to release the claim) and after.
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
        "SELECT notice_card, last_notice FROM intelligence_channel_threads WHERE connection_id=$1 AND thread_key=$2 FOR UPDATE",
    )
    .bind(origin.install)
    .bind(&origin.key)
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
    if card.seen(key) || last.as_deref() == Some(key) || card.throttled(change, now) {
        return Ok(None);
    }
    let mut next = card.clone();
    next.record(change, key, data, now);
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
        "UPDATE intelligence_channel_threads SET notice_card=$3, last_notice=$4 WHERE connection_id=$1 AND thread_key=$2",
    )
    .bind(origin.install)
    .bind(&origin.key)
    .bind(serde_json::to_value(card).unwrap_or(Value::Null))
    .bind(last)
    .execute(db)
    .await?;
    Ok(())
}

/// Slack edits are silent. Point to older questions in the same thread, or
/// to a question without a named recipient who could get a direct prompt.
fn needs_pointer(data: &Value, ts: &str, now: i64) -> bool {
    data["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|q| words(&q["respondentId"]).is_none())
        || ts
            .split('.')
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .is_some_and(|sent| now.saturating_sub(sent) > 15 * 60)
}

/// Sends the notice: the short post first (it is what notifies), then the live card. An edit
/// the provider refuses for any reason but a gone message is logged, not retried as a post: the
/// next event shows the whole state again.
async fn show(
    install: &Install,
    origin: &Origin,
    route: Route,
    change: &str,
    data: &Value,
    card: &mut CardState,
    now: i64,
) -> AppResult<()> {
    let provider = install.provider;
    let text = fallback(change, data);
    let starter = origin.starter.as_deref();
    let is_dm = provider.private_conversation(&origin.conversation);
    let mut live = self::card(provider, change, data, card, starter, is_dm, true);
    let interactive = super::slack::views::question::render(install, change, data, &mut live);
    let route = if interactive { Route::Edit } else { route };
    let text = if interactive {
        format!("{} needs an answer.", provider.escape(heading(data)))
    } else {
        text
    };
    if let Some(ts) = card.ts.clone() {
        if route == Route::Post {
            let mut short = self::card(provider, change, data, card, starter, is_dm, false);
            if change != "question" {
                super::slack::views::question::render(install, change, data, &mut short);
            }
            provider
                .post_card(
                    install,
                    &origin.conversation,
                    Some(&origin.thread),
                    &short,
                    &text,
                )
                .await?;
        }
        match provider
            .update_card(install, &origin.conversation, &ts, &live, &text)
            .await
        {
            Ok(true) => {
                if interactive && needs_pointer(data, &ts, now) {
                    let link = format!(
                        "https://slack.com/archives/{}/p{}",
                        origin.conversation,
                        ts.replace('.', "")
                    );
                    let pointer = CardElement {
                        title: None,
                        subtitle: None,
                        children: vec![CardChild::Text {
                            content: format!("Delivery is waiting. <{link}|Answer the question>"),
                            style: TextStyle::Plain,
                        }],
                    };
                    provider
                        .post_card(
                            install,
                            &origin.conversation,
                            Some(&origin.thread),
                            &pointer,
                            &text,
                        )
                        .await?;
                }
                card.edited = Some(now);
                return Ok(());
            }
            Ok(false) => {}
            Err(error) if interactive => return Err(error),
            Err(error) => {
                tracing::warn!(%error, change, "delivery card not edited");
                return Ok(());
            }
        }
        if route == Route::Post {
            // The short card already told the thread; the replacement card waits for the
            // next event rather than posting twice now.
            card.ts = None;
            return Ok(());
        }
    }
    let ts = provider
        .post_card(
            install,
            &origin.conversation,
            Some(&origin.thread),
            &live,
            &text,
        )
        .await?;
    card.ts = Some(ts);
    card.edited = Some(now);
    if change == "question" && !interactive {
        let short = self::card(provider, change, data, card, starter, is_dm, false);
        provider
            .post_card(
                install,
                &origin.conversation,
                Some(&origin.thread),
                &short,
                &text,
            )
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
