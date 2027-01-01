//! Slack link unfurling (`link_shared` → `chat.unfurl`) and Work Object Flexpane details
//! (`entity_details_requested` → `entity.presentDetails`) for Hamster links.
//!
//! Supports:
//! - **Threads** (`/threads/{uuid}` and `/#thread={uuid}`): shared 2-line [`ThreadCard`] layout.
//! - **Changes** (`/projects/{project}/changes/{submission}` and `/#releases?project=...&change=...`)
//! - **Knowledge documents & Decisions** (`/projects/{project}/knowledge/{doc}` and `/#knowledge&project=...&doc=...`)
//! - **Signals Incidents** (`/projects/{project}/incidents/{id}` and `/#signals&view=incidents&signal=...&project=...`)
//!
//! Privacy is fail-closed (consistent with decisions `2adb7cca` and `faee83e1` §3.3):
//! - Link host must match this instance's `public_origin`, and the entity must belong to
//!   `install.org_id` (no cross-org unfurling).
//! - The sharer (`event.user`) must have a live `chat_links` + `agent_connections` link on
//!   `install.id` and `read` permission on the target entity. Unlinked sharers receive a quiet,
//!   deduped one-time DM nudging them to link their account while the unfurl is skipped.
//! - In a verified unshared 1:1 DM with the sharer, only the sharer needs read access.
//! - In a closed private channel or group DM (≤50 members, no unlinked or external users), every
//!   human member must be linked and authorized.
//! - In an unshared, non-external public channel, links unfurl only when every active org member
//!   can read the target project (and, for Knowledge docs, the specific doc). Restricted projects,
//!   restricted docs, Slack Connect / shared channels, and any check error fail closed.

use super::{
    Install,
    slack::{EntityDetailsRequestedEvent, LinkSharedEvent, UnfurlChannel},
    thread_card::{StateEmphasis, ThreadCard, ThreadCardState},
    thread_list,
};
use crate::{AppState, error::AppResult, knowledge_files, media};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::HashSet;
use uuid::Uuid;

/// Maximum deduplicated Hamster links unfurled from a single `link_shared` event.
const MAX_UNFURLS_PER_MESSAGE: usize = 5;

/// Maximum length of a 1-line knowledge document excerpt in an unfurl card.
const EXCERPT_MAX_CHARS: usize = 120;

/// Maximum length of a markdown description in a Slack Work Object Flexpane view.
const FLEXPANE_DESC_MAX_CHARS: usize = 4000;

/// Maximum length of the latest-update snippet inside a thread Flexpane description.
const FLEXPANE_MESSAGE_MAX_CHARS: usize = 1200;

/// Maximum length of an open-question snippet inside a thread Flexpane description.
const FLEXPANE_QUESTION_MAX_CHARS: usize = 600;

/// Maximum length of a `note` custom field in a Slack Work Object Flexpane view.
const FLEXPANE_NOTE_MAX_CHARS: usize = 300;

/// Queued Accept or Reject button click from Slack's Work Object Flexpane on a proposed
/// knowledge document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FlexpaneDecisionClick {
    pub action: String,
    pub user: String,
    pub trigger_id: String,
    pub project_id: Uuid,
    pub doc_id: Uuid,
    pub revision: Uuid,
}

impl FlexpaneDecisionClick {
    pub(crate) const KIND: &'static str = "flexpane_decision_click";

    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"].as_str() != Some(Self::KIND) {
            return None;
        }
        let action = envelope["action"].as_str()?;
        if !matches!(action, "accept" | "reject") {
            return None;
        }
        let user = envelope["user"].as_str().filter(|s| !s.is_empty())?;
        let trigger_id = envelope["triggerId"].as_str().filter(|s| !s.is_empty())?;
        let project_id = Uuid::parse_str(envelope["projectId"].as_str()?).ok()?;
        let doc_id = Uuid::parse_str(envelope["docId"].as_str()?).ok()?;
        let revision = Uuid::parse_str(envelope["revision"].as_str()?).ok()?;
        Some(Self {
            action: action.to_owned(),
            user: user.to_owned(),
            trigger_id: trigger_id.to_owned(),
            project_id,
            doc_id,
            revision,
        })
    }
}

/// Queued Approve and merge or Reject button click from Slack's Work Object Flexpane on a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FlexpaneChangeClick {
    pub action: String,
    pub user: String,
    pub trigger_id: String,
    pub project_id: Uuid,
    pub submission_id: Uuid,
    pub head_sha: String,
}

impl FlexpaneChangeClick {
    pub(crate) const KIND: &'static str = "flexpane_change_click";

    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"].as_str() != Some(Self::KIND) {
            return None;
        }
        let action = envelope["action"].as_str()?;
        if !matches!(action, "approve" | "reject") {
            return None;
        }
        let user = envelope["user"].as_str().filter(|s| !s.is_empty())?;
        let trigger_id = envelope["triggerId"].as_str().filter(|s| !s.is_empty())?;
        let project_id = Uuid::parse_str(envelope["projectId"].as_str()?).ok()?;
        let submission_id = Uuid::parse_str(envelope["submissionId"].as_str()?).ok()?;
        let head_sha = envelope["headSha"].as_str().map(str::trim).filter(|s| {
            !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
        })?;
        Some(Self {
            action: action.to_owned(),
            user: user.to_owned(),
            trigger_id: trigger_id.to_owned(),
            project_id,
            submission_id,
            head_sha: head_sha.to_owned(),
        })
    }
}

/// Queued Reopen thread button click from Slack's Work Object Flexpane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FlexpaneThreadLifecycleClick {
    pub user: String,
    pub trigger_id: String,
    pub thread_id: Uuid,
}

impl FlexpaneThreadLifecycleClick {
    pub(crate) const KIND: &'static str = "flexpane_thread_lifecycle_click";

    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"].as_str() != Some(Self::KIND) {
            return None;
        }
        // Close asks for a reason in a form (`slack/views/close.rs`), so it is never saved from here.
        if envelope["action"] != "reopen" {
            return None;
        }
        let user = envelope["user"].as_str().filter(|s| !s.is_empty())?;
        let trigger_id = envelope["triggerId"].as_str().filter(|s| !s.is_empty())?;
        let thread_id = Uuid::parse_str(envelope["threadId"].as_str()?).ok()?;
        Some(Self {
            user: user.to_owned(),
            trigger_id: trigger_id.to_owned(),
            thread_id,
        })
    }
}

/// Audience scope verified for a `link_shared` channel before evaluating individual links.
enum UnfurlAudience {
    DirectIm,
    ClosedPrivate(Vec<Uuid>),
    OrgPublic,
}

/// Rendered classic Block Kit card plus optional Slack Work Object entity metadata for one link.
struct UnfurlEntry {
    card: Value,
    entity: Value,
}

/// A link recorded in `chat_unfurls` for live state refreshes.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrackedLink {
    url: String,
    kind: String,
    project_id: Option<Uuid>,
    entity_id: Uuid,
}

impl TrackedLink {
    fn from_target(url: String, target: &UnfurlTarget) -> Self {
        match *target {
            UnfurlTarget::Thread(id) => Self {
                url,
                kind: "thread".into(),
                project_id: None,
                entity_id: id,
            },
            UnfurlTarget::Change {
                project,
                submission,
            } => Self {
                url,
                kind: "change".into(),
                project_id: Some(project),
                entity_id: submission,
            },
            UnfurlTarget::Knowledge { project, doc } => Self {
                url,
                kind: "knowledge".into(),
                project_id: Some(project),
                entity_id: doc,
            },
            UnfurlTarget::Incident { project, incident } => Self {
                url,
                kind: "incident".into(),
                project_id: Some(project),
                entity_id: incident,
            },
        }
    }

    fn to_target(&self) -> Option<UnfurlTarget> {
        match self.kind.as_str() {
            "thread" => Some(UnfurlTarget::Thread(self.entity_id)),
            "change" => Some(UnfurlTarget::Change {
                project: self.project_id?,
                submission: self.entity_id,
            }),
            "knowledge" => Some(UnfurlTarget::Knowledge {
                project: self.project_id?,
                doc: self.entity_id,
            }),
            "incident" => Some(UnfurlTarget::Incident {
                project: self.project_id?,
                incident: self.entity_id,
            }),
            _ => None,
        }
    }
}

fn channel_kind_label(kind: UnfurlChannel) -> &'static str {
    match kind {
        UnfurlChannel::DirectIm => "direct_im",
        UnfurlChannel::ClosedPrivate => "closed_private",
        UnfurlChannel::OrgPublic => "org_public",
        UnfurlChannel::Ineligible => "ineligible",
    }
}

fn unfurl_hash(unfurls: &Value, entities: &[Value]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(unfurls.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(Value::Array(entities.to_vec()).to_string().as_bytes());
    hex::encode(hasher.finalize())
}

/// Parsed Hamster link target eligible for Slack unfurling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnfurlTarget {
    Thread(Uuid),
    Change { project: Uuid, submission: Uuid },
    Knowledge { project: Uuid, doc: Uuid },
    Incident { project: Uuid, incident: Uuid },
}

/// Parses any supported Hamster URL on `expected_host` into an [`UnfurlTarget`].
pub(crate) fn parse_unfurl_url(raw_url: &str, expected_host: &str) -> Option<UnfurlTarget> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case(expected_host.trim()) {
        return None;
    }

    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();

    // 1. Canonical path share URLs
    match segments.as_slice() {
        ["threads", id] => return Uuid::parse_str(id).ok().map(UnfurlTarget::Thread),
        ["projects", project, "changes", change] => {
            let project = Uuid::parse_str(project).ok()?;
            let submission = parse_submission_id(change)?;
            return Some(UnfurlTarget::Change {
                project,
                submission,
            });
        }
        ["projects", project, "knowledge", doc] => {
            let project = Uuid::parse_str(project).ok()?;
            let doc = Uuid::parse_str(doc).ok()?;
            return Some(UnfurlTarget::Knowledge { project, doc });
        }
        ["projects", project, "incidents", incident] => {
            let project = Uuid::parse_str(project).ok()?;
            let incident = Uuid::parse_str(incident).ok()?;
            return Some(UnfurlTarget::Incident { project, incident });
        }
        _ => {}
    }

    // 2. Hash-fragment web URLs (root path only)
    if !segments.is_empty() {
        return None;
    }
    let fragment = parsed.fragment()?;

    // 2a. /#releases?project={uuid}&change={submission_id}
    if let Some(query) = fragment.strip_prefix("releases?") {
        let mut project = None;
        let mut submission = None;
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "project" => project = Uuid::parse_str(value.trim()).ok(),
                "change" => submission = parse_submission_id(value.trim()),
                _ => {}
            }
        }
        if let (Some(project), Some(submission)) = (project, submission) {
            return Some(UnfurlTarget::Change {
                project,
                submission,
            });
        }
        return None;
    }

    // 2b. /#thread={uuid}[&...], /#knowledge&project={uuid}&doc={uuid},
    //     /#signals&view=incidents&signal={uuid}&project={uuid}
    let mut is_knowledge = false;
    let mut is_signals = false;
    let mut view: Option<String> = None;
    let mut thread: Option<Uuid> = None;
    let mut project: Option<Uuid> = None;
    let mut doc: Option<Uuid> = None;
    let mut signal: Option<Uuid> = None;

    for (key, value) in url::form_urlencoded::parse(fragment.as_bytes()) {
        match key.as_ref() {
            "thread" => thread = Uuid::parse_str(value.trim()).ok(),
            "knowledge" => is_knowledge = true,
            "signals" => is_signals = true,
            "view" => view = Some(value.trim().to_owned()),
            "project" => project = Uuid::parse_str(value.trim()).ok(),
            "doc" => doc = Uuid::parse_str(value.trim()).ok(),
            "signal" => signal = Uuid::parse_str(value.trim()).ok(),
            _ => {}
        }
    }

    if let Some(id) = thread {
        return Some(UnfurlTarget::Thread(id));
    }
    if is_knowledge && let (Some(project), Some(doc)) = (project, doc) {
        return Some(UnfurlTarget::Knowledge { project, doc });
    }
    if is_signals
        && view.as_deref() == Some("incidents")
        && let (Some(project), Some(incident)) = (project, signal)
    {
        return Some(UnfurlTarget::Incident { project, incident });
    }

    None
}

fn parse_submission_id(raw: &str) -> Option<Uuid> {
    let decoded = raw.replace("%3A", ":").replace("%3a", ":");
    let stripped = decoded.strip_prefix("submission:").unwrap_or(&decoded);
    Uuid::parse_str(stripped.trim()).ok()
}

pub(crate) fn change_url_for_origin(origin: &str, project_id: Uuid, submission_id: Uuid) -> String {
    format!(
        "{}/projects/{project_id}/changes/submission:{submission_id}",
        origin.trim_end_matches('/')
    )
}

pub(crate) fn knowledge_url_for_origin(origin: &str, project_id: Uuid, doc_id: Uuid) -> String {
    format!(
        "{}/projects/{project_id}/knowledge/{doc_id}",
        origin.trim_end_matches('/')
    )
}

pub(crate) fn incident_url_for_origin(origin: &str, project_id: Uuid, incident_id: Uuid) -> String {
    format!(
        "{}/projects/{project_id}/incidents/{incident_id}",
        origin.trim_end_matches('/')
    )
}

/// True when a URL targets `expected_host` at the root path with no fragment, which is the
/// exact shape produced when Slack strips a legacy `#fragment` (e.g. `/#thread=...` -> `/`).
fn is_suspected_stripped_fragment_url(raw_url: &str, expected_host: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "https" | "http") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if !host.eq_ignore_ascii_case(expected_host.trim()) {
        return false;
    }
    let has_path_segments = parsed
        .path_segments()
        .is_some_and(|mut s| s.any(|seg| !seg.is_empty()));
    !has_path_segments && parsed.fragment().is_none()
}

