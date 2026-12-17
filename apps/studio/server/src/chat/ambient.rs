//! Ambient engagement (features/slack-and-teams-team-bots.md, Tier 2). No trial phase: every
//! channel the bot is in takes part, and people remove the bot from a channel to stop it. An
//! operator sets a channel's mode (`channels`): `off` buffers and decides nothing, `shadow` runs
//! every decision and records it but posts nothing, `on` (the default) posts. A mute (`channels`)
//! ends unprompted posts in a channel or thread. Mode and mute are checked when a message is
//! buffered, when a burst is claimed, before the decision, and again just before the post.
//!
//! Ingress buffers a channel's unaddressed messages (`buffer`). A person's quick top-level
//! messages in a channel form one burst (see `keep`); a thread is its own burst. After a quiet window the worker takes the burst
//! (`step`), drops it if it is too short, searches the project's knowledge, active threads and
//! Signals issues for items every member of the organization may read (`retrieve`), and, when
//! something clears the retrieval floor, asks
//! the decision model whether a short note would help (`decide`). Every burst ends as one
//! `chat_decisions` row: the candidates with scores, the full answer vector, the thresholds and
//! the mode. When the decision is to reply, the bot posts one short note in the conversation's
//! thread citing the item (`post`), and the row records what was posted. When the decision is
//! to react, the bot adds one emoji (`REACTION`) to the burst's last message instead
//! (`react_to_last`), recorded the same way. A thread the bot has
//! posted in is never decided again: one contribution per conversation.
//!
//! After an unprompted post or reaction, the channel stays quiet for the organization's cooldown
//! (30 minutes unless set; `settings::cooldown_minutes`). A burst inside it is recorded with
//! outcome `cooldown` and never reaches the decision model.
//!
//! A message that is not English (`language`) is dropped before it is stored. The first message
//! kept in a channel posts the one-time channel notice there (`notice`).
//!
//! Mentions, DMs and replies in a thread that holds an ask never reach here; ingress acts on
//! those first, so a message is either answered or buffered, never both.
pub mod decide;
mod language;
mod notice;
pub(crate) mod offer;
pub(crate) mod provider;
mod retrieve;
pub(crate) mod settings;

use super::{Provider, channels};
use crate::{AppState, error::AppResult};
use axum::Router;
use decide::{Candidate, Source};
use retrieve::retrieve;
use serde_json::{Value, json};
use sqlx::Row;
use std::time::Instant;
use uuid::Uuid;

/// Asks the instance's Decisions model (the provider and key Slack decisions use) `questions`
/// about `state`, for a check outside chat such as the overlap check. `Err` starts with
/// `not_configured` when no model is set up.
pub(crate) async fn ask_decision_model(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Option<Uuid>,
    state: &str,
    questions: &[decide::Question],
    attribution: Value,
) -> Result<decide::Answers, String> {
    let resolved = settings::resolve(pool, org, project)
        .await
        .map_err(|failure| failure.message)?;
    provider::decide(
        resolved.provider.as_ref(),
        resolved.key.as_ref().map(|k| k.as_str()),
        state,
        questions,
        attribution,
    )
    .await
    .map(|decision| decision.answers)
}

/// A burst is decided after this long without a new message in its thread…
const QUIET_SECS: i32 = 45;
/// …or once it holds this many messages.
const BURST_MAX: i64 = 8;
/// At most one decision per thread in this window.
const THREAD_GAP_SECS: i32 = 300;
/// A burst with fewer words than this is too short to judge (pre-filter).
const MIN_WORDS: usize = 12;
/// Prior thread messages given as context, and the cap on the state text.
const CONTEXT_MESSAGES: i64 = 20;
const STATE_MAX_CHARS: usize = 24_000;
/// The one reaction the bot adds when it has no note to post. It means: "there is a related
/// item" (Slack emoji name, no colons).
const REACTION: &str = "eyes";

/// Ingress: keeps an unaddressed message unless its channel is off or it is muted. One
/// statement, so the provider's acknowledgement does not wait; the channel notice is posted in
/// the background.
pub(crate) async fn buffer(
    state: &AppState,
    provider: Provider,
    install: Uuid,
    app_user: &str,
    event_id: &str,
    envelope: &Value,
) -> AppResult<()> {
    let Some((message, ts)) = provider.ambient_message(envelope, app_user) else {
        return Ok(());
    };
    if message.text.is_empty() && message.files.is_empty() {
        return Ok(());
    }
    // The thread-list channel is a projection, not a discussion. Mentions never reach here.
    // A plain top-level post gets a private hint; a reply under a list parent was acted on.
    if super::thread_list::is_list_channel(&state.pool, install, &message.conversation).await? {
        if !message.in_thread {
            super::thread_list::hint_top_level(state, install, &message);
        }
        return Ok(());
    }
    let text: String = message.text.chars().take(40_000).collect();
    if keep(&state.pool, install, event_id, &message, &ts, &text).await? {
        notice::spawn(state, install, &message.conversation);
    }
    Ok(())
}

#[cfg(test)]
pub(super) async fn keep_for_test(
    pool: &sqlx::PgPool,
    install: Uuid,
    event_id: &str,
    message: &super::Message,
    ts: &str,
) -> AppResult<()> {
    keep(pool, install, event_id, message, ts, &message.text)
        .await
        .map(|_| ())
}

/// Stores the message unless it is not English, its channel is off, it is muted or its author
/// is quiet. A top-level message (not in a Slack thread) joins the same person's still-open
/// top-level burst in the channel, within the quiet window, and takes its first message's id as
/// `thread_id`: the burst is read as one and the note threads on that first message (Slack hangs
/// a thread on its parent). A message inside a thread keeps that thread as its group.
// ponytail: two events of one person inserted at the same instant may both start a burst; the
// quiet window makes that rare. Add a per-person advisory lock if it shows up.
/// Returns whether it was stored now (a provider's retry of the same event is not).
async fn keep(
    pool: &sqlx::PgPool,
    install: Uuid,
    event_id: &str,
    message: &super::Message,
    ts: &str,
    text: &str,
) -> AppResult<bool> {
    if !language::looks_english(text) {
        tracing::debug!(%install, "ambient message dropped: not English");
        return Ok(false);
    }
    let files = serde_json::to_value(&message.files).unwrap_or_else(|_| json!([]));
    let stored = sqlx::query(
        "INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text,files) \
         SELECT $1,$2,$3,COALESCE(CASE WHEN $8 THEN (SELECT r.thread_id FROM chat_ambient_messages r \
                  WHERE r.install_id=$1 AND r.conversation_id=$3 AND r.external_user_id=$6 AND r.decided_at IS NULL \
                    AND r.received_at>now()-make_interval(secs=>$9) \
                    AND EXISTS (SELECT 1 FROM chat_ambient_messages p WHERE p.install_id=$1 AND p.conversation_id=$3 AND p.thread_id=r.thread_id AND p.message_id=p.thread_id AND p.external_user_id=$6) \
                  ORDER BY r.message_id LIMIT 1) END, $4),$5,$6,$7,$10 WHERE NOT EXISTS (SELECT 1 FROM chat_channels WHERE install_id=$1 AND conversation_id=$3 AND ambient='off') \
           AND NOT EXISTS (SELECT 1 FROM chat_mutes x WHERE x.install_id=$1 AND x.conversation_id=$3 AND (x.thread_id='' OR x.thread_id=$4) AND (x.expires_at IS NULL OR x.expires_at>now())) \
           AND NOT EXISTS (SELECT 1 FROM chat_quiet q WHERE q.install_id=$1 AND q.external_user_id=$6) \
         ON CONFLICT DO NOTHING",
    )
    .bind(install)
    .bind(event_id)
    .bind(&message.conversation)
    .bind(&message.thread)
    .bind(ts)
    .bind(&message.user)
    .bind(text)
    .bind(!message.in_thread)
    .bind(QUIET_SECS)
    .bind(files)
    .execute(pool)
    .await?;
    Ok(stored.rows_affected() == 1)
}

