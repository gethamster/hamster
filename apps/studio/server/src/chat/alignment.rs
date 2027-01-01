//! Opt-in Slack Alignment / Decisions Channel for whole-team knowledge decision proposals.
//!
//! When a knowledge proposal targets the whole team (`deciders` empty, `"team"`, or all active
//! project approvers with `>= 2` approvers) and the project has an effective private alignment
//! channel configured, a direct hook alongside `unfurl::mark_dirty` records one open row in
//! `slack_alignment_cards`. `prompts::record` suppresses per-user Slack DMs via an O(1) SQL
//! `EXISTS` check on `slack_alignment_cards`.
//!
//! The worker posts one shared Block Kit decision card (after verifying channel health and the
//! strict restricted-project audience guard), mirrors plain thread replies as `knowledge.comment`
//! with `via: "slack"`, routes explicit `@Hamster` mentions to Chief with project + proposal
//! context pre-bound, enforces per-click `approve` authorization, and resolves the card in place.

use super::{Install, Message, audience, prompts, setup, slack, thread_list, worker};
use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::{self, okf},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use futures::stream::{self, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use studio_core::PRODUCT_NAME;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// Seconds before an in-flight Slack click claim on an alignment card is considered stale.
const PENDING_STALE_SECS: i64 = 120;
/// Maximum delivery attempts for posting an unposted alignment card.
const MAX_POST_ATTEMPTS: i32 = 5;
/// In-flight multi-pod claim lease duration (seconds) held in `detail.claimedUntil` while a pod
/// executes Slack HTTP I/O, preventing concurrent pods from double-posting or double-replying.
const CLAIM_LEASE_SECS: i64 = 30;
/// Grace window (seconds) before posting a newly published alignment card to Slack.
/// Team decisions are async visibility, not urgent — 60s catches both same-turn agent
/// create+accept and a human publishing + immediately self-accepting or fixing a quick typo.
const POST_GRACE_SECS: i64 = 60;
/// Window (seconds) after card creation during which an already-posted self-accepted card
/// with 0 replies is cleaned up via `chat.delete` instead of edited in place.
const SELF_ACCEPT_DELETE_WINDOW_SECS: i64 = 180;
/// Short TTL for cached `(install_id, channel_id)` health and membership checks in `post_next`.
const CHANNEL_HEALTH_TTL: Duration = Duration::from_secs(60);
/// Maximum characters for a revision change note / reason in a Slack alignment thread reply.
const MAX_DIFF_REASON_CHARS: usize = 240;
/// Maximum characters for an old/new proposal title in a Slack alignment thread reply.
const MAX_DIFF_TITLE_CHARS: usize = 120;
/// Maximum characters for a single Markdown section heading in a revision diff summary.
const MAX_DIFF_SECTION_CHARS: usize = 60;
/// Maximum number of changed Markdown sections listed explicitly before summarizing the remainder.
const MAX_DIFF_SECTIONS: usize = 5;
/// Maximum stored changed sections in `detail.revisionDiff` so the remainder count stays bounded.
const MAX_STORED_DIFF_SECTIONS: usize = 12;
/// Hard bound on the formatted Slack revision thread reply (well under Slack's 4,000-char limit).
const MAX_REVISION_REPLY_CHARS: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SectionDiff {
    heading: String,
    added: i64,
    removed: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RevisionDiff {
    #[serde(skip_serializing_if = "Option::is_none")]
    from_version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to_version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title_after: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sections: Vec<SectionDiff>,
    lines_added: i64,
    lines_removed: i64,
}

/// Exponential retry backoff (seconds) for transient Slack 429/5xx failures: 5s, 10s, 20s, 40s,
/// 80s... capped at 300s.
pub(crate) fn backoff_secs(attempts: i32) -> i64 {
    let shift = attempts.saturating_sub(1).clamp(0, 10) as u32;
    (5_i64 << shift).min(300)
}
/// Concurrency limit for Settings channel notice lookups.
const CHANNEL_NOTICE_CONCURRENCY: usize = 5;

/// The one-time intro of an alignment channel.
pub(crate) const ALIGNMENT_INTRO: &str = "alignment";
const FIRST_ATTACH_MESSAGE: &str = "This channel receives team-wide decision proposals from Hamster. Discuss in the thread, mention @Hamster to ask, or click Accept / Reject.";

/// Deterministic routing classification for a knowledge proposal's deciders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecisionAudience {
    /// Open to the whole team — eligible for the shared Alignment Channel.
    Team,
    /// Explicitly addressed to specific individual(s) — route via individual DMs.
    Targeted(Vec<Uuid>),
}

/// Pure, deterministic classifier for whether a knowledge proposal targets the whole team or
/// specific individual deciders.
///
/// Rules (evaluated in order):
/// 1. Empty `deciders` -> `Team`.
/// 2. Any entry equals `"team"` (trimmed, case-insensitive) -> `Team`.
/// 3. `project_approvers.len() >= 2` and every UUID in `project_approvers` is present in the
///    parsed decider UUIDs -> `Team`.
/// 4. Otherwise -> `Targeted(parsed_uuids)`.
pub(crate) fn classify_decision_audience(
    deciders: &[String],
    project_approvers: &HashSet<Uuid>,
) -> DecisionAudience {
    if deciders.is_empty() {
        return DecisionAudience::Team;
    }
    if deciders
        .iter()
        .any(|entry| entry.trim().eq_ignore_ascii_case("team"))
    {
        return DecisionAudience::Team;
    }
    let mut parsed: Vec<Uuid> = Vec::with_capacity(deciders.len());
    let mut parsed_set: HashSet<Uuid> = HashSet::with_capacity(deciders.len());
    for entry in deciders {
        if let Ok(id) = Uuid::parse_str(entry.trim())
            && parsed_set.insert(id)
        {
            parsed.push(id);
        }
    }
    if project_approvers.len() >= 2 && project_approvers.iter().all(|id| parsed_set.contains(id)) {
        return DecisionAudience::Team;
    }
    DecisionAudience::Targeted(parsed)
}

/// Active org members holding `approve` permission on `project_id` (mirrors
/// `audience::project_readers` with `'approve'`).
pub(crate) async fn project_approvers(
    pool: &PgPool,
    org_id: Uuid,
    project_id: Uuid,
) -> AppResult<HashSet<Uuid>> {
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT m.user_id \
         FROM memberships m \
         JOIN users u ON u.id = m.user_id \
         WHERE m.org_id = $1 AND m.active AND u.active \
           AND authz_permission_valid($1, m.user_id, $2, 'approve', false, ARRAY[]::uuid[]) \
         ORDER BY m.user_id \
         LIMIT 501",
    )
    .bind(org_id)
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

// ── Channel Configuration & Settings Routes ──────────────────────────────────────────────────────

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/chat/{provider}/alignment-channel",
        get(show).put(set),
    )
}

/// Saves send `channel` every time, `null` to turn it off, so a form that leaves it out or
/// misnames a field is refused instead of clearing the channel.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChannelInput {
    #[serde(deserialize_with = "Option::deserialize")]
    channel: Option<String>,
    #[serde(default)]
    project_channels: Option<Vec<ProjectChannelInput>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ProjectChannelMode {
    Default,
    Channel,
    Off,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectChannelInput {
    project_id: Uuid,
    mode: ProjectChannelMode,
    channel: Option<String>,
}

#[derive(Default, Deserialize)]
struct ShowQuery {
    #[serde(default)]
    refresh: bool,
}

pub(crate) async fn channel(pool: &PgPool, install: Uuid) -> AppResult<Option<String>> {
    let stored: Option<Option<String>> = sqlx::query_scalar(
        "SELECT alignment_channel FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install)
    .fetch_optional(pool)
    .await?;
    Ok(stored.flatten())
}

pub(crate) async fn project_channel_overrides(
    pool: &PgPool,
    install: Uuid,
) -> AppResult<Vec<(Uuid, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT pc.project_id, pc.channel_id \
         FROM slack_alignment_project_channels pc \
         JOIN projects p ON p.id = pc.project_id AND p.archived_at IS NULL \
         WHERE pc.install_id=$1 \
         ORDER BY p.name, p.id",
    )
    .bind(install)
    .fetch_all(pool)
    .await?)
}

/// Active org projects that are not readable by every active member. Those projects never inherit
/// the Default alignment channel; Settings shows that they need their own private channel.
async fn restricted_project_ids(state: &AppState, org_id: Uuid) -> AppResult<Vec<Uuid>> {
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects WHERE org_id=$1 AND archived_at IS NULL ORDER BY name, id",
    )
    .bind(org_id)
    .fetch_all(&state.pool)
    .await?;
    let mut restricted = Vec::new();
    for project_id in projects {
        let org_wide =
            audience::resource_permission_for_all_active_members(state, org_id, project_id, "read")
                .await?;
        if !org_wide {
            restricted.push(project_id);
        }
    }
    Ok(restricted)
}

/// Resolves the effective Slack alignment channel for one project on `install`.
/// Returns `None` when the project is missing/archived, explicitly overridden to Off (`NULL`),
/// inherits a `None` default channel, or is a restricted project (`!org_wide`) with no explicit
/// per-project channel row (restricted projects NEVER inherit the org-wide default channel).
pub(crate) async fn resolve_channel_for_project(
    pool: &PgPool,
    install: Uuid,
    default_channel: Option<&str>,
    project_id: Uuid,
    org_wide: bool,
) -> AppResult<Option<String>> {
    let row: Option<(bool, bool, Option<String>)> = sqlx::query_as(
        "SELECT p.archived_at IS NOT NULL, pc.project_id IS NOT NULL, pc.channel_id \
         FROM projects p \
         LEFT JOIN slack_alignment_project_channels pc \
           ON pc.install_id=$1 AND pc.project_id=p.id \
         WHERE p.id=$2",
    )
    .bind(install)
    .bind(project_id)
    .fetch_optional(pool)
    .await?;
    match row {
        None | Some((true, _, _)) => Ok(None),
        Some((false, true, overridden)) => Ok(overridden),
        Some((false, false, _)) if org_wide => Ok(default_channel.map(str::to_owned)),
        Some((false, false, _)) => Ok(None),
    }
}

/// Whether `channel_id` receives alignment cards from more than one active project on `install`.
async fn channel_serves_multiple_projects(
    pool: &PgPool,
    install: Uuid,
    org_id: Uuid,
    default_channel: Option<&str>,
    channel_id: &str,
) -> AppResult<bool> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) \
         FROM projects p \
         LEFT JOIN slack_alignment_project_channels pc \
           ON pc.install_id=$1 AND pc.project_id=p.id \
         WHERE p.org_id=$2 AND p.archived_at IS NULL \
           AND CASE WHEN pc.project_id IS NOT NULL THEN pc.channel_id ELSE $3 END = $4",
    )
    .bind(install)
    .bind(org_id)
    .bind(default_channel)
    .bind(channel_id)
    .fetch_one(pool)
    .await?;
    Ok(count > 1)
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Query(query): Query<ShowQuery>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install_id = thread_list::active_install(&state.pool, org, provider).await?;
    if query.refresh {
        slack::invalidate_private_channels(install_id);
        thread_list::invalidate_channel_notices(install_id);
        invalidate_health_cache_for_install(install_id);
    }
    let stored = channel(&state.pool, install_id).await?;
    let overrides = project_channel_overrides(&state.pool, install_id).await?;
    let mut token_refused = false;
    let mut unique_channels = Vec::new();
    let mut seen_channels = HashSet::new();
    if let Some(id) = stored.as_ref()
        && seen_channels.insert(id.clone())
    {
        unique_channels.push(id.clone());
    }
    for (_, ch) in &overrides {
        if let Some(id) = ch
            && seen_channels.insert(id.clone())
        {
            unique_channels.push(id.clone());
        }
    }
    let (options, options_error, notices) = match super::install(&state, install_id).await? {
        Some(install) => {
            let channels_fut = slack::private_channels_cached(install.id, &install.token);
            let notices_fut = async {
                let pairs: Vec<(String, (Option<String>, i64))> = stream::iter(unique_channels)
                    .map(|channel_id| {
                        let state = &state;
                        let install = &install;
                        async move {
                            let notice = thread_list::channel_notice_cached(
                                state,
                                install,
                                Some(&channel_id),
                            )
                            .await?;
                            AppResult::Ok((channel_id, notice))
                        }
                    })
                    .buffer_unordered(CHANNEL_NOTICE_CONCURRENCY)
                    .try_collect()
                    .await?;
                AppResult::Ok(pairs.into_iter().collect::<HashMap<_, _>>())
            };
            let (channels_res, notices_res) = tokio::join!(channels_fut, notices_fut);
            // A refused token marks the install, and Settings says so once on the install row.
            // Any other Slack refusal shows once, in plain words, and the saved channels still show.
            let (options, failed) = match channels_res {
                Ok(channels) => (
                    json!(
                        channels
                            .iter()
                            .map(|(id, name)| json!({"id": id, "name": name}))
                            .collect::<Vec<_>>()
                    ),
                    None,
                ),
                Err(error) => (json!([]), Some(error)),
            };
            let (notices, notices_failed) = match notices_res {
                Ok(notices) => (notices, None),
                Err(error) => (HashMap::new(), Some(error)),
            };
            let (failed, refused) =
                thread_list::channel_read_failures(&state, &install, failed, notices_failed)
                    .await?;
            token_refused = refused;
            (options, failed, notices)
        }
        None => (json!([]), None, HashMap::new()),
    };
    let (problem, unlinked) = stored
        .as_deref()
        .and_then(|id| notices.get(id).cloned())
        .unwrap_or((None, 0));
    let mut project_channels = Vec::with_capacity(overrides.len());
    for (project_id, ch) in overrides {
        match ch {
            Some(channel_id) => {
                let (p_problem, p_unlinked) =
                    notices.get(&channel_id).cloned().unwrap_or((None, 0));
                let mut entry = json!({
                    "projectId": project_id,
                    "mode": ProjectChannelMode::Channel,
                    "channel": channel_id,
                    "unlinked": p_unlinked,
                });
                if let Some(p_problem) = p_problem {
                    entry["problem"] = json!(p_problem);
                }
                project_channels.push(entry);
            }
            None => {
                project_channels.push(json!({
                    "projectId": project_id,
                    "mode": ProjectChannelMode::Off,
                    "channel": null,
                    "unlinked": 0,
                }));
            }
        }
    }
    let restricted_projects = restricted_project_ids(&state, org).await?;
    let mut body = json!({
        "channel": stored,
        "options": options,
        "unlinked": unlinked,
        "projectChannels": project_channels,
        "restrictedProjects": restricted_projects,
    });
    if token_refused {
        // Settings reloads the install row, which then shows the reconnect warning.
        body["tokenRefused"] = json!(true);
    }
    if let Some((error, action)) = options_error {
        body["optionsError"] = json!(error);
        if let Some(action) = action {
            body["optionsAction"] = json!(action);
        }
    }
    if let Some(problem) = problem {
        body["problem"] = json!(problem);
    }
    Ok(Json(body))
}

async fn set(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<ChannelInput>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install_id = thread_list::active_install(&state.pool, org, provider).await?;
    let chosen = thread_list::validate_channel_id(input.channel.as_deref())?;

    let mut normalized_overrides: Option<Vec<(Uuid, Option<String>)>> = None;
    if let Some(entries) = input.project_channels {
        let mut seen_projects = HashSet::new();
        let mut parsed = Vec::with_capacity(entries.len());
        for entry in entries {
            if !seen_projects.insert(entry.project_id) {
                return Err(AppError::Invalid(
                    "Choose at most one alignment channel override per project.".into(),
                ));
            }
            match entry.mode {
                ProjectChannelMode::Default => {}
                ProjectChannelMode::Off => parsed.push((entry.project_id, None)),
                ProjectChannelMode::Channel => {
                    let Some(ch) = thread_list::validate_channel_id(entry.channel.as_deref())?
                    else {
                        return Err(AppError::Invalid(
                            "Choose a private channel for each project override.".into(),
                        ));
                    };
                    parsed.push((entry.project_id, Some(ch)));
                }
            }
        }
        if !parsed.is_empty() {
            let requested_ids: Vec<Uuid> = parsed.iter().map(|(id, _)| *id).collect();
            let valid_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM projects \
                 WHERE org_id=$1 AND id=ANY($2) AND archived_at IS NULL",
            )
            .bind(org)
            .bind(&requested_ids)
            .fetch_one(&state.pool)
            .await?;
            if valid_count != requested_ids.len() as i64 {
                return Err(AppError::Invalid(
                    "Choose only active projects of this organization.".into(),
                ));
            }
        }
        normalized_overrides = Some(parsed);
    }

    let previous_default = channel(&state.pool, install_id).await?;
    let previous_overrides = project_channel_overrides(&state.pool, install_id).await?;
    let mut previous_channels: HashSet<String> = HashSet::new();
    if let Some(prev) = previous_default {
        previous_channels.insert(prev);
    }
    for (_, ch) in &previous_overrides {
        if let Some(ch) = ch {
            previous_channels.insert(ch.clone());
        }
    }

    let mut channels_to_validate: Vec<String> = Vec::new();
    let mut seen_channels: HashSet<String> = HashSet::new();
    if let Some(id) = &chosen
        && seen_channels.insert(id.clone())
    {
        channels_to_validate.push(id.clone());
    }
    if let Some(overrides) = &normalized_overrides {
        for (_, ch) in overrides {
            if let Some(id) = ch
                && seen_channels.insert(id.clone())
            {
                channels_to_validate.push(id.clone());
            }
        }
    }

    let install = if !channels_to_validate.is_empty() {
        let Some(install) = super::install(&state, install_id).await? else {
            return Err(AppError::NotFound);
        };
        for channel_id in &channels_to_validate {
            thread_list::validate_slack_list_channel(&state.pool, &install, channel_id).await?;
        }
        Some(install)
    } else {
        super::install(&state, install_id).await?
    };

    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "UPDATE chat_installs SET alignment_channel=$2, updated_at=now() \
         WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install_id)
    .bind(chosen.as_deref())
    .execute(&mut *tx)
    .await?;
    if let Some(overrides) = &normalized_overrides {
        sqlx::query("DELETE FROM slack_alignment_project_channels WHERE install_id=$1")
            .bind(install_id)
            .execute(&mut *tx)
            .await?;
        for (project_id, ch) in overrides {
            sqlx::query(
                "INSERT INTO slack_alignment_project_channels (install_id, project_id, channel_id) \
                 VALUES ($1, $2, $3)",
            )
            .bind(install_id)
            .bind(project_id)
            .bind(ch.as_deref())
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    invalidate_health_cache_for_install(install_id);

    if let Some(install) = &install {
        for channel_id in &channels_to_validate {
            if !previous_channels.contains(channel_id) {
                thread_list::post_channel_intro(
                    &state.pool,
                    install,
                    ALIGNMENT_INTRO,
                    channel_id,
                    FIRST_ATTACH_MESSAGE,
                )
                .await;
            }
        }
    }

    let saved_overrides = project_channel_overrides(&state.pool, install_id).await?;
    let project_channels: Vec<Value> = saved_overrides
        .into_iter()
        .map(|(project_id, ch)| match ch {
            Some(channel_id) => json!({
                "projectId": project_id,
                "mode": ProjectChannelMode::Channel,
                "channel": channel_id,
            }),
            None => json!({
                "projectId": project_id,
                "mode": ProjectChannelMode::Off,
                "channel": null,
            }),
        })
        .collect();
    Ok(Json(json!({
        "channel": chosen,
        "projectChannels": project_channels,
    })))
}

// ── O(1) DM Suppression Check ────────────────────────────────────────────────────────────────────

/// Single O(1) SQL `EXISTS` check used by `prompts::record` to suppress individual Slack DM
/// proposal cards once a shared Alignment Channel card has actually been posted (`message_ts IS NOT NULL`).
/// While a card is still unposted (`message_ts IS NULL`), `prompts::record` queues the DM row and
/// `prompts::post_next` holds it until the alignment card either posts (closing the DM) or fails
/// closed (releasing the DM so approvers are never silently dropped).
pub(crate) async fn has_posted_open_card(
    pool: &PgPool,
    install_id: Uuid,
    document_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM slack_alignment_cards \
             WHERE install_id=$1 AND document_id=$2 AND state='open' AND message_ts IS NOT NULL \
         )",
    )
    .bind(install_id)
    .bind(document_id)
    .fetch_one(pool)
    .await?)
}