/// Handles a queued Slack `link_shared` event. Returns `Ok(true)` when at least one link was
/// sent to `chat.unfurl`, or `Ok(false)` when all links were ignored or skipped.
pub(crate) async fn handle(
    state: &AppState,
    install: &Install,
    event: LinkSharedEvent,
) -> AppResult<bool> {
    let public_origin = super::public_origin(state);
    let Some(expected_host) = url::Url::parse(&public_origin)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
    else {
        tracing::info!(
            install = %install.id,
            channel = %event.channel,
            reason = "invalid_public_origin",
            "skipping unfurl: public origin has no host"
        );
        return Ok(false);
    };

    // Deduplicate by exact URL string (preserving order) and cap per message.
    let link_count = event.links.len();
    let mut suspected_stripped_fragment = false;
    let mut seen = HashSet::new();
    let targets: Vec<(String, UnfurlTarget)> = event
        .links
        .into_iter()
        .filter(|url| seen.insert(url.clone()))
        .filter_map(|url| {
            if let Some(target) = parse_unfurl_url(&url, &expected_host) {
                Some((url, target))
            } else {
                if is_suspected_stripped_fragment_url(&url, &expected_host) {
                    suspected_stripped_fragment = true;
                }
                None
            }
        })
        .take(MAX_UNFURLS_PER_MESSAGE)
        .collect();
    if targets.is_empty() {
        let reason = if suspected_stripped_fragment {
            "stripped_fragment_or_root_url"
        } else {
            "no_matching_target_urls"
        };
        tracing::info!(
            install = %install.id,
            channel = %event.channel,
            link_count,
            suspected_stripped_fragment,
            reason,
            "skipping unfurl: no supported Hamster target URLs"
        );
        return Ok(false);
    }

    // Resolve the install's organization so cross-org links never unfurl.
    let Some(install_org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?
    else {
        tracing::info!(
            install = %install.id,
            channel = %event.channel,
            reason = "install_not_found_or_revoked",
            "skipping unfurl: chat install missing or revoked"
        );
        return Ok(false);
    };

    // Classify the channel first so external Slack Connect / ineligible channels fail closed
    // before we even consider nudging an unlinked user. A busy or unreachable Slack retries the
    // event rather than losing the preview.
    let channel =
        match super::slack::api::conversation_info_once(&install.token, &event.channel).await? {
            Ok(channel) => channel,
            Err(slack_error) => {
                tracing::info!(
                    install = %install.id,
                    channel = %event.channel,
                    slack_error,
                    reason = "channel_verify_failed",
                    "skipping unfurl: Slack refused the channel lookup"
                );
                return Ok(false);
            }
        };
    let channel_kind = super::slack::unfurl_channel_kind(&channel, &event.user);
    if channel_kind == UnfurlChannel::Ineligible {
        tracing::info!(
            install = %install.id,
            channel = %event.channel,
            reason = "ineligible_channel",
            "skipping unfurl: channel is ineligible (e.g. Slack Connect or unsupported type)"
        );
        return Ok(false);
    }

    // Sharer must have a live link + active connection on this install.
    let Some(actor_id) = super::audience::linked_actor(state, install.id, &event.user).await?
    else {
        tracing::info!(
            install = %install.id,
            channel = %event.channel,
            channel_kind = channel_kind_label(channel_kind),
            reason = "unlinked_sharer",
            "skipping unfurl: sharer is not linked"
        );
        maybe_nudge_unlinked_user(state, install, &event.user).await;
        return Ok(false);
    };

    // For closed private channels, resolve the linked member list once so multi-link messages
    // do not repeat `conversations.members` + `users.info` calls per link.
    let audience = match channel_kind {
        UnfurlChannel::DirectIm => UnfurlAudience::DirectIm,
        UnfurlChannel::ClosedPrivate => {
            match super::audience::private_linked_actors_verified_closed(
                state,
                install,
                &event.channel,
            )
            .await
            {
                Ok(Some(actors)) => UnfurlAudience::ClosedPrivate(actors),
                Ok(None) => {
                    tracing::info!(
                        install = %install.id,
                        channel = %event.channel,
                        reason = "private_audience_ineligible",
                        "skipping unfurl: private channel has unlinked members or exceeds member cap"
                    );
                    return Ok(false);
                }
                Err(error) => {
                    tracing::info!(
                        %error,
                        install = %install.id,
                        channel = %event.channel,
                        reason = "private_audience_verify_failed",
                        "skipping unfurl: audience unknown"
                    );
                    return Ok(false);
                }
            }
        }
        UnfurlChannel::OrgPublic => UnfurlAudience::OrgPublic,
        UnfurlChannel::Ineligible => return Ok(false),
    };

    let target_count = targets.len();
    let mut unfurls = Map::new();
    let mut entities = Vec::new();
    let mut tracked_links = Vec::new();
    for (raw_url, target) in targets {
        let entry = render_target(
            state,
            install_org_id,
            actor_id,
            &audience,
            &public_origin,
            &raw_url,
            &target,
        )
        .await?;
        if let Some(UnfurlEntry { card, entity }) = entry {
            tracked_links.push(TrackedLink::from_target(raw_url.clone(), &target));
            unfurls.insert(raw_url, card);
            entities.push(entity);
        }
    }

    if unfurls.is_empty() {
        tracing::info!(
            install = %install.id,
            channel = %event.channel,
            channel_kind = channel_kind_label(channel_kind),
            target_count,
            reason = "all_targets_skipped",
            "skipping unfurl: no target passed permission and audience checks"
        );
        return Ok(false);
    }

    let unfurls_value = Value::Object(unfurls);
    let card_hash = unfurl_hash(&unfurls_value, &entities);
    let metadata = (install.app_version >= super::slack::MANIFEST_VERSION_WORK_OBJECTS
        && !entities.is_empty())
    .then(|| json!({ "entities": entities }));

    let ok = super::slack::api::unfurl(
        &install.token,
        &event.channel,
        &event.message_ts,
        unfurls_value,
        metadata,
    )
    .await?;

    if ok
        && let Err(error) = record_unfurl(
            &state.pool,
            install.id,
            install_org_id,
            &event.channel,
            &event.message_ts,
            actor_id,
            channel_kind_label(channel_kind),
            &tracked_links,
            &card_hash,
        )
        .await
    {
        tracing::warn!(%error, install = %install.id, "could not record unfurl for live updates");
    }
    Ok(ok)
}

async fn render_target(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    audience: &UnfurlAudience,
    public_origin: &str,
    raw_url: &str,
    target: &UnfurlTarget,
) -> AppResult<Option<UnfurlEntry>> {
    match *target {
        UnfurlTarget::Thread(thread_id) => {
            unfurl_thread(
                state,
                install_org_id,
                actor_id,
                audience,
                public_origin,
                raw_url,
                thread_id,
            )
            .await
        }
        UnfurlTarget::Change {
            project,
            submission,
        } => {
            unfurl_change(
                state,
                install_org_id,
                actor_id,
                audience,
                public_origin,
                raw_url,
                project,
                submission,
            )
            .await
        }
        UnfurlTarget::Knowledge { project, doc } => {
            unfurl_knowledge(
                state,
                install_org_id,
                actor_id,
                audience,
                public_origin,
                raw_url,
                project,
                doc,
            )
            .await
        }
        UnfurlTarget::Incident { project, incident } => {
            unfurl_incident(
                state,
                install_org_id,
                actor_id,
                audience,
                public_origin,
                raw_url,
                project,
                incident,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_unfurl(
    pool: &sqlx::PgPool,
    install_id: Uuid,
    org_id: Uuid,
    channel_id: &str,
    message_ts: &str,
    sharer_actor_id: Uuid,
    channel_kind: &str,
    links: &[TrackedLink],
    card_hash: &str,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    // Slack may fire multiple `link_shared` events for the same `(channel_id, message_ts)`
    // (e.g. one per link in a multi-link message). Merge newly unfurled links with any already
    // recorded on this message so earlier links stay tracked for live updates. The merge runs in
    // the conflict update, under the row lock, so two events recording the message's first
    // preview at once both keep their links; a repeated URL keeps its slot and takes the latest.
    let links_json = serde_json::to_value(links).unwrap_or_else(|_| json!([]));

    let unfurl_id: Uuid = sqlx::query_scalar(
        "INSERT INTO chat_unfurls \
            (install_id, org_id, channel_id, message_ts, sharer_actor_id, channel_kind, links, card_hash) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (install_id, channel_id, message_ts) DO UPDATE SET \
            links = ( \
                SELECT COALESCE(jsonb_agg(link ORDER BY first_pos), '[]'::jsonb) \
                FROM ( \
                    SELECT DISTINCT ON (link->>'url') link, \
                        min(pos) OVER (PARTITION BY link->>'url') AS first_pos \
                    FROM jsonb_array_elements(chat_unfurls.links || EXCLUDED.links) \
                        WITH ORDINALITY AS entry(link, pos) \
                    ORDER BY link->>'url', pos DESC \
                ) AS latest \
            ), \
            card_hash = EXCLUDED.card_hash, \
            channel_kind = EXCLUDED.channel_kind, \
            dirty_at = NULL, \
            expires_at = now() + interval '7 days', \
            updated_at = now() \
         RETURNING id",
    )
    .bind(install_id)
    .bind(org_id)
    .bind(channel_id)
    .bind(message_ts)
    .bind(sharer_actor_id)
    .bind(channel_kind)
    .bind(links_json)
    .bind(card_hash)
    .fetch_one(&mut *tx)
    .await?;

    for link in links {
        sqlx::query(
            "INSERT INTO chat_unfurl_targets (unfurl_id, kind, entity_id) \
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(unfurl_id)
        .bind(&link.kind)
        .bind(link.entity_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Marks any live Slack unfurls referencing `(kind, entity_id)` as dirty and wakes the chat
/// worker so their inline cards refresh immediately (event-driven, zero polling).
pub(crate) async fn mark_dirty(pool: &sqlx::PgPool, kind: &str, entity_id: Uuid) {
    let updated = sqlx::query(
        "UPDATE chat_unfurls u \
         SET dirty_at = now() \
         FROM chat_unfurl_targets t \
         WHERE t.unfurl_id = u.id \
           AND t.kind = $1 \
           AND t.entity_id = $2 \
           AND u.expires_at > now() \
           AND u.dirty_at IS NULL",
    )
    .bind(kind)
    .bind(entity_id)
    .execute(pool)
    .await;
    match updated {
        Ok(res) if res.rows_affected() > 0 => super::worker::wake_unfurls(),
        Ok(_) => {}
        Err(error) => {
            tracing::debug!(%error, kind, %entity_id, "could not mark unfurls dirty");
        }
    }
}

/// Refreshes one dirty `chat_unfurls` row if any of its linked Hamster entities changed state,
/// re-calling `chat.unfurl` on the same `(channel_id, message_ts)` only when the rendered card
/// hash changed. Returns `Ok(true)` when a dirty row was processed.
pub(crate) async fn refresh_next(state: &AppState) -> AppResult<bool> {
    refresh_next_inner(state, None).await
}

async fn refresh_next_inner(state: &AppState, test_install: Option<&Install>) -> AppResult<bool> {
    let mut tx = state.pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT id, install_id, org_id, channel_id, message_ts, sharer_actor_id, channel_kind, \
                links, card_hash \
         FROM chat_unfurls \
         WHERE dirty_at IS NOT NULL AND dirty_at <= now() AND expires_at > now() \
         ORDER BY dirty_at ASC \
         FOR UPDATE SKIP LOCKED \
         LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.commit().await?;
        return Ok(false);
    };
    let id: Uuid = row.get("id");
    let install_id: Uuid = row.get("install_id");
    let org_id: Uuid = row.get("org_id");
    let channel_id: String = row.get("channel_id");
    let message_ts: String = row.get("message_ts");
    let sharer_actor_id: Uuid = row.get("sharer_actor_id");
    let channel_kind: String = row.get("channel_kind");
    let links_val: Value = row.get("links");
    let old_hash: String = row.get("card_hash");

    // Clear `dirty_at` inside the claim transaction so no DB lock is held during Slack API calls.
    sqlx::query("UPDATE chat_unfurls SET dirty_at = NULL WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let owned_install;
    let install: &Install = match test_install {
        Some(inst) if inst.id == install_id => inst,
        _ => match super::install(state, install_id).await? {
            Some(inst) => {
                owned_install = inst;
                &owned_install
            }
            None => {
                let _ = sqlx::query("DELETE FROM chat_unfurls WHERE id = $1")
                    .bind(id)
                    .execute(&state.pool)
                    .await;
                return Ok(true);
            }
        },
    };

    let links: Vec<TrackedLink> = serde_json::from_value(links_val).unwrap_or_default();
    if links.is_empty() {
        let _ = sqlx::query("DELETE FROM chat_unfurls WHERE id = $1")
            .bind(id)
            .execute(&state.pool)
            .await;
        return Ok(true);
    }

    let audience = match channel_kind.as_str() {
        "direct_im" => UnfurlAudience::DirectIm,
        "org_public" | "closed_private" => {
            let token = &install.token;
            let kind = match super::slack::classify_unfurl_channel(token, &channel_id, "").await {
                Ok(kind) if channel_kind_label(kind) == channel_kind => kind,
                _ => return Ok(true),
            };
            if kind == UnfurlChannel::OrgPublic {
                UnfurlAudience::OrgPublic
            } else {
                match super::audience::private_linked_actors_verified_closed(
                    state,
                    install,
                    &channel_id,
                )
                .await
                {
                    Ok(Some(actors)) => UnfurlAudience::ClosedPrivate(actors),
                    Ok(None) | Err(_) => return Ok(true),
                }
            }
        }
        _ => return Ok(true),
    };

    let public_origin = super::public_origin(state);
    let mut unfurls = Map::new();
    let mut entities = Vec::new();
    for link in &links {
        let Some(target) = link.to_target() else {
            continue;
        };
        if let Some(UnfurlEntry { card, entity }) = render_target(
            state,
            org_id,
            sharer_actor_id,
            &audience,
            &public_origin,
            &link.url,
            &target,
        )
        .await?
        {
            unfurls.insert(link.url.clone(), card);
            entities.push(entity);
        }
    }

    if unfurls.is_empty() {
        let _ = sqlx::query("DELETE FROM chat_unfurls WHERE id = $1")
            .bind(id)
            .execute(&state.pool)
            .await;
        return Ok(true);
    }

    let unfurls_value = Value::Object(unfurls);
    let new_hash = unfurl_hash(&unfurls_value, &entities);
    if new_hash == old_hash {
        return Ok(true);
    }

    let metadata = (install.app_version >= super::slack::MANIFEST_VERSION_WORK_OBJECTS
        && !entities.is_empty())
    .then(|| json!({ "entities": entities }));

    match super::slack::api::unfurl(
        &install.token,
        &channel_id,
        &message_ts,
        unfurls_value,
        metadata,
    )
    .await
    {
        Ok(true) => {
            sqlx::query("UPDATE chat_unfurls SET card_hash = $2, updated_at = now() WHERE id = $1")
                .bind(id)
                .bind(&new_hash)
                .execute(&state.pool)
                .await?;
        }
        Ok(false) => {
            // Message deleted or bot removed from channel; stop refreshing.
            let _ = sqlx::query("DELETE FROM chat_unfurls WHERE id = $1")
                .bind(id)
                .execute(&state.pool)
                .await;
        }
        Err(error) => {
            tracing::debug!(%error, unfurl_id = %id, "live unfurl refresh deferred");
            let _ = sqlx::query(
                "UPDATE chat_unfurls SET dirty_at = now() + make_interval(secs => $2) WHERE id = $1 AND dirty_at IS NULL",
            )
            .bind(id)
            .bind(super::slack::api::retry_secs(&error, 30))
            .execute(&state.pool)
            .await;
        }
    }
    Ok(true)
}

/// Prunes expired `chat_unfurls` rows.
pub(crate) async fn prune(pool: &sqlx::PgPool) -> AppResult<()> {
    sqlx::query("DELETE FROM chat_unfurls WHERE expires_at <= now()")
        .execute(pool)
        .await?;
    Ok(())
}

/// Sends a quiet, deduped one-time DM nudging an unlinked Slack user to connect their Hamster
/// account so link previews work. Failures are logged and swallowed.
async fn maybe_nudge_unlinked_user(state: &AppState, install: &Install, external_user_id: &str) {
    let url = match super::link::offer(state, install.id, external_user_id, None).await {
        Ok(Some(url)) => url,
        Ok(None) => return,
        Err(error) => {
            tracing::debug!(
                %error,
                install = %install.id,
                "could not create link offer for unlinked unfurl sharer"
            );
            return;
        }
    };
    let product = studio_core::product_name!();
    let text = format!("Link your {product} account to preview {product} links in Slack.");
    let blocks = vec![
        json!({
            "type": "section",
            "text": { "type": "mrkdwn", "text": text }
        }),
        json!({
            "type": "actions",
            "elements": [{
                "type": "button",
                "action_id": "unfurl_link_account",
                "style": "primary",
                "text": { "type": "plain_text", "text": "Link my account" },
                "url": url,
            }]
        }),
    ];
    if let Err(error) =
        super::slack::api::send_dm_blocks(&install.token, external_user_id, &text, blocks).await
    {
        tracing::debug!(
            %error,
            install = %install.id,
            "could not send link nudge DM to unlinked unfurl sharer"
        );
    }
}

/// Builds a compact at-a-glance subtitle for Slack's inline Work Object card (`display_type`),
/// surfacing a status mark, status label, project, and owner/author directly
/// beneath the title while keeping the Hamster logo clean on the left.
fn work_object_summary(
    card_state: impl Into<Option<ThreadCardState>>,
    status_label: &str,
    meta_parts: &[&str],
) -> String {
    let mut parts = Vec::new();
    let status = status_label.trim();
    if !status.is_empty() {
        parts.push(match card_state.into() {
            Some(state) => state.descriptor().tone.label(status),
            None => status.to_owned(),
        });
    }
    for part in meta_parts {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    fit_chars(&parts.join(" · "), 100)
}

/// Builds a Slack Work Object entity entry for `chat.unfurl` `metadata.entities`.
///
/// Omits a separate `fields.status` / `custom_fields` status row because `display_type`
/// (from [`work_object_summary`]) already surfaces the status mark, status label,
/// project, and owner directly beneath the title; omitting the redundant field shrinks
/// the rendered Slack Work Object card. Flexpane details ([`build_flexpane_metadata`])
/// keep `Status` because their `display_type` is only the plain entity kind.
#[allow(clippy::too_many_arguments)]
fn build_work_object_entity(
    raw_url: &str,
    canonical_url: &str,
    entity_type: &str,
    external_ref_type: &str,
    external_ref_id: String,
    display_type: &str,
    title: &str,
) -> Value {
    let collapsed_title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let safe_display = fit_chars(display_type.trim(), 100);
    let payload = json!({
        "attributes": {
            "title": { "text": fit_chars(&collapsed_title, 200) },
            "display_type": safe_display,
            "product_name": studio_core::product_name!(),
        },
        "fields": {},
    });
    json!({
        "app_unfurl_url": raw_url,
        "url": canonical_url,
        "external_ref": {
            "id": external_ref_id,
            "type": external_ref_type,
        },
        "entity_type": entity_type,
        "entity_payload": payload,
    })
}

async fn unfurl_thread(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    audience: &UnfurlAudience,
    public_origin: &str,
    raw_url: &str,
    thread_id: Uuid,
) -> AppResult<Option<UnfurlEntry>> {
    let Some(snapshot) = thread_list::load_thread_snapshot(&state.pool, thread_id).await? else {
        tracing::debug!(target_kind = "thread", %thread_id, reason = "not_found", "skipping unfurl target");
        return Ok(None);
    };
    if snapshot.org_id != install_org_id {
        tracing::debug!(target_kind = "thread", %thread_id, reason = "org_mismatch", "skipping unfurl target");
        return Ok(None);
    }
    let target = media::TargetRef::Thread(thread_id);
    if !media::allows(
        state,
        actor_id,
        snapshot.org_id,
        snapshot.project_id,
        &target,
        media::Access::Read,
    )
    .await?
    {
        tracing::debug!(target_kind = "thread", %thread_id, reason = "sharer_forbidden", "skipping unfurl target");
        return Ok(None);
    }
    match audience {
        UnfurlAudience::DirectIm => {}
        UnfurlAudience::ClosedPrivate(actors) => {
            for &member in actors {
                if member == actor_id {
                    continue;
                }
                if !media::allows(
                    state,
                    member,
                    snapshot.org_id,
                    snapshot.project_id,
                    &target,
                    media::Access::Read,
                )
                .await?
                {
                    tracing::debug!(target_kind = "thread", %thread_id, reason = "private_audience_forbidden", "skipping unfurl target");
                    return Ok(None);
                }
            }
        }
        UnfurlAudience::OrgPublic => {
            if !super::audience::resource_permission_for_all_active_members(
                state,
                snapshot.org_id,
                thread_id,
                "read",
            )
            .await?
            {
                tracing::debug!(target_kind = "thread", %thread_id, reason = "not_org_wide_public", "skipping unfurl target");
                return Ok(None);
            }
        }
    }
    let canonical_url = thread_list::thread_url_for_origin(public_origin, thread_id);
    let card = ThreadCard::from_thread(
        &snapshot.title,
        &snapshot.effective_phase,
        &canonical_url,
        &snapshot.meta,
    );
    let card_state = ThreadCardState::resolve(&snapshot.effective_phase, &snapshot.meta);
    let status_label = card_state.descriptor().label;
    let thread_meta: Vec<&str> = [
        snapshot.meta.project_name.as_deref(),
        snapshot.meta.starter.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let display_summary = work_object_summary(card_state, status_label, &thread_meta);
    let entity = build_work_object_entity(
        raw_url,
        &canonical_url,
        "slack#/entities/task",
        "thread",
        thread_id.to_string(),
        &display_summary,
        &snapshot.title,
    );
    Ok(Some(UnfurlEntry {
        card: card.slack_unfurl_entry(),
        entity,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn unfurl_change(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    audience: &UnfurlAudience,
    public_origin: &str,
    raw_url: &str,
    project_id: Uuid,
    submission_id: Uuid,
) -> AppResult<Option<UnfurlEntry>> {
    let query = format!(
        "SELECT p.org_id, p.name AS project_name, s.state, s.source_branch, s.file_stats, \
                o.full_name AS repo_name, o.access_project_id, u.name AS author_name, \
                COALESCE(w.title, r.data->>'title') AS thread_title, {} \
         FROM source_submissions s \
         JOIN projects p ON p.id=s.project_id \
         JOIN resources r ON r.id=s.thread_id \
         LEFT JOIN workspace_threads w ON w.id=s.thread_id \
         LEFT JOIN our_git_repositories o ON o.id=s.repository_id \
         LEFT JOIN users u ON u.id=s.requested_by \
         WHERE s.id=$1 AND s.project_id=$2",
        crate::source::change_title::PARTS
    );
    let Some(row) = sqlx::query(&query)
        .bind(submission_id)
        .bind(project_id)
        .fetch_optional(&state.pool)
        .await?
    else {
        tracing::debug!(target_kind = "change", %project_id, %submission_id, reason = "not_found", "skipping unfurl target");
        return Ok(None);
    };
    let org_id: Uuid = row.get("org_id");
    if org_id != install_org_id {
        tracing::debug!(target_kind = "change", %project_id, %submission_id, reason = "org_mismatch", "skipping unfurl target");
        return Ok(None);
    }
    let access_project_id: Option<Uuid> = row.get("access_project_id");
    let change_ref = format!("submission:{submission_id}");
    let target = media::TargetRef::Change(change_ref);
    if !media::allows(
        state,
        actor_id,
        org_id,
        project_id,
        &target,
        media::Access::Read,
    )
    .await?
    {
        tracing::debug!(target_kind = "change", %project_id, %submission_id, reason = "sharer_forbidden", "skipping unfurl target");
        return Ok(None);
    }
    match audience {
        UnfurlAudience::DirectIm => {}
        UnfurlAudience::ClosedPrivate(actors) => {
            for &member in actors {
                if member == actor_id {
                    continue;
                }
                if !media::allows(
                    state,
                    member,
                    org_id,
                    project_id,
                    &target,
                    media::Access::Read,
                )
                .await?
                {
                    tracing::debug!(target_kind = "change", %project_id, %submission_id, reason = "private_audience_forbidden", "skipping unfurl target");
                    return Ok(None);
                }
            }
        }
        UnfurlAudience::OrgPublic => {
            if !super::audience::resource_permission_for_all_active_members(
                state, org_id, project_id, "git_read",
            )
            .await?
            {
                tracing::debug!(target_kind = "change", %project_id, %submission_id, reason = "not_org_wide_public", "skipping unfurl target");
                return Ok(None);
            }
            if let Some(access_project) = access_project_id
                && !super::audience::resource_permission_for_all_active_members(
                    state,
                    org_id,
                    access_project,
                    "git_read",
                )
                .await?
            {
                tracing::debug!(target_kind = "change", %project_id, %submission_id, reason = "not_org_wide_public", "skipping unfurl target");
                return Ok(None);
            }
        }
    }

    let project_name: String = row.get("project_name");
    let raw_state: String = row.get("state");
    let source_branch: Option<String> = row.get("source_branch");
    let file_stats: Option<Value> = row.get("file_stats");
    let repo_name: Option<String> = row.get("repo_name");
    let author_name: Option<String> = row.get("author_name");
    let thread_title: Option<String> = row.get("thread_title");
    // `crate::source::change_title::PARTS` selects 3 trailing columns (indices 9, 10, 11).
    let subject: Option<String> = row.try_get(9).ok().flatten();
    let from: Option<String> = row.try_get(10).ok().flatten();
    let delivered: Option<String> = row.try_get(11).ok().flatten();

    let title = crate::source::change_title::own_title(
        subject.as_deref(),
        from.as_deref(),
        delivered.as_deref(),
    )
    .or(thread_title)
    .or_else(|| source_branch.clone())
    .unwrap_or_else(|| "Change".to_owned());

    let (status_label, card_state, emphasis) = match raw_state.as_str() {
        "merged" => ("Merged", ThreadCardState::Done, StateEmphasis::Muted),
        "approved" => ("Approved", ThreadCardState::Done, StateEmphasis::Active),
        "held" => ("Held", ThreadCardState::Held, StateEmphasis::Active),
        "rejected" => (
            "Closed",
            ThreadCardState::Closed(None),
            StateEmphasis::Muted,
        ),
        _ => (
            "In review",
            ThreadCardState::InReview,
            StateEmphasis::Active,
        ),
    };

    let mut meta_parts = Vec::new();
    if !project_name.trim().is_empty() {
        meta_parts.push(project_name);
    }
    if let Some(repo) = repo_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Show short repo name (after `/`) when formatted as `org/repo`.
        meta_parts.push(repo.rsplit('/').next().unwrap_or(repo).to_owned());
    }
    if let Some(author) = author_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_parts.push(author.to_owned());
    }

    let mut line3_parts = Vec::new();
    if let Some(branch) = source_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let safe_branch = thread_list::mrkdwn_escape_text(&branch.replace('`', "'"));
        line3_parts.push(format!("`{safe_branch}`"));
    }
    if let Some(diff) = format_file_stats(file_stats.as_ref()) {
        line3_parts.push(diff);
    }
    let line3 = (!line3_parts.is_empty()).then(|| line3_parts.join(" · "));

    let canonical_url = change_url_for_origin(public_origin, project_id, submission_id);
    let card = render_entity_unfurl(
        &title,
        &canonical_url,
        card_state,
        status_label,
        emphasis,
        &meta_parts,
        line3.as_deref(),
    );
    let mut inline_meta: Vec<&str> = Vec::new();
    if let Some(first) = meta_parts.first() {
        inline_meta.push(first.as_str());
    }
    if let Some(author) = author_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        inline_meta.push(author);
    }
    let display_summary = work_object_summary(card_state, status_label, &inline_meta);
    let entity = build_work_object_entity(
        raw_url,
        &canonical_url,
        "slack#/entities/task",
        "change",
        format!("{project_id}:{submission_id}"),
        &display_summary,
        &title,
    );
    Ok(Some(UnfurlEntry { card, entity }))
}

#[allow(clippy::too_many_arguments)]
async fn unfurl_knowledge(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    audience: &UnfurlAudience,
    public_origin: &str,
    raw_url: &str,
    project_id: Uuid,
    doc_id: Uuid,
) -> AppResult<Option<UnfurlEntry>> {
    let Some((org_id, project_name)): Option<(Uuid, String)> =
        sqlx::query_as("SELECT org_id, name FROM projects WHERE id=$1")
            .bind(project_id)
            .fetch_optional(&state.pool)
            .await?
    else {
        tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reason = "not_found", "skipping unfurl target");
        return Ok(None);
    };
    if org_id != install_org_id {
        tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reason = "org_mismatch", "skipping unfurl target");
        return Ok(None);
    }

    let graph = match knowledge_files::current_graph(state, actor_id, project_id).await {
        Ok(graph) => graph,
        Err(crate::error::AppError::Forbidden | crate::error::AppError::NotFound) => {
            tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reason = "sharer_forbidden", "skipping unfurl target");
            return Ok(None);
        }
        Err(error) => {
            tracing::info!(
                %error,
                %project_id,
                %doc_id,
                reason = "knowledge_graph_load_failed",
                "skipping knowledge unfurl: could not load graph"
            );
            return Ok(None);
        }
    };
    let Some(node) = graph.nodes.get(&doc_id) else {
        tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reason = "not_found", "skipping unfurl target");
        return Ok(None);
    };

    match audience {
        UnfurlAudience::DirectIm => {}
        UnfurlAudience::ClosedPrivate(actors) => {
            let readable = match knowledge_files::readable_by_all(
                state,
                org_id,
                project_id,
                actors,
                vec![doc_id],
            )
            .await
            {
                Ok(readable) => readable,
                Err(error) => {
                    tracing::info!(
                        %error,
                        %project_id,
                        %doc_id,
                        reason = "private_audience_verify_failed",
                        "skipping knowledge unfurl: could not verify channel audience"
                    );
                    return Ok(None);
                }
            };
            if !readable.contains(&doc_id) {
                tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reason = "private_audience_forbidden", "skipping unfurl target");
                return Ok(None);
            }
        }
        UnfurlAudience::OrgPublic => {
            if !super::audience::resource_permission_for_all_active_members(
                state, org_id, project_id, "read",
            )
            .await?
            {
                tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reason = "not_org_wide_public", "skipping unfurl target");
                return Ok(None);
            }
            let readers = super::audience::project_readers(state, org_id, project_id).await?;
            if readers.is_empty() || readers.len() > 500 {
                tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reader_count = readers.len(), reason = "knowledge_readers_cap", "skipping unfurl target");
                return Ok(None);
            }
            let readable = match knowledge_files::readable_by_all(
                state,
                org_id,
                project_id,
                &readers,
                vec![doc_id],
            )
            .await
            {
                Ok(readable) => readable,
                Err(error) => {
                    tracing::info!(
                        %error,
                        %project_id,
                        %doc_id,
                        reason = "public_audience_verify_failed",
                        "skipping knowledge unfurl in public channel: could not verify doc readers"
                    );
                    return Ok(None);
                }
            };
            if !readable.contains(&doc_id) {
                tracing::debug!(target_kind = "knowledge", %project_id, %doc_id, reason = "not_org_wide_public", "skipping unfurl target");
                return Ok(None);
            }
        }
    }

    let (title, display_type, kind_label, card_state, emphasis, excerpt) = match &node.concept {
        Some(concept) => {
            let kind = capitalize(&concept.kind);
            let (status_label, card_state, emphasis) = match concept.status {
                Some(knowledge_files::okf::Status::Accepted) => (
                    format!("{kind} (Accepted)"),
                    Some(ThreadCardState::Done),
                    StateEmphasis::Active,
                ),
                Some(knowledge_files::okf::Status::Proposed) => (
                    format!("{kind} (Proposed)"),
                    Some(ThreadCardState::InReview),
                    StateEmphasis::Active,
                ),
                Some(knowledge_files::okf::Status::Rejected) => (
                    format!("{kind} (Rejected)"),
                    Some(ThreadCardState::Closed(None)),
                    StateEmphasis::Muted,
                ),
                Some(knowledge_files::okf::Status::Superseded) => {
                    (format!("{kind} (Superseded)"), None, StateEmphasis::Muted)
                }
                Some(knowledge_files::okf::Status::Retired) => {
                    (format!("{kind} (Archived)"), None, StateEmphasis::Muted)
                }
                None => (kind.clone(), None, StateEmphasis::Muted),
            };
            let title = if concept.title.trim().is_empty() {
                node.path.clone()
            } else {
                concept.title.trim().to_owned()
            };
            let excerpt = plain_excerpt(&concept.body, EXCERPT_MAX_CHARS);
            (title, kind, status_label, card_state, emphasis, excerpt)
        }
        None => (
            node.path.clone(),
            "Document".to_owned(),
            "Document".to_owned(),
            None,
            StateEmphasis::Muted,
            plain_excerpt(&node.content, EXCERPT_MAX_CHARS),
        ),
    };

    let meta_parts = if project_name.trim().is_empty() {
        vec![]
    } else {
        vec![project_name]
    };
    let canonical_url = knowledge_url_for_origin(public_origin, project_id, doc_id);
    let mut card = render_entity_unfurl(
        &title,
        &canonical_url,
        card_state,
        &kind_label,
        emphasis,
        &meta_parts,
        excerpt.as_deref(),
    );
    if let Some(blocks) = card["blocks"].as_array_mut() {
        let target = super::decision_view::DecisionRef::ProjectDoc { project_id, doc_id };
        blocks.push(json!({
            "type": "actions",
            "elements": [super::decision_view::read_document_button(
                &target,
                "Read in Slack",
                super::decision_view::OPEN_DOCUMENT_ACTION_ID,
            )],
        }));
    }
    let meta_refs: Vec<&str> = meta_parts.iter().map(String::as_str).collect();
    let display_summary = work_object_summary(card_state, &kind_label, &meta_refs);
    let _ = display_type;
    let entity = build_work_object_entity(
        raw_url,
        &canonical_url,
        "slack#/entities/content_item",
        "knowledge",
        format!("{project_id}:{doc_id}"),
        &display_summary,
        &title,
    );
    Ok(Some(UnfurlEntry { card, entity }))
}

#[allow(clippy::too_many_arguments)]
async fn unfurl_incident(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    audience: &UnfurlAudience,
    public_origin: &str,
    raw_url: &str,
    project_id: Uuid,
    incident_id: Uuid,
) -> AppResult<Option<UnfurlEntry>> {
    let Some((org_id, project_name)): Option<(Uuid, String)> =
        sqlx::query_as("SELECT org_id, name FROM projects WHERE id=$1")
            .bind(project_id)
            .fetch_optional(&state.pool)
            .await?
    else {
        tracing::debug!(target_kind = "incident", %project_id, %incident_id, reason = "not_found", "skipping unfurl target");
        return Ok(None);
    };
    if org_id != install_org_id {
        tracing::debug!(target_kind = "incident", %project_id, %incident_id, reason = "org_mismatch", "skipping unfurl target");
        return Ok(None);
    }

    match audience {
        UnfurlAudience::DirectIm => {}
        UnfurlAudience::ClosedPrivate(actors) => {
            for &member in actors {
                if member == actor_id {
                    continue;
                }
                if !super::audience::actor_reads_project(state, member, org_id, project_id).await? {
                    tracing::debug!(target_kind = "incident", %project_id, %incident_id, reason = "private_audience_forbidden", "skipping unfurl target");
                    return Ok(None);
                }
            }
        }
        UnfurlAudience::OrgPublic => {
            if !super::audience::resource_permission_for_all_active_members(
                state, org_id, project_id, "read",
            )
            .await?
            {
                tracing::debug!(target_kind = "incident", %project_id, %incident_id, reason = "not_org_wide_public", "skipping unfurl target");
                return Ok(None);
            }
        }
    }

    // `telemetry::read_incident` enforces `actor_id`'s project read permission AND
    // verifies `tenant_id`, `project_id`, and `id` ownership so cross-project IDs never leak.
    let inc = match crate::telemetry::read_incident(
        state,
        actor_id,
        org_id,
        project_id,
        incident_id,
    )
    .await
    {
        Ok(value) => value,
        Err(crate::error::AppError::Forbidden | crate::error::AppError::NotFound) => {
            tracing::debug!(target_kind = "incident", %project_id, %incident_id, reason = "sharer_forbidden", "skipping unfurl target");
            return Ok(None);
        }
        Err(error) => {
            tracing::info!(
                %error,
                %project_id,
                %incident_id,
                reason = "incident_read_failed",
                "skipping incident unfurl: could not read incident"
            );
            return Ok(None);
        }
    };

    let title = incident_card_title(&inc);

    let status = incident_display_status(&inc);
    let (status_label, card_state, emphasis) = match status.as_str() {
        "recovered" => ("Recovered", ThreadCardState::Done, StateEmphasis::Muted),
        "closed" | "resolved" => ("Closed", ThreadCardState::Done, StateEmphasis::Muted),
        _ => ("Open", ThreadCardState::Blocked, StateEmphasis::Active),
    };

    let mut meta_parts = Vec::new();
    if let Some(severity) = inc
        .get("severity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_parts.push(capitalize(severity));
    }
    if !project_name.trim().is_empty() {
        meta_parts.push(project_name);
    }
    if let Some(service) = inc
        .get("service")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_parts.push(service.to_owned());
    }
    if let Some(env) = inc
        .get("environment")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_parts.push(env.to_owned());
    }

    let mut line3_parts = Vec::new();
    if let Some(opened) = inc
        .get("opened_at")
        .and_then(Value::as_str)
        .and_then(|s| s.get(..10))
    {
        line3_parts.push(format!(
            "Opened {}",
            thread_list::mrkdwn_escape_text(opened)
        ));
    }
    let line3 = (!line3_parts.is_empty()).then(|| line3_parts.join(" · "));

    let canonical_url = incident_url_for_origin(public_origin, project_id, incident_id);
    let card = render_entity_unfurl(
        &title,
        &canonical_url,
        card_state,
        status_label,
        emphasis,
        &meta_parts,
        line3.as_deref(),
    );
    let meta_refs: Vec<&str> = meta_parts.iter().map(String::as_str).collect();
    let display_summary = work_object_summary(card_state, status_label, &meta_refs);
    let entity = build_work_object_entity(
        raw_url,
        &canonical_url,
        "slack#/entities/incident",
        "incident",
        format!("{project_id}:{incident_id}"),
        &display_summary,
        &title,
    );
    Ok(Some(UnfurlEntry { card, entity }))
}

/// Parses a Slack Work Object `external_ref` back into an [`UnfurlTarget`].
fn parse_external_ref(ref_type: &str, ref_id: &str) -> Option<UnfurlTarget> {
    match ref_type {
        "thread" => Uuid::parse_str(ref_id.trim())
            .ok()
            .map(UnfurlTarget::Thread),
        "change" => {
            let (proj, sub) = ref_id.trim().split_once(':')?;
            Some(UnfurlTarget::Change {
                project: Uuid::parse_str(proj).ok()?,
                submission: Uuid::parse_str(sub).ok()?,
            })
        }
        "knowledge" => {
            let (proj, doc) = ref_id.trim().split_once(':')?;
            Some(UnfurlTarget::Knowledge {
                project: Uuid::parse_str(proj).ok()?,
                doc: Uuid::parse_str(doc).ok()?,
            })
        }
        "incident" => {
            let (proj, inc) = ref_id.trim().split_once(':')?;
            Some(UnfurlTarget::Incident {
                project: Uuid::parse_str(proj).ok()?,
                incident: Uuid::parse_str(inc).ok()?,
            })
        }
        _ => None,
    }
}

async fn present_entity_error_best_effort(
    token: &str,
    trigger_id: &str,
    title: &str,
    message: &str,
    context: &'static str,
) -> bool {
    match super::slack::api::present_entity_error(token, trigger_id, title, message).await {
        Ok(presented) => presented,
        Err(error) => {
            tracing::warn!(%error, context, "entity.presentDetails error presentation failed");
            false
        }
    }
}

async fn present_entity_details_or_error(
    token: &str,
    trigger_id: &str,
    metadata: Option<Value>,
    fallback_title: &str,
    fallback_message: &str,
    context: &'static str,
) -> bool {
    match metadata {
        Some(metadata) => {
            match super::slack::api::present_entity_details(token, trigger_id, metadata).await {
                Ok(presented) => presented,
                Err(error) => {
                    tracing::warn!(%error, context, "entity.presentDetails metadata presentation failed");
                    false
                }
            }
        }
        None => {
            present_entity_error_best_effort(
                token,
                trigger_id,
                fallback_title,
                fallback_message,
                context,
            )
            .await
        }
    }
}

fn flexpane_conflict_or_invalid_notice(err: &crate::error::AppError) -> &str {
    match err {
        crate::error::AppError::Conflict(msg) => {
            let trimmed = msg.trim();
            if trimmed.is_empty() {
                "This proposal is already decided."
            } else {
                trimmed
            }
        }
        crate::error::AppError::ConflictWithRecovery { message, .. } => {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                "This proposal is already decided."
            } else {
                trimmed
            }
        }
        crate::error::AppError::Invalid(_) => {
            "This proposal changed after you opened it. Review the latest text before deciding."
        }
        _ => "This proposal changed after you opened it. Review the latest text before deciding.",
    }
}

fn build_flexpane_knowledge_note(
    can_approve: bool,
    is_truncated: bool,
    extra_note: Option<&str>,
) -> Option<String> {
    let extra = extra_note.map(str::trim).filter(|s| !s.is_empty());
    let truncation_note = (can_approve && is_truncated).then(|| {
        format!(
            "Truncated — open in {} to read full text and decide",
            studio_core::product_name!()
        )
    });
    match (extra, truncation_note) {
        (Some(extra), Some(trunc)) => {
            let combined = format!("{extra} · {trunc}");
            Some(fit_chars(&combined, FLEXPANE_NOTE_MAX_CHARS))
        }
        (Some(extra), None) => Some(fit_chars(extra, FLEXPANE_NOTE_MAX_CHARS)),
        (None, Some(trunc)) => Some(fit_chars(&trunc, FLEXPANE_NOTE_MAX_CHARS)),
        (None, None) => None,
    }
}

/// Handles a Slack `entity_details_requested` event by loading the full entity for the clicking
/// user and presenting it in Slack's Flexpane via `entity.presentDetails`.
pub(crate) async fn handle_entity_details(
    state: &AppState,
    install: &Install,
    req: EntityDetailsRequestedEvent,
) -> AppResult<bool> {
    let public_origin = super::public_origin(state);
    let product = studio_core::product_name!();
    let Some(install_org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(false);
    };

    let Some(actor_id) = super::audience::linked_actor(state, install.id, &req.user).await? else {
        present_entity_error_best_effort(
            &install.token,
            &req.trigger_id,
            &format!("Link your {product} account"),
            &format!(
                "Your Slack account is not linked to {product}. Check your direct messages from {product} to link it."
            ),
            "entity_details_unlinked",
        )
        .await;
        maybe_nudge_unlinked_user(state, install, &req.user).await;
        return Ok(true);
    };

    let Some(target) = parse_external_ref(&req.external_ref_type, &req.external_ref_id) else {
        present_entity_error_best_effort(
            &install.token,
            &req.trigger_id,
            "Details unavailable",
            &format!("{product} cannot load this item. Open it in {product}."),
            "entity_details_invalid_ref",
        )
        .await;
        return Ok(true);
    };

    let metadata_result = match target {
        UnfurlTarget::Thread(thread_id) => {
            flexpane_thread(state, install_org_id, actor_id, &public_origin, thread_id).await
        }
        UnfurlTarget::Change {
            project,
            submission,
        } => {
            flexpane_change(
                state,
                install_org_id,
                actor_id,
                &public_origin,
                project,
                submission,
                None,
            )
            .await
        }
        UnfurlTarget::Knowledge { project, doc } => {
            flexpane_knowledge(
                state,
                install_org_id,
                actor_id,
                &public_origin,
                project,
                doc,
                None,
            )
            .await
        }
        UnfurlTarget::Incident { project, incident } => {
            flexpane_incident(
                state,
                install_org_id,
                actor_id,
                &public_origin,
                project,
                incident,
            )
            .await
        }
    };

    let metadata = match metadata_result {
        Ok(metadata) => metadata,
        Err(error) => {
            tracing::warn!(
                %error,
                ref_type = %req.external_ref_type,
                ref_id = %req.external_ref_id,
                "Flexpane entity details load failed"
            );
            present_entity_error_best_effort(
                &install.token,
                &req.trigger_id,
                "Details unavailable",
                &format!(
                    "{product} could not load this item right now. Try again in a moment, or open it in {product}."
                ),
                "entity_details_load_error",
            )
            .await;
            return Ok(true);
        }
    };

    let Some(metadata) = metadata else {
        present_entity_error_best_effort(
            &install.token,
            &req.trigger_id,
            "Details unavailable",
            &format!(
                "{product} cannot show this item. Open it in {product}, or ask an organization admin for access."
            ),
            "entity_details_unavailable",
        )
        .await;
        return Ok(true);
    };

    Ok(present_entity_details_or_error(
        &install.token,
        &req.trigger_id,
        Some(metadata),
        "Details unavailable",
        &format!("{product} cannot show this item. Open it in {product}."),
        "entity_details_present",
    )
    .await)
}

fn open_in_hamster_action(canonical_url: &str) -> Value {
    json!({
        "text": format!("Open in {}", studio_core::product_name!()),
        "action_id": "open_in_hamster",
        "url": canonical_url,
    })
}

pub(super) fn incident_card_title(incident: &Value) -> String {
    let text = |path| {
        incident
            .pointer(path)?
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    if let Some(title) = text("/title").or_else(|| text("/summary")) {
        return title.to_owned();
    }
    let service = text("/service").unwrap_or("Service");
    let detail = text("/evidence/product/route")
        .or_else(|| text("/evidence/name"))
        .or_else(|| text("/kind"))
        .unwrap_or("incident");
    format!("{service}: {detail}")
}

fn default_flexpane_actions(canonical_url: &str) -> Value {
    json!({
        "primary_actions": [open_in_hamster_action(canonical_url)]
    })
}

fn proposal_flexpane_actions(
    canonical_url: &str,
    project_id: Uuid,
    doc_id: Uuid,
    revision: Uuid,
) -> Value {
    let value = format!("{project_id}:{doc_id}:{revision}");
    json!({
        "primary_actions": [
            {
                "text": "Accept",
                "action_id": super::slack::FLEXPANE_DECISION_ACCEPT_ACTION_ID,
                "value": value,
                "style": "primary",
                "processing_state": { "enabled": true },
            },
            {
                "text": "Reject",
                "action_id": super::slack::FLEXPANE_DECISION_REJECT_ACTION_ID,
                "value": value,
                "style": "danger",
                "processing_state": { "enabled": true },
            },
        ],
        "overflow_actions": [open_in_hamster_action(canonical_url)],
    })
}

/// Handles an Accept or Reject button click from Slack's Work Object Flexpane on a proposed
/// knowledge document.
pub(crate) async fn handle_flexpane_decision(
    state: &AppState,
    install: &Install,
    click: FlexpaneDecisionClick,
    event_id: &str,
) -> AppResult<bool> {
    let product = studio_core::product_name!();
    match handle_flexpane_decision_inner(state, install, &click, event_id).await {
        Ok(acted) => Ok(acted),
        Err(error) => {
            // Slack's `trigger_id` expires in 3 seconds, so returning `Err` to `worker.rs`
            // (which retries after 15s+) guarantees the Flexpane hangs on a spinner and can
            // never show an error. Present the error immediately while `trigger_id` is valid.
            tracing::warn!(
                %error,
                doc = %click.doc_id,
                project = %click.project_id,
                action = %click.action,
                "Flexpane proposal decision failed unexpectedly"
            );
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Could not save decision",
                &format!(
                    "{product} could not save your decision right now. Try again in a moment, or open it in {product}."
                ),
                "flexpane_decision_unexpected_error",
            )
            .await;
            Ok(true)
        }
    }
}

async fn handle_flexpane_decision_inner(
    state: &AppState,
    install: &Install,
    click: &FlexpaneDecisionClick,
    event_id: &str,
) -> AppResult<bool> {
    let public_origin = super::public_origin(state);
    let product = studio_core::product_name!();
    let Some(install_org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(false);
    };

    // Fail closed on cross-org project IDs before touching grants or knowledge.
    let project_org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(click.project_id)
        .fetch_optional(&state.pool)
        .await?;
    if project_org != Some(install_org_id) {
        present_entity_error_best_effort(
            &install.token,
            &click.trigger_id,
            "Access required",
            &format!("You do not have access to this document. Open it in {product}."),
            "flexpane_decision_cross_org",
        )
        .await;
        return Ok(true);
    }

    let grant = match super::worker::flexpane_grant_for_project(
        state,
        install.id,
        &click.user,
        click.project_id,
    )
    .await?
    {
        super::worker::FlexpaneGrant::Granted(grant) => grant,
        super::worker::FlexpaneGrant::Unlinked => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                &format!("Link your {product} account"),
                &format!(
                    "Your Slack account is not linked to {product}. Check your direct messages from {product} to link it."
                ),
                "flexpane_decision_unlinked",
            )
            .await;
            maybe_nudge_unlinked_user(state, install, &click.user).await;
            return Ok(true);
        }
        super::worker::FlexpaneGrant::NoAccess => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Access required",
                "You cannot access this project. Ask an organization admin for access.",
                "flexpane_decision_no_access",
            )
            .await;
            return Ok(true);
        }
    };

    // Re-check pending-revision guard (`REVISES`): never allow blind approval of a revision
    // diff from Flexpane even if a stale or crafted action arrives.
    if let Ok(graph) = knowledge_files::current_graph(state, grant.actor_id, click.project_id).await
        && graph
            .outgoing(click.doc_id)
            .any(|edge| edge.rel == knowledge_files::okf::REVISES)
    {
        let note = format!(
            "This proposal revises an accepted document. Open it in {product} to review the diff and decide."
        );
        let metadata = match flexpane_knowledge(
            state,
            install_org_id,
            grant.actor_id,
            &public_origin,
            click.project_id,
            click.doc_id,
            Some(&note),
        )
        .await
        {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::warn!(%error, doc = %click.doc_id, "Flexpane metadata load failed for REVISES guard");
                None
            }
        };
        present_entity_details_or_error(
            &install.token,
            &click.trigger_id,
            metadata,
            &format!("Review in {product}"),
            &note,
            "flexpane_decision_revises",
        )
        .await;
        return Ok(true);
    }

    let operation = format!("chat:{event_id}");
    match super::prompts::decide_proposal(
        state,
        &grant,
        click.doc_id,
        click.revision,
        &click.action,
        String::new(),
        &operation,
    )
    .await
    {
        Ok(_) => {
            // Decision committed. Refresh Flexpane best-effort so an expired `trigger_id`
            // or transient Slack error after commit never causes the event to retry.
            let metadata = match flexpane_knowledge(
                state,
                install_org_id,
                grant.actor_id,
                &public_origin,
                click.project_id,
                click.doc_id,
                None,
            )
            .await
            {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(%error, doc = %click.doc_id, "Flexpane metadata load failed after decision commit");
                    None
                }
            };
            present_entity_details_or_error(
                &install.token,
                &click.trigger_id,
                metadata,
                "Decision saved",
                &format!(
                    "Your decision was saved, but {product} could not refresh this view. Open it in {product}."
                ),
                "flexpane_decision_post_commit",
            )
            .await;
            Ok(true)
        }
        Err(crate::error::AppError::Forbidden) => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Approval permission required",
                "You cannot decide this proposal. Ask an organization admin for approval access.",
                "flexpane_decision_forbidden",
            )
            .await;
            Ok(true)
        }
        Err(crate::error::AppError::NotFound) => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Document not found",
                &format!(
                    "{product} cannot find this proposal. Open {product} to view current documents."
                ),
                "flexpane_decision_not_found",
            )
            .await;
            Ok(true)
        }
        Err(
            err @ (crate::error::AppError::Conflict(_)
            | crate::error::AppError::ConflictWithRecovery { .. }
            | crate::error::AppError::Invalid(_)),
        ) => {
            let notice = flexpane_conflict_or_invalid_notice(&err);
            let metadata = match flexpane_knowledge(
                state,
                install_org_id,
                grant.actor_id,
                &public_origin,
                click.project_id,
                click.doc_id,
                Some(notice),
            )
            .await
            {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(%error, doc = %click.doc_id, "Flexpane metadata load failed after conflict/invalid");
                    None
                }
            };
            present_entity_details_or_error(
                &install.token,
                &click.trigger_id,
                metadata,
                "Could not save decision",
                notice,
                "flexpane_decision_conflict_or_invalid",
            )
            .await;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