/// Worker: decides one due burst. Returns whether there was one.
pub(crate) async fn step(state: &AppState) -> AppResult<bool> {
    let Some(burst) = claim(&state.pool).await? else {
        return Ok(false);
    };
    // A channel marked as the thread list after messages were already buffered stays silent.
    if super::thread_list::is_list_channel(&state.pool, burst.install, &burst.conversation).await? {
        return Ok(true);
    }
    // Off and a mute mean no decision at all; shadow decides and records but never posts.
    let held = channels::suppression(
        channels::mode(&state.pool, burst.install, &burst.conversation).await?,
        channels::muted(
            &state.pool,
            burst.install,
            &burst.conversation,
            &burst.thread,
        )
        .await?,
    );
    if matches!(held, Some("channel_ambient_off" | "muted")) {
        return Ok(true);
    }
    let mut decided = decide_burst(state, &burst).await;
    if let Some(reason) = held {
        decided.detail["suppressed_reason"] = json!(reason);
    }
    let reply = decided
        .verdict
        .as_ref()
        .is_some_and(|v| v.should_engage && v.mode == "reply");
    let react = decided
        .verdict
        .as_ref()
        .is_some_and(|v| v.should_engage && v.mode == "react");
    let offer_thread = decided
        .verdict
        .as_ref()
        .is_some_and(|v| v.should_engage && v.mode == "offer_thread");
    let cite = decided.cite.clone();
    let resolved_project = decided.project.or(burst.project);
    // Recorded before posting: a crash in between leaves a decision and no post (fail closed),
    // and a burst recorded twice posts once.
    let Some(id) = record(&state.pool, &burst, decided).await? else {
        return Ok(true);
    };
    if held.is_some() || !(reply || react || offer_thread) {
        return Ok(true);
    }
    // Checked again just before the post: a person may have muted or switched the channel while
    // the decision ran.
    let now = channels::suppression(
        channels::mode(&state.pool, burst.install, &burst.conversation).await?,
        channels::muted(
            &state.pool,
            burst.install,
            &burst.conversation,
            &burst.thread,
        )
        .await?,
    );
    if let Some(reason) = now {
        sqlx::query("UPDATE chat_decisions SET detail=detail||jsonb_build_object('suppressed_reason',$2::text) WHERE id=$1")
            .bind(id)
            .bind(reason)
            .execute(&state.pool)
            .await?;
        return Ok(true);
    }
    if let (true, Some(cite)) = (reply, cite.clone()) {
        post(state, &burst, resolved_project, id, &cite).await?;
    } else if let (true, Some(cite)) = (react, cite) {
        react_to_last(state, &burst, id, &cite).await?;
    } else if let (true, Some(project)) = (offer_thread, resolved_project) {
        offer::post_offer(
            state,
            burst.install,
            burst.org,
            project,
            id,
            &burst.conversation,
            &burst.thread,
            &burst.speakers,
            &burst.raw_messages,
        )
        .await?;
    }
    Ok(true)
}

/// Deletes buffered messages after a day (feature note §10).
pub(crate) async fn prune(pool: &sqlx::PgPool) -> AppResult<()> {
    sqlx::query("DELETE FROM chat_ambient_messages WHERE received_at<now()-interval '1 day'")
        .execute(pool)
        .await?;
    channels::prune(pool).await
}

struct Burst {
    install: Uuid,
    org: Uuid,
    project: Option<Uuid>,
    conversation: String,
    thread: String,
    last_event: String,
    /// The provider's id of the burst's last message: what a reaction goes on.
    last_message: String,
    /// Speaker-labelled lines, oldest first; the burst's own lines are marked.
    lines: Vec<String>,
    burst_text: String,
    /// Distinct linked human speakers in this thread context (for `offer_thread` pre-filter & subscriptions).
    speakers: Vec<offer::Speaker>,
    /// Unprefixed `(speaker_name, raw_text)` messages in chronological order (for draft title/brief & token count).
    raw_messages: Vec<(String, String)>,
}