/// Whether any open alignment card (posted or unposted) exists for `(install, document)`.
#[cfg(test)]
pub(crate) async fn has_open_card(
    pool: &PgPool,
    install_id: Uuid,
    document_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM slack_alignment_cards \
             WHERE install_id=$1 AND document_id=$2 AND state='open' \
         )",
    )
    .bind(install_id)
    .bind(document_id)
    .fetch_one(pool)
    .await?)
}

// ── Direct Hooks (Proposal Publish / Revise & Decision / Retire / Withdraw) ──────────────────────

/// Direct hook called right after `knowledge_files::publish()` commits.
/// Detects newly published or revised `proposed` documents (`v1 -> v2`) and withdrawn/removed
/// proposals, updating `slack_alignment_cards` synchronously so `prompts::record` sees the open
/// card immediately. Best-effort: logs errors and never fails the committed publication.
pub(crate) async fn on_files_published(
    state: &AppState,
    org_id: Uuid,
    project_id: Uuid,
    actor_id: Uuid,
    revision: Uuid,
    base: &[(Uuid, &str)],
    proposed: &[(Uuid, &str)],
) {
    if let Err(error) = on_files_published_inner(
        state, org_id, project_id, actor_id, revision, base, proposed,
    )
    .await
    {
        tracing::warn!(%error, %project_id, %revision, "alignment channel publish hook failed");
    }
}

async fn on_files_published_inner(
    state: &AppState,
    org_id: Uuid,
    project_id: Uuid,
    actor_id: Uuid,
    revision: Uuid,
    base: &[(Uuid, &str)],
    proposed: &[(Uuid, &str)],
) -> AppResult<()> {
    let base_by_id: HashMap<Uuid, &str> = base.iter().copied().collect();
    let proposed_by_id: HashMap<Uuid, &str> = proposed.iter().copied().collect();

    // 1. Detect withdrawn/removed proposals (was proposed in base, gone or no longer proposed).
    for &(id, old_content) in base {
        let was_proposed = okf::parse(old_content)
            .ok()
            .is_some_and(|c| c.status == Some(okf::Status::Proposed));
        if !was_proposed {
            continue;
        }
        let still_proposed = proposed_by_id
            .get(&id)
            .and_then(|content| okf::parse(content).ok())
            .is_some_and(|c| c.status == Some(okf::Status::Proposed));
        if !still_proposed {
            on_proposal_decided(
                &state.pool,
                org_id,
                project_id,
                id,
                Some(actor_id),
                "withdrawn",
                "",
            )
            .await;
        }
    }

    // 2. Collect newly published or revised proposed documents.
    let mut changed_proposals = Vec::new();
    for &(id, content) in proposed {
        let old_content = base_by_id.get(&id).copied();
        if old_content == Some(content) {
            continue;
        }
        let Ok(concept) = okf::parse(content) else {
            continue;
        };
        if concept.status != Some(okf::Status::Proposed) {
            continue;
        }
        let revises = concept.links.iter().any(|link| link.rel == okf::REVISES);
        changed_proposals.push((id, concept, revises, old_content, content));
    }
    if changed_proposals.is_empty() {
        return Ok(());
    }

    // 3. Find active Slack installs for this org that have an effective alignment channel for this project.
    let installs: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, alignment_channel \
         FROM chat_installs \
         WHERE org_id=$1 AND provider='slack' AND revoked_at IS NULL",
    )
    .bind(org_id)
    .fetch_all(&state.pool)
    .await?;
    if installs.is_empty() {
        return Ok(());
    }

    let org_wide =
        audience::resource_permission_for_all_active_members(state, org_id, project_id, "read")
            .await?;
    let mut targets: Vec<(Uuid, Option<String>, String)> = Vec::new();
    for (install_id, default_ch) in installs {
        if let Some(channel_id) = resolve_channel_for_project(
            &state.pool,
            install_id,
            default_ch.as_deref(),
            project_id,
            org_wide,
        )
        .await?
        {
            targets.push((install_id, default_ch, channel_id));
        }
    }
    if targets.is_empty() {
        return Ok(());
    }

    let approvers = project_approvers(&state.pool, org_id, project_id).await?;
    let actor_name: Option<String> = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
        .bind(actor_id)
        .fetch_optional(&state.pool)
        .await?;
    let project_name: Option<String> = sqlx::query_scalar("SELECT name FROM projects WHERE id=$1")
        .bind(project_id)
        .fetch_optional(&state.pool)
        .await?;
    let origin = super::public_origin(state);

    let mut woke = false;
    for (doc_id, concept, revises, old_content, new_content) in changed_proposals {
        match classify_decision_audience(&concept.deciders, &approvers) {
            DecisionAudience::Team => {
                let link = format!(
                    "{}/projects/{project_id}/knowledge/{doc_id}",
                    origin.trim_end_matches('/')
                );
                let thread_info = proposal_thread_info(&state.pool, doc_id, &origin).await?;
                let revision_diff = match old_content {
                    Some(old) => {
                        let versions =
                            proposal_revision_versions(&state.pool, org_id, doc_id, revision).await;
                        Some(build_revision_diff(old, new_content, versions))
                    }
                    None => None,
                };
                for (install_id, default_ch, channel_id) in &targets {
                    let multi_project = channel_serves_multiple_projects(
                        &state.pool,
                        *install_id,
                        org_id,
                        default_ch.as_deref(),
                        channel_id,
                    )
                    .await?;
                    let detail = build_card_detail(
                        &concept,
                        actor_id,
                        actor_name.as_deref(),
                        project_name.as_deref().filter(|_| multi_project),
                        &link,
                        thread_info.as_ref(),
                        revises,
                    );
                    upsert_open_card(
                        &state.pool,
                        *install_id,
                        project_id,
                        doc_id,
                        revision,
                        channel_id,
                        &detail,
                        actor_name.as_deref(),
                        revision_diff.as_ref(),
                    )
                    .await?;
                    woke = true;
                }
            }
            DecisionAudience::Targeted(_) => {
                // If revised from Team -> Targeted before posting, close any unposted open card.
                for (install_id, _, _) in &targets {
                    sqlx::query(
                        "UPDATE slack_alignment_cards \
                         SET state='closed', updated_at=now() \
                         WHERE install_id=$1 AND document_id=$2 AND state='open' AND message_ts IS NULL",
                    )
                    .bind(install_id)
                    .bind(doc_id)
                    .execute(&state.pool)
                    .await?;
                }
            }
        }
    }
    if woke {
        worker::wake_prompts();
    }
    Ok(())
}

/// Direct hook called alongside `unfurl::mark_dirty` when a proposal is decided, retired, or
/// withdrawn from any surface (Studio Web, MCP, or Slack).
/// Leaves cards with a non-stale `detail.pending` click lock untouched so hooks never clobber an
/// in-flight Slack button click.
pub(crate) async fn on_proposal_decided(
    pool: &PgPool,
    _org_id: Uuid,
    project_id: Uuid,
    document_id: Uuid,
    actor_id: Option<Uuid>,
    action: &str,
    rationale: &str,
) {
    if let Err(error) =
        on_proposal_decided_inner(pool, project_id, document_id, actor_id, action, rationale).await
    {
        tracing::warn!(%error, %project_id, %document_id, "alignment channel decision hook failed");
    }
}

async fn on_proposal_decided_inner(
    pool: &PgPool,
    project_id: Uuid,
    document_id: Uuid,
    actor_id: Option<Uuid>,
    action: &str,
    rationale: &str,
) -> AppResult<()> {
    // Close any unposted held proposal/review DM prompts FIRST so `prompts::post_next` can never
    // leak individual DMs to approvers during the sweep gap after an unposted alignment card closes.
    sqlx::query(
        "UPDATE chat_prompts \
         SET state = 'closed', updated_at = now() \
         WHERE target_id = $1 \
           AND kind IN ('proposal', 'review') \
           AND state = 'open' \
           AND message_ts IS NULL",
    )
    .bind(document_id)
    .execute(pool)
    .await?;

    let actor_name = match actor_id {
        Some(id) => {
            sqlx::query_scalar::<_, String>("SELECT name FROM users WHERE id=$1")
                .bind(id)
                .fetch_optional(pool)
                .await?
        }
        None => None,
    };
    let is_accept = matches!(
        action.trim().to_ascii_lowercase().as_str(),
        "accept" | "accepted"
    );
    let actor_id_str = actor_id.map(|id| id.to_string());
    let outcome = build_outcome_json(action, rationale, actor_name.as_deref(), None);
    let stale_before = chrono::Utc::now().timestamp() - PENDING_STALE_SECS;
    let updated = sqlx::query(
        "UPDATE slack_alignment_cards \
         SET state = CASE WHEN message_ts IS NULL THEN 'closed' ELSE 'settled' END, \
             detail = (detail - 'shown' - 'needsRefresh') \
                      || jsonb_build_object('outcome', $3::jsonb) \
                      || CASE WHEN message_ts IS NOT NULL \
                                   AND $5 \
                                   AND $6::text IS NOT NULL \
                                   AND detail->>'proposedById' = $6::text \
                                   AND created_at >= now() - make_interval(secs => $7) \
                              THEN jsonb_build_object('deleteIfEmpty', true) \
                              ELSE '{}'::jsonb \
                         END, \
             updated_at = now() \
         WHERE project_id = $1 AND document_id = $2 AND state = 'open' \
           AND (NOT detail ? 'pending' OR COALESCE((detail->'pending'->>'at')::bigint, 0) < $4)",
    )
    .bind(project_id)
    .bind(document_id)
    .bind(&outcome)
    .bind(stale_before)
    .bind(is_accept)
    .bind(actor_id_str.as_deref())
    .bind(SELF_ACCEPT_DELETE_WINDOW_SECS as f64)
    .execute(pool)
    .await?
    .rows_affected();
    if updated > 0 {
        worker::wake_prompts();
    }
    Ok(())
}

fn build_outcome_json(
    action: &str,
    rationale: &str,
    actor_name: Option<&str>,
    slack_user: Option<&str>,
) -> Value {
    let label = match action.trim().to_ascii_lowercase().as_str() {
        "accept" | "accepted" => "Accepted",
        "reject" | "rejected" => "Rejected",
        "retire" | "retired" => "Retired",
        _ => "Withdrawn",
    };
    let answer = if rationale.trim().is_empty() {
        label.to_owned()
    } else {
        format!("{label}: {}", rationale.trim())
    };
    let mut outcome = json!({
        "answer": answer,
        "at": chrono::Utc::now().timestamp(),
    });
    if let Some(name) = actor_name.map(str::trim).filter(|n| !n.is_empty()) {
        outcome["name"] = json!(name);
    }
    if let Some(user) = slack_user.map(str::trim).filter(|u| !u.is_empty()) {
        outcome["by"] = json!(user);
    }
    outcome
}

async fn proposal_thread_info(
    pool: &PgPool,
    doc_id: Uuid,
    origin: &str,
) -> AppResult<Option<(Uuid, String, String)>> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT wt.id, wt.title \
         FROM workspace_threads wt \
         JOIN thread_activity ta ON ta.thread_id = wt.id \
         WHERE ta.subject_kind = 'document' AND ta.subject_id = $1 \
         ORDER BY ta.created_at ASC \
         LIMIT 1",
    )
    .bind(doc_id.to_string())
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    Ok(row.map(|(id, title)| {
        let url = format!("{}/threads/{id}", origin.trim_end_matches('/'));
        (id, title, url)
    }))
}

fn build_card_detail(
    concept: &okf::Concept,
    proposer_id: Uuid,
    proposer_name: Option<&str>,
    project_name: Option<&str>,
    link: &str,
    thread_info: Option<&(Uuid, String, String)>,
    revises: bool,
) -> Value {
    let mut context = match proposer_name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => format!("For the team · proposed by {name}"),
        None => "For the team".to_owned(),
    };
    if let Some(project) = project_name.map(str::trim).filter(|n| !n.is_empty()) {
        context.push_str(&format!(" · {project}"));
    }
    let title = concept.title.trim().to_owned();
    let why = concept
        .rationale
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_owned);
    let mut card = json!({
        "kind": "decision",
        "context": context,
        "title": title,
        "body": title,
        "hint": "Reply in thread to discuss · mention @Hamster to ask",
    });
    if let Some(why) = why {
        card["why"] = json!(why);
    }
    let mut thread_url = None;
    if let Some((_, thread_title, url)) = thread_info {
        let trimmed = thread_title.trim();
        if !trimmed.is_empty() {
            card["thread"] = json!({"title": trimmed, "url": url});
        }
        thread_url = Some(url.clone());
    }
    let mut detail = json!({
        "decide": true,
        "text": format!("Team decision: {title}"),
        "link": link,
        "revises": revises,
        "proposedById": proposer_id.to_string(),
        "version": 1,
        "card": card,
    });
    if let Some(url) = thread_url {
        detail["threadUrl"] = json!(url);
    }
    detail
}

/// Looks up the recorded `(from, to)` version numbers from `thread_activity` for this
/// publication, if the proposal belongs to a workspace thread.
async fn proposal_revision_versions(
    pool: &PgPool,
    org_id: Uuid,
    doc_id: Uuid,
    revision: Uuid,
) -> Option<(u64, u64)> {
    let row: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT (data->>'from')::bigint, (data->>'to')::bigint \
         FROM thread_activity \
         WHERE org_id=$1 AND kind='revision' AND subject_kind='document' \
           AND subject_id=$2 AND data->>'revision'=$3 \
         ORDER BY created_at DESC \
         LIMIT 1",
    )
    .bind(org_id)
    .bind(doc_id.to_string())
    .bind(revision.to_string())
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    match row {
        Some((Some(from), Some(to))) if from > 0 && to > 0 => Some((from as u64, to as u64)),
        _ => None,
    }
}

fn line_diff_counts(old_text: &str, new_text: &str) -> (i64, i64) {
    fn count(text: &str) -> HashMap<&str, i64> {
        let mut counts = HashMap::<&str, i64>::new();
        for line in text.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
            *counts.entry(line).or_default() += 1;
        }
        counts
    }
    let before = count(old_text);
    let after = count(new_text);
    let added: i64 = after
        .iter()
        .map(|(line, n)| (n - before.get(line).copied().unwrap_or(0)).max(0))
        .sum();
    let removed: i64 = before
        .iter()
        .map(|(line, n)| (n - after.get(line).copied().unwrap_or(0)).max(0))
        .sum();
    (added, removed)
}

fn markdown_sections(body: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![(String::new(), String::new())];
    for line in body.lines() {
        // Level-1 heading is the document title, not a section.
        if line.starts_with("##") {
            out.push((
                line.trim_start_matches('#').trim().to_owned(),
                String::new(),
            ));
        } else if let Some(last) = out.last_mut() {
            last.1.push_str(line.trim_end());
            last.1.push('\n');
        }
    }
    out
}

fn document_title(text: &str) -> Option<String> {
    okf::parse(text)
        .ok()
        .map(|c| c.title.trim().to_owned())
        .filter(|t| !t.is_empty())
        .or_else(|| {
            text.lines()
                .find(|l| l.starts_with("# "))
                .map(|l| l[2..].trim().to_owned())
                .filter(|t| !t.is_empty())
        })
}

/// Computes a compact, serializable diff between a proposal's previous and new Markdown revisions.
fn build_revision_diff(old: &str, new: &str, versions: Option<(u64, u64)>) -> RevisionDiff {
    let body = |text: &str| {
        okf::split(text)
            .map(|(_, body)| body)
            .unwrap_or_else(|_| text.to_owned())
    };
    let (old_body, new_body) = (body(old), body(new));
    let (lines_added, lines_removed) = line_diff_counts(&old_body, &new_body);

    let old_sections = markdown_sections(&old_body);
    let new_sections = markdown_sections(&new_body);
    let mut sections = Vec::new();
    for (heading, text) in &new_sections {
        if heading.is_empty() {
            continue;
        }
        let prev = old_sections
            .iter()
            .find(|(h, _)| h == heading)
            .map(|(_, t)| t.as_str());
        if prev.map(str::trim) == Some(text.trim()) {
            continue;
        }
        let (mut added, removed) = line_diff_counts(prev.unwrap_or(""), text);
        if prev.is_none() && added == 0 && removed == 0 {
            added = 1;
        }
        if added > 0 || removed > 0 {
            sections.push(SectionDiff {
                heading: heading.clone(),
                added,
                removed,
            });
        }
    }
    for (heading, text) in &old_sections {
        if heading.is_empty() || new_sections.iter().any(|(h, _)| h == heading) {
            continue;
        }
        let (_, mut removed) = line_diff_counts(text, "");
        if removed == 0 {
            removed = 1;
        }
        sections.push(SectionDiff {
            heading: heading.clone(),
            added: 0,
            removed,
        });
    }
    sections.truncate(MAX_STORED_DIFF_SECTIONS);

    let (title_before, title_after) = (document_title(old), document_title(new));
    let (title_before, title_after) = if title_before != title_after {
        (title_before, title_after)
    } else {
        (None, None)
    };

    let reason = okf::change_note(new)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    RevisionDiff {
        from_version: versions.map(|(from, _)| from),
        to_version: versions.map(|(_, to)| to),
        reason,
        title_before,
        title_after,
        sections,
        lines_added,
        lines_removed,
    }
}

fn clean_single_line_mrkdwn(raw: &str, max_chars: usize) -> String {
    let stripped = slack::markdown::strip_quote_indents(raw);
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let bounded = slack::cut(&collapsed, max_chars);
    slack::escaped(&bounded)
}

