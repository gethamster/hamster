//! Ambient brainstorm-to-thread offer and opt-in teammate loop-in
//! (features/slack-ambient-brainstorm-to-thread.md, b2f9c5f0).
//!
//! When two or more linked teammates brainstorm a new actionable idea in an ambient-enabled
//! channel and no existing thread or governing decision matched above threshold, Studio computes
//! up to 3 relevant teammates (filtered by project read access, excluding thread speakers) and
//! posts one compact Block Kit offer card in the Slack thread.
//!
//! Nobody outside the Slack thread is pinged until a linked member with thread-creation rights
//! explicitly clicks **Start & loop in**. Clicking **Start** creates a sandbox-free thread in
//! discussion/planning mode, runs the standard overlap check (144ffc24), subscribes the Slack
//! brainstorm speakers, and updates the Slack card in place.

use super::decide;
use crate::{
    AppState,
    chat::{Install, Message, SharedFile, worker},
    error::{AppError, AppResult},
    knowledge_files::graph,
    thread_conversation::{self, Entry, Reason, Subject},
    workspace::{self, CreateThread, overlap},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::{HashMap, HashSet};
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

/// Maximum suggested teammates shown on an offer card.
pub(crate) const MAX_SUGGESTIONS: usize = 3;
/// Button value prefix for offer card interactive actions.
pub(crate) const OFFER_VALUE_PREFIX: &str = "offer:";
/// Finished threads inspected when searching for related past thread owners.
const FINISHED_THREAD_POOL: i64 = 150;
/// Minimum overlap word score for a finished thread to suggest its owner.
const RELATED_THREAD_MIN_SCORE: f64 = 2.0;
/// Negative Slack reaction names that record a negative calibration label on an offer card.
const NEGATIVE_REACTIONS: &[&str] = &["-1", "thumbsdown", "mute", "no_bell"];

/// One linked human speaker in the Slack brainstorm thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Speaker {
    pub member_id: Uuid,
    pub external_user_id: String,
    pub name: String,
}

/// One suggested teammate to optionally loop in, with a transparent 1-line reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SuggestedTeammate {
    pub member_id: Uuid,
    pub name: String,
    pub reason: String,
}

/// Interactive button choice on an offer card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OfferAction {
    StartLoop,
    StartOnly,
    Dismiss,
}

impl OfferAction {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::StartLoop => "start_loop",
            Self::StartOnly => "start_only",
            Self::Dismiss => "dismiss",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "start_loop" => Some(Self::StartLoop),
            "start_only" => Some(Self::StartOnly),
            "dismiss" => Some(Self::Dismiss),
            _ => None,
        }
    }
}

/// Button value encoded on offer card buttons: `offer:<offer_id>:<action>`.
pub(crate) fn action_value(offer_id: Uuid, action: OfferAction) -> String {
    format!("{OFFER_VALUE_PREFIX}{offer_id}:{}", action.as_str())
}

/// A parsed click on a brainstorm-to-thread offer card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OfferClick {
    pub user: String,
    pub conversation: String,
    pub message_ts: String,
    pub offer_id: Uuid,
    pub action: OfferAction,
}

impl OfferClick {
    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"] != crate::chat::prompts::Click::KIND {
            return None;
        }
        let raw = envelope["value"].as_str()?;
        let rest = raw.strip_prefix(OFFER_VALUE_PREFIX)?;
        let (id_part, action_part) = rest.split_once(':')?;
        let offer_id = Uuid::parse_str(id_part).ok()?;
        let action = OfferAction::parse(action_part)?;
        Some(Self {
            user: envelope["user"].as_str()?.to_owned(),
            conversation: envelope["conversation"].as_str()?.to_owned(),
            message_ts: envelope["messageTs"].as_str()?.to_owned(),
            offer_id,
            action,
        })
    }
}

/// Pure local pre-filter for `offer_thread`: requires at least 2 distinct linked human speakers
/// and at least 30 meaningful tokens across the recent exchange.
pub(crate) fn meets_local_prefilter(linked_speaker_count: usize, conversation_text: &str) -> bool {
    linked_speaker_count >= decide::OFFER_MIN_SPEAKERS
        && graph::tokens(conversation_text).len() >= decide::OFFER_MIN_TOKENS
}

/// Full pre-filter check before asking the decision model for `offer_thread`:
/// - local speaker count (>= 2 linked human speakers) and meaningful tokens (>= 30)
/// - Slack thread has no linked Hamster thread (not an ask thread, not a thread-list parent)
/// - Slack thread has no prior `offer_thread` card (at most one per Slack thread, ever).
pub(crate) async fn eligible(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
    thread: &str,
    linked_speaker_count: usize,
    conversation_text: &str,
) -> AppResult<bool> {
    if !meets_local_prefilter(linked_speaker_count, conversation_text) {
        return Ok(false);
    }
    let blocked: bool = sqlx::query_scalar(
        "SELECT \
            EXISTS(SELECT 1 FROM chat_thread_offers WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3) \
         OR EXISTS(SELECT 1 FROM chat_asks WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3) \
         OR EXISTS(SELECT 1 FROM slack_thread_list_rows WHERE install_id=$1 AND channel_id=$2 AND parent_ts=$3)",
    )
    .bind(install)
    .bind(conversation)
    .bind(thread)
    .fetch_one(pool)
    .await?;
    Ok(!blocked)
}

/// Whether a Slack reaction name counts as negative feedback on an offer card.
/// Strips Slack skin-tone suffixes (e.g. `thumbsdown::skin-tone-3`).
pub(crate) fn is_negative_reaction(reaction: &str) -> bool {
    let base = reaction
        .trim()
        .trim_matches(':')
        .split("::")
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    NEGATIVE_REACTIONS.contains(&base.as_str())
}

/// Strips Slack user/link markup into readable plain text for draft title and brief distillation.
fn clean_slack_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &after[..end];
        if let Some((_, label)) = token.split_once('|') {
            out.push_str(label);
        } else if token.starts_with('@') || token.starts_with('#') || token.starts_with('!') {
            // Drop raw Slack user/channel IDs from the title/brief.
        } else {
            out.push_str(token);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    if let Some(space) = cut.rfind(' ')
        && space > max / 2
    {
        cut.truncate(space);
    }
    cut.trim_end_matches([' ', ',', ';', ':']).to_owned() + "…"
}

/// Deterministically distills a concise draft title (<= 80 chars) and a 1–2 sentence brief
/// (<= 300 chars) from the Slack brainstorm messages (`(speaker_name, raw_text)`).
pub(crate) fn distill_draft(messages: &[(String, String)]) -> (String, String) {
    let cleaned: Vec<String> = messages
        .iter()
        .map(|(_, text)| clean_slack_text(text))
        .filter(|t| !t.is_empty())
        .collect();
    if cleaned.is_empty() {
        return (
            "New idea from Slack brainstorm".into(),
            "Captured from a team discussion in Slack.".into(),
        );
    }
    // Prefer the first substantive sentence (>= 5 words) for the draft title.
    let title_source = cleaned
        .iter()
        .find(|line| line.split_whitespace().count() >= 5)
        .unwrap_or(&cleaned[0]);
    let first_sentence = title_source
        .split(['.', '!', '?', '\n'])
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(title_source.as_str());
    let title = truncate_chars(first_sentence, 80);

    // Combine the top two substantive messages into a 1–2 sentence brief.
    let mut brief_parts = Vec::new();
    for line in &cleaned {
        if line.split_whitespace().count() < 3 && cleaned.len() > 1 {
            continue;
        }
        let mut s = line.trim().to_owned();
        if !s.ends_with(['.', '!', '?']) {
            s.push('.');
        }
        brief_parts.push(s);
        if brief_parts.len() == 2 {
            break;
        }
    }
    if brief_parts.is_empty() {
        brief_parts.push(cleaned[0].clone());
    }
    let brief = truncate_chars(&brief_parts.join(" "), 300);
    (title, brief)
}

/// Pure ranking & filtering of teammate suggestions from the three sources:
/// 1. Authors/deciders of related accepted decisions/features in the same `applies_to` domain
/// 2. Owners of recently finished (`Done` / `Closed`) related threads
/// 3. Linked teammates explicitly named in the brainstorm who haven't spoken yet.
///
/// Excludes `excluded` (people already speaking in the Slack thread) and keeps only members in
/// `readable` (verified project read access). Deduplicates by `member_id` and caps at 3.
pub(crate) fn rank_suggestions(
    knowledge: Vec<SuggestedTeammate>,
    threads: Vec<SuggestedTeammate>,
    named: Vec<SuggestedTeammate>,
    excluded: &HashSet<Uuid>,
    readable: &HashSet<Uuid>,
) -> Vec<SuggestedTeammate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for candidate in knowledge.into_iter().chain(threads).chain(named) {
        if excluded.contains(&candidate.member_id)
            || !readable.contains(&candidate.member_id)
            || !seen.insert(candidate.member_id)
        {
            continue;
        }
        out.push(candidate);
        if out.len() == MAX_SUGGESTIONS {
            break;
        }
    }
    out
}

/// Finds linked teammates explicitly mentioned in `text` via Slack `<@U...>` mentions or by
/// display name (case-insensitive word-boundary match on full name or unique first name >= 3 chars).
pub(crate) fn find_named_teammates(
    text: &str,
    members: &[(Uuid, String, Option<String>)],
) -> Vec<SuggestedTeammate> {
    let lower_text = text.to_lowercase();
    let words: HashSet<&str> = lower_text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // Count first-name frequency so we only match unambiguous first names.
    let mut first_counts: HashMap<String, usize> = HashMap::new();
    for (_, name, _) in members {
        if let Some(first) = name.split_whitespace().next() {
            let key = first.to_lowercase();
            if key.chars().count() >= 3 {
                *first_counts.entry(key).or_default() += 1;
            }
        }
    }
    let mut matched = Vec::new();
    for (member_id, name, external_user_id) in members {
        let slack_pinged = external_user_id
            .as_deref()
            .is_some_and(|uid| !uid.is_empty() && text.contains(&format!("<@{uid}>")));
        let full_lower = name.trim().to_lowercase();
        let full_match = !full_lower.is_empty()
            && full_lower.contains(' ')
            && contains_phrase(&lower_text, &full_lower);
        let first_match = name
            .split_whitespace()
            .next()
            .map(str::to_lowercase)
            .is_some_and(|first| {
                first.chars().count() >= 3
                    && first_counts.get(&first).copied().unwrap_or(0) == 1
                    && words.contains(first.as_str())
            });
        if slack_pinged || full_match || first_match {
            matched.push(SuggestedTeammate {
                member_id: *member_id,
                name: name.clone(),
                reason: "mentioned in the brainstorm".into(),
            });
        }
    }
    matched
}