fn flexpane_change_conflict_or_invalid_notice(err: &crate::error::AppError) -> &str {
    match err {
        crate::error::AppError::Conflict(msg) => {
            let trimmed = msg.trim();
            if trimmed.is_empty() {
                "This change moved or is already settled. Review the latest state before acting."
            } else {
                trimmed
            }
        }
        crate::error::AppError::ConflictWithRecovery { message, .. } => {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                "This change moved or is already settled. Review the latest state before acting."
            } else {
                trimmed
            }
        }
        crate::error::AppError::Invalid(msg) => {
            let trimmed = msg.trim();
            if trimmed.is_empty() {
                "This change moved or cannot be updated from Slack. Open it in Hamster."
            } else {
                trimmed
            }
        }
        _ => "This change moved or is already settled. Review the latest state before acting.",
    }
}

/// Handles an Approve and merge or Reject button click from Slack's Work Object Flexpane on a change.
pub(crate) async fn handle_flexpane_change(
    state: &AppState,
    install: &Install,
    click: FlexpaneChangeClick,
    event_id: &str,
) -> AppResult<bool> {
    let product = studio_core::product_name!();
    match handle_flexpane_change_inner(state, install, &click, event_id).await {
        Ok(acted) => Ok(acted),
        Err(error) => {
            tracing::warn!(
                %error,
                submission = %click.submission_id,
                project = %click.project_id,
                action = %click.action,
                "Flexpane change action failed unexpectedly"
            );
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Could not update change",
                &format!(
                    "{product} could not update this change right now. Try again in a moment, or open it in {product}."
                ),
                "flexpane_change_unexpected_error",
            )
            .await;
            Ok(true)
        }
    }
}

async fn handle_flexpane_change_inner(
    state: &AppState,
    install: &Install,
    click: &FlexpaneChangeClick,
    event_id: &str,
) -> AppResult<bool> {
    let public_origin = super::public_origin(state);
    let product = studio_core::product_name!();
    let Some(install_org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(false);
    };

    let project_org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(click.project_id)
        .fetch_optional(&state.pool)
        .await?;
    if project_org != Some(install_org_id) {
        present_entity_error_best_effort(
            &install.token,
            &click.trigger_id,
            "Access required",
            &format!("You do not have access to this change. Open it in {product}."),
            "flexpane_change_cross_org",
        )
        .await;
        return Ok(true);
    }

    let grant = match super::worker::flexpane_grant_for_project(
        state,
        install.id,
        &click.user,
        click.project_id,
    )
    .await?
    {
        super::worker::FlexpaneGrant::Granted(grant) => grant,
        super::worker::FlexpaneGrant::Unlinked => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                &format!("Link your {product} account"),
                &format!(
                    "Your Slack account is not linked to {product}. Check your direct messages from {product} to link it."
                ),
                "flexpane_change_unlinked",
            )
            .await;
            maybe_nudge_unlinked_user(state, install, &click.user).await;
            return Ok(true);
        }
        super::worker::FlexpaneGrant::NoAccess => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Access required",
                "You cannot access this project. Ask an organization admin for access.",
                "flexpane_change_no_access",
            )
            .await;
            return Ok(true);
        }
    };

    if !super::worker::slack_member_proven(state, install, &grant).await? {
        present_entity_error_best_effort(
            &install.token,
            &click.trigger_id,
            "Workspace membership required",
            &format!(
                "Slack could not verify your workspace membership. Open this change in {product}."
            ),
            "flexpane_change_not_proven",
        )
        .await;
        return Ok(true);
    }

    let change_ref = format!("submission:{}", click.submission_id);
    let mut base_sha: Option<String> = None;
    if click.action == "approve" {
        let detail = match crate::source::changes::change_for_actor(
            state,
            grant.actor_id,
            install_org_id,
            click.project_id,
            &change_ref,
        )
        .await
        {
            Ok(detail) => detail,
            Err(crate::error::AppError::Forbidden) => {
                present_entity_error_best_effort(
                    &install.token,
                    &click.trigger_id,
                    "Approval permission required",
                    "You cannot approve this change. Ask an organization admin for access.",
                    "flexpane_change_forbidden",
                )
                .await;
                return Ok(true);
            }
            Err(crate::error::AppError::NotFound) => {
                present_entity_error_best_effort(
                    &install.token,
                    &click.trigger_id,
                    "Change not found",
                    &format!(
                        "{product} cannot find this change. Open {product} to view current changes."
                    ),
                    "flexpane_change_not_found",
                )
                .await;
                return Ok(true);
            }
            Err(error) => return Err(error),
        };

        let head_matches = detail["headSha"].as_str() == Some(click.head_sha.as_str());
        let is_ready = detail["canApprove"] == true && super::notice::review::ready(&detail);
        if !head_matches || !is_ready {
            if head_matches && detail["canApprove"] != true && detail["state"] == "pending" {
                present_entity_error_best_effort(
                    &install.token,
                    &click.trigger_id,
                    "Approval permission required",
                    "You cannot approve this change. Ask an organization admin for merge access.",
                    "flexpane_change_approve_forbidden",
                )
                .await;
                return Ok(true);
            }
            let note = if !head_matches {
                "This change moved to a newer commit. Review the latest state before approving."
            } else if detail["state"] != "pending" {
                "This change is no longer pending approval."
            } else {
                "This change is not ready to merge yet. Open it to check blockers or evidence."
            };
            let metadata = match flexpane_change(
                state,
                install_org_id,
                grant.actor_id,
                &public_origin,
                click.project_id,
                click.submission_id,
                Some(note),
            )
            .await
            {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(%error, submission = %click.submission_id, "Flexpane change metadata load failed for readiness guard");
                    None
                }
            };
            present_entity_details_or_error(
                &install.token,
                &click.trigger_id,
                metadata,
                "Could not approve change",
                note,
                "flexpane_change_not_ready",
            )
            .await;
            return Ok(true);
        }
        base_sha = detail["baseSha"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }

    let op_name = if click.action == "approve" {
        "changes.approve"
    } else {
        "changes.reject"
    };
    let operation =
        crate::system_mcp::change_operation(op_name, &grant, &format!("flexpane:{event_id}"));
    let outcome = if click.action == "approve" {
        crate::source::approve_as_member(
            state,
            &grant,
            &change_ref,
            click.head_sha.clone(),
            base_sha,
            None,
            operation,
        )
        .await
    } else {
        crate::source::reject_as_member(
            state,
            &grant,
            &change_ref,
            click.head_sha.clone(),
            operation,
        )
        .await
    };

    match outcome {
        Ok(_) => {
            let metadata = match flexpane_change(
                state,
                install_org_id,
                grant.actor_id,
                &public_origin,
                click.project_id,
                click.submission_id,
                None,
            )
            .await
            {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(%error, submission = %click.submission_id, "Flexpane change metadata load failed after commit");
                    None
                }
            };
            present_entity_details_or_error(
                &install.token,
                &click.trigger_id,
                metadata,
                "Change updated",
                &format!(
                    "Your action was saved, but {product} could not refresh this view. Open it in {product}."
                ),
                "flexpane_change_post_commit",
            )
            .await;
            Ok(true)
        }
        Err(crate::error::AppError::Forbidden) => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Permission required",
                "You cannot perform this action on this change. Ask an organization admin for access.",
                "flexpane_change_forbidden",
            )
            .await;
            Ok(true)
        }
        Err(crate::error::AppError::NotFound) => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Change not found",
                &format!(
                    "{product} cannot find this change. Open {product} to view current changes."
                ),
                "flexpane_change_not_found",
            )
            .await;
            Ok(true)
        }
        Err(
            err @ (crate::error::AppError::Conflict(_)
            | crate::error::AppError::ConflictWithRecovery { .. }
            | crate::error::AppError::Invalid(_)),
        ) => {
            let notice = flexpane_change_conflict_or_invalid_notice(&err);
            let metadata = match flexpane_change(
                state,
                install_org_id,
                grant.actor_id,
                &public_origin,
                click.project_id,
                click.submission_id,
                Some(notice),
            )
            .await
            {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(%error, submission = %click.submission_id, "Flexpane change metadata load failed after conflict/invalid");
                    None
                }
            };
            present_entity_details_or_error(
                &install.token,
                &click.trigger_id,
                metadata,
                "Could not update change",
                notice,
                "flexpane_change_conflict_or_invalid",
            )
            .await;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// Handles a Reopen thread button click from Slack's Work Object Flexpane.
pub(crate) async fn handle_flexpane_thread_lifecycle(
    state: &AppState,
    install: &Install,
    click: FlexpaneThreadLifecycleClick,
    event_id: &str,
) -> AppResult<bool> {
    let product = studio_core::product_name!();
    match handle_flexpane_thread_lifecycle_inner(state, install, &click, event_id).await {
        Ok(acted) => Ok(acted),
        Err(error) => {
            tracing::warn!(
                %error,
                thread = %click.thread_id,
                "Flexpane thread lifecycle action failed unexpectedly"
            );
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Could not update thread",
                &format!(
                    "{product} could not update this thread right now. Try again in a moment, or open it in {product}."
                ),
                "flexpane_thread_unexpected_error",
            )
            .await;
            Ok(true)
        }
    }
}

/// Shows a thread in the side panel again after a click or a form changed it.
pub(crate) async fn show_flexpane_thread(
    state: &AppState,
    install: &Install,
    grant: &crate::agent_access::Grant,
    trigger_id: &str,
    thread_id: Uuid,
) {
    let product = studio_core::product_name!();
    let origin = super::public_origin(state);
    let metadata = match flexpane_thread(state, grant.org_id, grant.actor_id, &origin, thread_id)
        .await
    {
        Ok(metadata) => metadata,
        Err(error) => {
            tracing::warn!(%error, thread = %thread_id, "Flexpane thread metadata load failed after lifecycle commit");
            None
        }
    };
    present_entity_details_or_error(
        &install.token,
        trigger_id,
        metadata,
        "Thread updated",
        &format!(
            "The thread was updated, but {product} could not refresh this view. Open it in {product}."
        ),
        "flexpane_thread_post_commit",
    )
    .await;
}

async fn handle_flexpane_thread_lifecycle_inner(
    state: &AppState,
    install: &Install,
    click: &FlexpaneThreadLifecycleClick,
    event_id: &str,
) -> AppResult<bool> {
    let public_origin = super::public_origin(state);
    let product = studio_core::product_name!();
    let Some(install_org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(false);
    };

    let row: Option<(Uuid, Uuid)> =
        sqlx::query_as("SELECT org_id, project_id FROM resources WHERE id=$1 AND kind='thread'")
            .bind(click.thread_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some((org_id, project_id)) = row else {
        present_entity_error_best_effort(
            &install.token,
            &click.trigger_id,
            "Thread not found",
            &format!("{product} cannot find this thread. Open {product} to view current threads."),
            "flexpane_thread_not_found",
        )
        .await;
        return Ok(true);
    };
    if org_id != install_org_id {
        present_entity_error_best_effort(
            &install.token,
            &click.trigger_id,
            "Access required",
            &format!("You do not have access to this thread. Open it in {product}."),
            "flexpane_thread_cross_org",
        )
        .await;
        return Ok(true);
    }

    let grant = match super::worker::flexpane_grant_for_project(
        state,
        install.id,
        &click.user,
        project_id,
    )
    .await?
    {
        super::worker::FlexpaneGrant::Granted(grant) => grant,
        super::worker::FlexpaneGrant::Unlinked => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                &format!("Link your {product} account"),
                &format!(
                    "Your Slack account is not linked to {product}. Check your direct messages from {product} to link it."
                ),
                "flexpane_thread_unlinked",
            )
            .await;
            maybe_nudge_unlinked_user(state, install, &click.user).await;
            return Ok(true);
        }
        super::worker::FlexpaneGrant::NoAccess => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Access required",
                "You cannot access this project. Ask an organization admin for access.",
                "flexpane_thread_no_access",
            )
            .await;
            return Ok(true);
        }
    };

    if !super::worker::slack_member_proven(state, install, &grant).await? {
        present_entity_error_best_effort(
            &install.token,
            &click.trigger_id,
            "Workspace membership required",
            &format!(
                "Slack could not verify your workspace membership. Open this thread in {product}."
            ),
            "flexpane_thread_not_proven",
        )
        .await;
        return Ok(true);
    }

    let outcome = crate::workspace::execute_command(
        state,
        grant.actor_id,
        click.thread_id,
        crate::workspace::Command {
            operation_id: format!("flexpane-reopen-{event_id}"),
            expected_version: None,
            action: "reopen".into(),
            payload: json!({ "reason": "Reopened from Slack Flexpane." }),
        },
    )
    .await;

    match outcome {
        Ok(_) => {
            show_flexpane_thread(state, install, &grant, &click.trigger_id, click.thread_id).await;
            Ok(true)
        }
        Err(crate::error::AppError::Forbidden) => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Permission required",
                "Only the thread owner or a project admin can close or reopen this thread.",
                "flexpane_thread_forbidden",
            )
            .await;
            Ok(true)
        }
        Err(crate::error::AppError::NotFound) => {
            present_entity_error_best_effort(
                &install.token,
                &click.trigger_id,
                "Thread not found",
                &format!(
                    "{product} cannot find this thread. Open {product} to view current threads."
                ),
                "flexpane_thread_not_found",
            )
            .await;
            Ok(true)
        }
        Err(
            crate::error::AppError::Conflict(_)
            | crate::error::AppError::ConflictWithRecovery { .. }
            | crate::error::AppError::Invalid(_),
        ) => {
            let metadata = match flexpane_thread(
                state,
                install_org_id,
                grant.actor_id,
                &public_origin,
                click.thread_id,
            )
            .await
            {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(%error, thread = %click.thread_id, "Flexpane thread metadata load failed after conflict/invalid");
                    None
                }
            };
            present_entity_details_or_error(
                &install.token,
                &click.trigger_id,
                metadata,
                "Thread already updated",
                &format!("This thread already changed state. Open it in {product}."),
                "flexpane_thread_conflict",
            )
            .await;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

struct FlexpaneDetails<'a> {
    entity_type: &'a str,
    external_ref_type: &'a str,
    external_ref_id: String,
    canonical_url: &'a str,
    display_type: &'a str,
    title: &'a str,
    status_label: &'a str,
    description: Option<&'a str>,
    date_updated: Option<i64>,
    custom_fields: Vec<Value>,
    actions: Value,
}

fn build_flexpane_metadata(mut details: FlexpaneDetails<'_>) -> Value {
    let collapsed_title = details
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let safe_status = fit_chars(details.status_label.trim(), 100);
    let mut fields = Map::new();
    let mut display_order: Vec<Value> = Vec::new();
    if details.entity_type == "slack#/entities/content_item" {
        details.custom_fields.insert(
            0,
            json!({
                "key": "status",
                "label": "Status",
                "value": safe_status,
                "type": "string",
            }),
        );
    } else {
        fields.insert("status".into(), json!({ "value": safe_status }));
        display_order.push(Value::String("status".into()));
    }
    for field in &details.custom_fields {
        if let Some(key) = field
            .get("key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            && !display_order.iter().any(|v| v.as_str() == Some(key))
        {
            display_order.push(Value::String(key.to_owned()));
        }
    }
    if let Some(ts) = details.date_updated
        && details.entity_type != "slack#/entities/content_item"
    {
        fields.insert("date_updated".into(), json!({ "value": ts }));
        display_order.push(Value::String("date_updated".into()));
    }
    if let Some(desc) = details.description.map(str::trim).filter(|s| !s.is_empty()) {
        fields.insert(
            "description".into(),
            json!({
                "value": fit_chars(desc, FLEXPANE_DESC_MAX_CHARS),
                "format": "markdown",
            }),
        );
        display_order.push(Value::String("description".into()));
    }
    let mut payload = json!({
        "attributes": {
            "title": { "text": fit_chars(&collapsed_title, 200) },
            "display_type": details.display_type,
            "product_name": studio_core::product_name!(),
        },
        "fields": Value::Object(fields),
        "actions": details.actions,
    });
    if !details.custom_fields.is_empty() {
        payload["custom_fields"] = Value::Array(details.custom_fields);
    }
    if !display_order.is_empty() {
        payload["display_order"] = Value::Array(display_order);
    }
    json!({
        "entity_type": details.entity_type,
        "url": details.canonical_url,
        "external_ref": {
            "id": details.external_ref_id,
            "type": details.external_ref_type,
        },
        "entity_payload": payload,
    })
}

#[derive(Debug, Clone)]
struct ThreadMessageSnippet {
    author: Option<String>,
    text: String,
}

#[derive(Debug, Clone)]
struct ThreadChangeSummary {
    state: String,
    title: String,
    file_stats: Option<Value>,
    description: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ThreadEvidenceCounts {
    images: usize,
    videos: usize,
    html: usize,
}

#[derive(Debug, Default)]
struct ThreadFlexpaneContext {
    brief: Option<String>,
    progress: Option<String>,
    updated_at: Option<i64>,
    open_question: Option<String>,
    messages: Vec<ThreadMessageSnippet>,
    changes: Vec<ThreadChangeSummary>,
    participants: Vec<String>,
    evidence: ThreadEvidenceCounts,
}

impl ThreadFlexpaneContext {
    /// The thread's Flexpane description. A failed delivery's progress can name the Settings
    /// pages that repair it, which are links to `public_origin`.
    fn description(&self, title: &str, public_origin: &str, is_terminal: bool) -> Option<String> {
        let progress = self
            .progress
            .as_deref()
            .map(|text| crate::system_mcp::links::linkify_settings(text, public_origin));
        pick_thread_flexpane_description(
            title,
            self.brief.as_deref(),
            &self.messages,
            progress.as_deref(),
            &self.changes,
            self.open_question.as_deref(),
            is_terminal,
        )
    }
}

/// Normalizes text for duplicate detection between a thread's title, brief, updates, and questions:
/// trims, collapses internal whitespace, lowercases, and strips trailing punctuation or ellipsis.
fn normalize_for_dedup(s: &str) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .to_lowercase()
        .trim_end_matches(|c: char| c.is_ascii_punctuation() || c == '…' || c.is_whitespace())
        .to_owned()
}

fn distinct_text(text: &str, seen: &HashSet<String>) -> Option<(String, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let norm = normalize_for_dedup(trimmed);
    if norm.is_empty() || seen.contains(&norm) {
        return None;
    }
    Some((trimmed.to_owned(), norm))
}

/// Builds the markdown Flexpane description for a thread, skipping any section that duplicates
/// the thread title or an earlier section. Returns `None` when nothing distinct exists so Slack
/// omits `fields.description` instead of repeating the title.
fn pick_thread_flexpane_description(
    title: &str,
    brief: Option<&str>,
    messages: &[ThreadMessageSnippet],
    progress: Option<&str>,
    changes: &[ThreadChangeSummary],
    open_question: Option<&str>,
    is_terminal: bool,
) -> Option<String> {
    let mut seen = HashSet::new();
    let title_norm = normalize_for_dedup(title);
    if !title_norm.is_empty() {
        seen.insert(title_norm);
    }

    let mut sections: Vec<String> = Vec::new();

    // 1. Distinct brief
    if let Some((text, norm)) = brief.and_then(|b| distinct_text(b, &seen)) {
        seen.insert(norm);
        sections.push(text);
    }

    // 2. Latest update: freshest distinct top-level non-forwarded message -> team_work.progress
    //    -> freshest distinct readable change description.
    if let Some((author, text, norm)) = messages.iter().find_map(|m| {
        distinct_text(&m.text, &seen).map(|(text, norm)| (m.author.as_deref(), text, norm))
    }) {
        seen.insert(norm);
        let body = fit_chars(&text, FLEXPANE_MESSAGE_MAX_CHARS);
        let header = match author.map(str::trim).filter(|a| !a.is_empty()) {
            Some(name) => format!("**Latest update** ({name}):\n{body}"),
            None => format!("**Latest update**:\n{body}"),
        };
        sections.push(header);
    } else if let Some((text, norm)) = progress.and_then(|p| distinct_text(p, &seen)) {
        seen.insert(norm);
        let body = fit_chars(&text, FLEXPANE_MESSAGE_MAX_CHARS);
        sections.push(format!("**Latest update**:\n{body}"));
    } else if let Some((text, norm)) = changes.iter().find_map(|c| {
        c.description
            .as_deref()
            .and_then(|d| distinct_text(d, &seen))
    }) {
        seen.insert(norm);
        let body = fit_chars(&text, FLEXPANE_MESSAGE_MAX_CHARS);
        sections.push(format!("**Latest change**:\n{body}"));
    }

    // 3. Open question (only when thread is non-terminal)
    if !is_terminal && let Some((text, norm)) = open_question.and_then(|q| distinct_text(q, &seen))
    {
        seen.insert(norm);
        let body = fit_chars(&text, FLEXPANE_QUESTION_MAX_CHARS);
        sections.push(format!("**Open question**: {body}"));
    }

    if sections.is_empty() {
        None
    } else {
        Some(fit_chars(&sections.join("\n\n"), FLEXPANE_DESC_MAX_CHARS))
    }
}

/// Formats readable thread changes into a concise summary (up to 3 most recent + `+N more`,
/// capped at 300 chars), e.g. `1 in review · 1 merged — fix-flexpane (2 files · +45 -10)`.
fn format_thread_changes(changes: &[ThreadChangeSummary]) -> Option<String> {
    if changes.is_empty() {
        return None;
    }
    let mut in_review = 0usize;
    let mut approved = 0usize;
    let mut held = 0usize;
    let mut merged = 0usize;
    let mut closed = 0usize;
    for change in changes {
        match change.state.as_str() {
            "merged" => merged += 1,
            "approved" => approved += 1,
            "held" => held += 1,
            "rejected" => closed += 1,
            _ => in_review += 1,
        }
    }
    let mut count_parts = Vec::new();
    for (count, label) in [
        (in_review, "in review"),
        (approved, "approved"),
        (held, "held"),
        (merged, "merged"),
        (closed, "closed"),
    ] {
        if count > 0 {
            count_parts.push(format!("{count} {label}"));
        }
    }
    let counts_str = count_parts.join(" · ");

    let mut recent: Vec<String> = changes
        .iter()
        .take(3)
        .map(|c| {
            let collapsed = c.title.split_whitespace().collect::<Vec<_>>().join(" ");
            let name = if collapsed.is_empty() {
                "Change".to_owned()
            } else {
                collapsed
            };
            match format_file_stats(c.file_stats.as_ref()) {
                Some(diff) => format!("{name} ({diff})"),
                None => name,
            }
        })
        .collect();
    if changes.len() > 3 {
        recent.push(format!("+{} more", changes.len() - 3));
    }
    let summary = format!("{counts_str} — {}", recent.join(", "));
    Some(fit_chars(&summary, 300))
}

/// Formats thread participants for the Flexpane `Involved` field. Omits the field when only the
/// starter is in the thread; otherwise shows up to 4 distinct names + `+N more` (max 200 chars).
fn format_thread_participants(names: &[String], starter: Option<&str>) -> Option<String> {
    let mut distinct: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            distinct.push(trimmed.to_owned());
        }
    }
    let only_starter = distinct.len() == 1
        && starter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|s| distinct[0].eq_ignore_ascii_case(s));
    if distinct.is_empty() || only_starter {
        return None;
    }
    let shown: Vec<&str> = distinct.iter().take(4).map(String::as_str).collect();
    let text = if distinct.len() > 4 {
        format!("{}, +{} more", shown.join(", "), distinct.len() - 4)
    } else {
        shown.join(", ")
    };
    Some(fit_chars(&text, 200))
}

/// Formats ready thread media attachment counts, e.g. `2 screenshots · 1 HTML report`.
fn format_thread_evidence(counts: &ThreadEvidenceCounts) -> Option<String> {
    let mut parts = Vec::new();
    if counts.images > 0 {
        parts.push(if counts.images == 1 {
            "1 screenshot".to_owned()
        } else {
            format!("{} screenshots", counts.images)
        });
    }
    if counts.videos > 0 {
        parts.push(if counts.videos == 1 {
            "1 video".to_owned()
        } else {
            format!("{} videos", counts.videos)
        });
    }
    if counts.html > 0 {
        parts.push(if counts.html == 1 {
            "1 HTML report".to_owned()
        } else {
            format!("{} HTML reports", counts.html)
        });
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Loads bounded, indexed context for Slack's on-demand thread Flexpane (`flexpane_thread` only;
/// never called from `link_shared` / `unfurl_thread`).
async fn load_thread_flexpane_context(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    thread_id: Uuid,
) -> AppResult<ThreadFlexpaneContext> {
    let pool = &state.pool;
    let thread_id_str = thread_id.to_string();
    let changes_sql = format!(
        "SELECT s.project_id, s.state, s.source_branch, s.file_stats, s.description, \
                o.access_project_id, {} \
         FROM source_submissions s \
         LEFT JOIN our_git_repositories o ON o.id = s.repository_id \
         WHERE s.thread_id = $1 \
         ORDER BY s.updated_at DESC, s.id DESC \
         LIMIT 20",
        crate::source::change_title::PARTS
    );

    let core_fut = sqlx::query(
        "SELECT t.brief, \
                w.progress, \
                EXTRACT(EPOCH FROM r.updated_at)::bigint AS updated_epoch, \
                (SELECT q.text \
                 FROM workspace_questions q \
                 WHERE q.thread_id = $1 AND q.status = 'open' \
                 ORDER BY q.created_at DESC \
                 LIMIT 1) AS open_question \
         FROM resources r \
         JOIN workspace_threads t ON t.id = r.id \
         LEFT JOIN team_work w ON w.thread_id = r.id \
         WHERE r.id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool);

    // Strictly top-level (`context_id IS NULL`), non-forwarded (`provenance->>'sourceId' IS NULL`).
    let messages_fut = sqlx::query(
        "SELECT u.name AS author_name, m.text \
         FROM workspace_messages m \
         LEFT JOIN users u ON u.id = m.author_id \
         WHERE m.thread_id = $1 \
           AND m.context_id IS NULL \
           AND m.provenance->>'sourceId' IS NULL \
         ORDER BY m.created_at DESC, m.id DESC \
         LIMIT 5",
    )
    .bind(thread_id)
    .fetch_all(pool);

    let changes_fut = sqlx::query(&changes_sql).bind(thread_id).fetch_all(pool);

    let participants_fut = sqlx::query_scalar::<_, String>(
        "SELECT u.name \
         FROM workspace_thread_members m \
         JOIN users u ON u.id = m.user_id \
         WHERE m.thread_id = $1 \
         ORDER BY CASE m.role WHEN 'owner' THEN 0 WHEN 'reviewer' THEN 1 ELSE 2 END, u.name ASC \
         LIMIT 10",
    )
    .bind(thread_id)
    .fetch_all(pool);

    let evidence_fut = sqlx::query(
        "SELECT m.kind, COUNT(*)::bigint AS cnt \
         FROM media_attachments a \
         JOIN media m ON m.id = a.media_id \
         WHERE a.target_kind = 'thread' \
           AND a.target_id = $1 \
           AND a.removed_at IS NULL \
           AND m.state = 'ready' \
           AND m.project_id = $2 \
         GROUP BY m.kind",
    )
    .bind(&thread_id_str)
    .bind(project_id)
    .fetch_all(pool);

    let (core_row, message_rows, change_rows, participants, evidence_rows) = tokio::try_join!(
        core_fut,
        messages_fut,
        changes_fut,
        participants_fut,
        evidence_fut,
    )?;

    let (brief, progress, updated_at, open_question) = match core_row {
        Some(row) => (
            row.get::<Option<String>, _>("brief"),
            row.get::<Option<String>, _>("progress"),
            row.get::<Option<i64>, _>("updated_epoch"),
            row.get::<Option<String>, _>("open_question"),
        ),
        None => (None, None, None, None),
    };

    let messages = message_rows
        .into_iter()
        .map(|row| ThreadMessageSnippet {
            author: row.get("author_name"),
            text: row.get("text"),
        })
        .collect();

    // Enforce `git_read` on `project_id` and each distinct change/repo `access_project_id`.
    // Silently omit unreadable changes without failing the Flexpane.
    let mut changes = Vec::new();
    if !change_rows.is_empty() {
        let mut git_read_cache: std::collections::HashMap<Uuid, bool> =
            std::collections::HashMap::new();
        let can_read_base = state
            .authz
            .permissions(actor_id, org_id, project_id, &["git_read"])
            .await
            .map(|p| p.allows("git_read"))
            .unwrap_or(false);
        git_read_cache.insert(project_id, can_read_base);

        if can_read_base {
            for row in change_rows {
                let sub_project: Uuid = row.get("project_id");
                let access_project: Option<Uuid> = row.get("access_project_id");

                let mut allowed = true;
                for required_project in std::iter::once(sub_project).chain(access_project) {
                    let permitted = match git_read_cache.get(&required_project) {
                        Some(&v) => v,
                        None => {
                            let v = state
                                .authz
                                .permissions(actor_id, org_id, required_project, &["git_read"])
                                .await
                                .map(|p| p.allows("git_read"))
                                .unwrap_or(false);
                            git_read_cache.insert(required_project, v);
                            v
                        }
                    };
                    if !permitted {
                        allowed = false;
                        break;
                    }
                }
                if !allowed {
                    continue;
                }

                let state_str: String = row.get("state");
                let source_branch: Option<String> = row.get("source_branch");
                let file_stats: Option<Value> = row.get("file_stats");
                let description: Option<String> = row.get("description");
                // `crate::source::change_title::PARTS` selects 3 trailing columns (indices 6, 7, 8).
                let subject: Option<String> = row.try_get(6).ok().flatten();
                let from: Option<String> = row.try_get(7).ok().flatten();
                let delivered: Option<String> = row.try_get(8).ok().flatten();
                let title = crate::source::change_title::own_title(
                    subject.as_deref(),
                    from.as_deref(),
                    delivered.as_deref(),
                )
                .or(source_branch)
                .unwrap_or_else(|| "Change".to_owned());

                changes.push(ThreadChangeSummary {
                    state: state_str,
                    title,
                    file_stats,
                    description,
                });
            }
        }
    }

    let mut evidence = ThreadEvidenceCounts::default();
    for row in evidence_rows {
        let kind: String = row.get("kind");
        let count: i64 = row.get("cnt");
        let n = usize::try_from(count).unwrap_or(0);
        match kind.as_str() {
            "image" => evidence.images = evidence.images.saturating_add(n),
            "video" => evidence.videos = evidence.videos.saturating_add(n),
            "html" => evidence.html = evidence.html.saturating_add(n),
            _ => {}
        }
    }

    Ok(ThreadFlexpaneContext {
        brief,
        progress,
        updated_at,
        open_question,
        messages,
        changes,
        participants,
        evidence,
    })
}

async fn flexpane_thread(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    public_origin: &str,
    thread_id: Uuid,
) -> AppResult<Option<Value>> {
    let Some(snapshot) = thread_list::load_thread_snapshot(&state.pool, thread_id).await? else {
        return Ok(None);
    };
    if snapshot.org_id != install_org_id {
        return Ok(None);
    }
    let target = media::TargetRef::Thread(thread_id);
    if !media::allows(
        state,
        actor_id,
        snapshot.org_id,
        snapshot.project_id,
        &target,
        media::Access::Read,
    )
    .await?
    {
        return Ok(None);
    }
    let ctx = load_thread_flexpane_context(
        state,
        actor_id,
        snapshot.org_id,
        snapshot.project_id,
        thread_id,
    )
    .await?;

    let canonical_url = thread_list::thread_url_for_origin(public_origin, thread_id);
    let card_state = ThreadCardState::resolve(&snapshot.effective_phase, &snapshot.meta);
    let status_label = card_state.descriptor().label;
    let is_terminal = matches!(
        card_state,
        ThreadCardState::Done | ThreadCardState::Closed(_) | ThreadCardState::Stopped
    );

    let description = ctx.description(&snapshot.title, public_origin, is_terminal);

    let mut custom_fields = Vec::new();
    if !is_terminal
        && let Some(waiting_on) = snapshot
            .meta
            .waiting_on
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        custom_fields.push(json!({
            "key": "waiting_on",
            "label": "Waiting on",
            "value": fit_chars(waiting_on, 200),
            "type": "string",
        }));
    }
    if let Some(changes_summary) = format_thread_changes(&ctx.changes) {
        custom_fields.push(json!({
            "key": "changes",
            "label": "Changes",
            "value": changes_summary,
            "type": "string",
        }));
    }
    if let Some(project) = snapshot
        .meta
        .project_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields.push(json!({
            "key": "project",
            "label": "Project",
            "value": fit_chars(project, 200),
            "type": "string",
        }));
    }
    if let Some(starter) = snapshot
        .meta
        .starter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields.push(json!({
            "key": "starter",
            "label": "Started by",
            "value": fit_chars(starter, 200),
            "type": "string",
        }));
    }
    if let Some(involved) =
        format_thread_participants(&ctx.participants, snapshot.meta.starter.as_deref())
    {
        custom_fields.push(json!({
            "key": "participants",
            "label": "Involved",
            "value": involved,
            "type": "string",
        }));
    }
    if let Some(evidence) = format_thread_evidence(&ctx.evidence) {
        custom_fields.push(json!({
            "key": "evidence",
            "label": "Evidence",
            "value": evidence,
            "type": "string",
        }));
    }

    let can_comment = state
        .authz
        .check(actor_id, snapshot.org_id, thread_id, "comment")
        .await
        .is_ok();
    let can_close = super::notice::review::can_close_thread(
        state,
        actor_id,
        snapshot.org_id,
        snapshot.project_id,
        thread_id,
    )
    .await?;
    let mut conn = state.pool.acquire().await?;
    let is_closed = crate::workspace::lifecycle::closed_as(&mut conn, thread_id)
        .await?
        .is_some();
    drop(conn);

    let mut primary_actions = Vec::new();
    if can_comment {
        primary_actions.push(json!({
            "text": "Comment",
            "action_id": super::slack::FLEXPANE_THREAD_COMMENT_ACTION_ID,
            "value": thread_id.to_string(),
        }));
    }
    if can_close {
        if is_closed {
            primary_actions.push(json!({
                "text": "Reopen thread",
                "action_id": super::slack::FLEXPANE_THREAD_REOPEN_ACTION_ID,
                "value": thread_id.to_string(),
                "processing_state": { "enabled": true },
            }));
        } else {
            primary_actions.push(json!({
                "text": "Close thread",
                "action_id": super::slack::FLEXPANE_THREAD_CLOSE_ACTION_ID,
                "value": thread_id.to_string(),
            }));
        }
    }
    let actions = if primary_actions.is_empty() {
        default_flexpane_actions(&canonical_url)
    } else {
        json!({
            "primary_actions": primary_actions,
            "overflow_actions": [open_in_hamster_action(&canonical_url)],
        })
    };

    Ok(Some(build_flexpane_metadata(FlexpaneDetails {
        entity_type: "slack#/entities/task",
        external_ref_type: "thread",
        external_ref_id: thread_id.to_string(),
        canonical_url: &canonical_url,
        display_type: "Thread",
        title: &snapshot.title,
        status_label,
        description: description.as_deref(),
        date_updated: ctx.updated_at,
        custom_fields,
        actions,
    })))
}