/// Formats the Slack thread reply posted after an Alignment card is refreshed in place.
/// Always quote-free (`find_quote_indent == None`) and gracefully falls back when prior
/// revision diff metadata is unavailable.
fn format_revision_reply(detail: &Value) -> String {
    let name = detail["updatedByName"]
        .as_str()
        .map(|n| clean_single_line_mrkdwn(n, 80))
        .filter(|n| !n.is_empty());

    let diff: Option<RevisionDiff> = detail
        .get("revisionDiff")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok());

    let Some(diff) = diff else {
        return match name {
            Some(name) => format!("*Proposal updated by {name}.*"),
            None => "*Proposal updated.*".to_owned(),
        };
    };

    let mut lines: Vec<String> = Vec::new();
    let mut header = match name {
        Some(name) => format!("*Proposal updated by {name}*"),
        None => "*Proposal updated*".to_owned(),
    };
    if let (Some(from), Some(to)) = (diff.from_version, diff.to_version) {
        header.push_str(&format!(" (v{from} → v{to})"));
    }
    lines.push(header);

    if let Some(reason) = diff
        .reason
        .as_deref()
        .map(|r| clean_single_line_mrkdwn(r, MAX_DIFF_REASON_CHARS))
        .filter(|r| !r.is_empty())
    {
        lines.push(format!("Reason: {reason}"));
    }

    if let (Some(before), Some(after)) = (
        diff.title_before
            .as_deref()
            .map(|t| clean_single_line_mrkdwn(t, MAX_DIFF_TITLE_CHARS))
            .filter(|t| !t.is_empty()),
        diff.title_after
            .as_deref()
            .map(|t| clean_single_line_mrkdwn(t, MAX_DIFF_TITLE_CHARS))
            .filter(|t| !t.is_empty()),
    ) && before != after
    {
        lines.push(format!("Title: {before} → {after}"));
    }

    if !diff.sections.is_empty() {
        let mut parts: Vec<String> = diff
            .sections
            .iter()
            .take(MAX_DIFF_SECTIONS)
            .map(|section| {
                let heading = clean_single_line_mrkdwn(&section.heading, MAX_DIFF_SECTION_CHARS);
                format!("{heading} (+{} / −{})", section.added, section.removed)
            })
            .collect();
        let remaining = diff.sections.len().saturating_sub(MAX_DIFF_SECTIONS);
        if remaining > 0 {
            parts.push(format!("and {remaining} more"));
        }
        lines.push(format!("Changed: {}", parts.join(", ")));
    } else if diff.lines_added > 0 || diff.lines_removed > 0 {
        lines.push(format!(
            "Changed: (+{} / −{} lines)",
            diff.lines_added, diff.lines_removed
        ));
    }

    if let Some(url) = detail["link"]
        .as_str()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        lines.push(format!("<{url}|Open in {PRODUCT_NAME}>"));
    }

    slack::cut(&lines.join("\n"), MAX_REVISION_REPLY_CHARS)
}

#[allow(clippy::too_many_arguments)]
async fn upsert_open_card(
    pool: &PgPool,
    install_id: Uuid,
    project_id: Uuid,
    document_id: Uuid,
    asked_revision: Uuid,
    channel_id: &str,
    detail: &Value,
    updated_by_name: Option<&str>,
    revision_diff: Option<&RevisionDiff>,
) -> AppResult<Uuid> {
    let existing: Option<(Uuid, Option<String>, Value)> = sqlx::query_as(
        "SELECT id, message_ts, detail \
         FROM slack_alignment_cards \
         WHERE install_id=$1 AND document_id=$2 AND state='open'",
    )
    .bind(install_id)
    .bind(document_id)
    .fetch_optional(pool)
    .await?;

    if let Some((id, message_ts, old_detail)) = existing {
        let mut merged = detail.clone();
        if let Some(proposed_by) = old_detail.get("proposedById").filter(|v| !v.is_null()) {
            merged["proposedById"] = proposed_by.clone();
        }
        if let Some(pending) = old_detail.get("pending") {
            merged["pending"] = pending.clone();
        }
        if let Some(has_replies) = old_detail.get("hasReplies") {
            merged["hasReplies"] = has_replies.clone();
        }
        let prev_version = old_detail["version"].as_u64().unwrap_or(1);
        let next_version = revision_diff
            .and_then(|d| d.to_version)
            .unwrap_or(prev_version + 1);
        merged["version"] = json!(next_version);
        if message_ts.is_some() {
            merged["needsRefresh"] = json!(true);
            if let Some(name) = updated_by_name.map(str::trim).filter(|n| !n.is_empty()) {
                merged["updatedByName"] = json!(name);
            }
            if let Some(diff) = revision_diff {
                let mut diff = diff.clone();
                if diff.from_version.is_none() || diff.to_version.is_none() {
                    diff.from_version = Some(prev_version);
                    diff.to_version = Some(next_version);
                }
                if let Ok(val) = serde_json::to_value(&diff) {
                    merged["revisionDiff"] = val;
                }
            }
        }
        sqlx::query(
            "UPDATE slack_alignment_cards \
             SET asked_revision = $2, \
                 detail = CASE WHEN message_ts IS NULL \
                               THEN $3 || jsonb_build_object('nextAttemptAt', to_jsonb(now() + make_interval(secs => $4))) \
                               ELSE ($3 - 'nextAttemptAt') || jsonb_build_object('needsRefresh', true) \
                          END, \
                 updated_at = now() \
             WHERE id = $1 AND state = 'open'",
        )
        .bind(id)
        .bind(asked_revision)
        .bind(&merged)
        .bind(POST_GRACE_SECS as f64)
        .execute(pool)
        .await?;
        return Ok(id);
    }

    let id = Uuid::new_v4();
    let returned: Uuid = sqlx::query_scalar(
        "INSERT INTO slack_alignment_cards \
             (id, install_id, project_id, document_id, asked_revision, channel_id, detail) \
         VALUES ( \
             $1, $2, $3, $4, $5, $6, \
             $7 || jsonb_build_object('nextAttemptAt', to_jsonb(now() + make_interval(secs => $8))) \
         ) \
         ON CONFLICT (install_id, document_id) WHERE state = 'open' \
         DO UPDATE SET asked_revision = EXCLUDED.asked_revision, \
                       detail = ( \
                           CASE WHEN slack_alignment_cards.message_ts IS NOT NULL \
                                THEN (EXCLUDED.detail - 'nextAttemptAt') || jsonb_build_object('needsRefresh', true) \
                                ELSE EXCLUDED.detail \
                           END \
                       ) || CASE WHEN slack_alignment_cards.detail ? 'proposedById' \
                                 THEN jsonb_build_object('proposedById', slack_alignment_cards.detail->'proposedById') \
                                 ELSE '{}'::jsonb \
                            END, \
                       updated_at = now() \
         RETURNING id",
    )
    .bind(id)
    .bind(install_id)
    .bind(project_id)
    .bind(document_id)
    .bind(asked_revision)
    .bind(channel_id)
    .bind(detail)
    .bind(POST_GRACE_SECS as f64)
    .fetch_one(pool)
    .await?;
    Ok(returned)
}

// ── Worker Health Cache & Strict Audience Guard ──────────────────────────────────────────────────

#[derive(Clone)]
struct CachedChannelHealth {
    checked_at: Instant,
    stop: Option<thread_list::ChannelStop>,
    /// Verified closed private linked actors (`None` if public, oversized, or contains an unlinked human).
    closed_linked_actors: Option<Vec<Uuid>>,
    /// Linked actors present in the channel (even if unlinked humans are also present, for org-wide projects).
    any_linked_actors: Vec<Uuid>,
}

static HEALTH_CACHE: LazyLock<Mutex<HashMap<(Uuid, String), CachedChannelHealth>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn invalidate_health_cache_for_install(install_id: Uuid) {
    if let Ok(mut cache) = HEALTH_CACHE.lock() {
        cache.retain(|(id, _), _| *id != install_id);
    }
}

#[cfg(test)]
pub(crate) fn clear_health_cache() {
    if let Ok(mut cache) = HEALTH_CACHE.lock() {
        cache.clear();
    }
}

async fn channel_health_cached(
    state: &AppState,
    install: &Install,
    channel_id: &str,
) -> AppResult<CachedChannelHealth> {
    let key = (install.id, channel_id.to_owned());
    if let Ok(cache) = HEALTH_CACHE.lock()
        && let Some(entry) = cache.get(&key)
        && entry.checked_at.elapsed() < CHANNEL_HEALTH_TTL
    {
        return Ok(entry.clone());
    }

    let stop = thread_list::channel_stopped(&install.token, channel_id).await?;
    let (closed_linked_actors, any_linked_actors) = if stop.is_some() {
        (None, Vec::new())
    } else {
        let closed =
            audience::private_linked_actors_verified_closed(state, install, channel_id).await?;
        let any_linked = if let Some(ref actors) = closed {
            actors.clone()
        } else if let Some(ids) = install
            .provider
            .closed_private_members(install, channel_id, audience::MAX_MEMBERS)
            .await?
        {
            let non_app: Vec<String> = ids
                .into_iter()
                .filter(|id| id != &install.app_user_id)
                .collect();
            audience::linked_actors(state, install.id, &non_app)
                .await?
                .into_values()
                .collect()
        } else {
            Vec::new()
        };
        (closed, any_linked)
    };

    let entry = CachedChannelHealth {
        checked_at: Instant::now(),
        stop,
        closed_linked_actors,
        any_linked_actors,
    };
    if let Ok(mut cache) = HEALTH_CACHE.lock() {
        cache.insert(key, entry.clone());
    }
    Ok(entry)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AudienceVerdict {
    Allow,
    Stopped(thread_list::ChannelStop),
    Refused(&'static str),
}

pub(crate) async fn check_post_audience(
    state: &AppState,
    install: &Install,
    org_id: Uuid,
    project_id: Uuid,
    channel_id: &str,
) -> AppResult<AudienceVerdict> {
    let health = channel_health_cached(state, install, channel_id).await?;
    if let Some(stop) = health.stop {
        return Ok(AudienceVerdict::Stopped(stop));
    }

    let org_wide =
        audience::resource_permission_for_all_active_members(state, org_id, project_id, "read")
            .await?;

    if !org_wide {
        // Strict restricted-project guard: fail closed if ANY human is unlinked, channel is
        // oversized/unverified, has 0 linked readers, or any linked member lacks `read`.
        let Some(actors) = health.closed_linked_actors else {
            return Ok(AudienceVerdict::Refused(
                "restricted_project_unlinked_or_unverified",
            ));
        };
        if actors.is_empty() {
            return Ok(AudienceVerdict::Refused("zero_linked_readers"));
        }
        for actor in actors {
            if !audience::actor_reads_project(state, actor, org_id, project_id).await? {
                return Ok(AudienceVerdict::Refused("restricted_project_non_reader"));
            }
        }
        return Ok(AudienceVerdict::Allow);
    }

    // Org-wide readable project: allow unlinked humans (consistent with 5589d6fa), but still
    // require at least one linked member who can read the project.
    for actor in health.any_linked_actors {
        if audience::actor_reads_project(state, actor, org_id, project_id).await? {
            return Ok(AudienceVerdict::Allow);
        }
    }
    Ok(AudienceVerdict::Refused("zero_linked_readers"))
}

/// Whether everyone who reads the card's channel may read what the card shows: the proposal and
/// the thread it names. [`check_post_audience`] answers for the project, which is enough while
/// every member may read both. Once somebody may not, the card goes only to a closed channel
/// whose people are all linked and may all read them.
async fn channel_reads_card(
    state: &AppState,
    install: &Install,
    org: Uuid,
    card: &CardRow,
) -> AppResult<bool> {
    let thread = card.detail["threadUrl"]
        .as_str()
        .and_then(|url| url.rsplit('/').next()?.parse::<Uuid>().ok());
    let shown: Vec<Uuid> = std::iter::once(card.document_id).chain(thread).collect();
    // A file with no access rights of its own is read under its project's.
    let governed: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM resources WHERE id=ANY($1)")
        .bind(&shown)
        .fetch_all(&state.pool)
        .await?;
    let mut open = true;
    for id in governed {
        open = open
            && audience::resource_permission_for_all_active_members(state, org, id, "read").await?;
    }
    if open {
        return Ok(true);
    }
    let health = channel_health_cached(state, install, &card.channel_id).await?;
    if health.stop.is_some() || health.closed_linked_actors.is_none() {
        return Ok(false);
    }
    audience::reads_document(
        state,
        install,
        &card.channel_id,
        slack::UnfurlChannel::ClosedPrivate,
        "",
        (org, card.project_id, thread),
        vec![card.document_id],
    )
    .await
}

// ── Worker Background Steps (post_next, refresh_next, settle_next) ───────────────────────────────

struct CardRow {
    id: Uuid,
    install_id: Uuid,
    project_id: Uuid,
    document_id: Uuid,
    asked_revision: Uuid,
    channel_id: String,
    message_ts: Option<String>,
    state: String,
    detail: Value,
    attempts: i32,
}

fn card_from_row(row: sqlx::postgres::PgRow) -> CardRow {
    CardRow {
        id: row.get("id"),
        install_id: row.get("install_id"),
        project_id: row.get("project_id"),
        document_id: row.get("document_id"),
        asked_revision: row.get("asked_revision"),
        channel_id: row.get("channel_id"),
        message_ts: row.get("message_ts"),
        state: row.get("state"),
        detail: row.get("detail"),
        attempts: row.get("attempts"),
    }
}

/// Atomically claims one unposted open alignment card with a `CLAIM_LEASE_SECS` lease stored in
/// `detail.claimedUntil`, honoring `detail.nextAttemptAt` backoff so concurrent pods never
/// double-post and transient failures never burn retries immediately.
async fn claim_next_unposted(pool: &PgPool) -> AppResult<Option<CardRow>> {
    let row = sqlx::query(
        "UPDATE slack_alignment_cards \
         SET attempts = attempts + 1, \
             detail = detail || jsonb_build_object( \
                 'claimedUntil', to_jsonb(now() + make_interval(secs => $2)), \
                 'nextAttemptAt', to_jsonb(now() + make_interval(secs => $2)) \
             ), \
             updated_at = now() \
         WHERE id = ( \
             SELECT id FROM slack_alignment_cards \
             WHERE message_ts IS NULL \
               AND state = 'open' \
               AND attempts < $1 \
               AND (detail->>'claimedUntil' IS NULL OR (detail->>'claimedUntil')::timestamptz <= now()) \
               AND (detail->>'nextAttemptAt' IS NULL OR (detail->>'nextAttemptAt')::timestamptz <= now()) \
             ORDER BY created_at ASC \
             FOR UPDATE SKIP LOCKED \
             LIMIT 1 \
         ) \
         RETURNING id, install_id, project_id, document_id, asked_revision, \
                   channel_id, message_ts, state, detail, attempts",
    )
    .bind(MAX_POST_ATTEMPTS)
    .bind(CLAIM_LEASE_SECS as f64)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(card_from_row))
}

async fn schedule_retry_backoff(pool: &PgPool, id: Uuid, attempts: i32) -> AppResult<()> {
    let delay = backoff_secs(attempts) as f64;
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = (detail - 'claimedUntil') \
                      || jsonb_build_object('nextAttemptAt', to_jsonb(now() + make_interval(secs => $2))), \
             updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(delay)
    .execute(pool)
    .await?;
    Ok(())
}

/// Polls one unposted open alignment card, verifies channel health + strict audience guard,
/// deduplicates retries on `attempts > 0` via `conversations.history` metadata, and posts the
/// shared Block Kit decision card.
pub(crate) async fn post_next(state: &AppState) -> AppResult<bool> {
    let Some(card) = claim_next_unposted(&state.pool).await? else {
        return Ok(false);
    };
    let Some(install) = super::install(state, card.install_id).await? else {
        close_unposted(&state.pool, card.id, "install_unavailable").await?;
        return Ok(true);
    };
    post_card_with_install(state, &install, &card).await?;
    Ok(true)
}

async fn install_org_id(pool: &PgPool, install_id: Uuid) -> AppResult<Option<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install_id)
            .fetch_optional(pool)
            .await?,
    )
}

async fn post_card_with_install(
    state: &AppState,
    install: &Install,
    card: &CardRow,
) -> AppResult<()> {
    // Verify cross-org boundary before posting.
    let Some(install_org) = install_org_id(&state.pool, install.id).await? else {
        close_unposted(&state.pool, card.id, "install_unavailable").await?;
        return Ok(());
    };
    let project_org: Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1 AND archived_at IS NULL")
            .bind(card.project_id)
            .fetch_optional(&state.pool)
            .await?;
    if project_org != Some(install_org) {
        close_unposted(&state.pool, card.id, "org_mismatch").await?;
        return Ok(());
    }

    // Channel health + strict restricted-project audience guard.
    match check_post_audience(
        state,
        install,
        install_org,
        card.project_id,
        &card.channel_id,
    )
    .await?
    {
        AudienceVerdict::Allow => {}
        AudienceVerdict::Stopped(stop) => {
            close_unposted(&state.pool, card.id, "channel_stopped").await?;
            thread_list::notify_admins_channel_stopped(state, install, &card.channel_id, &stop)
                .await;
            return Ok(());
        }
        AudienceVerdict::Refused(reason) => {
            tracing::info!(
                card = %card.id,
                project = %card.project_id,
                channel = %card.channel_id,
                reason,
                "alignment channel card refused by audience guard; failing closed"
            );
            close_unposted(&state.pool, card.id, reason).await?;
            return Ok(());
        }
    }
    if !channel_reads_card(state, install, install_org, card).await? {
        tracing::info!(card = %card.id, "alignment channel card refused: not every reader may read it");
        close_unposted(&state.pool, card.id, "document_non_reader").await?;
        return Ok(());
    }

    // Partial-failure dedup: if `attempts > 1` (previous attempt was > 0 before increment),
    // check recent `conversations.history` for `metadata.event_payload.card_id == card.id` and
    // adopt its `ts` instead of posting a duplicate card.
    if card.attempts > 1
        && let Ok(Some(existing_ts)) = slack::api::find_alignment_card_in_history(
            &install.token,
            &card.channel_id,
            &card.id.to_string(),
        )
        .await
    {
        sqlx::query(
            "UPDATE slack_alignment_cards \
             SET message_ts=$2, detail=(detail - 'claimedUntil' - 'nextAttemptAt'), updated_at=now() \
             WHERE id=$1",
        )
        .bind(card.id)
        .bind(&existing_ts)
        .execute(&state.pool)
        .await?;
        worker::wake_prompts();
        return Ok(());
    }

    let (fallback, blocks) = open_card(state, card, &card.detail).await;
    let metadata = json!({
        "event_type": "hamster_alignment_card",
        "event_payload": {
            "card_id": card.id.to_string(),
        },
    });
    match slack::api::post_blocks_with_metadata(
        &install.token,
        &card.channel_id,
        None,
        &fallback,
        blocks,
        metadata,
    )
    .await
    {
        Ok((channel, ts)) => {
            sqlx::query(
                "UPDATE slack_alignment_cards \
                 SET channel_id=$2, message_ts=$3, \
                     detail=(detail - 'claimedUntil' - 'nextAttemptAt'), \
                     updated_at=now() \
                 WHERE id=$1",
            )
            .bind(card.id)
            .bind(&channel)
            .bind(&ts)
            .execute(&state.pool)
            .await?;
            worker::wake_prompts();
        }
        Err(error) => {
            if is_permanent_slack_error(&error.to_string()) || card.attempts >= MAX_POST_ATTEMPTS {
                close_unposted(&state.pool, card.id, "post_failed").await?;
            } else {
                schedule_retry_backoff(&state.pool, card.id, card.attempts).await?;
            }
            return Err(error);
        }
    }
    Ok(())
}