fn contains_phrase(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
        let after_idx = abs + needle.len();
        let after_ok = after_idx == haystack.len()
            || !haystack[after_idx..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric);
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

/// Computes up to 3 relevant teammates for a brainstorm in `project`, strictly filtered by
/// project read access and excluding anyone already speaking in the Slack thread.
pub(crate) async fn suggest_teammates(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    install: Uuid,
    conversation_text: &str,
    speakers: &[Speaker],
) -> AppResult<Vec<SuggestedTeammate>> {
    let excluded: HashSet<Uuid> = speakers.iter().map(|s| s.member_id).collect();
    // Load active org members with names and optional linked Slack user IDs.
    let member_rows: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT m.user_id, u.name, l.external_user_id \
         FROM memberships m \
         JOIN users u ON u.id = m.user_id \
         LEFT JOIN chat_links l ON l.install_id = $2 AND l.actor_id = m.user_id AND l.revoked_at IS NULL \
         WHERE m.org_id = $1 AND m.active AND authz_member_valid($1, m.user_id)",
    )
    .bind(org)
    .bind(install)
    .fetch_all(&state.pool)
    .await?;
    if member_rows.is_empty() {
        return Ok(Vec::new());
    }
    let all_ids: Vec<Uuid> = member_rows.iter().map(|(id, _, _)| *id).collect();
    let readable: HashSet<Uuid> = state
        .authz
        .filter_actors(org, project, all_ids.clone(), "read")
        .await?
        .into_iter()
        .collect();
    if readable.is_empty() {
        return Ok(Vec::new());
    }
    let names: HashMap<Uuid, String> = member_rows
        .iter()
        .map(|(id, name, _)| (*id, name.clone()))
        .collect();

    // (a) Authors/deciders of related accepted decisions/features in the same `applies_to` domain
    //     (filtered to documents readable by all active org members to prevent private title leaks).
    let knowledge =
        knowledge_owner_suggestions(state, org, project, &all_ids, conversation_text, &names)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "offer_thread knowledge teammate suggestions skipped");
                Vec::new()
            });

    // (b) Owners of recently finished (Done / Closed) related threads readable by all active
    //     org members (matching `ambient/retrieve.rs::thread_candidates` so restricted titles
    //     never leak onto a public Slack channel).
    let threads =
        finished_thread_owner_suggestions(state, org, project, &all_ids, conversation_text, &names)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "offer_thread finished-thread teammate suggestions skipped");
                Vec::new()
            });

    // (c) Linked teammates explicitly named in the brainstorm who haven't spoken yet.
    let linked_members: Vec<(Uuid, String, Option<String>)> = member_rows
        .into_iter()
        .filter(|(_, _, ext)| ext.is_some())
        .collect();
    let named = find_named_teammates(conversation_text, &linked_members);

    Ok(rank_suggestions(
        knowledge, threads, named, &excluded, &readable,
    ))
}

async fn knowledge_owner_suggestions(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    all_members: &[Uuid],
    conversation_text: &str,
    names: &HashMap<Uuid, String>,
) -> AppResult<Vec<SuggestedTeammate>> {
    let g = crate::knowledge_files::system_graph(state, project).await?;
    let hits = g.search(conversation_text, None, &[], 8);
    if hits.is_empty() {
        return Ok(Vec::new());
    }
    // Collect matching accepted decisions/features plus their `applies_to` domain keys.
    let mut domain_keys: HashSet<String> = HashSet::new();
    let mut doc_ids: Vec<(Uuid, String)> = Vec::new();
    let mut seen_docs: HashSet<Uuid> = HashSet::new();
    for (id, score) in &hits {
        if *score <= 0.0 {
            continue;
        }
        let summary = g.summary(*id);
        let standing = summary["standing"].as_str().unwrap_or_default();
        let kind = summary["type"].as_str().unwrap_or_default();
        if let Some(keys) = summary["appliesTo"].as_array() {
            for key in keys.iter().filter_map(Value::as_str) {
                let k = key.trim().to_lowercase();
                if !k.is_empty() {
                    domain_keys.insert(k);
                }
            }
        }
        if standing == "accepted"
            && (kind.eq_ignore_ascii_case("decision") || kind.eq_ignore_ascii_case("feature"))
            && seen_docs.insert(*id)
        {
            let title = summary["title"].as_str().unwrap_or_default().to_owned();
            doc_ids.push((*id, title));
        }
    }
    // Also pull other accepted decisions/features sharing the same `applies_to` domain.
    if !domain_keys.is_empty() && doc_ids.len() < 8 {
        for (id, node) in &g.nodes {
            if doc_ids.len() >= 8 {
                break;
            }
            if seen_docs.contains(id) || g.standing(*id) != "accepted" {
                continue;
            }
            let Some(concept) = node.concept.as_ref() else {
                continue;
            };
            if !(concept.kind.eq_ignore_ascii_case("decision")
                || concept.kind.eq_ignore_ascii_case("feature"))
            {
                continue;
            }
            let shares_domain = concept
                .applies_to
                .iter()
                .any(|k| domain_keys.contains(&k.trim().to_lowercase()));
            if shares_domain && seen_docs.insert(*id) {
                doc_ids.push((*id, concept.title.clone()));
            }
        }
    }
    if doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    // Keep only documents readable by every active org member so private knowledge titles
    // are never surfaced on a public channel offer card.
    let readable_docs = crate::knowledge_files::readable_by_all(
        state,
        org,
        project,
        all_members,
        doc_ids.iter().map(|(id, _)| *id).collect(),
    )
    .await?;
    doc_ids.retain(|(id, _)| readable_docs.contains(id));
    if doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let file_ids: Vec<Uuid> = doc_ids.iter().map(|(id, _)| *id).collect();
    // Pull deciders from `knowledge_file_acceptances` and explicit `deciders` metadata.
    let acceptance_rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT file_id, actor_id FROM knowledge_file_acceptances \
         WHERE project_id=$1 AND file_id = ANY($2) AND action='accept' \
         ORDER BY accepted_at DESC",
    )
    .bind(project)
    .bind(&file_ids)
    .fetch_all(&state.pool)
    .await?;
    let mut deciders_by_file: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (file_id, actor_id) in acceptance_rows {
        deciders_by_file.entry(file_id).or_default().push(actor_id);
    }

    let mut out = Vec::new();
    for (file_id, title) in doc_ids {
        let short_title = truncate_chars(&title, 60);
        // 1. Explicit deciders from graph frontmatter.
        let summary = g.summary(file_id);
        if let Some(deciders) = summary["deciders"].as_array() {
            for raw in deciders.iter().filter_map(Value::as_str) {
                if let Ok(uid) = Uuid::parse_str(raw)
                    && let Some(name) = names.get(&uid)
                {
                    out.push(SuggestedTeammate {
                        member_id: uid,
                        name: name.clone(),
                        reason: format!("owns decision \"{short_title}\""),
                    });
                }
            }
        }
        // 2. Acceptance actors from `knowledge_file_acceptances`.
        if let Some(actors) = deciders_by_file.get(&file_id) {
            for uid in actors {
                if let Some(name) = names.get(uid) {
                    out.push(SuggestedTeammate {
                        member_id: *uid,
                        name: name.clone(),
                        reason: format!("decided \"{short_title}\""),
                    });
                }
            }
        }
    }
    Ok(out)
}

async fn finished_thread_owner_suggestions(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    all_members: &[Uuid],
    conversation_text: &str,
    names: &HashMap<Uuid, String>,
) -> AppResult<Vec<SuggestedTeammate>> {
    // Recently finished non-private threads (Done/released/completed or explicitly Closed)
    // with their owners, filtered through `authz.filter_visible` across all active org members
    // so restricted-project or private titles never leak to a public Slack channel.
    let sql = format!(
        "SELECT r.id, t.title, t.brief, m.user_id \
         FROM resources r \
         JOIN workspace_threads t ON t.id = r.id \
         JOIN workspace_thread_members m ON m.thread_id = t.id AND m.role = 'owner' \
         LEFT JOIN thread_closeouts c ON c.thread_id = t.id \
         LEFT JOIN thread_closures k ON k.thread_id = t.id \
         LEFT JOIN team_work w ON w.thread_id = t.id \
         WHERE r.org_id = $1 AND r.project_id = $2 AND r.kind = 'thread' AND NOT r.private \
           AND (t.phase = 'released' OR c.kind = 'done' OR w.state = 'completed' OR ({closed_as}) IS NOT NULL) \
         ORDER BY r.updated_at DESC \
         LIMIT $3",
        closed_as = crate::workspace::lifecycle::closed_as_sql(),
    );
    let mut rows: Vec<(Uuid, String, String, Uuid)> = sqlx::query_as(&sql)
        .bind(org)
        .bind(project)
        .bind(FINISHED_THREAD_POOL)
        .fetch_all(&state.pool)
        .await?;
    if rows.is_empty() || all_members.is_empty() {
        return Ok(Vec::new());
    }
    let mut visible: HashSet<Uuid> = rows.iter().map(|(id, _, _, _)| *id).collect();
    for member in all_members {
        if visible.is_empty() {
            break;
        }
        let ids: Vec<Uuid> = visible.iter().copied().collect();
        visible = state
            .authz
            .filter_visible(*member, org, ids, "read")
            .await?
            .into_iter()
            .collect();
    }
    rows.retain(|(id, _, _, _)| visible.contains(id));
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let candidates: Vec<overlap::Candidate> = rows
        .iter()
        .map(|(id, title, brief, owner_id)| overlap::Candidate {
            thread: *id,
            title: title.clone(),
            brief: brief.clone(),
            private: false,
            owner: names.get(owner_id).map(|n| (*owner_id, n.clone())),
            state: "Done".into(),
            sessions: Vec::new(),
            decisions: Vec::new(),
            finished: true,
        })
        .collect();
    let recalled = overlap::recall(conversation_text, &candidates);
    let mut out = Vec::new();
    for hit in recalled {
        if hit.score < RELATED_THREAD_MIN_SCORE {
            continue;
        }
        let cand = &candidates[hit.index];
        if let Some((owner_id, name)) = &cand.owner {
            let short_title = truncate_chars(&cand.title, 60);
            out.push(SuggestedTeammate {
                member_id: *owner_id,
                name: name.clone(),
                reason: format!("owns related thread \"{short_title}\""),
            });
        }
    }
    Ok(out)
}