#[allow(clippy::too_many_arguments)]
async fn flexpane_change(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    public_origin: &str,
    project_id: Uuid,
    submission_id: Uuid,
    note: Option<&str>,
) -> AppResult<Option<Value>> {
    let query = format!(
        "SELECT p.org_id, p.name AS project_name, s.state, s.source_branch, s.file_stats, \
                s.description, o.full_name AS repo_name, u.name AS author_name, \
                COALESCE(w.title, r.data->>'title') AS thread_title, {} \
         FROM source_submissions s \
         JOIN projects p ON p.id=s.project_id \
         JOIN resources r ON r.id=s.thread_id \
         LEFT JOIN workspace_threads w ON w.id=s.thread_id \
         LEFT JOIN our_git_repositories o ON o.id=s.repository_id \
         LEFT JOIN users u ON u.id=s.requested_by \
         WHERE s.id=$1 AND s.project_id=$2",
        crate::source::change_title::PARTS
    );
    let Some(row) = sqlx::query(&query)
        .bind(submission_id)
        .bind(project_id)
        .fetch_optional(&state.pool)
        .await?
    else {
        return Ok(None);
    };
    let org_id: Uuid = row.get("org_id");
    if org_id != install_org_id {
        return Ok(None);
    }
    let target = media::TargetRef::Change(format!("submission:{submission_id}"));
    if !media::allows(
        state,
        actor_id,
        org_id,
        project_id,
        &target,
        media::Access::Read,
    )
    .await?
    {
        return Ok(None);
    }

    let project_name: String = row.get("project_name");
    let raw_state: String = row.get("state");
    let source_branch: Option<String> = row.get("source_branch");
    let file_stats: Option<Value> = row.get("file_stats");
    let description: Option<String> = row.get("description");
    let repo_name: Option<String> = row.get("repo_name");
    let author_name: Option<String> = row.get("author_name");
    let thread_title: Option<String> = row.get("thread_title");
    let subject: Option<String> = row.try_get(9).ok().flatten();
    let from: Option<String> = row.try_get(10).ok().flatten();
    let delivered: Option<String> = row.try_get(11).ok().flatten();

    let title = crate::source::change_title::own_title(
        subject.as_deref(),
        from.as_deref(),
        delivered.as_deref(),
    )
    .or(thread_title)
    .or_else(|| source_branch.clone())
    .unwrap_or_else(|| "Change".to_owned());

    let status_label = match raw_state.as_str() {
        "merged" => "Merged",
        "approved" => "Approved",
        "held" => "Held",
        "rejected" => "Closed",
        _ => "In review",
    };

    let mut custom_fields = Vec::new();
    if !project_name.trim().is_empty() {
        custom_fields.push(
            json!({"key": "project", "label": "Project", "value": project_name, "type": "string"}),
        );
    }
    if let Some(repo) = repo_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields.push(
            json!({"key": "repository", "label": "Repository", "value": repo, "type": "string"}),
        );
    }
    if let Some(branch) = source_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields
            .push(json!({"key": "branch", "label": "Branch", "value": branch, "type": "string"}));
    }
    if let Some(diff) = format_file_stats(file_stats.as_ref()) {
        custom_fields
            .push(json!({"key": "diff", "label": "Diff", "value": diff, "type": "string"}));
    }
    if let Some(author) = author_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields
            .push(json!({"key": "author", "label": "Author", "value": author, "type": "string"}));
    }
    if let Some(note_value) = note.map(str::trim).filter(|s| !s.is_empty()) {
        custom_fields.push(json!({
            "key": "note",
            "label": "Note",
            "value": fit_chars(note_value, FLEXPANE_NOTE_MAX_CHARS),
            "type": "string",
        }));
    }

    let canonical_url = change_url_for_origin(public_origin, project_id, submission_id);
    let actions = match crate::source::changes::change_for_actor(
        state,
        actor_id,
        org_id,
        project_id,
        &format!("submission:{submission_id}"),
    )
    .await
    {
        Ok(detail) => {
            let head_sha = detail["headSha"].as_str().map(str::trim).filter(|s| {
                !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
            });
            let can_approve_ready = head_sha.is_some()
                && detail["canApprove"] == true
                && super::notice::review::ready(&detail);
            let can_reject = head_sha.is_some()
                && detail["canReject"] == true
                && matches!(detail["state"].as_str(), Some("pending" | "held"));
            let mut primary_actions = Vec::new();
            if let Some(sha) = head_sha {
                let value = format!("{project_id}:{submission_id}:{sha}");
                if can_approve_ready {
                    primary_actions.push(json!({
                        "text": "Approve and merge",
                        "action_id": super::slack::FLEXPANE_CHANGE_APPROVE_ACTION_ID,
                        "value": value,
                        "style": "primary",
                        "processing_state": { "enabled": true },
                    }));
                }
                if can_reject {
                    primary_actions.push(json!({
                        "text": "Reject",
                        "action_id": super::slack::FLEXPANE_CHANGE_REJECT_ACTION_ID,
                        "value": value,
                        "style": "danger",
                        "processing_state": { "enabled": true },
                    }));
                }
            }
            if primary_actions.is_empty() {
                default_flexpane_actions(&canonical_url)
            } else {
                json!({
                    "primary_actions": primary_actions,
                    "overflow_actions": [open_in_hamster_action(&canonical_url)],
                })
            }
        }
        Err(_) => default_flexpane_actions(&canonical_url),
    };

    Ok(Some(build_flexpane_metadata(FlexpaneDetails {
        entity_type: "slack#/entities/task",
        external_ref_type: "change",
        external_ref_id: format!("{project_id}:{submission_id}"),
        canonical_url: &canonical_url,
        display_type: "Change",
        title: &title,
        status_label,
        description: description.as_deref(),
        date_updated: None,
        custom_fields,
        actions,
    })))
}

#[allow(clippy::too_many_arguments)]
async fn flexpane_knowledge(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    public_origin: &str,
    project_id: Uuid,
    doc_id: Uuid,
    note: Option<&str>,
) -> AppResult<Option<Value>> {
    let Some((org_id, project_name)): Option<(Uuid, String)> =
        sqlx::query_as("SELECT org_id, name FROM projects WHERE id=$1")
            .bind(project_id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(None);
    };
    if org_id != install_org_id {
        return Ok(None);
    }

    let graph = match knowledge_files::current_graph(state, actor_id, project_id).await {
        Ok(graph) => graph,
        Err(_) => return Ok(None),
    };
    let Some(node) = graph.nodes.get(&doc_id) else {
        return Ok(None);
    };

    let (title, display_type, status_label, body) = match &node.concept {
        Some(concept) => {
            let kind = capitalize(&concept.kind);
            let status_label = match concept.status {
                Some(knowledge_files::okf::Status::Accepted) => format!("{kind} (Accepted)"),
                Some(knowledge_files::okf::Status::Proposed) => format!("{kind} (Proposed)"),
                Some(knowledge_files::okf::Status::Rejected) => format!("{kind} (Rejected)"),
                Some(knowledge_files::okf::Status::Superseded) => format!("{kind} (Superseded)"),
                Some(knowledge_files::okf::Status::Retired) => format!("{kind} (Archived)"),
                None => kind.clone(),
            };
            let title = if concept.title.trim().is_empty() {
                node.path.clone()
            } else {
                concept.title.trim().to_owned()
            };
            (title, kind, status_label, concept.body.as_str())
        }
        None => (
            node.path.clone(),
            "Document".to_owned(),
            "Document".to_owned(),
            node.content.as_str(),
        ),
    };

    let mut custom_fields = Vec::new();
    if !project_name.trim().is_empty() {
        custom_fields.push(
            json!({"key": "project", "label": "Project", "value": project_name, "type": "string"}),
        );
    }
    custom_fields
        .push(json!({"key": "path", "label": "Path", "value": node.path, "type": "string"}));

    let is_proposed = node
        .concept
        .as_ref()
        .is_some_and(|c| c.status == Some(knowledge_files::okf::Status::Proposed));
    let is_revision = graph
        .outgoing(doc_id)
        .any(|edge| edge.rel == knowledge_files::okf::REVISES);
    let is_truncated = body.chars().count() > FLEXPANE_DESC_MAX_CHARS;
    let can_approve = if is_proposed && !is_revision {
        knowledge_files::can_approve(state, actor_id, org_id, project_id, doc_id).await?
    } else {
        false
    };

    let canonical_url = knowledge_url_for_origin(public_origin, project_id, doc_id);
    let actions = if can_approve && !is_truncated && graph.revision != Uuid::nil() {
        proposal_flexpane_actions(&canonical_url, project_id, doc_id, graph.revision)
    } else {
        default_flexpane_actions(&canonical_url)
    };
    if let Some(warning) = graph.link_warning(doc_id) {
        custom_fields
            .push(json!({"key": "links", "label": "Links", "value": warning, "type": "string"}));
    }
    if let Some(note_value) = build_flexpane_knowledge_note(can_approve, is_truncated, note) {
        custom_fields.push(json!({
            "key": "note",
            "label": "Note",
            "value": note_value,
            "type": "string",
        }));
    }

    let clean_body = super::slack::markdown::strip_quote_indents(body);
    Ok(Some(build_flexpane_metadata(FlexpaneDetails {
        entity_type: "slack#/entities/content_item",
        external_ref_type: "knowledge",
        external_ref_id: format!("{project_id}:{doc_id}"),
        canonical_url: &canonical_url,
        display_type: &display_type,
        title: &title,
        status_label: &status_label,
        description: Some(&clean_body),
        date_updated: None,
        custom_fields,
        actions,
    })))
}

fn incident_display_status(incident: &Value) -> String {
    if !incident["closed_at"].is_null() {
        return "closed".to_owned();
    }
    incident["status"]
        .as_str()
        .unwrap_or("open")
        .to_ascii_lowercase()
}

pub(super) fn incident_can_close(incident: &Value) -> bool {
    incident["closed_at"].is_null()
        && !incident["status"].as_str().is_some_and(|status| {
            status.eq_ignore_ascii_case("closed") || status.eq_ignore_ascii_case("resolved")
        })
}

async fn flexpane_incident(
    state: &AppState,
    install_org_id: Uuid,
    actor_id: Uuid,
    public_origin: &str,
    project_id: Uuid,
    incident_id: Uuid,
) -> AppResult<Option<Value>> {
    let Some((org_id, project_name)): Option<(Uuid, String)> =
        sqlx::query_as("SELECT org_id, name FROM projects WHERE id=$1")
            .bind(project_id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(None);
    };
    if org_id != install_org_id {
        return Ok(None);
    }

    let inc =
        match crate::telemetry::read_incident(state, actor_id, org_id, project_id, incident_id)
            .await
        {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };

    let title = incident_card_title(&inc);
    let status = incident_display_status(&inc);
    let status_label = match status.as_str() {
        "recovered" => "Recovered",
        "closed" | "resolved" => "Closed",
        _ => "Open",
    };
    let description = inc
        .get("summary")
        .or_else(|| inc.get("description"))
        .and_then(Value::as_str);

    let mut custom_fields = Vec::new();
    if !project_name.trim().is_empty() {
        custom_fields.push(
            json!({"key": "project", "label": "Project", "value": project_name, "type": "string"}),
        );
    }
    if let Some(sev) = inc
        .get("severity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields.push(json!({"key": "severity", "label": "Severity", "value": capitalize(sev), "type": "string"}));
    }
    if let Some(svc) = inc
        .get("service")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields
            .push(json!({"key": "service", "label": "Service", "value": svc, "type": "string"}));
    }
    if let Some(env) = inc
        .get("environment")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom_fields.push(
            json!({"key": "environment", "label": "Environment", "value": env, "type": "string"}),
        );
    }

    let canonical_url = incident_url_for_origin(public_origin, project_id, incident_id);
    let can_close = incident_can_close(&inc)
        && state
            .authz
            .check(actor_id, org_id, project_id, "manage_access")
            .await
            .is_ok();
    let actions = if can_close {
        json!({
            "primary_actions": [
                {
                    "text": "Close incident",
                    "action_id": super::slack::FLEXPANE_INCIDENT_CLOSE_ACTION_ID,
                    "value": format!("{project_id}:{incident_id}"),
                    "style": "danger",
                }
            ],
            "overflow_actions": [open_in_hamster_action(&canonical_url)],
        })
    } else {
        default_flexpane_actions(&canonical_url)
    };
    Ok(Some(build_flexpane_metadata(FlexpaneDetails {
        entity_type: "slack#/entities/incident",
        external_ref_type: "incident",
        external_ref_id: format!("{project_id}:{incident_id}"),
        canonical_url: &canonical_url,
        display_type: "Incident",
        title: &title,
        status_label,
        description,
        date_updated: None,
        custom_fields,
        actions,
    })))
}

/// Maximum characters in a Slack Block Kit `section` or `context` mrkdwn text field.
const SLACK_BLOCK_TEXT_MAX: usize = 3000;

fn fit_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Renders a compact Block Kit unfurl card. `optional_line3`, when provided, must already be
/// escaped for Slack mrkdwn by its caller.
#[allow(clippy::too_many_arguments)]
fn render_entity_unfurl(
    title: &str,
    canonical_url: &str,
    card_state: impl Into<Option<ThreadCardState>>,
    status_label: &str,
    emphasis: StateEmphasis,
    meta_parts: &[String],
    optional_line3: Option<&str>,
) -> Value {
    let state = card_state.into();
    let desc = state.unwrap_or(ThreadCardState::Working).descriptor();
    let reserve = canonical_url.chars().count() + 5; // *<url|...>*
    let title_room = SLACK_BLOCK_TEXT_MAX.saturating_sub(reserve).max(1);
    let collapsed_title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let safe_title = fit_chars(
        &thread_list::mrkdwn_escape_text(&collapsed_title).replace('|', "¦"),
        title_room,
    );
    let title_mrkdwn = format!("*<{canonical_url}|{safe_title}>*");

    let trimmed_status = status_label.trim();
    let status_text = if trimmed_status.is_empty() {
        desc.label
    } else {
        trimmed_status
    };
    let styled_status = match emphasis {
        StateEmphasis::Active => format!("*{}*", thread_list::mrkdwn_escape_text(status_text)),
        StateEmphasis::Muted => thread_list::mrkdwn_escape_text(status_text),
    };
    let mut parts = vec![styled_status];
    for part in meta_parts {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            parts.push(thread_list::mrkdwn_escape_text(trimmed));
        }
    }
    let line2 = parts.join(" · ");
    let line2 = if state.is_some() {
        desc.tone.label(&line2)
    } else {
        line2
    };

    let mut blocks = vec![
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": title_mrkdwn,
            }
        }),
        json!({
            "type": "context",
            "elements": [{
                "type": "mrkdwn",
                "text": fit_chars(&line2, SLACK_BLOCK_TEXT_MAX),
            }],
        }),
    ];
    if let Some(line3) = optional_line3.map(str::trim).filter(|s| !s.is_empty()) {
        blocks.push(json!({
            "type": "context",
            "elements": [{
                "type": "mrkdwn",
                "text": fit_chars(line3, SLACK_BLOCK_TEXT_MAX),
            }],
        }));
    }

    json!({
        "color": desc.tone.accent_hex(),
        "blocks": blocks,
    })
}