async fn close_unposted(pool: &PgPool, id: Uuid, reason: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET state='closed', \
             detail = (detail - 'claimedUntil' - 'nextAttemptAt') \
                      || jsonb_build_object('closedReason', $2), \
             updated_at=now() \
         WHERE id=$1 AND message_ts IS NULL",
    )
    .bind(id)
    .bind(reason)
    .execute(pool)
    .await?;
    // Immediately wake prompts lane so any held individual DMs for this proposal are delivered.
    worker::wake_prompts();
    Ok(())
}

/// Atomically claims one posted open card needing a `v1 -> v2` refresh with a `CLAIM_LEASE_SECS`
/// lease in `detail.claimedUntil` so concurrent pods never double-update or double-reply.
async fn claim_next_refresh(pool: &PgPool) -> AppResult<Option<CardRow>> {
    let row = sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = detail || jsonb_build_object( \
                 'claimedUntil', to_jsonb(now() + make_interval(secs => $1)), \
                 'nextAttemptAt', to_jsonb(now() + make_interval(secs => $1)) \
             ), \
             updated_at = now() \
         WHERE id = ( \
             SELECT id FROM slack_alignment_cards \
             WHERE message_ts IS NOT NULL AND state = 'open' \
               AND COALESCE((detail->>'needsRefresh')::boolean, false) = true \
               AND (detail->>'claimedUntil' IS NULL OR (detail->>'claimedUntil')::timestamptz <= now()) \
               AND (detail->>'nextAttemptAt' IS NULL OR (detail->>'nextAttemptAt')::timestamptz <= now()) \
             ORDER BY updated_at ASC \
             FOR UPDATE SKIP LOCKED \
             LIMIT 1 \
         ) \
         RETURNING id, install_id, project_id, document_id, asked_revision, \
                   channel_id, message_ts, state, detail, attempts",
    )
    .bind(CLAIM_LEASE_SECS as f64)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(card_from_row))
}

/// Polls posted open cards that were revised (`v1 -> v2`), updates the Slack card in place, and
/// posts one concise thread reply summarizing what changed.
pub(crate) async fn refresh_next(state: &AppState) -> AppResult<bool> {
    let Some(card) = claim_next_refresh(&state.pool).await? else {
        return Ok(false);
    };
    let Some(install) = super::install(state, card.install_id).await? else {
        clear_refresh(&state.pool, card.id).await?;
        return Ok(true);
    };
    refresh_card_with_install(state, &install, &card).await?;
    Ok(true)
}