/// Inserts the offer row (enforcing at most one offer card per Slack thread via unique index),
/// posts the Block Kit card to Slack, and updates `chat_decisions.posted = true`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn post_offer(
    state: &AppState,
    install_id: Uuid,
    org: Uuid,
    project: Uuid,
    decision_id: Uuid,
    conversation: &str,
    thread: &str,
    speakers: &[Speaker],
    raw_messages: &[(String, String)],
) -> AppResult<()> {
    let conversation_text: String = raw_messages
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let (title, brief) = distill_draft(raw_messages);
    let suggestions = suggest_teammates(
        state,
        org,
        project,
        install_id,
        &conversation_text,
        speakers,
    )
    .await?;
    let offer_id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO chat_thread_offers(id,install_id,org_id,project_id,decision_id,conversation_id,thread_id,title,brief,speakers,suggestions) \
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT (install_id,conversation_id,thread_id) DO NOTHING",
    )
    .bind(offer_id)
    .bind(install_id)
    .bind(org)
    .bind(project)
    .bind(decision_id)
    .bind(conversation)
    .bind(thread)
    .bind(&title)
    .bind(&brief)
    .bind(json!(speakers))
    .bind(json!(suggestions))
    .execute(&state.pool)
    .await?
    .rows_affected()
        == 1;
    if !inserted {
        // Another worker already created an offer for this Slack thread.
        return Ok(());
    }
    let fallback = crate::chat::slack::offer_card_fallback(&title, &brief);
    let blocks = crate::chat::slack::offer_card_blocks(offer_id, &title, &brief, &suggestions);
    let post_result = match crate::chat::install(state, install_id).await? {
        Some(install) => {
            crate::chat::slack::api::post_blocks(
                &install.token,
                conversation,
                Some(thread),
                &fallback,
                blocks,
            )
            .await
        }
        None => Err(AppError::NotFound),
    };
    match post_result {
        Ok((_, message_ts)) => {
            sqlx::query(
                "UPDATE chat_thread_offers SET message_ts=$2, updated_at=now() WHERE id=$1",
            )
            .bind(offer_id)
            .bind(&message_ts)
            .execute(&state.pool)
            .await?;
            let detail = json!({
                "offerId": offer_id,
                "messageTs": message_ts,
                "title": title,
                "suggestions": suggestions.len(),
            });
            sqlx::query(
                "UPDATE chat_decisions SET posted=true, detail=detail||jsonb_build_object('post',$2::jsonb) WHERE id=$1",
            )
            .bind(decision_id)
            .bind(detail)
            .execute(&state.pool)
            .await?;
            tracing::info!(%install_id, %offer_id, suggestions = suggestions.len(), "ambient offer_thread card posted");
        }
        Err(error) => {
            tracing::warn!(%install_id, %offer_id, %error, "ambient offer_thread post failed");
            // Remove the unposted row? Keep it dismissed? Removing allows retry only if desired,
            // but keeping fail-closed (one attempt per thread) matches ambient restraint.
            sqlx::query(
                "UPDATE chat_thread_offers SET state='dismissed', updated_at=now() WHERE id=$1",
            )
            .bind(offer_id)
            .execute(&state.pool)
            .await?;
            let failure =
                json!({"failure": error.to_string().chars().take(500).collect::<String>()});
            sqlx::query(
                "UPDATE chat_decisions SET posted=false, detail=detail||jsonb_build_object('post',$2::jsonb) WHERE id=$1",
            )
            .bind(decision_id)
            .bind(failure)
            .execute(&state.pool)
            .await?;
        }
    }
    Ok(())
}

/// Records or updates a calibration label on `chat_decision_labels` (`faee83e1` §9).
pub(crate) async fn record_calibration_label(
    pool: &PgPool,
    decision_id: Uuid,
    label: &str,
    note: &str,
    actor_id: Option<Uuid>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO chat_decision_labels(decision_id,label,note,labelled_by) \
         VALUES($1,$2,$3,$4) \
         ON CONFLICT (decision_id) DO UPDATE SET label=EXCLUDED.label, note=EXCLUDED.note, labelled_by=EXCLUDED.labelled_by, labelled_at=now()",
    )
    .bind(decision_id)
    .bind(label)
    .bind(note)
    .bind(actor_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records negative calibration feedback when someone reacts with 👎 or 🔇 on an offer card.
pub(crate) async fn handle_reaction_feedback(
    pool: &PgPool,
    install_id: Uuid,
    conversation: &str,
    message_ts: &str,
    reaction: &str,
) -> AppResult<bool> {
    if !is_negative_reaction(reaction) {
        return Ok(false);
    }
    let decision_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT decision_id FROM chat_thread_offers \
         WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3",
    )
    .bind(install_id)
    .bind(conversation)
    .bind(message_ts)
    .fetch_optional(pool)
    .await?;
    let Some(decision_id) = decision_id else {
        return Ok(false);
    };
    let note = format!(
        "offer_reaction:{}",
        reaction.trim().chars().take(64).collect::<String>()
    );
    record_calibration_label(pool, decision_id, "not_helpful", &note, None).await?;
    Ok(true)
}

/// Records negative calibration feedback when a channel is muted within 1 hour of an `offer_thread`
/// card being posted in that channel.
pub(crate) async fn record_mute_feedback(
    pool: &PgPool,
    install_id: Uuid,
    conversation: &str,
) -> AppResult<u64> {
    let decisions: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM chat_decisions \
         WHERE install_id=$1 AND conversation_id=$2 \
           AND kind='ambient_engagement' AND suggested_mode='offer_thread' \
           AND posted AND created_at > now() - interval '1 hour'",
    )
    .bind(install_id)
    .bind(conversation)
    .fetch_all(pool)
    .await?;
    let mut count = 0;
    for decision_id in decisions {
        record_calibration_label(
            pool,
            decision_id,
            "not_helpful",
            "channel_muted_within_1h",
            None,
        )
        .await?;
        count += 1;
    }
    Ok(count)
}