/// Formats `source_submissions.file_stats` into a compact diff summary (e.g. `3 files · +120 -14`).
/// Supports the canonical `kept_stats` shape (`{"files": [{"additions": n, "deletions": m}, ...]}`)
/// as well as flat summary objects (`{"files": n, "additions": a, "deletions": d}`).
fn format_file_stats(stats: Option<&Value>) -> Option<String> {
    let obj = stats?.as_object()?;
    let (files, added, deleted) = if let Some(arr) = obj.get("files").and_then(Value::as_array) {
        let mut a = 0u64;
        let mut d = 0u64;
        for item in arr {
            a = a.saturating_add(item.get("additions").and_then(Value::as_u64).unwrap_or(0));
            d = d.saturating_add(item.get("deletions").and_then(Value::as_u64).unwrap_or(0));
        }
        (Some(arr.len() as u64), Some(a), Some(d))
    } else {
        let files = obj
            .get("files")
            .or_else(|| obj.get("fileCount"))
            .and_then(Value::as_u64);
        let added = obj
            .get("additions")
            .or_else(|| obj.get("added"))
            .and_then(Value::as_u64);
        let deleted = obj
            .get("deletions")
            .or_else(|| obj.get("deleted"))
            .and_then(Value::as_u64);
        (files, added, deleted)
    };
    let mut parts = Vec::new();
    if let Some(n) = files
        && n > 0
    {
        parts.push(if n == 1 {
            "1 file".to_owned()
        } else {
            format!("{n} files")
        });
    }
    if let (Some(a), Some(d)) = (added, deleted)
        && (a > 0 || d > 0)
    {
        parts.push(format!("+{a} -{d}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn plain_excerpt(markdown: &str, max_chars: usize) -> Option<String> {
    // Truncate before escaping so HTML entities are never split.
    let line = first_prose_line(markdown)?;
    Some(thread_list::mrkdwn_escape_text(&fit_chars(
        &line, max_chars,
    )))
}

pub(super) fn first_prose_line(markdown: &str) -> Option<String> {
    let mut lines = markdown.lines().peekable();
    // Skip leading YAML frontmatter block (`--- ... ---`) if present.
    if lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        for line in lines.by_ref() {
            if line.trim() == "---" {
                break;
            }
        }
    }
    let mut in_fence = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence
            || trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("---")
            || trimmed.starts_with('|')
        {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches(['-', '*', '>'])
            .trim()
            .replace(['*', '`', '_'], "");
        let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        return Some(collapsed);
    }
    None
}

fn capitalize(value: &str) -> String {
    let mut chars = value.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_incident_titles_share_the_card_fallbacks() {
        for (incident, expected) in [
            (
                json!({"title":" Explicit ","summary":"Summary"}),
                "Explicit",
            ),
            (json!({"title":"   ","summary":" Summary "}), "Summary"),
            (
                json!({"summary":"  ","service":" checkout ","evidence":{"product":{"route":" POST /buy "}}}),
                "checkout: POST /buy",
            ),
            (
                json!({"service":"  ","evidence":{"product":{"route":" "},"name":" checkout.failures "}}),
                "Service: checkout.failures",
            ),
            (
                json!({"service":" broker ","kind":" inference.failed "}),
                "broker: inference.failed",
            ),
            (json!({"service":" ","kind":" "}), "Service: incident"),
        ] {
            assert_eq!(incident_card_title(&incident), expected);
        }
    }

    #[test]
    fn flexpane_conflict_or_invalid_notice_preserves_non_empty_conflict() {
        assert_eq!(
            flexpane_conflict_or_invalid_notice(&crate::error::AppError::Conflict(
                "Proposal was already rejected by another approver.".into()
            )),
            "Proposal was already rejected by another approver."
        );
        assert_eq!(
            flexpane_conflict_or_invalid_notice(&crate::error::AppError::Conflict(
                "  Already accepted on revision 4.  ".into()
            )),
            "Already accepted on revision 4."
        );
        assert_eq!(
            flexpane_conflict_or_invalid_notice(&crate::error::AppError::Conflict(String::new())),
            "This proposal is already decided."
        );
        assert_eq!(
            flexpane_conflict_or_invalid_notice(&crate::error::AppError::Conflict("   ".into())),
            "This proposal is already decided."
        );
        assert_eq!(
            flexpane_conflict_or_invalid_notice(&crate::error::AppError::ConflictWithRecovery {
                message: "Decision already recorded.".into(),
                recovery: "Refresh the page.".into(),
            }),
            "Decision already recorded."
        );
        assert_eq!(
            flexpane_conflict_or_invalid_notice(&crate::error::AppError::Invalid("changed".into())),
            "This proposal changed after you opened it. Review the latest text before deciding."
        );
    }

    #[test]
    fn build_flexpane_knowledge_note_preserves_extra_note_when_truncated() {
        let extra =
            "This proposal changed after you opened it. Review the latest text before deciding.";
        let combined = build_flexpane_knowledge_note(true, true, Some(extra))
            .expect("must emit combined note");
        assert!(
            combined.starts_with(extra),
            "extra_note must be prioritized at the front, got: {combined}"
        );
        assert!(
            combined.contains("Truncated — open in Hamster"),
            "truncation hint must also be preserved when space allows, got: {combined}"
        );
        assert!(combined.chars().count() <= FLEXPANE_NOTE_MAX_CHARS);

        let long_extra = "X".repeat(FLEXPANE_NOTE_MAX_CHARS + 50);
        let bounded = build_flexpane_knowledge_note(true, true, Some(&long_extra))
            .expect("must emit bounded note");
        assert!(bounded.starts_with("XXXX"));
        assert!(bounded.chars().count() <= FLEXPANE_NOTE_MAX_CHARS);

        let trunc_only =
            build_flexpane_knowledge_note(true, true, None).expect("must emit truncation note");
        assert!(trunc_only.contains("Truncated — open in Hamster"));

        assert_eq!(
            build_flexpane_knowledge_note(false, false, Some("Conflict message")).as_deref(),
            Some("Conflict message")
        );
        assert_eq!(build_flexpane_knowledge_note(false, false, None), None);
    }

    #[tokio::test]
    async fn present_entity_details_or_error_falls_back_to_error_on_none() {
        let _env_guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;
        let (slack_url, calls) = stub_slack_unfurl().await;
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: test restores env var before exit.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &slack_url);
        }

        let presented = present_entity_details_or_error(
            "xoxb-test",
            "TRIG_FALLBACK_NONE",
            None,
            "Could not save decision",
            "This proposal is already decided.",
            "test_none_fallback",
        )
        .await;

        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }

        assert!(presented);
        let sent: Vec<Value> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "entity.presentDetails")
            .map(|(_, b)| b.clone())
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["trigger_id"], "TRIG_FALLBACK_NONE");
        assert!(sent[0].get("metadata").is_none());
        assert_eq!(sent[0]["error"]["status"], "custom_partial_view");
        assert_eq!(sent[0]["error"]["custom_title"], "Could not save decision");
        assert_eq!(
            sent[0]["error"]["custom_message"],
            "This proposal is already decided."
        );
    }

    #[test]
    fn parse_unfurl_url_accepts_all_entity_shapes() {
        let id = Uuid::parse_str("63e03a8d-3ed2-4079-8e34-f91df3b53f2b").unwrap();
        let proj = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let host = "foundry.tryhamster.com";

        // Threads
        assert_eq!(
            parse_unfurl_url(&format!("https://{host}/threads/{id}"), host),
            Some(UnfurlTarget::Thread(id))
        );
        assert_eq!(
            parse_unfurl_url(&format!("https://{host}/threads/{id}/?utm=slack"), host),
            Some(UnfurlTarget::Thread(id))
        );
        assert_eq!(
            parse_unfurl_url(&format!("https://{host}/#thread={id}&message={proj}"), host),
            Some(UnfurlTarget::Thread(id))
        );

        // Changes
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/projects/{proj}/changes/submission:{id}"),
                host
            ),
            Some(UnfurlTarget::Change {
                project: proj,
                submission: id
            })
        );
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/projects/{proj}/changes/submission%3A{id}"),
                host
            ),
            Some(UnfurlTarget::Change {
                project: proj,
                submission: id
            })
        );
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/projects/{proj}/changes/{id}/"),
                host
            ),
            Some(UnfurlTarget::Change {
                project: proj,
                submission: id
            })
        );
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/#releases?project={proj}&change=submission%3A{id}"),
                host
            ),
            Some(UnfurlTarget::Change {
                project: proj,
                submission: id
            })
        );

        // Knowledge docs / decisions
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/projects/{proj}/knowledge/{id}"),
                host
            ),
            Some(UnfurlTarget::Knowledge {
                project: proj,
                doc: id
            })
        );
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/#knowledge&project={proj}&doc={id}"),
                host
            ),
            Some(UnfurlTarget::Knowledge {
                project: proj,
                doc: id
            })
        );

        // Incidents
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/projects/{proj}/incidents/{id}"),
                host
            ),
            Some(UnfurlTarget::Incident {
                project: proj,
                incident: id
            })
        );
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/#signals&view=incidents&signal={id}&project={proj}"),
                host
            ),
            Some(UnfurlTarget::Incident {
                project: proj,
                incident: id
            })
        );
    }

    #[test]
    fn parse_unfurl_url_rejects_other_hosts_schemes_and_invalid_ids() {
        let id = Uuid::parse_str("63e03a8d-3ed2-4079-8e34-f91df3b53f2b").unwrap();
        let proj = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let host = "foundry.tryhamster.com";

        assert_eq!(
            parse_unfurl_url(&format!("https://other.tryhamster.dev/threads/{id}"), host),
            None
        );
        assert_eq!(
            parse_unfurl_url(&format!("ftp://{host}/threads/{id}"), host),
            None
        );
        assert_eq!(
            parse_unfurl_url(&format!("https://user:pass@{host}/threads/{id}"), host),
            None
        );
        assert_eq!(
            parse_unfurl_url("https://foundry.tryhamster.com/threads/not-a-uuid", host),
            None
        );
        assert_eq!(
            parse_unfurl_url(
                &format!("https://{host}/#signals&view=traces&signal={id}&project={proj}"),
                host
            ),
            None
        );
        assert_eq!(parse_unfurl_url("not a url", host), None);
    }

    #[test]
    fn emitted_canonical_urls_round_trip_through_parse_unfurl_url() {
        let origin = "https://foundry.tryhamster.com/";
        let host = "foundry.tryhamster.com";
        let id = Uuid::parse_str("63e03a8d-3ed2-4079-8e34-f91df3b53f2b").unwrap();
        let proj = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();

        let thread_url = thread_list::thread_url_for_origin(origin, id);
        assert_eq!(thread_url, format!("https://{host}/threads/{id}"));
        assert_eq!(
            parse_unfurl_url(&thread_url, host),
            Some(UnfurlTarget::Thread(id))
        );

        let change_url = change_url_for_origin(origin, proj, id);
        assert_eq!(
            change_url,
            format!("https://{host}/projects/{proj}/changes/submission:{id}")
        );
        assert_eq!(
            parse_unfurl_url(&change_url, host),
            Some(UnfurlTarget::Change {
                project: proj,
                submission: id
            })
        );

        let knowledge_url = knowledge_url_for_origin(origin, proj, id);
        assert_eq!(
            knowledge_url,
            format!("https://{host}/projects/{proj}/knowledge/{id}")
        );
        assert_eq!(
            parse_unfurl_url(&knowledge_url, host),
            Some(UnfurlTarget::Knowledge {
                project: proj,
                doc: id
            })
        );

        let incident_url = incident_url_for_origin(origin, proj, id);
        assert_eq!(
            incident_url,
            format!("https://{host}/projects/{proj}/incidents/{id}")
        );
        assert_eq!(
            parse_unfurl_url(&incident_url, host),
            Some(UnfurlTarget::Incident {
                project: proj,
                incident: id
            })
        );

        let mcp_origin = "https://foundry.tryhamster.com";
        assert_eq!(
            parse_unfurl_url(
                &crate::system_mcp::links::thread_document(
                    mcp_origin,
                    &id.to_string(),
                    &proj.to_string()
                ),
                host
            ),
            Some(UnfurlTarget::Thread(id))
        );
    }

    #[test]
    fn suspected_stripped_fragment_url_detection() {
        let host = "foundry.tryhamster.com";
        assert!(is_suspected_stripped_fragment_url(
            "https://foundry.tryhamster.com",
            host
        ));
        assert!(is_suspected_stripped_fragment_url(
            "https://foundry.tryhamster.com/",
            host
        ));
        assert!(!is_suspected_stripped_fragment_url(
            "https://foundry.tryhamster.com/#thread=123",
            host
        ));
        assert!(!is_suspected_stripped_fragment_url(
            "https://foundry.tryhamster.com/threads/123",
            host
        ));
        assert!(!is_suspected_stripped_fragment_url(
            "https://other.tryhamster.dev/",
            host
        ));
    }

    #[test]
    fn plain_excerpt_skips_frontmatter_fences_headings_and_preserves_entities() {
        let md = "---\ntype: decision\ntitle: Ignored\n---\n\n# Title\n\n```rust\nlet x = 1;\n```\n\nFirst **real** paragraph with `code` & more.\nSecond line.";
        assert_eq!(
            plain_excerpt(md, 120).as_deref(),
            Some("First real paragraph with code &amp; more.")
        );
        // Truncating right around `&` must never split `&amp;`.
        let with_amp = "0123456789012345678&rest";
        let cut = plain_excerpt(with_amp, 20).unwrap();
        assert!(cut.ends_with('…'));
        assert!(!cut.contains("&am…"));
    }

    #[test]
    fn format_file_stats_handles_kept_stats_array_and_render_bounds_long_text() {
        let kept = json!({
            "files": [
                {"path": "a.rs", "status": "M", "additions": 100, "deletions": 10},
                {"path": "b.rs", "status": "A", "additions": 20, "deletions": 4}
            ]
        });
        assert_eq!(
            format_file_stats(Some(&kept)).as_deref(),
            Some("2 files · +120 -14")
        );
        assert_eq!(format_file_stats(Some(&json!({"files": []}))), None);

        let huge = "x".repeat(5000);
        let card = render_entity_unfurl(
            &huge,
            "https://foundry.tryhamster.com/threads/1",
            ThreadCardState::InReview,
            &huge,
            StateEmphasis::Active,
            std::slice::from_ref(&huge),
            Some(&huge),
        );
        let blocks = card["blocks"].as_array().unwrap();
        assert!(
            blocks[0]["text"]["text"].as_str().unwrap().chars().count() <= SLACK_BLOCK_TEXT_MAX
        );
        assert_eq!(blocks[1]["elements"].as_array().unwrap().len(), 1);
        assert!(
            blocks[1]["elements"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("💬 ")
        );
        assert!(
            blocks[1]["elements"][0]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= SLACK_BLOCK_TEXT_MAX
        );
        assert!(
            blocks[2]["elements"][0]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= SLACK_BLOCK_TEXT_MAX
        );
    }

    #[test]
    fn work_object_entity_omits_redundant_status_field_across_entity_types() {
        let cases = [
            (
                "slack#/entities/task",
                "change",
                "proj:sub",
                work_object_summary(
                    ThreadCardState::Done,
                    "Merged",
                    &["System", "Max Tuzzolino"],
                ),
                "Slack-started threads post back into Slack Connect channel",
            ),
            (
                "slack#/entities/task",
                "thread",
                "thread-1",
                work_object_summary(
                    ThreadCardState::InReview,
                    "In review",
                    &["System", "Edwin Chow"],
                ),
                "Remove redundant Status field",
            ),
            (
                "slack#/entities/content_item",
                "knowledge",
                "proj:doc",
                work_object_summary(ThreadCardState::Done, "Decision (Accepted)", &["System"]),
                "Slack link unfurling",
            ),
            (
                "slack#/entities/incident",
                "incident",
                "proj:inc",
                work_object_summary(
                    ThreadCardState::Blocked,
                    "Open",
                    &["High", "System", "studio"],
                ),
                "Elevated error rate",
            ),
        ];

        for (entity_type, ref_type, ref_id, summary, title) in cases {
            let url = format!("https://foundry.tryhamster.com/{ref_type}/{ref_id}");
            let entity = build_work_object_entity(
                &url,
                &url,
                entity_type,
                ref_type,
                ref_id.to_owned(),
                &summary,
                title,
            );
            let payload = &entity["entity_payload"];
            assert_eq!(payload["attributes"]["title"]["text"], title);
            assert_eq!(payload["attributes"]["display_type"], summary);
            assert_eq!(
                payload["attributes"]["product_name"],
                studio_core::product_name!()
            );
            assert_eq!(
                payload["fields"],
                json!({}),
                "{ref_type} ({entity_type}) inline Work Object must send empty fields object (omitting redundant status)"
            );
            assert!(
                payload.get("custom_fields").is_none(),
                "{ref_type} ({entity_type}) inline Work Object must omit redundant custom_fields status"
            );
        }

        // Flexpane side panel uses plain entity kind as `display_type`, so it keeps Status.
        let flex_task = build_flexpane_metadata(FlexpaneDetails {
            entity_type: "slack#/entities/task",
            external_ref_type: "change",
            external_ref_id: "proj:sub".into(),
            canonical_url: "https://foundry.tryhamster.com/projects/p/changes/submission:s",
            display_type: "Change",
            title: "Title",
            status_label: "Merged",
            description: Some("Body"),
            date_updated: None,
            custom_fields: vec![],
            actions: default_flexpane_actions(
                "https://foundry.tryhamster.com/projects/p/changes/submission:s",
            ),
        });
        assert_eq!(
            flex_task["entity_payload"]["fields"]["status"]["value"],
            "Merged"
        );

        let flex_doc = build_flexpane_metadata(FlexpaneDetails {
            entity_type: "slack#/entities/content_item",
            external_ref_type: "knowledge",
            external_ref_id: "proj:doc".into(),
            canonical_url: "https://foundry.tryhamster.com/projects/p/knowledge/d",
            display_type: "Decision",
            title: "Title",
            status_label: "Decision (Accepted)",
            description: Some("Body"),
            date_updated: None,
            custom_fields: vec![],
            actions: default_flexpane_actions(
                "https://foundry.tryhamster.com/projects/p/knowledge/d",
            ),
        });
        assert_eq!(
            flex_doc["entity_payload"]["custom_fields"][0]["key"],
            "status"
        );
        assert_eq!(
            flex_doc["entity_payload"]["custom_fields"][0]["value"],
            "Decision (Accepted)"
        );
    }

    #[test]
    fn flexpane_decision_click_and_proposal_actions_shape() {
        let project = Uuid::new_v4();
        let doc = Uuid::new_v4();
        let rev = Uuid::new_v4();
        let url = format!("https://foundry.tryhamster.com/projects/{project}/knowledge/{doc}");

        let actions = proposal_flexpane_actions(&url, project, doc, rev);
        let primary = actions["primary_actions"].as_array().unwrap();
        assert_eq!(primary.len(), 2);
        assert_eq!(primary[0]["text"], "Accept");
        assert_eq!(
            primary[0]["action_id"],
            super::super::slack::FLEXPANE_DECISION_ACCEPT_ACTION_ID
        );
        assert_eq!(primary[0]["style"], "primary");
        assert_eq!(primary[0]["processing_state"]["enabled"], true);
        assert_eq!(primary[0]["value"], format!("{project}:{doc}:{rev}"));

        assert_eq!(primary[1]["text"], "Reject");
        assert_eq!(
            primary[1]["action_id"],
            super::super::slack::FLEXPANE_DECISION_REJECT_ACTION_ID
        );
        assert_eq!(primary[1]["style"], "danger");
        assert_eq!(primary[1]["processing_state"]["enabled"], true);
        assert_eq!(primary[1]["value"], format!("{project}:{doc}:{rev}"));

        let overflow = actions["overflow_actions"].as_array().unwrap();
        assert_eq!(overflow.len(), 1);
        assert_eq!(overflow[0]["url"], url);

        // `FlexpaneDecisionClick::of` accepts accept/reject and rejects invalid actions.
        let ok = json!({
            "kind": FlexpaneDecisionClick::KIND,
            "action": "accept",
            "user": "U1",
            "triggerId": "T1",
            "projectId": project,
            "docId": doc,
            "revision": rev,
        });
        assert!(FlexpaneDecisionClick::of(&ok).is_some());
        let bad_action = json!({
            "kind": FlexpaneDecisionClick::KIND,
            "action": "retire",
            "user": "U1",
            "triggerId": "T1",
            "projectId": project,
            "docId": doc,
            "revision": rev,
        });
        assert!(FlexpaneDecisionClick::of(&bad_action).is_none());
    }

    #[test]
    fn normalize_and_pick_thread_flexpane_description_dedup_and_fallbacks() {
        assert_eq!(
            normalize_for_dedup("  Fix   Slack Flexpane... "),
            "fix slack flexpane"
        );
        assert_eq!(
            normalize_for_dedup("Fix Slack Flexpane…!"),
            "fix slack flexpane"
        );

        // 1. brief == title (modulo whitespace/case/punctuation) and no other updates -> None
        assert_eq!(
            pick_thread_flexpane_description(
                "Fix Slack Flexpane",
                Some("  fix   slack flexpane... "),
                &[],
                None,
                &[],
                None,
                false,
            ),
            None
        );

        // 2. brief == title, fallback to latest top-level message
        let msgs = vec![ThreadMessageSnippet {
            author: Some("Alice".into()),
            text: "Switched Flexpane to parallel bounded queries.".into(),
        }];
        let desc = pick_thread_flexpane_description(
            "Fix Slack Flexpane",
            Some("Fix Slack Flexpane."),
            &msgs,
            Some("Working on tests"),
            &[],
            None,
            false,
        )
        .expect("should fall back to message");
        assert_eq!(
            desc,
            "**Latest update** (Alice):\nSwitched Flexpane to parallel bounded queries."
        );

        // 3. No distinct message -> fallback to team_work.progress
        let dup_msgs = vec![ThreadMessageSnippet {
            author: Some("Alice".into()),
            text: "Fix Slack Flexpane!".into(),
        }];
        let desc = pick_thread_flexpane_description(
            "Fix Slack Flexpane",
            Some("Fix Slack Flexpane"),
            &dup_msgs,
            Some("Running PG17 integration suite."),
            &[],
            None,
            false,
        )
        .expect("should fall back to progress");
        assert_eq!(desc, "**Latest update**:\nRunning PG17 integration suite.");

        // 4. No distinct message or progress -> fallback to readable change description
        let changes = vec![ThreadChangeSummary {
            state: "pending".into(),
            title: "fix-flexpane".into(),
            file_stats: None,
            description: Some("Adds display_order and dedupes description.".into()),
        }];
        let desc = pick_thread_flexpane_description(
            "Fix Slack Flexpane",
            Some("Fix Slack Flexpane"),
            &[],
            None,
            &changes,
            None,
            false,
        )
        .expect("should fall back to change description");
        assert_eq!(
            desc,
            "**Latest change**:\nAdds display_order and dedupes description."
        );

        // 5. Distinct brief + latest update + open question (non-terminal vs terminal)
        let combined = pick_thread_flexpane_description(
            "Fix Slack Flexpane",
            Some("Enrich side preview with thread context."),
            &msgs,
            None,
            &changes,
            Some("Should we include video counts?"),
            false,
        )
        .expect("combined description");
        assert_eq!(
            combined,
            "Enrich side preview with thread context.\n\n**Latest update** (Alice):\nSwitched Flexpane to parallel bounded queries.\n\n**Open question**: Should we include video counts?"
        );

        let terminal = pick_thread_flexpane_description(
            "Fix Slack Flexpane",
            Some("Enrich side preview with thread context."),
            &msgs,
            None,
            &changes,
            Some("Should we include video counts?"),
            true,
        )
        .expect("terminal description");
        assert!(
            !terminal.contains("Open question"),
            "terminal thread must omit open question"
        );

        // 6. Truncation bounds respected
        let huge_brief = "b".repeat(FLEXPANE_DESC_MAX_CHARS + 500);
        let huge_msg = vec![ThreadMessageSnippet {
            author: Some("Bob".into()),
            text: "m".repeat(FLEXPANE_MESSAGE_MAX_CHARS + 200),
        }];
        let huge_q = "q".repeat(FLEXPANE_QUESTION_MAX_CHARS + 200);
        let truncated = pick_thread_flexpane_description(
            "Title",
            Some(&huge_brief),
            &huge_msg,
            None,
            &[],
            Some(&huge_q),
            false,
        )
        .expect("truncated");
        assert!(truncated.chars().count() <= FLEXPANE_DESC_MAX_CHARS);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn a_thread_without_a_model_links_both_settings_pages_in_its_slack_preview() {
        let ctx = ThreadFlexpaneContext {
            progress: Some(format!(
                "Delivery execution failed: {}",
                studio_core::error::ModelRefusal::ThreadHasNoModel.sentence()
            )),
            ..Default::default()
        };
        assert_eq!(
            ctx.description("Checkout", "https://studio.example", false)
                .as_deref(),
            Some(
                "**Latest update**:\nDelivery execution failed: This thread has no AI model to use. \
                 Check your keys in [Settings → Personal → Inference → Connections](https://studio.example/#settings/personal-inference?tab=connections), \
                 or ask an admin to change the Default model in [Settings → Instance → Inference → Models](https://studio.example/#settings/instance-inference?tab=models)."
            )
        );
    }

    #[test]
    fn format_thread_changes_participants_evidence_and_metadata_order() {
        // Changes
        assert_eq!(format_thread_changes(&[]), None);
        let changes = vec![
            ThreadChangeSummary {
                state: "pending".into(),
                title: "fix-flexpane".into(),
                file_stats: Some(json!({
                    "files": [
                        {"path": "a.rs", "additions": 30, "deletions": 5},
                        {"path": "b.rs", "additions": 15, "deletions": 5}
                    ]
                })),
                description: None,
            },
            ThreadChangeSummary {
                state: "merged".into(),
                title: "prep-cleanup".into(),
                file_stats: None,
                description: None,
            },
        ];
        assert_eq!(
            format_thread_changes(&changes).as_deref(),
            Some("1 in review · 1 merged — fix-flexpane (2 files · +45 -10), prep-cleanup")
        );
        let many_changes: Vec<ThreadChangeSummary> = (0..5)
            .map(|i| ThreadChangeSummary {
                state: "merged".into(),
                title: format!("change-{i}"),
                file_stats: None,
                description: None,
            })
            .collect();
        let many_str = format_thread_changes(&many_changes).unwrap();
        assert_eq!(many_str, "5 merged — change-0, change-1, change-2, +2 more");

        // Participants
        assert_eq!(format_thread_participants(&[], Some("Edwin Chow")), None);
        assert_eq!(
            format_thread_participants(&["edwin chow".into()], Some("Edwin Chow")),
            None,
            "omit when only the starter is in the thread"
        );
        assert_eq!(
            format_thread_participants(&["Alice".into()], Some("Edwin Chow")).as_deref(),
            Some("Alice"),
            "show when someone besides the starter is involved"
        );
        assert_eq!(
            format_thread_participants(
                &[
                    "Edwin Chow".into(),
                    "Alice".into(),
                    "Bob".into(),
                    "Carol".into(),
                    "Dave".into(),
                    "Eve".into(),
                ],
                Some("Edwin Chow")
            )
            .as_deref(),
            Some("Edwin Chow, Alice, Bob, Carol, +2 more")
        );

        // Evidence
        assert_eq!(
            format_thread_evidence(&ThreadEvidenceCounts::default()),
            None
        );
        assert_eq!(
            format_thread_evidence(&ThreadEvidenceCounts {
                images: 1,
                videos: 1,
                html: 1,
            })
            .as_deref(),
            Some("1 screenshot · 1 video · 1 HTML report")
        );
        assert_eq!(
            format_thread_evidence(&ThreadEvidenceCounts {
                images: 2,
                videos: 0,
                html: 3,
            })
            .as_deref(),
            Some("2 screenshots · 3 HTML reports")
        );

        // build_flexpane_metadata: display_order, date_updated, omitted description
        let meta = build_flexpane_metadata(FlexpaneDetails {
            entity_type: "slack#/entities/task",
            external_ref_type: "thread",
            external_ref_id: "t1".into(),
            canonical_url: "https://foundry.tryhamster.com/threads/t1",
            display_type: "Thread",
            title: "My Thread",
            status_label: "In review",
            description: None,
            date_updated: Some(1_765_000_000),
            custom_fields: vec![
                json!({"key": "waiting_on", "label": "Waiting on", "value": "Alice", "type": "string"}),
                json!({"key": "changes", "label": "Changes", "value": "1 in review", "type": "string"}),
            ],
            actions: default_flexpane_actions("https://foundry.tryhamster.com/threads/t1"),
        });
        let payload = &meta["entity_payload"];
        assert!(payload["fields"].get("description").is_none());
        assert_eq!(payload["fields"]["date_updated"]["value"], 1_765_000_000);
        assert_eq!(
            payload["display_order"],
            json!(["status", "waiting_on", "changes", "date_updated"])
        );

        // content_item must NOT emit date_updated
        let doc_meta = build_flexpane_metadata(FlexpaneDetails {
            entity_type: "slack#/entities/content_item",
            external_ref_type: "knowledge",
            external_ref_id: "p:d".into(),
            canonical_url: "https://foundry.tryhamster.com/projects/p/knowledge/d",
            display_type: "Decision",
            title: "Doc",
            status_label: "Decision (Accepted)",
            description: Some("Body"),
            date_updated: Some(1_765_000_000),
            custom_fields: vec![
                json!({"key": "project", "label": "Project", "value": "System", "type": "string"}),
            ],
            actions: default_flexpane_actions(
                "https://foundry.tryhamster.com/projects/p/knowledge/d",
            ),
        });
        assert!(
            doc_meta["entity_payload"]["fields"]
                .get("date_updated")
                .is_none()
        );
        assert_eq!(
            doc_meta["entity_payload"]["display_order"],
            json!(["status", "project", "description"])
        );
    }

    // ── Postgres + mock-Slack integration tests ──────────────────────────────────────────────

    use axum::{Json, Router, extract::Path, routing::post};
    use std::sync::{Arc, Mutex};

    async fn stub_slack_unfurl() -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().route(
            "/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let recorded = recorded.clone();
                async move {
                    let parsed: Value =
                        serde_json::from_str(&body).unwrap_or_else(|_| Value::String(body.clone()));
                    recorded.lock().unwrap().push((method.clone(), parsed));
                    let response = match method.as_str() {
                        "conversations.info" => {
                            if body.contains("D_OWNER") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "D_OWNER",
                                        "is_im": true,
                                        "user": "U_OWNER",
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else if body.contains("G_PRIV_OK") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_PRIV_OK",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else if body.contains("G_PRIV_UNLINKED") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_PRIV_UNLINKED",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else if body.contains("G_PRIV_DENIED") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_PRIV_DENIED",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else if body.contains("G_EXT_SHARED") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_EXT_SHARED",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": true
                                    }
                                })
                            } else if body.contains("C_EXT_SHARED") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "C_EXT_SHARED",
                                        "is_channel": true,
                                        "is_private": false,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": true
                                    }
                                })
                            } else if body.contains("G_PENDING_SHARED") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_PENDING_SHARED",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false,
                                        "is_pending_ext_shared": true
                                    }
                                })
                            } else if body.contains("D_OTHER_USER") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "D_OTHER_USER",
                                        "is_im": true,
                                        "user": "U_SOMEONE_ELSE",
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "C_PUBLIC",
                                        "is_channel": true,
                                        "is_private": false,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            }
                        }
                        "conversations.members" => {
                            if body.contains("G_PRIV_OK") {
                                json!({"ok": true, "members": ["UBOT", "U_OWNER"]})
                            } else if body.contains("G_PRIV_UNLINKED") {
                                json!({"ok": true, "members": ["UBOT", "U_OWNER", "U_STRANGER"]})
                            } else if body.contains("G_PRIV_DENIED") {
                                json!({"ok": true, "members": ["UBOT", "U_OWNER", "U_NO_ACCESS"]})
                            } else {
                                json!({"ok": true, "members": ["UBOT", "U_OWNER"]})
                            }
                        }
                        "users.info" => {
                            let is_bot = body.contains("UBOT");
                            json!({"ok": true, "user": {"is_bot": is_bot}})
                        }
                        "conversations.open" => json!({"ok": true, "channel": {"id": "D_NUDGE"}}),
                        "chat.postMessage" => json!({"ok": true, "ts": "200.1"}),
                        "chat.unfurl" => json!({"ok": true}),
                        "entity.presentDetails" => json!({"ok": true}),
                        _ => json!({"ok": true}),
                    };
                    Json(response)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("stub bind");
        let url = format!("http://{}", listener.local_addr().expect("stub addr"));
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("stub slack");
        });
        (url, calls)
    }

    async fn unfurl_test_state(pool: sqlx::PgPool, public_origin: &str) -> AppState {
        AppState {
            pool: pool.clone(),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse().expect("bind"),
                database_url: "test-only".into(),
                public_origin: public_origin.into(),
                web_dir: "/nonexistent".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: Some("slack-unfurl-test".into()),
                installation: "slack-unfurl-test".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            authz: Arc::new(crate::authz::Authorization::new(pool).await.expect("authz")),
        }
    }

    async fn seed_thread(
        pool: &sqlx::PgPool,
        org: Uuid,
        project: Uuid,
        creator: Uuid,
        title: &str,
        phase: &str,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
             VALUES($1,$2,$3,$3,'thread','{}',$4)",
        )
        .bind(id)
        .bind(org)
        .bind(project)
        .bind(creator)
        .execute(pool)
        .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,'Brief',$3)")
            .bind(id)
            .bind(title)
            .bind(phase)
            .execute(pool)
            .await?;
        Ok(id)
    }

    #[test]
    fn recovered_incidents_cannot_be_closed_twice() {
        assert!(incident_can_close(&json!({"status": "recovered"})));
        assert!(!incident_can_close(&json!({
            "status": "recovered",
            "closed_at": "2026-12-21T00:01:00Z",
        })));
        assert!(!incident_can_close(&json!({"status": "closed"})));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_unfurl_postgres_integration_suite() -> anyhow::Result<()> {
        let (slack_url, calls) = stub_slack_unfurl().await;
        let origin = "https://foundry.tryhamster.com";
        // SAFETY: ignored test runs serialized with --test-threads=1.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &slack_url);
            std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", origin);
        }

        let result = studio_db::test_util::isolated("slack_unfurl_suite", |pool| {
            let calls = calls.clone();
            async move {
                let state = unfurl_test_state(pool.clone(), origin).await;

                // Primary org + owner + project + thread + repo + submission
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Edwin Chow')")
                    .bind(owner)
                    .bind(format!("{owner}@example.test"))
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;
                let project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System',$3)")
                    .bind(project)
                    .bind(org)
                    .bind(format!("system-{project}"))
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
                let thread_id =
                    seed_thread(&pool, org, project, owner, "Slack link unfurling", "building")
                        .await?;

                let repo_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) \
                     VALUES($1,'unfurl','our-git','token','unfurl','organization',$2,'unfurl','unfurl','unfurl','active')",
                )
                .bind(repo_id)
                .bind(org)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) \
                     VALUES($1,$2,'gethamster/oss-system','main',true)",
                )
                .bind(repo_id)
                .bind(project)
                .execute(&pool)
                .await?;
                let sub_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,file_stats) \
                     VALUES($1,$2,$3,$4,'aaa','bbb','ccc','pending',$5,'chowed/slack-unfurl',$6)",
                )
                .bind(sub_id)
                .bind(project)
                .bind(thread_id)
                .bind(repo_id)
                .bind(owner)
                .bind(json!({
                    "files": [
                        {"path": "a.rs", "status": "M", "additions": 100, "deletions": 10},
                        {"path": "b.rs", "status": "A", "additions": 20, "deletions": 4}
                    ]
                }))
                .execute(&pool)
                .await?;

                // Second org + thread (for cross-org check)
                let other_owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Other Owner')")
                    .bind(other_owner)
                    .bind(format!("{other_owner}@example.test"))
                    .execute(&pool)
                    .await?;
                let other_org = Uuid::new_v4();
                sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Other Org',$2)")
                    .bind(other_org)
                    .bind(format!("other-{other_org}"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
                    .bind(other_org)
                    .bind(other_owner)
                    .execute(&pool)
                    .await?;
                assert_ne!(org, other_org);
                let other_project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Secret',$3)")
                    .bind(other_project)
                    .bind(other_org)
                    .bind(format!("secret-{other_project}"))
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(other_project)
                .bind(other_org)
                .bind(other_owner)
                .execute(&pool)
                .await?;
                let other_thread = seed_thread(
                    &pool,
                    other_org,
                    other_project,
                    other_owner,
                    "Cross-org secret",
                    "building",
                )
                .await?;

                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                     VALUES($1,$2,'slack','T1','UBOT','ref-1',11,$3)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;

                let conn_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','Edwin Slack','hash-1',now() + interval '1 day')",
                )
                .bind(conn_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'U_OWNER',$3,$4)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(owner)
                .bind(conn_id)
                .execute(&pool)
                .await?;

                // Second linked user in the same install who lacks read access on `project`.
                let no_access = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'No Access')")
                    .bind(no_access)
                    .bind(format!("{no_access}@example.test"))
                    .execute(&pool)
                    .await?;
                let no_access_conn = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','No Access Slack','hash-2',now() + interval '1 day')",
                )
                .bind(no_access_conn)
                .bind(org)
                .bind(project)
                .bind(no_access)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'U_NO_ACCESS',$3,$4)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(no_access)
                .bind(no_access_conn)
                .execute(&pool)
                .await?;

                let install = Install {
                    id: install_id,
                    provider: super::super::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION,
                    managed: true,
                };

                let path_url = format!("{origin}/threads/{thread_id}");
                let hash_url = format!("{origin}/#thread={thread_id}");
                let change_url = format!("{origin}/projects/{project}/changes/submission:{sub_id}");
                let cross_org_url = format!("{origin}/threads/{other_thread}");
                let missing_url = format!("{origin}/threads/{}", Uuid::new_v4());

                let unfurl_calls = |calls: &Arc<Mutex<Vec<(String, Value)>>>| -> Vec<Value> {
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(m, _)| m == "chat.unfurl")
                        .map(|(_, body)| body.clone())
                        .collect()
                };

                // 1. Authorized sharer in DM (both canonical /threads/{id} and #thread={id})
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.1".into(),
                        links: vec![path_url.clone(), hash_url.clone()],
                    },
                )
                .await?;
                assert!(ok, "DM unfurl should succeed");
                let sent = unfurl_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0]["unfurls"][&path_url]["color"], "#74716E");
                assert_eq!(
                    sent[0]["unfurls"][&path_url]["blocks"][0]["text"]["text"],
                    format!("*<{path_url}|Slack link unfurling>*")
                );
                assert!(sent[0]["unfurls"].get(&hash_url).is_some());

                // 2. Change link unfurling in DM + checked private channel
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "G_PRIV_OK".into(),
                        message_ts: "100.2".into(),
                        links: vec![change_url.clone()],
                    },
                )
                .await?;
                assert!(ok, "change link unfurl in private channel should succeed");
                let sent = unfurl_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0]["unfurls"][&change_url]["color"], "#006DE2");
                let blocks = sent[0]["unfurls"][&change_url]["blocks"].as_array().unwrap();
                assert_eq!(blocks.len(), 3);
                assert_eq!(blocks[1]["elements"].as_array().unwrap().len(), 1);
                assert!(blocks[1]["elements"][0]["text"].as_str().unwrap().contains("💬 *In review*"));
                assert!(blocks[1]["elements"][0]["text"].as_str().unwrap().contains("oss-system"));
                assert!(blocks[2]["elements"][0]["text"].as_str().unwrap().contains("2 files · +120 -14"));

                // 3. Private channel with 1 unlinked member → skip
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "G_PRIV_UNLINKED".into(),
                        message_ts: "100.3".into(),
                        links: vec![path_url.clone(), change_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "private channel with unlinked user must fail closed");
                assert!(unfurl_calls(&calls).is_empty());

                // 3b. Private channel with a linked member who lacks read access → skip
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "G_PRIV_DENIED".into(),
                        message_ts: "100.3b".into(),
                        links: vec![path_url.clone(), change_url.clone()],
                    },
                )
                .await?;
                assert!(
                    !ok,
                    "private channel with an unauthorized linked member must fail closed"
                );
                assert!(unfurl_calls(&calls).is_empty());

                // 4. Public channel on an org-wide readable project → unfurls + Work Object metadata
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "C_PUBLIC".into(),
                        message_ts: "100.4".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(
                    ok,
                    "public channel should unfurl when every active org member can read the project"
                );
                let sent = unfurl_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(
                    sent[0]["metadata"]["entities"][0]["entity_type"],
                    "slack#/entities/task"
                );
                assert_eq!(
                    sent[0]["metadata"]["entities"][0]["external_ref"]["type"],
                    "thread"
                );
                assert_eq!(
                    sent[0]["metadata"]["entities"][0]["external_ref"]["id"],
                    thread_id.to_string()
                );
                assert_eq!(
                    sent[0]["metadata"]["entities"][0]["entity_payload"]["fields"],
                    json!({}),
                    "inline Work Object must send empty fields object (omitting redundant fields.status)"
                );
                assert!(
                    sent[0]["metadata"]["entities"][0]["entity_payload"]
                        .get("custom_fields")
                        .is_none(),
                    "inline Work Object must omit redundant custom_fields"
                );

                // 4b. Public channel when an active org member lacks read access on the project → skip
                sqlx::query(
                    "INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)",
                )
                .bind(org)
                .bind(no_access)
                .execute(&pool)
                .await?;
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "C_PUBLIC".into(),
                        message_ts: "100.4b".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(
                    !ok,
                    "public channel must fail closed when an active org member lacks read access"
                );
                assert!(unfurl_calls(&calls).is_empty());

                // 5. Cross-org thread URL → skip
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.5".into(),
                        links: vec![cross_org_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "cross-org thread must never unfurl");
                assert!(unfurl_calls(&calls).is_empty());

                // 6. Deleted / nonexistent thread UUID → skip
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.6".into(),
                        links: vec![missing_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "missing thread must skip cleanly");
                assert!(unfurl_calls(&calls).is_empty());

                // 7. Partial-auth multi-link batching → single chat.unfurl with only authorized links
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.7".into(),
                        links: vec![path_url.clone(), change_url.clone(), cross_org_url.clone()],
                    },
                )
                .await?;
                assert!(ok, "partial-auth message should unfurl authorized links only");
                let sent = unfurl_calls(&calls);
                assert_eq!(sent.len(), 1);
                let map = sent[0]["unfurls"].as_object().unwrap();
                assert_eq!(map.len(), 2);
                assert!(map.contains_key(&path_url));
                assert!(map.contains_key(&change_url));
                assert!(!map.contains_key(&cross_org_url));

                // 8. Unlinked sharer in a workspace channel → fails closed AND sends a deduped sign-in DM once
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_UNLINKED".into(),
                        channel: "C_PUBLIC".into(),
                        message_ts: "100.8".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "unlinked sharer must not unfurl");
                assert!(unfurl_calls(&calls).is_empty());
                {
                    let recorded = calls.lock().unwrap();
                    let dm_posts: Vec<_> = recorded
                        .iter()
                        .filter(|(m, _)| m == "chat.postMessage")
                        .collect();
                    assert_eq!(dm_posts.len(), 1, "should send one sign-in DM nudge");
                    let dm_body = dm_posts[0].1.to_string();
                    assert!(
                        dm_body.contains("Link my account")
                            || dm_body.contains("Link+my+account")
                            || dm_body.contains("Link%20my%20account"),
                        "DM nudge should include Link my account button, got: {dm_body}"
                    );
                }
                // Second paste by the same unlinked sharer within 2 min is deduped (no second DM)
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_UNLINKED".into(),
                        channel: "C_PUBLIC".into(),
                        message_ts: "100.8b".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok);
                assert!(
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|(m, _)| m != "chat.postMessage"),
                    "second paste within 2 min must be deduped"
                );

                // Unlinked external user in Slack Connect channel must NOT receive a DM nudge
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_EXT_STRANGER".into(),
                        channel: "G_EXT_SHARED".into(),
                        message_ts: "100.8c".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok);
                assert!(
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|(m, _)| m != "chat.postMessage"),
                    "external Slack Connect user must not receive a sign-in DM nudge"
                );

                // 8b. Slack Connect private channel and DM user mismatch → fail closed
                for (user, channel, ts, label) in [
                    ("U_OWNER", "G_EXT_SHARED", "100.9", "Slack Connect private"),
                    ("U_OWNER", "D_OTHER_USER", "100.10", "DM user mismatch"),
                ] {
                    calls.lock().unwrap().clear();
                    let ok = handle(
                        &state,
                        &install,
                        LinkSharedEvent {
                            user: user.into(),
                            channel: channel.into(),
                            message_ts: ts.into(),
                            links: vec![path_url.clone()],
                        },
                    )
                    .await?;
                    assert!(!ok, "{label} must fail closed");
                    assert!(unfurl_calls(&calls).is_empty(), "{label}");
                }

                // 9. Flexpane entity_details_requested → authorized linked user gets entity.presentDetails
                calls.lock().unwrap().clear();
                let ok = handle_entity_details(
                    &state,
                    &install,
                    EntityDetailsRequestedEvent {
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_1".into(),
                        external_ref_type: "thread".into(),
                        external_ref_id: thread_id.to_string(),
                    },
                )
                .await?;
                assert!(ok, "authorized Flexpane request should succeed");
                {
                    let recorded = calls.lock().unwrap();
                    let details: Vec<_> = recorded
                        .iter()
                        .filter(|(m, _)| m == "entity.presentDetails")
                        .collect();
                    assert_eq!(details.len(), 1);
                    assert_eq!(details[0].1["trigger_id"], "TRIG_1");
                    assert_eq!(
                        details[0].1["metadata"]["entity_payload"]["fields"]["description"]["value"],
                        "Brief"
                    );
                    assert_eq!(
                        details[0].1["metadata"]["entity_payload"]["actions"]["primary_actions"][0]["text"],
                        "Comment"
                    );
                    assert_eq!(
                        details[0].1["metadata"]["entity_payload"]["actions"]["primary_actions"][1]["text"],
                        "Close thread"
                    );
                    assert_eq!(
                        details[0].1["metadata"]["entity_payload"]["actions"]["overflow_actions"][0]["text"],
                        "Open in Hamster"
                    );
                }

                // 9b. Flexpane for unauthorized user, cross-org entity, or unlinked user →
                //     fail closed on entity metadata AND present explicit Flexpane error!
                for (user, ref_id, label) in [
                    ("U_NO_ACCESS", thread_id.to_string(), "unauthorized user"),
                    ("U_OWNER", other_thread.to_string(), "cross-org thread"),
                ] {
                    calls.lock().unwrap().clear();
                    let ok = handle_entity_details(
                        &state,
                        &install,
                        EntityDetailsRequestedEvent {
                            user: user.into(),
                            trigger_id: "TRIG_DENY".into(),
                            external_ref_type: "thread".into(),
                            external_ref_id: ref_id,
                        },
                    )
                    .await?;
                    assert!(ok, "Flexpane error presentation for {label} should return Ok(true)");
                    let recorded = calls.lock().unwrap();
                    let details: Vec<_> = recorded
                        .iter()
                        .filter(|(m, _)| m == "entity.presentDetails")
                        .collect();
                    assert_eq!(details.len(), 1, "{label} must send explicit Flexpane error");
                    assert!(
                        details[0].1.get("metadata").is_none(),
                        "{label} must never leak entity metadata"
                    );
                    assert_eq!(
                        details[0].1["error"]["status"], "custom_partial_view",
                        "{label} must use custom_partial_view error"
                    );
                }

                // 9c. Flexpane for unlinked user → explicit link-account Flexpane error + DM nudge
                calls.lock().unwrap().clear();
                let ok = handle_entity_details(
                    &state,
                    &install,
                    EntityDetailsRequestedEvent {
                        user: "U_UNLINKED_FLEX".into(),
                        trigger_id: "TRIG_UNLINKED_FLEX".into(),
                        external_ref_type: "thread".into(),
                        external_ref_id: thread_id.to_string(),
                    },
                )
                .await?;
                assert!(ok, "unlinked Flexpane request should present link-account error");
                {
                    let recorded = calls.lock().unwrap();
                    let details: Vec<_> = recorded
                        .iter()
                        .filter(|(m, _)| m == "entity.presentDetails")
                        .collect();
                    assert_eq!(details.len(), 1);
                    assert!(details[0].1.get("metadata").is_none());
                    assert_eq!(details[0].1["error"]["status"], "custom_partial_view");
                    assert!(
                        details[0].1["error"]["custom_title"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("Link your Hamster account")
                    );
                    assert!(
                        recorded.iter().any(|(m, _)| m == "chat.postMessage"),
                        "unlinked entity_details_requested should still send DM nudge"
                    );
                }

                // 10. Event-driven live state updates via chat_unfurls + mark_dirty + refresh_next_inner:
                //     clean rows do zero work; marking dirty with unchanged state sends 0 Slack calls;
                //     marking dirty after phase change re-calls chat.unfurl in place immediately.
                calls.lock().unwrap().clear();
                assert!(
                    !refresh_next_inner(&state, Some(&install)).await?,
                    "clean chat_unfurls rows must do zero work"
                );
                mark_dirty(&pool, "thread", thread_id).await;
                while refresh_next_inner(&state, Some(&install)).await? {}
                assert!(
                    unfurl_calls(&calls).is_empty(),
                    "unchanged entity state must not call chat.unfurl"
                );

                // Transition thread phase to `released` (Done) and mark dirty → live update!
                sqlx::query("UPDATE workspace_threads SET phase = 'released' WHERE id = $1")
                    .bind(thread_id)
                    .execute(&pool)
                    .await?;
                mark_dirty(&pool, "thread", thread_id).await;
                calls.lock().unwrap().clear();
                let mut refreshed = 0usize;
                while refresh_next_inner(&state, Some(&install)).await? {
                    refreshed += 1;
                }
                assert!(refreshed >= 1, "dirty rows referencing thread_id must be refreshed");
                let live_sent = unfurl_calls(&calls);
                assert!(
                    live_sent.iter().any(|body| {
                        body["channel"] == "D_OWNER"
                            && body["ts"] == "100.1"
                            && body["unfurls"][&path_url]["blocks"]
                                .to_string()
                                .contains("Done")
                    }),
                    "updated unfurl card should reflect new Done phase"
                );

                // 11. A channel shared after its preview was recorded gets no refresh write, like a
                //     fresh paste there; unshared public, private and DM previews still refresh.
                sqlx::query("UPDATE memberships SET active = false WHERE org_id=$1 AND user_id=$2")
                    .bind(org)
                    .bind(no_access)
                    .execute(&pool)
                    .await?;
                let tracked = [TrackedLink::from_target(
                    path_url.clone(),
                    &UnfurlTarget::Thread(thread_id),
                )];
                for (channel, ts, kind) in [
                    ("C_PUBLIC", "110.1", "org_public"),
                    ("G_PRIV_OK", "110.2", "closed_private"),
                    ("G_EXT_SHARED", "110.3", "closed_private"),
                    ("C_EXT_SHARED", "110.4", "org_public"),
                    ("G_PENDING_SHARED", "110.5", "closed_private"),
                ] {
                    record_unfurl(
                        &pool, install_id, org, channel, ts, owner, kind, &tracked, "recorded",
                    )
                    .await?;
                }
                sqlx::query("UPDATE workspace_threads SET title='Updated replay thread' WHERE id=$1")
                    .bind(thread_id)
                    .execute(&pool)
                    .await?;
                mark_dirty(&pool, "thread", thread_id).await;
                calls.lock().unwrap().clear();
                while refresh_next_inner(&state, Some(&install)).await? {}
                let calls_to = |method: &str, channel: &str| -> Vec<Value> {
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(m, body)| m == method && body.to_string().contains(channel))
                        .map(|(_, body)| body.clone())
                        .collect()
                };
                for channel in ["G_EXT_SHARED", "C_EXT_SHARED", "G_PENDING_SHARED"] {
                    assert_eq!(
                        calls_to("conversations.info", channel).len(),
                        1,
                        "refresh must check current sharing for {channel}"
                    );
                    assert!(
                        calls_to("chat.unfurl", channel).is_empty(),
                        "refresh must not write to shared or pending-share {channel}"
                    );
                }
                for channel in ["C_PUBLIC", "G_PRIV_OK", "D_OWNER"] {
                    let writes = calls_to("chat.unfurl", channel);
                    assert!(!writes.is_empty(), "unshared {channel} must still refresh");
                    assert!(
                        writes
                            .iter()
                            .all(|body| body.to_string().contains("Updated replay thread")),
                        "{channel} refresh must carry the edited title"
                    );
                }
                assert_eq!(calls_to("conversations.info", "C_PUBLIC").len(), 1);
                assert_eq!(calls_to("conversations.info", "G_PRIV_OK").len(), 1);
                assert!(calls_to("conversations.info", "D_OWNER").is_empty());

                Ok::<_, anyhow::Error>(())
            }
        })
        .await;

        unsafe {
            std::env::remove_var("STUDIO_SLACK_API_URL");
            std::env::remove_var("STUDIO_CHAT_PUBLIC_ORIGIN");
        }
        result
    }

    /// Two events for one message that record its first preview at the same moment both keep
    /// their link, so a later refresh updates each one.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_overlapping_first_records_keep_every_link() -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_unfurl_overlap", |pool| async move {
            let (org, install) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Org',$2)")
                .bind(org)
                .bind(format!("org-{org}"))
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference) \
                 VALUES($1,$2,'slack','T1','UBOT','unused')",
            )
            .bind(install)
            .bind(org)
            .execute(&pool)
            .await?;
            let links: Vec<TrackedLink> = ["first", "second"]
                .map(|name| {
                    TrackedLink::from_target(
                        format!("https://foundry.tryhamster.com/threads/{name}"),
                        &UnfurlTarget::Thread(Uuid::new_v4()),
                    )
                })
                .into();

            let mut held = pool.begin().await?;
            sqlx::query("LOCK chat_unfurls IN SHARE MODE")
                .execute(&mut *held)
                .await?;
            let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *held)
                .await?;
            let records: Vec<_> = links
                .iter()
                .map(|link| {
                    let (pool, link) = (pool.clone(), link.clone());
                    tokio::spawn(async move {
                        record_unfurl(
                            &pool, install, org, "C1", "100.1", Uuid::new_v4(), "closed_private",
                            &[link], "hash",
                        )
                        .await
                    })
                })
                .collect();
            let blocked = "SELECT count(*) FROM pg_stat_activity \
                           WHERE $1 = ANY(pg_blocking_pids(pid)) AND query LIKE 'INSERT INTO chat_unfurls%'";
            while sqlx::query_scalar::<_, i64>(blocked)
                .bind(holder)
                .fetch_one(&pool)
                .await?
                < 2
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            held.commit().await?;
            for record in records {
                record.await??;
            }

            let mut urls: Vec<String> = sqlx::query_scalar(
                "SELECT link->>'url' FROM chat_unfurls, jsonb_array_elements(links) AS link",
            )
            .fetch_all(&pool)
            .await?;
            urls.sort();
            let expected: Vec<String> = links.iter().map(|link| link.url.clone()).collect();
            assert_eq!(urls, expected, "both links stay tracked on the one message");
            let targets: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_unfurl_targets")
                .fetch_one(&pool)
                .await?;
            assert_eq!(targets, 2);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn present_entity_error_sends_custom_partial_view_without_metadata() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().route(
            "/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let recorded = recorded.clone();
                async move {
                    let parsed: Value =
                        serde_json::from_str(&body).unwrap_or_else(|_| Value::String(body.clone()));
                    recorded.lock().unwrap().push((method, parsed.clone()));
                    if parsed["trigger_id"] == "TRIG_EXPIRED" {
                        Json(json!({ "ok": false, "error": "expired_trigger_id" }))
                    } else {
                        Json(json!({ "ok": true }))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let _env_guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;
        let prev = std::env::var("STUDIO_SLACK_API_URL").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
        }

        let ok = super::super::slack::api::present_entity_error(
            "xoxb-test",
            "TRIG_ERR",
            "Access required",
            "You cannot decide this proposal.",
        )
        .await
        .expect("present_entity_error call");
        assert!(ok);

        let expired = super::super::slack::api::present_entity_error(
            "xoxb-test",
            "TRIG_EXPIRED",
            "Access required",
            "Expired trigger.",
        )
        .await
        .expect("expired trigger should not error");
        assert!(!expired);

        unsafe {
            match prev {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].0, "entity.presentDetails");
        assert_eq!(recorded[0].1["trigger_id"], "TRIG_ERR");
        assert!(
            recorded[0].1.get("metadata").is_none(),
            "error response must omit metadata"
        );
        assert_eq!(recorded[0].1["error"]["status"], "custom_partial_view");
        assert_eq!(recorded[0].1["error"]["custom_title"], "Access required");
        assert_eq!(
            recorded[0].1["error"]["custom_message"],
            "You cannot decide this proposal."
        );
        assert_eq!(recorded[0].1["error"]["message_format"], "markdown");
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_flexpane_proposal_decisions_postgres_suite() -> anyhow::Result<()> {
        use axum::{body::Bytes, http::StatusCode, routing::put};
        use std::collections::HashMap;

        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let s3_objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let recorded = calls.clone();
        let s3_put = s3_objects.clone();
        let s3_get = s3_objects.clone();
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
                    async move {
                        let parsed: Value = serde_json::from_str(&body)
                            .unwrap_or_else(|_| Value::String(body.clone()));
                        recorded
                            .lock()
                            .unwrap()
                            .push((method.clone(), parsed.clone()));
                        match method.as_str() {
                            "entity.presentDetails"
                                if parsed["trigger_id"] == "TRIG_EXPIRED_AFTER_COMMIT" =>
                            {
                                Json(json!({ "ok": false, "error": "expired_trigger_id" }))
                            }
                            "conversations.open" => {
                                Json(json!({ "ok": true, "channel": { "id": "D_NUDGE" } }))
                            }
                            "chat.postMessage" => {
                                Json(json!({ "ok": true, "channel": "D_NUDGE", "ts": "900.1" }))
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

        let origin = "https://foundry.tryhamster.com";
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_origin = std::env::var("STUDIO_CHAT_PUBLIC_ORIGIN").ok();
        let prev_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
        let prev_s3_bucket = std::env::var("SYSTEM_KNOWLEDGE_S3_BUCKET").ok();
        let prev_s3_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").ok();
        let prev_s3_sec = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &base_url);
            std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", origin);
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", &base_url);
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
        }

        let result = studio_db::test_util::isolated("slack_flexpane_decisions", |pool| {
            let calls = calls.clone();
            async move {
                let state = unfurl_test_state(pool.clone(), origin).await;

                // Seed org, home project, second project (for cross-project unfurl), and other org.
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Approver')")
                    .bind(owner)
                    .bind(format!("{owner}@example.test"))
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;

                let home_project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Home','home')")
                    .bind(home_project)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(home_project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;

                let project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Cross','cross')")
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
                .bind(owner)
                .execute(&pool)
                .await?;

                // Non-approver reader (viewer role on `project`).
                let reader = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Reader')")
                    .bind(reader)
                    .bind(format!("{reader}@example.test"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)")
                    .bind(org)
                    .bind(reader)
                    .execute(&pool)
                    .await?;
                let reader_grant = sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                     SELECT $1,$2,$3,'user',$4,id,'allow','role' FROM authz_roles WHERE org_id=$2 AND name='Read only'",
                )
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(project)
                .bind(reader)
                .execute(&pool)
                .await?;
                assert_eq!(reader_grant.rows_affected(), 1);

                // Linked user with NO access to `project`.
                let no_access = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'NoAccess')")
                    .bind(no_access)
                    .bind(format!("{no_access}@example.test"))
                    .execute(&pool)
                    .await?;

                // Other org + project (for cross-org check).
                let other_owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Other')")
                    .bind(other_owner)
                    .bind(format!("{other_owner}@example.test"))
                    .execute(&pool)
                    .await?;
                let other_org = state.authz.bootstrap_org(other_owner).await?;
                let other_project = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'OtherProj','other')",
                )
                .bind(other_project)
                .bind(other_org)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(other_project)
                .bind(other_org)
                .bind(other_owner)
                .execute(&pool)
                .await?;

                // Slack install + links (notice home_project != project to verify cross-project!).
                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                     VALUES($1,$2,'slack','T1','UBOT','ref-1',13,$3)",
                )
                .bind(install_id)
                .bind(org)
                .bind(home_project)
                .execute(&pool)
                .await?;

                for (actor, slack_user, hash) in [
                    (owner, "U_OWNER", "h1"),
                    (reader, "U_READER", "h2"),
                    (no_access, "U_NO_ACCESS", "h3"),
                ] {
                    let conn_id = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                         VALUES($1,$2,$3,$4,'slack','Slack',$5,now() + interval '1 day')",
                    )
                    .bind(conn_id)
                    .bind(org)
                    .bind(home_project)
                    .bind(actor)
                    .bind(hash)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                         VALUES($1,$2,$3,$4,$5)",
                    )
                    .bind(Uuid::new_v4())
                    .bind(install_id)
                    .bind(slack_user)
                    .bind(actor)
                    .bind(conn_id)
                    .execute(&pool)
                    .await?;
                }

                let install = Install {
                    id: install_id,
                    provider: super::super::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION,
                    managed: true,
                };

                // Resolve owner's grant on `project` via `flexpane_grant_for_project` (cross-project!).
                let owner_grant = match super::super::worker::flexpane_grant_for_project(
                    &state, install_id, "U_OWNER", project,
                )
                .await?
                {
                    super::super::worker::FlexpaneGrant::Granted(g) => g,
                    _ => anyhow::bail!("expected owner grant on cross-project"),
                };

                // Publish initial snapshot with:
                // 1. Short Proposed decision
                // 2. Short Proposed scope
                // 3. Long (>4,000 chars) Proposed decision
                // 4. Short Proposed decision to accept first (then attach a REVISES revision)
                let doc_decision = Uuid::new_v4();
                let doc_scope = Uuid::new_v4();
                let doc_long = Uuid::new_v4();
                let doc_accepted = Uuid::new_v4();
                let long_body = "x".repeat(FLEXPANE_DESC_MAX_CHARS + 50);

                let pub1 = knowledge_files::execute(
                    &state,
                    &owner_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "seed-1",
                        "expectedRevision": null,
                        "files": [
                            {
                                "id": doc_decision,
                                "path": "decisions/use-rust.md",
                                "content": "---\ntype: decision\ntitle: Use Rust\nsupabuild:\n  status: proposed\n---\n\nUse Rust for the worker.\n"
                            },
                            {
                                "id": doc_scope,
                                "path": "scopes/flexpane.md",
                                "content": "---\ntype: scope\ntitle: Flexpane Scope\nsupabuild:\n  status: proposed\n---\n\nScope for Flexpane.\n"
                            },
                            {
                                "id": doc_long,
                                "path": "decisions/long.md",
                                "content": format!("---\ntype: decision\ntitle: Long Decision\nsupabuild:\n  status: proposed\n---\n\n{long_body}\n")
                            },
                            {
                                "id": doc_accepted,
                                "path": "decisions/already-accepted.md",
                                "content": "---\ntype: decision\ntitle: Already Accepted\nsupabuild:\n  status: proposed\n---\n\nOriginal accepted body.\n"
                            }
                        ]
                    }),
                )
                .await?;
                let rev1 = Uuid::parse_str(pub1["revision"].as_str().unwrap())?;

                // Accept `doc_accepted` so we can test already-accepted gating and REVISES gating.
                let accepted_res = knowledge_files::acceptance::decide_as_member(
                    &state,
                    &owner_grant,
                    "seed-accept",
                    knowledge_files::acceptance::Decide {
                        file_id: doc_accepted,
                        revision: rev1,
                        action: "accept".into(),
                        rationale: String::new(),
                    },
                    knowledge_files::acceptance::Channel::McpApp,
                )
                .await?;
                let rev2 = Uuid::parse_str(accepted_res["revision"].as_str().unwrap())?;

                // Publish a pending revision (`revises: doc_accepted`) as a new proposed doc.
                let doc_revision = Uuid::new_v4();
                let pub3 = knowledge_files::execute(
                    &state,
                    &owner_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "seed-rev",
                        "expectedRevision": rev2,
                        "changed": [{
                            "id": doc_revision,
                            "path": "decisions/already-accepted-v2.md",
                            "content": format!("---\ntype: decision\ntitle: Already Accepted v2\nsupabuild:\n  status: proposed\n  revises: {doc_accepted}\n---\n\nRevised body.\n")
                        }]
                    }),
                )
                .await?;
                let rev3 = Uuid::parse_str(pub3["revision"].as_str().unwrap())?;

                let present_calls = |calls: &Arc<Mutex<Vec<(String, Value)>>>| -> Vec<Value> {
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(m, _)| m == "entity.presentDetails")
                        .map(|(_, b)| b.clone())
                        .collect()
                };

                // ── A. Flexpane gating tests ─────────────────────────────────────────
                // 1. Approver + Proposed decision <=4000 chars → Accept/Reject + overflow Open
                let meta = flexpane_knowledge(&state, org, owner, origin, project, doc_decision, None)
                    .await?
                    .expect("metadata");
                let primary = meta["entity_payload"]["actions"]["primary_actions"]
                    .as_array()
                    .unwrap();
                assert_eq!(primary.len(), 2);
                assert_eq!(primary[0]["text"], "Accept");
                assert_eq!(primary[1]["text"], "Reject");
                assert_eq!(
                    meta["entity_payload"]["actions"]["overflow_actions"][0]["text"],
                    "Open in Hamster"
                );

                // 2. Approver + Proposed scope <=4000 chars → Accept/Reject + overflow Open
                let meta_scope = flexpane_knowledge(&state, org, owner, origin, project, doc_scope, None)
                    .await?
                    .expect("metadata");
                assert_eq!(
                    meta_scope["entity_payload"]["actions"]["primary_actions"]
                        .as_array()
                        .unwrap()
                        .len(),
                    2
                );

                // 3. Non-approver reader + Proposed decision → Open in Hamster only
                let meta_reader = flexpane_knowledge(&state, org, reader, origin, project, doc_decision, None)
                    .await?
                    .expect("metadata");
                assert_eq!(
                    meta_reader["entity_payload"]["actions"]["primary_actions"][0]["text"],
                    "Open in Hamster"
                );
                assert!(
                    meta_reader["entity_payload"]["actions"]
                        .get("overflow_actions")
                        .is_none()
                );

                // 4. Approver + Accepted doc → Open in Hamster only
                let meta_acc = flexpane_knowledge(&state, org, owner, origin, project, doc_accepted, None)
                    .await?
                    .expect("metadata");
                assert_eq!(
                    meta_acc["entity_payload"]["actions"]["primary_actions"][0]["text"],
                    "Open in Hamster"
                );

                // 5. Approver + REVISES pending revision → Open in Hamster only
                let meta_rev = flexpane_knowledge(&state, org, owner, origin, project, doc_revision, None)
                    .await?
                    .expect("metadata");
                assert_eq!(
                    meta_rev["entity_payload"]["actions"]["primary_actions"][0]["text"],
                    "Open in Hamster"
                );

                // 6. Approver + Truncated (>4,000 chars) Proposed doc → Open in Hamster + note
                let meta_long = flexpane_knowledge(&state, org, owner, origin, project, doc_long, None)
                    .await?
                    .expect("metadata");
                assert_eq!(
                    meta_long["entity_payload"]["actions"]["primary_actions"][0]["text"],
                    "Open in Hamster"
                );
                let fields = meta_long["entity_payload"]["custom_fields"]
                    .as_array()
                    .unwrap();
                assert!(fields.iter().any(|f| {
                    f["key"] == "note"
                        && f["value"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("Truncated")
                }));

                // 6b. Approver + Truncated (>4,000 chars) Proposed doc WITH extra_note → MUST keep extra_note!
                let conflict_note = "This proposal changed after you opened it. Review the latest text before deciding.";
                let meta_long_with_note = flexpane_knowledge(
                    &state,
                    org,
                    owner,
                    origin,
                    project,
                    doc_long,
                    Some(conflict_note),
                )
                .await?
                .expect("metadata");
                let fields_with_note = meta_long_with_note["entity_payload"]["custom_fields"]
                    .as_array()
                    .unwrap();
                let note_val = fields_with_note
                    .iter()
                    .find(|f| f["key"] == "note")
                    .and_then(|f| f["value"].as_str())
                    .expect("note field must be present on truncated doc with extra_note");
                assert!(
                    note_val.contains(conflict_note),
                    "truncated doc must never drop extra_note, got: {note_val}"
                );
                assert!(
                    note_val.contains("Truncated"),
                    "truncated doc should retain truncation guidance alongside extra_note, got: {note_val}"
                );

                // ── B. handle_flexpane_decision tests ────────────────────────────────
                // 1. Unlinked user → present_entity_error + nudge DM
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_UNLINKED".into(),
                        trigger_id: "TRIG_UNLINKED".into(),
                        project_id: project,
                        doc_id: doc_decision,
                        revision: rev3,
                    },
                    "ev-unlinked",
                )
                .await?;
                assert!(ok);
                let sent = present_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0]["error"]["status"], "custom_partial_view");
                assert!(
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(m, _)| m == "chat.postMessage"),
                    "unlinked click should send DM nudge"
                );

                // 2. Non-approver reader → present_entity_error, doc stays proposed
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_READER".into(),
                        trigger_id: "TRIG_READER".into(),
                        project_id: project,
                        doc_id: doc_decision,
                        revision: rev3,
                    },
                    "ev-reader",
                )
                .await?;
                assert!(ok);
                let sent = present_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0]["error"]["status"], "custom_partial_view");

                // 3. Cross-org project_id → present_entity_error
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_XORG".into(),
                        project_id: other_project,
                        doc_id: doc_decision,
                        revision: rev3,
                    },
                    "ev-xorg",
                )
                .await?;
                assert!(ok);
                let sent = present_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0]["error"]["status"], "custom_partial_view");

                // 4. Pending revision (`REVISES`) → refused, refreshed read-only with note
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_REV".into(),
                        project_id: project,
                        doc_id: doc_revision,
                        revision: rev3,
                    },
                    "ev-revises",
                )
                .await?;
                assert!(ok);
                let sent = present_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert!(sent[0].get("metadata").is_some());
                assert_eq!(
                    sent[0]["metadata"]["entity_payload"]["actions"]["primary_actions"][0]["text"],
                    "Open in Hamster"
                );

                // 5. Accept on Proposed decision (cross-project!) → commits + refreshes Flexpane
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_ACC".into(),
                        project_id: project,
                        doc_id: doc_decision,
                        revision: rev3,
                    },
                    "ev-accept-1",
                )
                .await?;
                assert!(ok);
                let sent = present_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(
                    sent[0]["metadata"]["entity_payload"]["custom_fields"][0]["value"],
                    "Decision (Accepted)"
                );
                assert_eq!(
                    sent[0]["metadata"]["entity_payload"]["actions"]["primary_actions"][0]["text"],
                    "Open in Hamster"
                );

                // 6. Stale Reject on already-Accepted doc → MUST NOT retire! Stays Accepted.
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "reject".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_STALE_REJ".into(),
                        project_id: project,
                        doc_id: doc_decision,
                        revision: rev3,
                    },
                    "ev-stale-reject",
                )
                .await?;
                assert!(ok);
                let sent = present_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(
                    sent[0]["metadata"]["entity_payload"]["custom_fields"][0]["value"],
                    "Decision (Accepted)"
                );

                // 7. Duplicate replay idempotency (re-running ev-accept-1) → Ok(true), still Accepted
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_REPLAY".into(),
                        project_id: project,
                        doc_id: doc_decision,
                        revision: rev3,
                    },
                    "ev-accept-1",
                )
                .await?;
                assert!(ok);

                // 8. Stale revision with UNCHANGED content → Reject on `doc_scope` still succeeds!
                //    (Notice head revision moved past `rev3` when `doc_decision` was accepted,
                //     and `doc_scope`'s content is unchanged; also test expired trigger_id after commit!)
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "reject".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_EXPIRED_AFTER_COMMIT".into(),
                        project_id: project,
                        doc_id: doc_scope,
                        revision: rev3,
                    },
                    "ev-reject-stale-unchanged",
                )
                .await?;
                assert!(
                    ok,
                    "expired trigger_id after commit must still return Ok(true) so event never retries"
                );
                let graph_after = knowledge_files::current_graph(&state, owner, project).await?;
                assert_eq!(
                    graph_after
                        .nodes
                        .get(&doc_scope)
                        .and_then(|n| n.concept.as_ref())
                        .and_then(|c| c.status),
                    Some(knowledge_files::okf::Status::Rejected)
                );

                // 9. Stale revision with CHANGED content → refused, refreshes with latest content
                let head_now = graph_after.revision;
                let doc_edited = Uuid::new_v4();
                let pub_edit1 = knowledge_files::execute(
                    &state,
                    &owner_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "seed-edit-1",
                        "expectedRevision": head_now,
                        "changed": [{
                            "id": doc_edited,
                            "path": "decisions/edited.md",
                            "content": "---\ntype: decision\ntitle: Edited\nsupabuild:\n  status: proposed\n---\n\nVersion 1.\n"
                        }]
                    }),
                )
                .await?;
                let rev_edit1 = Uuid::parse_str(pub_edit1["revision"].as_str().unwrap())?;
                knowledge_files::execute(
                    &state,
                    &owner_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": "seed-edit-2",
                        "expectedRevision": rev_edit1,
                        "changed": [{
                            "id": doc_edited,
                            "path": "decisions/edited.md",
                            "content": "---\ntype: decision\ntitle: Edited\nsupabuild:\n  status: proposed\n---\n\nVersion 2 (changed!).\n"
                        }]
                    }),
                )
                .await?;
                calls.lock().unwrap().clear();
                let ok = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_STALE_CHANGED".into(),
                        project_id: project,
                        doc_id: doc_edited,
                        revision: rev_edit1,
                    },
                    "ev-stale-changed",
                )
                .await?;
                assert!(ok);
                let graph_edited = knowledge_files::current_graph(&state, owner, project).await?;
                assert_eq!(
                    graph_edited
                        .nodes
                        .get(&doc_edited)
                        .and_then(|n| n.concept.as_ref())
                        .and_then(|c| c.status),
                    Some(knowledge_files::okf::Status::Proposed),
                    "changed proposal must stay proposed on stale click"
                );

                // 10. Transient/unexpected failure during handle_flexpane_decision → immediately
                //     calls present_entity_error ("Could not save decision") while trigger_id is
                //     valid and returns Ok(true) instead of Err (no 15s+ retry past 3s TTL).
                calls.lock().unwrap().clear();
                let saved_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
                // SAFETY: ignored test runs serialized with --test-threads=1.
                unsafe {
                    std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", "http://127.0.0.1:1");
                }
                let transient_res = handle_flexpane_decision(
                    &state,
                    &install,
                    FlexpaneDecisionClick {
                        action: "accept".into(),
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_TRANSIENT_ERR".into(),
                        project_id: project,
                        doc_id: doc_edited,
                        revision: graph_edited.revision,
                    },
                    "ev-transient-err",
                )
                .await;
                unsafe {
                    match saved_s3_ep {
                        Some(v) => std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", v),
                        None => std::env::remove_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT"),
                    }
                }
                assert!(
                    transient_res?,
                    "transient/unexpected error must return Ok(true) to avoid retrying past trigger_id TTL"
                );
                let sent_err = present_calls(&calls);
                assert_eq!(sent_err.len(), 1);
                assert_eq!(sent_err[0]["trigger_id"], "TRIG_TRANSIENT_ERR");
                assert!(sent_err[0].get("metadata").is_none());
                assert_eq!(sent_err[0]["error"]["status"], "custom_partial_view");
                assert_eq!(sent_err[0]["error"]["custom_title"], "Could not save decision");

                // 11. entity_details_requested for missing knowledge doc (`Ok(None)`) →
                //     falls back to present_entity_error instead of silent skip.
                calls.lock().unwrap().clear();
                let missing_doc = Uuid::new_v4();
                let ok = handle_entity_details(
                    &state,
                    &install,
                    EntityDetailsRequestedEvent {
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_MISSING_DOC".into(),
                        external_ref_type: "knowledge".into(),
                        external_ref_id: format!("{project}:{missing_doc}"),
                    },
                )
                .await?;
                assert!(ok);
                let sent_missing = present_calls(&calls);
                assert_eq!(sent_missing.len(), 1);
                assert_eq!(sent_missing[0]["trigger_id"], "TRIG_MISSING_DOC");
                assert!(sent_missing[0].get("metadata").is_none());
                assert_eq!(sent_missing[0]["error"]["status"], "custom_partial_view");
                assert_eq!(sent_missing[0]["error"]["custom_title"], "Details unavailable");

                // ── C. claim_action fast-lane test ───────────────────────────────────
                sqlx::query(
                    "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'ev-msg',$2)",
                )
                .bind(install_id)
                .bind(json!({"kind": "message"}))
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'ev-flex',$2)",
                )
                .bind(install_id)
                .bind(json!({"kind": FlexpaneDecisionClick::KIND}))
                .execute(&pool)
                .await?;
                let claimed = super::super::worker::claim_action(&pool)
                    .await?
                    .expect("claim_action must claim FlexpaneDecisionClick");
                assert_eq!(claimed.get::<String, _>("event_id"), "ev-flex");

                Ok::<_, anyhow::Error>(())
            }
        })
        .await;

        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
            match prev_origin {
                Some(v) => std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", v),
                None => std::env::remove_var("STUDIO_CHAT_PUBLIC_ORIGIN"),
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
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_flexpane_enrichment_postgres_suite() -> anyhow::Result<()> {
        let (slack_url, calls) = stub_slack_unfurl().await;
        let origin = "https://foundry.tryhamster.com";
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_origin = std::env::var("STUDIO_CHAT_PUBLIC_ORIGIN").ok();
        // SAFETY: ignored test runs serialized with --test-threads=1.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &slack_url);
            std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", origin);
        }

        let result = studio_db::test_util::isolated("slack_thread_flexpane_suite", |pool| {
            let calls = calls.clone();
            async move {
                let state = unfurl_test_state(pool.clone(), origin).await;

                // Seed org, owner, second participant (with read-only NO git_read), and 2 projects
                // (so `multi_project` is true and `Project` custom field is emitted).
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Edwin Chow')")
                    .bind(owner)
                    .bind(format!("{owner}@example.test"))
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;

                let no_git_reader = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Carol Viewer')")
                    .bind(no_git_reader)
                    .bind(format!("{no_git_reader}@example.test"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)")
                    .bind(org)
                    .bind(no_git_reader)
                    .execute(&pool)
                    .await?;

                let project = Uuid::new_v4();
                let other_project = Uuid::new_v4();
                for (pid, name, slug) in [
                    (project, "System", format!("system-{project}")),
                    (other_project, "Docs", format!("docs-{other_project}")),
                ] {
                    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                        .bind(pid)
                        .bind(org)
                        .bind(name)
                        .bind(slug)
                        .execute(&pool)
                        .await?;
                    sqlx::query(
                        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                         VALUES($1,$2,$1,$2,'project','{}',$3)",
                    )
                    .bind(pid)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                }

                // Grant `no_git_reader` a role with `read` ONLY (no `git_read`) on `project`.
                let read_no_git_role = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO authz_roles(id,org_id,name,actions) \
                     VALUES($1,$2,'ReadNoGit',ARRAY['read'])",
                )
                .bind(read_no_git_role)
                .bind(org)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                     VALUES($1,$2,$3,'user',$4,$5,'allow','role')",
                )
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(project)
                .bind(no_git_reader)
                .bind(read_no_git_role)
                .execute(&pool)
                .await?;

                // Install + links for owner and no_git_reader.
                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                     VALUES($1,$2,'slack','T1','UBOT','ref-1',13,$3)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;
                for (actor, slack_user, hash) in [
                    (owner, "U_OWNER", "h-owner"),
                    (no_git_reader, "U_NO_GIT", "h-nogit"),
                ] {
                    let conn_id = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                         VALUES($1,$2,$3,$4,'slack','Slack',$5,now() + interval '1 day')",
                    )
                    .bind(conn_id)
                    .bind(org)
                    .bind(project)
                    .bind(actor)
                    .bind(hash)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                         VALUES($1,$2,$3,$4,$5)",
                    )
                    .bind(Uuid::new_v4())
                    .bind(install_id)
                    .bind(slack_user)
                    .bind(actor)
                    .bind(conn_id)
                    .execute(&pool)
                    .await?;
                }
                let install = Install {
                    id: install_id,
                    provider: super::super::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION,
                    managed: true,
                };

                // ── Case 1: Enriched thread (brief == title, message, 2 changes, 2 participants,
                //            2 ready media + excluded deleted/uploading/cross-project media,
                //            open question, plus secret sub-discussion & forwarded messages) ──
                let enriched_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$3,$3,'thread','{}',$4)",
                )
                .bind(enriched_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO workspace_threads(id,title,brief,phase) \
                     VALUES($1,'Enrich Slack thread Flexpane','Enrich Slack thread Flexpane','building')",
                )
                .bind(enriched_id)
                .execute(&pool)
                .await?;

                // Top-level non-forwarded message (visible)
                sqlx::query(
                    "INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,context_id,provenance,created_at) \
                     VALUES($1,$2,$3,'Implemented parallel bounded Flexpane queries.','op-1',NULL,'{}'::jsonb,now() - interval '2 minutes')",
                )
                .bind(Uuid::new_v4())
                .bind(enriched_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                // Newer sub-discussion message (context_id IS NOT NULL -> MUST NOT LEAK)
                sqlx::query(
                    "INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,context_id,provenance,created_at) \
                     VALUES($1,$2,$3,'SECRET_SUBDISCUSSION_TEXT','op-2',$4,'{}'::jsonb,now() - interval '1 minute')",
                )
                .bind(Uuid::new_v4())
                .bind(enriched_id)
                .bind(owner)
                .bind(Uuid::new_v4())
                .execute(&pool)
                .await?;
                // Newest forwarded message (provenance->>'sourceId' IS NOT NULL -> MUST NOT LEAK)
                sqlx::query(
                    "INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,context_id,provenance,created_at) \
                     VALUES($1,$2,$3,'SECRET_FORWARDED_TEXT','op-3',NULL,'{\"sourceId\":\"slack-1\"}'::jsonb,now())",
                )
                .bind(Uuid::new_v4())
                .bind(enriched_id)
                .bind(owner)
                .execute(&pool)
                .await?;

                // Open question assigned to Carol -> populates Waiting on + Open question
                sqlx::query(
                    "INSERT INTO workspace_questions(id,thread_id,text,assignee_id,status) \
                     VALUES($1,$2,'Should we keep date_updated on task entities?',$3,'open')",
                )
                .bind(Uuid::new_v4())
                .bind(enriched_id)
                .bind(no_git_reader)
                .execute(&pool)
                .await?;

                // Participants: owner + Carol Viewer
                for (uid, role) in [(owner, "owner"), (no_git_reader, "reviewer")] {
                    sqlx::query(
                        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,$3)",
                    )
                    .bind(enriched_id)
                    .bind(uid)
                    .bind(role)
                    .execute(&pool)
                    .await?;
                }

                // Repo + 2 changes (1 pending, 1 merged)
                let repo_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) \
                     VALUES($1,'flex','our-git','token','flex','organization',$2,'flex','flex','flex','active')",
                )
                .bind(repo_id)
                .bind(org)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) \
                     VALUES($1,$2,'gethamster/oss-system','main',true)",
                )
                .bind(repo_id)
                .bind(project)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,file_stats,description,updated_at) \
                     VALUES($1,$2,$3,$4,'a1','b1','c1','pending',$5,'fix-flexpane',$6,'SECRET_CHANGE_DESC',now())",
                )
                .bind(Uuid::new_v4())
                .bind(project)
                .bind(enriched_id)
                .bind(repo_id)
                .bind(owner)
                .bind(json!({
                    "files": [
                        {"path": "unfurl.rs", "additions": 40, "deletions": 8},
                        {"path": "tests.rs", "additions": 5, "deletions": 2}
                    ]
                }))
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,updated_at) \
                     VALUES($1,$2,$3,$4,'a2','b2','c2','merged',$5,'prep-refactor',now() - interval '1 hour')",
                )
                .bind(Uuid::new_v4())
                .bind(project)
                .bind(enriched_id)
                .bind(repo_id)
                .bind(owner)
                .execute(&pool)
                .await?;

                // Evidence: 1 ready image + 1 ready html (included), plus 1 removed image,
                // 1 uploading image, and 1 ready image in another project (all excluded!).
                let ready_img = Uuid::new_v4();
                let ready_html = Uuid::new_v4();
                let removed_img = Uuid::new_v4();
                let uploading_img = Uuid::new_v4();
                let other_proj_img = Uuid::new_v4();
                for (mid, pid, kind, mtype, state_str, obj, ready_at) in [
                    (ready_img, project, "image", "image/png", "ready", Some(json!({})), true),
                    (ready_html, project, "html", "text/html", "ready", Some(json!({})), true),
                    (removed_img, project, "image", "image/png", "ready", Some(json!({})), true),
                    (uploading_img, project, "image", "image/png", "uploading", None, false),
                    (other_proj_img, other_project, "image", "image/png", "ready", Some(json!({})), true),
                ] {
                    sqlx::query(
                        "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
                         VALUES($1,$2,$3,$4,$5,$6,100,repeat('a',64),'cap',$7,$8,CASE WHEN $9 THEN now() ELSE NULL END)",
                    )
                    .bind(mid)
                    .bind(org)
                    .bind(pid)
                    .bind(owner)
                    .bind(kind)
                    .bind(mtype)
                    .bind(obj)
                    .bind(state_str)
                    .bind(ready_at)
                    .execute(&pool)
                    .await?;
                }
                for (mid, removed) in [
                    (ready_img, false),
                    (ready_html, false),
                    (removed_img, true),
                    (uploading_img, false),
                    (other_proj_img, false),
                ] {
                    sqlx::query(
                        "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by,removed_by,removed_at) \
                         VALUES($1,$2,'thread',$3,'upload',$4,CASE WHEN $5 THEN $4 ELSE NULL END,CASE WHEN $5 THEN now() ELSE NULL END)",
                    )
                    .bind(Uuid::new_v4())
                    .bind(mid)
                    .bind(enriched_id.to_string())
                    .bind(owner)
                    .bind(removed)
                    .execute(&pool)
                    .await?;
                }

                // Request Flexpane as owner (has git_read)
                calls.lock().unwrap().clear();
                let ok = handle_entity_details(
                    &state,
                    &install,
                    EntityDetailsRequestedEvent {
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_ENRICHED".into(),
                        external_ref_type: "thread".into(),
                        external_ref_id: enriched_id.to_string(),
                    },
                )
                .await?;
                assert!(ok);
                let sent: Vec<Value> = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(m, _)| m == "entity.presentDetails")
                    .map(|(_, b)| b.clone())
                    .collect();
                assert_eq!(sent.len(), 1);
                let payload = &sent[0]["metadata"]["entity_payload"];
                let desc = payload["fields"]["description"]["value"].as_str().unwrap();
                assert!(
                    desc.contains("**Latest update** (Edwin Chow):\nImplemented parallel bounded Flexpane queries."),
                    "expected top-level message in description, got: {desc}"
                );
                assert!(
                    desc.contains("**Open question**: Should we keep date_updated on task entities?"),
                    "expected open question in description, got: {desc}"
                );
                assert!(!desc.contains("SECRET_SUBDISCUSSION_TEXT"));
                assert!(!desc.contains("SECRET_FORWARDED_TEXT"));
                assert!(
                    !desc.starts_with("Enrich Slack thread Flexpane"),
                    "must not repeat title as brief"
                );
                assert!(
                    payload["fields"]["date_updated"]["value"].as_i64().unwrap_or(0) > 1_700_000_000
                );
                assert_eq!(
                    payload["display_order"],
                    json!([
                        "status",
                        "waiting_on",
                        "changes",
                        "project",
                        "starter",
                        "participants",
                        "evidence",
                        "date_updated",
                        "description"
                    ])
                );
                let cf = payload["custom_fields"].as_array().unwrap();
                let cf_val = |key: &str| {
                    cf.iter()
                        .find(|f| f["key"] == key)
                        .and_then(|f| f["value"].as_str())
                        .map(str::to_owned)
                };
                assert_eq!(cf_val("waiting_on").as_deref(), Some("Carol Viewer"));
                assert_eq!(
                    cf_val("changes").as_deref(),
                    Some("1 in review · 1 merged — fix-flexpane (2 files · +45 -10), prep-refactor")
                );
                assert_eq!(cf_val("project").as_deref(), Some("System"));
                assert_eq!(cf_val("starter").as_deref(), Some("Edwin Chow"));
                assert_eq!(cf_val("participants").as_deref(), Some("Edwin Chow, Carol Viewer"));
                assert_eq!(cf_val("evidence").as_deref(), Some("1 screenshot · 1 HTML report"));

                // ── Case 2: Viewer WITHOUT git_read gets Flexpane with Changes omitted & no change
                //            description leaked ──
                // Remove the top-level message so change description would be the fallback if leaked!
                sqlx::query("DELETE FROM workspace_messages WHERE thread_id=$1")
                    .bind(enriched_id)
                    .execute(&pool)
                    .await?;
                calls.lock().unwrap().clear();
                let ok = handle_entity_details(
                    &state,
                    &install,
                    EntityDetailsRequestedEvent {
                        user: "U_NO_GIT".into(),
                        trigger_id: "TRIG_NO_GIT".into(),
                        external_ref_type: "thread".into(),
                        external_ref_id: enriched_id.to_string(),
                    },
                )
                .await?;
                assert!(ok, "viewer without git_read must still receive Flexpane");
                let sent_no_git: Vec<Value> = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(m, _)| m == "entity.presentDetails")
                    .map(|(_, b)| b.clone())
                    .collect();
                assert_eq!(sent_no_git.len(), 1);
                let payload_no_git = &sent_no_git[0]["metadata"]["entity_payload"];
                let cf_no_git = payload_no_git["custom_fields"].as_array().unwrap();
                assert!(
                    cf_no_git.iter().all(|f| f["key"] != "changes"),
                    "Changes field must be omitted when viewer lacks git_read"
                );
                let desc_no_git = payload_no_git["fields"]["description"]["value"]
                    .as_str()
                    .unwrap_or_default();
                assert!(
                    !desc_no_git.contains("SECRET_CHANGE_DESC"),
                    "change description must never leak when viewer lacks git_read"
                );

                // ── Case 3: Thread with brief == title and NO other updates -> description omitted ──
                let bare_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$3,$3,'thread','{}',$4)",
                )
                .bind(bare_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO workspace_threads(id,title,brief,phase) \
                     VALUES($1,'Bare thread title','  bare thread title... ','discovery')",
                )
                .bind(bare_id)
                .execute(&pool)
                .await?;
                calls.lock().unwrap().clear();
                let ok = handle_entity_details(
                    &state,
                    &install,
                    EntityDetailsRequestedEvent {
                        user: "U_OWNER".into(),
                        trigger_id: "TRIG_BARE".into(),
                        external_ref_type: "thread".into(),
                        external_ref_id: bare_id.to_string(),
                    },
                )
                .await?;
                assert!(ok);
                let sent_bare: Vec<Value> = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(m, _)| m == "entity.presentDetails")
                    .map(|(_, b)| b.clone())
                    .collect();
                assert_eq!(sent_bare.len(), 1);
                let bare_payload = &sent_bare[0]["metadata"]["entity_payload"];
                assert!(
                    bare_payload["fields"].get("description").is_none(),
                    "fields.description must be omitted when brief duplicates title and no updates exist"
                );
                assert_eq!(
                    bare_payload["display_order"],
                    json!(["status", "project", "starter", "date_updated"])
                );

                Ok::<_, anyhow::Error>(())
            }
        })
        .await;

        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
            match prev_origin {
                Some(v) => std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", v),
                None => std::env::remove_var("STUDIO_CHAT_PUBLIC_ORIGIN"),
            }
        }
        result
    }

    #[test]
    fn unfurl_hash_changes_on_status_and_work_object_entity_updates() {
        let project = Uuid::new_v4();
        let entity_id = Uuid::new_v4();
        let origin = "https://studio.example";

        for target in [
            UnfurlTarget::Thread(entity_id),
            UnfurlTarget::Change {
                project,
                submission: entity_id,
            },
            UnfurlTarget::Knowledge {
                project,
                doc: entity_id,
            },
            UnfurlTarget::Incident {
                project,
                incident: entity_id,
            },
        ] {
            let tracked = TrackedLink::from_target(format!("{origin}/link"), &target);
            assert_eq!(tracked.to_target(), Some(target));
        }

        let inc_url = incident_url_for_origin(origin, project, entity_id);
        let open_card = json!({ &inc_url: render_entity_unfurl(
            "API 5xx spike",
            &inc_url,
            ThreadCardState::Blocked,
            "Open",
            StateEmphasis::Active,
            &["Critical".into(), "Core".into()],
            None,
        ) });
        let closed_card = json!({ &inc_url: render_entity_unfurl(
            "API 5xx spike",
            &inc_url,
            ThreadCardState::Done,
            "Closed",
            StateEmphasis::Muted,
            &["Critical".into(), "Core".into()],
            None,
        ) });
        let open_entity = build_work_object_entity(
            &inc_url,
            &inc_url,
            "slack#/entities/incident",
            "incident",
            format!("{project}:{entity_id}"),
            &work_object_summary(ThreadCardState::Blocked, "Open", &["Critical", "Core"]),
            "API 5xx spike",
        );
        let closed_entity = build_work_object_entity(
            &inc_url,
            &inc_url,
            "slack#/entities/incident",
            "incident",
            format!("{project}:{entity_id}"),
            &work_object_summary(ThreadCardState::Done, "Closed", &["Critical", "Core"]),
            "API 5xx spike",
        );

        let h_open = unfurl_hash(&open_card, std::slice::from_ref(&open_entity));
        let h_entity_only = unfurl_hash(&open_card, std::slice::from_ref(&closed_entity));
        let h_closed = unfurl_hash(&closed_card, std::slice::from_ref(&closed_entity));
        assert_ne!(
            h_open, h_entity_only,
            "Work Object entity change alone must invalidate card_hash"
        );
        assert_ne!(
            h_open, h_closed,
            "Status transition from Open to Closed must invalidate card_hash"
        );
        assert_eq!(
            h_closed,
            unfurl_hash(&closed_card, std::slice::from_ref(&closed_entity)),
            "Identical card + entity must hash deterministically"
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_mark_dirty_completeness_across_incidents_github_threads_and_knowledge()
    -> anyhow::Result<()> {
        use axum::{
            Router,
            body::Bytes,
            http::StatusCode,
            routing::{post, put},
        };
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use tokio::net::TcpListener;

        let _identity = crate::identity_fixture::Fixture::start().await?;

        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let s3_objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let s3_put = s3_objects.clone();
        let s3_get = s3_objects.clone();
        let calls_srv = calls.clone();
        let slack_app = Router::new()
            .route(
                "/test-bucket/{*key}",
                put(
                    move |axum::extract::Path(key): axum::extract::Path<String>, body: Bytes| {
                        let s3 = s3_put.clone();
                        async move {
                            s3.lock().unwrap().insert(key, body.to_vec());
                            (
                                StatusCode::OK,
                                [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                            )
                        }
                    },
                )
                .get(
                    move |axum::extract::Path(key): axum::extract::Path<String>| {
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
                    },
                ),
            )
            .route(
                "/{method}",
                post(
                    move |axum::extract::Path(method): axum::extract::Path<String>,
                          body: String| {
                        let calls = calls_srv.clone();
                        async move {
                            let parsed: Value = serde_json::from_str(&body)
                                .unwrap_or_else(|_| Value::String(body.clone()));
                            calls.lock().unwrap().push((method.clone(), parsed));
                            let response = match method.as_str() {
                                "conversations.info" => json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "D_OWNER",
                                        "is_im": true,
                                        "user": "U_OWNER",
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                }),
                                "chat.unfurl" => json!({"ok": true}),
                                _ => json!({"ok": true}),
                            };
                            axum::Json(response)
                        }
                    },
                ),
            );
        let slack_listener = TcpListener::bind("127.0.0.1:0").await?;
        let slack_addr = slack_listener.local_addr()?;
        let _slack_server = tokio::spawn(async move {
            let _ = axum::serve(slack_listener, slack_app).await;
        });

        let incident_id = Uuid::new_v4();
        let incident_status = Arc::new(Mutex::new("open".to_owned()));
        let signals_tenant = "workspace".to_owned();
        let signals_project = Arc::new(Mutex::new(String::new()));
        let inc_status_get = incident_status.clone();
        let inc_status_close = incident_status.clone();
        let sig_proj_get = signals_project.clone();
        let sig_proj_close = signals_project.clone();
        let sig_tenant_get = signals_tenant.clone();
        let sig_tenant_close = signals_tenant.clone();

        let signals_app = Router::new()
            .route(
                "/v1/incidents/{id}",
                axum::routing::get(
                    move |axum::extract::Path(id): axum::extract::Path<String>| {
                        let status = inc_status_get.clone();
                        let proj = sig_proj_get.clone();
                        let tenant = sig_tenant_get.clone();
                        async move {
                            let st = status.lock().unwrap().clone();
                            let p = proj.lock().unwrap().clone();
                            axum::Json(json!({
                                "id": id,
                                "tenant_id": tenant,
                                "project_id": p,
                                "scope": "product",
                                "title": "Checkout 5xx spike",
                                "status": st,
                                "severity": "critical",
                                "service": "checkout-api",
                                "environment": "production",
                                "opened_at": "2026-12-15T00:00:00Z"
                            }))
                        }
                    },
                ),
            )
            .route(
                "/v1/incidents/{id}/close",
                post(
                    move |axum::extract::Path(id): axum::extract::Path<String>| {
                        let status = inc_status_close.clone();
                        let proj = sig_proj_close.clone();
                        let tenant = sig_tenant_close.clone();
                        async move {
                            *status.lock().unwrap() = "closed".to_owned();
                            let p = proj.lock().unwrap().clone();
                            axum::Json(json!({
                                "id": id,
                                "tenant_id": tenant,
                                "project_id": p,
                                "status": "closed"
                            }))
                        }
                    },
                ),
            );
        let signals_listener = TcpListener::bind("127.0.0.1:0").await?;
        let signals_addr = signals_listener.local_addr()?;
        let _signals_server = tokio::spawn(async move {
            let _ = axum::serve(signals_listener, signals_app).await;
        });

        let origin = "https://studio.example";
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_origin = std::env::var("STUDIO_CHAT_PUBLIC_ORIGIN").ok();
        let prev_signals = std::env::var("STUDIO_SIGNALS_URL").ok();
        let prev_harness = std::env::var("STUDIO_HARNESS_URL").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        let prev_tenant = std::env::var("STUDIO_SANDBOX_ACCESS_TENANT").ok();
        let prev_creds = std::env::var("STUDIO_BACKEND_CREDENTIALS_JSON").ok();
        let prev_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
        let prev_s3_bucket = std::env::var("SYSTEM_KNOWLEDGE_S3_BUCKET").ok();
        let prev_s3_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").ok();
        let prev_s3_sec = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").ok();

        let result = studio_db::test_util::isolated("slack_unfurl_mark_dirty_complete", |pool| {
            let calls = calls.clone();
            let signals_project = signals_project.clone();
            async move {
                let state = unfurl_test_state(pool.clone(), origin).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Alice')")
                    .bind(owner)
                    .bind(format!("{owner}@example.com"))
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;
                let project = Uuid::new_v4();
                let install_id = Uuid::new_v4();
                let conn_id = Uuid::new_v4();
                let repo_id = Uuid::new_v4();
                let submission_id = Uuid::new_v4();

                *signals_project.lock().unwrap() = project.to_string();

                unsafe {
                    std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{slack_addr}"));
                    std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", origin);
                    std::env::set_var("STUDIO_SIGNALS_URL", format!("http://{signals_addr}"));
                    std::env::set_var("STUDIO_HARNESS_URL", format!("http://{signals_addr}"));
                    std::env::set_var(
                        "STUDIO_HARNESS_SERVICE_SECRET",
                        "unfurl-test-secret-of-32-bytes!!",
                    );
                    std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "unfurl-test");
                    std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", format!("http://{slack_addr}"));
                    std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
                    std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
                    std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
                    std::env::set_var(
                        "STUDIO_BACKEND_CREDENTIALS_JSON",
                        json!({
                            studio_core::project_bindings::INSTANCE_SIGNALS: {
                                "organizationId": org,
                                "tenantId": "workspace",
                                "signalsToken": "test-signals-token"
                            }
                        })
                        .to_string(),
                    );
                }

                sqlx::query(
                    "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Core',$3)",
                )
                .bind(project)
                .bind(org)
                .bind(format!("core-{project}"))
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;

                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                     VALUES($1,$2,'slack','T_DIRTY','U_BOT','ref-dirty',$3,$4)",
                )
                .bind(install_id)
                .bind(org)
                .bind(super::super::slack::MANIFEST_VERSION_WORK_OBJECTS)
                .bind(project)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','Slack',$5,now()+interval '1 day')",
                )
                .bind(conn_id)
                .bind(owner)
                .bind(org)
                .bind(project)
                .bind(format!("hash-{conn_id}"))
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'U_OWNER',$3,$4)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(owner)
                .bind(conn_id)
                .execute(&pool)
                .await?;

                let thread_id =
                    seed_thread(&pool, org, project, owner, "Unfurl live thread", "discovery")
                        .await?;
                let gh_thread_id =
                    seed_thread(&pool, org, project, owner, "GitHub PR live thread", "discovery")
                        .await?;

                sqlx::query(
                    "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) \
                     VALUES($1,'unfurl','our-git','token','unfurl','organization',$2,'unfurl','unfurl','unfurl','active')",
                )
                .bind(repo_id)
                .bind(org)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) \
                     VALUES($1,$2,'org/core','main',true)",
                )
                .bind(repo_id)
                .bind(project)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,file_stats) \
                     VALUES($1,$2,$3,$4,'aaa','bbb','ccc','pending',$5,'feat/live-unfurl','{\"files\":[{\"path\":\"a.rs\",\"additions\":10,\"deletions\":2}]}'::jsonb)",
                )
                .bind(submission_id)
                .bind(project)
                .bind(thread_id)
                .bind(repo_id)
                .bind(owner)
                .execute(&pool)
                .await?;

                let install = Install {
                    id: install_id,
                    provider: super::super::Provider::Slack,
                    app_user_id: "U_BOT".into(),
                    token: "xoxb-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION_WORK_OBJECTS,
                    managed: true,
                };

                let unfurl_calls = |calls: &Arc<Mutex<Vec<(String, Value)>>>| -> Vec<Value> {
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(m, _)| m == "chat.unfurl")
                        .map(|(_, b)| b.clone())
                        .collect()
                };

                // 1. Incident unfurl + telemetry::close -> marks dirty & refreshes card + Work Object
                let _ = crate::telemetry::read_incident(&state, owner, org, project, incident_id)
                    .await?;
                let inc_url = incident_url_for_origin(origin, project, incident_id);
                assert!(
                    handle(
                        &state,
                        &install,
                        LinkSharedEvent {
                            user: "U_OWNER".into(),
                            channel: "D_OWNER".into(),
                            message_ts: "200.1".into(),
                            links: vec![inc_url.clone()],
                        },
                    )
                    .await?
                );
                let initial = unfurl_calls(&calls);
                assert_eq!(initial.len(), 1);
                assert!(
                    initial[0]["unfurls"][&inc_url]["blocks"]
                        .to_string()
                        .contains("Open")
                );
                assert!(
                    initial[0]["metadata"]["entities"][0]["entity_payload"]["attributes"]
                        ["display_type"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("Open")
                );

                calls.lock().unwrap().clear();
                crate::telemetry::close(
                    &state,
                    owner,
                    org,
                    project,
                    incident_id,
                    Uuid::new_v4(),
                    "Mitigated in production",
                )
                .await?;
                let dirty_count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM chat_unfurls WHERE message_ts='200.1' AND dirty_at IS NOT NULL",
                )
                .fetch_one(&pool)
                .await?;
                assert_eq!(dirty_count, 1, "telemetry::close must mark incident unfurl dirty");
                while refresh_next_inner(&state, Some(&install)).await? {}
                let refreshed = unfurl_calls(&calls);
                assert_eq!(refreshed.len(), 1, "dirty incident unfurl must re-call chat.unfurl");
                assert!(
                    refreshed[0]["unfurls"][&inc_url]["blocks"]
                        .to_string()
                        .contains("Closed"),
                    "refreshed incident Block Kit card must show Closed"
                );
                assert!(
                    refreshed[0]["metadata"]["entities"][0]["entity_payload"]["attributes"]
                        ["display_type"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("Closed"),
                    "refreshed incident Work Object entity must show Closed"
                );

                // 2. Our Git change hold_raised & release_raised -> marks change + thread dirty
                let ch_url = change_url_for_origin(origin, project, submission_id);
                calls.lock().unwrap().clear();
                assert!(
                    handle(
                        &state,
                        &install,
                        LinkSharedEvent {
                            user: "U_OWNER".into(),
                            channel: "D_OWNER".into(),
                            message_ts: "200.2".into(),
                            links: vec![ch_url.clone()],
                        },
                    )
                    .await?
                );
                calls.lock().unwrap().clear();
                crate::source::submissions::hold_raised(
                    &state,
                    org,
                    project,
                    submission_id,
                    &["a.rs".to_owned()],
                )
                .await?;
                while refresh_next_inner(&state, Some(&install)).await? {}
                let held_calls = unfurl_calls(&calls);
                assert_eq!(held_calls.len(), 1, "hold_raised must trigger change unfurl refresh");
                assert!(
                    held_calls[0]["unfurls"][&ch_url]["blocks"]
                        .to_string()
                        .contains("Held")
                );
                assert!(
                    held_calls[0]["metadata"]["entities"][0]["entity_payload"]["attributes"]
                        ["display_type"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("Held")
                );

                calls.lock().unwrap().clear();
                let released = crate::source::submissions::release_raised(
                    &state,
                    org,
                    project,
                    submission_id,
                )
                .await?;
                assert_eq!(released.as_deref(), Some("pending"));
                while refresh_next_inner(&state, Some(&install)).await? {}
                let rel_calls = unfurl_calls(&calls);
                assert_eq!(rel_calls.len(), 1, "release_raised must trigger change unfurl refresh");
                assert!(
                    rel_calls[0]["unfurls"][&ch_url]["blocks"]
                        .to_string()
                        .contains("In review")
                );

                // 3. Thread close & reopen via workspace::commands::execute_member -> marks dirty
                let th_url = thread_list::thread_url_for_origin(origin, thread_id);
                calls.lock().unwrap().clear();
                assert!(
                    handle(
                        &state,
                        &install,
                        LinkSharedEvent {
                            user: "U_OWNER".into(),
                            channel: "D_OWNER".into(),
                            message_ts: "200.3".into(),
                            links: vec![th_url.clone()],
                        },
                    )
                    .await?
                );
                calls.lock().unwrap().clear();
                crate::workspace::commands::execute_member(
                    &state,
                    owner,
                    thread_id,
                    crate::workspace::commands::Command {
                        operation_id: format!("close-{}", Uuid::new_v4()),
                        action: "close".into(),
                        payload: json!({"reason": "finished", "note": "Shipped"}),
                        expected_version: None,
                    },
                )
                .await?;
                while refresh_next_inner(&state, Some(&install)).await? {}
                let closed_th = unfurl_calls(&calls);
                assert_eq!(closed_th.len(), 1, "thread close must refresh thread unfurl");
                assert!(
                    closed_th[0]["metadata"]["entities"][0]["entity_payload"]["attributes"]
                        ["display_type"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("Closed")
                );

                calls.lock().unwrap().clear();
                crate::workspace::commands::execute_member(
                    &state,
                    owner,
                    thread_id,
                    crate::workspace::commands::Command {
                        operation_id: format!("reopen-{}", Uuid::new_v4()),
                        action: "reopen".into(),
                        payload: json!({"reason": "Follow-up needed"}),
                        expected_version: None,
                    },
                )
                .await?;
                while refresh_next_inner(&state, Some(&install)).await? {}
                let reopened_th = unfurl_calls(&calls);
                assert_eq!(reopened_th.len(), 1, "thread reopen must refresh thread unfurl");

                // 4. GitHub external PR reconcile_merged -> marks linked thread unfurl dirty
                let gh_th_url = thread_list::thread_url_for_origin(origin, gh_thread_id);
                sqlx::query(
                    "INSERT INTO thread_external_changes(project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,description,operation_id) \
                     VALUES($1,$2,'github','4242','99',$3,'PR desc',$4)",
                )
                .bind(project)
                .bind(gh_thread_id)
                .bind(owner)
                .bind(Uuid::new_v4())
                .execute(&pool)
                .await?;
                calls.lock().unwrap().clear();
                assert!(
                    handle(
                        &state,
                        &install,
                        LinkSharedEvent {
                            user: "U_OWNER".into(),
                            channel: "D_OWNER".into(),
                            message_ts: "200.4".into(),
                            links: vec![gh_th_url.clone()],
                        },
                    )
                    .await?
                );
                calls.lock().unwrap().clear();
                crate::source::changes::external::reconcile_merged(
                    &state,
                    project,
                    crate::source::changes::external::Host::Github,
                    "4242",
                    "99",
                    chrono::Utc::now(),
                    "Add live unfurl",
                    "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
                )
                .await;
                let gh_dirty: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM chat_unfurls WHERE message_ts='200.4' AND dirty_at IS NOT NULL",
                )
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    gh_dirty, 1,
                    "GitHub PR reconcile_merged must mark linked thread unfurl dirty"
                );
                while refresh_next_inner(&state, Some(&install)).await? {}
                let gh_refreshed = unfurl_calls(&calls);
                assert_eq!(
                    gh_refreshed.len(),
                    1,
                    "GitHub PR merge must refresh linked thread unfurl"
                );

                // 5. Knowledge proposal edit via knowledge_files::execute -> marks knowledge unfurl dirty & refreshes
                let owner_grant = match super::super::worker::flexpane_grant_for_project(
                    &state,
                    install_id,
                    "U_OWNER",
                    project,
                )
                .await?
                {
                    super::super::worker::FlexpaneGrant::Granted(g) => g,
                    _ => anyhow::bail!("expected owner grant on project"),
                };
                let doc_id = Uuid::new_v4();
                let doc_path = "decisions/live-unfurl-test.md";
                let initial_md = "---\ntype: decision\ntitle: Initial Decision\nsupabuild:\n  status: proposed\n---\n\nInitial rationale.\n";
                let pub1 = knowledge_files::execute(
                    &state,
                    &owner_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": format!("pub1-{}", Uuid::new_v4()),
                        "expectedRevision": null,
                        "files": [{
                            "id": doc_id,
                            "path": doc_path,
                            "content": initial_md,
                        }]
                    }),
                )
                .await?;
                let rev1 = Uuid::parse_str(pub1["revision"].as_str().unwrap())?;

                let kn_url = knowledge_url_for_origin(origin, project, doc_id);
                calls.lock().unwrap().clear();
                assert!(
                    handle(
                        &state,
                        &install,
                        LinkSharedEvent {
                            user: "U_OWNER".into(),
                            channel: "D_OWNER".into(),
                            message_ts: "200.5".into(),
                            links: vec![kn_url.clone()],
                        },
                    )
                    .await?
                );
                let kn_init = unfurl_calls(&calls);
                assert_eq!(kn_init.len(), 1);
                assert!(
                    kn_init[0]["unfurls"][&kn_url]["blocks"]
                        .to_string()
                        .contains("Initial Decision")
                );

                // Revise proposal title via knowledge.publish -> must mark dirty automatically!
                let revised_md = "---\ntype: decision\ntitle: Revised Decision\nsupabuild:\n  status: proposed\n---\n\nUpdated rationale.\n";
                calls.lock().unwrap().clear();
                let _pub2 = knowledge_files::execute(
                    &state,
                    &owner_grant,
                    "knowledge.publish",
                    &json!({
                        "operationId": format!("pub2-{}", Uuid::new_v4()),
                        "expectedRevision": rev1,
                        "changed": [{
                            "id": doc_id,
                            "path": doc_path,
                            "content": revised_md,
                        }]
                    }),
                )
                .await?;
                let kn_dirty: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM chat_unfurls WHERE message_ts='200.5' AND dirty_at IS NOT NULL",
                )
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    kn_dirty, 1,
                    "knowledge_files::publish must mark edited knowledge unfurl dirty"
                );
                while refresh_next_inner(&state, Some(&install)).await? {}
                let kn_refreshed = unfurl_calls(&calls);
                assert_eq!(kn_refreshed.len(), 1);
                assert!(
                    kn_refreshed[0]["unfurls"][&kn_url]["blocks"]
                        .to_string()
                        .contains("Revised Decision")
                );
                assert!(
                    kn_refreshed[0]["metadata"]["entities"][0]["entity_payload"]["attributes"]
                        ["title"]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("Revised Decision")
                );

                Ok::<_, anyhow::Error>(())
            }
        })
        .await;

        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
            match prev_origin {
                Some(v) => std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", v),
                None => std::env::remove_var("STUDIO_CHAT_PUBLIC_ORIGIN"),
            }
            match prev_signals {
                Some(v) => std::env::set_var("STUDIO_SIGNALS_URL", v),
                None => std::env::remove_var("STUDIO_SIGNALS_URL"),
            }
            match prev_harness {
                Some(v) => std::env::set_var("STUDIO_HARNESS_URL", v),
                None => std::env::remove_var("STUDIO_HARNESS_URL"),
            }
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
            match prev_tenant {
                Some(v) => std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", v),
                None => std::env::remove_var("STUDIO_SANDBOX_ACCESS_TENANT"),
            }
            match prev_creds {
                Some(v) => std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", v),
                None => std::env::remove_var("STUDIO_BACKEND_CREDENTIALS_JSON"),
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
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_flexpane_actionable_changes_threads_incidents_postgres_suite()
    -> anyhow::Result<()> {
        let _guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;
        let _identity = crate::identity_fixture::Fixture::start().await?;
        use axum::{Router, routing::post};
        use std::sync::{Arc, Mutex};
        use tokio::net::TcpListener;

        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let slack_calls = calls.clone();
        let slack_app = Router::new().route(
            "/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>,
                      body: axum::body::Bytes| {
                    let calls = slack_calls.clone();
                    async move {
                        let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| {
                            let pairs: serde_json::Map<String, Value> =
                                url::form_urlencoded::parse(&body)
                                    .map(|(k, v)| (k.into_owned(), Value::String(v.into_owned())))
                                    .collect();
                            Value::Object(pairs)
                        });
                        calls.lock().unwrap().push((method.clone(), parsed.clone()));
                        let response = match method.as_str() {
                            "users.info" => {
                                let u = parsed["user"].as_str().unwrap_or_default();
                                if u == "U_GUEST" {
                                    json!({
                                        "ok": true,
                                        "user": {
                                            "id": "U_GUEST",
                                            "team_id": "T_ACT",
                                            "is_restricted": true,
                                            "is_ultra_restricted": false,
                                            "is_bot": false,
                                            "deleted": false,
                                            "is_stranger": false
                                        }
                                    })
                                } else {
                                    json!({
                                        "ok": true,
                                        "user": {
                                            "id": u,
                                            "team_id": "T_ACT",
                                            "is_restricted": false,
                                            "is_ultra_restricted": false,
                                            "is_bot": false,
                                            "deleted": false,
                                            "is_stranger": false
                                        }
                                    })
                                }
                            }
                            "conversations.open" => json!({"ok": true, "channel": {"id": "D_DM"}}),
                            _ => json!({"ok": true}),
                        };
                        axum::Json(response)
                    }
                },
            ),
        );
        let slack_listener = TcpListener::bind("127.0.0.1:0").await?;
        let slack_addr = slack_listener.local_addr()?;
        let _slack_server = tokio::spawn(async move {
            let _ = axum::serve(slack_listener, slack_app).await;
        });

        let incident_id = Uuid::new_v4();
        let incident_status = Arc::new(Mutex::new("open".to_owned()));
        let signals_project = Arc::new(Mutex::new(String::new()));
        let inc_status_get = incident_status.clone();
        let inc_status_close = incident_status.clone();
        let sig_proj_get = signals_project.clone();
        let sig_proj_close = signals_project.clone();

        let base_sha = "1111111111111111111111111111111111111111".to_owned();
        let head_sha = "abcdef0123456789abcdef0123456789abcdef01".to_owned();
        let tree_sha = "2222222222222222222222222222222222222222".to_owned();
        let refs_base = base_sha.clone();
        let refs_head = head_sha.clone();
        let commits_base = base_sha.clone();
        let commits_head = head_sha.clone();
        let signals_app = Router::new()
            .route(
                "/org/core/api/refs/branches",
                axum::routing::get(move || {
                    let base = refs_base.clone();
                    let head = refs_head.clone();
                    async move {
                        axum::Json(json!({
                            "refs": [
                                {"name": "main", "sha": base},
                                {"name": "feat/flexpane", "sha": head}
                            ],
                            "more": false
                        }))
                    }
                }),
            )
            .route(
                "/org/core/api/commits",
                axum::routing::get(
                    move |axum::extract::Query(params): axum::extract::Query<
                        std::collections::HashMap<String, String>,
                    >| {
                        let base = commits_base.clone();
                        let head = commits_head.clone();
                        async move {
                            let r = params.get("ref").map(String::as_str).unwrap_or("");
                            if r == "refs/heads/main" {
                                axum::Json(json!({
                                    "sha": base,
                                    "commits": [{"sha": base, "parents": []}],
                                    "more": false
                                }))
                            } else {
                                axum::Json(json!({
                                    "sha": head,
                                    "commits": [
                                        {"sha": head, "parents": [base]},
                                        {"sha": base, "parents": []}
                                    ],
                                    "more": false
                                }))
                            }
                        }
                    },
                ),
            )
            .route(
                "/v1/incidents/{id}",
                axum::routing::get(
                    move |axum::extract::Path(id): axum::extract::Path<String>| {
                        let status = inc_status_get.clone();
                        let proj = sig_proj_get.clone();
                        async move {
                            let st = status.lock().unwrap().clone();
                            let p = proj.lock().unwrap().clone();
                            axum::Json(json!({
                                "id": id,
                                "tenant_id": "workspace",
                                "project_id": p,
                                "scope": "product",
                                "title": "API latency spike",
                                "status": if st == "closed" { "recovered" } else { &st },
                                "closed_at": (st == "closed").then_some("2026-12-15T00:05:00Z"),
                                "severity": "high",
                                "service": "api",
                                "environment": "production",
                                "opened_at": "2026-12-15T00:00:00Z"
                            }))
                        }
                    },
                ),
            )
            .route(
                "/v1/incidents/{id}/close",
                post(
                    move |axum::extract::Path(id): axum::extract::Path<String>| {
                        let status = inc_status_close.clone();
                        let proj = sig_proj_close.clone();
                        async move {
                            *status.lock().unwrap() = "closed".to_owned();
                            let p = proj.lock().unwrap().clone();
                            axum::Json(json!({
                                "id": id,
                                "tenant_id": "workspace",
                                "project_id": p,
                                "status": "closed"
                            }))
                        }
                    },
                ),
            );
        let signals_listener = TcpListener::bind("127.0.0.1:0").await?;
        let signals_addr = signals_listener.local_addr()?;
        let _signals_server = tokio::spawn(async move {
            let _ = axum::serve(signals_listener, signals_app).await;
        });

        let origin = "https://studio.example";
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_origin = std::env::var("STUDIO_CHAT_PUBLIC_ORIGIN").ok();
        let prev_signals = std::env::var("STUDIO_SIGNALS_URL").ok();
        let prev_harness = std::env::var("STUDIO_HARNESS_URL").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        let prev_tenant = std::env::var("STUDIO_SANDBOX_ACCESS_TENANT").ok();
        let prev_creds = std::env::var("STUDIO_BACKEND_CREDENTIALS_JSON").ok();
        let prev_merge_token = std::env::var("STUDIO_OUR_GIT_MERGE_TOKEN").ok();

        let result = studio_db::test_util::isolated(
            "slack_flexpane_actionable_changes_threads_incidents",
            |pool| {
                let calls = calls.clone();
                let signals_project = signals_project.clone();
                Box::pin(async move {
                    let state = unfurl_test_state(pool.clone(), origin).await;
                    let owner = Uuid::new_v4();
                    let reader = Uuid::new_v4();
                    let guest = Uuid::new_v4();
                    let other_owner = Uuid::new_v4();
                    for (uid, name) in [
                        (owner, "Owner"),
                        (reader, "Reader"),
                        (guest, "Guest"),
                        (other_owner, "OtherOwner"),
                    ] {
                        sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,$3)")
                            .bind(uid)
                            .bind(format!("{uid}@example.com"))
                            .bind(name)
                            .execute(&pool)
                            .await?;
                    }
                    let org = state.authz.bootstrap_org(owner).await?;
                    let other_org = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO organizations(id,name,slug) VALUES($1,'Other Org',$2)",
                    )
                    .bind(other_org)
                    .bind(format!("other-{other_org}"))
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)",
                    )
                    .bind(other_org)
                    .bind(other_owner)
                    .execute(&pool)
                    .await?;
                    for uid in [reader, guest] {
                        sqlx::query(
                            "INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)",
                        )
                        .bind(org)
                        .bind(uid)
                        .execute(&pool)
                        .await?;
                    }

                    let project = Uuid::new_v4();
                    let other_project = Uuid::new_v4();
                    *signals_project.lock().unwrap() = project.to_string();

                    unsafe {
                        std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{slack_addr}"));
                        std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", origin);
                        std::env::set_var("STUDIO_SIGNALS_URL", format!("http://{signals_addr}"));
                        std::env::set_var("STUDIO_HARNESS_URL", format!("http://{signals_addr}"));
                        std::env::set_var(
                            "STUDIO_HARNESS_SERVICE_SECRET",
                            "unfurl-test-secret-of-32-bytes!!",
                        );
                        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "unfurl-test");
                        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "test-merge-token");
                        std::env::set_var(
                            "STUDIO_BACKEND_CREDENTIALS_JSON",
                            json!({
                                studio_core::project_bindings::INSTANCE_SIGNALS: {
                                    "organizationId": org,
                                    "tenantId": "workspace",
                                    "signalsToken": "test-signals-token"
                                }
                            })
                            .to_string(),
                        );
                    }

                    for (pid, oid, name, creator) in [
                        (project, org, "Core", owner),
                        (other_project, other_org, "Other", other_owner),
                    ] {
                        sqlx::query(
                            "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)",
                        )
                        .bind(pid)
                        .bind(oid)
                        .bind(name)
                        .bind(format!("{name}-{pid}").to_lowercase())
                        .execute(&pool)
                        .await?;
                        sqlx::query(
                            "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                             VALUES($1,$2,$1,$2,'project','{}',$3)",
                        )
                        .bind(pid)
                        .bind(oid)
                        .bind(creator)
                        .execute(&pool)
                        .await?;
                    }

                    // Reader gets read-only role on project (no comment, no manage_access, no git_merge).
                    let read_only_role = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO authz_roles(id,org_id,name,actions) \
                         VALUES($1,$2,'ReadOnly',ARRAY['read','git_read'])",
                    )
                    .bind(read_only_role)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                         VALUES($1,$2,$3,'user',$4,$5,'allow','role')",
                    )
                    .bind(Uuid::new_v4())
                    .bind(org)
                    .bind(project)
                    .bind(reader)
                    .bind(read_only_role)
                    .execute(&pool)
                    .await?;

                    // Guest gets admin role on project so only slack_member_proven blocks mutations.
                    let admin_role = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO authz_roles(id,org_id,name,actions) \
                         VALUES($1,$2,'AdminRole',ARRAY['read','comment','manage_access','git_read','git_write','git_merge'])",
                    )
                    .bind(admin_role)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                         VALUES($1,$2,$3,'user',$4,$5,'allow','role')",
                    )
                    .bind(Uuid::new_v4())
                    .bind(org)
                    .bind(project)
                    .bind(guest)
                    .bind(admin_role)
                    .execute(&pool)
                    .await?;

                    let install_id = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                         VALUES($1,$2,'slack','T_ACT','U_BOT','ref-act',$3,$4)",
                    )
                    .bind(install_id)
                    .bind(org)
                    .bind(super::super::slack::MANIFEST_VERSION_WORK_OBJECTS)
                    .bind(project)
                    .execute(&pool)
                    .await?;

                    let owner_conn = Uuid::new_v4();
                    let guest_conn = Uuid::new_v4();
                    let reader_conn = Uuid::new_v4();
                    for (cid, actor, slack_user) in [
                        (owner_conn, owner, "U_OWNER"),
                        (guest_conn, guest, "U_GUEST"),
                        (reader_conn, reader, "U_READER"),
                    ] {
                        sqlx::query(
                            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) \
                             VALUES($1,$2,$3,$4,'slack','Slack',$5,now()+interval '1 day')",
                        )
                        .bind(cid)
                        .bind(actor)
                        .bind(org)
                        .bind(project)
                        .bind(format!("hash-{cid}"))
                        .execute(&pool)
                        .await?;
                        sqlx::query(
                            "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                             VALUES($1,$2,$3,$4,$5)",
                        )
                        .bind(Uuid::new_v4())
                        .bind(install_id)
                        .bind(slack_user)
                        .bind(actor)
                        .bind(cid)
                        .execute(&pool)
                        .await?;
                        // These members chose direct messages.
                        sqlx::query(
                            "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) \
                             VALUES($1,$2,'slack','balanced') ON CONFLICT DO NOTHING",
                        )
                        .bind(org)
                        .bind(actor)
                        .execute(&pool)
                        .await?;
                    }

                    let install = Install {
                        id: install_id,
                        provider: super::super::Provider::Slack,
                        app_user_id: "U_BOT".into(),
                        token: "xoxb-test".into(),
                        app_version: super::super::slack::MANIFEST_VERSION_WORK_OBJECTS,
                        managed: true,
                    };

                    let thread_id =
                        seed_thread(&pool, org, project, owner, "Actionable thread", "discovery")
                            .await?;
                    let other_thread = seed_thread(
                        &pool,
                        other_org,
                        other_project,
                        other_owner,
                        "Other org thread",
                        "discovery",
                    )
                    .await?;

                    // ── 1. Thread Flexpane permission gating ──────────────────────────
                    let owner_meta = flexpane_thread(&state, org, owner, origin, thread_id)
                        .await?
                        .expect("owner thread flexpane");
                    let owner_primary = owner_meta["entity_payload"]["actions"]["primary_actions"]
                        .as_array()
                        .unwrap();
                    assert_eq!(owner_primary.len(), 2);
                    assert_eq!(owner_primary[0]["text"], "Comment");
                    assert_eq!(
                        owner_primary[0]["action_id"],
                        super::super::slack::FLEXPANE_THREAD_COMMENT_ACTION_ID
                    );
                    assert!(
                        owner_primary[0].get("processing_state").is_none(),
                        "modal Comment action must omit processing_state"
                    );
                    assert_eq!(owner_primary[1]["text"], "Close thread");
                    assert_eq!(
                        owner_primary[1]["action_id"],
                        super::super::slack::FLEXPANE_THREAD_CLOSE_ACTION_ID
                    );
                    assert!(
                        owner_primary[1].get("processing_state").is_none(),
                        "Close opens a form, so it must omit processing_state"
                    );
                    assert_eq!(
                        owner_meta["entity_payload"]["actions"]["overflow_actions"][0]["text"],
                        "Open in Hamster"
                    );

                    let reader_meta = flexpane_thread(&state, org, reader, origin, thread_id)
                        .await?
                        .expect("reader thread flexpane");
                    let reader_primary = reader_meta["entity_payload"]["actions"]["primary_actions"]
                        .as_array()
                        .unwrap();
                    assert_eq!(reader_primary.len(), 1);
                    assert_eq!(reader_primary[0]["text"], "Open in Hamster");

                    // ── 2. Thread Reopen + fail-closed ACLs ───────────────────────────
                    // Cross-org thread fails closed.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_thread_lifecycle(
                            &state,
                            &install,
                            FlexpaneThreadLifecycleClick {
                                user: "U_OWNER".into(),
                                trigger_id: "TRIG_XORG".into(),
                                thread_id: other_thread,
                            },
                            "ev_th_xorg",
                        )
                        .await?
                    );
                    assert_eq!(
                        calls.lock().unwrap().last().unwrap().1["error"]["status"],
                        "custom_partial_view"
                    );

                    // Unlinked user fails closed and receives DM nudge.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_thread_lifecycle(
                            &state,
                            &install,
                            FlexpaneThreadLifecycleClick {
                                user: "U_UNLINKED".into(),
                                trigger_id: "TRIG_UNL".into(),
                                thread_id,
                            },
                            "ev_th_unl",
                        )
                        .await?
                    );
                    assert!(calls.lock().unwrap().iter().any(|(m, b)| {
                        m == "entity.presentDetails" && b["error"]["status"] == "custom_partial_view"
                    }));

                    // Restricted guest fails closed via slack_member_proven.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_thread_lifecycle(
                            &state,
                            &install,
                            FlexpaneThreadLifecycleClick {
                                user: "U_GUEST".into(),
                                trigger_id: "TRIG_GUEST".into(),
                                thread_id,
                            },
                            "ev_th_guest",
                        )
                        .await?
                    );
                    assert_eq!(
                        calls
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|(m, _)| m == "entity.presentDetails")
                            .unwrap()
                            .1["error"]["status"],
                        "custom_partial_view"
                    );

                    // The close form saved -> Flexpane refreshes in-place to Closed + Reopen thread.
                    calls.lock().unwrap().clear();
                    crate::workspace::execute_command(
                        &state,
                        owner,
                        thread_id,
                        crate::workspace::Command {
                            operation_id: "close-form".into(),
                            expected_version: None,
                            action: "close".into(),
                            payload: json!({"reason":"finished"}),
                        },
                    )
                    .await?;
                    let super::super::worker::FlexpaneGrant::Granted(owner_grant) =
                        super::super::worker::flexpane_grant_for_project(
                            &state, install.id, "U_OWNER", project,
                        )
                        .await?
                    else {
                        panic!("the owner is linked");
                    };
                    show_flexpane_thread(&state, &install, &owner_grant, "TRIG_CLOSE", thread_id)
                        .await;
                    {
                        let rec = calls.lock().unwrap();
                        let det = rec
                            .iter()
                            .find(|(m, _)| m == "entity.presentDetails")
                            .expect("presentDetails called");
                        assert_eq!(
                            det.1["metadata"]["entity_payload"]["fields"]["status"]["value"],
                            "Closed"
                        );
                        assert_eq!(
                            det.1["metadata"]["entity_payload"]["actions"]["primary_actions"][1]
                                ["text"],
                            "Reopen thread"
                        );
                    }

                    // Proven owner reopens thread -> Flexpane refreshes in-place back to open + Close thread.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_thread_lifecycle(
                            &state,
                            &install,
                            FlexpaneThreadLifecycleClick {
                                user: "U_OWNER".into(),
                                trigger_id: "TRIG_REOPEN".into(),
                                thread_id,
                            },
                            "ev_th_reopen",
                        )
                        .await?
                    );
                    {
                        let rec = calls.lock().unwrap();
                        let det = rec
                            .iter()
                            .find(|(m, _)| m == "entity.presentDetails")
                            .expect("presentDetails called");
                        assert_eq!(
                            det.1["metadata"]["entity_payload"]["actions"]["primary_actions"][1]
                                ["text"],
                            "Close thread"
                        );
                    }

                    // ── 3. Thread Comment modal submit (proven vs guest) ──────────────
                    for (slack_user, conn, ev_id, text, expect_proven) in [
                        (
                            "U_OWNER",
                            owner_conn,
                            "view:V_OWNER_COMMENT",
                            "Proven member comment",
                            true,
                        ),
                        (
                            "U_GUEST",
                            guest_conn,
                            "view:V_GUEST_COMMENT",
                            "Guest comment",
                            false,
                        ),
                    ] {
                        calls.lock().unwrap().clear();
                        let env = json!({
                            "kind": super::super::slack::views::DECIDE,
                            "form": {
                                "user": slack_user,
                                "connection": conn,
                                "request": {
                                    "ThreadComment": {
                                        "project": project,
                                        "thread": thread_id,
                                    }
                                }
                            },
                            "fields": { "text": text }
                        });
                        sqlx::query(
                            "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)",
                        )
                        .bind(install_id)
                        .bind(ev_id)
                        .bind(&env)
                        .execute(&pool)
                        .await?;
                        assert!(
                            super::super::slack::views::submit(&state, &install, ev_id, &env)
                                .await?
                        );
                        let (body, data): (String, Value) = sqlx::query_as(
                            "SELECT body, data FROM thread_activity WHERE thread_id=$1 AND kind='comment' ORDER BY created_at DESC LIMIT 1",
                        )
                        .bind(thread_id)
                        .fetch_one(&pool)
                        .await?;
                        assert_eq!(body, text);
                        assert_eq!(data["via"], "slack");
                        assert_eq!(data["chatProven"] == true, expect_proven);
                        assert!(
                            calls
                                .lock()
                                .unwrap()
                                .iter()
                                .any(|(m, _)| m == "chat.postMessage"),
                            "DM receipt must be sent"
                        );
                    }

                    // ── 4. Change Flexpane: permission gating, stale headSha, guest refusal, Reject ──
                    let repo_id = Uuid::new_v4();
                    let submission_id = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) \
                         VALUES($1,'act','our-git','token','act','organization',$2,'act','act','act','active',$3)",
                    )
                    .bind(repo_id)
                    .bind(org)
                    .bind(json!({"remote": format!("http://{signals_addr}/org/core.git")}))
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) \
                         VALUES($1,$2,'org/core','main',true)",
                    )
                    .bind(repo_id)
                    .bind(project)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,file_stats) \
                         VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,'feat/flexpane','{\"files\":[{\"path\":\"a.rs\",\"additions\":1,\"deletions\":0}]}'::jsonb)",
                    )
                    .bind(submission_id)
                    .bind(project)
                    .bind(thread_id)
                    .bind(repo_id)
                    .bind(&base_sha)
                    .bind(&head_sha)
                    .bind(&tree_sha)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO source_change_patches(repository_id,head_sha,base_sha,format,files,diff) \
                         VALUES($1,$2,$3,1,$4,'+pub fn ok() -> bool { true }\n')",
                    )
                    .bind(repo_id)
                    .bind(&head_sha)
                    .bind(&base_sha)
                    .bind(json!([{"path":"a.rs","status":"added","additions":1,"deletions":0}]))
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO source_change_landings(repository_id,head_sha,base_sha,merge_base_sha,landing,conflicts) \
                         VALUES($1,$2,$3,$3,'clean','[]'::jsonb)",
                    )
                    .bind(repo_id)
                    .bind(&head_sha)
                    .bind(&base_sha)
                    .execute(&pool)
                    .await?;

                    // Owner sees Approve and merge + Reject; read-only reader sees only Open in Hamster.
                    let owner_ch = flexpane_change(
                        &state,
                        org,
                        owner,
                        origin,
                        project,
                        submission_id,
                        None,
                    )
                    .await?
                    .expect("owner change flexpane");
                    let ch_primary = owner_ch["entity_payload"]["actions"]["primary_actions"]
                        .as_array()
                        .unwrap();
                    assert_eq!(ch_primary.len(), 2);
                    assert_eq!(ch_primary[0]["text"], "Approve and merge");
                    assert_eq!(ch_primary[0]["processing_state"]["enabled"], true);
                    assert_eq!(ch_primary[1]["text"], "Reject");
                    assert_eq!(ch_primary[1]["processing_state"]["enabled"], true);
                    assert_eq!(
                        owner_ch["entity_payload"]["actions"]["overflow_actions"][0]["text"],
                        "Open in Hamster"
                    );

                    let reader_ch = flexpane_change(
                        &state,
                        org,
                        reader,
                        origin,
                        project,
                        submission_id,
                        None,
                    )
                    .await?
                    .expect("reader change flexpane");
                    assert_eq!(
                        reader_ch["entity_payload"]["actions"]["primary_actions"][0]["text"],
                        "Open in Hamster"
                    );

                    // Cross-org change fails closed.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_change(
                            &state,
                            &install,
                            FlexpaneChangeClick {
                                action: "reject".into(),
                                user: "U_OWNER".into(),
                                trigger_id: "TRIG_CH_XORG".into(),
                                project_id: other_project,
                                submission_id,
                                head_sha: head_sha.clone(),
                            },
                            "ev_ch_xorg",
                        )
                        .await?
                    );
                    assert_eq!(
                        calls.lock().unwrap().last().unwrap().1["error"]["status"],
                        "custom_partial_view"
                    );

                    // Guest fails closed via slack_member_proven.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_change(
                            &state,
                            &install,
                            FlexpaneChangeClick {
                                action: "reject".into(),
                                user: "U_GUEST".into(),
                                trigger_id: "TRIG_CH_GUEST".into(),
                                project_id: project,
                                submission_id,
                                head_sha: head_sha.clone(),
                            },
                            "ev_ch_guest",
                        )
                        .await?
                    );
                    assert_eq!(
                        calls
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|(m, _)| m == "entity.presentDetails")
                            .unwrap()
                            .1["error"]["status"],
                        "custom_partial_view"
                    );

                    // Stale headSha on approve refreshes Flexpane with a Note instead of mutating.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_change(
                            &state,
                            &install,
                            FlexpaneChangeClick {
                                action: "approve".into(),
                                user: "U_OWNER".into(),
                                trigger_id: "TRIG_CH_STALE".into(),
                                project_id: project,
                                submission_id,
                                head_sha: "0000000000000000000000000000000000000000".into(),
                            },
                            "ev_ch_stale",
                        )
                        .await?
                    );
                    {
                        let rec = calls.lock().unwrap();
                        let det = rec
                            .iter()
                            .find(|(m, _)| m == "entity.presentDetails")
                            .expect("presentDetails called on stale headSha");
                        let custom = det.1["metadata"]["entity_payload"]["custom_fields"]
                            .as_array()
                            .unwrap();
                        assert!(
                            custom.iter().any(|f| f["key"] == "note"),
                            "stale headSha refresh must include Note field"
                        );
                    }

                    // Proven owner rejects change -> Flexpane refreshes in-place to Closed.
                    calls.lock().unwrap().clear();
                    assert!(
                        handle_flexpane_change(
                            &state,
                            &install,
                            FlexpaneChangeClick {
                                action: "reject".into(),
                                user: "U_OWNER".into(),
                                trigger_id: "TRIG_CH_REJ".into(),
                                project_id: project,
                                submission_id,
                                head_sha: head_sha.clone(),
                            },
                            "ev_ch_rej",
                        )
                        .await?
                    );
                    {
                        let rec = calls.lock().unwrap();
                        let det = rec
                            .iter()
                            .find(|(m, _)| m == "entity.presentDetails")
                            .expect("presentDetails called after reject");
                        assert_eq!(
                            det.1["metadata"]["entity_payload"]["fields"]["status"]["value"],
                            "Closed"
                        );
                        assert_eq!(
                            det.1["metadata"]["entity_payload"]["actions"]["primary_actions"][0]
                                ["text"],
                            "Open in Hamster"
                        );
                    }

                    // ── 5. Incident Flexpane permission gating & modal Close ──────────
                    let _ =
                        crate::telemetry::read_incident(&state, owner, org, project, incident_id)
                            .await?;
                    let owner_inc =
                        flexpane_incident(&state, org, owner, origin, project, incident_id)
                            .await?
                            .expect("owner incident flexpane");
                    assert_eq!(
                        owner_inc["entity_payload"]["attributes"]["title"]["text"],
                        "API latency spike"
                    );
                    let dialog = super::super::slack::views::load_incident_close_fixture(
                        &state,
                        &install,
                        "U_OWNER",
                        &json!({
                            "team": {"id": "T_ACT"},
                            "actions": [{"value": format!("{project}:{incident_id}")}]
                        }),
                    ).await?;
                    assert_eq!(dialog["blocks"][0]["text"]["text"], "Incident · API latency spike");
                    let inc_primary = owner_inc["entity_payload"]["actions"]["primary_actions"]
                        .as_array()
                        .unwrap();
                    assert_eq!(inc_primary.len(), 1);
                    assert_eq!(inc_primary[0]["text"], "Close incident");
                    assert_eq!(
                        inc_primary[0]["action_id"],
                        super::super::slack::FLEXPANE_INCIDENT_CLOSE_ACTION_ID
                    );
                    assert!(
                        inc_primary[0].get("processing_state").is_none(),
                        "modal Close incident action must omit processing_state"
                    );

                    let reader_inc =
                        flexpane_incident(&state, org, reader, origin, project, incident_id)
                            .await?
                            .expect("reader incident flexpane");
                    assert_eq!(
                        reader_inc["entity_payload"]["actions"]["primary_actions"][0]["text"],
                        "Open in Hamster"
                    );

                    // Guest fails closed on CloseIncident modal submission.
                    calls.lock().unwrap().clear();
                    let guest_inc_env = json!({
                        "kind": super::super::slack::views::DECIDE,
                        "form": {
                            "user": "U_GUEST",
                            "connection": guest_conn,
                            "request": {
                                "CloseIncident": {
                                    "project": project,
                                    "incident": incident_id,
                                }
                            }
                        },
                        "fields": { "reason": "Trying as guest" }
                    });
                    sqlx::query(
                        "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)",
                    )
                    .bind(install_id)
                    .bind("view:V_GUEST_INC")
                    .bind(&guest_inc_env)
                    .execute(&pool)
                    .await?;
                    assert!(
                        super::super::slack::views::submit(
                            &state,
                            &install,
                            "view:V_GUEST_INC",
                            &guest_inc_env,
                        )
                        .await?
                    );
                    assert_eq!(
                        *incident_status.lock().unwrap(),
                        "open",
                        "guest must not close incident"
                    );

                    // Proven manage_access owner closes incident -> Signals closes, DM sent, Flexpane shows Closed.
                    calls.lock().unwrap().clear();
                    let owner_inc_env = json!({
                        "kind": super::super::slack::views::DECIDE,
                        "form": {
                            "user": "U_OWNER",
                            "connection": owner_conn,
                            "request": {
                                "CloseIncident": {
                                    "project": project,
                                    "incident": incident_id,
                                }
                            }
                        },
                        "fields": { "reason": "Rolled back faulty release." }
                    });
                    sqlx::query(
                        "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)",
                    )
                    .bind(install_id)
                    .bind("view:V_OWNER_INC")
                    .bind(&owner_inc_env)
                    .execute(&pool)
                    .await?;
                    assert!(
                        super::super::slack::views::submit(
                            &state,
                            &install,
                            "view:V_OWNER_INC",
                            &owner_inc_env,
                        )
                        .await?
                    );
                    assert_eq!(*incident_status.lock().unwrap(), "closed");
                    assert!(
                        calls
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|(m, _)| m == "chat.postMessage"),
                        "DM receipt must be sent after incident close"
                    );

                    let closed_inc =
                        flexpane_incident(&state, org, owner, origin, project, incident_id)
                            .await?
                            .expect("closed incident flexpane");
                    assert_eq!(
                        closed_inc["entity_payload"]["fields"]["status"]["value"],
                        "Closed"
                    );
                    assert_eq!(
                        closed_inc["entity_payload"]["actions"]["primary_actions"][0]["text"],
                        "Open in Hamster"
                    );

                    Ok(())
                })
            },
        )
        .await;

        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
            match prev_origin {
                Some(v) => std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", v),
                None => std::env::remove_var("STUDIO_CHAT_PUBLIC_ORIGIN"),
            }
            match prev_signals {
                Some(v) => std::env::set_var("STUDIO_SIGNALS_URL", v),
                None => std::env::remove_var("STUDIO_SIGNALS_URL"),
            }
            match prev_harness {
                Some(v) => std::env::set_var("STUDIO_HARNESS_URL", v),
                None => std::env::remove_var("STUDIO_HARNESS_URL"),
            }
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
            match prev_tenant {
                Some(v) => std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", v),
                None => std::env::remove_var("STUDIO_SANDBOX_ACCESS_TENANT"),
            }
            match prev_creds {
                Some(v) => std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", v),
                None => std::env::remove_var("STUDIO_BACKEND_CREDENTIALS_JSON"),
            }
            match prev_merge_token {
                Some(v) => std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", v),
                None => std::env::remove_var("STUDIO_OUR_GIT_MERGE_TOKEN"),
            }
        }
        result
    }
}