/// Takes the oldest due burst and marks its messages decided, in one transaction.
// ponytail: a crash between this claim and `record` loses that one burst: silence, which is
// the fail-closed outcome. Re-running it would need a claimed-at column; add if bursts go missing.
async fn claim(pool: &sqlx::PgPool) -> AppResult<Option<Burst>> {
    let mut tx = pool.begin().await?;
    let due = sqlx::query(&format!(
        "SELECT m.install_id,m.conversation_id,m.thread_id FROM chat_ambient_messages m \
         WHERE m.decided_at IS NULL \
           AND NOT EXISTS (SELECT 1 FROM chat_channels c WHERE c.install_id=m.install_id AND c.conversation_id=m.conversation_id AND c.ambient='off') \
           AND {not_muted} \
         GROUP BY m.install_id,m.conversation_id,m.thread_id \
         HAVING (max(m.received_at)<now()-make_interval(secs=>$1) OR count(*)>=$2) \
           AND NOT EXISTS (SELECT 1 FROM chat_decisions d WHERE d.install_id=m.install_id AND d.conversation_id=m.conversation_id AND d.thread_id=m.thread_id AND (d.posted OR d.created_at>now()-make_interval(secs=>$3))) \
         ORDER BY min(m.received_at) LIMIT 1",
        not_muted = channels::NOT_MUTED
    ))
    .bind(QUIET_SECS)
    .bind(BURST_MAX)
    .bind(THREAD_GAP_SECS)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(due) = due else {
        return Ok(None);
    };
    let (install, conversation, thread): (Uuid, String, String) = (
        due.get("install_id"),
        due.get("conversation_id"),
        due.get("thread_id"),
    );
    let claimed = sqlx::query(
        "UPDATE chat_ambient_messages SET decided_at=now() WHERE (install_id,event_id) IN (SELECT install_id,event_id FROM chat_ambient_messages WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3 AND decided_at IS NULL FOR UPDATE SKIP LOCKED) RETURNING event_id,message_id",
    )
    .bind(install)
    .bind(&conversation)
    .bind(&thread)
    .fetch_all(&mut *tx)
    .await?;
    let Some(last) = claimed
        .iter()
        .max_by(|a, b| a.get::<String, _>("message_id").cmp(&b.get("message_id")))
    else {
        tx.commit().await?;
        return Ok(None);
    };
    let last_event: String = last.get("event_id");
    let last_message: String = last.get("message_id");
    let mine: Vec<String> = claimed.iter().map(|r| r.get("event_id")).collect();
    let context = sqlx::query(
        "SELECT * FROM (SELECT m.event_id,m.message_id,m.external_user_id,m.text,l.actor_id,u.name FROM chat_ambient_messages m \
           LEFT JOIN chat_links l ON l.install_id=m.install_id AND l.external_user_id=m.external_user_id AND l.revoked_at IS NULL \
           LEFT JOIN users u ON u.id=l.actor_id \
         WHERE m.install_id=$1 AND m.conversation_id=$2 AND m.thread_id=$3 ORDER BY m.message_id DESC LIMIT $4) t ORDER BY message_id",
    )
    .bind(install)
    .bind(&conversation)
    .bind(&thread)
    .bind(CONTEXT_MESSAGES)
    .fetch_all(&mut *tx)
    .await?;
    let place = sqlx::query("SELECT org_id,project_id FROM chat_installs WHERE id=$1")
        .bind(install)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut unlinked_speakers: Vec<String> = Vec::new();
    let mut linked_speakers: Vec<offer::Speaker> = Vec::new();
    let mut lines = Vec::new();
    let mut raw_messages = Vec::new();
    let mut burst_text = String::new();
    for row in &context {
        let user: String = row.get("external_user_id");
        let actor_id: Option<Uuid> = row.get("actor_id");
        let name = match (actor_id, row.get::<Option<String>, _>("name")) {
            (Some(member_id), Some(name)) => {
                if !linked_speakers.iter().any(|s| s.member_id == member_id) {
                    linked_speakers.push(offer::Speaker {
                        member_id,
                        external_user_id: user.clone(),
                        name: name.clone(),
                    });
                }
                name
            }
            (_, Some(name)) => name,
            (_, None) => {
                // Unlinked speakers get a stable stand-in; the prefix comes from identity, never text.
                let n = unlinked_speakers
                    .iter()
                    .position(|s| *s == user)
                    .unwrap_or_else(|| {
                        unlinked_speakers.push(user.clone());
                        unlinked_speakers.len() - 1
                    });
                format!("Person {} (not linked)", n + 1)
            }
        };
        let raw_text: String = row.get("text");
        raw_messages.push((name.clone(), raw_text.clone()));
        // A line inside a message that looks like a speaker prefix is quoted (anti-spoofing).
        let text: String = raw_text
            .lines()
            .map(|l| {
                if l.contains(':') {
                    format!("› {l}")
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" / ");
        let new = mine.contains(&row.get("event_id"));
        if new {
            burst_text.push_str(&text);
            burst_text.push('\n');
        }
        lines.push(format!("{}{name}: {text}", if new { "(new) " } else { "" }));
    }
    Ok(Some(Burst {
        install,
        org: place.get("org_id"),
        project: place.get("project_id"),
        conversation,
        thread,
        last_event,
        last_message,
        lines,
        burst_text,
        speakers: linked_speakers,
        raw_messages,
    }))
}

/// What one burst ended as.
struct Decided {
    outcome: &'static str,
    verdict: Option<decide::Verdict>,
    /// The item a reply would cite.
    cite: Option<Candidate>,
    latency_ms: Option<i64>,
    input_tokens: Option<i64>,
    /// What the call cost in USD, when the provider reports it.
    cost_usd: Option<f64>,
    detail: Value,
    failure: Option<String>,
    /// The decision provider and model asked, or that the burst's settings named.
    provider: Option<(String, String)>,
    /// The project resolved for this burst (overrides `burst.project` when recorded).
    project: Option<Uuid>,
}

impl Decided {
    fn vetoed(reason: &str, detail: Value) -> Self {
        let mut detail = detail;
        detail["reason"] = json!(reason);
        Self {
            outcome: "vetoed",
            verdict: None,
            cite: None,
            latency_ms: None,
            input_tokens: None,
            cost_usd: None,
            detail,
            failure: None,
            provider: None,
            project: None,
        }
    }
}

/// Admin routes for the decision provider (`settings`).
pub fn router() -> Router<AppState> {
    settings::router()
}

/// Whether the bot already posted or reacted unprompted in this channel within the
/// organization's cooldown. Checked before retrieval and the decision model, so a skipped burst costs
/// two cheap queries.
async fn in_cooldown(pool: &sqlx::PgPool, burst: &Burst) -> AppResult<Option<i32>> {
    let minutes = settings::cooldown_minutes(pool, burst.org).await?;
    if minutes == 0 {
        return Ok(None);
    }
    let recent: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM chat_decisions WHERE install_id=$1 AND conversation_id=$2 AND kind='ambient_engagement' AND posted AND created_at>now()-make_interval(mins=>$3))",
    )
    .bind(burst.install)
    .bind(&burst.conversation)
    .bind(minutes)
    .fetch_one(pool)
    .await?;
    Ok(recent.then_some(minutes))
}

/// Fewer words than `MIN_WORDS` across the whole burst, not per message.
fn too_short(burst_text: &str) -> bool {
    burst_text.split_whitespace().count() < MIN_WORDS
}