/// Handles a button click on a brainstorm-to-thread offer card:
/// - Verifies the clicking user is a linked member with thread-creation rights on the project
///   (unlinked users receive an ephemeral link-account prompt).
/// - Atomically transitions the offer row from `open` -> `started` or `dismissed` so retries and
///   concurrent double-clicks are strictly idempotent.
/// - On Start: creates a sandbox-free Hamster thread, runs the overlap check (144ffc24), subscribes
///   the Slack brainstorm speakers, and if `StartLoop` was clicked, adds each suggested teammate
///   via `participant_added` on `thread_activity` (triggering one targeted webhook/DM notice).
/// - Updates the Slack card in place and records the calibration label.
pub(crate) async fn handle_click(
    state: &AppState,
    install: &Install,
    click: OfferClick,
    event_id: &str,
) -> AppResult<bool> {
    let message = Message {
        user: click.user.clone(),
        conversation: click.conversation.clone(),
        thread: click.message_ts.clone(),
        in_thread: true,
        text: String::new(),
        direct: install.provider.private_conversation(&click.conversation),
        mention: false,
        mentions_other: false,
        files: Vec::new(),
    };
    let row = sqlx::query(
        "SELECT o.id,o.org_id,o.project_id,o.decision_id,o.conversation_id,o.thread_id,o.message_ts,o.title,o.brief,o.speakers,o.suggestions,o.state,o.hamster_thread_id,o.acted_event_id,o.looped_in,i.workspace_id \
         FROM chat_thread_offers o \
         JOIN chat_installs i ON i.id = o.install_id \
         WHERE o.id=$1 AND o.install_id=$2",
    )
    .bind(click.offer_id)
    .bind(install.id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        worker::tell(
            install,
            &message,
            &format!("That {PRODUCT_NAME} thread offer is no longer available."),
        )
        .await?;
        return Ok(true);
    };

    let org_id: Uuid = row.get("org_id");
    let project_id: Uuid = row.get("project_id");
    let decision_id: Uuid = row.get("decision_id");
    let conversation_id: String = row.get("conversation_id");
    let slack_thread_id: String = row.get("thread_id");
    let card_ts: String = row
        .get::<Option<String>, _>("message_ts")
        .unwrap_or_else(|| click.message_ts.clone());
    let title: String = row.get("title");
    let brief: String = row.get("brief");
    let speakers: Vec<Speaker> = serde_json::from_value(row.get("speakers")).unwrap_or_default();
    let suggestions: Vec<SuggestedTeammate> =
        serde_json::from_value(row.get("suggestions")).unwrap_or_default();
    let current_state: String = row.get("state");
    let existing_thread: Option<Uuid> = row.get("hamster_thread_id");
    let acted_event_id: Option<String> = row.get("acted_event_id");
    let looped_in: Vec<SuggestedTeammate> =
        serde_json::from_value(row.get("looped_in")).unwrap_or_default();
    let workspace_id: String = row.get("workspace_id");

    // 1. Permission check: clicking user must be a linked Hamster member (unlinked users get an
    //    ephemeral link-account prompt via `active_link`) and able to start a thread in the project.
    //    The prompt goes in the card's thread, not under the card itself.
    let in_thread = Message {
        thread: slack_thread_id.clone(),
        ..message.clone()
    };
    let Some(active) = worker::active_link(state, install, &in_thread, None, false).await? else {
        return Ok(true);
    };
    if state
        .authz
        .check(active.actor_id, org_id, project_id, "create")
        .await
        .is_err()
    {
        worker::tell(
            install,
            &message,
            &format!(
                "You do not have permission to start a thread in this {PRODUCT_NAME} project. Ask a project admin for Contributor access."
            ),
        )
        .await?;
        return Ok(true);
    }

    // 2. Idempotency check if already settled: best-effort refresh the card so stale Start/Dismiss
    //    buttons are replaced with the settled state even if the original card update failed.
    if current_state != "open" {
        if current_state == "started" {
            if let Some(tid) = existing_thread {
                let thread_url = crate::system_mcp::links::thread(
                    state.config.origin().trim_end_matches('/'),
                    &tid.to_string(),
                );
                let looped_names: Vec<String> = looped_in.iter().map(|t| t.name.clone()).collect();
                let blocks = crate::chat::slack::offer_card_started_blocks(
                    &title,
                    &thread_url,
                    &looped_names,
                );
                if let Err(error) = crate::chat::slack::api::update_blocks(
                    &install.token,
                    &conversation_id,
                    &card_ts,
                    &format!("Started {PRODUCT_NAME} thread: {title}"),
                    blocks,
                )
                .await
                {
                    tracing::warn!(offer_id = %click.offer_id, %error, "could not refresh started offer card");
                }
            }
        } else {
            let blocks = crate::chat::slack::offer_card_dismissed_blocks(&title);
            if let Err(error) = crate::chat::slack::api::update_blocks(
                &install.token,
                &conversation_id,
                &card_ts,
                "Thread offer dismissed.",
                blocks,
            )
            .await
            {
                tracing::warn!(offer_id = %click.offer_id, %error, "could not refresh dismissed offer card");
            }
        }
        if acted_event_id.as_deref() == Some(event_id) {
            return Ok(true);
        }
        let notice = if current_state == "started" {
            if let Some(tid) = existing_thread {
                let url = crate::system_mcp::links::thread(
                    state.config.origin().trim_end_matches('/'),
                    &tid.to_string(),
                );
                format!("A {PRODUCT_NAME} thread was already started from this brainstorm: {url}")
            } else {
                format!("A {PRODUCT_NAME} thread was already started from this brainstorm.")
            }
        } else {
            "This thread offer was already dismissed.".to_owned()
        };
        worker::tell(install, &message, &notice).await?;
        return Ok(true);
    }

    // 3. Handle Dismiss ("Not now").
    if click.action == OfferAction::Dismiss {
        let claimed = sqlx::query(
            "UPDATE chat_thread_offers SET state='dismissed', acted_by=$2, acted_event_id=$3, updated_at=now() \
             WHERE id=$1 AND state='open'",
        )
        .bind(click.offer_id)
        .bind(active.actor_id)
        .bind(event_id)
        .execute(&state.pool)
        .await?
        .rows_affected()
            == 1;
        if !claimed {
            return Ok(true);
        }
        record_calibration_label(
            &state.pool,
            decision_id,
            "not_helpful",
            "offer_dismissed",
            Some(active.actor_id),
        )
        .await?;
        let blocks = crate::chat::slack::offer_card_dismissed_blocks(&title);
        if let Err(error) = crate::chat::slack::api::update_blocks(
            &install.token,
            &conversation_id,
            &card_ts,
            "Thread offer dismissed.",
            blocks,
        )
        .await
        {
            tracing::warn!(offer_id = %click.offer_id, %error, "could not update dismissed offer card");
        }
        return Ok(true);
    }

    // 4. Atomically claim the open offer AND create the thread inside one transaction so
    //    row-level locking prevents double creation while rolling back cleanly on failure.
    let external = crate::chat::audience::conversation_is_external(install, &conversation_id).await;
    let slack_link = slack_thread_permalink(&workspace_id, &conversation_id, &slack_thread_id);
    let idea = format!("{brief}\n\nSlack thread: {slack_link}");
    let mut tx = state.pool.begin().await?;
    let claimed = sqlx::query(
        "UPDATE chat_thread_offers SET state='started', acted_by=$2, acted_event_id=$3, updated_at=now() \
         WHERE id=$1 AND state='open'",
    )
    .bind(click.offer_id)
    .bind(active.actor_id)
    .bind(event_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        tx.rollback().await?;
        worker::tell(
            install,
            &message,
            &format!("A {PRODUCT_NAME} thread is already being started from this brainstorm."),
        )
        .await?;
        return Ok(true);
    }

    let thread_id = workspace::create_thread_in_tx(
        state,
        &mut tx,
        active.actor_id,
        CreateThread {
            org_id,
            project_id: Some(project_id),
            idea,
            operation_id: format!("slack-offer-{}", click.offer_id),
            attachment_ids: Vec::new(),
        },
        None,
        Some(&title),
    )
    .await?;

    // Subscribe all linked Slack brainstorm speakers as thread members + subscribers.
    for speaker in &speakers {
        if speaker.member_id == active.actor_id {
            continue;
        }
        let can_read = state
            .authz
            .filter_actors_in_tx(&mut tx, org_id, thread_id, vec![speaker.member_id], "read")
            .await?;
        if can_read.is_empty() {
            continue;
        }
        sqlx::query(
            "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'member') \
             ON CONFLICT (thread_id,user_id) DO NOTHING",
        )
        .bind(thread_id)
        .bind(speaker.member_id)
        .execute(&mut *tx)
        .await?;
        thread_conversation::subscribe(
            &mut tx,
            org_id,
            thread_id,
            &[speaker.member_id],
            Reason::Added,
        )
        .await?;
    }

    // If Start & loop in was clicked, add each readable suggested teammate via `participant_added`
    // on `thread_activity` (which dispatches one targeted notice via webhook or Slack DM card).
    let mut looped_in: Vec<SuggestedTeammate> = Vec::new();
    if click.action == OfferAction::StartLoop {
        for suggestion in &suggestions {
            if suggestion.member_id == active.actor_id {
                continue;
            }
            let can_read = state
                .authz
                .filter_actors_in_tx(
                    &mut tx,
                    org_id,
                    thread_id,
                    vec![suggestion.member_id],
                    "read",
                )
                .await?;
            if can_read.is_empty() {
                continue;
            }
            let added = sqlx::query(
                "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'member') \
                 ON CONFLICT (thread_id,user_id) DO NOTHING",
            )
            .bind(thread_id)
            .bind(suggestion.member_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1;
            if added {
                thread_conversation::record(
                    &mut tx,
                    Entry {
                        org: org_id,
                        project: Some(project_id),
                        thread: Some(thread_id),
                        actor: Some(active.actor_id),
                        kind: "participant_added",
                        subject: Some(Subject::Member(suggestion.member_id)),
                        addressed: vec![suggestion.member_id],
                        body: None,
                        data: json!({
                            "role": "member",
                            "reason": suggestion.reason,
                            "source": "slack_brainstorm",
                        }),
                        operation: format!(
                            "slack-offer-loop:{}:{}",
                            click.offer_id, suggestion.member_id
                        ),
                    },
                )
                .await?;
                thread_conversation::subscribe(
                    &mut tx,
                    org_id,
                    thread_id,
                    &[suggestion.member_id],
                    Reason::Added,
                )
                .await?;
                looped_in.push(suggestion.clone());
            }
        }
    }

    // The Slack thread becomes the thread's origin, as an ask's does (`worker::remember_deliveries`):
    // its live status card and review-worthy activity post there, and replies come back as
    // comments (`origin_mirror`, `worker::origin_comment`). The first origin of a Slack thread stays.
    sqlx::query(
        "INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,last_notice,origin_channel,origin_thread,external) \
         SELECT $1,$2,$3,$4 || ':' || $5,t.id,$7,ARRAY[$7]::uuid[],t.phase || ':' || t.revision,$4,$5,$8 \
         FROM workspace_threads t WHERE t.id=$6 ON CONFLICT DO NOTHING",
    )
    .bind(org_id)
    .bind(install.id)
    .bind(&workspace_id)
    .bind(&conversation_id)
    .bind(&slack_thread_id)
    .bind(thread_id)
    .bind(active.actor_id)
    .bind(external)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE chat_thread_offers SET hamster_thread_id=$2, looped_in=$3, updated_at=now() WHERE id=$1",
    )
    .bind(click.offer_id)
    .bind(thread_id)
    .bind(json!(looped_in))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ingest_offer_files(
        state,
        install,
        &active,
        org_id,
        project_id,
        click.offer_id,
        &conversation_id,
        &slack_thread_id,
        thread_id,
        &message,
    )
    .await;
    if let Err(error) =
        crate::chat::thread_list::ensure_origin_feed(state, install.id, active.actor_id, project_id)
            .await
    {
        tracing::warn!(%error, offer_id = %click.offer_id, "origin conversation feed not started yet");
    }

    // Run standard overlap check (144ffc24) — never fails the thread creation.
    let _ = Box::pin(overlap::check_thread(
        state,
        active.actor_id,
        org_id,
        thread_id,
    ))
    .await;

    // Record positive calibration label.
    let label_note = if click.action == OfferAction::StartLoop {
        "offer_started_with_loop_in"
    } else {
        "offer_started"
    };
    record_calibration_label(
        &state.pool,
        decision_id,
        "helpful",
        label_note,
        Some(active.actor_id),
    )
    .await?;

    // Update the Slack offer card in place with Open in Hamster link and looped-in names.
    let thread_url = crate::system_mcp::links::thread(
        state.config.origin().trim_end_matches('/'),
        &thread_id.to_string(),
    );
    let looped_names: Vec<String> = looped_in.iter().map(|t| t.name.clone()).collect();
    let blocks = crate::chat::slack::offer_card_started_blocks(&title, &thread_url, &looped_names);
    if let Err(error) = crate::chat::slack::api::update_blocks(
        &install.token,
        &conversation_id,
        &card_ts,
        &format!("Started {PRODUCT_NAME} thread: {title}"),
        blocks,
    )
    .await
    {
        tracing::warn!(offer_id = %click.offer_id, %error, "could not update started offer card");
    }

    Ok(true)
}

/// Deduplicates Slack file metadata persisted across ambient messages, preserving chronological
/// order and skipping malformed or empty file ids.
pub(crate) fn collect_deduped_files(rows: &[Value]) -> Vec<SharedFile> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        let Ok(files) = serde_json::from_value::<Vec<SharedFile>>(row.clone()) else {
            continue;
        };
        for file in files {
            let valid_id = (1..=32).contains(&file.id.len())
                && file.id.bytes().all(|byte| byte.is_ascii_alphanumeric());
            if !valid_id || !seen.insert(file.id.clone()) {
                continue;
            }
            out.push(file);
        }
    }
    out
}

/// Reads and deduplicates all Slack files persisted on ambient messages for this offer's Slack
/// thread, strictly scoped to `(install_id, conversation_id, thread_id)`.
async fn load_ambient_files(
    pool: &PgPool,
    install_id: Uuid,
    conversation_id: &str,
    thread_id: &str,
) -> AppResult<Vec<SharedFile>> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT files FROM chat_ambient_messages \
         WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3 \
         ORDER BY message_id ASC, event_id ASC",
    )
    .bind(install_id)
    .bind(conversation_id)
    .bind(thread_id)
    .fetch_all(pool)
    .await?;
    Ok(collect_deduped_files(&rows))
}