async fn refresh_card_with_install(
    state: &AppState,
    install: &Install,
    card: &CardRow,
) -> AppResult<()> {
    let pool = &state.pool;
    let Some(ts) = card.message_ts.as_deref() else {
        clear_refresh(pool, card.id).await?;
        return Ok(());
    };
    let Some(org) = install_org_id(pool, install.id).await? else {
        clear_refresh(pool, card.id).await?;
        return Ok(());
    };
    if !channel_reads_card(state, install, org, card).await? {
        return withdraw_card(pool, install, card, ts).await;
    }
    let (fallback, blocks) = open_card(state, card, &card.detail).await;
    match slack::api::update_blocks(&install.token, &card.channel_id, ts, &fallback, blocks).await {
        Ok(true) => {
            let note = format_revision_reply(&card.detail);
            let _ =
                slack::api::post_mrkdwn(&install.token, &card.channel_id, Some(ts), &note).await;
            clear_refresh(pool, card.id).await?;
        }
        Ok(false) => {
            // Message deleted / uneditable: stop refreshing.
            clear_refresh(pool, card.id).await?;
        }
        Err(error) => {
            if is_permanent_slack_error(&error.to_string()) {
                sqlx::query(
                    "UPDATE slack_alignment_cards \
                     SET state='closed', \
                         detail=(detail - 'needsRefresh' - 'updatedByName' - 'revisionDiff' - 'claimedUntil' - 'nextAttemptAt'), \
                         updated_at=now() \
                     WHERE id=$1",
                )
                .bind(card.id)
                .execute(pool)
                .await?;
            } else {
                schedule_retry_backoff(pool, card.id, 1).await?;
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Takes a posted card's text out of a channel where somebody may no longer read the proposal,
/// and closes the card. The record forgets the text too: a question to Chief in the card's thread
/// quotes it.
///
/// Withdrawing sends no direct message. Deciders named by id get theirs for a revision recorded
/// after the card closed; one recorded while the card was still posted was skipped for them and
/// is not sent later. A proposal that names nobody, or the team, sends none: it stays in the open
/// decisions in Studio and on Slack Home.
async fn withdraw_card(
    pool: &PgPool,
    install: &Install,
    card: &CardRow,
    ts: &str,
) -> AppResult<()> {
    let mut text = "This proposal is no longer shown in this channel.".to_owned();
    if let Some(link) = card.detail["link"].as_str() {
        text.push_str(&format!(" <{link}|Open in {PRODUCT_NAME}>"));
    }
    let blocks = vec![json!({"type": "section", "text": {"type": "mrkdwn", "text": text}})];
    if let Err(error) =
        slack::api::update_blocks(&install.token, &card.channel_id, ts, &text, blocks).await
        && !is_permanent_slack_error(&error.to_string())
    {
        schedule_retry_backoff(pool, card.id, 1).await?;
        return Err(error);
    }
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET state='closed', \
             detail=(detail - ARRAY['card','text','needsRefresh','updatedByName','revisionDiff', \
                                    'claimedUntil','nextAttemptAt','deleteIfEmpty']) \
                    || jsonb_build_object('shown', true), \
             updated_at=now() \
         WHERE id=$1",
    )
    .bind(card.id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn clear_refresh(pool: &PgPool, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = (detail - 'needsRefresh' - 'updatedByName' - 'revisionDiff' - 'claimedUntil' - 'nextAttemptAt'), \
             updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically claims one settled card whose outcome has not yet been rendered in Slack with a
/// `CLAIM_LEASE_SECS` lease so concurrent pods never double-update.
async fn claim_next_settle(pool: &PgPool) -> AppResult<Option<CardRow>> {
    let row = sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = detail || jsonb_build_object( \
                 'claimedUntil', to_jsonb(now() + make_interval(secs => $1)), \
                 'nextAttemptAt', to_jsonb(now() + make_interval(secs => $1)) \
             ), \
             updated_at = now() \
         WHERE id = ( \
             SELECT id FROM slack_alignment_cards \
             WHERE message_ts IS NOT NULL AND detail ? 'outcome' AND NOT (detail ? 'shown') \
               AND (detail->>'claimedUntil' IS NULL OR (detail->>'claimedUntil')::timestamptz <= now()) \
               AND (detail->>'nextAttemptAt' IS NULL OR (detail->>'nextAttemptAt')::timestamptz <= now()) \
             ORDER BY updated_at ASC \
             FOR UPDATE SKIP LOCKED \
             LIMIT 1 \
         ) \
         RETURNING id, install_id, project_id, document_id, asked_revision, \
                   channel_id, message_ts, state, detail, attempts",
    )
    .bind(CLAIM_LEASE_SECS as f64)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(card_from_row))
}

/// Polls settled alignment cards whose outcome has not yet been rendered in Slack
/// (`slack_alignment_cards_unshown_outcome_idx`) and edits the card in place with `outcome_blocks`.
/// Permanent Slack errors (`posting_stop_reason`, `message_not_found`) mark `detail.shown = true`
/// so the partial index never loops forever.
pub(crate) async fn settle_next(state: &AppState) -> AppResult<bool> {
    let Some(card) = claim_next_settle(&state.pool).await? else {
        return Ok(false);
    };
    let Some(install) = super::install(state, card.install_id).await? else {
        mark_outcome_shown(&state.pool, card.id).await?;
        return Ok(true);
    };
    settle_card_with_install(state, &install, &card).await?;
    Ok(true)
}

async fn settle_card_with_install(
    state: &AppState,
    install: &Install,
    card: &CardRow,
) -> AppResult<()> {
    let pool = &state.pool;
    let Some(ts) = card.message_ts.as_deref() else {
        mark_outcome_shown(pool, card.id).await?;
        return Ok(());
    };

    if card.detail["deleteIfEmpty"].as_bool() == Some(true)
        && card.detail["hasReplies"].as_bool() != Some(true)
    {
        match slack::api::thread_replies(&install.token, &card.channel_id, ts, 2).await {
            Ok(replies) if replies.len() <= 1 => {
                match slack::api::delete_message(&install.token, &card.channel_id, ts).await {
                    Ok(
                        slack::api::DeleteOutcome::Deleted | slack::api::DeleteOutcome::AlreadyGone,
                    ) => {
                        mark_outcome_deleted(pool, card.id).await?;
                        return Ok(());
                    }
                    Err(error) => {
                        if is_permanent_slack_error(&error.to_string()) {
                            tracing::info!(
                                card = %card.id,
                                %error,
                                "self-accept chat.delete hit permanent Slack error; falling back to chat.update"
                            );
                        } else {
                            schedule_retry_backoff(pool, card.id, 1).await?;
                            return Err(error);
                        }
                    }
                }
            }
            Ok(_) => {
                // Thread has >= 1 reply; preserve the card and settle in place via chat.update.
            }
            Err(error) => {
                if is_permanent_slack_error(&error.to_string()) {
                    tracing::info!(
                        card = %card.id,
                        %error,
                        "conversations.replies hit permanent Slack error; falling back to chat.update"
                    );
                } else {
                    schedule_retry_backoff(pool, card.id, 1).await?;
                    return Err(error);
                }
            }
        }
    }

    let Some(org) = install_org_id(pool, install.id).await? else {
        mark_outcome_shown(pool, card.id).await?;
        return Ok(());
    };
    if !channel_reads_card(state, install, org, card).await? {
        return withdraw_card(pool, install, card, ts).await;
    }

    let question = card.detail["text"].as_str().unwrap_or("Team decision");
    let (fallback, blocks) = slack::outcome_blocks(question, &card.detail);
    match slack::api::update_blocks(&install.token, &card.channel_id, ts, &fallback, blocks).await {
        Ok(_) => {
            mark_outcome_shown(pool, card.id).await?;
        }
        Err(error) => {
            if is_permanent_slack_error(&error.to_string()) {
                tracing::info!(
                    card = %card.id,
                    %error,
                    "alignment card settlement hit permanent Slack error; marking shown to stop retries"
                );
                mark_outcome_shown(pool, card.id).await?;
            } else {
                schedule_retry_backoff(pool, card.id, 1).await?;
                return Err(error);
            }
        }
    }
    Ok(())
}

async fn mark_outcome_deleted(pool: &PgPool, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET state = 'closed', \
             detail = (detail - 'claimedUntil' - 'nextAttemptAt' - 'deleteIfEmpty') \
                      || jsonb_build_object('shown', true, 'deleted', true), \
             updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn mark_outcome_shown(pool: &PgPool, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = (detail - 'claimedUntil' - 'nextAttemptAt' - 'deleteIfEmpty') \
                      || jsonb_build_object('shown', true), \
             updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) fn is_permanent_slack_error(error: &str) -> bool {
    thread_list::posting_stop_reason(error).is_some()
        || error.contains("message_not_found")
        || error.contains("cant_update_message")
        || error.contains("cant_delete_message")
        || error.contains("compliance_exports_prevent_deletion")
        || error.contains("missing_scope")
        || error.contains("thread_not_found")
        || error.contains("edit_window_closed")
}

/// An open card as it is posted or updated now: its links are checked again each time, as the
/// person who proposed it. It carries no warning when they cannot be checked.
async fn open_card(state: &AppState, card: &CardRow, detail: &Value) -> (String, Vec<Value>) {
    let mut detail = detail.clone();
    if let Some(proposer) = detail["proposedById"]
        .as_str()
        .and_then(|id| id.parse().ok())
        && let Ok(graph) = knowledge_files::current_graph(state, proposer, card.project_id).await
        && let Some(warning) = graph.link_warning(card.document_id)
    {
        detail["card"]["linkWarning"] = json!(warning);
    }
    render_open_card(card.id, &detail)
}

fn render_open_card(card_id: Uuid, detail: &Value) -> (String, Vec<Value>) {
    let revises = detail["revises"].as_bool().unwrap_or(false);
    let link = detail["link"].as_str().unwrap_or_default();
    let thread_url = detail["threadUrl"].as_str();
    let title = detail["card"]["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(|title| super::Provider::Slack.escape(title));
    // What a phone shows: the choice the card asks for. A revision has no Accept button.
    let fallback = match (title, revises) {
        (Some(title), false) => format!("Accept or reject: {title}"),
        (Some(title), true) => format!("Review revision: {title}"),
        (None, false) => "Decision proposal".to_owned(),
        (None, true) => "Decision revision".to_owned(),
    };
    let blocks = slack::alignment_card_blocks(&detail["card"], card_id, revises, link, thread_url);
    (fallback, blocks)
}

// ── Interactive Accept / Reject Button Clicks ────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AlignmentDecisionClick {
    pub user: String,
    pub conversation: String,
    pub message_ts: String,
    pub card_id: Uuid,
    pub action: String,
}

impl AlignmentDecisionClick {
    pub(crate) const KIND: &'static str = "alignment_decision_click";

    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"] != Self::KIND {
            return None;
        }
        let action = envelope["action"].as_str()?;
        if action != "accept" && action != "reject" {
            return None;
        }
        Some(Self {
            user: envelope["user"].as_str()?.to_owned(),
            conversation: envelope["conversation"].as_str()?.to_owned(),
            message_ts: envelope["messageTs"].as_str()?.to_owned(),
            card_id: Uuid::parse_str(envelope["cardId"].as_str()?).ok()?,
            action: action.to_owned(),
        })
    }
}

enum PendingClaim {
    Fresh,
    Retry,
    InFlight,
}

async fn begin_click_pending(
    pool: &PgPool,
    id: Uuid,
    event_id: &str,
    user: &str,
    choice: &str,
) -> AppResult<PendingClaim> {
    let now = chrono::Utc::now().timestamp();
    let stale_before = now - PENDING_STALE_SECS;
    let pending = json!({
        "event": event_id,
        "user": user,
        "choice": choice,
        "at": now,
    });
    let claimed = sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = detail || jsonb_build_object('pending', $2::jsonb), updated_at = now() \
         WHERE id = $1 AND state = 'open' \
           AND (NOT detail ? 'pending' OR COALESCE((detail->'pending'->>'at')::bigint, 0) < $3)",
    )
    .bind(id)
    .bind(&pending)
    .bind(stale_before)
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if claimed {
        return Ok(PendingClaim::Fresh);
    }
    let current: Option<String> = sqlx::query_scalar(
        "SELECT detail->'pending'->>'event' FROM slack_alignment_cards WHERE id=$1 AND state='open'",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .flatten();
    if current.as_deref() == Some(event_id) {
        Ok(PendingClaim::Retry)
    } else {
        Ok(PendingClaim::InFlight)
    }
}

async fn clear_click_pending(pool: &PgPool, id: Uuid, event_id: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = detail - 'pending', updated_at = now() \
         WHERE id = $1 AND detail->'pending'->>'event' = $2",
    )
    .bind(id)
    .bind(event_id)
    .execute(pool)
    .await?;
    Ok(())
}

fn click_message(click: &AlignmentDecisionClick) -> Message {
    Message {
        user: click.user.clone(),
        conversation: click.conversation.clone(),
        thread: click.message_ts.clone(),
        in_thread: false,
        text: String::new(),
        direct: false,
        mention: false,
        mentions_other: false,
        files: Vec::new(),
    }
}

/// Handles an Accept or Reject button click on a shared Alignment Channel decision card.
pub(crate) async fn handle_click(
    state: &AppState,
    install: &Install,
    click: AlignmentDecisionClick,
    event_id: &str,
) -> AppResult<bool> {
    // 1. Card & message binding check: never trust card_id alone.
    let Some(row) = sqlx::query(
        "SELECT id, install_id, project_id, document_id, asked_revision, \
                channel_id, message_ts, state, detail, attempts \
         FROM slack_alignment_cards \
         WHERE id=$1 AND install_id=$2 AND channel_id=$3 AND message_ts=$4",
    )
    .bind(click.card_id)
    .bind(install.id)
    .bind(&click.conversation)
    .bind(&click.message_ts)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(false);
    };
    let card = card_from_row(row);
    let msg = click_message(&click);

    // 2. Already-settled check.
    if card.state != "open" {
        if card.detail["outcome"]["event"].as_str() == Some(event_id)
            && !card.detail["shown"].as_bool().unwrap_or(false)
        {
            let _ = settle_card_with_install(state, install, &card).await;
            return Ok(true);
        }
        let notice = already_settled_notice(&card.detail);
        let _ = worker::tell(install, &msg, &notice).await;
        return Ok(true);
    }

    // 3. Cross-org fail-closed check.
    let Some(install_org) = install_org_id(&state.pool, install.id).await? else {
        let _ = worker::tell(
            install,
            &msg,
            "This Slack installation is no longer active.",
        )
        .await;
        return Ok(true);
    };
    let project_row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT org_id, name FROM projects WHERE id=$1 AND archived_at IS NULL")
            .bind(card.project_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some((project_org, project_name)) = project_row else {
        let _ = worker::tell(install, &msg, "This project is no longer available.").await;
        return Ok(true);
    };
    if project_org != install_org {
        let _ = worker::tell(
            install,
            &msg,
            "This proposal belongs to a different organization.",
        )
        .await;
        return Ok(true);
    }

    // 4. Member link check (leave shared card untouched if unlinked).
    let Some(active) = worker::active_link(state, install, &msg, None, false).await? else {
        return Ok(true);
    };

    // 5. Project grant + `approve` permission check (leave shared card & buttons untouched on refusal).
    let Some(grant) =
        worker::grant_for_project(state, install, &msg, &active, card.project_id).await?
    else {
        return Ok(true);
    };
    if knowledge_files::acceptance::member_may(state, &grant, "approve")
        .await?
        .is_none()
    {
        let _ = worker::tell(
            install,
            &msg,
            &format!("You need Approve permission on {project_name} to decide this proposal."),
        )
        .await;
        return Ok(true);
    }

    // Every step below draws the card again, so it is taken out of a channel where somebody may
    // no longer read it.
    let notice = match channel_reads_card(state, install, install_org, &card).await {
        Ok(true) => None,
        Ok(false) => {
            if let Err(error) = withdraw_card(&state.pool, install, &card, &click.message_ts).await
            {
                tracing::warn!(%error, card = %card.id, "alignment card could not be withdrawn");
            }
            Some(format!(
                "Not everyone in this channel can read this proposal. Open it in {PRODUCT_NAME} to decide."
            ))
        }
        Err(error) => {
            tracing::warn!(%error, card = %card.id, "alignment card readers could not be checked");
            Some(format!(
                "{PRODUCT_NAME} could not record that decision right now. Try again in a moment."
            ))
        }
    };
    if let Some(notice) = notice {
        let _ = worker::tell(install, &msg, &notice).await;
        return Ok(true);
    }

    // 6. Pending-revision (`REVISES`) guard BEFORE `begin_click_pending`.
    if let Ok(graph) = knowledge_files::current_graph(state, grant.actor_id, card.project_id).await
        && graph
            .outgoing(card.document_id)
            .any(|edge| edge.rel == okf::REVISES)
    {
        let _ = worker::tell(
            install,
            &msg,
            &format!(
                "This proposal revises an accepted document. Review the diff in {PRODUCT_NAME} to decide."
            ),
        )
        .await;
        let mut revised_detail = card.detail.clone();
        revised_detail["revises"] = json!(true);
        let _ = sqlx::query(
            "UPDATE slack_alignment_cards SET detail=$2, updated_at=now() WHERE id=$1 AND state='open'",
        )
        .bind(card.id)
        .bind(&revised_detail)
        .execute(&state.pool)
        .await;
        let (fallback, blocks) = open_card(state, &card, &revised_detail).await;
        let _ = slack::api::update_blocks(
            &install.token,
            &card.channel_id,
            &click.message_ts,
            &fallback,
            blocks,
        )
        .await;
        return Ok(true);
    }

    // 7. Atomic in-flight click claim.
    match begin_click_pending(&state.pool, card.id, event_id, &click.user, &click.action).await? {
        PendingClaim::Fresh | PendingClaim::Retry => {}
        PendingClaim::InFlight => {
            let _ = worker::tell(
                install,
                &msg,
                &format!("{PRODUCT_NAME} is already recording a decision on this proposal."),
            )
            .await;
            return Ok(true);
        }
    }

    // 8. Transient progress state (remove buttons while recording).
    let link = card.detail["link"].as_str().unwrap_or_default();
    let (progress_text, progress_blocks) =
        slack::alignment_progress_blocks(&card.detail["card"], &click.action, link);
    let _ = slack::api::update_blocks(
        &install.token,
        &card.channel_id,
        &click.message_ts,
        &progress_text,
        progress_blocks,
    )
    .await;

    // 9. Execute decision as member via `prompts::decide_proposal`.
    let operation = format!("chat:{event_id}");
    match prompts::decide_proposal(
        state,
        &grant,
        card.document_id,
        card.asked_revision,
        &click.action,
        String::new(),
        &operation,
    )
    .await
    {
        Ok(_) => {
            let actor_name: Option<String> =
                sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
                    .bind(grant.actor_id)
                    .fetch_optional(&state.pool)
                    .await?;
            let mut outcome =
                build_outcome_json(&click.action, "", actor_name.as_deref(), Some(&click.user));
            outcome["event"] = json!(event_id);
            finalize_settled_card(&state.pool, install, &card, &click.message_ts, outcome).await?;
        }
        Err(AppError::Conflict(_) | AppError::ConflictWithRecovery { .. }) => {
            // Decided elsewhere mid-click: re-read live standing & receipt and settle in place
            // instead of restoring buttons (lesson cd8c69d4).
            let outcome = live_settled_outcome(state, &grant, card.project_id, card.document_id)
                .await
                .unwrap_or_else(|| build_outcome_json("withdrawn", "", None, None));
            finalize_settled_card(&state.pool, install, &card, &click.message_ts, outcome).await?;
        }
        Err(AppError::Invalid(_)) => {
            clear_click_pending(&state.pool, card.id, event_id).await?;
            let (fallback, blocks) = open_card(state, &card, &card.detail).await;
            let _ = slack::api::update_blocks(
                &install.token,
                &card.channel_id,
                &click.message_ts,
                &fallback,
                blocks,
            )
            .await;
            let _ = worker::tell(
                install,
                &msg,
                &format!(
                    "This proposal changed after this card was posted. Open it in {PRODUCT_NAME} to decide."
                ),
            )
            .await;
        }
        Err(error) => {
            clear_click_pending(&state.pool, card.id, event_id).await?;
            let (fallback, blocks) = open_card(state, &card, &card.detail).await;
            let _ = slack::api::update_blocks(
                &install.token,
                &card.channel_id,
                &click.message_ts,
                &fallback,
                blocks,
            )
            .await;
            let _ = worker::tell(
                install,
                &msg,
                &format!("{PRODUCT_NAME} could not record that decision right now. Try again in a moment."),
            )
            .await;
            tracing::warn!(%error, card = %card.id, "alignment card click failed transiently");
        }
    }
    Ok(true)
}

async fn finalize_settled_card(
    pool: &PgPool,
    install: &Install,
    card: &CardRow,
    ts: &str,
    outcome: Value,
) -> AppResult<()> {
    let mut updated_detail = card.detail.clone();
    if let Some(obj) = updated_detail.as_object_mut() {
        obj.remove("pending");
        obj.remove("needsRefresh");
        obj.insert("outcome".to_owned(), outcome.clone());
    }
    let question = updated_detail["text"].as_str().unwrap_or("Team decision");
    let (fallback, blocks) = slack::outcome_blocks(question, &updated_detail);
    let shown =
        match slack::api::update_blocks(&install.token, &card.channel_id, ts, &fallback, blocks)
            .await
        {
            Ok(_) => true,
            Err(error) => is_permanent_slack_error(&error.to_string()),
        };
    sqlx::query(
        "UPDATE slack_alignment_cards \
         SET state='settled', \
             detail = (detail - 'pending' - 'needsRefresh') || jsonb_build_object('outcome', $2::jsonb) \
                      || CASE WHEN $3 THEN jsonb_build_object('shown', true) ELSE '{}'::jsonb END, \
             updated_at=now() \
         WHERE id=$1",
    )
    .bind(card.id)
    .bind(&outcome)
    .bind(shown)
    .execute(pool)
    .await?;
    Ok(())
}

async fn live_settled_outcome(
    state: &AppState,
    grant: &crate::agent_access::Grant,
    project_id: Uuid,
    document_id: Uuid,
) -> Option<Value> {
    let doc = worker::run(state, grant, "knowledge.get", json!({"id": document_id}))
        .await
        .ok()?;
    let standing = doc["document"]["standing"].as_str().unwrap_or("withdrawn");
    let action = match standing {
        "accepted" => "accept",
        "rejected" => "reject",
        "retired" => "retire",
        _ => "withdrawn",
    };
    let latest: Option<(String, String)> = sqlx::query_as(
        "SELECT u.name, a.rationale \
         FROM knowledge_file_acceptances a \
         JOIN users u ON u.id = a.actor_id \
         WHERE a.project_id=$1 AND (a.file_id=$2 OR a.superseded ? $2::text) \
         ORDER BY a.accepted_at DESC \
         LIMIT 1",
    )
    .bind(project_id)
    .bind(document_id)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten();
    let (name, rationale) = match latest {
        Some((n, r)) => (Some(n), r),
        None => (None, String::new()),
    };
    Some(build_outcome_json(
        action,
        &rationale,
        name.as_deref(),
        None,
    ))
}

fn already_settled_notice(detail: &Value) -> String {
    let answer = detail["outcome"]["answer"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("decided");
    let status = answer
        .split_once(": ")
        .map(|(head, _)| head)
        .unwrap_or(answer)
        .to_ascii_lowercase();
    match detail["outcome"]["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        Some(name) => format!("This decision was already {status} by {name}."),
        None => format!("This decision was already {status}."),
    }
}

// ── Shared Thread Replies & Chief Context Routing ────────────────────────────────────────────────

/// Lightweight metadata for a Slack alignment card matched by `(install_id, channel_id, message_ts)`.
#[derive(Debug, Clone)]
pub(crate) struct AlignmentThreadCard {
    pub id: Uuid,
    pub project_id: Uuid,
    pub document_id: Uuid,
    pub state: String,
    pub title: String,
    pub link: String,
}

/// Looks up an alignment card by its Slack thread parent `(install_id, channel_id, message_ts)`.
/// Works both before AND after settlement so follow-up discussion continues mirroring as comments.
pub(crate) async fn card_for_thread(
    pool: &PgPool,
    install_id: Uuid,
    channel_id: &str,
    thread_ts: &str,
) -> AppResult<Option<AlignmentThreadCard>> {
    let Some(row) = sqlx::query(
        "SELECT id, project_id, document_id, channel_id, state, detail \
         FROM slack_alignment_cards \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 \
         LIMIT 1",
    )
    .bind(install_id)
    .bind(channel_id)
    .bind(thread_ts)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let detail: Value = row.get("detail");
    let title = detail["card"]["title"]
        .as_str()
        .unwrap_or("Proposal")
        .to_owned();
    let link = detail["link"].as_str().unwrap_or_default().to_owned();
    Ok(Some(AlignmentThreadCard {
        id: row.get("id"),
        project_id: row.get("project_id"),
        document_id: row.get("document_id"),
        state: row.get("state"),
        title,
        link,
    }))
}

/// Once-per-user/thread dedup for unlinked or unauthorized reply notices under an alignment card.
async fn claim_reply_notice(
    pool: &PgPool,
    install_id: Uuid,
    card_id: Uuid,
    user: &str,
) -> AppResult<bool> {
    let key: String = format!("align_reply:{card_id}:{user}")
        .chars()
        .take(256)
        .collect();
    thread_list::remember_event(pool, install_id, Uuid::nil(), &key).await
}

/// Handles a plain (non-`@Hamster`) reply in an Alignment Channel card's thread:
/// - Always mirrors as `knowledge.comment` with internal `"via": "slack"` marker (never triggers
///   a binding Accept/Reject, and never echoes into 2-way `thread_list` channels).
/// - Unlinked or unauthorized senders receive at most one ephemeral notice per user/thread.
pub(crate) async fn handle_reply(
    state: &AppState,
    install: &Install,
    message: &Message,
    event_id: &str,
    card: &AlignmentThreadCard,
) -> AppResult<bool> {
    let text = message.text.trim();
    if text.is_empty() {
        return Ok(false);
    }

    // Fast local reply flag so self-accept cleanup knows the thread has discussion without even
    // needing a round-trip (`settle_card_with_install` still verifies via `conversations.replies`).
    let _ = sqlx::query(
        "UPDATE slack_alignment_cards \
         SET detail = detail || jsonb_build_object('hasReplies', true), updated_at = now() \
         WHERE id = $1 AND COALESCE((detail->>'hasReplies')::boolean, false) = false",
    )
    .bind(card.id)
    .execute(&state.pool)
    .await;

    // Check active link without spamming unlinked users on every reply.
    let linked = audience::linked_actor(state, install.id, &message.user).await?;
    if linked.is_none() {
        if claim_reply_notice(&state.pool, install.id, card.id, &message.user).await? {
            let _ = worker::tell(
                install,
                message,
                &format!(
                    "Link your Slack account to {PRODUCT_NAME} to add comments to this proposal."
                ),
            )
            .await;
        }
        return Ok(true);
    }

    let Some(active) = worker::active_link(state, install, message, None, false).await? else {
        return Ok(true);
    };
    let Some(grant) =
        worker::grant_for_project(state, install, message, &active, card.project_id).await?
    else {
        return Ok(true);
    };

    let operation_id = format!("slack-align-{event_id}");
    match worker::run(
        state,
        &grant,
        "knowledge.comment",
        json!({
            "id": card.document_id,
            "operationId": operation_id,
            "body": text,
            "via": "slack",
        }),
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => {
            if claim_reply_notice(&state.pool, install.id, card.id, &message.user).await? {
                let _ = worker::tell(
                    install,
                    message,
                    "You do not have permission to comment on this proposal.",
                )
                .await;
            }
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// How the line [`chief_context_prefix`] builds begins.
pub(crate) const CONTEXT_LEAD: &str = "[Context: Team decision proposal \"";

/// Builds a concise proposal context prefix injected when a teammate explicitly `@Hamster`
/// mentions the bot inside an Alignment Channel card's thread.
pub(crate) fn chief_context_prefix(card: &AlignmentThreadCard) -> String {
    let standing = if card.state == "open" {
        "proposed"
    } else {
        card.state.as_str()
    };
    if card.link.is_empty() {
        format!(
            "{CONTEXT_LEAD}{}\" (documentId: {}, standing: {})]\n",
            card.title, card.document_id, standing
        )
    } else {
        format!(
            "{CONTEXT_LEAD}{}\" (documentId: {}, standing: {}, url: {})]\n",
            card.title, card.document_id, standing, card.link
        )
    }
}

/// `text` without the line [`chief_context_prefix`] put before it. `None` when that line has no
/// certain end.
pub(crate) fn without_context_prefix(text: &str) -> Option<&str> {
    let Some(card) = text.strip_prefix(CONTEXT_LEAD) else {
        return Some(text);
    };
    let (_, facts) = card.split_once("\" (documentId: ")?;
    let (_, words) = facts.split_once(")]")?;
    Some(words.trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_card_notifies_with_the_choice_it_asks_for() {
        let mut detail = json!({
            "text": "Team decision: Use one queue", "link": "https://h.example/k/1",
            "revises": false, "card": {"kind": "decision", "title": " Use one queue "},
        });
        let (text, blocks) = render_open_card(Uuid::nil(), &detail);
        assert_eq!(text, "Accept or reject: Use one queue");
        assert!(json!(blocks).to_string().contains(":accept"));

        // A card posted as a proposal reads as a revision once it is drawn again as one.
        detail["revises"] = json!(true);
        let (text, blocks) = render_open_card(Uuid::nil(), &detail);
        assert_eq!(text, "Review revision: Use one queue");
        assert!(!json!(blocks).to_string().contains(":accept"));

        // The fallback is sent as Slack text, where a raw `<!channel>` could notify everyone.
        for (revises, says) in [(false, "Accept or reject"), (true, "Review revision")] {
            detail["revises"] = json!(revises);
            detail["card"]["title"] = json!("Tell <!channel> & <@U1>");
            assert_eq!(
                render_open_card(Uuid::nil(), &detail).0,
                format!("{says}: Tell &lt;!channel&gt; &amp; &lt;@U1&gt;")
            );
        }

        for title in [json!(null), json!("  ")] {
            detail["card"]["title"] = title;
            detail["revises"] = json!(false);
            assert_eq!(
                render_open_card(Uuid::nil(), &detail).0,
                "Decision proposal"
            );
            detail["revises"] = json!(true);
            assert_eq!(
                render_open_card(Uuid::nil(), &detail).0,
                "Decision revision"
            );
        }
    }

    #[test]
    fn classify_decision_audience_handles_all_cases() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let two_approvers: HashSet<Uuid> = [a, b].into_iter().collect();
        let three_approvers: HashSet<Uuid> = [a, b, c].into_iter().collect();
        let solo_approver: HashSet<Uuid> = [a].into_iter().collect();

        // 1. Empty deciders -> Team
        assert_eq!(
            classify_decision_audience(&[], &two_approvers),
            DecisionAudience::Team
        );
        // 2. Explicit "team" sentinel (case-insensitive, trimmed) -> Team
        assert_eq!(
            classify_decision_audience(&["  Team ".into()], &two_approvers),
            DecisionAudience::Team
        );
        assert_eq!(
            classify_decision_audience(&[a.to_string(), "TEAM".into()], &three_approvers),
            DecisionAudience::Team
        );
        // 3. Full approver set when >= 2 approvers -> Team
        assert_eq!(
            classify_decision_audience(&[a.to_string(), b.to_string()], &two_approvers),
            DecisionAudience::Team
        );
        assert_eq!(
            classify_decision_audience(
                &[a.to_string(), b.to_string(), c.to_string()],
                &two_approvers
            ),
            DecisionAudience::Team
        );
        // 4. Solo approver explicitly named -> Targeted (the >= 2 guard)
        assert_eq!(
            classify_decision_audience(&[a.to_string()], &solo_approver),
            DecisionAudience::Targeted(vec![a])
        );
        // 5. Strict subset of approvers -> Targeted
        assert_eq!(
            classify_decision_audience(&[a.to_string(), b.to_string()], &three_approvers),
            DecisionAudience::Targeted(vec![a, b])
        );
    }

    #[test]
    fn alignment_decision_click_parses_accept_and_reject_envelopes() {
        let card_id = Uuid::new_v4();
        let accept_env = json!({
            "kind": AlignmentDecisionClick::KIND,
            "user": "U_APPROVER",
            "conversation": "C_ALIGN",
            "messageTs": "1700000000.000100",
            "cardId": card_id.to_string(),
            "action": "accept",
        });
        let parsed = AlignmentDecisionClick::of(&accept_env).expect("accept click");
        assert_eq!(parsed.card_id, card_id);
        assert_eq!(parsed.action, "accept");
        assert_eq!(parsed.user, "U_APPROVER");

        let invalid = json!({
            "kind": AlignmentDecisionClick::KIND,
            "user": "U_APPROVER",
            "conversation": "C_ALIGN",
            "messageTs": "1700000000.000100",
            "cardId": card_id.to_string(),
            "action": "retire",
        });
        assert!(AlignmentDecisionClick::of(&invalid).is_none());
    }

    #[test]
    fn permanent_slack_error_detects_stop_reasons_and_missing_message() {
        assert!(is_permanent_slack_error(
            "Slack refused chat.update: channel_not_found"
        ));
        assert!(is_permanent_slack_error(
            "Slack refused chat.update: not_in_channel"
        ));
        assert!(is_permanent_slack_error(
            "Slack refused chat.update: is_archived"
        ));
        assert!(is_permanent_slack_error(
            "Slack refused chat.update: message_not_found"
        ));
        assert!(is_permanent_slack_error(
            "Slack refused chat.delete (cant_delete_message)."
        ));
        assert!(is_permanent_slack_error(
            "Slack refused conversations.replies (missing_scope)."
        ));
        assert!(is_permanent_slack_error(
            "Slack refused conversations.replies (thread_not_found)."
        ));
        assert!(!is_permanent_slack_error(
            "Slack refused chat.update: ratelimited"
        ));
    }

    async fn expire_post_grace(pool: &PgPool, card_id: Uuid) -> AppResult<()> {
        sqlx::query(
            "UPDATE slack_alignment_cards \
             SET detail = detail - 'nextAttemptAt' \
             WHERE id = $1",
        )
        .bind(card_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    #[test]
    fn backoff_secs_grows_exponentially_and_caps_at_300s() {
        assert_eq!(backoff_secs(1), 5);
        assert_eq!(backoff_secs(2), 10);
        assert_eq!(backoff_secs(3), 20);
        assert_eq!(backoff_secs(4), 40);
        assert_eq!(backoff_secs(5), 80);
        assert_eq!(backoff_secs(8), 300);
        assert_eq!(backoff_secs(20), 300);
    }

    #[test]
    fn revision_reply_formats_title_sections_reason_versions_and_link_quote_free() {
        let old = "\
---
type: decision
title: \"Adopt Shared Cache\"
supabuild:
  status: proposed
  deciders: [\"team\"]
---
## Context
Services currently compute rates independently.

## Decision
Use a single Redis cluster.
Keep TTL at 5 minutes.
Allow stale reads on timeout.

## Consequences
Lower p99 latency.
";
        let new = "\
---
type: decision
title: \"Adopt Shared Redis Cache\"
supabuild:
  status: proposed
  deciders: [\"team\"]
  change_note: \"Clarified fallback behavior and reduced TTL to 60s.\"
---
## Context
Services currently compute rates independently.

## Decision
Use a regional Redis cluster with replica failover.
Keep TTL at 60 seconds.
Fall back to Postgres on timeout.
Emit cache_fallback metric.

## Consequences
Lower p99 latency with bounded staleness.
";
        let diff = build_revision_diff(old, new, Some((1, 2)));
        let detail = json!({
            "updatedByName": "Edwin",
            "link": "https://foundry.tryhamster.com/projects/p1/knowledge/d1",
            "revisionDiff": diff,
        });

        let reply = format_revision_reply(&detail);
        assert_eq!(
            reply,
            concat!(
                "*Proposal updated by Edwin* (v1 → v2)\n",
                "Reason: Clarified fallback behavior and reduced TTL to 60s.\n",
                "Title: Adopt Shared Cache → Adopt Shared Redis Cache\n",
                "Changed: Decision (+4 / −3), Consequences (+1 / −1)\n",
                "<https://foundry.tryhamster.com/projects/p1/knowledge/d1|Open in Hamster>",
            )
        );
        assert_eq!(
            slack::markdown::find_quote_indent(&json!({"text": reply})),
            None
        );
    }

    #[test]
    fn revision_reply_falls_back_to_line_delta_without_headings() {
        let old = "\
---
type: decision
title: \"Keep Plain Format\"
supabuild:
  status: proposed
---
Line one.
Line two.
";
        let new = "\
---
type: decision
title: \"Keep Plain Format\"
supabuild:
  status: proposed
---
Line one.
Line two updated.
Line three added.
";
        let diff = build_revision_diff(old, new, Some((2, 3)));
        let detail = json!({
            "updatedByName": "Alex",
            "link": "https://foundry.tryhamster.com/projects/p1/knowledge/d2",
            "revisionDiff": diff,
        });

        let reply = format_revision_reply(&detail);
        assert_eq!(
            reply,
            concat!(
                "*Proposal updated by Alex* (v2 → v3)\n",
                "Changed: (+2 / −1 lines)\n",
                "<https://foundry.tryhamster.com/projects/p1/knowledge/d2|Open in Hamster>",
            )
        );
        assert_eq!(
            slack::markdown::find_quote_indent(&json!({"text": reply})),
            None
        );
    }

    #[test]
    fn revision_reply_gracefully_falls_back_without_prior_diff() {
        let with_name = format_revision_reply(&json!({
            "updatedByName": "Sam",
            "link": "https://foundry.tryhamster.com/projects/p1/knowledge/d3",
        }));
        assert_eq!(with_name, "*Proposal updated by Sam.*");
        assert_eq!(
            slack::markdown::find_quote_indent(&json!({"text": with_name})),
            None
        );

        let without_name = format_revision_reply(&json!({}));
        assert_eq!(without_name, "*Proposal updated.*");
        assert_eq!(
            slack::markdown::find_quote_indent(&json!({"text": without_name})),
            None
        );
    }

    #[test]
    fn revision_reply_truncates_long_reason_caps_sections_and_strips_quotes() {
        let long_reason = format!("> Quoted lead\n{}", "detail ".repeat(60));
        let old = "\
---
type: decision
title: \"Old > Title\"
supabuild:
  status: proposed
---
## Sec 1
a
## Sec 2
b
## Sec 3
c
## Sec 4
d
## Sec 5
e
## Sec 6
f
## Sec 7
g
";
        let new = format!(
            "\
---
type: decision
title: \"New Title\"
supabuild:
  status: proposed
  change_note: {}
---
## Sec 1
a2
## Sec 2
b2
## Sec 3
c2
## Sec 4
d2
## Sec 5
e2
## Sec 6
f2
## Sec 7
g2
",
            serde_json::to_string(&long_reason).unwrap()
        );
        let diff = build_revision_diff(old, &new, Some((1, 2)));
        let detail = json!({
            "updatedByName": "Edwin",
            "revisionDiff": diff,
        });

        let reply = format_revision_reply(&detail);
        let reason_line = reply
            .lines()
            .find(|l| l.starts_with("Reason: "))
            .expect("reason line present");
        let reason_body = reason_line.trim_start_matches("Reason: ");
        assert!(
            reason_body.chars().count() <= MAX_DIFF_REASON_CHARS + 10,
            "reason should be bounded near {MAX_DIFF_REASON_CHARS} chars, got {}",
            reason_body.chars().count()
        );
        assert!(
            reason_body.ends_with('…'),
            "long reason should be truncated with ellipsis: {reason_body}"
        );
        assert!(
            reply.contains("Changed: Sec 1 (+1 / −1), Sec 2 (+1 / −1), Sec 3 (+1 / −1), Sec 4 (+1 / −1), Sec 5 (+1 / −1), and 2 more"),
            "sections should cap at {MAX_DIFF_SECTIONS} with remainder count: {reply}"
        );
        assert_eq!(
            slack::markdown::find_quote_indent(&json!({"text": reply})),
            None
        );
    }

    const READ_CARD: &str = "SELECT id, install_id, project_id, document_id, asked_revision, \
         channel_id, message_ts, state, detail, attempts FROM slack_alignment_cards WHERE id=$1";

    async fn read_card(pool: &PgPool, id: Uuid) -> anyhow::Result<CardRow> {
        let row = sqlx::query(READ_CARD).bind(id).fetch_one(pool).await?;
        Ok(card_from_row(row))
    }

    /// An open card on `document` that no channel shows yet.
    async fn pay_card(
        pool: &PgPool,
        (install, project): (Uuid, Uuid),
        channel: &str,
        document: Uuid,
        thread: Option<Uuid>,
    ) -> anyhow::Result<CardRow> {
        let id = Uuid::new_v4();
        let mut detail = json!({
            "decide": true, "text": "Team decision: Pay bands",
            "link": format!("https://h.example/k/{document}"),
            "card": {"kind": "decision", "title": "Pay bands"},
        });
        if let Some(thread) = thread {
            detail["threadUrl"] = json!(format!("https://h.example/threads/{thread}"));
        }
        sqlx::query(
            "INSERT INTO slack_alignment_cards \
                 (id, install_id, project_id, document_id, asked_revision, channel_id, detail) \
             VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(id)
        .bind(install)
        .bind(project)
        .bind(document)
        .bind(Uuid::new_v4())
        .bind(channel)
        .bind(detail)
        .execute(pool)
        .await?;
        read_card(pool, id).await
    }

    /// Every edit so far took the proposal's text away.
    fn assert_withdrawn(calls: &Mutex<Vec<(String, Value)>>) {
        let log = calls.lock().unwrap();
        let edits: Vec<String> = log
            .iter()
            .filter(|(m, _)| m == "chat.update")
            .map(|(_, body)| body.to_string())
            .collect();
        assert!(!edits.is_empty());
        for edit in edits {
            assert!(edit.contains("no longer shown"), "{edit}");
            assert!(!edit.contains("Pay bands"), "{edit}");
        }
    }

    fn posts(calls: &Mutex<Vec<(String, Value)>>) -> usize {
        let log = calls.lock().unwrap();
        log.iter().filter(|(m, _)| m == "chat.postMessage").count()
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_alignment_channel_suite() -> anyhow::Result<()> {
        use axum::{
            body::Bytes,
            http::StatusCode,
            routing::{post, put},
        };
        use std::sync::Arc;

        // Subprocess-isolate env vars (`STUDIO_SLACK_API_URL`, `SYSTEM_KNOWLEDGE_S3_*`).
        const CHILD: &str = "STUDIO_ALIGNMENT_PG_TEST_CHILD";
        let test_name = "chat::alignment::tests::postgres_alignment_channel_suite";
        if std::env::var(CHILD).as_deref() != Ok(test_name) {
            let output = tokio::process::Command::new(std::env::current_exe()?)
                .args([test_name, "--exact", "--ignored", "--nocapture"])
                .env(CHILD, test_name)
                .env("RUST_MIN_STACK", "8388608")
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let s3_objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let history_card_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let fail_update_permanent: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
        let mock_thread_replies: Arc<Mutex<Vec<Value>>> =
            Arc::new(Mutex::new(vec![json!({"ts": "1700000001.000100"})]));
        let delete_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let recorded = calls.clone();
        let s3_put = s3_objects.clone();
        let s3_get = s3_objects.clone();
        let hist_id = history_card_id.clone();
        let fail_upd = fail_update_permanent.clone();
        let replies_state = mock_thread_replies.clone();
        let del_err = delete_error.clone();

        let app = Router::new()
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
                "/{method}",
                post(move |Path(method): Path<String>, body: String| {
                    let recorded = recorded.clone();
                    let hist_id = hist_id.clone();
                    let fail_upd = fail_upd.clone();
                    let replies_state = replies_state.clone();
                    let del_err = del_err.clone();
                    async move {
                        let parsed: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
                            let mut map = serde_json::Map::new();
                            for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
                                let val = serde_json::from_str::<Value>(&v)
                                    .unwrap_or_else(|_| Value::String(v.into_owned()));
                                map.insert(k.into_owned(), val);
                            }
                            Value::Object(map)
                        });
                        recorded.lock().unwrap().push((method.clone(), parsed.clone()));
                        match method.as_str() {
                            "conversations.info" => {
                                let ch = parsed["channel"].as_str().unwrap_or("C_ALIGN");
                                Json(json!({
                                    "ok": true,
                                    "channel": {
                                        "id": ch,
                                        "name": "decisions",
                                        "is_private": true,
                                        "is_archived": false,
                                        "is_member": true,
                                        "is_shared": false,
                                        "is_ext_shared": false,
                                        "is_org_shared": false,
                                        "is_pending_ext_shared": false
                                    }
                                }))
                            }
                            "conversations.members" => {
                                let ch = parsed["channel"].as_str().unwrap_or("C_ALIGN");
                                let members = if ch == "C_RESTRICTED_UNLINKED" {
                                    json!(["UBOT", "U_APPROVER", "U_UNLINKED"])
                                } else if ch == "C_APPROVERS" {
                                    json!(["UBOT", "U_APPROVER", "U_APPROVER2"])
                                } else {
                                    json!(["UBOT", "U_APPROVER", "U_APPROVER2", "U_READER"])
                                };
                                Json(json!({
                                    "ok": true,
                                    "members": members,
                                    "response_metadata": { "next_cursor": "" }
                                }))
                            }
                            "users.info" => {
                                let user = parsed["user"].as_str().unwrap_or("");
                                let is_bot = user == "UBOT";
                                Json(json!({
                                    "ok": true,
                                    "user": { "id": user, "is_bot": is_bot }
                                }))
                            }
                            "conversations.history" => {
                                let maybe_id = hist_id.lock().unwrap().clone();
                                let messages = match maybe_id {
                                    Some(cid) => json!([{
                                        "ts": "1700000099.000100",
                                        "metadata": {
                                            "event_type": "hamster_alignment_card",
                                            "event_payload": { "card_id": cid }
                                        }
                                    }]),
                                    None => json!([]),
                                };
                                Json(json!({ "ok": true, "messages": messages }))
                            }
                            "chat.postMessage" => {
                                let ch = parsed["channel"].as_str().unwrap_or("C_ALIGN");
                                Json(json!({
                                    "ok": true,
                                    "channel": ch,
                                    "ts": "1700000001.000100"
                                }))
                            }
                            "chat.update" => {
                                if *fail_upd.lock().unwrap() {
                                    Json(json!({ "ok": false, "error": "channel_not_found" }))
                                } else {
                                    Json(json!({ "ok": true, "ts": parsed["ts"] }))
                                }
                            }
                            "conversations.replies" => {
                                let msgs = replies_state.lock().unwrap().clone();
                                Json(json!({ "ok": true, "messages": msgs }))
                            }
                            "chat.delete" => {
                                if let Some(err) = del_err.lock().unwrap().clone() {
                                    Json(json!({ "ok": false, "error": err }))
                                } else {
                                    Json(json!({ "ok": true, "channel": parsed["channel"], "ts": parsed["ts"] }))
                                }
                            }
                            "chat.postEphemeral" => Json(json!({ "ok": true })),
                            "conversations.open" => {
                                Json(json!({ "ok": true, "channel": { "id": "D_DM" } }))
                            }
                            _ => Json(json!({ "ok": true })),
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &base_url);
            std::env::set_var(
                "STUDIO_CHAT_PUBLIC_ORIGIN",
                "https://foundry.tryhamster.com",
            );
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", &base_url);
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
        }

        studio_db::test_util::isolated("slack_alignment_channel", |pool| {
            let calls = calls.clone();
            let history_card_id = history_card_id.clone();
            let fail_update_permanent = fail_update_permanent.clone();
            let mock_thread_replies = mock_thread_replies.clone();
            let delete_error = delete_error.clone();
            async move {
                clear_health_cache();
                let state = thread_list::tests::test_state(pool.clone()).await;

                // Seed org, two approvers, one non-approver reader, and two projects (open + restricted).
                let approver1 = Uuid::new_v4();
                let approver2 = Uuid::new_v4();
                let reader = Uuid::new_v4();
                for (id, name) in [
                    (approver1, "Approver One"),
                    (approver2, "Approver Two"),
                    (reader, "Reader Only"),
                ] {
                    sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,$3)")
                        .bind(id)
                        .bind(format!("{id}@example.test"))
                        .bind(name)
                        .execute(&pool)
                        .await?;
                }
                let org = state.authz.bootstrap_org(approver1).await?;
                for uid in [approver2, reader] {
                    sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)")
                        .bind(org)
                        .bind(uid)
                        .execute(&pool)
                        .await?;
                }

                let project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Core','core')")
                    .bind(project)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(project)
                .bind(org)
                .bind(approver1)
                .execute(&pool)
                .await?;

                // Give approver2 Admin (approve) on `project`, and reader Read-only + comment on `project`.
                sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                     SELECT $1,$2,$3,'user',$4,id,'allow','role' FROM authz_roles WHERE org_id=$2 AND name='Admin'",
                )
                .bind(Uuid::new_v4()).bind(org).bind(project).bind(approver2)
                .execute(&pool).await?;
                sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                     SELECT $1,$2,$3,'user',$4,id,'allow','role' FROM authz_roles WHERE org_id=$2 AND name='Read only'",
                )
                .bind(Uuid::new_v4()).bind(org).bind(project).bind(reader)
                .execute(&pool).await?;

                // Restricted project (only approver1 has access; reader & approver2 lack `read`).
                let restricted_project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Secret','secret')")
                    .bind(restricted_project)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(restricted_project)
                .bind(org)
                .bind(approver1)
                .execute(&pool)
                .await?;

                // Create Slack install with `alignment_channel = 'C_ALIGN'`, `dm_prompts_enabled = true`,
                // and restricted project override.
                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,token_reference,project_id,alignment_channel,dm_prompts_enabled) \
                     VALUES($1,$2,'slack','T1','Acme','UBOT','test-token-ref',$3,'C_ALIGN',true)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO slack_alignment_project_channels(install_id,project_id,channel_id) \
                     VALUES($1,$2,'C_RESTRICTED_UNLINKED')",
                )
                .bind(install_id)
                .bind(restricted_project)
                .execute(&pool)
                .await?;

                // Link Slack users to live agent_connections.
                let mut conn_ids = HashMap::new();
                for (slack_user, actor_id) in [
                    ("U_APPROVER", approver1),
                    ("U_APPROVER2", approver2),
                    ("U_READER", reader),
                ] {
                    let conn_id = Uuid::new_v4();
                    let link_id = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                         VALUES($1,$2,$3,$4,'slack',$5,$6,now() + interval '30 days')",
                    )
                    .bind(conn_id).bind(org).bind(project).bind(actor_id)
                    .bind(format!("Slack {slack_user}"))
                    .bind(format!("hash-{conn_id}"))
                    .execute(&pool).await?;
                    sqlx::query(
                        "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id,dm_prompts) \
                         VALUES($1,$2,$3,$4,$5,true)",
                    )
                    .bind(link_id).bind(install_id).bind(slack_user).bind(actor_id).bind(conn_id)
                    .execute(&pool).await?;
                    // These members chose direct messages.
                    sqlx::query(
                        "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) \
                         VALUES($1,$2,'slack','balanced') ON CONFLICT DO NOTHING",
                    )
                    .bind(org)
                    .bind(actor_id)
                    .execute(&pool)
                    .await?;
                    conn_ids.insert(slack_user, conn_id);
                }

                let install = Install {
                    id: install_id,
                    provider: super::super::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: 8,
                    managed: true,
                };

                // ── 1. Direct hook publish (v1) + post + v1->v2 refresh ──────────────────────
                let doc_id = Uuid::new_v4();
                let doc_v1 = format!(
                    "---\nid: {doc_id}\ntype: decision\ntitle: \"Adopt Alignment Channel\"\nsupabuild:\n  status: proposed\n  deciders: [\"{approver1}\", \"{approver2}\"]\n  rationale: \"Keep whole-team decisions in one place.\"\n---\nBody v1. See [the plan](plan.md).\n"
                );
                let approver1_grant = crate::agent_access::Grant {
                    id: conn_ids["U_APPROVER"],
                    org_id: org,
                    project_id: project,
                    actor_id: approver1,
                    client_id: "slack".into(),
                };
                let pub_v1 = knowledge_files::execute(
                    &state,
                    &approver1_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "align-pub-v1",
                        "expectedRevision": null,
                        "files": [{ "id": doc_id, "path": "decisions/align.md", "content": doc_v1 }]
                    }),
                )
                .await?;
                let rev_v1 = Uuid::parse_str(pub_v1["revision"].as_str().unwrap())?;

                // Direct hook synchronously created 1 open card in `slack_alignment_cards`.
                assert!(has_open_card(&pool, install_id, doc_id).await?);

                // Post card via `post_card_with_install`.
                let card_row = sqlx::query(
                    "SELECT id, install_id, project_id, document_id, asked_revision, \
                            channel_id, message_ts, state, detail, attempts \
                     FROM slack_alignment_cards WHERE install_id=$1 AND document_id=$2",
                )
                .bind(install_id)
                .bind(doc_id)
                .fetch_one(&pool)
                .await?;
                let card = card_from_row(card_row);
                post_card_with_install(&state, &install, &card).await?;

                let posted_ts: Option<String> = sqlx::query_scalar(
                    "SELECT message_ts FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(card.id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(posted_ts.as_deref(), Some("1700000001.000100"));

                // Verify metadata.event_payload.card_id was sent.
                {
                    let log = calls.lock().unwrap();
                    let post_call = log
                        .iter()
                        .find(|(m, _)| m == "chat.postMessage")
                        .expect("chat.postMessage called");
                    assert_eq!(
                        post_call.1["metadata"]["event_payload"]["card_id"],
                        json!(card.id.to_string())
                    );
                    assert!(
                        post_call.1.to_string().contains("does not open: plan.md."),
                        "{}",
                        post_call.1
                    );
                }

                // Revise v1 -> v2 while still proposed: updates asked_revision + sets needsRefresh.
                let doc_v2 = format!(
                    "---\nid: {doc_id}\ntype: decision\ntitle: \"Adopt Alignment Channel v2\"\nsupabuild:\n  status: proposed\n  deciders: [\"team\"]\n  rationale: \"Updated rationale.\"\n---\nBody v2. See [the plan](plan.md).\n"
                );
                let pub_v2 = knowledge_files::execute(
                    &state,
                    &approver1_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "align-pub-v2",
                        "expectedRevision": rev_v1,
                        "changed": [
                            { "id": doc_id, "path": "decisions/align.md", "content": doc_v2 },
                            { "id": Uuid::new_v4(), "path": "decisions/plan.md", "content": "---\ntype: note\ntitle: The plan\n---\nPlan.\n" }
                        ]
                    }),
                )
                .await?;
                let rev_v2 = Uuid::parse_str(pub_v2["revision"].as_str().unwrap())?;
                let refreshed_row = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(card.id)
                    .fetch_one(&pool)
                    .await?,
                );
                assert_eq!(refreshed_row.asked_revision, rev_v2);
                assert_eq!(refreshed_row.detail["needsRefresh"], json!(true));
                calls.lock().unwrap().clear();
                refresh_card_with_install(&state, &install, &refreshed_row).await?;
                // The linked document is there now, so the updated card no longer warns.
                {
                    let log = calls.lock().unwrap();
                    let (_, update) = log.iter().find(|(m, _)| m == "chat.update").expect("card updated");
                    assert!(!update.to_string().contains("not open"), "{update}");
                }

                // ── 2. O(1) DM suppression in prompts::record ────────────────────────────────
                let sub = crate::system_mcp::events::store::Subscription {
                    id: Uuid::new_v4().to_string(),
                    grant_id: conn_ids["U_APPROVER2"],
                    event: "decision.requested".into(),
                    arguments: json!({}),
                    url: String::new(),
                    secret: String::new(),
                    previous_secret: None,
                    auth_header: None,
                    observed_through: chrono::Utc::now(),
                    created_at: chrono::Utc::now(),
                    origin: "chat".into(),
                    batch: false,
                };
                let dm_event = json!({
                    "name": "decision.requested",
                    "timestamp": "2026-12-14T23:00:00Z",
                    "data": {
                        "change": "requested",
                        "awaited": true,
                        "decideWith": "update knowledge/decision",
                        "documentId": doc_id,
                        "revision": rev_v2,
                        "title": "Adopt Alignment Channel v2",
                        "summary": "Team decision"
                    }
                })
                .to_string();
                prompts::record(&state, &sub, &dm_event).await?;
                let dm_count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM chat_prompts WHERE install_id=$1 AND target_id=$2",
                )
                .bind(install_id)
                .bind(doc_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(dm_count, 0, "open alignment card must suppress Slack DM prompt");

                // ── 3. Restricted-project unlinked-user fail-closed guard ────────────────────
                clear_health_cache();
                calls.lock().unwrap().clear();
                let restricted_doc = Uuid::new_v4();
                let restricted_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_RESTRICTED_UNLINKED',$6)",
                )
                .bind(restricted_card_id)
                .bind(install_id)
                .bind(restricted_project)
                .bind(restricted_doc)
                .bind(Uuid::new_v4())
                .bind(json!({"decide": true, "text": "Restricted", "card": {"title": "Restricted"}}))
                .execute(&pool)
                .await?;
                let rcard = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(restricted_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                post_card_with_install(&state, &install, &rcard).await?;
                let (rstate, rreason): (String, Option<String>) = sqlx::query_as(
                    "SELECT state, detail->>'closedReason' FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(restricted_card_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(rstate, "closed");
                assert_eq!(
                    rreason.as_deref(),
                    Some("restricted_project_unlinked_or_unverified")
                );
                assert!(
                    !calls.lock().unwrap().iter().any(|(m, _)| m == "chat.postMessage"),
                    "restricted project with unlinked human must NOT post to channel"
                );

                // ── 4. Unauthorized click ephemeral refusal (buttons untouched) ──────────────
                calls.lock().unwrap().clear();
                let reader_click = AlignmentDecisionClick {
                    user: "U_READER".into(),
                    conversation: "C_ALIGN".into(),
                    message_ts: "1700000001.000100".into(),
                    card_id: card.id,
                    action: "accept".into(),
                };
                assert!(handle_click(&state, &install, reader_click, "ev-unauth").await?);
                let state_after_unauth: String = sqlx::query_scalar(
                    "SELECT state FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(card.id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(state_after_unauth, "open");
                {
                    let log = calls.lock().unwrap();
                    assert!(
                        log.iter().any(|(m, p)| m == "chat.postEphemeral"
                            && p.to_string().contains("Approve permission")),
                        "non-approver must receive ephemeral refusal; calls={log:?}"
                    );
                    assert!(
                        !log.iter().any(|(m, _)| m == "chat.update"),
                        "unauthorized click must NOT edit shared card or remove buttons"
                    );
                }

                // ── 5. Plain reply mirrors as knowledge.comment with via="slack", no decision ─
                calls.lock().unwrap().clear();
                let thread_card =
                    card_for_thread(&pool, install_id, "C_ALIGN", "1700000001.000100")
                        .await?
                        .expect("thread card found");
                let reply_msg = Message {
                    user: "U_APPROVER2".into(),
                    conversation: "C_ALIGN".into(),
                    thread: "1700000001.000100".into(),
                    in_thread: true,
                    text: "yes, makes sense to me".into(),
                    direct: false,
                    mention: false,
                    mentions_other: false,
                    files: Vec::new(),
                };
                assert!(
                    handle_reply(&state, &install, &reply_msg, "ev-reply-1", &thread_card).await?
                );
                let via_marker: Option<String> = sqlx::query_scalar(
                    "SELECT data->>'via' FROM thread_activity \
                     WHERE subject_kind='document' AND subject_id=$1 AND kind='comment' \
                     ORDER BY created_at DESC LIMIT 1",
                )
                .bind(doc_id.to_string())
                .fetch_optional(&pool)
                .await?
                .flatten();
                assert_eq!(
                    via_marker.as_deref(),
                    Some("slack"),
                    "comment must carry via=slack marker to prevent 2-way sync echo"
                );
                let state_after_reply: String = sqlx::query_scalar(
                    "SELECT state FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(card.id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    state_after_reply, "open",
                    "plain 'yes' reply must NEVER trigger a binding decision"
                );

                // Unlinked reply notice dedup: first reply sends ephemeral, second does not.
                calls.lock().unwrap().clear();
                let unlinked_reply = Message {
                    user: "U_UNLINKED".into(),
                    ..reply_msg.clone()
                };
                handle_reply(&state, &install, &unlinked_reply, "ev-u1", &thread_card).await?;
                handle_reply(&state, &install, &unlinked_reply, "ev-u2", &thread_card).await?;
                let eph_count = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(m, _)| m == "chat.postEphemeral")
                    .count();
                assert_eq!(eph_count, 1, "unlinked reply notice must dedup once per user/thread");

                // ── 6. Approver click settles card in place ──────────────────────────────────
                calls.lock().unwrap().clear();
                let approve_click = AlignmentDecisionClick {
                    user: "U_APPROVER2".into(),
                    conversation: "C_ALIGN".into(),
                    message_ts: "1700000001.000100".into(),
                    card_id: card.id,
                    action: "accept".into(),
                };
                assert!(handle_click(&state, &install, approve_click.clone(), "ev-accept").await?);
                let (settled_state, shown): (String, Option<bool>) = sqlx::query_as(
                    "SELECT state, (detail->>'shown')::boolean FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(card.id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(settled_state, "settled");
                assert_eq!(shown, Some(true));

                // ── 7. Conflict race: proposal decided elsewhere settles card in place ───────
                let doc_race = Uuid::new_v4();
                let race_content = format!(
                    "---\nid: {doc_race}\ntype: decision\ntitle: \"Race Proposal\"\nsupabuild:\n  status: proposed\n  deciders: [\"team\"]\n---\nRace body.\n"
                );
                let head_before_race: Uuid = sqlx::query_scalar(
                    "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
                )
                .bind(project)
                .fetch_one(&pool)
                .await?;
                let pub_race = knowledge_files::execute(
                    &state,
                    &approver1_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "align-pub-race",
                        "expectedRevision": head_before_race,
                        "changed": [{ "id": doc_race, "path": "decisions/race.md", "content": race_content }]
                    }),
                )
                .await?;
                let rev_race = Uuid::parse_str(pub_race["revision"].as_str().unwrap())?;
                let race_card_id: Uuid = sqlx::query_scalar(
                    "SELECT id FROM slack_alignment_cards WHERE install_id=$1 AND document_id=$2",
                )
                .bind(install_id)
                .bind(doc_race)
                .fetch_one(&pool)
                .await?;
                sqlx::query("UPDATE slack_alignment_cards SET message_ts='1700000002.000100' WHERE id=$1")
                    .bind(race_card_id)
                    .execute(&pool)
                    .await?;
                // Decide directly in DB via `decide_as_member` (bypassing Slack), then reset card to open
                // to simulate mid-click conflict race.
                knowledge_files::acceptance::decide_as_member(
                    &state,
                    &approver1_grant,
                    "studio-race-accept",
                    knowledge_files::acceptance::Decide {
                        file_id: doc_race,
                        revision: rev_race,
                        action: "accept".into(),
                        rationale: String::new(),
                    },
                    knowledge_files::acceptance::Channel::Studio,
                )
                .await?;
                sqlx::query(
                    "UPDATE slack_alignment_cards SET state='open', detail=detail - 'outcome' - 'shown' WHERE id=$1",
                )
                .bind(race_card_id)
                .execute(&pool)
                .await?;
                let race_click = AlignmentDecisionClick {
                    user: "U_APPROVER2".into(),
                    conversation: "C_ALIGN".into(),
                    message_ts: "1700000002.000100".into(),
                    card_id: race_card_id,
                    action: "reject".into(),
                };
                assert!(handle_click(&state, &install, race_click, "ev-race").await?);
                let (race_state, race_answer): (String, Option<String>) = sqlx::query_as(
                    "SELECT state, detail->'outcome'->>'answer' FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(race_card_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(race_state, "settled");
                assert_eq!(race_answer.as_deref(), Some("Accepted"));

                // ── 8. Permanent ChannelStop settlement exits unshown_outcome_idx loop ───────
                let perm_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, message_ts, state, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN','1700000003.000100','settled',$6)",
                )
                .bind(perm_card_id)
                .bind(install_id)
                .bind(project)
                .bind(Uuid::new_v4())
                .bind(Uuid::new_v4())
                .bind(json!({"decide": true, "text": "Permanent", "card": {"title": "Permanent"}, "outcome": {"answer": "Accepted", "at": 1700000000}}))
                .execute(&pool)
                .await?;
                *fail_update_permanent.lock().unwrap() = true;
                let perm_row = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(perm_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                settle_card_with_install(&state, &install, &perm_row).await?;
                *fail_update_permanent.lock().unwrap() = false;
                let perm_shown: Option<bool> = sqlx::query_scalar(
                    "SELECT (detail->>'shown')::boolean FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(perm_card_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    perm_shown,
                    Some(true),
                    "permanent channel_not_found must mark shown=true to prevent infinite loop"
                );

                // ── 9. Post-crash retry dedup via conversations.history metadata ─────────────
                calls.lock().unwrap().clear();
                let dedup_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, attempts, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN',2,$6)",
                )
                .bind(dedup_card_id)
                .bind(install_id)
                .bind(project)
                .bind(Uuid::new_v4())
                .bind(Uuid::new_v4())
                .bind(json!({"decide": true, "text": "Dedup", "card": {"title": "Dedup"}}))
                .execute(&pool)
                .await?;
                *history_card_id.lock().unwrap() = Some(dedup_card_id.to_string());
                let dedup_row = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(dedup_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                post_card_with_install(&state, &install, &dedup_row).await?;
                let adopted_ts: Option<String> = sqlx::query_scalar(
                    "SELECT message_ts FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(dedup_card_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(adopted_ts.as_deref(), Some("1700000099.000100"));
                assert!(
                    !calls.lock().unwrap().iter().any(|(m, _)| m == "chat.postMessage"),
                    "retry with matching history card_id must adopt ts instead of posting duplicate"
                );

                // ── 10. Restricted project NEVER inherits org-wide alignment_channel ─────────
                let restricted_no_override = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Vault','vault')")
                    .bind(restricted_no_override)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(restricted_no_override)
                .bind(org)
                .bind(approver1)
                .execute(&pool)
                .await?;
                let resolved_restricted = resolve_channel_for_project(
                    &pool,
                    install_id,
                    Some("C_ALIGN"),
                    restricted_no_override,
                    false,
                )
                .await?;
                assert_eq!(
                    resolved_restricted, None,
                    "restricted project with no explicit row must NEVER inherit org-wide default channel"
                );
                let resolved_open = resolve_channel_for_project(
                    &pool,
                    install_id,
                    Some("C_ALIGN"),
                    project,
                    true,
                )
                .await?;
                assert_eq!(resolved_open.as_deref(), Some("C_ALIGN"));

                // ── 11. Fail-closed / post-failure NEVER silently drops individual DMs ───────
                clear_health_cache();
                let fb_doc = Uuid::new_v4();
                let fb_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_RESTRICTED_UNLINKED',$6)",
                )
                .bind(fb_card_id)
                .bind(install_id)
                .bind(restricted_project)
                .bind(fb_doc)
                .bind(Uuid::new_v4())
                .bind(json!({"decide": true, "text": "Fallback", "card": {"title": "Fallback"}}))
                .execute(&pool)
                .await?;
                // While card is unposted (`message_ts IS NULL`), `prompts::record` MUST still record the DM row.
                let fb_event = json!({
                    "name": "decision.requested",
                    "timestamp": "2026-12-14T23:05:00Z",
                    "data": {
                        "change": "requested",
                        "awaited": true,
                        "decideWith": "update knowledge/decision",
                        "documentId": fb_doc,
                        "revision": Uuid::new_v4(),
                        "title": "Fallback Proposal",
                        "summary": "Fallback DM check"
                    }
                })
                .to_string();
                prompts::record(&state, &sub, &fb_event).await?;
                let fb_dm_queued: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM chat_prompts WHERE install_id=$1 AND target_id=$2 AND state='open'",
                )
                .bind(install_id)
                .bind(fb_doc)
                .fetch_one(&pool)
                .await?;
                assert_eq!(fb_dm_queued, 1, "unposted alignment card must NOT silently drop DM row");

                // While alignment card is unposted, `prompts::post_next` defers the DM (does not claim it).
                let eligible_while_unposted: bool = sqlx::query_scalar(
                    "SELECT EXISTS( \
                         SELECT 1 FROM chat_prompts p \
                         WHERE p.install_id=$1 AND p.target_id=$2 AND p.state='open' AND p.message_ts IS NULL \
                           AND NOT EXISTS(SELECT 1 FROM slack_alignment_cards a \
                                          WHERE a.install_id=p.install_id AND a.document_id=p.target_id \
                                            AND a.state='open' AND a.message_ts IS NULL) \
                     )",
                )
                .bind(install_id)
                .bind(fb_doc)
                .fetch_one(&pool)
                .await?;
                assert!(!eligible_while_unposted, "DM must be deferred while alignment card is unposted");

                // Now alignment card fails closed (`C_RESTRICTED_UNLINKED` has unlinked human) -> DM is immediately released!
                let fb_card = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(fb_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                post_card_with_install(&state, &install, &fb_card).await?;
                let eligible_after_fail_closed: bool = sqlx::query_scalar(
                    "SELECT EXISTS( \
                         SELECT 1 FROM chat_prompts p \
                         WHERE p.install_id=$1 AND p.target_id=$2 AND p.state='open' AND p.message_ts IS NULL \
                           AND NOT EXISTS(SELECT 1 FROM slack_alignment_cards a \
                                          WHERE a.install_id=p.install_id AND a.document_id=p.target_id \
                                            AND a.state='open' AND a.message_ts IS NULL) \
                     )",
                )
                .bind(install_id)
                .bind(fb_doc)
                .fetch_one(&pool)
                .await?;
                assert!(
                    eligible_after_fail_closed,
                    "after alignment card fails closed, individual DM must become eligible immediately"
                );

                // ── 12. Multi-pod atomic lease & transient exponential backoff ───────────────
                let lease_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN',$6)",
                )
                .bind(lease_card_id)
                .bind(install_id)
                .bind(project)
                .bind(Uuid::new_v4())
                .bind(Uuid::new_v4())
                .bind(json!({"decide": true, "text": "Lease", "card": {"title": "Lease"}}))
                .execute(&pool)
                .await?;
                let pod1 = claim_next_unposted(&pool).await?.expect("pod 1 claims unposted card");
                assert_eq!(pod1.id, lease_card_id);
                assert!(pod1.detail.get("claimedUntil").is_some());
                // Concurrent pod 2 must NOT claim the same card while pod 1 holds the lease.
                assert!(
                    claim_next_unposted(&pool).await?.is_none(),
                    "concurrent pod 2 must not claim leased unposted card"
                );
                // Transient error schedules exponential backoff in `nextAttemptAt`, blocking immediate re-claim.
                schedule_retry_backoff(&pool, lease_card_id, 1).await?;
                assert!(
                    claim_next_unposted(&pool).await?.is_none(),
                    "card in exponential backoff must not be re-claimed immediately"
                );

                // Verify concurrent claim exclusion on refresh and settle as well.
                let lease_refresh_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, message_ts, state, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN','1700000055.000100','open',$6)",
                )
                .bind(lease_refresh_id)
                .bind(install_id)
                .bind(project)
                .bind(Uuid::new_v4())
                .bind(Uuid::new_v4())
                .bind(json!({"decide": true, "needsRefresh": true, "card": {"title": "RefreshLease"}}))
                .execute(&pool)
                .await?;
                assert_eq!(claim_next_refresh(&pool).await?.map(|c| c.id), Some(lease_refresh_id));
                assert!(
                    claim_next_refresh(&pool).await?.is_none(),
                    "concurrent pod must not double-refresh leased card"
                );

                let lease_settle_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, message_ts, state, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN','1700000056.000100','settled',$6)",
                )
                .bind(lease_settle_id)
                .bind(install_id)
                .bind(project)
                .bind(Uuid::new_v4())
                .bind(Uuid::new_v4())
                .bind(json!({"decide": true, "outcome": {"answer": "Accepted", "at": 1700000000}, "card": {"title": "SettleLease"}}))
                .execute(&pool)
                .await?;
                assert_eq!(claim_next_settle(&pool).await?.map(|c| c.id), Some(lease_settle_id));
                assert!(
                    claim_next_settle(&pool).await?.is_none(),
                    "concurrent pod must not double-settle leased card"
                );

                // Clean up leftover open cards from earlier sections so grace-window claim checks
                // only observe the newly published cards below.
                sqlx::query("UPDATE slack_alignment_cards SET state='closed' WHERE state='open'")
                    .execute(&pool)
                    .await?;

                // ── 13. 60s grace window blocks immediate post_next, posts after expiry ──────
                calls.lock().unwrap().clear();
                let grace_doc = Uuid::new_v4();
                let grace_content = format!(
                    "---\nid: {grace_doc}\ntype: decision\ntitle: \"Grace Window Rule\"\nsupabuild:\n  status: proposed\n  deciders: [\"team\"]\n---\nGrace body.\n"
                );
                let head_before_grace: Uuid = sqlx::query_scalar(
                    "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
                )
                .bind(project)
                .fetch_one(&pool)
                .await?;
                let pub_grace = knowledge_files::execute(
                    &state,
                    &approver1_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "align-pub-grace",
                        "expectedRevision": head_before_grace,
                        "changed": [{ "id": grace_doc, "path": "decisions/grace.md", "content": grace_content }]
                    }),
                )
                .await?;
                let _rev_grace = Uuid::parse_str(pub_grace["revision"].as_str().unwrap())?;
                let (grace_card_id, grace_detail): (Uuid, Value) = sqlx::query_as(
                    "SELECT id, detail FROM slack_alignment_cards WHERE install_id=$1 AND document_id=$2",
                )
                .bind(install_id)
                .bind(grace_doc)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    grace_detail["proposedById"].as_str(),
                    Some(approver1.to_string().as_str()),
                    "published card must record proposedById"
                );
                assert!(
                    grace_detail.get("nextAttemptAt").is_some(),
                    "published card must set 60s grace nextAttemptAt"
                );
                // Immediately after publish, claim_next_unposted / post_next must NOT claim or post.
                assert!(
                    !post_next(&state).await?,
                    "60s grace window must block immediate post_next"
                );
                assert!(
                    !calls.lock().unwrap().iter().any(|(m, _)| m == "chat.postMessage"),
                    "no Slack message may be posted during 60s grace window"
                );
                // After grace expiry, claim_next_unposted succeeds and posts the card.
                expire_post_grace(&pool, grace_card_id).await?;
                let claimed_grace = claim_next_unposted(&pool)
                    .await?
                    .expect("card must be claimable once grace window expires");
                assert_eq!(claimed_grace.id, grace_card_id);
                post_card_with_install(&state, &install, &claimed_grace).await?;
                assert!(
                    calls.lock().unwrap().iter().any(|(m, _)| m == "chat.postMessage"),
                    "card must post to Slack after grace window expires"
                );

                // ── 14. Self-accept within grace window closes unposted card + held Case-3 DMs ─
                calls.lock().unwrap().clear();
                let silent_doc = Uuid::new_v4();
                let silent_content = format!(
                    "---\nid: {silent_doc}\ntype: decision\ntitle: \"Dictated Rule\"\nsupabuild:\n  status: proposed\n  deciders: [\"team\"]\n---\nDictated body.\n"
                );
                let head_before_silent: Uuid = sqlx::query_scalar(
                    "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
                )
                .bind(project)
                .fetch_one(&pool)
                .await?;
                let pub_silent = knowledge_files::execute(
                    &state,
                    &approver1_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "align-pub-silent",
                        "expectedRevision": head_before_silent,
                        "changed": [{ "id": silent_doc, "path": "decisions/silent.md", "content": silent_content }]
                    }),
                )
                .await?;
                let rev_silent = Uuid::parse_str(pub_silent["revision"].as_str().unwrap())?;
                // Simulate Case-3 held DM queued while alignment card is unposted.
                let silent_dm_event = json!({
                    "name": "decision.requested",
                    "timestamp": "2026-12-15T20:00:00Z",
                    "data": {
                        "change": "requested",
                        "awaited": true,
                        "decideWith": "update knowledge/decision",
                        "documentId": silent_doc,
                        "revision": rev_silent,
                        "title": "Dictated Rule",
                        "summary": "Team decision"
                    }
                })
                .to_string();
                prompts::record(&state, &sub, &silent_dm_event).await?;
                let held_dm_open: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM chat_prompts WHERE install_id=$1 AND target_id=$2 AND state='open' AND message_ts IS NULL",
                )
                .bind(install_id)
                .bind(silent_doc)
                .fetch_one(&pool)
                .await?;
                assert_eq!(held_dm_open, 1, "held Case-3 DM row must exist before self-accept");

                // Self-accept within grace window.
                knowledge_files::acceptance::decide_as_member(
                    &state,
                    &approver1_grant,
                    "studio-silent-self-accept",
                    knowledge_files::acceptance::Decide {
                        file_id: silent_doc,
                        revision: rev_silent,
                        action: "accept".into(),
                        rationale: String::new(),
                    },
                    knowledge_files::acceptance::Channel::Studio,
                )
                .await?;
                let (silent_state, silent_ts): (String, Option<String>) = sqlx::query_as(
                    "SELECT state, message_ts FROM slack_alignment_cards WHERE install_id=$1 AND document_id=$2",
                )
                .bind(install_id)
                .bind(silent_doc)
                .fetch_one(&pool)
                .await?;
                assert_eq!(silent_state, "closed");
                assert!(silent_ts.is_none(), "unposted self-accepted card must never get a message_ts");
                let held_dm_after: String = sqlx::query_scalar(
                    "SELECT state FROM chat_prompts WHERE install_id=$1 AND target_id=$2",
                )
                .bind(install_id)
                .bind(silent_doc)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    held_dm_after, "closed",
                    "held Case-3 unposted chat_prompts must be closed on decision so 0 DMs leak"
                );
                assert!(
                    !calls.lock().unwrap().iter().any(|(m, _)| m == "chat.postMessage"),
                    "self-accept within grace window must produce 0 Slack posts"
                );

                // ── 15. Self-accept after post with 0 replies calls chat.delete & deleted=true ─
                calls.lock().unwrap().clear();
                *mock_thread_replies.lock().unwrap() = vec![json!({"ts": "1700000001.000100"})];
                *delete_error.lock().unwrap() = None;
                let del_doc = Uuid::new_v4();
                let del_content = format!(
                    "---\nid: {del_doc}\ntype: decision\ntitle: \"Delete Empty Self-Accept\"\nsupabuild:\n  status: proposed\n  deciders: [\"team\"]\n---\nDelete body.\n"
                );
                let head_before_del: Uuid = sqlx::query_scalar(
                    "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
                )
                .bind(project)
                .fetch_one(&pool)
                .await?;
                let pub_del = knowledge_files::execute(
                    &state,
                    &approver1_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "align-pub-del",
                        "expectedRevision": head_before_del,
                        "changed": [{ "id": del_doc, "path": "decisions/del.md", "content": del_content }]
                    }),
                )
                .await?;
                let rev_del = Uuid::parse_str(pub_del["revision"].as_str().unwrap())?;
                let del_card_id: Uuid = sqlx::query_scalar(
                    "SELECT id FROM slack_alignment_cards WHERE install_id=$1 AND document_id=$2",
                )
                .bind(install_id)
                .bind(del_doc)
                .fetch_one(&pool)
                .await?;
                expire_post_grace(&pool, del_card_id).await?;
                let del_claimed = claim_next_unposted(&pool).await?.expect("claim del card");
                post_card_with_install(&state, &install, &del_claimed).await?;
                calls.lock().unwrap().clear();

                knowledge_files::acceptance::decide_as_member(
                    &state,
                    &approver1_grant,
                    "studio-del-self-accept",
                    knowledge_files::acceptance::Decide {
                        file_id: del_doc,
                        revision: rev_del,
                        action: "accept".into(),
                        rationale: String::new(),
                    },
                    knowledge_files::acceptance::Channel::Studio,
                )
                .await?;
                let del_settled = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(del_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                assert_eq!(del_settled.detail["deleteIfEmpty"], json!(true));
                settle_card_with_install(&state, &install, &del_settled).await?;
                let (del_state, del_detail): (String, Value) = sqlx::query_as(
                    "SELECT state, detail FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(del_card_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(del_state, "closed");
                assert_eq!(del_detail["shown"], json!(true));
                assert_eq!(del_detail["deleted"], json!(true));
                assert!(del_detail.get("deleteIfEmpty").is_none());
                {
                    let log = calls.lock().unwrap();
                    assert!(log.iter().any(|(m, _)| m == "conversations.replies"));
                    assert!(log.iter().any(|(m, _)| m == "chat.delete"));
                    assert!(
                        !log.iter().any(|(m, _)| m == "chat.update"),
                        "empty self-accept must delete rather than update; calls={log:?}"
                    );
                }

                // ── 16. Self-accept after post with >=1 reply keeps message & uses chat.update ─
                // 16a: Thread reply detected via `conversations.replies` (even without local flag).
                calls.lock().unwrap().clear();
                *mock_thread_replies.lock().unwrap() = vec![
                    json!({"ts": "1700000010.000100"}),
                    json!({"ts": "1700000010.000200", "text": "Wait, let us discuss"}),
                ];
                let replied_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, message_ts, state, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN','1700000010.000100','settled',$6)",
                )
                .bind(replied_card_id)
                .bind(install_id)
                .bind(project)
                .bind(Uuid::new_v4())
                .bind(Uuid::new_v4())
                .bind(json!({
                    "decide": true,
                    "text": "Replied Card",
                    "proposedById": approver1.to_string(),
                    "deleteIfEmpty": true,
                    "outcome": {"answer": "Accepted", "name": "Approver One", "at": 1700000000},
                    "card": {"title": "Replied Card"}
                }))
                .execute(&pool)
                .await?;
                let replied_row = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(replied_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                settle_card_with_install(&state, &install, &replied_row).await?;
                let (replied_state, replied_detail): (String, Value) = sqlx::query_as(
                    "SELECT state, detail FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(replied_card_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(replied_state, "settled");
                assert_eq!(replied_detail["shown"], json!(true));
                assert!(replied_detail.get("deleted").is_none());
                {
                    let log = calls.lock().unwrap();
                    assert!(log.iter().any(|(m, _)| m == "conversations.replies"));
                    assert!(!log.iter().any(|(m, _)| m == "chat.delete"));
                    assert!(log.iter().any(|(m, _)| m == "chat.update"));
                }

                // 16b: Local `hasReplies` flag set by `handle_reply` skips `conversations.replies` & `chat.delete`.
                let card_has_replies: Option<bool> = sqlx::query_scalar(
                    "SELECT (detail->>'hasReplies')::boolean FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(card.id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    card_has_replies,
                    Some(true),
                    "handle_reply in section 5 must set detail.hasReplies = true"
                );

                // ── 17. chat.delete permanent error (cant_delete_message) falls back to chat.update ─
                calls.lock().unwrap().clear();
                *mock_thread_replies.lock().unwrap() = vec![json!({"ts": "1700000011.000100"})];
                *delete_error.lock().unwrap() = Some("cant_delete_message".into());
                let cant_del_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, message_ts, state, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN','1700000011.000100','settled',$6)",
                )
                .bind(cant_del_id)
                .bind(install_id)
                .bind(project)
                .bind(Uuid::new_v4())
                .bind(Uuid::new_v4())
                .bind(json!({
                    "decide": true,
                    "text": "Cant Delete Card",
                    "proposedById": approver1.to_string(),
                    "deleteIfEmpty": true,
                    "outcome": {"answer": "Accepted", "name": "Approver One", "at": 1700000000},
                    "card": {"title": "Cant Delete Card"}
                }))
                .execute(&pool)
                .await?;
                let cant_del_row = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(cant_del_id)
                    .fetch_one(&pool)
                    .await?,
                );
                settle_card_with_install(&state, &install, &cant_del_row).await?;
                *delete_error.lock().unwrap() = None;
                let (cant_del_state, cant_del_detail): (String, Value) = sqlx::query_as(
                    "SELECT state, detail FROM slack_alignment_cards WHERE id=$1",
                )
                .bind(cant_del_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(cant_del_state, "settled");
                assert_eq!(cant_del_detail["shown"], json!(true));
                assert!(cant_del_detail.get("deleted").is_none());
                {
                    let log = calls.lock().unwrap();
                    assert!(log.iter().any(|(m, _)| m == "chat.delete"));
                    assert!(
                        log.iter().any(|(m, _)| m == "chat.update"),
                        "cant_delete_message must gracefully fall back to chat.update; calls={log:?}"
                    );
                }

                // ── 18. Different decider or outside 3-min window uses normal chat.update ────
                // 18a: Different decider (approver2 accepts approver1's posted card).
                calls.lock().unwrap().clear();
                let diff_doc = Uuid::new_v4();
                let diff_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, message_ts, state, detail) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN','1700000012.000100','open',$6)",
                )
                .bind(diff_card_id)
                .bind(install_id)
                .bind(project)
                .bind(diff_doc)
                .bind(Uuid::new_v4())
                .bind(json!({
                    "decide": true,
                    "text": "Different Decider Card",
                    "proposedById": approver1.to_string(),
                    "card": {"title": "Different Decider Card"}
                }))
                .execute(&pool)
                .await?;
                on_proposal_decided(
                    &pool,
                    org,
                    project,
                    diff_doc,
                    Some(approver2),
                    "accept",
                    "",
                )
                .await;
                let diff_row = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(diff_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                assert!(
                    diff_row.detail.get("deleteIfEmpty").is_none(),
                    "different decider must NOT set deleteIfEmpty"
                );
                settle_card_with_install(&state, &install, &diff_row).await?;
                {
                    let log = calls.lock().unwrap();
                    assert!(!log.iter().any(|(m, _)| m == "conversations.replies"));
                    assert!(!log.iter().any(|(m, _)| m == "chat.delete"));
                    assert!(log.iter().any(|(m, _)| m == "chat.update"));
                }

                // 18b: Same decider outside 3-minute window (created_at backdated 200s).
                calls.lock().unwrap().clear();
                let old_doc = Uuid::new_v4();
                let old_card_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO slack_alignment_cards \
                         (id, install_id, project_id, document_id, asked_revision, channel_id, message_ts, state, detail, created_at) \
                     VALUES ($1,$2,$3,$4,$5,'C_ALIGN','1700000013.000100','open',$6, now() - interval '200 seconds')",
                )
                .bind(old_card_id)
                .bind(install_id)
                .bind(project)
                .bind(old_doc)
                .bind(Uuid::new_v4())
                .bind(json!({
                    "decide": true,
                    "text": "Old Self-Accept Card",
                    "proposedById": approver1.to_string(),
                    "card": {"title": "Old Self-Accept Card"}
                }))
                .execute(&pool)
                .await?;
                on_proposal_decided(
                    &pool,
                    org,
                    project,
                    old_doc,
                    Some(approver1),
                    "accept",
                    "",
                )
                .await;
                let old_row = card_from_row(
                    sqlx::query(
                        "SELECT id, install_id, project_id, document_id, asked_revision, \
                                channel_id, message_ts, state, detail, attempts \
                         FROM slack_alignment_cards WHERE id=$1",
                    )
                    .bind(old_card_id)
                    .fetch_one(&pool)
                    .await?,
                );
                assert!(
                    old_row.detail.get("deleteIfEmpty").is_none(),
                    "self-accept outside 3-min window must NOT set deleteIfEmpty"
                );
                settle_card_with_install(&state, &install, &old_row).await?;
                {
                    let log = calls.lock().unwrap();
                    assert!(!log.iter().any(|(m, _)| m == "conversations.replies"));
                    assert!(!log.iter().any(|(m, _)| m == "chat.delete"));
                    assert!(log.iter().any(|(m, _)| m == "chat.update"));
                }

                // ── 19. A card goes only where everyone may read the proposal and its thread ─
                use crate::thread_conversation::readers::fixture;
                let grant = |slack_user: &str, actor_id| crate::agent_access::Grant {
                    id: conn_ids[slack_user],
                    org_id: org,
                    project_id: project,
                    actor_id,
                    client_id: "slack".into(),
                };
                let owner = grant("U_APPROVER", approver1);
                let place = (install_id, project);
                clear_health_cache();
                calls.lock().unwrap().clear();

                let open_doc = fixture::document(&state, &owner, project).await?;
                let open_card = pay_card(&pool, place, "C_ALIGN", open_doc, None).await?;
                post_card_with_install(&state, &install, &open_card).await?;
                assert_eq!(posts(&calls), 1, "a proposal everyone reads is posted");

                let closed_doc = fixture::document(&state, &owner, project).await?;
                fixture::deny(&state, &grant("U_READER", reader), closed_doc).await?;
                let refused = pay_card(&pool, place, "C_ALIGN", closed_doc, None).await?;
                post_card_with_install(&state, &install, &refused).await?;
                let refused = read_card(&pool, refused.id).await?;
                assert_eq!(refused.state, "closed");
                assert_eq!(refused.detail["closedReason"], "document_non_reader");
                assert_eq!(posts(&calls), 1, "one reader of the channel may not read it");

                // The same document in a channel of the people who may read it.
                let shown = pay_card(&pool, place, "C_APPROVERS", closed_doc, None).await?;
                post_card_with_install(&state, &install, &shown).await?;
                let shown = read_card(&pool, shown.id).await?;
                assert_eq!(shown.state, "open");
                assert!(shown.message_ts.is_some());
                assert_eq!(posts(&calls), 2);

                // A file under the project's access, first discussed on a private thread.
                let thread = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                    .bind(thread).bind(org).bind(project).bind(approver1)
                    .execute(&pool).await?;
                fixture::keep_to(&state, &owner, thread).await?;
                let named = pay_card(&pool, place, "C_ALIGN", Uuid::new_v4(), Some(thread)).await?;
                post_card_with_install(&state, &install, &named).await?;
                assert_eq!(read_card(&pool, named.id).await?.state, "closed");
                assert_eq!(posts(&calls), 2, "the card would name a thread not all may read");

                // Access narrowed after the card was posted: a new revision is not shown there.
                fixture::deny(&state, &grant("U_APPROVER2", approver2), closed_doc).await?;
                sqlx::query("UPDATE slack_alignment_cards SET detail=detail || '{\"needsRefresh\":true}' WHERE id=$1")
                    .bind(shown.id)
                    .execute(&pool)
                    .await?;
                calls.lock().unwrap().clear();
                let shown = read_card(&pool, shown.id).await?;
                refresh_card_with_install(&state, &install, &shown).await?;
                let withdrawn = read_card(&pool, shown.id).await?;
                assert_eq!(withdrawn.state, "closed");
                assert!(withdrawn.detail.get("needsRefresh").is_none());
                assert!(!withdrawn.detail.to_string().contains("Pay bands"));
                assert_eq!(posts(&calls), 0, "no note on what changed");
                assert_withdrawn(&calls);

                // Nor is an outcome and its reason written onto such a card.
                let decided = pay_card(&pool, place, "C_APPROVERS", closed_doc, None).await?;
                sqlx::query("UPDATE slack_alignment_cards SET state='settled',message_ts='1700000201.000100',detail=detail || $2 WHERE id=$1")
                    .bind(decided.id)
                    .bind(json!({"outcome": {"answer": "Accepted: Pay bands stay", "name": "Approver One"}}))
                    .execute(&pool)
                    .await?;
                calls.lock().unwrap().clear();
                let decided = read_card(&pool, decided.id).await?;
                settle_card_with_install(&state, &install, &decided).await?;
                let decided = read_card(&pool, decided.id).await?;
                assert_eq!(decided.state, "closed");
                assert_eq!(decided.detail["shown"], true, "and it is not tried again");
                assert_withdrawn(&calls);

                // A click draws the card again, so it withdraws it and decides nothing.
                let clicked = pay_card(&pool, place, "C_APPROVERS", closed_doc, None).await?;
                sqlx::query("UPDATE slack_alignment_cards SET message_ts='1700000202.000100' WHERE id=$1")
                    .bind(clicked.id)
                    .execute(&pool)
                    .await?;
                calls.lock().unwrap().clear();
                let click = AlignmentDecisionClick {
                    user: "U_APPROVER".into(),
                    conversation: "C_APPROVERS".into(),
                    message_ts: "1700000202.000100".into(),
                    card_id: clicked.id,
                    action: "accept".into(),
                };
                assert!(handle_click(&state, &install, click, "ev-withdrawn").await?);
                let clicked = read_card(&pool, clicked.id).await?;
                assert_eq!(clicked.state, "closed");
                assert!(clicked.detail.get("outcome").is_none());
                assert_withdrawn(&calls);

                Ok(())
            }
        })
        .await
    }
}