async fn decide_burst(state: &AppState, burst: &Burst) -> Decided {
    if too_short(&burst.burst_text) {
        return Decided::vetoed("too_short", json!({}));
    }
    match in_cooldown(&state.pool, burst).await {
        Ok(Some(minutes)) => {
            return Decided {
                outcome: "cooldown",
                ..Decided::vetoed("channel_cooldown", json!({"cooldown_minutes": minutes}))
            };
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient cooldown check failed");
            return Decided {
                failure: Some(format!("cooldown: {error}").chars().take(500).collect()),
                ..Decided::vetoed("cooldown_check_failed", json!({}))
            };
        }
    }
    let project = match super::project_routing::resolve_for_ambient(
        state,
        burst.install,
        burst.org,
        burst.project,
        &burst.conversation,
        &burst.burst_text,
    )
    .await
    {
        Ok(Some(project)) => project,
        Ok(None) => return Decided::vetoed("no_project", json!({})),
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient project routing failed");
            match burst.project {
                Some(project) => project,
                None => return Decided::vetoed("no_project", json!({})),
            }
        }
    };
    let candidates = match retrieve(state, burst.org, project, &burst.burst_text).await {
        Ok(c) => c,
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient retrieval failed");
            return Decided {
                failure: Some(format!("retrieval: {error}").chars().take(500).collect()),
                project: Some(project),
                ..Decided::vetoed("retrieval_failed", json!({}))
            };
        }
    };
    let scope = json!({"audience":"every organization member"});
    let listed: Vec<Value> = candidates
        .iter()
        .map(|c| json!({"ref":c.label,"source":c.source.as_str(),"id":c.id,"title":c.title,"standing":c.standing,"score":c.score}))
        .collect();
    let raw_conversation: String = burst
        .raw_messages
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let offer_eligible = match offer::eligible(
        &state.pool,
        burst.install,
        &burst.conversation,
        &burst.thread,
        burst.speakers.len(),
        &raw_conversation,
    )
    .await
    {
        Ok(ok) => ok,
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient offer_thread eligibility check failed; disabling offer");
            false
        }
    };
    if candidates.is_empty() && !offer_eligible {
        return Decided {
            project: Some(project),
            ..Decided::vetoed("no_candidate", json!({"scope":scope}))
        };
    }
    let mut conversation = burst.lines.join("\n");
    if conversation.len() > STATE_MAX_CHARS {
        let cut = conversation.len() - STATE_MAX_CHARS;
        let cut = (cut..conversation.len())
            .find(|i| conversation.is_char_boundary(*i))
            .unwrap_or(cut);
        conversation = conversation.split_off(cut);
    }
    // The provider is the burst's own: its project's choice, else the organization's, else the
    // default. A choice that cannot be built or read fails the burst. It never falls back to
    // another provider, so no channel text goes to a provider the organization did not pick.
    let resolved = match settings::resolve(&state.pool, burst.org, Some(project)).await {
        Ok(r) => r,
        Err(f) => {
            tracing::warn!(install = %burst.install, error = %f.message, "ambient decision provider unavailable; staying silent");
            return Decided {
                outcome: "failed",
                cite: None,
                verdict: None,
                latency_ms: None,
                input_tokens: None,
                cost_usd: None,
                detail: json!({"scope": scope, "candidates": listed, "offer_eligible": offer_eligible}),
                failure: Some(f.message.chars().take(500).collect()),
                provider: f.provider.zip(f.model),
                project: Some(project),
            };
        }
    };
    let thresholds = resolved.provider.thresholds();
    let asked = decide::questions_with_offer(&candidates, offer_eligible);
    let started = Instant::now();
    let result = provider::decide(
        resolved.provider.as_ref(),
        resolved.key.as_ref().map(|k| k.as_str()),
        &decide::state(&conversation, &candidates),
        &asked,
        json!({"organization": burst.org, "project": project,
            "channel": burst.conversation, "tier": "ambient_engagement"}),
    )
    .await;
    let latency = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let mut who = Some((
        resolved.provider.kind().as_str().to_owned(),
        resolved.provider.model().to_owned(),
    ));
    let detail = json!({
        "scope": scope,
        "candidates": listed,
        "offer_eligible": offer_eligible,
        "thresholds": {
            "engage": thresholds.engage,
            "reply": thresholds.reply,
            "addressee": thresholds.addressee,
            "offer_p": decide::OFFER_P_MIN,
            "offer_welcome": decide::OFFER_WELCOME_MIN,
            "offer_mode": decide::OFFER_MODE_MIN,
        },
    });
    match result {
        Ok(decision) => {
            let verdict = decide::combine_with_offer(
                &decision.answers,
                &candidates,
                &thresholds,
                offer_eligible,
            );
            let mut detail = detail;
            detail["answers"] = decide::answers_json(&decision.answers);
            detail["engage_p"] = json!(verdict.engage_p);
            if let Some(offer_p) = verdict.offer_p {
                detail["offer_p"] = json!(offer_p);
            }
            detail["cite"] = json!(verdict.best);
            billed(&mut who, &mut detail, &decision);
            let cite = verdict
                .best
                .as_ref()
                .and_then(|id| candidates.iter().find(|c| &c.id == id).cloned());
            Decided {
                outcome: "decided",
                cite,
                latency_ms: Some(latency),
                input_tokens: decision.input_tokens,
                cost_usd: decision.cost_usd,
                verdict: Some(verdict),
                detail,
                failure: None,
                provider: who,
                project: Some(project),
            }
        }
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient decision failed; staying silent");
            Decided {
                outcome: "failed",
                verdict: None,
                cite: None,
                latency_ms: Some(latency),
                input_tokens: None,
                cost_usd: None,
                detail,
                failure: Some(error.chars().take(500).collect()),
                provider: who,
                project: Some(project),
            }
        }
    }
}

/// Through the model broker, the provider recorded is the upstream that answered, and the
/// detail keeps the broker's billing receipt, so a decision can be matched to its charge.
pub(super) fn billed(
    who: &mut Option<(String, String)>,
    detail: &mut Value,
    decision: &provider::Decision,
) {
    if let (Some(upstream), Some(who)) = (&decision.upstream, who.as_mut()) {
        who.0.clone_from(upstream);
    }
    if let Some(event) = &decision.billing_event {
        detail["billing_event_id"] = json!(event);
    }
}

/// Stores the decision; `None` when this burst was already recorded.
async fn record(pool: &sqlx::PgPool, burst: &Burst, d: Decided) -> AppResult<Option<Uuid>> {
    let excerpt: String = burst.lines.join("\n").chars().take(8000).collect();
    let (engage, mode) = d
        .verdict
        .as_ref()
        .map_or((false, None), |v| (v.should_engage, Some(v.mode)));
    let id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,provider,model,latency_ms,input_tokens,detail,excerpt,failure,project_id,cost_usd) \
         VALUES($1,$2,$3,$4,$5,'ambient_engagement',$6,$7,$8,false,$9,$10,$11,$12,$13,$14,$15,$16,$17) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(burst.install)
    .bind(&burst.conversation)
    .bind(&burst.thread)
    .bind(&burst.last_event)
    .bind(d.outcome)
    .bind(engage)
    .bind(mode)
    .bind(d.provider.as_ref().map(|p| p.0.as_str()))
    .bind(d.provider.as_ref().map(|p| p.1.as_str()))
    .bind(d.latency_ms)
    .bind(d.input_tokens)
    .bind(&d.detail)
    .bind(&excerpt)
    .bind(&d.failure)
    .bind(d.project.or(burst.project))
    .bind(d.cost_usd)
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    tracing::info!(install = %burst.install, outcome = d.outcome, engage, ?mode, "ambient decision recorded");
    Ok(inserted.then_some(id))
}

/// Posts the note in the conversation's thread and records it on the decision. A failed post
/// is recorded too and not retried: silence is the safe outcome.
async fn post(
    state: &AppState,
    burst: &Burst,
    project: Option<Uuid>,
    decision: Uuid,
    cite: &Candidate,
) -> AppResult<()> {
    let Some(project) = project else {
        return Ok(());
    };
    let url = link(cite, state.config.origin().trim_end_matches('/'), project);
    let text = note(cite, &url);
    let result = match super::install(state, burst.install).await? {
        Some(install) => match install.provider {
            super::Provider::Slack => {
                let with_feedback = install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS;
                let blocks = super::slack::ambient_note_blocks(&text, decision, with_feedback)
                    .unwrap_or_default();
                match super::slack::api::post_in_thread(
                    &install.token,
                    &burst.conversation,
                    &burst.thread,
                    &text,
                    blocks,
                )
                .await
                {
                    Err(error) if super::slack::refused_blocks(&error) => {
                        super::slack::api::post_in_thread_mrkdwn(
                            &install.token,
                            &burst.conversation,
                            &burst.thread,
                            &text,
                            Vec::new(),
                        )
                        .await
                        .map(drop)
                    }
                    other => other,
                }
            }
        },
        None => Err(crate::error::AppError::NotFound),
    };
    let (posted, outcome) = match &result {
        Ok(()) => (true, json!({"text": text, "cite": cite.id})),
        Err(error) => {
            tracing::warn!(install = %burst.install, %error, "ambient post failed");
            (
                false,
                json!({"failure": error.to_string().chars().take(500).collect::<String>()}),
            )
        }
    };
    sqlx::query("UPDATE chat_decisions SET posted=$2, detail=detail||jsonb_build_object('post',$3::jsonb) WHERE id=$1")
        .bind(decision)
        .bind(posted)
        .bind(outcome)
        .execute(&state.pool)
        .await?;
    tracing::info!(install = %burst.install, posted, "ambient reply");
    Ok(())
}

/// The Studio page for the cited item, on the instance's own origin.
fn link(cite: &Candidate, origin: &str, project: Uuid) -> String {
    use crate::system_mcp::links;
    match cite.source {
        Source::Knowledge => links::document(origin, project, &cite.id),
        Source::Thread => links::thread(origin, &cite.id),
        Source::Signals => links::signals_issue(origin, project, &cite.id),
    }
}