/// Ingests Slack files captured on ambient messages for `offer_id` into project media and attaches
/// them to the newly created Hamster `thread_id`. Degrades gracefully on any individual file
/// failure (non-image, oversized, expired, missing scope, or network error) so offer clicks and
/// thread creation never fail.
#[allow(clippy::too_many_arguments)]
async fn ingest_offer_files(
    state: &AppState,
    install: &Install,
    active: &worker::ActiveLink,
    org_id: Uuid,
    project_id: Uuid,
    offer_id: Uuid,
    conversation_id: &str,
    slack_thread_id: &str,
    thread_id: Uuid,
    click_message: &Message,
) {
    if active.org_id != org_id {
        tracing::warn!(
            %offer_id,
            install_id = %install.id,
            "ambient offer file ingestion skipped: actor org mismatch"
        );
        return;
    }
    let files =
        match load_ambient_files(&state.pool, install.id, conversation_id, slack_thread_id).await {
            Ok(files) if !files.is_empty() => files,
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(
                    %offer_id,
                    install_id = %install.id,
                    %error,
                    "could not load ambient Slack files for offer"
                );
                return;
            }
        };
    let grant =
        match worker::grant_for_project(state, install, click_message, active, project_id).await {
            Ok(Some(grant)) if grant.org_id == org_id && grant.project_id == project_id => grant,
            Ok(Some(_)) => {
                tracing::warn!(
                    %offer_id,
                    install_id = %install.id,
                    "ambient offer file ingestion skipped: grant scope mismatch"
                );
                return;
            }
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(
                    %offer_id,
                    install_id = %install.id,
                    %error,
                    "could not resolve project grant for ambient Slack file ingestion"
                );
                return;
            }
        };

    let mut media_ids: Vec<Uuid> = Vec::new();
    let mut fallback_links = String::new();
    let event_key = format!("offer-files-{offer_id}");
    for file in files {
        let single = Message {
            user: click_message.user.clone(),
            conversation: conversation_id.to_owned(),
            thread: slack_thread_id.to_owned(),
            in_thread: true,
            text: String::new(),
            direct: false,
            mention: false,
            mentions_other: false,
            files: vec![file.clone()],
        };
        match worker::ingest_slack_files(state, install, &grant, project_id, &single, &event_key)
            .await
        {
            Ok(ingested) => {
                if let Some(note) = ingested.note_only {
                    tracing::warn!(
                        %offer_id,
                        install_id = %install.id,
                        file_id = %file.id,
                        reason = note,
                        "ambient offer Slack file skipped"
                    );
                    if note == crate::chat::slack::files::NOTE_UNREADABLE
                        || note == crate::chat::slack::files::NOTE_SCOPE
                    {
                        break;
                    }
                    continue;
                }
                for id in ingested.media_ids {
                    if media_ids.len() >= crate::media::MAX_MESSAGE_MEDIA {
                        break;
                    }
                    if !media_ids.contains(&id) {
                        media_ids.push(id);
                    }
                }
                let link_text = ingested.text.trim();
                if !link_text.is_empty() {
                    if !fallback_links.is_empty() {
                        fallback_links.push('\n');
                    }
                    fallback_links.push_str(link_text);
                }
            }
            Err(error) => {
                tracing::warn!(
                    %offer_id,
                    install_id = %install.id,
                    file_id = %file.id,
                    %error,
                    "ambient offer Slack file ingestion failed; skipping file"
                );
            }
        }
    }

    if media_ids.is_empty() && fallback_links.is_empty() {
        return;
    }
    match worker::attach_slack_media_to_thread(
        state,
        install,
        &grant,
        thread_id,
        &event_key,
        &fallback_links,
        &media_ids,
    )
    .await
    {
        Ok(true) => {
            tracing::info!(
                %offer_id,
                %thread_id,
                media_count = media_ids.len(),
                has_fallback_links = !fallback_links.is_empty(),
                "attached ambient Slack files to created thread"
            );
        }
        Ok(false) => {
            tracing::warn!(
                %offer_id,
                %thread_id,
                "could not attach ambient Slack files: actor cannot comment on thread"
            );
        }
        Err(error) => {
            tracing::warn!(
                %offer_id,
                %thread_id,
                %error,
                "could not attach ambient Slack files to created thread"
            );
        }
    }
}