/// Adds `REACTION` to the burst's last message and records it on the decision, as `post` does.
/// A failed reaction (for example an app without `reactions:write`) is recorded and not retried.
async fn react_to_last(
    state: &AppState,
    burst: &Burst,
    decision: Uuid,
    cite: &Candidate,
) -> AppResult<()> {
    let result = match super::install(state, burst.install).await? {
        Some(install) => {
            install
                .provider
                .react(&install, &burst.conversation, &burst.last_message, REACTION)
                .await
        }
        None => Err(crate::error::AppError::NotFound),
    };
    let (posted, outcome) = reaction_record(&result, cite);
    if let Err(error) = &result {
        tracing::warn!(install = %burst.install, %error, "ambient reaction failed");
    }
    sqlx::query("UPDATE chat_decisions SET posted=$2, detail=detail||jsonb_build_object('post',$3::jsonb) WHERE id=$1")
        .bind(decision)
        .bind(posted)
        .bind(outcome)
        .execute(&state.pool)
        .await?;
    tracing::info!(install = %burst.install, posted, "ambient reaction");
    Ok(())
}

/// What the decision row keeps of a reaction attempt: `posted` and the `post` detail.
fn reaction_record(result: &AppResult<()>, cite: &Candidate) -> (bool, Value) {
    match result {
        Ok(()) => (true, json!({"reaction": REACTION, "cite": cite.id})),
        Err(error) => (
            false,
            json!({"failure": error.to_string().chars().take(500).collect::<String>()}),
        ),
    }
}

/// The note: at most three short sentences, tied to the cited item, no greeting or recap
/// (feature note §8). Written from the item itself.
// ponytail: a fixed shape from the item's own words; Chief writes it once the identity an
// unprompted post runs as is decided (feature note, open points).
fn note(cite: &Candidate, url: &str) -> String {
    if cite.source == Source::Signals {
        // Metadata only: what the issue is and when it was last seen, never its telemetry.
        return format!(
            "This may be related to the Signals issue \"{}\" ({}). {url}",
            cite.title, cite.snippet
        );
    }
    let kind = if cite.kind.is_empty() {
        "note"
    } else {
        cite.kind.as_str()
    };
    // A person reads an ended document by what ended it, never as "historical": the words Studio
    // web shows in STATUS_WORDS (knowledge.mjs). This sentence is written on the server, so it is
    // the one place those words exist a second time.
    let mut ended = false;
    let standing = match (cite.standing.as_str(), cite.status.as_str()) {
        ("" | "reference", _) => String::new(),
        ("historical", "retired") => "archived ".to_owned(),
        ("historical", status @ ("superseded" | "rejected")) => format!("{status} "),
        ("historical", _) => {
            ended = true;
            String::new()
        }
        (s, _) => format!("{s} "),
    };
    // The item's own words, without Markdown marks or list numbers. Dropped when it only
    // repeats the title or quotes a status line that may be stale.
    let words: Vec<&str> = cite
        .snippet
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| matches!(c, '*' | '`' | '#' | '_' | '-')))
        .filter(|w| {
            !w.is_empty()
                && !w
                    .strip_suffix('.')
                    .is_some_and(|n| n.parse::<u32>().is_ok())
        })
        .collect();
    let mut gist: String = words.join(" ").chars().take(220).collect();
    let lower = gist.to_lowercase();
    let title = cite.title.to_lowercase();
    if lower.starts_with("status:") || lower.starts_with(&title) || title.starts_with(&lower) {
        gist.clear();
    }
    let in_force = if ended {
        ", which is no longer in force"
    } else {
        ""
    };
    let mut text = format!(
        "This looks related to the {standing}{kind} \"{}\"{in_force}.",
        cite.title
    );
    if !gist.is_empty() {
        let end = if gist.ends_with(['.', '!', '?']) {
            ""
        } else {
            "…"
        };
        text.push_str(&format!(" {gist}{end}"));
    }
    text.push_str(&format!(" {url}"));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_quiet_burst_is_claimed_once_and_decided_once() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_ambient", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            sqlx::query("INSERT INTO chat_channels(install_id,conversation_id,ambient) VALUES($1,'C2','off')")
                .bind(install).execute(&pool).await?;
            for (event, channel, ts, age) in [("Ev1", "C1", "1.1", "2 minutes"), ("Ev2", "C1", "1.2", "1 minute"), ("Ev3", "C2", "1.3", "2 minutes"), ("Ev4", "C1", "9.9", "1 second")] {
                let thread = if ts == "9.9" { "9.9" } else { "1.1" };
                sqlx::query(&format!("INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text,received_at) VALUES($1,$2,$3,$4,$5,'U1','Name: hello there',now()-interval '{age}')"))
                    .bind(install).bind(event).bind(channel).bind(thread).bind(ts).execute(&pool).await?;
            }
            // Only the quiet thread in a channel with no setting is due; the off channel and the fresh thread wait.
            let burst = claim(&pool).await?.expect("a due burst");
            assert_eq!((burst.conversation.as_str(), burst.thread.as_str(), burst.last_event.as_str()), ("C1", "1.1", "Ev2"));
            assert_eq!(burst.lines.len(), 2);
            assert_eq!(burst.last_message, "1.2");
            assert!(burst.lines[0].starts_with("(new) Person 1 (not linked): › Name:"), "{:?}", burst.lines);
            assert!(claim(&pool).await?.is_none());
            for _ in 0..2 {
                record(&pool, &burst, Decided::vetoed("too_short", json!({}))).await?;
            }
            let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_decisions WHERE install_id=$1 AND outcome='vetoed' AND NOT posted")
                .bind(install).fetch_one(&pool).await?;
            assert_eq!(rows, 1);
            // A new message in the decided thread waits out the per-thread gap.
            sqlx::query("INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text,received_at) VALUES($1,'Ev5','C1','1.1','1.5','U1','x',now()-interval '2 minutes')")
                .bind(install).execute(&pool).await?;
            assert!(claim(&pool).await?.is_none());
            // A thread the bot posted in is never decided again, even after the gap.
            sqlx::query("UPDATE chat_decisions SET posted=true, created_at=now()-interval '1 hour' WHERE install_id=$1")
                .bind(install).execute(&pool).await?;
            assert!(claim(&pool).await?.is_none());
            sqlx::query("UPDATE chat_decisions SET posted=false WHERE install_id=$1")
                .bind(install).execute(&pool).await?;
            assert!(claim(&pool).await?.is_some());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_off_and_muted_channels_keep_and_claim_nothing_and_shadow_decides()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_ambient_modes", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            let message = |channel: &str, thread: &str| super::super::Message {
                user: "U1".into(),
                conversation: channel.into(),
                thread: thread.into(),
                in_thread: false,
                text: "hello".into(),
                direct: false,
                mention: false,
                mentions_other: false,
                files: Vec::new(),
            };
            let kept = |event: &'static str| {
                let pool = pool.clone();
                async move {
                    sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM chat_ambient_messages WHERE install_id=$1 AND event_id=$2)")
                        .bind(install).bind(event).fetch_one(&pool).await
                }
            };
            let channel = |name: &str, mode: &str| {
                let (pool, name, mode) = (pool.clone(), name.to_owned(), mode.to_owned());
                async move {
                    channels::set_mode(&pool, install, &name, channels::Mode::parse(&mode).unwrap()).await
                }
            };
            channel("Coff", "off").await?;
            channel("Cshadow", "shadow").await?;
            channel("Con", "on").await?;
            channels::mute(&pool, install, "Cmuted", None, None, "U9").await?;
            channels::mute(&pool, install, "Cthread", Some("1.1"), Some(chrono::Utc::now() + chrono::Duration::hours(1)), "U9").await?;
            channels::mute(&pool, install, "Cexpired", None, Some(chrono::Utc::now() - chrono::Duration::hours(1)), "U9").await?;
            for (event, channel_id, thread) in [
                ("Eoff", "Coff", "1.1"), ("Eshadow", "Cshadow", "1.1"), ("Eon", "Con", "1.1"), ("Enone", "Cnone", "1.1"),
                ("Emuted", "Cmuted", "1.1"), ("Ethread_muted", "Cthread", "1.1"), ("Ethread_other", "Cthread", "2.2"),
                ("Eexpired", "Cexpired", "1.1"),
            ] {
                keep(&pool, install, event, &message(channel_id, thread), thread, "hello").await?;
            }
            // Off and a live mute keep nothing. Shadow, on, no row, another thread and an expired mute keep it.
            for (event, expected) in [
                ("Eoff", false), ("Emuted", false), ("Ethread_muted", false),
                ("Eshadow", true), ("Eon", true), ("Enone", true), ("Ethread_other", true), ("Eexpired", true),
            ] {
                assert_eq!(kept(event).await?, expected, "{event}");
            }
            // A mute set after buffering also stops the burst from being claimed; shadow is claimed.
            sqlx::query("UPDATE chat_ambient_messages SET received_at=now()-interval '2 minutes'").execute(&pool).await?;
            sqlx::query("INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text,received_at) VALUES($1,'Elate','Con','1.1','1.9','U1','x',now()-interval '2 minutes')")
                .bind(install).execute(&pool).await?;
            channels::mute(&pool, install, "Con", None, None, "U9").await?;
            let mut claimed = Vec::new();
            while let Some(burst) = claim(&pool).await? {
                claimed.push((burst.conversation, burst.thread));
                // Each claimed burst is recorded, as `step` does, so it is not due again.
                sqlx::query("INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome) VALUES($1,$2,$3,$4,$5,'ambient_engagement','vetoed')")
                    .bind(Uuid::new_v4()).bind(install).bind(&claimed.last().unwrap().0).bind(&claimed.last().unwrap().1).bind(format!("claimed{}", claimed.len())).execute(&pool).await?;
            }
            claimed.sort();
            assert_eq!(
                claimed,
                vec![
                    ("Cexpired".to_owned(), "1.1".to_owned()),
                    ("Cnone".to_owned(), "1.1".to_owned()),
                    ("Cshadow".to_owned(), "1.1".to_owned()),
                    ("Cthread".to_owned(), "2.2".to_owned()),
                ]
            );
            // The shadow marker is stored in the decision's detail, as the review page reads it.
            let burst = Burst {
                install, org: Uuid::nil(), project: None, conversation: "Cshadow".into(), thread: "1.1".into(),
                last_event: "Eshadow2".into(), last_message: "1.1".into(), lines: vec![], burst_text: String::new(),
                speakers: vec![], raw_messages: vec![],
            };
            let mut decided = Decided::vetoed("no_candidate", json!({}));
            decided.detail["suppressed_reason"] = json!("channel_ambient_shadow");
            record(&pool, &burst, decided).await?;
            let reason: String = sqlx::query_scalar("SELECT detail->>'suppressed_reason' FROM chat_decisions WHERE last_event_id='Eshadow2'")
                .fetch_one(&pool).await?;
            assert_eq!(reason, "channel_ambient_shadow");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_quiet_set_after_buffering_stops_unasked_replies_to_that_persons_messages()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_ambient_quiet_late", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            // U1's own top-level burst in C1 is the oldest due burst. In C2, U1 replied last in U2's
            // Slack thread, so U1's reply is that burst's newest message. U3's burst is a control.
            for (event, channel, thread, ts, user, text, age) in [
                ("E1", "C1", "1.1", "1.1", "U1", "quiet person top level", "4 minutes"),
                ("E2", "C2", "2.2", "2.2", "U2", "other person root", "3 minutes"),
                ("E3", "C2", "2.2", "2.5", "U1", "quiet person reply", "3 minutes"),
                ("E4", "C1", "3.3", "3.3", "U3", "control person top level", "2 minutes"),
            ] {
                sqlx::query(&format!("INSERT INTO chat_ambient_messages(install_id,event_id,conversation_id,thread_id,message_id,external_user_id,text,received_at) VALUES($1,$2,$3,$4,$5,$6,$7,now()-interval '{age}')"))
                    .bind(install).bind(event).bind(channel).bind(thread).bind(ts).bind(user).bind(text).execute(&pool).await?;
            }
            channels::set_quiet(&pool, install, "U1", true).await?;
            // U1's own burst is never claimed. U2's thread still is, with U1's reply kept as context
            // but not as a new message, so a reaction goes on U2's message and never on U1's.
            let thread = claim(&pool).await?.expect("U2's thread is due");
            assert_eq!((thread.conversation.as_str(), thread.thread.as_str()), ("C2", "2.2"));
            assert_eq!((thread.last_event.as_str(), thread.last_message.as_str()), ("E2", "2.2"));
            assert_eq!(thread.lines, ["(new) Person 1 (not linked): other person root", "Person 2 (not linked): quiet person reply"]);
            assert!(!thread.burst_text.contains("quiet person"), "{}", thread.burst_text);
            let control = claim(&pool).await?.expect("U3 is not quiet");
            assert_eq!((control.conversation.as_str(), control.thread.as_str()), ("C1", "3.3"));
            assert!(claim(&pool).await?.is_none(), "U1 ran quiet on before the decision");
            // U1's messages stay stored and settled: turning quiet off does not make them due again.
            let undecided: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_ambient_messages WHERE decided_at IS NULL")
                .fetch_one(&pool).await?;
            assert_eq!(undecided, 0);
            channels::set_quiet(&pool, install, "U1", false).await?;
            assert!(claim(&pool).await?.is_none());
            let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_ambient_messages WHERE external_user_id='U1'")
                .fetch_one(&pool).await?;
            assert_eq!(stored, 2);
            Ok(())
        })
        .await
    }

    fn burst_in(org: Uuid, install: Uuid, conversation: &str) -> Burst {
        Burst {
            install,
            org,
            project: None,
            conversation: conversation.into(),
            thread: "9.9".into(),
            last_event: "EvX".into(),
            last_message: "9.9".into(),
            lines: vec!["Person 1: hi".into()],
            burst_text: "hi".into(),
            speakers: Vec::new(),
            raw_messages: Vec::new(),
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_posted_channel_cools_down_per_organization_setting() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_cooldown", |pool| async move {
            let (org, install) = super::super::worker::tests::install(&pool).await?;
            let a = burst_in(org, install, "C1");
            // Nothing posted yet.
            assert_eq!(in_cooldown(&pool, &a).await?, None);
            // A post 10 minutes ago: blocked under the default of 30 minutes, in that channel only.
            sqlx::query("INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,posted,created_at) VALUES($1,$2,'C1','1.1','Ev1','ambient_engagement','decided',true,true,now()-interval '10 minutes')")
                .bind(Uuid::new_v4()).bind(install).execute(&pool).await?;
            assert_eq!(settings::cooldown_minutes(&pool, org).await?, 30);
            assert_eq!(in_cooldown(&pool, &a).await?, Some(30));
            assert_eq!(in_cooldown(&pool, &burst_in(org, install, "C2")).await?, None);
            // A decision that did not post does not start a cooldown.
            sqlx::query("UPDATE chat_decisions SET posted=false WHERE install_id=$1").bind(install).execute(&pool).await?;
            assert_eq!(in_cooldown(&pool, &a).await?, None);
            sqlx::query("UPDATE chat_decisions SET posted=true WHERE install_id=$1").bind(install).execute(&pool).await?;
            // 5 minutes: the 10-minute-old post is outside it. 0: off.
            for (minutes, expected) in [(5, None), (60, Some(60)), (0, None)] {
                sqlx::query("INSERT INTO chat_ambient_settings(org_id,cooldown_minutes,updated_by) VALUES($1,$2,$3) ON CONFLICT (org_id) DO UPDATE SET cooldown_minutes=$2")
                    .bind(org).bind(minutes).bind(Uuid::new_v4()).execute(&pool).await?;
                assert_eq!(in_cooldown(&pool, &a).await?, expected, "{minutes}");
            }
            // The skipped burst is recorded as 'cooldown', not posted.
            let skipped = Decided { outcome: "cooldown", ..Decided::vetoed("channel_cooldown", json!({"cooldown_minutes": 30})) };
            assert!(record(&pool, &a, skipped).await?.is_some());
            let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_decisions WHERE install_id=$1 AND outcome='cooldown' AND NOT posted")
                .bind(install).fetch_one(&pool).await?;
            assert_eq!(rows, 1);
            Ok(())
        })
        .await
    }

    #[test]
    fn the_word_floor_counts_the_whole_burst() {
        // 7 + 7 words: each line alone is too short, together they clear MIN_WORDS (12).
        let (a, b) = (
            "how does the todo app store tasks?",
            "is there a doc on this somewhere?",
        );
        assert!(too_short(a) && too_short(b));
        assert!(!too_short(&format!("{a}\n{b}\n")));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_one_persons_quick_top_level_messages_make_one_burst() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_ambient_person_burst", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            let msg = |user: &str, ts: &str, thread: Option<&str>| super::super::Message {
                user: user.into(),
                conversation: "C1".into(),
                thread: thread.unwrap_or(ts).into(),
                in_thread: thread.is_some(),
                text: "hello".into(),
                direct: false,
                mention: false,
                mentions_other: false,
                files: Vec::new(),
            };
            // U1 posts three top-level messages; U2 posts one between; U1 replies inside a real thread.
            for (event, user, ts, thread) in [
                ("E1", "U1", "1.1", None), ("E2", "U2", "1.2", None), ("E3", "U1", "1.3", None),
                ("E4", "U1", "1.4", None), ("E5", "U1", "1.5", Some("7.7")),
            ] {
                keep(&pool, install, event, &msg(user, ts, thread), ts, "hello").await?;
            }
            let groups = |event: &'static str| {
                let pool = pool.clone();
                async move {
                    sqlx::query_scalar::<_, String>("SELECT thread_id FROM chat_ambient_messages WHERE install_id=$1 AND event_id=$2")
                        .bind(install).bind(event).fetch_one(&pool).await
                }
            };
            // U1's three messages share the first one's id; U2 and the real thread keep their own.
            assert_eq!(groups("E1").await?, "1.1");
            assert_eq!(groups("E2").await?, "1.2");
            assert_eq!(groups("E3").await?, "1.1");
            assert_eq!(groups("E4").await?, "1.1");
            assert_eq!(groups("E5").await?, "7.7");
            // Outside the quiet window a new top-level message starts its own burst.
            sqlx::query("UPDATE chat_ambient_messages SET received_at=now()-interval '2 minutes'").execute(&pool).await?;
            sqlx::query("UPDATE chat_ambient_messages SET received_at=now()-interval '3 minutes' WHERE thread_id='1.1'").execute(&pool).await?;
            keep(&pool, install, "E6", &msg("U1", "2.1", None), "2.1", "hello").await?;
            assert_eq!(groups("E6").await?, "2.1");
            // The claimed burst is U1's three messages, replied to on the first one.
            let burst = claim(&pool).await?.expect("a due burst");
            assert_eq!((burst.thread.as_str(), burst.lines.len(), burst.last_message.as_str()), ("1.1", 3, "1.4"));
            Ok(())
        })
        .await
    }

    #[test]
    fn mentions_and_dms_never_become_ambient_messages() {
        let event = |text: &str, channel_type: &str| json!({"event": {"type": "message", "channel_type": channel_type, "channel": "C1", "user": "U1", "text": text, "ts": "1.1"}});
        let ambient = |e: Value| super::super::slack::ambient_message(&e, "UBOT");
        assert!(ambient(event("some channel talk", "channel")).is_some());
        assert!(ambient(event("<@UBOT> what do you think", "channel")).is_none());
        assert!(ambient(event("hello", "im")).is_none());
    }

    #[test]
    fn a_reaction_is_recorded_as_posted_and_a_refusal_as_a_failure() {
        let cite = Candidate {
            label: "K1".into(),
            id: "doc-1".into(),
            source: Source::Knowledge,
            title: "t".into(),
            kind: String::new(),
            standing: String::new(),
            status: String::new(),
            snippet: String::new(),
            score: 1.0,
        };
        let (posted, detail) = reaction_record(&Ok(()), &cite);
        assert!(posted);
        assert_eq!(detail, json!({"reaction": "eyes", "cite": "doc-1"}));
        let refused = crate::error::AppError::Unavailable(
            "Slack refused reactions.add (missing_scope).".into(),
        );
        let (posted, detail) = reaction_record(&Err(refused), &cite);
        assert!(!posted);
        assert!(
            detail["failure"]
                .as_str()
                .unwrap()
                .contains("missing_scope")
        );
        assert!(detail.get("reaction").is_none());
    }

    #[test]
    fn a_note_cites_the_item_in_a_few_words_and_links_it() {
        let cite = Candidate {
            source: Source::Knowledge,
            label: "K1".into(),
            id: "doc-1".into(),
            title: "Every chat app goes through one Studio flow".into(),
            kind: "decision".into(),
            standing: "accepted".into(),
            status: String::new(),
            snippet:
                "## Decision\n\n1. Studio's chat core runs the same stages for every provider. "
                    .repeat(10),
            score: 9.0,
        };
        let text = note(&cite, "https://studio.test/#knowledge&doc=doc-1");
        assert!(text.starts_with("This looks related to the accepted decision \"Every chat app goes through one Studio flow\". Decision Studio's chat core runs"), "{text}");
        assert!(
            text.ends_with("… https://studio.test/#knowledge&doc=doc-1"),
            "{text}"
        );
        assert!(!text.contains('\n') && text.chars().count() < 400, "{text}");
        for snippet in [
            "**Every chat app goes through one Studio flow** and more",
            "Status: **proposed**. Nothing here is built.",
            "Every chat app goes through",
        ] {
            let quiet = Candidate {
                snippet: snippet.into(),
                ..cite.clone()
            };
            assert!(note(&quiet, "u").ends_with("Studio flow\". u"), "{snippet}");
        }
        let bare = Candidate {
            standing: "reference".into(),
            kind: String::new(),
            snippet: String::new(),
            ..cite
        };
        assert_eq!(
            note(&bare, "u"),
            "This looks related to the note \"Every chat app goes through one Studio flow\". u"
        );
        let t = "\"Every chat app goes through one Studio flow\"";
        for (status, said) in [
            ("retired", format!("the archived decision {t}. u")),
            ("superseded", format!("the superseded decision {t}. u")),
            ("rejected", format!("the rejected decision {t}. u")),
            (
                "",
                format!("the decision {t}, which is no longer in force. u"),
            ),
        ] {
            let ended = Candidate {
                kind: "decision".into(),
                standing: "historical".into(),
                status: status.into(),
                ..bare.clone()
            };
            assert_eq!(
                note(&ended, "u"),
                format!("This looks related to {said}"),
                "{status}"
            );
        }
    }

    #[test]
    fn each_source_links_its_own_studio_page() {
        let project = Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        let item = |source, id: &str| Candidate {
            source,
            label: "K1".into(),
            id: id.into(),
            title: "Billing webhook retries".into(),
            kind: "thread".into(),
            standing: "building".into(),
            status: String::new(),
            snippet: "Stripe retries fail after the deploy.".into(),
            score: 4.0,
        };
        let o = "https://studio.test";
        assert_eq!(
            link(&item(Source::Knowledge, "d1"), o, project),
            format!("{o}/projects/{project}/knowledge/d1")
        );
        assert_eq!(
            link(&item(Source::Thread, "t1"), o, project),
            format!("{o}/threads/t1")
        );
        assert_eq!(
            link(&item(Source::Signals, "i1"), o, project),
            format!("{o}/#signals&view=issues&signal=i1&project={project}")
        );
        let thread = note(&item(Source::Thread, "t1"), "U");
        assert_eq!(
            thread,
            "This looks related to the building thread \"Billing webhook retries\". Stripe retries fail after the deploy. U"
        );
        let issue = Candidate {
            kind: "http_errors".into(),
            snippet: "http_errors issue (checkout-api, production), last seen 2026-11-22".into(),
            ..item(Source::Signals, "i1")
        };
        assert_eq!(
            note(&issue, "U"),
            "This may be related to the Signals issue \"Billing webhook retries\" (http_errors issue (checkout-api, production), last seen 2026-11-22). U"
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_ambient_post_uses_resolved_project_when_default_is_null_or_different()
    -> anyhow::Result<()> {
        use axum::{Json, Router, routing::post as axum_post};
        use std::sync::{Arc, Mutex};

        let posted_texts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = posted_texts.clone();
        let app = Router::new().route(
            "/chat.postMessage",
            axum_post(move |body: String| {
                let sink = sink.clone();
                async move {
                    sink.lock().unwrap().push(body);
                    Json(json!({"ok": true, "channel": "C_PLAT", "ts": "100.1", "message": {"thread_ts": "1.1"}}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("ambient-post-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let cli = dir.join("gcloud");
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = secrets ] && [ \"$2\" = versions ] && [ \"$3\" = access ]; then printf 'xoxb-ambient-test'; exit 0; fi\nexit 0\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;
        }
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-gcp-project");
        }

        let result = studio_db::test_util::isolated("ambient_resolved_project", |pool| {
            let posted_texts = posted_texts.clone();
            async move {
                let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
                let (org, install_id) = crate::chat::worker::tests::install(&pool).await?;
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query("UPDATE chat_installs SET token_reference=$2 WHERE id=$1")
                    .bind(install_id)
                    .bind(&token_ref)
                    .execute(&pool)
                    .await?;
                let project_a = Uuid::new_v4();
                let project_b = Uuid::new_v4();
                for (pid, name, slug) in [
                    (project_a, "System", "system"),
                    (project_b, "Platform", "platform"),
                ] {
                    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                        .bind(pid)
                        .bind(org)
                        .bind(name)
                        .bind(slug)
                        .execute(&pool)
                        .await?;
                }
                let cite = Candidate {
                    source: Source::Knowledge,
                    label: "K1".into(),
                    id: "doc-plat-1".into(),
                    title: "Egress proxy guide".into(),
                    kind: "decision".into(),
                    standing: "accepted".into(),
                    status: String::new(),
                    snippet: "Allowlists live in oss-sre.".into(),
                    score: 4.0,
                };

                // Case 1: burst.project is None (chat_installs.project_id IS NULL), resolved = project_b.
                let burst_null = Burst {
                    install: install_id,
                    org,
                    project: None,
                    conversation: "C_PLAT".into(),
                    thread: "1.1".into(),
                    last_event: "ev-null".into(),
                    last_message: "1.1".into(),
                    lines: vec!["Ana: egress proxy?".into()],
                    burst_text: "egress proxy?".into(),
                    speakers: Vec::new(),
                    raw_messages: Vec::new(),
                };
                let dec1 = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,project_id) \
                     VALUES($1,$2,'C_PLAT','1.1','ev-null','ambient_engagement','decided',true,'reply',false,$3)",
                )
                .bind(dec1)
                .bind(install_id)
                .bind(project_b)
                .execute(&pool)
                .await?;
                super::post(&state, &burst_null, Some(project_b), dec1, &cite).await?;
                let posted1: bool =
                    sqlx::query_scalar("SELECT posted FROM chat_decisions WHERE id=$1")
                        .bind(dec1)
                        .fetch_one(&pool)
                        .await?;
                assert!(posted1, "ambient post must not drop when burst.project is None");

                // Case 2: burst.project is project_a, resolved = project_b -> link must use project_b.
                let burst_diff = Burst {
                    project: Some(project_a),
                    last_event: "ev-diff".into(),
                    ..burst_null
                };
                let dec2 = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,project_id) \
                     VALUES($1,$2,'C_PLAT','1.1','ev-diff','ambient_engagement','decided',true,'reply',false,$3)",
                )
                .bind(dec2)
                .bind(install_id)
                .bind(project_b)
                .execute(&pool)
                .await?;
                super::post(&state, &burst_diff, Some(project_b), dec2, &cite).await?;

                let bodies = posted_texts.lock().unwrap().clone();
                assert_eq!(bodies.len(), 2, "Slack must receive both ambient replies");
                for (dec_id, label) in [(dec1, "null default"), (dec2, "different default")] {
                    let (posted, recorded_text): (bool, Option<String>) = sqlx::query_as(
                        "SELECT posted, detail->'post'->>'text' FROM chat_decisions WHERE id=$1",
                    )
                    .bind(dec_id)
                    .fetch_one(&pool)
                    .await?;
                    assert!(posted, "ambient reply ({label}) must be marked posted");
                    let text = recorded_text.expect("recorded post text");
                    assert!(
                        text.contains(&format!("/projects/{project_b}/knowledge/")),
                        "ambient link ({label}) must point to resolved project {project_b}, got: {text}"
                    );
                    assert!(
                        !text.contains(&format!("/projects/{project_a}/knowledge/")),
                        "ambient link ({label}) must not leak legacy default project {project_a}, got: {text}"
                    );
                }
                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
            match prev_gcloud {
                Some(v) => std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", v),
                None => std::env::remove_var("STUDIO_PROJECT_SECRETS_GCLOUD"),
            }
            match prev_project {
                Some(v) => std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", v),
                None => std::env::remove_var("STUDIO_PROJECT_SECRETS_PROJECT"),
            }
        }
        result
    }
}