/// Builds a Slack thread archive link from workspace, channel, and thread timestamp.
fn slack_thread_permalink(workspace_id: &str, channel_id: &str, thread_ts: &str) -> String {
    let ts_digits = thread_ts.replace('.', "");
    if workspace_id.is_empty() {
        format!("https://slack.com/archives/{channel_id}/p{ts_digits}")
    } else {
        format!(
            "https://app.slack.com/client/{workspace_id}/{channel_id}/thread/{channel_id}-{thread_ts}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_prefilter_requires_two_linked_speakers_and_thirty_tokens() {
        let rich = "We should build an automated deployment rollback pipeline with canary health checks, structured telemetry metrics, database migration guards, alert thresholds, latency budgets, webhook dead-letter replay queues, audit logging, and clear operator recovery steps for production releases across all customer clusters.";
        assert!(graph::tokens(rich).len() >= 30);
        assert!(meets_local_prefilter(2, rich));
        assert!(meets_local_prefilter(3, rich));
        assert!(!meets_local_prefilter(1, rich));
        assert!(!meets_local_prefilter(0, rich));
        assert!(!meets_local_prefilter(
            2,
            "sounds good let us ship it tomorrow"
        ));
    }

    #[test]
    fn rank_suggestions_excludes_speakers_enforces_read_access_and_caps_at_three() {
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();
        let u3 = Uuid::new_v4();
        let u4 = Uuid::new_v4();
        let u5 = Uuid::new_v4();
        let u_speaker = Uuid::new_v4();
        let u_unreadable = Uuid::new_v4();

        let mk = |id, name: &str, reason: &str| SuggestedTeammate {
            member_id: id,
            name: name.into(),
            reason: reason.into(),
        };
        let knowledge = vec![
            mk(u_speaker, "Speaker", "owns decision A"),
            mk(u_unreadable, "Outsider", "owns decision B"),
            mk(u1, "Max Tuzzolino", "authored Slack ambient spec"),
            mk(u2, "Andrew Somervell", "decided webhook routing"),
        ];
        let threads = vec![
            mk(u1, "Max Tuzzolino", "owns related thread"), // duplicate of u1
            mk(u3, "Jane Doe", "owns related thread on Slack cards"),
        ];
        let named = vec![
            mk(u4, "Alex Kim", "mentioned in the brainstorm"),
            mk(u5, "Sam Lee", "mentioned in the brainstorm"),
        ];
        let excluded = HashSet::from([u_speaker]);
        let readable = HashSet::from([u1, u2, u3, u4, u5, u_speaker]);

        let ranked = rank_suggestions(knowledge, threads, named, &excluded, &readable);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].member_id, u1);
        assert_eq!(ranked[0].reason, "authored Slack ambient spec");
        assert_eq!(ranked[1].member_id, u2);
        assert_eq!(ranked[2].member_id, u3);
        assert!(!ranked.iter().any(|s| s.member_id == u_speaker));
        assert!(!ranked.iter().any(|s| s.member_id == u_unreadable));
    }

    #[test]
    fn find_named_teammates_matches_slack_mentions_full_names_and_unique_first_names() {
        let max = Uuid::new_v4();
        let andrew = Uuid::new_v4();
        let alex1 = Uuid::new_v4();
        let alex2 = Uuid::new_v4();
        let members = vec![
            (max, "Max Tuzzolino".into(), Some("UMAX".into())),
            (andrew, "Andrew Somervell".into(), Some("UANDREW".into())),
            (alex1, "Alex Kim".into(), Some("UALEX1".into())),
            (alex2, "Alex Chen".into(), Some("UALEX2".into())),
        ];
        let text = "Let's check with <@UMAX> and Andrew, plus Alex Chen on the webhook piece (not Alex alone).";
        let found = find_named_teammates(text, &members);
        let ids: Vec<Uuid> = found.iter().map(|s| s.member_id).collect();
        assert_eq!(ids, vec![max, andrew, alex2]);
    }

    #[test]
    fn offer_click_parses_all_three_actions() {
        let offer_id = Uuid::new_v4();
        for (action, expected) in [
            ("start_loop", OfferAction::StartLoop),
            ("start_only", OfferAction::StartOnly),
            ("dismiss", OfferAction::Dismiss),
        ] {
            let env = json!({
                "kind": crate::chat::prompts::Click::KIND,
                "user": "U123",
                "conversation": "C456",
                "messageTs": "1700000000.000100",
                "value": format!("offer:{offer_id}:{action}"),
            });
            let parsed = OfferClick::of(&env).expect("parses offer click");
            assert_eq!(parsed.offer_id, offer_id);
            assert_eq!(parsed.action, expected);
            assert_eq!(parsed.user, "U123");
        }
        let non_offer = json!({
            "kind": crate::chat::prompts::Click::KIND,
            "user": "U123",
            "conversation": "C456",
            "messageTs": "1700000000.000100",
            "value": format!("{offer_id}:accept"),
        });
        assert!(OfferClick::of(&non_offer).is_none());
    }

    #[test]
    fn negative_reactions_match_thumbsdown_and_mute_with_skin_tones() {
        assert!(is_negative_reaction("-1"));
        assert!(is_negative_reaction("thumbsdown"));
        assert!(is_negative_reaction("thumbsdown::skin-tone-4"));
        assert!(is_negative_reaction("mute"));
        assert!(is_negative_reaction("no_bell"));
        assert!(!is_negative_reaction("+1"));
        assert!(!is_negative_reaction("eyes"));
    }

    #[test]
    fn distill_draft_strips_slack_markup_and_bounds_length() {
        let msgs = vec![
            (
                "Alice".into(),
                "Hey <@U999>, we should add a retry queue for failed billing webhooks. See <https://example.com|the spec>.".into(),
            ),
            (
                "Bob".into(),
                "Agreed, let's persist dead-letter rows with exponential backoff and a manual replay button.".into(),
            ),
        ];
        let (title, brief) = distill_draft(&msgs);
        assert!(!title.contains("<@U999>"));
        assert!(title.len() <= 80);
        assert!(brief.contains("retry queue"));
        assert!(brief.contains("dead-letter"));
        assert!(brief.len() <= 300);
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_offer_eligible_enforces_one_per_thread_and_no_linked_thread()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("offer_eligible", |pool| async move {
            let (org, install_id) = crate::chat::worker::tests::install(&pool).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            let rich = "We should build an automated deployment rollback pipeline with canary health checks, structured telemetry metrics, database migration guards, alert thresholds, latency budgets, webhook dead-letter replay queues, audit logging, and clear operator recovery steps for production releases across all customer clusters.";

            assert!(eligible(&pool, install_id, "C1", "100.1", 2, rich).await?);
            // Single speaker blocked.
            assert!(!eligible(&pool, install_id, "C1", "100.1", 1, rich).await?);
            // Short text blocked.
            assert!(!eligible(&pool, install_id, "C1", "100.1", 2, "let us do this").await?);

            // Existing chat_thread_offers row blocks repeat offer in the same Slack thread forever.
            let dec_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,project_id) \
                 VALUES($1,$2,'C1','100.1','ev-1','ambient_engagement','decided',true,'offer_thread',true,$3)",
            )
            .bind(dec_id)
            .bind(install_id)
            .bind(project)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO chat_thread_offers(id,install_id,org_id,project_id,decision_id,conversation_id,thread_id,title,brief) \
                 VALUES($1,$2,$3,$4,$5,'C1','100.1','Draft','Brief')",
            )
            .bind(Uuid::new_v4())
            .bind(install_id)
            .bind(org)
            .bind(project)
            .bind(dec_id)
            .execute(&pool)
            .await?;
            assert!(!eligible(&pool, install_id, "C1", "100.1", 2, rich).await?);
            // Different thread in same channel is still eligible.
            assert!(eligible(&pool, install_id, "C1", "200.1", 2, rich).await?);

            // Existing thread-list parent blocks offer.
            sqlx::query(
                "INSERT INTO slack_thread_list_rows(install_id,resource_id,channel_id,parent_ts,parent_body_hash) \
                 VALUES($1,$2,'C1','200.1','hash')",
            )
            .bind(install_id)
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await?;
            assert!(!eligible(&pool, install_id, "C1", "200.1", 2, rich).await?);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_offer_clicks_and_calibration_labels_work_end_to_end() -> anyhow::Result<()> {
        use axum::{Json, Router, routing::post};
        use std::sync::{Arc, Mutex};

        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let rec = calls.clone();
        let mock_slack = Router::new().route(
            "/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                    let rec = rec.clone();
                    async move {
                        let parsed: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
                            let map: serde_json::Map<String, Value> =
                                url::form_urlencoded::parse(body.as_bytes())
                                    .map(|(k, v)| (k.into_owned(), json!(v.into_owned())))
                                    .collect();
                            Value::Object(map)
                        });
                        rec.lock().unwrap().push((method, parsed));
                        Json(json!({"ok": true, "channel": "C1", "ts": "999.1"}))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_slack).await;
        });
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
        }

        let result = studio_db::test_util::isolated("offer_clicks", |pool| {
            let calls = calls.clone();
            async move {
                use crate::system_mcp::events::tests as events;
                use crate::system_mcp::events::roleplay_eval;

                let state = events::state_for(pool.clone()).await?;
                let alice_grant = events::member(&state, "Alice Chan").await?;
                let bob_grant = roleplay_eval::teammate(&state, &alice_grant, "Bob Patel").await?;
                let max_grant =
                    roleplay_eval::teammate(&state, &alice_grant, "Max Tuzzolino").await?;
                let outsider_grant =
                    roleplay_eval::teammate(&state, &alice_grant, "Outsider").await?;
                let org = alice_grant.org_id;
                let project = alice_grant.project_id;
                let alice = alice_grant.actor_id;
                let bob = bob_grant.actor_id;
                let max = max_grant.actor_id;
                let outsider = outsider_grant.actor_id;

                // Revoke outsider's project read grants so they cannot read the thread.
                sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
                    .bind(org)
                    .bind(outsider)
                    .execute(&pool)
                    .await?;

                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,project_id,provider,workspace_id,workspace_name,app_user_id,token_reference,app_version,dm_prompts_enabled) \
                     VALUES($1,$2,$3,'slack','T1','Team','UBOT','token-ref',9,true)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;

                // Link alice and bob in Slack.
                for (grant, ext) in [(&alice_grant, "UALICE"), (&bob_grant, "UBOB")] {
                    sqlx::query(
                        "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                         VALUES($1,$2,$3,$4,$5)",
                    )
                    .bind(Uuid::new_v4())
                    .bind(install_id)
                    .bind(ext)
                    .bind(grant.actor_id)
                    .bind(grant.id)
                    .execute(&pool)
                    .await?;
                }

                let install = Install {
                    id: install_id,
                    provider: crate::chat::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: 9,
                    managed: true,
                };

                // Helper to insert a decision + open offer row.
                let seed_offer = |pool: PgPool, thread_ts: &'static str, ev: &'static str| async move {
                    let dec_id = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,project_id) \
                         VALUES($1,$2,'C1',$3,$4,'ambient_engagement','decided',true,'offer_thread',true,$5)",
                    )
                    .bind(dec_id)
                    .bind(install_id)
                    .bind(thread_ts)
                    .bind(ev)
                    .bind(project)
                    .execute(&pool)
                    .await?;
                    let offer_id = Uuid::new_v4();
                    let speakers = vec![
                        Speaker { member_id: alice, external_user_id: "UALICE".into(), name: "Alice Chan".into() },
                        Speaker { member_id: bob, external_user_id: "UBOB".into(), name: "Bob Patel".into() },
                    ];
                    let suggestions = vec![
                        SuggestedTeammate { member_id: max, name: "Max Tuzzolino".into(), reason: "authored Slack ambient spec".into() },
                        SuggestedTeammate { member_id: outsider, name: "Outsider".into(), reason: "should be filtered by read access".into() },
                    ];
                    sqlx::query(
                        "INSERT INTO chat_thread_offers(id,install_id,org_id,project_id,decision_id,conversation_id,thread_id,message_ts,title,brief,speakers,suggestions) \
                         VALUES($1,$2,$3,$4,$5,'C1',$6,$7,'Replay queue for webhooks','Persist failed webhooks with backoff.',$8,$9)",
                    )
                    .bind(offer_id)
                    .bind(install_id)
                    .bind(org)
                    .bind(project)
                    .bind(dec_id)
                    .bind(thread_ts)
                    .bind(format!("card-{thread_ts}"))
                    .bind(json!(speakers))
                    .bind(json!(suggestions))
                    .execute(&pool)
                    .await?;
                    anyhow::Ok((dec_id, offer_id))
                };

                // 1. Unlinked user clicking Start gets ephemeral link prompt; offer stays open.
                let (dec1, offer1) = seed_offer(pool.clone(), "10.1", "ev-o1").await?;
                handle_click(
                    &state,
                    &install,
                    OfferClick {
                        user: "UUNLINKED".into(),
                        conversation: "C1".into(),
                        message_ts: "card-10.1".into(),
                        offer_id: offer1,
                        action: OfferAction::StartLoop,
                    },
                    "act-unlinked",
                )
                .await?;
                let st: String =
                    sqlx::query_scalar("SELECT state FROM chat_thread_offers WHERE id=$1")
                        .bind(offer1)
                        .fetch_one(&pool)
                        .await?;
                assert_eq!(st, "open", "unlinked user must not mutate offer state");
                assert!(
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(m, _)| m == "chat.postEphemeral"),
                    "unlinked user must get an ephemeral link prompt"
                );

                // 2. Linked user clicks Start & loop in: creates sandbox-free thread, subscribes
                //    speakers, records participant_added for readable Max (NOT outsider), updates
                //    card in place, records positive calibration label.
                handle_click(
                    &state,
                    &install,
                    OfferClick {
                        user: "UALICE".into(),
                        conversation: "C1".into(),
                        message_ts: "card-10.1".into(),
                        offer_id: offer1,
                        action: OfferAction::StartLoop,
                    },
                    "act-start-loop",
                )
                .await?;
                let (st, tid): (String, Option<Uuid>) = sqlx::query_as(
                    "SELECT state, hamster_thread_id FROM chat_thread_offers WHERE id=$1",
                )
                .bind(offer1)
                .fetch_one(&pool)
                .await?;
                assert_eq!(st, "started");
                let tid = tid.expect("thread created");
                // Sandbox-free: phase stays 'discovery', no delivery started.
                let phase: String =
                    sqlx::query_scalar("SELECT phase FROM workspace_threads WHERE id=$1")
                        .bind(tid)
                        .fetch_one(&pool)
                        .await?;
                assert_eq!(phase, "discovery");
                // Speakers (alice, bob) + readable suggested teammate (max) are members; outsider is NOT.
                let members: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT user_id FROM workspace_thread_members WHERE thread_id=$1",
                )
                .bind(tid)
                .fetch_all(&pool)
                .await?;
                assert!(members.contains(&alice));
                assert!(members.contains(&bob));
                assert!(members.contains(&max));
                assert!(!members.contains(&outsider));
                // participant_added recorded on thread_activity for Max with reason.
                let added_reasons: Vec<Option<String>> = sqlx::query_scalar(
                    "SELECT data->>'reason' FROM thread_activity WHERE thread_id=$1 AND kind='participant_added'",
                )
                .bind(tid)
                .fetch_all(&pool)
                .await?;
                assert_eq!(
                    added_reasons,
                    vec![Some("authored Slack ambient spec".to_owned())]
                );
                // Positive calibration label recorded.
                let (lbl, note): (String, Option<String>) = sqlx::query_as(
                    "SELECT label, note FROM chat_decision_labels WHERE decision_id=$1",
                )
                .bind(dec1)
                .fetch_one(&pool)
                .await?;
                assert_eq!(lbl, "helpful");
                assert_eq!(note.as_deref(), Some("offer_started_with_loop_in"));
                // Card updated in place via chat.update.
                assert!(
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(m, b)| m == "chat.update" && b.to_string().contains("Open in Hamster")),
                    "card must be updated in place with Open in Hamster link"
                );

                // 3. Duplicate click on already-started offer is idempotent (no second thread).
                handle_click(
                    &state,
                    &install,
                    OfferClick {
                        user: "UBOB".into(),
                        conversation: "C1".into(),
                        message_ts: "card-10.1".into(),
                        offer_id: offer1,
                        action: OfferAction::StartLoop,
                    },
                    "act-dup",
                )
                .await?;
                let thread_count: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM workspace_threads")
                        .fetch_one(&pool)
                        .await?;
                assert_eq!(thread_count, 1, "second click must not create a duplicate thread");

                // 4. Start thread only: subscribes speakers, does NOT add suggested teammates.
                let (_dec2, offer2) = seed_offer(pool.clone(), "20.1", "ev-o2").await?;
                handle_click(
                    &state,
                    &install,
                    OfferClick {
                        user: "UALICE".into(),
                        conversation: "C1".into(),
                        message_ts: "card-20.1".into(),
                        offer_id: offer2,
                        action: OfferAction::StartOnly,
                    },
                    "act-start-only",
                )
                .await?;
                let tid2: Uuid = sqlx::query_scalar(
                    "SELECT hamster_thread_id FROM chat_thread_offers WHERE id=$1",
                )
                .bind(offer2)
                .fetch_one(&pool)
                .await?;
                let members2: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT user_id FROM workspace_thread_members WHERE thread_id=$1",
                )
                .bind(tid2)
                .fetch_all(&pool)
                .await?;
                assert!(members2.contains(&alice) && members2.contains(&bob));
                assert!(!members2.contains(&max), "Start thread only must not loop in suggestions");

                // 5. Not now: marks dismissed + records negative calibration label.
                let (dec3, offer3) = seed_offer(pool.clone(), "30.1", "ev-o3").await?;
                handle_click(
                    &state,
                    &install,
                    OfferClick {
                        user: "UALICE".into(),
                        conversation: "C1".into(),
                        message_ts: "card-30.1".into(),
                        offer_id: offer3,
                        action: OfferAction::Dismiss,
                    },
                    "act-dismiss",
                )
                .await?;
                let st3: String =
                    sqlx::query_scalar("SELECT state FROM chat_thread_offers WHERE id=$1")
                        .bind(offer3)
                        .fetch_one(&pool)
                        .await?;
                assert_eq!(st3, "dismissed");
                let lbl3: String = sqlx::query_scalar(
                    "SELECT label FROM chat_decision_labels WHERE decision_id=$1",
                )
                .bind(dec3)
                .fetch_one(&pool)
                .await?;
                assert_eq!(lbl3, "not_helpful");

                // 6. Negative reaction (👎) and channel mute within 1h record negative labels.
                let (dec4, _offer4) = seed_offer(pool.clone(), "40.1", "ev-o4").await?;
                assert!(
                    handle_reaction_feedback(&pool, install_id, "C1", "card-40.1", "thumbsdown")
                        .await?
                );
                let (lbl4, note4): (String, Option<String>) = sqlx::query_as(
                    "SELECT label, note FROM chat_decision_labels WHERE decision_id=$1",
                )
                .bind(dec4)
                .fetch_one(&pool)
                .await?;
                assert_eq!(lbl4, "not_helpful");
                assert_eq!(note4.as_deref(), Some("offer_reaction:thumbsdown"));

                let (dec5, _offer5) = seed_offer(pool.clone(), "50.1", "ev-o5").await?;
                crate::chat::channels::mute(&pool, install_id, "C1", None, None, "UALICE").await?;
                let (lbl5, note5): (String, Option<String>) = sqlx::query_as(
                    "SELECT label, note FROM chat_decision_labels WHERE decision_id=$1",
                )
                .bind(dec5)
                .fetch_one(&pool)
                .await?;
                assert_eq!(lbl5, "not_helpful");
                assert_eq!(note5.as_deref(), Some("channel_muted_within_1h"));

                // 7. finished_thread_owner_suggestions returns public Done/Closed thread owners
                //    and strictly excludes private threads so private titles never leak.
                let pub_done = Uuid::new_v4();
                let priv_done = Uuid::new_v4();
                for (tid, is_private, title, owner) in [
                    (pub_done, false, "Webhook routing and dead-letter retries", max),
                    (priv_done, true, "Secret webhook billing audit", bob),
                ] {
                    sqlx::query(
                        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) \
                         VALUES($1,$2,$3,$3,'thread',$4,$5)",
                    )
                    .bind(tid)
                    .bind(org)
                    .bind(project)
                    .bind(is_private)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,$2,'released')",
                    )
                    .bind(tid)
                    .bind(title)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
                    )
                    .bind(tid)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                }
                let names = HashMap::from([
                    (max, "Max Tuzzolino".to_owned()),
                    (bob, "Bob Patel".to_owned()),
                ]);
                let finished_sugs = finished_thread_owner_suggestions(
                    &state,
                    org,
                    project,
                    &[alice, bob, max],
                    "Let's build webhook routing and dead-letter retries for billing audit",
                    &names,
                )
                .await?;
                assert!(
                    finished_sugs.iter().any(|s| s.member_id == max),
                    "public finished thread owner must be suggested: {finished_sugs:?}"
                );
                assert!(
                    !finished_sugs.iter().any(|s| s.member_id == bob || s.reason.contains("Secret")),
                    "private finished thread must never leak: {finished_sugs:?}"
                );
                // Including an org member without project read access hides restricted threads too.
                let restricted_sugs = finished_thread_owner_suggestions(
                    &state,
                    org,
                    project,
                    &[alice, bob, max, outsider],
                    "Let's build webhook routing and dead-letter retries for billing audit",
                    &names,
                )
                .await?;
                assert!(
                    restricted_sugs.is_empty(),
                    "threads unreadable by any org member must not leak to public channels: {restricted_sugs:?}"
                );

                Ok(())
            }
        })
        .await;

        server.abort();
        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        result
    }

    #[test]
    fn collect_deduped_files_preserves_order_deduplicates_and_filters_invalid_ids() {
        let rows = vec![
            json!([
                {"id": "F01", "name": "first.png"},
                {"id": "", "name": "empty.png"},
                {"id": "bad id", "name": "bad.png"},
                {"id": "F02", "name": "second.png"}
            ]),
            json!([
                {"id": "F01", "name": "first-again.png"},
                {"id": "F03", "name": "third.png"}
            ]),
            json!("not-an-array"),
            json!([]),
        ];
        let deduped = collect_deduped_files(&rows);
        assert_eq!(
            deduped,
            vec![
                SharedFile {
                    id: "F01".into(),
                    name: "first.png".into(),
                },
                SharedFile {
                    id: "F02".into(),
                    name: "second.png".into(),
                },
                SharedFile {
                    id: "F03".into(),
                    name: "third.png".into(),
                },
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_offer_click_ingests_deduped_ambient_slack_files_and_degrades_gracefully()
    -> anyhow::Result<()> {
        use axum::{
            Json, Router,
            body::Bytes,
            extract::Path,
            http::StatusCode,
            routing::{get, post, put},
        };
        use std::sync::{Arc, Mutex};

        let png1 = crate::media::tests::png(64, 64);
        let png2 = crate::media::tests::png(48, 48);
        let pdf_bytes = b"%PDF-1.4\n%fake-pdf".to_vec();

        let requested_files: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let s3_objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let req_clone = requested_files.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");

        let base_for_info = base_url.clone();
        let png1_dl = png1.clone();
        let png2_dl = png2.clone();
        let pdf_dl = pdf_bytes.clone();
        let s3_put = s3_objects.clone();
        let s3_get = s3_objects.clone();
        let mock_slack = Router::new()
            .route(
                "/test-bucket/{*key}",
                put(move |Path(key): Path<String>, body: Bytes| {
                    let s3 = s3_put.clone();
                    async move {
                        s3.lock().unwrap().insert(key, body.to_vec());
                        (
                            StatusCode::OK,
                            [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                        )
                    }
                })
                .get(move |Path(key): Path<String>| {
                    let s3 = s3_get.clone();
                    async move {
                        match s3.lock().unwrap().get(&key).cloned() {
                            Some(bytes) => Ok((
                                StatusCode::OK,
                                [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                                bytes,
                            )),
                            None => Err(StatusCode::NOT_FOUND),
                        }
                    }
                }),
            )
            .route(
                "/files.info",
                post(move |body: String| {
                    let req_clone = req_clone.clone();
                    let base = base_for_info.clone();
                    async move {
                        let parsed: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
                            let map: serde_json::Map<String, Value> =
                                url::form_urlencoded::parse(body.as_bytes())
                                    .map(|(k, v)| (k.into_owned(), json!(v.into_owned())))
                                    .collect();
                            Value::Object(map)
                        });
                        let file_id = parsed["file"].as_str().unwrap_or_default().to_owned();
                        req_clone.lock().unwrap().push(file_id.clone());
                        match file_id.as_str() {
                            "FGOOD1" => Json(json!({
                                "ok": true,
                                "file": {
                                    "id": "FGOOD1",
                                    "name": "architecture.png",
                                    "permalink": "https://team.slack.com/files/U1/FGOOD1/architecture.png",
                                    "url_private_download": format!("{base}/download/FGOOD1")
                                }
                            })),
                            "FGOOD2" => Json(json!({
                                "ok": true,
                                "file": {
                                    "id": "FGOOD2",
                                    "name": "mockup.png",
                                    "permalink": "https://team.slack.com/files/U2/FGOOD2/mockup.png",
                                    "url_private_download": format!("{base}/download/FGOOD2")
                                }
                            })),
                            "FPDF1" => Json(json!({
                                "ok": true,
                                "file": {
                                    "id": "FPDF1",
                                    "name": "spec.pdf",
                                    "permalink": "https://team.slack.com/files/U1/FPDF1/spec.pdf",
                                    "url_private_download": format!("{base}/download/FPDF1")
                                }
                            })),
                            "FEXPIRED" => Json(json!({
                                "ok": false,
                                "error": "file_not_found"
                            })),
                            _ => Json(json!({"ok": false, "error": "file_not_found"})),
                        }
                    }
                }),
            )
            .route(
                "/download/{id}",
                get(move |Path(id): Path<String>| {
                    let png1_dl = png1_dl.clone();
                    let png2_dl = png2_dl.clone();
                    let pdf_dl = pdf_dl.clone();
                    async move {
                        match id.as_str() {
                            "FGOOD1" => (StatusCode::OK, png1_dl),
                            "FGOOD2" => (StatusCode::OK, png2_dl),
                            "FPDF1" => (StatusCode::OK, pdf_dl),
                            _ => (StatusCode::NOT_FOUND, Vec::new()),
                        }
                    }
                }),
            )
            .route(
                "/{method}",
                post(|| async { Json(json!({"ok": true, "channel": "C1", "ts": "999.1"})) }),
            );

        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_slack).await;
        });
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
        let prev_s3_bucket = std::env::var("SYSTEM_KNOWLEDGE_S3_BUCKET").ok();
        let prev_s3_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").ok();
        let prev_s3_sec = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &base_url);
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", &base_url);
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
        }

        let result = studio_db::test_util::isolated("offer_ambient_files", |pool| {
            let requested_files = requested_files.clone();
            async move {
                use crate::system_mcp::events::tests as events;

                let state = events::state_for(pool.clone()).await?;
                let alice_grant = events::member(&state, "Alice Chan").await?;
                let org = alice_grant.org_id;
                let project = alice_grant.project_id;
                let alice = alice_grant.actor_id;

                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,project_id,provider,workspace_id,workspace_name,app_user_id,token_reference,app_version,dm_prompts_enabled) \
                     VALUES($1,$2,$3,'slack','T1','Team','UBOT','token-ref',9,true)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'UALICE',$3,$4)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(alice)
                .bind(alice_grant.id)
                .execute(&pool)
                .await?;

                // Persist ambient messages via ambient::keep_for_test:
                // 1) Text + FGOOD1 + FPDF1 + FEXPIRED
                let msg1 = Message {
                    user: "UALICE".into(),
                    conversation: "C1".into(),
                    thread: "50.1".into(),
                    in_thread: false,
                    text: "Here is the architecture diagram and spec for our new queue".into(),
                    direct: false,
                    mention: false,
                    mentions_other: false,
                    files: vec![
                        SharedFile { id: "FGOOD1".into(), name: "architecture.png".into() },
                        SharedFile { id: "FPDF1".into(), name: "spec.pdf".into() },
                        SharedFile { id: "FEXPIRED".into(), name: "expired.png".into() },
                    ],
                };
                super::super::keep_for_test(&pool, install_id, "ev-f1", &msg1, "50.1").await?;

                // 2) Image-only file_share in the same thread with duplicate FGOOD1 + new FGOOD2
                let msg2 = Message {
                    user: "UBOB".into(),
                    conversation: "C1".into(),
                    thread: "50.1".into(),
                    in_thread: true,
                    text: String::new(),
                    direct: false,
                    mention: false,
                    mentions_other: false,
                    files: vec![
                        SharedFile { id: "FGOOD1".into(), name: "architecture.png".into() },
                        SharedFile { id: "FGOOD2".into(), name: "mockup.png".into() },
                    ],
                };
                super::super::keep_for_test(&pool, install_id, "ev-f2", &msg2, "50.2").await?;

                // 3) File in a DIFFERENT Slack thread (must NOT be ingested into this offer's thread)
                let msg_other = Message {
                    user: "UALICE".into(),
                    conversation: "C1".into(),
                    thread: "99.9".into(),
                    in_thread: true,
                    text: String::new(),
                    direct: false,
                    mention: false,
                    mentions_other: false,
                    files: vec![SharedFile { id: "FOTHER".into(), name: "other.png".into() }],
                };
                super::super::keep_for_test(&pool, install_id, "ev-f3", &msg_other, "99.9").await?;

                // Verify files column persisted on chat_ambient_messages (including image-only row)
                let stored_files: Value = sqlx::query_scalar(
                    "SELECT files FROM chat_ambient_messages WHERE install_id=$1 AND event_id='ev-f2'",
                )
                .bind(install_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(stored_files.as_array().map(Vec::len), Some(2));

                // Seed decision + open offer for thread 50.1
                let dec_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,project_id) \
                     VALUES($1,$2,'C1','50.1','ev-f2','ambient_engagement','decided',true,'offer_thread',true,$3)",
                )
                .bind(dec_id)
                .bind(install_id)
                .bind(project)
                .execute(&pool)
                .await?;
                let offer_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_thread_offers(id,install_id,org_id,project_id,decision_id,conversation_id,thread_id,message_ts,title,brief,speakers,suggestions) \
                     VALUES($1,$2,$3,$4,$5,'C1','50.1','card-50.1','New queue architecture','Captured from Slack brainstorm.','[]','[]')",
                )
                .bind(offer_id)
                .bind(install_id)
                .bind(org)
                .bind(project)
                .bind(dec_id)
                .execute(&pool)
                .await?;

                let install = Install {
                    id: install_id,
                    provider: crate::chat::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test-secret".into(),
                    app_version: 9,
                    managed: true,
                };

                handle_click(
                    &state,
                    &install,
                    OfferClick {
                        user: "UALICE".into(),
                        conversation: "C1".into(),
                        message_ts: "card-50.1".into(),
                        offer_id,
                        action: OfferAction::StartOnly,
                    },
                    "act-start-with-files",
                )
                .await?;

                // Thread created and offer marked started
                let (st, tid): (String, Option<Uuid>) = sqlx::query_as(
                    "SELECT state, hamster_thread_id FROM chat_thread_offers WHERE id=$1",
                )
                .bind(offer_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(st, "started");
                let tid = tid.expect("thread created despite expired/non-image files");

                // Dedupe + thread isolation verified on Slack files.info calls
                let asked = requested_files.lock().unwrap().clone();
                assert_eq!(asked, vec!["FGOOD1", "FPDF1", "FEXPIRED", "FGOOD2"]);

                // Both valid PNGs are stored as ready media and attached to the created thread
                let attached: Vec<(String, String)> = sqlx::query_as(
                    "SELECT m.caption, m.media_type FROM media_attachments a \
                     JOIN media m ON m.id = a.media_id \
                     WHERE a.target_kind='thread' AND a.target_id=$1 AND a.removed_at IS NULL AND m.state='ready' \
                     ORDER BY m.caption",
                )
                .bind(tid.to_string())
                .fetch_all(&pool)
                .await?;
                assert_eq!(
                    attached,
                    vec![
                        ("architecture.png".to_owned(), "image/png".to_owned()),
                        ("mockup.png".to_owned(), "image/png".to_owned()),
                    ]
                );

                // Non-image PDF degraded gracefully to a Slack permalink on the via=slack comment
                let comment_row: (Option<String>, Value) = sqlx::query_as(
                    "SELECT body, data FROM thread_activity WHERE thread_id=$1 AND kind='comment' LIMIT 1",
                )
                .bind(tid)
                .fetch_one(&pool)
                .await?;
                assert!(
                    comment_row
                        .0
                        .as_deref()
                        .unwrap_or_default()
                        .contains("https://team.slack.com/files/U1/FPDF1/spec.pdf")
                );
                assert_eq!(comment_row.1["via"], "slack");
                assert_eq!(comment_row.1["mediaIds"].as_array().map(Vec::len), Some(2));

                Ok(())
            }
        })
        .await;

        server.abort();
        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
            match prev_s3_ep {
                Some(v) => std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", v),
                None => std::env::remove_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT"),
            }
            match prev_s3_bucket {
                Some(v) => std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", v),
                None => std::env::remove_var("SYSTEM_KNOWLEDGE_S3_BUCKET"),
            }
            match prev_s3_key {
                Some(v) => std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", v),
                None => std::env::remove_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY"),
            }
            match prev_s3_sec {
                Some(v) => std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", v),
                None => std::env::remove_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY"),
            }
        }
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL"]
    async fn postgres_offer_settled_reclick_rerenders_stale_card_and_tells_user()
    -> anyhow::Result<()> {
        use axum::{Router, routing::post};
        use std::sync::{Arc, Mutex};

        let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let c_upd = calls.clone();
        let c_eph = calls.clone();
        let router = Router::new()
            .route(
                "/chat.update",
                post(move |body: String| {
                    let calls = c_upd.clone();
                    async move {
                        calls.lock().unwrap().push(("chat.update".into(), body));
                        r#"{"ok":true,"channel":"C1","ts":"card-1"}"#
                    }
                }),
            )
            .route(
                "/chat.postEphemeral",
                post(move |body: String| {
                    let calls = c_eph.clone();
                    async move {
                        calls
                            .lock()
                            .unwrap()
                            .push(("chat.postEphemeral".into(), body));
                        r#"{"ok":true,"message_ts":"2.1"}"#
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
        }

        let result = studio_db::test_util::isolated("offer_settled_reclick", |pool| {
            let calls = calls.clone();
            async move {
                use crate::system_mcp::events::tests as events;

                let state = events::state_for(pool.clone()).await?;
                let alice_grant = events::member(&state, "Alice Chan").await?;
                let org = alice_grant.org_id;
                let project = alice_grant.project_id;
                let actor = alice_grant.actor_id;
                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,project_id,provider,workspace_id,workspace_name,app_user_id,token_reference,app_version,dm_prompts_enabled) \
                     VALUES($1,$2,$3,'slack','T_OFFER','Offer Team','UBOT','ref',9,true)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'UALICE',$3,$4)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(actor)
                .bind(alice_grant.id)
                .execute(&pool)
                .await?;

                let dec_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,project_id) \
                     VALUES($1,$2,'C1','60.1','ev-1','ambient_engagement','decided',true,'offer_thread',true,$3)",
                )
                .bind(dec_id)
                .bind(install_id)
                .bind(project)
                .execute(&pool)
                .await?;

                let mut tx = pool.begin().await?;
                let started_thread_id = workspace::create_thread_in_tx(
                    &state,
                    &mut tx,
                    actor,
                    CreateThread {
                        org_id: org,
                        project_id: Some(project),
                        idea: "Queue redesign".into(),
                        operation_id: format!("test-offer-reclick-{}", Uuid::new_v4()),
                        attachment_ids: Vec::new(),
                    },
                    None,
                    Some("Queue redesign"),
                )
                .await?;
                tx.commit().await?;
                let started_offer_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_thread_offers(id,install_id,org_id,project_id,decision_id,conversation_id,thread_id,message_ts,title,brief,speakers,suggestions,state,hamster_thread_id,acted_event_id,looped_in) \
                     VALUES($1,$2,$3,$4,$5,'C1','60.1','card-60.1','Queue redesign','Brief','[]','[]','started',$6,'ev-first','[]')",
                )
                .bind(started_offer_id)
                .bind(install_id)
                .bind(org)
                .bind(project)
                .bind(dec_id)
                .bind(started_thread_id)
                .execute(&pool)
                .await?;

                let install = Install {
                    id: install_id,
                    provider: crate::chat::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test-secret".into(),
                    app_version: 9,
                    managed: true,
                };

                handle_click(
                    &state,
                    &install,
                    OfferClick {
                        user: "UALICE".into(),
                        conversation: "C1".into(),
                        message_ts: "card-60.1".into(),
                        offer_id: started_offer_id,
                        action: OfferAction::StartOnly,
                    },
                    "ev-second-reclick",
                )
                .await?;

                let recorded = calls.lock().unwrap().clone();
                assert!(
                    recorded.iter().any(|(m, b)| {
                        m == "chat.update"
                            && (b.contains("Queue+redesign") || b.contains("Queue redesign"))
                            && !b.contains("offer%3A")
                            && !b.contains("offer:")
                    }),
                    "settled re-click must re-render started card without Start/Dismiss buttons: {recorded:?}"
                );
                assert!(
                    recorded.iter().any(|(m, b)| {
                        m == "chat.postEphemeral"
                            && (b.contains("already+started") || b.contains("already started"))
                    }),
                    "settled re-click must also tell user: {recorded:?}"
                );
                Ok(())
            }
        })
        .await;

        server.abort();
        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        result
    }
}
