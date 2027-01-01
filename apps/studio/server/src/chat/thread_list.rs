//! The private Slack channel an install uses as its thread list.

mod backfill;
pub(crate) mod pictures;

use super::setup;
use crate::{
    AppState,
    error::{AppError, AppResult},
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
use std::collections::{HashMap, HashSet};
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// Per-sweep cache for Slack channel metadata (`conversations.info`) and membership
/// (`conversations.members`), preventing multi-project sweeps from fanning out Slack API calls.
#[derive(Default)]
pub(crate) struct SweepCache {
    channel_stops: HashMap<(Uuid, String), Option<ChannelStop>>,
    channel_members: HashMap<(Uuid, String), Option<Vec<String>>>,
    /// How long a card write waits for another Studio's card lock. `None` (the MCP Events
    /// sweep) does not wait: the sweep is one sequential pass for every org, so a held lock
    /// fails that thread's event now and the next pass tries it again.
    card_lock_wait: Option<std::time::Duration>,
    /// `(install, thread)` card locks another Studio held during this pass. That thread's
    /// later events in the pass fail at once, so they are not posted ahead of the first one.
    card_locks_busy: HashSet<(Uuid, Uuid)>,
    /// Installs where a picture used all its upload tries during this pass. The pass also sends
    /// every other notification, so the install's later pictures go out as links at once and
    /// [`pictures::repair`] adds them.
    uploads_failing: HashSet<Uuid>,
}

impl SweepCache {
    async fn channel_stopped(
        &mut self,
        install: &super::Install,
        channel: &str,
    ) -> AppResult<Option<ChannelStop>> {
        let key = (install.id, channel.to_owned());
        if let Some(cached) = self.channel_stops.get(&key) {
            return Ok(cached.clone());
        }
        let result = channel_stopped(&install.token, channel).await?;
        self.channel_stops.insert(key, result.clone());
        Ok(result)
    }

    #[allow(dead_code)]
    pub(crate) async fn private_members(
        &mut self,
        install: &super::Install,
        channel: &str,
        max: usize,
    ) -> AppResult<Option<Vec<String>>> {
        let key = (install.id, channel.to_owned());
        if let Some(cached) = self.channel_members.get(&key) {
            return Ok(cached.clone());
        }
        let result = install
            .provider
            .private_members(install, channel, max)
            .await?;
        self.channel_members.insert(key, result.clone());
        Ok(result)
    }
}

pub(crate) async fn channel(pool: &PgPool, install: Uuid) -> AppResult<Option<String>> {
    let stored: Option<Option<String>> = sqlx::query_scalar(
        "SELECT thread_list_channel FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install)
    .fetch_optional(pool)
    .await?;
    Ok(stored.flatten())
}

#[cfg(test)]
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
    clear_all_stop_notices(pool, install).await?;
    Ok(())
}

/// Configured per-project overrides for an install: `(project_id, Some(channel_id))` routes to a
/// specific private channel, `(project_id, None)` explicitly turns sync off for that project, and
/// absence of a row inherits `chat_installs.thread_list_channel`.
pub(crate) async fn project_channel_overrides(
    pool: &PgPool,
    install: Uuid,
) -> AppResult<Vec<(Uuid, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT pc.project_id, pc.channel_id \
         FROM slack_thread_list_project_channels pc \
         JOIN projects p ON p.id = pc.project_id AND p.archived_at IS NULL \
         WHERE pc.install_id=$1 \
         ORDER BY p.name, p.id",
    )
    .bind(install)
    .fetch_all(pool)
    .await?)
}

/// Resolves the effective Slack thread-list channel for one project on `install`.
/// Returns `None` when the project is missing/archived, explicitly overridden to Off (`NULL`),
/// or inherits a `None` default channel.
pub(crate) async fn resolve_channel_for_project(
    pool: &PgPool,
    install: Uuid,
    default_channel: Option<&str>,
    project_id: Option<Uuid>,
) -> AppResult<Option<String>> {
    if let Some(project_id) = project_id {
        let row: Option<(bool, bool, Option<String>)> = sqlx::query_as(
            "SELECT p.archived_at IS NOT NULL, pc.project_id IS NOT NULL, pc.channel_id \
             FROM projects p \
             LEFT JOIN slack_thread_list_project_channels pc \
               ON pc.install_id=$1 AND pc.project_id=p.id \
             WHERE p.id=$2",
        )
        .bind(install)
        .bind(project_id)
        .fetch_optional(pool)
        .await?;
        return match row {
            None | Some((true, _, _)) => Ok(None),
            Some((false, true, overridden)) => Ok(overridden),
            Some((false, false, _)) => Ok(default_channel.map(str::to_owned)),
        };
    }
    Ok(default_channel.map(str::to_owned))
}

/// Whether `install` has at least one active thread-list channel (default or per-project override).
pub(crate) async fn has_any_list_channel(pool: &PgPool, install: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM chat_installs i \
             WHERE i.id=$1 AND i.revoked_at IS NULL \
               AND (i.thread_list_channel IS NOT NULL \
                    OR EXISTS(SELECT 1 FROM slack_thread_list_project_channels pc \
                              JOIN projects p ON p.id=pc.project_id AND p.archived_at IS NULL \
                              WHERE pc.install_id=i.id AND pc.channel_id IS NOT NULL)) \
         )",
    )
    .bind(install)
    .fetch_one(pool)
    .await?)
}

pub(crate) async fn is_list_channel(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM chat_installs i \
             WHERE i.id=$1 AND i.revoked_at IS NULL \
               AND (i.thread_list_channel=$2 \
                    OR EXISTS(SELECT 1 FROM slack_thread_list_project_channels pc \
                              JOIN projects p ON p.id=pc.project_id AND p.archived_at IS NULL \
                              WHERE pc.install_id=i.id AND pc.channel_id=$2)) \
         )",
    )
    .bind(install)
    .bind(conversation)
    .fetch_one(pool)
    .await?)
}

/// Whether `conversation` is currently the active thread-list channel for `thread_id`'s project.
pub(crate) async fn is_list_channel_for_thread(
    pool: &PgPool,
    install: Uuid,
    thread_id: Uuid,
    conversation: &str,
) -> AppResult<bool> {
    let default_channel = channel(pool, install).await?;
    let project_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT r.project_id FROM resources r \
         JOIN chat_installs i ON i.id=$2 AND i.org_id=r.org_id \
         WHERE r.id=$1",
    )
    .bind(thread_id)
    .bind(install)
    .fetch_optional(pool)
    .await?
    .flatten();
    let effective =
        resolve_channel_for_project(pool, install, default_channel.as_deref(), project_id).await?;
    Ok(effective.as_deref() == Some(conversation))
}

/// The active consecutive image-only reply under a thread-list parent, edited in place via
/// `chat.update` when the same person uploads follow-up images with no intervening reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MediaGroup {
    pub ts: String,
    pub actor: String,
    pub images: Vec<super::media::Image>,
}

pub(crate) struct Parent {
    pub channel_id: String,
    pub parent_ts: String,
    pub parent_body_hash: String,
    pub last_media_group: Option<MediaGroup>,
}

pub(crate) async fn row(pool: &PgPool, install: Uuid, resource: Uuid) -> AppResult<Option<Parent>> {
    let Some(record) = sqlx::query(
        "SELECT channel_id, parent_ts, parent_body_hash, \
                last_media_ts, last_media_actor, last_media_images \
         FROM slack_thread_list_rows \
         WHERE install_id=$1 AND resource_id=$2",
    )
    .bind(install)
    .bind(resource)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let last_media_ts: Option<String> = record.get("last_media_ts");
    let last_media_actor: Option<String> = record.get("last_media_actor");
    let last_media_images: Option<Value> = record.get("last_media_images");
    let last_media_group = match (last_media_ts, last_media_actor, last_media_images) {
        (Some(ts), Some(actor), Some(raw)) => {
            serde_json::from_value::<Vec<super::media::Image>>(raw)
                .ok()
                .filter(|images| !images.is_empty())
                .map(|images| MediaGroup { ts, actor, images })
        }
        _ => None,
    };
    Ok(Some(Parent {
        channel_id: record.get("channel_id"),
        parent_ts: record.get("parent_ts"),
        parent_body_hash: record.get("parent_body_hash"),
        last_media_group,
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
           last_media_ts=CASE WHEN slack_thread_list_rows.channel_id IS DISTINCT FROM EXCLUDED.channel_id \
             OR slack_thread_list_rows.parent_ts IS DISTINCT FROM EXCLUDED.parent_ts \
             THEN NULL ELSE slack_thread_list_rows.last_media_ts END, \
           last_media_actor=CASE WHEN slack_thread_list_rows.channel_id IS DISTINCT FROM EXCLUDED.channel_id \
             OR slack_thread_list_rows.parent_ts IS DISTINCT FROM EXCLUDED.parent_ts \
             THEN NULL ELSE slack_thread_list_rows.last_media_actor END, \
           last_media_images=CASE WHEN slack_thread_list_rows.channel_id IS DISTINCT FROM EXCLUDED.channel_id \
             OR slack_thread_list_rows.parent_ts IS DISTINCT FROM EXCLUDED.parent_ts \
             THEN NULL ELSE slack_thread_list_rows.last_media_images END, \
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

pub(crate) async fn set_last_media_group(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    ts: &str,
    actor: &str,
    images: &[super::media::Image],
) -> AppResult<()> {
    let ts: String = ts.chars().take(64).collect();
    let actor: String = actor.chars().take(256).collect();
    if ts.is_empty() || actor.is_empty() || images.is_empty() {
        return clear_last_media_group(pool, install, resource).await;
    }
    let images = serde_json::to_value(images).unwrap_or_else(|_| json!([]));
    sqlx::query(
        "UPDATE slack_thread_list_rows \
         SET last_media_ts=$3, last_media_actor=$4, last_media_images=$5, updated_at=now() \
         WHERE install_id=$1 AND resource_id=$2",
    )
    .bind(install)
    .bind(resource)
    .bind(ts)
    .bind(actor)
    .bind(images)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn clear_last_media_group(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_thread_list_rows \
         SET last_media_ts=NULL, last_media_actor=NULL, last_media_images=NULL, updated_at=now() \
         WHERE install_id=$1 AND resource_id=$2 \
           AND (last_media_ts IS NOT NULL OR last_media_actor IS NOT NULL OR last_media_images IS NOT NULL)",
    )
    .bind(install)
    .bind(resource)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records a natively uploaded Slack file (`files.completeUploadExternal`) so detaching or
/// deleting the media item in Hamster can call `files.delete`.
pub(crate) async fn record_mirrored_file(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    media_id: Uuid,
    channel_id: &str,
    slack_file_id: &str,
) -> AppResult<()> {
    let channel_id: String = channel_id.chars().take(256).collect();
    let slack_file_id: String = slack_file_id.chars().take(64).collect();
    if channel_id.is_empty() || slack_file_id.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO slack_thread_list_media(\
             install_id, resource_id, media_id, channel_id, slack_file_id, media_only\
         ) VALUES($1, $2, $3, $4, $5, true) \
         ON CONFLICT (install_id, resource_id, media_id, slack_file_id) \
         WHERE slack_file_id IS NOT NULL \
         DO UPDATE SET channel_id=EXCLUDED.channel_id, updated_at=now()",
    )
    .bind(install)
    .bind(resource)
    .bind(media_id)
    .bind(channel_id)
    .bind(slack_file_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Test seed: a video's link-only Slack message as earlier releases recorded it.
#[cfg(test)]
pub(crate) async fn record_mirrored_fallback_video(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    media_id: Uuid,
    channel_id: &str,
    message_ts: &str,
    media_only: bool,
) -> AppResult<()> {
    let channel_id: String = channel_id.chars().take(256).collect();
    let message_ts: String = message_ts.chars().take(64).collect();
    if channel_id.is_empty() || message_ts.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO slack_thread_list_media(\
             install_id, resource_id, media_id, channel_id, message_ts, media_only\
         ) VALUES($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (install_id, resource_id, media_id, channel_id, message_ts) \
         WHERE message_ts IS NOT NULL AND slack_file_id IS NULL \
         DO UPDATE SET media_only=EXCLUDED.media_only, updated_at=now()",
    )
    .bind(install)
    .bind(resource)
    .bind(media_id)
    .bind(channel_id)
    .bind(message_ts)
    .bind(media_only)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records every mirrored image in a Slack thread reply (either a grouped image-only reply or
/// a comment/activity reply with attached image blocks) so detaching an image in Hamster can
/// `chat.delete` a now-empty media-only reply or `chat.update` the message to strip the image.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_mirrored_images(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    channel_id: &str,
    message_ts: &str,
    media_only: bool,
    message_text: Option<&str>,
    actor_name: Option<&str>,
    images: &[super::media::Image],
) -> AppResult<()> {
    let channel_id: String = channel_id.chars().take(256).collect();
    let message_ts: String = message_ts.chars().take(64).collect();
    if channel_id.is_empty() || message_ts.is_empty() || images.is_empty() {
        return Ok(());
    }
    let actor_name: Option<String> = actor_name
        .map(|name| name.chars().take(256).collect::<String>())
        .filter(|name| !name.is_empty());
    let images_json = serde_json::to_value(images).unwrap_or_else(|_| json!([]));
    let mut media_ids: Vec<Uuid> = Vec::new();
    for image in images {
        if let Some(id) = image.media_id
            && !media_ids.contains(&id)
        {
            media_ids.push(id);
        }
    }
    for media_id in media_ids {
        sqlx::query(
            "INSERT INTO slack_thread_list_media(\
                 install_id, resource_id, media_id, channel_id, message_ts, \
                 media_only, message_text, actor_name, images\
             ) VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (install_id, resource_id, media_id, channel_id, message_ts) \
             WHERE message_ts IS NOT NULL AND slack_file_id IS NULL \
             DO UPDATE SET \
                 media_only=EXCLUDED.media_only, \
                 message_text=EXCLUDED.message_text, \
                 actor_name=EXCLUDED.actor_name, \
                 images=EXCLUDED.images, \
                 updated_at=now()",
        )
        .bind(install)
        .bind(resource)
        .bind(media_id)
        .bind(&channel_id)
        .bind(&message_ts)
        .bind(media_only)
        .bind(message_text)
        .bind(actor_name.as_deref())
        .bind(&images_json)
        .execute(pool)
        .await?;
    }
    // Keep sibling rows sharing the same grouped message in sync with the latest image list.
    sqlx::query(
        "UPDATE slack_thread_list_media \
         SET images=$4, actor_name=COALESCE($5, actor_name), updated_at=now() \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL",
    )
    .bind(install)
    .bind(&channel_id)
    .bind(&message_ts)
    .bind(&images_json)
    .bind(actor_name.as_deref())
    .execute(pool)
    .await?;
    Ok(())
}

/// Spawns a non-blocking, best-effort background task to remove or update any Slack 2-way sync
/// copies of `media_id` mirrored under `thread_id`. Never fails or blocks the caller.
pub(crate) fn spawn_media_cleanup(state: &AppState, thread_id: Uuid, media_id: Uuid) {
    let state = state.clone();
    tokio::spawn(async move {
        cleanup_mirrored_media(&state, thread_id, media_id).await;
    });
}

type MessageLockKey = (Uuid, String, String);

/// Per-`(install_id, channel_id, message_ts)` async lock to serialize concurrent sibling-image
/// cleanups against the same Slack message so two detaches never clobber each other's `chat.update`
/// or miss the final `chat.delete`.
fn message_cleanup_locks() -> &'static std::sync::Mutex<
    std::collections::HashMap<MessageLockKey, std::sync::Arc<tokio::sync::Mutex<()>>>,
> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<MessageLockKey, std::sync::Arc<tokio::sync::Mutex<()>>>,
        >,
    > = std::sync::OnceLock::new();
    LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn acquire_message_lock(key: &MessageLockKey) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut map = message_cleanup_locks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(key.clone())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn release_message_lock(key: &MessageLockKey, lock: std::sync::Arc<tokio::sync::Mutex<()>>) {
    let mut map = message_cleanup_locks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Strong count 2 means only the map entry and our local `lock` hold references.
    if std::sync::Arc::strong_count(&lock) == 2 {
        map.remove(key);
    }
}

/// Serializes parent-card creation and updates for one `(install_id, thread_id)` across every
/// Studio that shares the database (replicas, and the old and new pod in a rolling deploy), so
/// `show_in_list_with_cache` (live sweep and backfill) and `ensure_sync_link` never post
/// duplicate parent cards in the two-way sync channel. Callers read the row only after they
/// hold it.
///
/// A session advisory lock on a connection of its own ([`crate::db_lock::Exclusive`]), not a
/// transaction lock on the pool: the work under it calls Slack, which can take a minute on 429
/// retries, and must not keep one of the pool's few connections or an open transaction that
/// long. Dropping the guard (normal exit, `?` error, panic, cancellation) closes the connection
/// and so ends the lock; a Studio that dies while it holds one loses its session the same way.
///
/// With `wait`, it waits that long and then fails; without, it returns `None` at once when
/// another Studio holds the lock.
async fn lock_parent_write(
    state: &AppState,
    install: Uuid,
    thread: Uuid,
    wait: Option<std::time::Duration>,
) -> AppResult<Option<crate::db_lock::Exclusive>> {
    let key = format!("studio.thread-list-parent:{install}:{thread}");
    match wait {
        Some(wait) => crate::db_lock::Exclusive::take(&state.pool, &key, wait)
            .await
            .map(Some),
        None => crate::db_lock::Exclusive::try_take(&state.pool, &key).await,
    }
}

/// How long a sync link or a backfill card waits for another Studio's card lock. One Slack
/// call with 429 retries can take longer; the wait then fails and the caller tries later.
pub(super) const CARD_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

fn card_lock_busy() -> AppError {
    AppError::Unavailable(
        "Another Studio is writing this thread's Slack card. The next pass tries again.".into(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyncThreadLink {
    pub(crate) channel_id: String,
    pub(crate) parent_ts: String,
    pub(crate) permalink: String,
    pub(crate) studio_url: String,
}

pub(crate) fn slack_permalink(channel_id: &str, ts: &str) -> String {
    format!(
        "https://slack.com/archives/{channel_id}/p{}",
        ts.replace('.', "")
    )
}

/// Ensures a 2-way synced Slack parent thread exists in the project's configured list channel
/// and returns its Slack permalink + Studio URL so kickoff surfaces can link directly to it.
///
/// Returns `Ok(None)` when:
/// - `source_external` is true (Slack Connect / shared channel — never leak internal sync channels),
/// - the install or thread is missing or belongs to another org,
/// - no list channel is configured for the thread's project,
/// - `source_channel` is already the list channel, or the thread's canonical Slack origin is already
///   a top-level thread in that list channel,
/// - the thread phase does not open a parent card yet, or the list channel is stopped/unhealthy.
pub(crate) async fn ensure_sync_link(
    state: &AppState,
    install: &super::Install,
    thread_id: Uuid,
    source_channel: Option<&str>,
    source_external: bool,
) -> AppResult<Option<SyncThreadLink>> {
    if source_external {
        return Ok(None);
    }
    let Some((install_org_id, default_channel)): Option<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT org_id, thread_list_channel FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install.id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(None);
    };
    let Some(snapshot) = load_thread_snapshot(&state.pool, thread_id).await? else {
        return Ok(None);
    };
    if snapshot.org_id != install_org_id {
        return Ok(None);
    }
    let Some(list_channel) = resolve_channel_for_project(
        &state.pool,
        install.id,
        default_channel.as_deref(),
        Some(snapshot.project_id),
    )
    .await?
    else {
        return Ok(None);
    };
    if source_channel == Some(list_channel.as_str()) {
        return Ok(None);
    }
    if origin_in_list_channel(&state.pool, install.id, thread_id, &list_channel)
        .await?
        .is_some()
    {
        return Ok(None);
    }
    let studio_url = thread_url_for_origin(&super::public_origin(state), thread_id);
    // A card already in the channel needs no lock: only a post is guarded.
    let unlocked = row(&state.pool, install.id, thread_id).await?;
    let guard = if unlocked
        .as_ref()
        .is_some_and(|stored| stored.channel_id == list_channel)
    {
        None
    } else {
        lock_parent_write(state, install.id, thread_id, Some(CARD_LOCK_WAIT)).await?
    };
    let existing = if guard.is_some() {
        row(&state.pool, install.id, thread_id).await?
    } else {
        unlocked
    };
    if let Some(parent) = existing
        .as_ref()
        .filter(|stored| stored.channel_id == list_channel)
    {
        Ok(Some(SyncThreadLink {
            permalink: slack_permalink(&parent.channel_id, &parent.parent_ts),
            channel_id: parent.channel_id.clone(),
            parent_ts: parent.parent_ts.clone(),
            studio_url,
        }))
    } else if !opens_parent(&snapshot.effective_phase, existing.is_some())
        || channel_stopped(&install.token, &list_channel)
            .await?
            .is_some()
    {
        Ok(None)
    } else {
        let card = channel_parent_card(
            &snapshot.title,
            &snapshot.effective_phase,
            &studio_url,
            &snapshot.meta,
        );
        let hash = card.render_hash();
        let parent_ts =
            fresh_parent(state, install, &list_channel, thread_id, &card, &hash).await?;
        Ok(Some(SyncThreadLink {
            permalink: slack_permalink(&list_channel, &parent_ts),
            channel_id: list_channel,
            parent_ts,
            studio_url,
        }))
    }
}

struct MirroredMediaRow {
    id: Uuid,
    install_id: Uuid,
    channel_id: String,
    message_ts: Option<String>,
    slack_file_id: Option<String>,
    media_only: bool,
    message_text: Option<String>,
    actor_name: Option<String>,
    images: Option<Value>,
}

/// Cleans up all Slack 2-way sync copies of `media_id` mirrored under `thread_id`.
/// Fail-safe and best-effort: logs cleanly on Slack/DB failures without propagating errors.
pub(crate) async fn cleanup_mirrored_media(state: &AppState, thread_id: Uuid, media_id: Uuid) {
    pictures::adopt_records(&state.pool).await;
    let rows = match sqlx::query(
        "SELECT id, install_id, channel_id, message_ts, slack_file_id, \
                media_only, message_text, actor_name, images \
         FROM slack_thread_list_media \
         WHERE media_id=$1 AND resource_id=$2 \
         ORDER BY created_at ASC",
    )
    .bind(media_id)
    .bind(thread_id)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, %thread_id, %media_id, "failed to load mirrored Slack media for cleanup");
            return;
        }
    };
    if rows.is_empty() {
        let _ = forget_list_media_event_keys(&state.pool, thread_id, media_id).await;
        return;
    }

    let entries: Vec<MirroredMediaRow> = rows
        .into_iter()
        .map(|r| MirroredMediaRow {
            id: r.get("id"),
            install_id: r.get("install_id"),
            channel_id: r.get("channel_id"),
            message_ts: r.get("message_ts"),
            slack_file_id: r.get("slack_file_id"),
            media_only: r.get("media_only"),
            message_text: r.get("message_text"),
            actor_name: r.get("actor_name"),
            images: r.get("images"),
        })
        .collect();

    let public_origin = super::public_origin(state);
    for entry in entries {
        let install = match super::install(state, entry.install_id).await {
            Ok(Some(install)) => install,
            Ok(None) => {
                let _ = delete_mirrored_media_row(&state.pool, entry.id).await;
                continue;
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    install = %entry.install_id,
                    %thread_id,
                    %media_id,
                    "failed to load Slack install for mirrored media cleanup"
                );
                continue;
            }
        };

        // 1. Uploaded Slack file (video): call `files.delete`.
        if let Some(file_id) = entry.slack_file_id.as_deref() {
            match super::slack::api::delete_file(&install.token, file_id).await {
                Ok(outcome) => {
                    tracing::debug!(
                        ?outcome,
                        file_id,
                        %thread_id,
                        %media_id,
                        "cleaned up mirrored Slack file"
                    );
                    if let Some(ts) = entry.message_ts.as_deref()
                        && entry.media_only
                        && let Err(error) =
                            super::slack::api::delete_message(&install.token, &entry.channel_id, ts)
                                .await
                    {
                        tracing::warn!(
                            %error,
                            ts,
                            %thread_id,
                            %media_id,
                            "failed to delete mirrored Slack file message"
                        );
                    }
                    let _ = delete_mirrored_media_row(&state.pool, entry.id).await;
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        file_id,
                        %thread_id,
                        %media_id,
                        "failed to delete mirrored Slack file; continuing best-effort"
                    );
                }
            }
            continue;
        }

        // 2. Slack message with mirrored media (grouped image-only reply, fallback link-only
        //    reply, or comment with attached image blocks). Serialize per message so concurrent
        //    sibling detaches never race on `images` or miss the final `chat.delete`.
        let Some(ts) = entry.message_ts.as_deref() else {
            let _ = delete_mirrored_media_row(&state.pool, entry.id).await;
            continue;
        };
        let lock_key = (install.id, entry.channel_id.clone(), ts.to_owned());
        let msg_lock = acquire_message_lock(&lock_key);
        {
            let _guard = msg_lock.lock().await;
            cleanup_mirrored_message_entry(
                state,
                &install,
                &public_origin,
                thread_id,
                media_id,
                &entry,
                ts,
            )
            .await;
        }
        release_message_lock(&lock_key, msg_lock);
    }
    let _ = forget_list_media_event_keys(&state.pool, thread_id, media_id).await;
}

async fn cleanup_mirrored_message_entry(
    state: &AppState,
    install: &super::Install,
    public_origin: &str,
    thread_id: Uuid,
    media_id: Uuid,
    entry: &MirroredMediaRow,
    ts: &str,
) {
    // Re-read the latest `images` list under the per-message lock in case a sibling image in
    // the same message was already removed.
    let latest_images: Option<Value> =
        match sqlx::query_scalar("SELECT images FROM slack_thread_list_media WHERE id=$1")
            .bind(entry.id)
            .fetch_optional(&state.pool)
            .await
        {
            Ok(Some(raw)) => raw,
            Ok(None) => return,
            Err(_) => entry.images.clone(),
        };
    let current_images: Vec<super::media::Image> = latest_images
        .and_then(|raw| serde_json::from_value(raw).ok())
        .unwrap_or_default();
    let remaining_images: Vec<super::media::Image> = current_images
        .into_iter()
        .filter(|img| img.media_id != Some(media_id))
        .collect();

    if remaining_images.is_empty() && entry.media_only {
        // For multi-video fallback messages (`images IS NULL`), keep the Slack message until
        // the last tracked media item referencing `(install_id, channel_id, ts)` is removed.
        let sibling_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM slack_thread_list_media \
             WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 \
               AND slack_file_id IS NULL AND id<>$4",
        )
        .bind(install.id)
        .bind(&entry.channel_id)
        .bind(ts)
        .bind(entry.id)
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);
        if sibling_count > 0 {
            let _ = delete_mirrored_media_row(&state.pool, entry.id).await;
            return;
        }

        match super::slack::api::delete_message(&install.token, &entry.channel_id, ts).await {
            Ok(outcome) => {
                tracing::debug!(
                    ?outcome,
                    ts,
                    %thread_id,
                    %media_id,
                    "deleted empty media-only Slack message"
                );
                let _ = delete_mirrored_media_row(&state.pool, entry.id).await;
                let _ = clear_last_media_group_if_ts(&state.pool, install.id, thread_id, ts).await;
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    ts,
                    %thread_id,
                    %media_id,
                    "failed to delete media-only Slack message; continuing best-effort"
                );
            }
        }
    } else if entry.media_only {
        let actor = entry.actor_name.as_deref().unwrap_or("Someone");
        let header = grouped_image_header(actor, remaining_images.len());
        let fallback = fallback_reply_text(public_origin, &header, &remaining_images, "");
        let update_result = match super::slack::grouped_image_blocks(&header, &remaining_images) {
            Some(blocks) => {
                match super::slack::api::update_blocks(
                    &install.token,
                    &entry.channel_id,
                    ts,
                    &header,
                    blocks,
                )
                .await
                {
                    Err(error) if super::slack::refused_blocks(&error) => {
                        super::slack::api::update_blocks(
                            &install.token,
                            &entry.channel_id,
                            ts,
                            &fallback,
                            super::slack::transcript_text_only_blocks(&fallback),
                        )
                        .await
                    }
                    other => other,
                }
            }
            None => {
                super::slack::api::update_blocks(
                    &install.token,
                    &entry.channel_id,
                    ts,
                    &fallback,
                    super::slack::transcript_text_only_blocks(&fallback),
                )
                .await
            }
        };
        match update_result {
            Ok(updated) => {
                let _ = delete_mirrored_media_row(&state.pool, entry.id).await;
                let _ = update_mirrored_message_images(
                    &state.pool,
                    install.id,
                    &entry.channel_id,
                    ts,
                    &remaining_images,
                )
                .await;
                if updated {
                    let _ = update_last_media_group_if_ts(
                        &state.pool,
                        install.id,
                        thread_id,
                        ts,
                        &remaining_images,
                    )
                    .await;
                } else {
                    let _ =
                        clear_last_media_group_if_ts(&state.pool, install.id, thread_id, ts).await;
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    ts,
                    %thread_id,
                    %media_id,
                    "failed to update grouped Slack media message; continuing best-effort"
                );
            }
        }
    } else {
        let text = entry.message_text.as_deref().unwrap_or("");
        let update_result = if remaining_images.is_empty() {
            let blocks = super::slack::transcript_text_only_blocks(text);
            super::slack::api::update_blocks(&install.token, &entry.channel_id, ts, text, blocks)
                .await
        } else {
            let fallback = fallback_reply_text(public_origin, text, &remaining_images, "");
            match super::slack::transcript_image_blocks(text, &remaining_images) {
                Some(blocks) => {
                    match super::slack::api::update_blocks(
                        &install.token,
                        &entry.channel_id,
                        ts,
                        text,
                        blocks,
                    )
                    .await
                    {
                        Err(error) if super::slack::refused_blocks(&error) => {
                            super::slack::api::update_blocks(
                                &install.token,
                                &entry.channel_id,
                                ts,
                                &fallback,
                                super::slack::transcript_text_only_blocks(&fallback),
                            )
                            .await
                        }
                        other => other,
                    }
                }
                None => {
                    super::slack::api::update_blocks(
                        &install.token,
                        &entry.channel_id,
                        ts,
                        &fallback,
                        super::slack::transcript_text_only_blocks(&fallback),
                    )
                    .await
                }
            }
        };
        match update_result {
            Ok(_) => {
                let _ = delete_mirrored_media_row(&state.pool, entry.id).await;
                let _ = update_mirrored_message_images(
                    &state.pool,
                    install.id,
                    &entry.channel_id,
                    ts,
                    &remaining_images,
                )
                .await;
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    ts,
                    %thread_id,
                    %media_id,
                    "failed to update Slack comment message to strip deleted media; continuing best-effort"
                );
            }
        }
    }
}

async fn delete_mirrored_media_row(pool: &PgPool, id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM slack_thread_list_media WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

async fn update_mirrored_message_images(
    pool: &PgPool,
    install: Uuid,
    channel_id: &str,
    message_ts: &str,
    images: &[super::media::Image],
) -> AppResult<()> {
    let images_json = serde_json::to_value(images).unwrap_or_else(|_| json!([]));
    sqlx::query(
        "UPDATE slack_thread_list_media \
         SET images=$4, updated_at=now() \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL",
    )
    .bind(install)
    .bind(channel_id)
    .bind(message_ts)
    .bind(images_json)
    .execute(pool)
    .await?;
    Ok(())
}

async fn clear_last_media_group_if_ts(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    ts: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_thread_list_rows \
         SET last_media_ts=NULL, last_media_actor=NULL, last_media_images=NULL, updated_at=now() \
         WHERE install_id=$1 AND resource_id=$2 AND last_media_ts=$3",
    )
    .bind(install)
    .bind(resource)
    .bind(ts)
    .execute(pool)
    .await?;
    Ok(())
}

async fn update_last_media_group_if_ts(
    pool: &PgPool,
    install: Uuid,
    resource: Uuid,
    ts: &str,
    images: &[super::media::Image],
) -> AppResult<()> {
    let images_json = serde_json::to_value(images).unwrap_or_else(|_| json!([]));
    sqlx::query(
        "UPDATE slack_thread_list_rows \
         SET last_media_images=$4, updated_at=now() \
         WHERE install_id=$1 AND resource_id=$2 AND last_media_ts=$3",
    )
    .bind(install)
    .bind(resource)
    .bind(ts)
    .bind(images_json)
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

/// Post-once key in `slack_thread_list_events` recording that `media_id` was mirrored into
/// `channel_id` for a thread (covering inline images, native uploads, videos, and link-only
/// HTML pages/videos alike).
pub(crate) fn list_media_event_key(channel_id: &str, media_id: Uuid) -> String {
    format!("media:{channel_id}:{media_id}")
        .chars()
        .take(256)
        .collect()
}

/// Post-once key recording that `media_id` was mirrored into `channel_id` by a standalone
/// `change == "media"` event, so a later `comment` referencing the same item omits the
/// duplicate preview without affecting unrelated multi-comment references.
pub(crate) fn standalone_list_media_event_key(channel_id: &str, media_id: Uuid) -> String {
    format!("standalone_media:{channel_id}:{media_id}")
        .chars()
        .take(256)
        .collect()
}

async fn forget_list_media_event_keys(
    pool: &PgPool,
    resource: Uuid,
    media_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM slack_thread_list_events \
         WHERE resource_id=$1 AND (event_key LIKE $2 OR event_key LIKE $3)",
    )
    .bind(resource)
    .bind(format!("media:%:{media_id}"))
    .bind(format!("standalone_media:%:{media_id}"))
    .execute(pool)
    .await?;
    Ok(())
}

/// Unique media UUIDs referenced by a `thread.activity` payload (`media`, `mediaIds`,
/// `data.mediaIds`, and `[media:<uuid>]` markers in `body`), excluding any item marked
/// `access: false`.
pub(crate) fn event_media_ids(data: &Value) -> Vec<Uuid> {
    let mut ids = Vec::new();
    let mut denied = std::collections::HashSet::new();
    if let Some(items) = data["media"].as_array() {
        for item in items {
            let Some(id) = item["id"]
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw.trim()).ok())
            else {
                continue;
            };
            if item["access"] == json!(false) {
                denied.insert(id);
                continue;
            }
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let mut push = |id: Uuid| {
        if !denied.contains(&id) && !ids.contains(&id) {
            ids.push(id);
        }
    };
    for list in [&data["mediaIds"], &data["data"]["mediaIds"]] {
        let Some(items) = list.as_array() else {
            continue;
        };
        for item in items {
            if let Some(id) = item
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw.trim()).ok())
            {
                push(id);
            }
        }
    }
    for id in crate::thread_conversation::marked_media(data["body"].as_str().unwrap_or("")) {
        push(id);
    }
    ids
}

/// Subset of `media_ids` already mirrored into `list_channel` for `(install, thread_id)`,
/// checking both `slack_thread_list_media` (for previously mirrored images/files) and
/// `slack_thread_list_events` (`media:<channel>:<id>`, covering link-only HTML pages/videos).
async fn already_mirrored_list_media(
    pool: &PgPool,
    install: Uuid,
    thread_id: Uuid,
    list_channel: &str,
    media_ids: &[Uuid],
) -> AppResult<std::collections::HashSet<Uuid>> {
    if media_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let from_media_table: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT media_id FROM slack_thread_list_media \
         WHERE install_id=$1 AND resource_id=$2 AND channel_id=$3 AND media_id=ANY($4)",
    )
    .bind(install)
    .bind(thread_id)
    .bind(list_channel)
    .bind(media_ids)
    .fetch_all(pool)
    .await?;
    let mut mirrored: std::collections::HashSet<Uuid> = from_media_table.into_iter().collect();

    let key_pairs: Vec<(String, Uuid)> = media_ids
        .iter()
        .copied()
        .filter(|id| !mirrored.contains(id))
        .map(|id| (list_media_event_key(list_channel, id), id))
        .collect();
    if !key_pairs.is_empty() {
        let keys: Vec<String> = key_pairs.iter().map(|(k, _)| k.clone()).collect();
        let existing_keys: Vec<String> = sqlx::query_scalar(
            "SELECT event_key FROM slack_thread_list_events \
             WHERE install_id=$1 AND resource_id=$2 AND event_key=ANY($3)",
        )
        .bind(install)
        .bind(thread_id)
        .bind(&keys)
        .fetch_all(pool)
        .await?;
        for existing in existing_keys {
            if let Some((_, id)) = key_pairs.iter().find(|(k, _)| k == &existing) {
                mirrored.insert(*id);
            }
        }
    }
    Ok(mirrored)
}

/// Subset of `media_ids` already mirrored into `list_channel` by a standalone `media` event.
async fn already_mirrored_standalone_list_media(
    pool: &PgPool,
    install: Uuid,
    thread_id: Uuid,
    list_channel: &str,
    media_ids: &[Uuid],
) -> AppResult<std::collections::HashSet<Uuid>> {
    if media_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let key_pairs: Vec<(String, Uuid)> = media_ids
        .iter()
        .copied()
        .map(|id| (standalone_list_media_event_key(list_channel, id), id))
        .collect();
    let keys: Vec<String> = key_pairs.iter().map(|(k, _)| k.clone()).collect();
    let existing_keys: Vec<String> = sqlx::query_scalar(
        "SELECT event_key FROM slack_thread_list_events \
         WHERE install_id=$1 AND resource_id=$2 AND event_key=ANY($3)",
    )
    .bind(install)
    .bind(thread_id)
    .bind(&keys)
    .fetch_all(pool)
    .await?;
    let mut mirrored = std::collections::HashSet::new();
    for existing in existing_keys {
        if let Some((_, id)) = key_pairs.iter().find(|(k, _)| k == &existing) {
            mirrored.insert(*id);
        }
    }
    Ok(mirrored)
}

/// Subset of `media_ids` already referenced by a `comment` entry on `thread_id` that either
/// originated in Slack (`via = 'slack'`) or has not yet been mirrored under `event_key_prefix`
/// (so that comment will carry the media preview without needing a separate standalone `media`
/// post).
pub(crate) async fn media_covered_by_comment(
    pool: &PgPool,
    install: Uuid,
    thread_id: Uuid,
    media_ids: &[Uuid],
    event_key_prefix: &str,
) -> AppResult<std::collections::HashSet<Uuid>> {
    if media_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let covered: Vec<Uuid> = sqlx::query_scalar(
        "SELECT m.id \
         FROM unnest($4::uuid[]) AS m(id) \
         WHERE EXISTS ( \
             SELECT 1 \
             FROM thread_activity o \
             WHERE o.thread_id = $1 \
               AND o.kind = 'comment' \
               AND ( \
                   (jsonb_typeof(o.data->'mediaIds') = 'array' AND (o.data->'mediaIds') ? m.id::text) \
                   OR (o.body IS NOT NULL AND position('[media:' || m.id::text || ']' IN o.body) > 0) \
               ) \
               AND ( \
                   o.data->>'via' = 'slack' \
                   OR NOT EXISTS ( \
                       SELECT 1 \
                       FROM slack_thread_list_events e \
                       WHERE e.install_id = $2 \
                         AND e.resource_id = $1 \
                         AND e.event_key = left($3 || o.id::text, 256) \
                   ) \
               ) \
         )",
    )
    .bind(thread_id)
    .bind(install)
    .bind(event_key_prefix)
    .bind(media_ids)
    .fetch_all(pool)
    .await?;
    Ok(covered.into_iter().collect())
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

/// Live metadata shown on line 2 of the channel's root card (`chat.postMessage` / `chat.update`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParentMeta {
    pub sandbox_wait: Option<String>,
    pub project_name: Option<String>,
    pub starter: Option<String>,
    pub state: Option<String>,
    pub waiting_on: Option<String>,
    pub closed: bool,
    /// Why a person closed it; none on an open thread.
    pub closed_as: Option<crate::team_work::status::CloseReason>,
    pub done: bool,
    /// The delivery completed and its change is still open.
    pub in_review: bool,
    pub change: Option<String>,
}

/// Normalizes a thread title for a Slack list parent.
pub(crate) fn parent_title(title: &str) -> &str {
    match title.trim() {
        "" => "Thread",
        other => other,
    }
}

pub(crate) fn thread_url_for_origin(origin: &str, thread_id: Uuid) -> String {
    format!("{}/threads/{thread_id}", origin.trim_end_matches('/'))
}

pub(crate) fn agents_settings_url_for_origin(origin: &str) -> Option<String> {
    let trimmed = origin.trim().trim_end_matches('/');
    is_valid_studio_url(trimmed)
        .then(|| crate::system_mcp::links::SettingsPage::OrganizationAgents.url(trimmed))
}

/// Escapes text for Slack mrkdwn without breaking intentional `<url|label>` links added by callers.
pub(crate) fn mrkdwn_escape_text(text: &str) -> String {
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

/// Escapes label text placed inside Slack's `<url|label>` link syntax.
fn mrkdwn_link_label(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    mrkdwn_escape_text(&collapsed).replace('|', "¦")
}

/// Builds the platform-agnostic 2-line parent thread card for Slack Block Kit.
pub(crate) fn channel_parent_card(
    title: &str,
    phase: &str,
    url_or_summary: &str,
    meta: &ParentMeta,
) -> super::thread_card::ThreadCard {
    super::thread_card::ThreadCard::from_thread(title, phase, url_or_summary, meta)
}

/// The channel root card in Slack mrkdwn (used as fallback when Slack refuses Block Kit blocks):
/// - Line 1: `*<url|Thread title>*` (bold clickable link directly to the thread in Hamster)
/// - Line 2: compact live status + owner/blocker updated in place via `chat.update`
#[cfg(test)]
pub(crate) fn channel_parent(
    title: &str,
    phase: &str,
    url_or_summary: &str,
    meta: &ParentMeta,
) -> String {
    channel_parent_card(title, phase, url_or_summary, meta).slack_fallback_text()
}

fn is_valid_studio_url(url: &str) -> bool {
    let Some(after_scheme) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    !after_scheme.is_empty()
        && !url.contains(|c: char| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '|')
        })
}

pub(crate) fn extract_studio_url(input: &str) -> Option<String> {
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

fn is_self_thread_url(url: &str, self_thread_url: &str, thread_id: Uuid) -> bool {
    let trimmed = url.trim().trim_end_matches('/');
    let self_trimmed = self_thread_url.trim().trim_end_matches('/');
    if !self_trimmed.is_empty() && trimmed.eq_ignore_ascii_case(self_trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let hash_needle = format!("#thread={thread_id}").to_ascii_lowercase();
    let path_needle = format!("/threads/{thread_id}").to_ascii_lowercase();
    lower.contains(&hash_needle) || lower.contains(&path_needle)
}

fn is_self_thread_line(line: &str, self_thread_url: &str, thread_id: Uuid) -> bool {
    let mut trimmed = line.trim();
    for bullet in ["- ", "* ", "• "] {
        if let Some(rest) = trimmed.strip_prefix(bullet) {
            trimmed = rest.trim_start();
            break;
        }
    }
    for prefix in ["this thread:", "thread:", "open in hamster:", "hamster:"] {
        if trimmed.len() >= prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix) {
            trimmed = trimmed[prefix.len()..].trim();
            break;
        }
    }
    // Also strip markdown link wrapper if the whole line is `[This thread](<self_url>)`.
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some(mid) = rest.find("](")
        && let Some(url) = rest[mid + 2..].strip_suffix(')')
    {
        return is_self_thread_url(url, self_thread_url, thread_id);
    }
    if let Some(inner) = trimmed.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        let url = inner.split('|').next().unwrap_or(inner);
        return is_self_thread_url(url, self_thread_url, thread_id);
    }
    is_self_thread_url(trimmed, self_thread_url, thread_id)
}

fn short_url_label(raw: &str) -> String {
    let Ok(parsed) = url::Url::parse(raw) else {
        return fit_slack(raw, 48);
    };
    let host = parsed.host_str().unwrap_or(raw);
    let path = parsed.path().trim_end_matches('/');
    let combined = if path.is_empty() || path == "/" {
        host.to_owned()
    } else {
        format!("{host}{path}")
    };
    mrkdwn_link_label(&fit_slack(&combined, 56))
}

/// Converts plain text containing Markdown links or raw URLs into Slack mrkdwn:
/// - Strips redundant self-thread URLs.
/// - Formats real external URLs as `<url|label>` so Slack never wraps mid-URL.
/// - Escapes surrounding text safely for Slack mrkdwn.
pub(crate) fn format_mrkdwn_with_links(
    text: &str,
    self_thread_url: &str,
    thread_id: Uuid,
) -> String {
    // First pass: convert `[label](url)` markdown links into tokens, dropping self-thread links.
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let md_pos = rest.find('[');
        let http_pos = rest
            .find("https://")
            .into_iter()
            .chain(rest.find("http://"))
            .min();
        if let Some(m) = md_pos
            && http_pos.is_none_or(|h| m < h)
        {
            out.push_str(&mrkdwn_escape_text(&rest[..m]));
            let tail = &rest[m + 1..];
            if let Some(mid) = tail.find("](")
                && !tail[..mid].contains(['[', ']'])
                && let Some(close) = tail[mid + 2..].find(')')
            {
                let label = &tail[..mid];
                let url = tail[mid + 2..mid + 2 + close].trim();
                if is_valid_studio_url(url) {
                    if !is_self_thread_url(url, self_thread_url, thread_id) {
                        let label = if label.trim().is_empty() {
                            short_url_label(url)
                        } else {
                            mrkdwn_link_label(label)
                        };
                        out.push_str(&format!("<{url}|{label}>"));
                    }
                    rest = &tail[mid + 2 + close + 1..];
                    continue;
                }
            }
            out.push('[');
            rest = tail;
        } else if let Some(h) = http_pos {
            out.push_str(&mrkdwn_escape_text(&rest[..h]));
            let tail = &rest[h..];
            let end = tail
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                .unwrap_or(tail.len());
            let raw_token = &tail[..end];
            let mut url_end = raw_token.len();
            while url_end > 0 {
                let last = raw_token[..url_end].chars().next_back().unwrap();
                let trailing = match last {
                    '.' | ',' | ';' | ':' | '!' | '?' | ']' => true,
                    ')' => {
                        let prefix = &raw_token[..url_end];
                        prefix.matches(')').count() > prefix.matches('(').count()
                    }
                    _ => false,
                };
                if trailing {
                    url_end -= last.len_utf8();
                } else {
                    break;
                }
            }
            let url = &raw_token[..url_end];
            let trailing = &raw_token[url_end..];
            if is_valid_studio_url(url) {
                if !is_self_thread_url(url, self_thread_url, thread_id) {
                    out.push_str(&format!("<{url}|{}>", short_url_label(url)));
                }
                out.push_str(&mrkdwn_escape_text(trailing));
            } else {
                out.push_str(&mrkdwn_escape_text(raw_token));
            }
            rest = &tail[end..];
        } else {
            out.push_str(&mrkdwn_escape_text(rest));
            break;
        }
    }
    out
}

/// Dedup key in `slack_thread_list_events` for a delivery question reply. Keying on the
/// question's own id guarantees a question is posted once regardless of how many subscriptions
/// observe it.
pub(crate) fn question_reply_key(question: &Value, thread_id: Uuid) -> String {
    if let Some(id) = question["id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        return format!("question:{id}");
    }
    let text = question["question"].as_str().unwrap_or("").trim();
    format!("question:{thread_id}:{}", body_hash(text))
}

fn parse_options_line(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    for prefix in ["Options:", "Answers:"] {
        if trimmed.len() >= prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix) {
            let rest = trimmed[prefix.len()..].trim();
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }
    None
}

/// Formats a delivery question as a structured Slack mrkdwn thread reply:
/// - `*Question for <Recipient Name>*` (fallback `*Question*`)
/// - Question line on its own line
/// - `Options: ...` on its own line when present
/// - Remaining context/details in a blockquote preserving line breaks, with redundant
///   self-thread URLs stripped and real external URLs formatted as `<url|label>`.
pub(crate) fn format_question_reply(
    question_text: &str,
    structured_options: &[String],
    recipient_name: Option<&str>,
    self_thread_url: &str,
    thread_id: Uuid,
) -> Option<String> {
    let raw_lines: Vec<&str> = question_text
        .lines()
        .filter(|line| !is_self_thread_line(line, self_thread_url, thread_id))
        .collect();

    let first_idx = raw_lines.iter().position(|line| !line.trim().is_empty())?;
    let headline_raw = raw_lines[first_idx].trim();
    let headline = format_mrkdwn_with_links(headline_raw, self_thread_url, thread_id);
    if headline.trim().is_empty() {
        return None;
    }

    let mut options_line: Option<String> = None;
    let mut context_lines: Vec<String> = Vec::new();
    for line in &raw_lines[first_idx + 1..] {
        if options_line.is_none()
            && let Some(opts) = parse_options_line(line)
        {
            options_line = Some(format!(
                "Options: {}",
                format_mrkdwn_with_links(opts, self_thread_url, thread_id)
            ));
            continue;
        }
        context_lines.push((*line).to_owned());
    }

    if options_line.is_none() && !structured_options.is_empty() {
        let joined = structured_options
            .iter()
            .map(|opt| mrkdwn_escape_text(opt.trim()))
            .filter(|opt| !opt.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        if !joined.is_empty() {
            options_line = Some(format!("Options: {joined}"));
        }
    }

    // Trim leading/trailing blank lines from context while preserving internal paragraph breaks.
    while context_lines
        .first()
        .is_some_and(|line| line.trim().is_empty())
    {
        context_lines.remove(0);
    }
    while context_lines
        .last()
        .is_some_and(|line| line.trim().is_empty())
    {
        context_lines.pop();
    }

    let header = match recipient_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => format!("*Question for {}*", mrkdwn_escape_text(name)),
        None => "*Question*".to_owned(),
    };

    let mut out = Vec::new();
    out.push(header);
    out.push(headline);
    if let Some(opts) = options_line {
        out.push(opts);
    }
    if !context_lines.is_empty() {
        for line in context_lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                out.push(String::new());
            } else {
                let formatted = super::slack::markdown::strip_quote_indents(
                    &format_mrkdwn_with_links(trimmed, self_thread_url, thread_id),
                );
                if !formatted.trim().is_empty() {
                    out.push(formatted);
                }
            }
        }
    }
    Some(fit_slack(&out.join("\n"), SLACK_FIT))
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

/// `thread.updated` changes that must not post a separate Slack thread reply:
/// - Routine lifecycle transitions (`opened`, `joined`, `title`, `started`, `progress`, `ready`,
///   `answered`, `approved`, `available`) are reflected in place on the root card's live status
///   line.
/// - Outcome/change transitions (`submitted`, `merged`, `completed`, `failed`, `stopped`)
///   are already mirrored by `thread.activity`.
/// - `question` is handled by [`format_question_reply`] using structured `data.questions`.
fn status_covered_by_activity(change: &str) -> bool {
    matches!(
        change,
        "opened"
            | "joined"
            | "title"
            | "started"
            | "progress"
            | "ready"
            | "answered"
            | "approved"
            | "available"
            | "submitted"
            | "merged"
            | "completed"
            | "failed"
            | "stopped"
            | "question"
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
#[cfg(test)]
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

/// Returns `Some(origin_ts)` when `thread_id` is the canonical Slack origin thread for a
/// top-level conversation in `list_channel` (either already recorded in
/// `intelligence_channel_threads`, or delegated in-flight from an active `chat_asks` in
/// `list_channel` before `worker::remember_deliveries` finishes), and that Slack thread is not
/// already owned by another Hamster thread's mirrored parent card in `slack_thread_list_rows`.
///
/// In that case `list_channel` already has a top-level entry for this idea (the teammate's
/// `@mention` or brainstorm thread, with live status via `notice` and review-worthy updates via
/// `origin_mirror`), so the two-way sync mirror must not post a duplicate second top-level card.
pub(crate) async fn origin_in_list_channel(
    pool: &PgPool,
    install: Uuid,
    thread_id: Uuid,
    list_channel: &str,
) -> AppResult<Option<String>> {
    let committed: Option<String> = sqlx::query_scalar(
        "SELECT origin_thread FROM intelligence_channel_threads \
         WHERE connection_id=$1 AND resource_id=$2 \
           AND origin_channel=$3 AND origin_thread IS NOT NULL \
         ORDER BY created_at LIMIT 1",
    )
    .bind(install)
    .bind(thread_id)
    .bind(list_channel)
    .fetch_optional(pool)
    .await?;

    let origin_ts = match committed {
        Some(ts) => Some(ts),
        None => {
            sqlx::query_scalar(
                "SELECT a.thread_id \
                 FROM ( \
                     SELECT d.conversation_id, d.thread_id, d.created_at \
                     FROM team_delegations d \
                     WHERE d.thread_id = $2 \
                     UNION ALL \
                     SELECT (e.data->>'conversationId')::uuid AS conversation_id, \
                            e.resource_id AS thread_id, \
                            e.created_at \
                     FROM audit_events e \
                     WHERE e.resource_id = $2 \
                       AND e.action = 'thread.origin' \
                       AND e.data->>'conversationId' IS NOT NULL \
                 ) d \
                 JOIN chat_asks a \
                   ON a.install_id = $1 \
                  AND a.conversation_id = $3 \
                  AND a.invocation_id = d.conversation_id \
                 WHERE NOT EXISTS( \
                     SELECT 1 FROM intelligence_channel_threads t \
                     WHERE t.connection_id = a.install_id \
                       AND t.origin_channel = a.conversation_id \
                       AND t.origin_thread = a.thread_id \
                       AND t.resource_id <> $2 \
                 ) \
                   AND NOT EXISTS( \
                     SELECT 1 FROM team_delegations earlier \
                     WHERE earlier.conversation_id = d.conversation_id \
                       AND earlier.thread_id <> d.thread_id \
                       AND (earlier.created_at, earlier.thread_id) < (d.created_at, d.thread_id) \
                 ) \
                   AND NOT EXISTS( \
                     SELECT 1 FROM audit_events earlier \
                     WHERE earlier.action = 'thread.origin' \
                       AND earlier.resource_id IS NOT NULL \
                       AND earlier.resource_id <> d.thread_id \
                       AND earlier.data->>'conversationId' = d.conversation_id::text \
                       AND (earlier.created_at, earlier.resource_id) < (d.created_at, d.thread_id) \
                 ) \
                 ORDER BY d.created_at LIMIT 1",
            )
            .bind(install)
            .bind(thread_id)
            .bind(list_channel)
            .fetch_optional(pool)
            .await?
        }
    };

    let Some(origin_ts) = origin_ts else {
        return Ok(None);
    };

    if let Some(ParentPlace::Current(owner) | ParentPlace::Retired(owner)) =
        resource_for_parent(pool, install, list_channel, &origin_ts).await?
        && owner != thread_id
    {
        return Ok(None);
    }

    Ok(Some(origin_ts))
}

/// Plain body text with any leading quote markers stripped (Slack never shows quote indents).
fn plain_body(body: &str) -> String {
    super::slack::markdown::strip_quote_indents(body)
}

/// The copy under the parent, said to the whole channel: who did what and their words. The
/// event's `summary` is written to one follower ("on a thread you follow"), so it is not used.
/// When both are set, attribution is one italic line followed by the plain body text.
pub(crate) fn transcript_line(data: &Value) -> Option<String> {
    let text = |key: &str| {
        data[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    match (text("line"), text("body")) {
        (Some(line), Some(body)) => Some(format!("_{line}_\n{}", plain_body(body))),
        (Some(line), None) => Some(line.to_owned()),
        (None, Some(body)) => Some(plain_body(body)),
        (None, None) => None,
    }
}

/// Strips a trailing `: “<caption>”` or `: "<caption>"` suffix from an image-only lead-in line
/// when inline `image` blocks will show the caption in `image.title` directly above the image.
fn strip_inline_image_caption(line: &str, images: &[super::media::Image]) -> String {
    if images.is_empty() {
        return line.to_owned();
    }
    let trimmed_line = line.trim();
    for image in images {
        let raw = image.caption.as_str();
        let trimmed = raw.trim();
        for caption in [raw, trimmed] {
            for (open, close) in [("“", "”"), ("\"", "\"")] {
                let suffix = format!(": {open}{caption}{close}");
                if let Some(prefix) = trimmed_line.strip_suffix(&suffix) {
                    let prefix = prefix.trim_end();
                    if !prefix.is_empty() {
                        return prefix.to_owned();
                    }
                }
            }
        }
    }
    trimmed_line.to_owned()
}

/// Like [`transcript_line`], but for posts that will render inline Slack `image` blocks, omits
/// the trailing `: “<caption>”` from the lead-in line so the caption appears once in
/// `image.title` directly above the image instead of in the message body. Real message bodies
/// (`data["body"]`) are always kept intact.
pub(crate) fn inline_transcript_line(
    data: &Value,
    images: &[super::media::Image],
) -> Option<String> {
    let text = |key: &str| {
        data[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let line = text("line").map(|line| strip_inline_image_caption(line, images));
    match (line, text("body")) {
        (Some(line), Some(body)) => Some(format!("_{line}_\n{}", plain_body(body))),
        (Some(line), None) => Some(line),
        (None, Some(body)) => Some(plain_body(body)),
        (None, None) => None,
    }
}

/// Locates `title` inside curly (`“…”`) or straight (`"…"`) quotes in `line`, returning
/// `(span_start, span_end)` byte offsets covering the surrounding quotes so they are omitted
/// when the title is rendered as a `<url|label>` hyperlink.
fn find_quoted_title(line: &str, title: &str) -> Option<(usize, usize)> {
    let trimmed = title.trim();
    let candidates: &[&str] = if trimmed == title {
        &[title]
    } else {
        &[title, trimmed]
    };
    for candidate in candidates {
        for (open, close) in [("“", "”"), ("\"", "\"")] {
            let needle = format!("{open}{candidate}{close}");
            if let Some(pos) = line.find(&needle) {
                return Some((pos, pos + needle.len()));
            }
        }
    }
    None
}

/// Formats the attribution descriptor line of a `thread.activity` payload as raw Slack mrkdwn
/// with its subject title hyperlinked to `url` (`<url|escaped_title>`) and the surrounding
/// quotation marks omitted.
fn format_linked_activity_descriptor(
    data: &Value,
    url: &str,
    extra_overhead: usize,
) -> Option<String> {
    let line = data["line"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())?;
    let raw_title = data["about"]["title"]
        .as_str()
        .or_else(|| data["data"]["title"].as_str())
        .filter(|t| !t.trim().is_empty())?;

    let (span_start, span_end) = find_quoted_title(line, raw_title)?;
    let before = mrkdwn_escape_text(&line[..span_start]);
    let after = mrkdwn_escape_text(&line[span_end..]);

    let overhead = before.chars().count()
        + after.chars().count()
        + url.chars().count()
        + 3 // `<url|...>`
        + extra_overhead;
    let room = SLACK_FIT.saturating_sub(overhead).max(1);
    let label = fit_slack(&mrkdwn_link_label(raw_title), room);
    Some(format!("{before}<{url}|{label}>{after}"))
}

/// Formats a `thread.activity` payload as raw Slack mrkdwn with its subject title hyperlinked
/// to `url` (`<url|escaped_title>`) and the surrounding quotation marks omitted, optionally
/// followed by a plain-text body.
fn format_linked_activity_mrkdwn(data: &Value, url: &str) -> Option<String> {
    let body = data["body"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let linked = format_linked_activity_descriptor(data, url, if body.is_some() { 2 } else { 0 })?;

    match body {
        Some(body) => {
            let plain = plain_body(&mrkdwn_escape_text(body));
            let header = format!("_{linked}_");
            let remaining = SLACK_FIT.saturating_sub(header.chars().count() + 1);
            if remaining == 0 {
                Some(header)
            } else {
                Some(format!("{header}\n{}", fit_slack(&plain, remaining)))
            }
        }
        None => Some(linked),
    }
}

fn change_about_url(data: &Value, public_origin: &str, project_id: Option<Uuid>) -> Option<String> {
    if let Some(about_kind) = data["about"]["kind"].as_str()
        && about_kind != "change"
    {
        return None;
    }
    let change_id = data["about"]["id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let project_id = data["projectId"]
        .as_str()
        .or_else(|| data["project"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok())
        .or(project_id)?;
    let origin = public_origin.trim().trim_end_matches('/');
    if !is_valid_studio_url(origin) {
        return None;
    }
    let url = crate::system_mcp::links::change(origin, project_id, change_id);
    is_valid_studio_url(&url).then_some(url)
}

fn document_about_url(
    data: &Value,
    public_origin: &str,
    project_id: Option<Uuid>,
) -> Option<String> {
    if let Some(about_kind) = data["about"]["kind"].as_str()
        && about_kind != "document"
    {
        return None;
    }
    let doc_id = data["about"]["id"]
        .as_str()
        .map(str::trim)
        .and_then(|id| Uuid::parse_str(id).ok())?
        .to_string();
    let project_id = data["projectId"]
        .as_str()
        .or_else(|| data["project"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok())
        .or(project_id)?;
    let origin = public_origin.trim().trim_end_matches('/');
    if !is_valid_studio_url(origin) {
        return None;
    }
    let url = crate::system_mcp::links::document(origin, project_id, &doc_id);
    is_valid_studio_url(&url).then_some(url)
}

/// Formats an attributed change, proposal, decision, or change/proposal comment activity that
/// carries a `body` into Slack Block Kit blocks: a muted `context` block with the hyperlinked
/// descriptor above full-contrast `section` block(s) for the formatted comment body, plus a clean
/// `fallback_mrkdwn`.
pub(crate) fn linked_activity_comment_rendered(
    data: &Value,
    public_origin: &str,
    project_id: Option<Uuid>,
    images: &[super::media::Image],
    other: &str,
) -> Option<super::slack::markdown::RenderedComment> {
    let body = data["body"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())?;
    let kind = data["change"].as_str().or_else(|| data["kind"].as_str());
    let url = match kind {
        Some("change") => change_about_url(data, public_origin, project_id)?,
        Some("proposal" | "decision") => document_about_url(data, public_origin, project_id)?,
        Some("comment") => match data["about"]["kind"].as_str() {
            Some("change") => change_about_url(data, public_origin, project_id)?,
            Some("document") => document_about_url(data, public_origin, project_id)?,
            _ => return None,
        },
        _ => return None,
    };
    // Reserve 4 extra characters for `*actor* · ` formatting inside the `context` block.
    let linked = format_linked_activity_descriptor(data, &url, 4)?;
    Some(
        super::slack::markdown::format_comment_for_slack_with_mrkdwn_attribution(
            Some(&linked),
            body,
            images,
            other,
        ),
    )
}

/// Formats a `thread.activity` change event (`change == "change"`) as raw Slack mrkdwn with
/// the change title hyperlinked to its Hamster Releases URL (`<url|title>`) and the
/// surrounding quotation marks omitted.
///
/// Returns `None` when the event is not a linkable change activity (different activity kind,
/// missing or invalid `public_origin`, missing `project_id`, missing `about.id` or title, or
/// the line does not contain the quoted title), so callers fall back to plain unlinked text
/// with the surrounding quotes intact.
pub(crate) fn change_activity_mrkdwn(
    data: &Value,
    public_origin: &str,
    project_id: Option<Uuid>,
) -> Option<String> {
    let kind = data["change"].as_str().or_else(|| data["kind"].as_str());
    if kind != Some("change") {
        return None;
    }
    let url = change_about_url(data, public_origin, project_id)?;
    format_linked_activity_mrkdwn(data, &url)
}

/// Formats a `thread.activity` proposal or decision event (`change` in `"proposal" | "decision"`)
/// as raw Slack mrkdwn with the document title hyperlinked to its Hamster Knowledge URL
/// (`<url|title>`) and the surrounding quotation marks omitted.
///
/// Returns `None` when the event is not a linkable proposal/decision activity (different activity
/// kind, non-document `about.kind`, missing/non-UUID `about.id`, missing or invalid
/// `public_origin`, missing `project_id`, missing title, or the line does not contain the quoted
/// title), so callers fall back to plain unlinked text with the surrounding quotes intact.
pub(crate) fn proposal_decision_activity_mrkdwn(
    data: &Value,
    public_origin: &str,
    project_id: Option<Uuid>,
) -> Option<String> {
    let kind = data["change"].as_str().or_else(|| data["kind"].as_str());
    if !matches!(kind, Some("proposal" | "decision")) {
        return None;
    }
    let url = document_about_url(data, public_origin, project_id)?;
    format_linked_activity_mrkdwn(data, &url)
}

/// Formats a `thread.activity` overlap event (`change == "overlap"`) as raw Slack mrkdwn with
/// the overlapping thread title hyperlinked to its Hamster thread URL (`<url|title>`) and the
/// surrounding quotation marks omitted.
///
/// Returns `None` when the event is not a linkable overlap activity (different activity kind,
/// private overlap, non-thread `about.kind`, missing/non-UUID overlapping `threadId`, missing or
/// invalid `public_origin`, missing title, or the line does not contain the quoted title), so
/// callers fall back to plain unlinked text with the surrounding quotes intact.
pub(crate) fn overlap_activity_mrkdwn(data: &Value, public_origin: &str) -> Option<String> {
    let kind = data["change"].as_str().or_else(|| data["kind"].as_str());
    if kind != Some("overlap") {
        return None;
    }
    if data["data"]["private"].as_bool() == Some(true) {
        return None;
    }
    if let Some(about_kind) = data["about"]["kind"].as_str()
        && about_kind != "thread"
    {
        return None;
    }
    let target_thread_id = data["data"]["threadId"]
        .as_str()
        .or_else(|| {
            (data["about"]["kind"].as_str() == Some("thread"))
                .then(|| data["about"]["id"].as_str())
                .flatten()
        })
        .map(str::trim)
        .and_then(|id| Uuid::parse_str(id).ok())?
        .to_string();
    let origin = public_origin.trim().trim_end_matches('/');
    if !is_valid_studio_url(origin) {
        return None;
    }
    let url = crate::system_mcp::links::thread(origin, &target_thread_id);
    if !is_valid_studio_url(&url) {
        return None;
    }
    format_linked_activity_mrkdwn(data, &url)
}

/// Closed and released threads do not gain a parent until they are open again.
pub(crate) fn opens_parent(phase: &str, exists: bool) -> bool {
    exists || !matches!(phase, "released" | "closed")
}

/// A closed or released thread that already has a parent says so in words. Internal phase
/// names stay out of [`parent_text`].
#[cfg(test)]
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
pub(crate) const SLACK_FIT: usize = 3_000;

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

/// Rewrites member-link targets in Slack mrkdwn (`<url|label>`) and Markdown (`[label](url)`)
/// so a person in Slack can open them.
pub(crate) fn slack_member_urls(public_origin: &str, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let md_pos = rest.find("](");
        let slack_pos = rest
            .find("<https://")
            .into_iter()
            .chain(rest.find("<http://"))
            .min();
        if let Some(start) = md_pos
            && slack_pos.is_none_or(|s| start < s)
        {
            out.push_str(&rest[..start + 2]);
            rest = &rest[start + 2..];
            if let Some(end) = rest.find(')') {
                out.push_str(&for_slack(public_origin, &rest[..end]));
                out.push(')');
                rest = &rest[end + 1..];
            }
        } else if let Some(start) = slack_pos {
            out.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            if let Some(end) = rest.find(['|', '>']) {
                out.push_str(&for_slack(public_origin, &rest[..end]));
                let delim = &rest[end..end + 1];
                out.push_str(delim);
                rest = &rest[end + 1..];
            }
        } else {
            out.push_str(rest);
            break;
        }
    }
    out
}

fn is_broadcast_mention(rest: &str) -> bool {
    const WORDS: [&str; 3] = ["channel", "here", "everyone"];
    WORDS.iter().any(|word| {
        rest.get(..word.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(word))
            && rest[word.len()..]
                .chars()
                .next()
                .is_none_or(|ch| !ch.is_ascii_alphanumeric())
    })
}

/// Escapes a link label for Slack mrkdwn `<url|label>` syntax while preserving valid punctuation
/// such as parentheses `(14/14)` and brackets `[...]`:
/// - Pre-pass strips backticks and non-whitespace control characters while collapsing whitespace
///   runs to single spaces, so tokens like `` @`channel `` or `` https:`//... `` cannot evade
///   lookahead checks.
/// - Escapes `&`, `<`, and `>` once (neutralizing `<@U...>`, `<!channel>`, `<#C...>`).
/// - Replaces `|` with `¦` so user text cannot terminate the `<url|label>` token.
/// - Neutralizes broadcast mentions (`@channel`, `@here`, `@everyone`), autolinks (`://`),
///   and Slack inline formatting delimiters (`*`, `_`, `~`, `\`).
pub(super) fn slack_safe_link_label(label: &str, fallback: &str) -> String {
    let mut cleaned = String::with_capacity(label.len());
    let mut pending_space = false;
    for c in label.chars() {
        if c == '`' || (c.is_control() && !c.is_whitespace()) {
            continue;
        }
        if c.is_whitespace() {
            if !cleaned.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            cleaned.push(' ');
            pending_space = false;
        }
        cleaned.push(c);
    }
    if cleaned.is_empty() {
        return fallback.to_owned();
    }

    let mut out = String::with_capacity(cleaned.len());
    for (idx, c) in cleaned.char_indices() {
        let rest = &cleaned[idx + c.len_utf8()..];
        match c {
            '@' if is_broadcast_mention(rest) => {
                out.push('@');
                out.push('\u{200b}');
            }
            ':' if rest.starts_with("//") => {
                out.push(':');
                out.push('\u{200b}');
            }
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;\u{200b}"),
            '>' => out.push_str("&gt;"),
            '\\' | '*' | '_' | '~' => {
                out.push(c);
                out.push('\u{200b}');
            }
            '|' => out.push('¦'),
            _ => out.push(c),
        }
    }
    out
}

/// Formats a Slack mrkdwn `<url|label>` link after validating that `url` is an `http://` or
/// `https://` URL without Slack control characters. Falls back to the escaped label text if
/// `url` is invalid so untrusted schemes or malformed URLs cannot inject Slack mrkdwn.
pub(crate) fn slack_media_link(url: &str, label: &str, fallback: &str) -> String {
    let safe_label = slack_safe_link_label(label, fallback);
    let url = url.trim();
    if is_valid_studio_url(url) {
        format!("<{url}|{safe_label}>")
    } else {
        safe_label
    }
}

/// A Studio link that still opens after a member link expires, formatted as Slack mrkdwn.
pub(crate) fn studio_media_line(origin: &str, id: &str, label: &str) -> String {
    let origin = origin.trim_end_matches('/');
    let url = format!("{origin}/api/v1/media/{id}");
    format!("\n{}", slack_media_link(&url, label, "File"))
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
    posting_stop_reason(error).map(StopReason::settings_problem)
}

pub(super) fn posting_stop_reason(error: &str) -> Option<StopReason> {
    if error.contains("not_in_channel") || error.contains("channel_not_found") {
        Some(StopReason::NotInChannel)
    } else if error.contains("is_archived") {
        Some(StopReason::Archived)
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

async fn user_name(pool: &PgPool, user_id: Uuid) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>("SELECT name FROM users WHERE id=$1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .flatten()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// Loaded thread state and metadata used to render a [`super::thread_card::ThreadCard`]
/// for both mirrored thread-list parents and Slack link unfurls.
#[derive(Debug, Clone)]
pub(crate) struct ThreadSnapshot {
    pub org_id: Uuid,
    pub project_id: Uuid,
    pub title: String,
    pub effective_phase: String,
    pub meta: ParentMeta,
}

/// Loads a thread's title, phase, and live [`ParentMeta`] from Postgres, or `None` if the
/// thread does not exist.
pub(crate) async fn load_thread_snapshot(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> AppResult<Option<ThreadSnapshot>> {
    let Some(record) = sqlx::query(
        "SELECT r.org_id, r.project_id, t.title, t.phase, \
                r.data->'backend'->'summary'->>'status' AS execution_status, \
                p.name AS project_name, \
                (SELECT count(*) FROM projects op WHERE op.org_id=r.org_id AND op.archived_at IS NULL) > 1 AS multi_project, \
                cu.name AS creator_name, \
                w.state AS work_state, \
                (SELECT e.sandbox_wait FROM team_delivery_environments e WHERE e.thread_id=r.id AND (e.phase='requested' OR (e.phase='suspended' AND e.wake_requested_at IS NOT NULL))) AS sandbox_wait, \
                COALESCE(k.state = 'closed', false) AS is_closed, \
                k.reason AS closed_as \
         FROM resources r \
         JOIN workspace_threads t ON t.id=r.id \
         LEFT JOIN projects p ON p.id=r.project_id \
         LEFT JOIN team_work w ON w.thread_id=r.id \
         LEFT JOIN thread_closures k ON k.thread_id=r.id \
         LEFT JOIN users cu ON cu.id=COALESCE(w.actor_id, r.creator_id) \
         WHERE r.id=$1 AND r.project_id IS NOT NULL",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let org_id: Uuid = record.get("org_id");
    let project_id: Uuid = record.get("project_id");
    let title: String = record.get("title");
    let phase: String = record.get("phase");
    let execution_status: Option<String> = record.get("execution_status");
    let project_name: Option<String> = record.get("project_name");
    let multi_project: bool = record.get("multi_project");
    let creator_name: Option<String> = record.get("creator_name");
    let work_state: Option<String> = record.get("work_state");
    let is_closed: bool = record.get("is_closed");
    let closed_as = record
        .get::<Option<&str>, _>("closed_as")
        .map(crate::team_work::status::CloseReason::parse);
    let done = crate::team_work::status::is_thread_done(
        pool,
        thread_id,
        &phase,
        execution_status.as_deref(),
    )
    .await?;
    let waiting_on = load_waiting_on(
        pool,
        thread_id,
        &Value::Null,
        is_closed,
        work_state.as_deref(),
    )
    .await;
    let closed = is_closed || phase == "closed";
    let meta = ParentMeta {
        sandbox_wait: record.get("sandbox_wait"),
        project_name: multi_project.then_some(project_name).flatten(),
        starter: creator_name,
        state: work_state,
        waiting_on,
        closed,
        closed_as,
        done,
        in_review: crate::team_work::attention::completed_with_open_change(pool, thread_id).await?,
        change: None,
    };
    let effective_phase = if closed { "closed".to_owned() } else { phase };
    Ok(Some(ThreadSnapshot {
        org_id,
        project_id,
        title,
        effective_phase,
        meta,
    }))
}

async fn load_waiting_on(
    pool: &PgPool,
    thread_id: Uuid,
    event: &Value,
    is_closed: bool,
    work_state: Option<&str>,
) -> Option<String> {
    let change = event["data"]["change"].as_str();
    if is_closed
        || change == Some("answered")
        || matches!(work_state, Some("completed" | "stopped"))
    {
        return None;
    }
    if event["name"].as_str() == Some("thread.updated")
        && let Some(questions) = event["data"]["questions"].as_array()
    {
        for question in questions {
            if let Some(respondent_id) = question["respondentId"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                && let Some(name) = user_name(pool, respondent_id).await
            {
                return Some(name);
            }
        }
        if !questions.is_empty() {
            return None;
        }
    }
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT u.name FROM workspace_questions q \
         JOIN users u ON u.id=q.assignee_id \
         WHERE q.thread_id=$1 AND q.status='open' \
         ORDER BY q.created_at DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
    .map(|name| name.trim().to_owned())
    .filter(|name| !name.is_empty())
}

/// Projects one bridge event into each install's thread-list channel. Origin posts are unchanged.
#[cfg(test)]
pub(crate) async fn project(state: &AppState, body: &str) -> AppResult<()> {
    project_with_cache(state, body, &mut SweepCache::default()).await
}

/// Redraws a thread's Slack cards in the background, for a change that no thread event reports.
pub(crate) fn refresh_soon(state: &AppState, thread: Uuid) {
    let state = state.clone();
    studio_core::db_pool::spawn("Slack card refresh", async move {
        // A bare `thread.updated` names no change, so cards are redrawn and nothing is posted.
        let event = json!({"name": "thread.updated", "data": {"threadId": thread}}).to_string();
        let mut cache = SweepCache {
            card_lock_wait: Some(CARD_LOCK_WAIT),
            ..Default::default()
        };
        if let Err(error) = project_with_cache(&state, &event, &mut cache).await {
            tracing::warn!(%error, %thread, "Slack cards not refreshed; the next activity retries");
        }
    });
}

pub(crate) async fn project_with_cache(
    state: &AppState,
    body: &str,
    cache: &mut SweepCache,
) -> AppResult<()> {
    let event: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let name = event["name"].as_str().unwrap_or("");
    if name != "thread.updated" && name != "thread.activity" {
        return Ok(());
    }
    // The Slack conversation a thread started from gets its review-worthy activity first. Its
    // failure still waits for the next sweep, but it never keeps this thread out of the sync
    // channel.
    let mut transient_error: Option<AppError> = None;
    if let Err(error) =
        super::origin_mirror::project(state, &event, &mut cache.uploads_failing).await
    {
        tracing::warn!(%error, "origin conversation post failed; will retry next sweep");
        transient_error = Some(error);
    }
    let data = &event["data"];
    let Some(thread_id) = data["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return transient_error.map_or(Ok(()), Err);
    };
    // A pull request's merge is thread activity, and its close names no change at all.
    if ((name == "thread.activity" && data["change"] == "change") || data["change"].is_null())
        && let Err(error) = super::notice::settle(state, thread_id).await
    {
        tracing::warn!(%error, thread = %thread_id, "delivery card not settled; will retry next sweep");
        transient_error = Some(error);
    }
    let Some(record) = sqlx::query(&format!(
        "SELECT t.title, t.phase, r.org_id, r.project_id, \
                r.data->'backend'->'summary'->>'status' AS execution_status, \
                p.name AS project_name, \
                (SELECT count(*) FROM projects op WHERE op.org_id=r.org_id AND op.archived_at IS NULL) > 1 AS multi_project, \
                cu.name AS creator_name, \
                w.state AS work_state, \
                (SELECT e.sandbox_wait FROM team_delivery_environments e WHERE e.thread_id=r.id AND (e.phase='requested' OR (e.phase='suspended' AND e.wake_requested_at IS NOT NULL))) AS sandbox_wait, \
                COALESCE(k.state = 'closed', false) AS is_closed, \
                k.reason AS closed_as, \
                EXISTS( \
                    SELECT 1 FROM thread_activity j \
                    WHERE j.thread_id=r.id \
                      AND j.kind='joined' \
                      AND {live} \
                      AND (w.updated_at IS NULL OR j.created_at > w.updated_at) \
                ) AS rejoined \
         FROM resources r \
         JOIN workspace_threads t ON t.id=r.id \
         LEFT JOIN projects p ON p.id=r.project_id \
         LEFT JOIN team_work w ON w.thread_id=r.id \
         LEFT JOIN thread_closures k ON k.thread_id=r.id \
         LEFT JOIN users cu ON cu.id=COALESCE(w.actor_id, r.creator_id) \
         WHERE r.id=$1",
        live = crate::team_work::attention::LIVE_JOIN,
    ))
    .bind(thread_id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return transient_error.map_or(Ok(()), Err);
    };
    let title: String = record.get("title");
    let phase: String = record.get("phase");
    let execution_status: Option<String> = record.get("execution_status");
    let org: Uuid = record.get("org_id");
    let project_id: Option<Uuid> = record.get("project_id");
    let project_name: Option<String> = record.get("project_name");
    let multi_project: bool = record.get("multi_project");
    let creator_name: Option<String> = record.get("creator_name");
    let work_state: Option<String> = record.get("work_state");
    let is_closed: bool = record.get("is_closed");
    let closed_as = record
        .get::<Option<&str>, _>("closed_as")
        .map(crate::team_work::status::CloseReason::parse);
    let rejoined: bool = record.get("rejoined");
    let done = crate::team_work::status::is_thread_done(
        &state.pool,
        thread_id,
        &phase,
        execution_status.as_deref(),
    )
    .await?;
    let event_change = (name == "thread.updated")
        .then(|| data["change"].as_str().map(str::to_owned))
        .flatten();
    let raw_event_state = (name == "thread.updated")
        .then(|| data["state"].as_str().map(str::to_owned))
        .flatten()
        .or(work_state.clone());
    // A live local-session join newer than completed team_work (or a more_coming / open-change
    // hold that keeps status::derive out of Done) reopens the thread to Working across subsequent
    // comments, media, and renames until its raised change settles.
    let event_state = if (rejoined || (work_state.as_deref() == Some("completed") && !done))
        && raw_event_state.as_deref() == Some("completed")
        && !matches!(event_change.as_deref(), Some("completed" | "merged"))
    {
        None
    } else {
        raw_event_state
    };
    // A session that joined after the work completed keeps the thread Working.
    let in_review = (!rejoined || event_state.as_deref() == Some("completed"))
        && crate::team_work::attention::completed_with_open_change(&state.pool, thread_id).await?;
    let waiting_on = load_waiting_on(
        &state.pool,
        thread_id,
        &event,
        is_closed,
        event_state.as_deref(),
    )
    .await;
    let meta = ParentMeta {
        sandbox_wait: record.get("sandbox_wait"),
        project_name: multi_project.then_some(project_name).flatten(),
        starter: creator_name,
        state: event_state,
        waiting_on,
        closed: is_closed || phase == "closed",
        closed_as,
        done,
        in_review,
        change: event_change,
    };
    let public_origin = super::public_origin(state);
    let self_url = thread_url_for_origin(&public_origin, thread_id);
    let effective_phase = if meta.closed {
        "closed"
    } else {
        phase.as_str()
    };
    let card = channel_parent_card(&title, effective_phase, &self_url, &meta);
    let installs = sqlx::query(
        "SELECT id, thread_list_channel FROM chat_installs \
         WHERE org_id=$1 AND provider='slack' AND revoked_at IS NULL \
           AND (thread_list_channel IS NOT NULL \
                OR EXISTS(SELECT 1 FROM slack_thread_list_project_channels pc \
                          JOIN projects p ON p.id=pc.project_id AND p.archived_at IS NULL \
                          WHERE pc.install_id=chat_installs.id AND pc.channel_id IS NOT NULL))",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    for row in installs {
        let install_id: Uuid = row.get("id");
        let default_channel: Option<String> = row.get("thread_list_channel");
        let Some(install) = super::install(state, install_id).await? else {
            continue;
        };
        setup::recheck_refused_token(state, &install).await;
        let Some(list_channel) = resolve_channel_for_project(
            &state.pool,
            install.id,
            default_channel.as_deref(),
            project_id,
        )
        .await?
        else {
            continue;
        };
        if let Err(error) = show_in_list_with_cache(
            state,
            &install,
            &list_channel,
            thread_id,
            project_id,
            &title,
            effective_phase,
            &self_url,
            &card,
            &event,
            cache,
        )
        .await
        {
            // One install must not stop the others. A dead channel or revoked token is skipped
            // so it never wedges the sweep. A transient Slack failure returns Err so the sweep
            // leaves the observation and cursor uncommitted in Postgres and retries durably;
            // `slack_thread_list_rows` and `slack_thread_list_events` keep retries idempotent.
            if is_permanent_list_error(&error) {
                tracing::warn!(%error, install = %install.id, "thread list skipped a post");
                setup::note_refused_token(&state.pool, install.id, &error).await;
            } else {
                tracing::warn!(%error, install = %install.id, "thread list delivery failed transiently; will retry next sweep");
                if transient_error.is_none() {
                    transient_error = Some(error);
                }
            }
        }
    }
    if let Some(error) = transient_error {
        return Err(error);
    }
    Ok(())
}

/// What Channel routing says in place of Slack's raw refusal once the install's token is
/// refused, with the Slack Settings link where an admin reconnects.
fn refused_token_note(origin: &str) -> String {
    format!(
        "Slack no longer accepts this app. Reinstall it in Slack, then choose Replace credentials in Slack Settings: {}",
        crate::system_mcp::links::SettingsPage::OrganizationAgents
            .url(origin.trim_end_matches('/'))
    )
}

/// Slack errors that will not clear on a retry and must not wedge the durable sweep cursor.
pub(crate) fn is_permanent_list_error(error: &AppError) -> bool {
    let text = error.to_string();
    posting_problem(&text).is_some()
        || super::slack::api::lost_thread(error)
        || text.contains("invalid_auth")
        || text.contains("account_inactive")
        || text.contains("token_revoked")
        || text.contains("missing_scope")
        || FINAL_POST_REFUSALS.iter().any(|code| text.contains(code))
}

/// `chat.postMessage` refusals that an install cannot expect to clear by retrying: the workspace
/// revoked what the app may do, or its token, so every sweep would fail the same way. `restricted_action`
/// covers its channel and thread variants. `ratelimited`, `service_unavailable`, `internal_error` and
/// `org_login_required` are absent on purpose: those clear, so they keep the sweep's retry.
/// https://docs.slack.dev/reference/methods/chat.postMessage/
const FINAL_POST_REFUSALS: [&str; 9] = [
    "no_permission",
    "restricted_action",
    "posting_to_channel_denied",
    "ekm_access_denied",
    "messages_tab_disabled",
    "token_expired",
    "not_authed",
    "not_allowed_token_type",
    "team_access_not_granted",
];

#[allow(clippy::too_many_arguments)]
#[derive(Debug, PartialEq)]
enum ReplyKind {
    RawMrkdwn,
    Standard,
    /// Pre-formatted Slack comment reply with optional Block Kit blocks (e.g. native `table`
    /// block + sections + images) and a pre-formatted Slack `mrkdwn` fallback.
    Formatted {
        blocks: Vec<Value>,
    },
    GroupedImages {
        actor_key: String,
        actor_name: String,
    },
}

/// A thread video item that can be uploaded natively to Slack (`files:write`, manifest v9+).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VideoRef {
    pub(crate) id: Uuid,
    pub(crate) caption: String,
}

#[derive(Debug)]
struct Reply {
    text: String,
    fallback_text: String,
    images: Vec<super::media::Image>,
    videos: Vec<VideoRef>,
    mirrored_media_ids: Vec<Uuid>,
    actor_name: String,
    video_only: bool,
    native_images: bool,
    key: String,
    kind: ReplyKind,
}

fn build_activity_reply(
    event: &Value,
    public: &str,
    project_id: Option<Uuid>,
    images: Vec<super::media::Image>,
    other: &str,
) -> Option<Reply> {
    build_activity_reply_with_videos(event, public, project_id, images, Vec::new(), other)
}

fn build_activity_reply_with_videos(
    event: &Value,
    public: &str,
    project_id: Option<Uuid>,
    images: Vec<super::media::Image>,
    videos: Vec<VideoRef>,
    other: &str,
) -> Option<Reply> {
    let (actor_key, actor_name) = activity_actor(&event["data"]);
    if videos.is_empty() && is_image_only_upload(&event["data"], &images, other) {
        return Some(Reply {
            text: String::new(),
            fallback_text: String::new(),
            images,
            videos: Vec::new(),
            mirrored_media_ids: Vec::new(),
            actor_name: actor_name.clone(),
            video_only: false,
            native_images: false,
            key: activity_key(event),
            kind: ReplyKind::GroupedImages {
                actor_key,
                actor_name,
            },
        });
    }
    let video_only = is_video_only_upload(&event["data"], &images, &videos, other);
    if let Some(body) = event["data"]["body"]
        .as_str()
        .map(str::trim)
        .filter(|body| !body.is_empty())
    {
        let rendered =
            linked_activity_comment_rendered(&event["data"], public, project_id, &images, other)
                .unwrap_or_else(|| {
                    let attribution = event["data"]["line"]
                        .as_str()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(|line| strip_inline_image_caption(line, &images));
                    super::slack::markdown::format_comment_for_slack(
                        attribution.as_deref(),
                        body,
                        &images,
                        other,
                    )
                });
        let fallback_media_links = fallback_reply_text(public, "", &images, "");
        let mut fallback_text = rendered.fallback_mrkdwn.clone();
        if !fallback_media_links.is_empty() {
            fallback_text.push_str(&super::slack::markdown::gfm_to_slack_mrkdwn(
                &fallback_media_links,
            ));
        }
        return Some(Reply {
            text: rendered.fallback_mrkdwn,
            fallback_text,
            images,
            videos,
            mirrored_media_ids: Vec::new(),
            actor_name,
            video_only,
            native_images: false,
            key: activity_key(event),
            kind: ReplyKind::Formatted {
                blocks: rendered.blocks.unwrap_or_default(),
            },
        });
    }
    if images.is_empty()
        && videos.is_empty()
        && other.is_empty()
        && let Some(formatted) = change_activity_mrkdwn(&event["data"], public, project_id)
            .or_else(|| proposal_decision_activity_mrkdwn(&event["data"], public, project_id))
            .or_else(|| overlap_activity_mrkdwn(&event["data"], public))
    {
        return Some(Reply {
            fallback_text: formatted.clone(),
            text: formatted,
            images: Vec::new(),
            videos: Vec::new(),
            mirrored_media_ids: Vec::new(),
            actor_name,
            video_only: false,
            native_images: false,
            key: activity_key(event),
            kind: ReplyKind::RawMrkdwn,
        });
    }
    let raw_fallback_line = transcript_line(&event["data"])?;
    let raw_inline_line = inline_transcript_line(&event["data"], &images)
        .unwrap_or_else(|| raw_fallback_line.clone());
    // Why a delivery ended can name the Settings pages that repair it. `slack_safe` breaks every
    // link, so ours are added after it.
    let ended = event["data"]["change"] == "outcome";
    let line = |raw: &str| {
        let safe = fit_slack(&slack_safe(raw), SLACK_FIT);
        if ended {
            crate::system_mcp::links::linkify_settings(&safe, public)
        } else {
            safe
        }
    };
    let inline_line = line(&raw_inline_line);
    let fallback_line = line(&raw_fallback_line);
    // Inline images render as Slack image blocks with their caption in `image.title`
    // directly above the image preview (not repeated in the section body); `fallback_text`
    // keeps permanent links if Slack refuses the blocks or text is too long.
    let inline_text = reply_text(&inline_line, other);
    let fallback_text = fallback_reply_text(public, &fallback_line, &images, other);
    Some(Reply {
        text: inline_text,
        fallback_text,
        images,
        videos,
        mirrored_media_ids: Vec::new(),
        actor_name,
        video_only,
        native_images: false,
        key: activity_key(event),
        kind: ReplyKind::Standard,
    })
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
async fn show_in_list(
    state: &AppState,
    install: &super::Install,
    list_channel: &str,
    thread_id: Uuid,
    project_id: Option<Uuid>,
    title: &str,
    phase: &str,
    self_url: &str,
    card: &super::thread_card::ThreadCard,
    event: &Value,
) -> AppResult<()> {
    show_in_list_with_cache(
        state,
        install,
        list_channel,
        thread_id,
        project_id,
        title,
        phase,
        self_url,
        card,
        event,
        &mut SweepCache::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn show_in_list_with_cache(
    state: &AppState,
    install: &super::Install,
    list_channel: &str,
    thread_id: Uuid,
    project_id: Option<Uuid>,
    title: &str,
    phase: &str,
    self_url: &str,
    card: &super::thread_card::ThreadCard,
    event: &Value,
    cache: &mut SweepCache,
) -> AppResult<()> {
    let is_activity = posts_transcript(event["name"].as_str().unwrap_or(""));
    if is_activity {
        let change = event["data"]["change"].as_str().unwrap_or("");
        if !mirrors_timeline_event(change, &event["data"]["data"]) {
            return Ok(());
        }
    }
    if let Some(stop) = cache.channel_stopped(install, list_channel).await? {
        tracing::info!(
            problem = stop.reason.settings_problem(),
            reason = stop.reason.key(),
            "thread list is not posting"
        );
        notify_admins_channel_stopped(state, install, list_channel, &stop).await;
        return Ok(());
    }
    clear_stop_notices(&state.pool, install.id, list_channel).await?;
    // The private channel is the audience. Read access matters when someone replies,
    // not when this parent is posted. A public channel already stopped above.
    let hash = card.render_hash();
    let (existing, origin_channel, origin_thread, mut parent_ts) = {
        let key = (install.id, thread_id);
        if cache.card_locks_busy.contains(&key) {
            return Err(card_lock_busy());
        }
        // Most events (comments, media, an unchanged card) write no card: read the row first
        // and take the lock only to post or edit it, then read the row again under the lock.
        // Without the lock the row read here decides `Same` below, so nothing is written.
        let unlocked = row(&state.pool, install.id, thread_id).await?;
        let writes = opens_parent(phase, unlocked.is_some())
            && !matches!(
                parent_write(
                    unlocked.as_ref().map(|stored| stored.channel_id.as_str()),
                    unlocked.as_ref().map(|stored| stored.parent_ts.as_str()),
                    unlocked
                        .as_ref()
                        .map(|stored| stored.parent_body_hash.as_str()),
                    list_channel,
                    &hash,
                ),
                ParentWrite::Same(_)
            );
        let _guard = if writes {
            let Some(guard) =
                lock_parent_write(state, install.id, thread_id, cache.card_lock_wait).await?
            else {
                cache.card_locks_busy.insert(key);
                return Err(card_lock_busy());
            };
            Some(guard)
        } else {
            None
        };
        let existing = if writes {
            row(&state.pool, install.id, thread_id).await?
        } else {
            unlocked
        };
        if !opens_parent(phase, existing.is_some()) {
            return Ok(());
        }
        if existing
            .as_ref()
            .is_none_or(|stored| stored.channel_id != list_channel)
            && origin_in_list_channel(&state.pool, install.id, thread_id, list_channel)
                .await?
                .is_some()
        {
            // When this thread's canonical Slack origin is already a top-level thread in this
            // same two-way sync channel, keep it on that single Slack thread (via `notice`,
            // `origin_mirror`, and `origin_reply`) instead of posting a duplicate top-level card.
            return Ok(());
        }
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
        if is_activity
            && copies_activity(origin_channel.as_deref(), list_channel)
            && event["data"]["change"].as_str() == Some("media")
        {
            let key = activity_key(event);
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
            let event_media = event_media_ids(&event["data"]);
            if !event_media.is_empty() {
                let already_mirrored = already_mirrored_list_media(
                    &state.pool,
                    install.id,
                    thread_id,
                    list_channel,
                    &event_media,
                )
                .await?;
                let covered_by_comment =
                    media_covered_by_comment(&state.pool, install.id, thread_id, &event_media, "")
                        .await?;
                if event_media
                    .iter()
                    .all(|id| already_mirrored.contains(id) || covered_by_comment.contains(id))
                {
                    remember_event(&state.pool, install.id, thread_id, &key).await?;
                    return Ok(());
                }
            }
        }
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
                let edited = update_parent_card(install, list_channel, ts, card).await?;
                if edited {
                    upsert_row(&state.pool, install.id, thread_id, list_channel, ts, &hash).await?;
                    ts.to_owned()
                } else {
                    fresh_parent(state, install, list_channel, thread_id, card, &hash).await?
                }
            }
            ParentWrite::Post => {
                fresh_parent(state, install, list_channel, thread_id, card, &hash).await?
            }
        };
        (existing, origin_channel, origin_thread, parent_ts)
    };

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

    let mut active_media_group = existing.and_then(|stored| {
        (stored.channel_id == list_channel && stored.parent_ts == parent_ts)
            .then_some(stored.last_media_group)
            .flatten()
    });

    let public = super::public_origin(state);
    let mut replies: Vec<Reply> = Vec::new();
    if is_activity {
        if !super::audience::may_copy_entry(state, install, list_channel, thread_id, &event["data"])
            .await
        {
            return Ok(());
        }
        let key = activity_key(event);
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
        let event_media = event_media_ids(&event["data"]);
        let change = event["data"]["change"].as_str().unwrap_or("");
        let already_mirrored = if change == "media" {
            already_mirrored_list_media(
                &state.pool,
                install.id,
                thread_id,
                list_channel,
                &event_media,
            )
            .await?
        } else {
            already_mirrored_standalone_list_media(
                &state.pool,
                install.id,
                thread_id,
                list_channel,
                &event_media,
            )
            .await?
        };
        let (mut images, mut videos, mut other) =
            activity_images(state, install, &event["data"]).await;
        let had_media = !images.is_empty() || !videos.is_empty() || !event_media.is_empty();
        if !already_mirrored.is_empty() {
            images.retain(|img| {
                img.media_id
                    .is_none_or(|id| !already_mirrored.contains(&id))
            });
            videos.retain(|video| !already_mirrored.contains(&video.id));
            let has_body = event["data"]["body"]
                .as_str()
                .is_some_and(|body| !body.trim().is_empty());
            if !has_body
                && had_media
                && images.is_empty()
                && videos.is_empty()
                && !event_media.is_empty()
                && event_media.iter().all(|id| already_mirrored.contains(id))
            {
                remember_event(&state.pool, install.id, thread_id, &key).await?;
                return Ok(());
            }
        }
        // Videos never go into Slack as files: Slack keeps each one in the workspace's storage,
        // tens of MB apiece. A video posts as its caption and a link to the thread page, where
        // it plays.
        other.push_str(&video_fallback_links(&public, thread_id, &videos));
        let not_uploaded = if images.is_empty() {
            None
        } else {
            pictures::not_uploaded(install, list_channel).await
        };
        pictures::set_links(install.id, &public, &mut images, not_uploaded);
        let other = slack_member_urls(&public, &other);
        let Some(mut reply) = build_activity_reply(event, &public, project_id, images, &other)
        else {
            return Ok(());
        };
        reply.native_images = not_uploaded.is_none() && !reply.images.is_empty();
        reply.mirrored_media_ids = event_media
            .into_iter()
            .filter(|id| !already_mirrored.contains(id))
            .collect();
        replies.push(reply);
    } else if event["data"]["change"].as_str() == Some("question") {
        let Some(questions) = event["data"]["questions"].as_array() else {
            return Ok(());
        };
        for question in questions {
            let Some(q_text) = question["question"].as_str() else {
                continue;
            };
            let recipient_name = if let Some(name) = question["respondentName"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                Some(name.to_owned())
            } else if let Some(respondent_id) = question["respondentId"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
            {
                user_name(&state.pool, respondent_id).await
            } else {
                None
            };
            let structured_options: Vec<String> = question["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|opt| {
                    opt.as_str()
                        .or_else(|| opt["label"].as_str())
                        .map(str::to_owned)
                })
                .collect();
            let Some(formatted) = format_question_reply(
                q_text,
                &structured_options,
                recipient_name.as_deref(),
                self_url,
                thread_id,
            ) else {
                continue;
            };
            let key = question_reply_key(question, thread_id);
            replies.push(Reply {
                fallback_text: formatted.clone(),
                text: formatted,
                images: Vec::new(),
                videos: Vec::new(),
                mirrored_media_ids: Vec::new(),
                actor_name: String::new(),
                video_only: false,
                native_images: false,
                key,
                kind: ReplyKind::RawMrkdwn,
            });
        }
    } else if let Some(status) = status_reply_line(title, &event["data"]) {
        let key = status_reply_key(&status);
        let line = fit_slack(
            &format_mrkdwn_with_links(&status, self_url, thread_id),
            SLACK_FIT,
        );
        replies.push(Reply {
            fallback_text: line.clone(),
            text: line,
            images: Vec::new(),
            videos: Vec::new(),
            mirrored_media_ids: Vec::new(),
            actor_name: String::new(),
            video_only: false,
            native_images: false,
            key,
            kind: ReplyKind::RawMrkdwn,
        });
    }

    if replies.is_empty() {
        return Ok(());
    }
    for mut reply in replies {
        let already: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM slack_thread_list_events \
             WHERE install_id=$1 AND resource_id=$2 AND event_key=$3",
        )
        .bind(install.id)
        .bind(thread_id)
        .bind(&reply.key)
        .fetch_optional(&state.pool)
        .await?;
        if already.is_some() {
            continue;
        }
        match reply.kind {
            ReplyKind::GroupedImages {
                actor_key,
                actor_name,
            } => {
                if reply.native_images {
                    let header = grouped_image_header(&actor_name, reply.images.len());
                    match upload_images_to_thread(
                        state,
                        install,
                        list_channel,
                        thread_id,
                        Some((card, &hash)),
                        &mut parent_ts,
                        &header,
                        &reply.images,
                        &mut cache.uploads_failing,
                    )
                    .await?
                    {
                        ImageUploadOutcome::Stopped => return Ok(()),
                        ImageUploadOutcome::Done {
                            uploaded_count,
                            fallback_images,
                        } => {
                            if uploaded_count > 0 {
                                clear_last_media_group(&state.pool, install.id, thread_id).await?;
                                active_media_group = None;
                            }
                            if !fallback_images.is_empty() {
                                let stopped = send_grouped_images(
                                    state,
                                    install,
                                    list_channel,
                                    thread_id,
                                    card,
                                    &hash,
                                    &public,
                                    &mut parent_ts,
                                    &mut active_media_group,
                                    &actor_key,
                                    &actor_name,
                                    &fallback_images,
                                )
                                .await?;
                                if stopped {
                                    return Ok(());
                                }
                            }
                        }
                    }
                } else {
                    let stopped = send_grouped_images(
                        state,
                        install,
                        list_channel,
                        thread_id,
                        card,
                        &hash,
                        &public,
                        &mut parent_ts,
                        &mut active_media_group,
                        &actor_key,
                        &actor_name,
                        &reply.images,
                    )
                    .await?;
                    if stopped {
                        return Ok(());
                    }
                }
            }
            ReplyKind::RawMrkdwn | ReplyKind::Standard | ReplyKind::Formatted { .. } => {
                let raw_mrkdwn = matches!(reply.kind, ReplyKind::RawMrkdwn);
                let mut post_images = reply.images;
                let mut delivered_comment = false;
                if !raw_mrkdwn && reply.native_images && !post_images.is_empty() {
                    let initial_comment = native_image_initial_comment(&reply.kind, &reply.text);
                    match upload_images_to_thread(
                        state,
                        install,
                        list_channel,
                        thread_id,
                        Some((card, &hash)),
                        &mut parent_ts,
                        &initial_comment,
                        &post_images,
                        &mut cache.uploads_failing,
                    )
                    .await?
                    {
                        ImageUploadOutcome::Stopped => return Ok(()),
                        ImageUploadOutcome::Done {
                            uploaded_count,
                            fallback_images,
                        } => {
                            post_images = fallback_images;
                            if uploaded_count > 0 {
                                delivered_comment = true;
                                if !post_images.is_empty() {
                                    let header =
                                        grouped_image_header(&reply.actor_name, post_images.len());
                                    let fallback =
                                        fallback_reply_text(&public, &header, &post_images, "");
                                    let fallback_ts = match post_reply(
                                        install,
                                        list_channel,
                                        &parent_ts,
                                        &header,
                                        &fallback,
                                        &post_images,
                                    )
                                    .await
                                    {
                                        Ok(ts) => ts,
                                        Err(error) if super::slack::api::lost_thread(&error) => {
                                            parent_ts = fresh_parent(
                                                state,
                                                install,
                                                list_channel,
                                                thread_id,
                                                card,
                                                &hash,
                                            )
                                            .await?;
                                            post_reply(
                                                install,
                                                list_channel,
                                                &parent_ts,
                                                &header,
                                                &fallback,
                                                &post_images,
                                            )
                                            .await?
                                        }
                                        Err(error)
                                            if posting_problem(&error.to_string()).is_some() =>
                                        {
                                            tracing::warn!(%error, "thread list stopped posting");
                                            return Ok(());
                                        }
                                        Err(error) => return Err(error),
                                    };
                                    record_mirrored_images(
                                        &state.pool,
                                        install.id,
                                        thread_id,
                                        list_channel,
                                        &fallback_ts,
                                        true,
                                        None,
                                        Some(&reply.actor_name),
                                        &post_images,
                                    )
                                    .await?;
                                }
                            }
                        }
                    }
                }
                // An upload that failed leaves links that do not end, in the blocks too.
                if reply.native_images
                    && let ReplyKind::Formatted { blocks } = &mut reply.kind
                {
                    blocks.retain(|block| block["type"] != json!("image"));
                    blocks.extend(post_images.iter().map(super::slack::image_block));
                }
                let formatted_blocks = match &reply.kind {
                    ReplyKind::Formatted { blocks } => Some(blocks.as_slice()),
                    _ => None,
                };
                if !delivered_comment && !(reply.video_only && !reply.videos.is_empty()) {
                    let send: AppResult<Option<String>> = if raw_mrkdwn {
                        super::slack::api::post_in_thread_raw_mrkdwn(
                            &install.token,
                            list_channel,
                            &parent_ts,
                            &reply.text,
                        )
                        .await
                        .map(|()| None)
                    } else if let Some(blocks) = formatted_blocks {
                        post_formatted_reply(
                            install,
                            list_channel,
                            &parent_ts,
                            &reply.text,
                            &reply.fallback_text,
                            blocks,
                        )
                        .await
                        .map(Some)
                    } else {
                        post_reply(
                            install,
                            list_channel,
                            &parent_ts,
                            &reply.text,
                            &reply.fallback_text,
                            &post_images,
                        )
                        .await
                        .map(Some)
                    };
                    let posted_ts = match send {
                        Ok(ts) => ts,
                        Err(error) => {
                            if super::slack::api::lost_thread(&error) {
                                // The parent is gone. One new parent, then the reply under it. Not again.
                                parent_ts = fresh_parent(
                                    state,
                                    install,
                                    list_channel,
                                    thread_id,
                                    card,
                                    &hash,
                                )
                                .await?;
                                if raw_mrkdwn {
                                    super::slack::api::post_in_thread_raw_mrkdwn(
                                        &install.token,
                                        list_channel,
                                        &parent_ts,
                                        &reply.text,
                                    )
                                    .await?;
                                    None
                                } else if let Some(blocks) = formatted_blocks {
                                    Some(
                                        post_formatted_reply(
                                            install,
                                            list_channel,
                                            &parent_ts,
                                            &reply.text,
                                            &reply.fallback_text,
                                            blocks,
                                        )
                                        .await?,
                                    )
                                } else {
                                    Some(
                                        post_reply(
                                            install,
                                            list_channel,
                                            &parent_ts,
                                            &reply.text,
                                            &reply.fallback_text,
                                            &post_images,
                                        )
                                        .await?,
                                    )
                                }
                            } else if posting_problem(&error.to_string()).is_some() {
                                tracing::warn!(%error, "thread list stopped posting");
                                return Ok(());
                            } else {
                                return Err(error);
                            }
                        }
                    };
                    if let Some(ts) = posted_ts
                        && !post_images.is_empty()
                    {
                        record_mirrored_images(
                            &state.pool,
                            install.id,
                            thread_id,
                            list_channel,
                            &ts,
                            false,
                            Some(&reply.text),
                            None,
                            &post_images,
                        )
                        .await?;
                    }
                }
                clear_last_media_group(&state.pool, install.id, thread_id).await?;
                active_media_group = None;
            }
        }
        remember_event(&state.pool, install.id, thread_id, &reply.key).await?;
        let is_standalone_media = is_activity && event["data"]["change"].as_str() == Some("media");
        for media_id in &reply.mirrored_media_ids {
            remember_event(
                &state.pool,
                install.id,
                thread_id,
                &list_media_event_key(list_channel, *media_id),
            )
            .await?;
            if is_standalone_media {
                remember_event(
                    &state.pool,
                    install.id,
                    thread_id,
                    &standalone_list_media_event_key(list_channel, *media_id),
                )
                .await?;
            }
        }
    }
    Ok(())
}

/// Whether a `thread.activity` event is an image-only upload (no body text, no videos/files,
/// at least one inline image) that should collapse into the consecutive-image reply group.
pub(crate) fn is_image_only_upload(
    data: &Value,
    images: &[super::media::Image],
    other: &str,
) -> bool {
    if images.is_empty() || !other.is_empty() {
        return false;
    }
    let has_body = data["body"]
        .as_str()
        .is_some_and(|body| !body.trim().is_empty());
    if has_body {
        return false;
    }
    match data["change"].as_str().unwrap_or("") {
        "media" => true,
        "comment" | "" => data["about"].is_null(),
        _ => false,
    }
}

/// Whether a `thread.activity` event is a video-only upload (no body text, no inline images,
/// no other non-video links, and at least one video to upload natively).
fn is_video_only_upload(
    data: &Value,
    images: &[super::media::Image],
    videos: &[VideoRef],
    other: &str,
) -> bool {
    if videos.is_empty() || !images.is_empty() || !other.is_empty() {
        return false;
    }
    let has_body = data["body"]
        .as_str()
        .is_some_and(|body| !body.trim().is_empty());
    if has_body {
        return false;
    }
    match data["change"].as_str().unwrap_or("") {
        "media" => true,
        "comment" | "" => data["about"].is_null(),
        _ => false,
    }
}

/// Link lines for videos, which never go into Slack as files: each opens the thread page,
/// where the video plays after sign-in.
pub(crate) fn video_fallback_links(origin: &str, thread_id: Uuid, videos: &[VideoRef]) -> String {
    let url = thread_url_for_origin(origin, thread_id);
    let mut out = String::new();
    for video in videos {
        let label = video.caption.trim();
        let label = if label.is_empty() { "Video" } else { label };
        out.push('\n');
        out.push_str(&slack_media_link(&url, label, "Video"));
    }
    out
}

/// Whether `media_id` is still actively attached to `thread_id` and ready.
async fn is_media_active_on_thread(
    pool: &PgPool,
    thread_id: Uuid,
    media_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(\
             SELECT 1 FROM media_attachments a \
             JOIN media m ON m.id = a.media_id \
             WHERE a.target_kind = 'thread' \
               AND a.target_id = $1 \
               AND a.media_id = $2 \
               AND a.removed_at IS NULL \
               AND m.state = 'ready'\
         )",
    )
    .bind(thread_id.to_string())
    .bind(media_id)
    .fetch_one(pool)
    .await?)
}

/// Records a natively uploaded Slack image file in `slack_thread_list_media`, cleaning up the Slack file
/// best-effort if the DB insert fails or if `media::detach` committed concurrently while the
/// upload was in flight.
async fn persist_or_cleanup_uploaded_file(
    state: &AppState,
    install: &super::Install,
    thread_id: Uuid,
    media_id: Uuid,
    list_channel: &str,
    slack_file_id: &str,
) -> AppResult<()> {
    if let Err(db_err) = record_mirrored_file(
        &state.pool,
        install.id,
        thread_id,
        media_id,
        list_channel,
        slack_file_id,
    )
    .await
    {
        if let Err(cleanup_err) =
            super::slack::api::delete_file(&install.token, slack_file_id).await
        {
            tracing::warn!(
                %cleanup_err,
                %db_err,
                file_id = slack_file_id,
                %thread_id,
                %media_id,
                "failed to delete orphaned Slack file after slack_thread_list_media insert error"
            );
        }
        return Err(db_err);
    }
    match is_media_active_on_thread(&state.pool, thread_id, media_id).await {
        Ok(true) => {}
        Ok(false) => {
            cleanup_mirrored_media(state, thread_id, media_id).await;
        }
        Err(error) => {
            tracing::warn!(
                %error,
                file_id = slack_file_id,
                %thread_id,
                %media_id,
                "failed to recheck video attachment after upload; continuing"
            );
        }
    }
    Ok(())
}

/// Safe per-message file batch size for `files.completeUploadExternal`.
const MAX_EXTERNAL_FILES_PER_MESSAGE: usize = 10;

/// Maximum image size uploaded natively to Slack (a larger image posts as a sign-in link).
const MAX_SLACK_IMAGE_UPLOAD_BYTES: u64 = 20 << 20;

/// Builds a Slack-safe filename for a natively uploaded image with its extension.
fn image_filename(caption: &str, id: Uuid, extension: &str) -> String {
    let first_line = caption.lines().next().unwrap_or("").trim();
    let stem = first_line
        .strip_suffix(&format!(".{extension}"))
        .or_else(|| first_line.strip_suffix(&format!(".{}", extension.to_ascii_uppercase())))
        .unwrap_or(first_line);
    let mut slug = String::with_capacity(48);
    let mut last_dash = false;
    for ch in stem.chars() {
        if slug.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        let short = &id.simple().to_string()[..8];
        format!("image-{short}.{extension}")
    } else {
        format!("{slug}.{extension}")
    }
}

/// Single-line title for a natively uploaded image in `files.completeUploadExternal`.
fn image_title(caption: &str) -> String {
    let line: String = caption
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    let line = line.trim();
    if line.is_empty() {
        "Image".to_owned()
    } else {
        line.to_owned()
    }
}

/// How often one image is sent to Slack before its message goes out with a link instead.
const UPLOAD_TRIES: u32 = 3;
const UPLOAD_RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

struct StagedImage {
    media_id: Uuid,
    file_id: String,
    title: String,
    original: super::media::Image,
}

pub(super) enum ImageUploadOutcome {
    Stopped,
    Done {
        uploaded_count: usize,
        fallback_images: Vec<super::media::Image>,
    },
}

async fn cleanup_staged_files(token: &str, staged: &[StagedImage]) {
    for item in staged {
        if let Err(error) = super::slack::api::delete_file(token, &item.file_id).await {
            tracing::warn!(
                %error,
                file_id = %item.file_id,
                media = %item.media_id,
                "failed to clean up staged Slack image file"
            );
        }
    }
}

async fn stage_image_for_slack(
    state: &AppState,
    install: &super::Install,
    image: &super::media::Image,
) -> AppResult<StagedImage> {
    let media_id = image.media_id.ok_or_else(|| {
        AppError::Unavailable("Image is missing a Hamster media id for native upload.".into())
    })?;
    let item = crate::media::item(state, media_id).await?;
    if item.state != crate::media::State::Ready
        || !matches!(
            item.kind,
            crate::media::Kind::Image | crate::media::Kind::Html
        )
    {
        return Err(AppError::NotFound);
    }
    let streamed = crate::media::stream_slack_image(state, &item).await?;
    if streamed.size == 0 {
        return Err(AppError::Unavailable("Image file is empty.".into()));
    }
    if streamed.size > MAX_SLACK_IMAGE_UPLOAD_BYTES {
        return Err(AppError::Unavailable(format!(
            "Image exceeds Slack native upload limit ({} bytes).",
            streamed.size
        )));
    }
    let caption = if image.caption.trim().is_empty() {
        item.caption.as_str()
    } else {
        image.caption.as_str()
    };
    let filename = image_filename(caption, media_id, streamed.media_type.extension());
    let title = image_title(caption);
    let alt_txt = (!caption.trim().is_empty()).then_some(caption.trim());
    let file_id = super::slack::api::stage_external_file(
        &install.token,
        &super::slack::api::StagedUpload {
            filename: &filename,
            content_type: streamed.media_type.as_str(),
            length: streamed.size,
            alt_txt,
        },
        streamed.stream,
    )
    .await?;
    Ok(StagedImage {
        media_id,
        file_id,
        title,
        original: image.clone(),
    })
}

/// Uploads one or more thread images natively into a Slack 2-way sync thread via
/// `files.getUploadURLExternal` + streamed binary `POST` + batched `files.completeUploadExternal`
/// (up to [`MAX_EXTERNAL_FILES_PER_MESSAGE`] files per call). Preserves ordering, captions, and
/// `initial_comment`; skips already-detached images and cleans up orphans on DB or Slack errors.
/// An image whose upload fails is tried again, then returned in `fallback_images` with a sign-in
/// link that does not end. [`pictures::repair`] adds the picture to that message later.
/// `parent` is the card to post again when Slack lost the thread; a thread that started in Slack
/// has none.
#[allow(clippy::too_many_arguments)]
pub(super) async fn upload_images_to_thread(
    state: &AppState,
    install: &super::Install,
    list_channel: &str,
    thread_id: Uuid,
    parent: Option<(&super::thread_card::ThreadCard, &str)>,
    parent_ts: &mut String,
    initial_comment: &str,
    images: &[super::media::Image],
    failing: &mut HashSet<Uuid>,
) -> AppResult<ImageUploadOutcome> {
    let mut staged: Vec<StagedImage> = Vec::with_capacity(images.len());
    let mut fallback_images: Vec<super::media::Image> = Vec::new();
    let mut reason = pictures::NotUploaded::UploadFailed;
    let done = |uploaded_count, fallback_images: Vec<super::media::Image>, reason| {
        if !fallback_images.is_empty() {
            pictures::record_not_uploaded(install.id, reason, fallback_images.len());
        }
        let origin = super::public_origin(state);
        ImageUploadOutcome::Done {
            uploaded_count,
            fallback_images: fallback_images
                .iter()
                .map(|image| pictures::with_lasting_link(&origin, image))
                .collect(),
        }
    };

    for (idx, image) in images.iter().enumerate() {
        if let Some(media_id) = image.media_id
            && !is_media_active_on_thread(&state.pool, thread_id, media_id).await?
        {
            continue;
        }
        if failing.contains(&install.id) {
            fallback_images.push(image.clone());
            continue;
        }
        // Slack's own calls retry inside `api::request`; sending the file does not.
        let mut attempt = 1;
        let result = loop {
            match stage_image_for_slack(state, install, image).await {
                Err(error) if attempt < UPLOAD_TRIES && !is_permanent_list_error(&error) => {
                    tracing::warn!(%error, attempt, "thread list image upload failed; trying again");
                    tokio::time::sleep(UPLOAD_RETRY_WAIT * attempt).await;
                    attempt += 1;
                }
                result => break result,
            }
        };
        match result {
            Ok(item) => staged.push(item),
            Err(error) if posting_problem(&error.to_string()).is_some() => {
                tracing::warn!(%error, "thread list stopped posting");
                cleanup_staged_files(&install.token, &staged).await;
                return Ok(ImageUploadOutcome::Stopped);
            }
            Err(error) if error.to_string().contains("missing_scope") => {
                tracing::warn!(
                    %error,
                    install = %install.id,
                    "Slack install lacks files:write for native image upload; posting sign-in links"
                );
                reason = pictures::NotUploaded::MissingScope;
                cleanup_staged_files(&install.token, &staged).await;
                for prev in staged.drain(..) {
                    fallback_images.push(prev.original);
                }
                fallback_images.extend(images[idx..].iter().cloned());
                break;
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    media = ?image.media_id,
                    "thread list native image upload failed; posting a sign-in link"
                );
                if attempt == UPLOAD_TRIES && !matches!(error, AppError::NotFound) {
                    failing.insert(install.id);
                }
                fallback_images.push(image.clone());
            }
        }
    }

    if staged.is_empty() {
        return Ok(done(0, fallback_images, reason));
    }

    let mut uploaded_count = 0usize;
    let total_chunks = staged.len().div_ceil(MAX_EXTERNAL_FILES_PER_MESSAGE);
    for chunk_idx in 0..total_chunks {
        let start = chunk_idx * MAX_EXTERNAL_FILES_PER_MESSAGE;
        let end = (start + MAX_EXTERNAL_FILES_PER_MESSAGE).min(staged.len());
        let chunk = &staged[start..end];
        let completed_files: Vec<super::slack::api::CompletedExternalFile> = chunk
            .iter()
            .map(|item| super::slack::api::CompletedExternalFile {
                id: item.file_id.clone(),
                title: item.title.clone(),
            })
            .collect();
        let comment = if chunk_idx == 0 { initial_comment } else { "" };

        let complete_res = super::slack::api::complete_external_uploads(
            &install.token,
            list_channel,
            parent_ts,
            &completed_files,
            comment,
        )
        .await;
        let final_res = match complete_res {
            Ok(()) => Ok(()),
            Err(error)
                if super::slack::api::lost_thread(&error)
                    && let Some((card, hash)) = parent =>
            {
                *parent_ts =
                    fresh_parent(state, install, list_channel, thread_id, card, hash).await?;
                super::slack::api::complete_external_uploads(
                    &install.token,
                    list_channel,
                    parent_ts,
                    &completed_files,
                    comment,
                )
                .await
            }
            Err(error) => Err(error),
        };

        match final_res {
            Ok(()) => {
                for item in chunk {
                    persist_or_cleanup_uploaded_file(
                        state,
                        install,
                        thread_id,
                        item.media_id,
                        list_channel,
                        &item.file_id,
                    )
                    .await?;
                }
                uploaded_count += chunk.len();
            }
            Err(error) if posting_problem(&error.to_string()).is_some() => {
                tracing::warn!(%error, "thread list stopped posting");
                cleanup_staged_files(&install.token, &staged[start..]).await;
                return Ok(ImageUploadOutcome::Stopped);
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    count = chunk.len(),
                    "thread list files.completeUploadExternal failed for images; posting sign-in links"
                );
                cleanup_staged_files(&install.token, &staged[start..]).await;
                for item in &staged[start..] {
                    fallback_images.push(item.original.clone());
                }
                break;
            }
        }
    }

    Ok(done(uploaded_count, fallback_images, reason))
}

/// Extracts `(actor_key, actor_display_name)` from a `thread.activity` payload for grouping
/// consecutive image-only uploads from the same person.
pub(crate) fn activity_actor(data: &Value) -> (String, String) {
    let member_id = data["by"]["memberId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let by_name = data["by"]["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let line_name = data["line"]
        .as_str()
        .and_then(|line| line.split_once(" added "))
        .map(|(prefix, _)| prefix.trim())
        .filter(|s| !s.is_empty());

    let display_name = by_name.or(line_name).unwrap_or("Someone").to_owned();
    let actor_key = member_id
        .or(by_name)
        .or(line_name)
        .unwrap_or("")
        .chars()
        .take(256)
        .collect();
    (actor_key, display_name)
}

/// Compact header for a grouped image-only Slack reply, matching Hamster's web UI grouping:
/// `<Name> shared an image` for 1 image, `<Name> shared <N> images` for 2 or more.
pub(crate) fn grouped_image_header(actor_name: &str, count: usize) -> String {
    let name = fit_slack(&slack_safe(actor_name.trim()), 200);
    let name = if name.is_empty() {
        "Someone"
    } else {
        name.as_str()
    };
    if count == 1 {
        format!("{name} shared an image")
    } else {
        format!("{name} shared {count} images")
    }
}

/// Decision for how to deliver an image-only upload under a thread-list parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MediaGroupAction {
    /// Edit the existing grouped Slack reply in place via `chat.update`.
    Update {
        ts: String,
        header: String,
        images: Vec<super::media::Image>,
    },
    /// Post a fresh Slack reply.
    Post {
        header: String,
        images: Vec<super::media::Image>,
    },
}

/// Decides whether an image-only upload from `actor_key` (`actor_name`) updates the previous
/// grouped reply in place or starts a new reply (different person, no active group, or adding
/// the new images would exceed Slack's 49-image / 50-block limit).
pub(crate) fn plan_media_group_action(
    existing: Option<&MediaGroup>,
    actor_key: &str,
    actor_name: &str,
    new_images: &[super::media::Image],
) -> MediaGroupAction {
    if let Some(group) = existing
        && !actor_key.is_empty()
        && group.actor == actor_key
        && !group.images.is_empty()
        && group.images.len() + new_images.len() <= super::slack::MAX_GROUPED_IMAGES
    {
        let mut combined = Vec::with_capacity(group.images.len() + new_images.len());
        combined.extend(group.images.iter().cloned());
        combined.extend(new_images.iter().cloned());
        let header = grouped_image_header(actor_name, combined.len());
        return MediaGroupAction::Update {
            ts: group.ts.clone(),
            header,
            images: combined,
        };
    }
    let header = grouped_image_header(actor_name, new_images.len());
    MediaGroupAction::Post {
        header,
        images: new_images.to_vec(),
    }
}

/// Posts or updates grouped image-only replies in chunks of at most [`super::slack::MAX_GROUPED_IMAGES`].
/// Returns `Ok(true)` if posting stopped due to a dead/archived channel.
#[allow(clippy::too_many_arguments)]
async fn send_grouped_images(
    state: &AppState,
    install: &super::Install,
    list_channel: &str,
    thread_id: Uuid,
    parent_card: &super::thread_card::ThreadCard,
    parent_hash: &str,
    public_origin: &str,
    parent_ts: &mut String,
    active_media_group: &mut Option<MediaGroup>,
    actor_key: &str,
    actor_name: &str,
    images: &[super::media::Image],
) -> AppResult<bool> {
    for chunk in images.chunks(super::slack::MAX_GROUPED_IMAGES) {
        let action =
            plan_media_group_action(active_media_group.as_ref(), actor_key, actor_name, chunk);
        if let MediaGroupAction::Update { ts, header, images } = action
            && let Some(blocks) = super::slack::grouped_image_blocks(&header, &images)
        {
            match super::slack::api::update_blocks(
                &install.token,
                list_channel,
                &ts,
                &header,
                blocks,
            )
            .await
            {
                Ok(true) => {
                    record_mirrored_images(
                        &state.pool,
                        install.id,
                        thread_id,
                        list_channel,
                        &ts,
                        true,
                        None,
                        Some(actor_name),
                        &images,
                    )
                    .await?;
                    set_last_media_group(
                        &state.pool,
                        install.id,
                        thread_id,
                        &ts,
                        actor_key,
                        &images,
                    )
                    .await?;
                    *active_media_group = Some(MediaGroup {
                        ts,
                        actor: actor_key.to_owned(),
                        images,
                    });
                    continue;
                }
                Ok(false) => {
                    tracing::info!(
                        ts,
                        "thread list grouped image message no longer editable; posting fresh reply"
                    );
                }
                Err(error) if posting_problem(&error.to_string()).is_some() => {
                    tracing::warn!(%error, "thread list stopped posting");
                    return Ok(true);
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        ts,
                        "thread list grouped image chat.update failed; posting fresh reply"
                    );
                }
            }
        }

        let header = grouped_image_header(actor_name, chunk.len());
        let fallback_text = fallback_reply_text(public_origin, &header, chunk, "");
        let posted = match post_grouped_image_reply(
            install,
            list_channel,
            parent_ts,
            &header,
            &fallback_text,
            chunk,
        )
        .await
        {
            Ok(posted) => posted,
            Err(error) if super::slack::api::lost_thread(&error) => {
                *parent_ts = fresh_parent(
                    state,
                    install,
                    list_channel,
                    thread_id,
                    parent_card,
                    parent_hash,
                )
                .await?;
                *active_media_group = None;
                post_grouped_image_reply(
                    install,
                    list_channel,
                    parent_ts,
                    &header,
                    &fallback_text,
                    chunk,
                )
                .await?
            }
            Err(error) if posting_problem(&error.to_string()).is_some() => {
                tracing::warn!(%error, "thread list stopped posting");
                return Ok(true);
            }
            Err(error) => return Err(error),
        };

        let (posted_ts, used_blocks) = posted;
        record_mirrored_images(
            &state.pool,
            install.id,
            thread_id,
            list_channel,
            &posted_ts,
            true,
            None,
            Some(actor_name),
            chunk,
        )
        .await?;
        if used_blocks {
            set_last_media_group(
                &state.pool,
                install.id,
                thread_id,
                &posted_ts,
                actor_key,
                chunk,
            )
            .await?;
            *active_media_group = Some(MediaGroup {
                ts: posted_ts,
                actor: actor_key.to_owned(),
                images: chunk.to_vec(),
            });
        } else {
            clear_last_media_group(&state.pool, install.id, thread_id).await?;
            *active_media_group = None;
        }
    }
    Ok(false)
}

/// Posts a grouped image-only reply using [`super::slack::grouped_image_blocks`]. Returns
/// `Ok((ts, true))` when posted with image blocks, or `Ok((ts, false))` when Slack refused the
/// blocks and the reply fell back to plain permanent links.
async fn post_grouped_image_reply(
    install: &super::Install,
    channel: &str,
    parent_ts: &str,
    header: &str,
    fallback_text: &str,
    images: &[super::media::Image],
) -> AppResult<(String, bool)> {
    if let Some(blocks) = super::slack::grouped_image_blocks(header, images) {
        match super::slack::api::post_in_thread_mrkdwn(
            &install.token,
            channel,
            parent_ts,
            header,
            blocks,
        )
        .await
        {
            Ok(ts) => return Ok((ts, true)),
            Err(error) if super::slack::refused_blocks(&error) => {
                tracing::warn!(%error, "thread list grouped image posted as a link");
            }
            Err(error) => return Err(error),
        }
    }
    let ts = super::slack::api::post_in_thread_mrkdwn(
        &install.token,
        channel,
        parent_ts,
        fallback_text,
        Vec::new(),
    )
    .await?;
    Ok((ts, false))
}

/// Posts a pre-formatted Slack comment reply (optional Block Kit `blocks` including native
/// `table` and/or `image` blocks, with a pre-formatted Slack `mrkdwn` fallback).
pub(crate) async fn post_formatted_reply(
    install: &super::Install,
    channel: &str,
    parent_ts: &str,
    text: &str,
    fallback_text: &str,
    blocks: &[Value],
) -> AppResult<String> {
    if !blocks.is_empty() {
        match super::slack::api::post_in_thread_mrkdwn(
            &install.token,
            channel,
            parent_ts,
            text,
            blocks.to_vec(),
        )
        .await
        {
            Ok(ts) => return Ok(ts),
            Err(error) if super::slack::refused_blocks(&error) => {
                tracing::warn!(%error, "thread list formatted blocks refused; falling back to mrkdwn");
            }
            Err(error) => return Err(error),
        }
    }
    super::slack::api::post_in_thread_raw_mrkdwn_ts(
        &install.token,
        channel,
        parent_ts,
        fallback_text,
    )
    .await
}

pub(crate) async fn post_reply(
    install: &super::Install,
    channel: &str,
    parent_ts: &str,
    text: &str,
    fallback_text: &str,
    images: &[super::media::Image],
) -> AppResult<String> {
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
            Ok(ts) => return Ok(ts),
            Err(error) if super::slack::refused_blocks(&error) => {
                tracing::warn!(%error, "thread list image posted as a link");
            }
            Err(error) => return Err(error),
        }
    }
    super::slack::api::post_in_thread_mrkdwn(
        &install.token,
        channel,
        parent_ts,
        fallback_text,
        Vec::new(),
    )
    .await
}

/// Structured reason a saved thread-list channel stopped accepting updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    OutsideWorkspace,
    Public,
    Archived,
    NotInChannel,
}

impl StopReason {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::OutsideWorkspace => "outside_workspace",
            Self::Public => "public",
            Self::Archived => "archived",
            Self::NotInChannel => "not_in_channel",
        }
    }

    pub(crate) fn settings_problem(self) -> &'static str {
        match self {
            Self::OutsideWorkspace => SAVE_OUTSIDE,
            Self::Public => STOP_PUBLIC,
            Self::Archived => STOP_ARCHIVED,
            Self::NotInChannel => STOP_NOT_IN,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChannelStop {
    pub reason: StopReason,
    pub channel_name: Option<String>,
}

/// The reason a channel can no longer receive list updates, plus its name when Slack returned it.
pub(super) async fn channel_stopped(token: &str, channel: &str) -> AppResult<Option<ChannelStop>> {
    match super::slack::api::call(token, "conversations.info", json!({ "channel": channel })).await
    {
        Err(error) => match posting_stop_reason(&error.to_string()) {
            Some(reason) => Ok(Some(ChannelStop {
                reason,
                channel_name: None,
            })),
            None => Err(error),
        },
        Ok(info) => Ok(channel_stop_detail(&info["channel"])),
    }
}

fn channel_stop_detail(channel: &Value) -> Option<ChannelStop> {
    let reason = if channel["is_private"] != json!(true) && channel["is_mpim"] != json!(true) {
        StopReason::Public
    } else if channel["is_archived"] == json!(true) {
        StopReason::Archived
    } else if channel["is_member"] == json!(false) {
        StopReason::NotInChannel
    } else if !super::slack::in_this_workspace(channel) {
        StopReason::OutsideWorkspace
    } else {
        return None;
    };
    let channel_name = channel["name"]
        .as_str()
        .map(|name| name.trim().trim_start_matches('#'))
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    Some(ChannelStop {
        reason,
        channel_name,
    })
}

#[cfg(test)]
fn channel_stop(channel: &Value) -> Option<&'static str> {
    channel_stop_detail(channel).map(|stop| stop.reason.settings_problem())
}

/// Formats the Slack mrkdwn DM sent once to each linked Hamster org admin when two-way sync
/// pauses for the saved channel.
pub(crate) fn stop_admin_dm_text(stop: &ChannelStop, public_origin: Option<&str>) -> String {
    let channel_label = stop
        .channel_name
        .as_deref()
        .map(|name| name.trim().trim_start_matches('#'))
        .filter(|name| !name.is_empty())
        .map(|name| format!("#{}", mrkdwn_escape_text(name)));
    let header = match &channel_label {
        Some(label) => format!("*Two-way sync paused for {label}*"),
        None => "*Two-way sync paused for your saved Slack channel*".to_owned(),
    };
    let subject = channel_label
        .as_deref()
        .unwrap_or("your saved Slack channel");
    let (reason_sentence, resume_step) = match stop.reason {
        StopReason::OutsideWorkspace => (
            format!("Sync stopped because {subject} is shared outside this workspace."),
            "Unshare it in Slack to resume sync automatically",
        ),
        StopReason::Public => (
            format!("Sync stopped because {subject} is now a public channel."),
            "Make it private again in Slack to resume sync automatically",
        ),
        StopReason::Archived => (
            format!("Sync stopped because {subject} was archived."),
            "Unarchive it in Slack to resume sync automatically",
        ),
        StopReason::NotInChannel => (
            "Sync stopped because the app was removed from the channel.".to_owned(),
            "Re-invite the app in Slack with `/invite` to resume sync automatically",
        ),
    };
    let settings_ref = public_origin
        .and_then(agents_settings_url_for_origin)
        .map(|url| format!("<{url}|Settings → Organization → Agents>"))
        .unwrap_or_else(|| "Settings → Organization → Agents".to_owned());
    let product = super::surface::PRODUCT_NAME;
    format!(
        "{header}\n{reason_sentence} {resume_step}, or pick another private channel in {product} ({settings_ref})."
    )
}

async fn claim_stop_notice(
    pool: &PgPool,
    install_id: Uuid,
    channel_id: &str,
    reason: StopReason,
    external_user_id: &str,
) -> AppResult<bool> {
    let inserted: Option<i32> = sqlx::query_scalar(
        "INSERT INTO slack_thread_list_stop_notices(install_id, channel_id, reason, external_user_id) \
         VALUES($1, $2, $3, $4) \
         ON CONFLICT DO NOTHING RETURNING 1",
    )
    .bind(install_id)
    .bind(channel_id)
    .bind(reason.key())
    .bind(external_user_id)
    .fetch_optional(pool)
    .await?;
    Ok(inserted.is_some())
}

async fn release_stop_notice(
    pool: &PgPool,
    install_id: Uuid,
    channel_id: &str,
    reason: StopReason,
    external_user_id: &str,
) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM slack_thread_list_stop_notices \
         WHERE install_id=$1 AND channel_id=$2 AND reason=$3 AND external_user_id=$4",
    )
    .bind(install_id)
    .bind(channel_id)
    .bind(reason.key())
    .bind(external_user_id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn clear_stop_notices(pool: &PgPool, install_id: Uuid, channel_id: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM slack_thread_list_stop_notices WHERE install_id=$1 AND channel_id=$2")
        .bind(install_id)
        .bind(channel_id)
        .execute(pool)
        .await?;
    Ok(())
}

async fn clear_all_stop_notices(pool: &PgPool, install_id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM slack_thread_list_stop_notices WHERE install_id=$1")
        .bind(install_id)
        .execute(pool)
        .await?;
    Ok(())
}

async fn linked_org_admin_slack_ids(state: &AppState, install_id: Uuid) -> AppResult<Vec<String>> {
    let rows = sqlx::query(
        "SELECT i.org_id, l.actor_id, l.external_user_id \
         FROM chat_installs i \
         JOIN chat_links l ON l.install_id = i.id \
         WHERE i.id=$1 AND i.revoked_at IS NULL AND l.revoked_at IS NULL \
         ORDER BY l.created_at ASC, l.external_user_id ASC",
    )
    .bind(install_id)
    .fetch_all(&state.pool)
    .await?;
    let mut seen = std::collections::HashSet::new();
    let mut admins = Vec::new();
    for row in rows {
        let org_id: Uuid = row.get("org_id");
        let actor_id: Uuid = row.get("actor_id");
        let external_user_id: String = row.get("external_user_id");
        if !seen.insert(external_user_id.clone()) {
            continue;
        }
        match state
            .authz
            .permissions(actor_id, org_id, org_id, &["manage_org"])
            .await
        {
            Ok(perms) if perms.allows("manage_org") => admins.push(external_user_id),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    %error,
                    install = %install_id,
                    actor = %actor_id,
                    "could not check org admin permission for Slack stop notice"
                );
            }
        }
    }
    Ok(admins)
}

/// DMs each linked Hamster org admin at most once for this `(install, channel, reason)` stop
/// incident. Never posts into the stopped channel and never fails the caller if a DM fails.
pub(super) async fn notify_admins_channel_stopped(
    state: &AppState,
    install: &super::Install,
    channel_id: &str,
    stop: &ChannelStop,
) {
    if install.provider != super::Provider::Slack {
        return;
    }
    let admins = match linked_org_admin_slack_ids(state, install.id).await {
        Ok(admins) => admins,
        Err(error) => {
            tracing::warn!(
                %error,
                install = %install.id,
                channel = channel_id,
                reason = stop.reason.key(),
                "could not load linked org admins for Slack stop notice"
            );
            return;
        }
    };
    if admins.is_empty() {
        return;
    }
    let public = super::public_origin(state);
    let dm_text = stop_admin_dm_text(stop, Some(public.as_str()));
    for external_user_id in admins {
        let claimed = match claim_stop_notice(
            &state.pool,
            install.id,
            channel_id,
            stop.reason,
            &external_user_id,
        )
        .await
        {
            Ok(claimed) => claimed,
            Err(error) => {
                tracing::warn!(
                    %error,
                    install = %install.id,
                    channel = channel_id,
                    reason = stop.reason.key(),
                    user = %external_user_id,
                    "could not record Slack stop notice claim"
                );
                continue;
            }
        };
        if !claimed {
            continue;
        }
        if let Err(error) =
            super::slack::api::post_mrkdwn(&install.token, &external_user_id, None, &dm_text).await
        {
            tracing::warn!(
                %error,
                install = %install.id,
                channel = channel_id,
                reason = stop.reason.key(),
                user = %external_user_id,
                "failed to DM org admin about stopped thread-list channel"
            );
            if let Err(release_error) = release_stop_notice(
                &state.pool,
                install.id,
                channel_id,
                stop.reason,
                &external_user_id,
            )
            .await
            {
                tracing::warn!(
                    %release_error,
                    install = %install.id,
                    channel = channel_id,
                    reason = stop.reason.key(),
                    user = %external_user_id,
                    "could not release failed Slack stop notice claim"
                );
            }
        }
    }
}

pub(crate) const LIST_FEED_CLIENT: &str = "slack-thread-list";

/// Extracts `<id>` from a member-scoped media URL (`/m/<id>/...`) when `<id>` is a UUID.
fn media_id_from_member_url(url: &str) -> Option<&str> {
    let after_scheme = url.find("://").map(|i| &url[i + 3..]).unwrap_or(url);
    let path_start = after_scheme.find('/')?;
    let rest = after_scheme[path_start..].strip_prefix("/m/")?;
    let id = rest.split('/').next()?;
    Uuid::parse_str(id).is_ok().then_some(id)
}

/// Converts a reply's text into Slack `mrkdwn` suitable for `files.completeUploadExternal`'s
/// `initial_comment` field (which does not parse GFM Markdown).
fn native_image_initial_comment(kind: &ReplyKind, text: &str) -> String {
    match kind {
        ReplyKind::Standard => super::slack::markdown::gfm_to_slack_mrkdwn(text),
        ReplyKind::RawMrkdwn | ReplyKind::Formatted { .. } | ReplyKind::GroupedImages { .. } => {
            text.to_owned()
        }
    }
}

fn has_studio_media_link(other: &str, id: &str) -> bool {
    other.contains(&format!("/api/v1/media/{id}|"))
        || other.contains(&format!("/api/v1/media/{id})"))
}

fn media_fallback_label(kind: &str) -> &'static str {
    match kind {
        "image" => "Image",
        "video" => "Video",
        "html" => "Open in full",
        _ => "File",
    }
}

/// The reply under the parent for normal inline-image posts: the words plus links for
/// non-inline attachments (videos, pages, files). Inline images are shown in Slack `image` blocks,
/// so they do not repeat as hyperlinks in the text.
///
/// When `line` is a single lead-in line without trailing punctuation/quote and `other` is a single
/// Slack mrkdwn link line (`\n<url|label>`), joins them with `: ` (e.g.
/// `Edwin Chow added a page to the thread: <url|caption>`) so the link reads naturally in both
/// Slack messages and single-line thread previews.
pub(crate) fn reply_text(line: &str, other: &str) -> String {
    if other.is_empty() {
        return line.to_owned();
    }
    if line.is_empty() {
        return other.to_owned();
    }
    if !line.contains('\n')
        && !line.ends_with([':', '”', '"', '.'])
        && let Some(single_link) = other.strip_prefix('\n')
        && !single_link.contains('\n')
        && single_link.starts_with('<')
        && single_link.ends_with('>')
    {
        return format!("{line}: {single_link}");
    }
    format!("{line}{other}")
}

/// Fallback text used only when Slack refuses the inline `image` blocks or the text is too
/// long to send with blocks. Links each inline image via its permanent `/api/v1/media/<id>`
/// URL (falling back to `image.url` if no media UUID is present), followed by `other`.
pub(crate) fn fallback_reply_text(
    origin: &str,
    line: &str,
    images: &[super::media::Image],
    other: &str,
) -> String {
    let mut text = line.to_owned();
    for image in images {
        let label = if image.caption.trim().is_empty() {
            "Image"
        } else {
            image.caption.trim()
        };
        if let Some(id) = media_id_from_member_url(&image.url) {
            if !has_studio_media_link(other, id) {
                text.push_str(&studio_media_line(origin, id, label));
            }
        } else {
            text.push_str(&format!(
                "\n{}",
                slack_media_link(&image.url, label, "Image")
            ));
        }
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
        // An HTML page shows only its picture inline, never the page itself, and keeps its
        // link below so the page opens in full. An animated GIF uses its original URL so Slack
        // preserves animation rather than rendering the static first-frame JPEG preview.
        let page = item["kind"] == "html";
        let gif = item["mediaType"].as_str() == Some("image/gif");
        let inline = if page {
            preview
        } else if gif {
            url.or(preview)
        } else {
            preview.or(url)
        };
        if !video && let Some(shown) = inline {
            let media_id = item["id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id.trim()).ok());
            images.push(super::media::Image {
                media_id,
                url: shown.to_owned(),
                caption: caption.to_owned(),
                slack_file: None,
            });
            if !page {
                continue;
            }
        }
        // Items with an id get their permanent `/api/v1/media/<id>` link in `activity_images`
        // so videos and other files are not linked twice.
        if item["id"].as_str().is_some_and(|id| !id.trim().is_empty()) {
            continue;
        }
        let Some(url) = url.or(preview) else {
            continue;
        };
        let fallback = media_fallback_label(item["kind"].as_str().unwrap_or(""));
        other.push_str(&format!("\n{}", slack_media_link(url, caption, fallback)));
    }
    (images, other)
}

/// Inline images and permanent Hamster links for non-inline media (videos/files) collected
/// directly from an activity payload's `media` array (before DB expansion of
/// `unexpanded_media_ids`).
#[cfg_attr(not(test), allow(dead_code))]
fn activity_media_from_payload(
    origin: &str,
    data: &Value,
) -> (Vec<super::media::Image>, String, Vec<String>) {
    let (images, _videos, other, studio_ids) =
        activity_media_from_payload_with_videos(origin, data, false);
    (images, other, studio_ids)
}

fn activity_media_from_payload_with_videos(
    origin: &str,
    data: &Value,
    video_refs: bool,
) -> (Vec<super::media::Image>, Vec<VideoRef>, String, Vec<String>) {
    let (images, mut other) = timeline_media(data);
    let mut videos = Vec::new();
    let mut studio_ids = Vec::new();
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
            // Inline images render as Slack image blocks, so omit their hyperlink from `other`.
            // A video and an HTML page keep theirs (a page's picture is not the page).
            if item["kind"] != "video" && item["kind"] != "html" {
                continue;
            }
            if let Some(id) = item["id"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                let caption = item["caption"].as_str().unwrap_or("").trim();
                if studio_ids.iter().any(|kept: &String| kept == id) {
                    continue;
                }
                if video_refs
                    && item["kind"] == "video"
                    && let Ok(uuid) = Uuid::parse_str(id)
                {
                    studio_ids.push(id.to_owned());
                    videos.push(VideoRef {
                        id: uuid,
                        caption: caption.to_owned(),
                    });
                    continue;
                }
                let label = if caption.is_empty() {
                    media_fallback_label(item["kind"].as_str().unwrap_or(""))
                } else {
                    caption
                };
                studio_ids.push(id.to_owned());
                other.push_str(&studio_media_line(origin, id, label));
            }
        }
    }
    (images, videos, other, studio_ids)
}

/// Inline images, videos (each posted as a link to its thread page), and other-file links for
/// one timeline entry.
pub(crate) async fn activity_images(
    state: &AppState,
    install: &super::Install,
    data: &Value,
) -> (Vec<super::media::Image>, Vec<VideoRef>, String) {
    let origin = super::public_origin(state);
    let (mut images, mut videos, mut other, mut studio_ids) =
        activity_media_from_payload_with_videos(&origin, data, true);
    let ids: Vec<Uuid> = unexpanded_media_ids(data)
        .iter()
        .filter_map(|id| Uuid::parse_str(id).ok())
        .collect();
    if ids.is_empty() {
        return (images, videos, other);
    }
    let Some(connection) = list_connection(&state.pool, install.id)
        .await
        .ok()
        .flatten()
    else {
        return (images, videos, other);
    };
    let Ok(grant) = crate::agent_access::home_grant(state, connection).await else {
        return (images, videos, other);
    };
    let Ok(links) = crate::media::issue_member_links(state, grant.id, &ids).await else {
        tracing::warn!(install = %install.id, "thread-list media links not issued");
        return (images, videos, other);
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
            return (images, videos, other);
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
        let page = kind == "html";
        if page && let Some(url) = link.preview_url.clone() {
            // An HTML page's picture inline, and its link so the page opens in full.
            images.push(super::media::Image {
                media_id: Some(id),
                url,
                caption: caption.to_owned(),
                slack_file: None,
            });
        }
        let inline_url = if media_type == "image/gif" {
            Some(link.url.clone())
        } else {
            link.preview_url.clone().or_else(|| {
                inline_types
                    .contains(&media_type.as_str())
                    .then(|| link.url.clone())
            })
        };
        if kind != "video"
            && !page
            && let Some(url) = inline_url
        {
            images.push(super::media::Image {
                media_id: Some(id),
                url,
                caption: caption.to_owned(),
                slack_file: None,
            });
        } else if kind == "video" {
            let id_str = id.to_string();
            if !studio_ids.iter().any(|kept| kept == &id_str) {
                studio_ids.push(id_str);
                videos.push(VideoRef {
                    id,
                    caption: caption.to_owned(),
                });
            }
        } else {
            let id_str = id.to_string();
            if !studio_ids.iter().any(|kept| kept == &id_str) {
                studio_ids.push(id_str.clone());
                other.push_str(&studio_media_line(&origin, &id_str, label));
            }
        }
    }
    (images, videos, other)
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
    let Some(org_id): Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
            .bind(install_id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(());
    };
    // No project asked for: a live feed keeps its own home project, so a channel save by
    // any admin does not rebuild it under them. A Slack install has no project of its own.
    let existing = match (project, list_connection(&state.pool, install_id).await?) {
        (None, Some(connection)) => crate::agent_access::home_grant(state, connection)
            .await
            .ok()
            .map(|grant| grant.project_id),
        _ => None,
    };
    let home_project = match project.or(existing) {
        Some(project) => Some(project),
        None => {
            let candidates: Vec<Uuid> = sqlx::query_scalar(
                "SELECT p.id FROM projects p JOIN resources r ON r.id=p.id AND r.org_id=p.org_id WHERE p.org_id=$1 AND p.archived_at IS NULL ORDER BY r.created_at, p.id",
            )
            .bind(org_id)
            .fetch_all(&state.pool)
            .await?;
            let mut readable = None;
            for candidate in candidates {
                if state
                    .authz
                    .check(actor, org_id, candidate, "read")
                    .await
                    .is_ok()
                {
                    readable = Some(candidate);
                    break;
                }
            }
            readable
        }
    };
    let Some(home_project) = home_project else {
        return Ok(());
    };
    if let Some(connection) = list_connection(&state.pool, install_id).await?
        && let Ok(grant) = crate::agent_access::home_grant(state, connection).await
    {
        if grant.project_id == home_project {
            crate::system_mcp::events::thread_list_feed::sync_connection_projects(
                &state.pool,
                &[connection],
            )
            .await?;
            return crate::system_mcp::events::thread_list_feed::ensure(state).await;
        }
        drop_list_feed(state, install_id).await?;
    }
    create_feed(state, install_id, actor, home_project).await
}

/// Whether a thread started from a Slack conversation of this install.
pub(crate) async fn has_origins(pool: &PgPool, install: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM intelligence_channel_threads \
         WHERE connection_id=$1 AND origin_channel IS NOT NULL AND origin_thread IS NOT NULL)",
    )
    .bind(install)
    .fetch_one(pool)
    .await?)
}

/// Makes sure the install's event feed runs for a thread that started from one of its Slack
/// conversations (`origin_mirror`). An install with a sync channel already has the feed; one
/// without gets it as `actor`, the member who started the thread, homed in `project`.
pub(crate) async fn ensure_origin_feed(
    state: &AppState,
    install_id: Uuid,
    actor: Uuid,
    project: Uuid,
) -> AppResult<()> {
    if let Some(connection) = list_connection(&state.pool, install_id).await?
        && crate::agent_access::home_grant(state, connection)
            .await
            .is_ok()
    {
        crate::system_mcp::events::thread_list_feed::sync_connection_projects(
            &state.pool,
            &[connection],
        )
        .await?;
        return crate::system_mcp::events::thread_list_feed::ensure(state).await;
    }
    create_feed(state, install_id, actor, project).await
}

async fn create_feed(
    state: &AppState,
    install_id: Uuid,
    actor: Uuid,
    home_project: Uuid,
) -> AppResult<()> {
    let grant = crate::agent_access::create_internal(
        state,
        actor,
        home_project,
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
    crate::system_mcp::events::thread_list_feed::sync_connection_projects(&state.pool, &[grant.id])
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

async fn update_parent_card(
    install: &super::Install,
    list_channel: &str,
    ts: &str,
    card: &super::thread_card::ThreadCard,
) -> AppResult<bool> {
    let notification = card.notification_text();
    match super::slack::api::update_blocks(
        &install.token,
        list_channel,
        ts,
        &notification,
        card.slack_blocks(),
    )
    .await
    {
        Ok(edited) => Ok(edited),
        Err(error) if super::slack::refused_blocks(&error) => {
            tracing::warn!(%error, "Slack refused parent card blocks on update; falling back to mrkdwn");
            super::slack::api::update_mrkdwn(
                &install.token,
                list_channel,
                ts,
                &card.slack_fallback_text(),
            )
            .await
        }
        Err(error) => Err(error),
    }
}

async fn fresh_parent(
    state: &AppState,
    install: &super::Install,
    list_channel: &str,
    thread_id: Uuid,
    card: &super::thread_card::ThreadCard,
    hash: &str,
) -> AppResult<String> {
    let notification = card.notification_text();
    let (_, ts) = match super::slack::api::post_blocks(
        &install.token,
        list_channel,
        None,
        &notification,
        card.slack_blocks(),
    )
    .await
    {
        Ok(sent) => sent,
        Err(error) if super::slack::refused_blocks(&error) => {
            tracing::warn!(%error, "Slack refused parent card blocks on post; falling back to mrkdwn");
            super::slack::api::post_mrkdwn(
                &install.token,
                list_channel,
                None,
                &card.slack_fallback_text(),
            )
            .await?
        }
        Err(error) => return Err(error),
    };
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

pub(super) fn validate_channel_id(raw: Option<&str>) -> AppResult<Option<String>> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(id)
            if (1..=256).contains(&id.chars().count()) && !id.contains(char::is_whitespace) =>
        {
            Ok(Some(id.to_owned()))
        }
        Some(_) => Err(AppError::Invalid(
            "Choose a channel, or leave it empty to turn sync off.".into(),
        )),
    }
}

pub(crate) async fn validate_slack_list_channel(
    pool: &PgPool,
    install: &super::Install,
    channel_id: &str,
) -> AppResult<()> {
    let info = match super::slack::api::call(
        &install.token,
        "conversations.info",
        json!({ "channel": channel_id }),
    )
    .await
    {
        Err(error) => match save_refusal_from_error(&error.to_string()) {
            Some(reason) => return Err(AppError::Invalid(reason.into())),
            // A refused token marks the install, so the Slack row above shows the warning.
            None if setup::token_refused(&error) => {
                setup::note_refused_token(pool, install.id, &error).await;
                return Err(AppError::Unavailable(
                    "Slack no longer accepts this app. Reconnect it from the Slack row above."
                        .into(),
                ));
            }
            // Slack's other refusals are `Unavailable`; other failures keep their own error.
            None if matches!(error, AppError::Unavailable(_)) => {
                return Err(AppError::Unavailable(channel_load_problem(&error, false).0));
            }
            None => return Err(error),
        },
        Ok(info) => info,
    };
    if let Some(reason) = save_refusal(&info["channel"]) {
        return Err(AppError::Invalid(reason.into()));
    }
    Ok(())
}

const CHANNEL_NOTICE_CONCURRENCY: usize = 5;
const BOT_LOOKUP_CONCURRENCY: usize = 8;

#[derive(Default, Deserialize)]
struct ShowQuery {
    #[serde(default)]
    refresh: bool,
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Query(query): Query<ShowQuery>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install_id = active_install(&state.pool, org, provider).await?;
    if query.refresh {
        super::slack::invalidate_private_channels(install_id);
        invalidate_channel_notices(install_id);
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
            let channels_fut = super::slack::private_channels_cached(install.id, &install.token);
            let notices_fut = async {
                let pairs: Vec<(String, (Option<String>, i64))> = stream::iter(unique_channels)
                    .map(|channel_id| {
                        let state = &state;
                        let install = &install;
                        async move {
                            let notice =
                                channel_notice_cached(state, install, Some(&channel_id)).await?;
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
                Ok(channels) => {
                    // A refresh skips the cache, so Slack just listed channels with this token.
                    if query.refresh {
                        setup::note_token_works(&state.pool, install.id).await;
                    }
                    (
                        json!(
                            channels
                                .iter()
                                .map(|(id, name)| json!({"id": id, "name": name}))
                                .collect::<Vec<_>>()
                        ),
                        None,
                    )
                }
                Err(error) => (json!([]), Some(error)),
            };
            let (notices, notices_failed) = match notices_res {
                Ok(notices) => (notices, None),
                Err(error) => (HashMap::new(), Some(error)),
            };
            let (failed, refused) =
                channel_read_failures(&state, &install, failed, notices_failed).await?;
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
    let mut body = json!({
        "channel": stored,
        "options": options,
        "unlinked": unlinked,
        "projectChannels": project_channels,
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

const CHANNEL_NOTICE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const CHANNEL_NOTICE_CACHE_STALE_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const CHANNEL_NOTICE_CACHE_MAX_ENTRIES: usize = 1024;

type ChannelNoticeKey = (Uuid, String);
type ChannelNoticeValue = (Option<String>, i64);
type ChannelNoticeCache = super::slack::TtlSingleFlightCache<ChannelNoticeKey, ChannelNoticeValue>;

static CHANNEL_NOTICE_CACHE: std::sync::LazyLock<ChannelNoticeCache> =
    std::sync::LazyLock::new(|| {
        super::slack::TtlSingleFlightCache::with_stale_ttl(
            CHANNEL_NOTICE_CACHE_TTL,
            CHANNEL_NOTICE_CACHE_STALE_TTL,
            CHANNEL_NOTICE_CACHE_MAX_ENTRIES,
        )
    });

pub(super) fn invalidate_channel_notices(install_id: Uuid) {
    CHANNEL_NOTICE_CACHE.invalidate_where(|(id, _)| *id == install_id);
}

pub(super) fn invalidate_channel_notice_for_channel(conversation: &str) {
    CHANNEL_NOTICE_CACHE.invalidate_where(|(_, ch)| ch == conversation);
}

/// Stale-while-revalidate cached wrapper around [`channel_notice`] for Settings views,
/// strictly scoped by `(install.id, channel_id)`.
pub(super) async fn channel_notice_cached(
    state: &AppState,
    install: &super::Install,
    channel_id: Option<&str>,
) -> AppResult<(Option<String>, i64)> {
    let Some(channel_id) = channel_id else {
        return Ok((None, 0));
    };
    let key = (install.id, channel_id.to_owned());
    let state = state.clone();
    let install = install.clone();
    let channel = channel_id.to_owned();
    CHANNEL_NOTICE_CACHE
        .get_or_try_insert_swr(key, move || {
            let state = state.clone();
            let install = install.clone();
            let channel = channel.clone();
            async move { channel_notice(&state, &install, Some(&channel)).await }
        })
        .await
}

/// What a channel settings read shows when its channel list (`list`) or channel notices
/// (`notices`) read failed. A refused token in either marks the install (see
/// `channel_read_failure`). Any failure that is not a Slack refusal is returned as it is;
/// otherwise the channel list's refusal is the one shown.
pub(crate) async fn channel_read_failures(
    state: &AppState,
    install: &super::Install,
    list: Option<AppError>,
    notices: Option<AppError>,
) -> AppResult<(Option<(String, Option<&'static str>)>, bool)> {
    match pick_read_failure(list, notices)? {
        Some(error) => channel_read_failure(state, install, error).await,
        None => Ok((None, false)),
    }
}

/// The one failure of two channel settings reads to show: a refused token first. Otherwise a
/// failure that is not a Slack refusal (the database, for one) is `Err`, else the first refusal.
fn pick_read_failure(
    list: Option<AppError>,
    notices: Option<AppError>,
) -> AppResult<Option<AppError>> {
    let mut errors: Vec<AppError> = list.into_iter().chain(notices).collect();
    if let Some(at) = errors.iter().position(setup::token_refused) {
        return Ok(Some(errors.swap_remove(at)));
    }
    if let Some(at) = errors
        .iter()
        .position(|error| !matches!(error, AppError::Unavailable(_)))
    {
        return Err(errors.swap_remove(at));
    }
    Ok(errors.into_iter().next())
}

/// What a channel settings read shows when it failed. A refused token marks the install, so
/// Settings shows the reconnect warning on the install row: the second value is then `true`, and
/// the sentence is the one the list's own errors use. Another Slack refusal becomes one plain
/// sentence and the action that helps. Any other failure (the database, for one) is returned.
pub(crate) async fn channel_read_failure(
    state: &AppState,
    install: &super::Install,
    error: AppError,
) -> AppResult<(Option<(String, Option<&'static str>)>, bool)> {
    if setup::token_refused(&error) {
        setup::note_refused_token(&state.pool, install.id, &error).await;
        return Ok((
            Some((refused_token_note(&state.config.origin()), None)),
            true,
        ));
    }
    match error {
        AppError::Unavailable(_) => {
            let update_available =
                install.managed && install.app_version < install.provider.app_version();
            let (text, action) = channel_load_problem(&error, update_available);
            Ok((Some((text, Some(action))), false))
        }
        other => Err(other),
    }
}

/// The plain sentence and action for a Slack refusal of a channel read, other than a refused
/// token (`setup::token_refused`): `update` (the app Hamster made needs a newer manifest),
/// `permissions` (add the permission in the app's Slack settings) or `refresh`. The Slack method
/// and code go to the log only.
pub(crate) fn channel_load_problem(
    error: &AppError,
    update_available: bool,
) -> (String, &'static str) {
    tracing::warn!(%error, "Slack refused a channel settings read");
    let text = error.to_string();
    let code = |code: &str| text.contains(&format!("({code})"));
    if code("missing_scope") && update_available {
        (
            "The Slack app needs a new permission. Update the Slack app to allow it.".into(),
            "update",
        )
    } else if code("missing_scope") {
        (
            "The Slack app does not have a permission it needs. Add it under OAuth & Permissions \
             in the app's Slack settings and reinstall the app. Then refresh channels."
                .into(),
            "permissions",
        )
    } else if code("ratelimited") {
        (
            "Slack is busy. Wait a minute, then refresh channels.".into(),
            "refresh",
        )
    } else {
        (
            "Slack did not send the channel list. Refresh channels to try again.".into(),
            "refresh",
        )
    }
}

/// The settings sentence for the selected channel, and how many people there are not linked.
/// Bots and the app are not counted. `None` for the sentence when the channel can post.
pub(super) async fn channel_notice(
    state: &AppState,
    install: &super::Install,
    channel_id: Option<&str>,
) -> AppResult<(Option<String>, i64)> {
    let Some(channel_id) = channel_id else {
        return Ok((None, 0));
    };
    if let Some(stop) = channel_stopped(&install.token, channel_id).await? {
        return Ok((Some(stop.reason.settings_problem().to_owned()), 0));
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
    let candidates: Vec<String> = members
        .into_iter()
        .filter(|member| member != &install.app_user_id)
        .collect();
    if candidates.is_empty() {
        return Ok(0);
    }
    let linked: HashSet<String> = sqlx::query_scalar(
        "SELECT external_user_id FROM chat_links WHERE install_id=$1 \
         AND external_user_id = ANY($2) AND revoked_at IS NULL",
    )
    .bind(install.id)
    .bind(&candidates)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    let unlinked_candidates: Vec<String> = candidates
        .into_iter()
        .filter(|member| !linked.contains(member))
        .collect();
    let mut count = 0i64;
    let mut checks = stream::iter(unlinked_candidates)
        .map(|member| async move { install.provider.is_bot(install, &member).await })
        .buffer_unordered(BOT_LOOKUP_CONCURRENCY);
    while let Some(is_bot) = checks.try_next().await? {
        if !is_bot {
            count += 1;
        }
    }
    Ok(count)
}

/// `true` the first time this person is told that a reply here is not a comment.
pub(crate) async fn claim_stop_note(pool: &PgPool, install: Uuid, user: &str) -> AppResult<bool> {
    let key: String = format!("stopped:{user}").chars().take(256).collect();
    remember_event(pool, install, Uuid::nil(), &key).await
}

/// `true` the first time today (UTC) this person posts at the top level of list channel `channel`.
// ponytail: one `slack_thread_list_events` row per person, channel and day; these rows never
// expire. Prune old `top-level-hint:` keys if the table grows.
pub(crate) async fn claim_top_level_hint(
    pool: &PgPool,
    install: Uuid,
    channel: &str,
    user: &str,
) -> AppResult<bool> {
    let day = chrono::Utc::now().format("%Y-%m-%d");
    let key: String = format!("top-level-hint:{channel}:{user}:{day}")
        .chars()
        .take(256)
        .collect();
    remember_event(pool, install, Uuid::nil(), &key).await
}

/// Whether `message` in a list channel earns the hint now: a top-level post, first today.
async fn claim_hint_for(pool: &PgPool, install: Uuid, message: &super::Message) -> AppResult<bool> {
    if message.in_thread {
        return Ok(false);
    }
    claim_top_level_hint(pool, install, &message.conversation, &message.user).await
}

/// A plain top-level post in a list channel goes nowhere. Tells its author once a day, in
/// private, where comments and questions go. Runs in the background; a failure is logged only.
pub(crate) fn hint_top_level(state: &AppState, install: Uuid, message: &super::Message) {
    let (state, message) = (state.clone(), message.clone());
    tokio::spawn(async move {
        if let Err(error) = post_top_level_hint(&state, install, &message).await {
            tracing::warn!(%install, %error, "thread-list top-level hint not posted");
        }
    });
}

async fn post_top_level_hint(
    state: &AppState,
    install: Uuid,
    message: &super::Message,
) -> AppResult<()> {
    if !claim_hint_for(&state.pool, install, message).await? {
        return Ok(());
    }
    let Some(install) = super::install(state, install).await? else {
        return Ok(());
    };
    let text = format!(
        "This channel shows Hamster threads. A post here is not added to a thread. \
         To comment on a thread, reply under its message. To ask Hamster, mention <@{}>.",
        install.app_user_id
    );
    install
        .provider
        .post_private(&install, &message.conversation, &message.user, None, &text)
        .await
}

/// The list parent `dead_ts` is gone. Posts the thread's current title as a new parent
/// and returns its ts. Returns `None` for an unknown parent, a stopped channel, or a missing thread.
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
    if let Some(stop) = channel_stopped(&install.token, channel_id).await? {
        notify_admins_channel_stopped(state, install, channel_id, &stop).await;
        return Ok(None);
    }
    clear_stop_notices(&state.pool, install.id, channel_id).await?;
    let Some(snapshot) = load_thread_snapshot(&state.pool, resource).await? else {
        return Ok(None);
    };
    let public_origin = super::public_origin(state);
    let url = thread_url_for_origin(&public_origin, resource);
    let card = channel_parent_card(
        &snapshot.title,
        &snapshot.effective_phase,
        &url,
        &snapshot.meta,
    );
    let hash = card.render_hash();
    let ts = fresh_parent(state, install, channel_id, resource, &card, &hash).await?;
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
    let chosen = validate_channel_id(input.channel.as_deref())?;

    let mut normalized_overrides: Option<Vec<(Uuid, Option<String>)>> = None;
    if let Some(entries) = input.project_channels {
        let mut seen_projects = HashSet::new();
        let mut parsed = Vec::new();
        for entry in entries {
            if !seen_projects.insert(entry.project_id) {
                return Err(AppError::Invalid(
                    "Each project can appear only once in per-project channels.".into(),
                ));
            }
            match entry.mode {
                ProjectChannelMode::Default => {}
                ProjectChannelMode::Off => parsed.push((entry.project_id, None)),
                ProjectChannelMode::Channel => {
                    let Some(ch) = validate_channel_id(entry.channel.as_deref())? else {
                        return Err(AppError::Invalid(
                            "Choose a private channel for each overridden project.".into(),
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

    // Collect every unique non-null channel being saved and validate each with Slack's
    // private + non-shared-outside-workspace rules before writing anything.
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
            validate_slack_list_channel(&state.pool, &install, channel_id).await?;
        }
        Some(install)
    } else {
        super::install(&state, install_id).await?
    };

    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "UPDATE chat_installs SET thread_list_channel=$2, updated_at=now() \
         WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install_id)
    .bind(chosen.as_deref())
    .execute(&mut *tx)
    .await?;
    if let Some(overrides) = &normalized_overrides {
        sqlx::query("DELETE FROM slack_thread_list_project_channels WHERE install_id=$1")
            .bind(install_id)
            .execute(&mut *tx)
            .await?;
        for (project_id, ch) in overrides {
            sqlx::query(
                "INSERT INTO slack_thread_list_project_channels (install_id, project_id, channel_id) \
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
    clear_all_stop_notices(&state.pool, install_id).await?;

    let has_active = has_any_list_channel(&state.pool, install_id).await?;
    if has_active {
        ensure_list_feed(&state, install_id, user.user_id, None).await?;
        if let Some(install) = &install {
            for channel_id in &channels_to_validate {
                if !previous_channels.contains(channel_id) {
                    backfill::spawn(&state, install.clone(), channel_id.clone(), user.user_id);
                }
            }
        }
    } else if !has_origins(&state.pool, install_id).await? {
        // Slack conversations threads started from still need the feed.
        drop_list_feed(&state, install_id).await?;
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

/// The one-time intro of the two-way sync channel.
pub(crate) const LIST_INTRO: &str = "list";

/// Claims a channel's one-time intro of `kind` for the install. True only the first time: an app
/// update or a reconnect to the same workspace carries the claims to the new install.
pub(crate) async fn claim_channel_intro(
    pool: &PgPool,
    install: Uuid,
    kind: &str,
    channel: &str,
) -> AppResult<bool> {
    let claimed = sqlx::query(
        "UPDATE chat_installs SET channel_intros=array_append(COALESCE(channel_intros,'{}'),$2) \
         WHERE id=$1 AND revoked_at IS NULL AND NOT ($2=ANY(COALESCE(channel_intros,'{}')))",
    )
    .bind(install)
    .bind(format!("{kind}:{channel}"))
    .execute(pool)
    .await?
    .rows_affected();
    Ok(claimed == 1)
}

/// Posts a channel's intro once. A failed post gives the claim back, so a later save tries again.
pub(crate) async fn post_channel_intro(
    pool: &PgPool,
    install: &super::Install,
    kind: &str,
    channel: &str,
    text: &str,
) {
    match claim_channel_intro(pool, install.id, kind, channel).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(install = %install.id, channel, kind, %error, "could not claim a Slack channel intro");
            return;
        }
    }
    let Err(error) = super::slack::api::post(&install.token, channel, None, text).await else {
        return;
    };
    tracing::warn!(install = %install.id, channel, kind, %error, "could not post a Slack channel intro");
    if let Err(error) = sqlx::query(
        "UPDATE chat_installs SET channel_intros=array_remove(channel_intros,$2) WHERE id=$1",
    )
    .bind(install.id)
    .bind(format!("{kind}:{channel}"))
    .execute(pool)
    .await
    {
        tracing::warn!(install = %install.id, channel, kind, %error, "could not release a Slack channel intro");
    }
}

pub(crate) async fn active_install(
    pool: &PgPool,
    org: Uuid,
    provider: super::Provider,
) -> AppResult<Uuid> {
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
pub(crate) mod tests {
    use super::*;
    type RecordedFormCalls =
        std::sync::Arc<std::sync::Mutex<Vec<(String, std::collections::HashMap<String, String>)>>>;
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

    /// Store and ingress checks each get their own migrated schema, one after the other: two
    /// migration passes at once wait on the same migration lock and time out.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
    async fn slack_thread_list_postgres_store_and_ingress() -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_thread_list_store", |pool| async move {
            slack_thread_list_store_exercise(&pool).await
        })
        .await?;
        studio_db::test_util::isolated("chat_list_reply", |pool| async move {
            super::super::ingress::slack_thread_list_ingress_exercise(&pool).await
        })
        .await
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
        assert!(mirrors_timeline_kind("proposal"));
        assert!(mirrors_timeline_kind("decision"));
        assert!(mirrors_timeline_kind("outcome"));
        assert!(mirrors_timeline_event("proposal", &json!({})));
        assert!(mirrors_timeline_event(
            "decision",
            &json!({"action": "accept"})
        ));
        for excluded in [
            "idle",
            "review_withdrawn",
            "joined",
            "participant_added",
            "participant_removed",
            "nudge",
            "message",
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
        let notice = "“Qualify Docker” started work. Open in Hamster: https://foundry.tryhamster.com/#thread=1";
        let max_meta = ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            ..Default::default()
        };
        assert_eq!(
            channel_parent("Qualify Docker", "building", notice, &max_meta),
            "*<https://foundry.tryhamster.com/#thread=1|Qualify Docker>*\nWorking · Started by Max Tuzzolino",
            "root card puts the clickable Hamster link on the title and live status on line 2"
        );
        assert_eq!(
            channel_parent(
                "Qualify Docker",
                "building",
                "https://foundry.tryhamster.com/#thread=1",
                &ParentMeta::default(),
            ),
            "*<https://foundry.tryhamster.com/#thread=1|Qualify Docker>*\nWorking"
        );
        assert_eq!(
            channel_parent(
                "Emit change events",
                "released",
                "“Emit change events” finished, including “Delivery result”. Open in Hamster: https://foundry.tryhamster.com/#thread=2",
                &max_meta,
            ),
            "*<https://foundry.tryhamster.com/#thread=2|Emit change events>*\nDone · Started by Max Tuzzolino"
        );
        assert_eq!(
            channel_parent(
                "Emit change events",
                "closed",
                "https://foundry.tryhamster.com/#thread=2",
                &ParentMeta {
                    starter: Some("Max Tuzzolino".into()),
                    closed: true,
                    ..Default::default()
                },
            ),
            "*<https://foundry.tryhamster.com/#thread=2|Emit change events>*\nClosed · Started by Max Tuzzolino"
        );
        let paused_same = ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            waiting_on: Some("Max Tuzzolino".into()),
            change: Some("question".into()),
            ..Default::default()
        };
        assert_eq!(
            channel_parent(
                "Measure a delivery sandbox wake on Foundry (after fixes)",
                "building",
                "https://foundry.tryhamster.com/#thread=63e03a8d-3ed2-4079-8e34-f91df3b53f2b",
                &paused_same,
            ),
            "*<https://foundry.tryhamster.com/#thread=63e03a8d-3ed2-4079-8e34-f91df3b53f2b|Measure a delivery sandbox wake on Foundry (after fixes)>*\nPaused · Waiting on Max Tuzzolino · Started by Max"
        );
        let paused_other = ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            waiting_on: Some("Edwin Chow".into()),
            change: Some("question".into()),
            ..Default::default()
        };
        assert_eq!(
            channel_parent(
                "Measure a delivery sandbox wake on Foundry (after fixes)",
                "building",
                "https://foundry.tryhamster.com/#thread=63e03a8d-3ed2-4079-8e34-f91df3b53f2b",
                &paused_other,
            ),
            "*<https://foundry.tryhamster.com/#thread=63e03a8d-3ed2-4079-8e34-f91df3b53f2b|Measure a delivery sandbox wake on Foundry (after fixes)>*\nPaused · Waiting on Edwin Chow · Started by Max Tuzzolino"
        );
        let shown = channel_parent("Qualify Docker", "building", notice, &max_meta);
        assert!(!shown.contains("Open in Hamster"));
        assert!(!shown.contains("Studio"));
        assert!(!shown.contains("Supabuild"));

        // Low-signal lifecycle chatter (started, progress, ready, answered, approved, available)
        // is suppressed from thread replies because the root card covers state transitions.
        for noisy in [
            "started",
            "progress",
            "ready",
            "answered",
            "approved",
            "available",
            "question",
            "title",
            "submitted",
            "merged",
            "completed",
            "failed",
            "stopped",
        ] {
            assert_eq!(
                status_reply_line(
                    "Qualify Docker",
                    &json!({
                        "change": noisy,
                        "summary": "“Qualify Docker” started work. Open in Hamster: https://foundry.tryhamster.com/#thread=1"
                    })
                ),
                None,
                "thread.updated change={noisy} must not post a noisy status reply"
            );
        }
        assert_eq!(
            status_reply_line(
                "Slack 2-way sync",
                &json!({
                    "change": "held",
                    "summary": "On “Slack 2-way sync”, “Fix merge” needs attention before it can merge. Open in Hamster: https://foundry.tryhamster.com/#thread=1"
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
        assert_eq!(
            status_reply_key("Conflicts with main."),
            status_reply_key("Conflicts with main.")
        );
        assert_ne!(
            status_reply_key("Blocked on retry."),
            status_reply_key("Conflicts with main.")
        );

        let before = channel_parent(
            "Quiet time should say it is minutes",
            "discovery",
            "https://foundry.tryhamster.com/#thread=3",
            &ParentMeta::default(),
        );
        let after = channel_parent(
            "Quiet time should say minutes, and confirm on save",
            "discovery",
            "https://foundry.tryhamster.com/#thread=3",
            &ParentMeta::default(),
        );
        assert_eq!(
            before,
            "*<https://foundry.tryhamster.com/#thread=3|Quiet time should say it is minutes>*\nWorking"
        );
        assert_eq!(
            after,
            "*<https://foundry.tryhamster.com/#thread=3|Quiet time should say minutes, and confirm on save>*\nWorking"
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
            Some("_Demo teammate commented_\nLooks good")
        );
        assert_eq!(
            transcript_line(&json!({
                "line": "Edwin commented on the thread",
                "body": "line one\nline two"
            }))
            .as_deref(),
            Some("_Edwin commented on the thread_\nline one\nline two")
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
        assert_eq!(other, "\n<https://studio.example/m/video|Saving it>");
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
            media_id: None,
            url: "https://studio.example/m/preview".into(),
            caption: String::new(),
            slack_file: None,
        };
        assert_eq!(
            reply_text("Edwin commented on the thread with an image", ""),
            "Edwin commented on the thread with an image"
        );
        assert_eq!(
            fallback_reply_text(
                "https://studio.example",
                "Edwin commented on the thread with an image",
                &[image],
                ""
            ),
            "Edwin commented on the thread with an image\n<https://studio.example/m/preview|Image>"
        );
        assert_eq!(
            reply_text(
                "Edwin commented",
                "\n<https://studio.example/m/video|Saving it>"
            ),
            "Edwin commented: <https://studio.example/m/video|Saving it>"
        );
    }

    #[test]
    fn channel_load_problems_are_plain_and_name_one_action() {
        let problem = |text: &str| channel_load_problem(&AppError::Unavailable(text.into()), false);
        let scope = "Slack refused conversations.list (missing_scope).";
        assert_eq!(
            channel_load_problem(&AppError::Unavailable(scope.into()), true).1,
            "update"
        );
        let (message, action) = problem(scope);
        assert_eq!(action, "permissions");
        assert!(message.contains("OAuth & Permissions"), "{message}");
        for (message, action) in [
            problem("Slack refused conversations.info (ratelimited)."),
            problem("error sending request"),
        ] {
            assert_eq!(action, "refresh");
            assert!(
                message.contains("refresh channels") || message.contains("Refresh channels"),
                "{message}"
            );
            assert!(
                !message.contains("conversations.") && !message.contains('_'),
                "{message}"
            );
        }
    }

    #[test]
    fn a_refused_token_in_either_read_wins_and_other_errors_are_not_slack_problems() {
        let slack = |code: &str| {
            AppError::Unavailable(format!("Slack refused conversations.list ({code})."))
        };
        let picked =
            |list, notices| pick_read_failure(list, notices).map(|e| e.map(|e| e.to_string()));
        assert_eq!(
            picked(Some(slack("ratelimited")), Some(slack("invalid_auth"))).unwrap(),
            Some(slack("invalid_auth").to_string())
        );
        assert_eq!(
            picked(Some(slack("ratelimited")), None).unwrap(),
            Some(slack("ratelimited").to_string())
        );
        assert!(picked(Some(slack("ratelimited")), Some(AppError::NotFound)).is_err());
        assert_eq!(picked(None, None).unwrap(), None);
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
        for flag in [
            "is_shared",
            "is_ext_shared",
            "is_org_shared",
            "is_pending_ext_shared",
        ] {
            let mut shared = private.clone();
            shared[flag] = json!(true);
            assert_eq!(channel_stop(&shared), save_refusal(&shared));
            assert_eq!(channel_stop(&shared), Some(SAVE_OUTSIDE));
        }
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
            "\n<https://studio.example/api/v1/media/abc|The minutes>"
        );
        let channel_line = studio_media_line("https://studio.example", "abc", "<!channel>");
        assert!(!channel_line.contains("<!channel>"));
        assert_eq!(
            channel_line,
            "\n<https://studio.example/api/v1/media/abc|&lt;\u{200b}!channel&gt;>"
        );
        assert_eq!(
            super::super::slack::markdown::gfm_to_slack_mrkdwn(&channel_line),
            "\n<https://studio.example/api/v1/media/abc|&lt;\u{200b}!channel&gt;>"
        );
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
        assert_eq!(
            slack_member_urls(
                public,
                "\n<http://127.0.0.1:31800/m/abc/original/1/sig|Image>"
            ),
            "\n<https://chat.example/m/abc/original/1/sig|Image>"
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_top_level_hint_is_claimed_once_a_day_and_never_in_a_thread()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_thread_list_top_level_hint", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            let post = |in_thread: bool| super::super::Message {
                conversation: "CSYNC".to_owned(),
                thread: "1700.0001".to_owned(),
                in_thread,
                user: "U1".to_owned(),
                text: "where does this go?".to_owned(),
                mention: false,
                mentions_other: false,
                direct: false,
                files: vec![],
            };
            assert!(!claim_hint_for(&pool, install, &post(true)).await?);
            assert!(claim_hint_for(&pool, install, &post(false)).await?);
            assert!(!claim_hint_for(&pool, install, &post(false)).await?);
            assert!(!claim_hint_for(&pool, install, &post(true)).await?);
            // Another person, or the same person in another channel, is told separately.
            assert!(claim_top_level_hint(&pool, install, "CSYNC", "U2").await?);
            assert!(claim_top_level_hint(&pool, install, "COTHER", "U1").await?);
            Ok(())
        })
        .await
    }

    /// `STUDIO_SLACK_API_URL` stub. Channel ids select the audience:
    /// `CREAD` reader plus an unlinked human, `CSPLIT` reader plus a linked non-reader,
    /// `CNONE` only the linked non-reader, `CUNLINK` an unlinked human and a bot,
    /// `CPUB` a public channel.
    async fn stub_slack_audience() -> (String, RecordedFormCalls) {
        let calls: RecordedFormCalls = Arc::new(std::sync::Mutex::new(Vec::new()));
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
                            "is_ext_shared": body.contains("CSHARED"),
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
            let (org, install_id) = super::super::worker::tests::install(&pool).await?;
            let state = test_state(pool.clone()).await;
            let install = Install {
                id: install_id,
                provider: Provider::Slack,
                app_user_id: "UBOT".into(),
                token: "xoxb-test".into(),
                app_version: super::super::slack::MANIFEST_VERSION_ACTIONS,
                managed: true,
            };
            let thread_link = "https://foundry.tryhamster.com/#thread=1";
            let starter_meta = ParentMeta {
                starter: Some("Max Tuzzolino".into()),
                ..Default::default()
            };
            let visible = channel_parent_card("Checkout", "building", thread_link, &starter_meta);
            let visible_hash = visible.render_hash();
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
                &state,
                &install,
                "CREAD",
                readable,
                None,
                "Checkout",
                "building",
                thread_link,
                &visible,
                &held_event,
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
                    posted[0].1.get("text").map(String::as_str),
                    Some("Checkout — Working · Started by Max Tuzzolino"),
                    "parent message fallback text must summarize title and live status"
                );
                let blocks: Vec<Value> = serde_json::from_str(
                    posted[0].1.get("blocks").expect("parent Block Kit blocks"),
                )
                .expect("valid blocks JSON");
                assert_eq!(blocks.len(), 2);
                assert_eq!(
                    blocks[0]["text"]["text"],
                    "*<https://foundry.tryhamster.com/#thread=1|Checkout>*"
                );
                assert_eq!(blocks[1]["type"], "context");
                let elems = blocks[1]["elements"].as_array().unwrap();
                assert_eq!(elems.len(), 1);
                assert_eq!(elems[0]["type"], "mrkdwn");
                assert_eq!(elems[0]["text"], "● *Working* · Started by Max Tuzzolino");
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
                None,
                "Checkout",
                "building",
                thread_link,
                &visible,
                &replay_event,
            )
            .await?;
            assert!(
                calls.lock().unwrap().is_empty(),
                "duplicate status update must not edit parent or post a second reply"
            );

            // A thread.updated event covered by thread.activity (merged) updates parent to
            // Done in place via chat.update but does NOT post a duplicate status reply.
            calls.lock().unwrap().clear();
            let released = channel_parent_card("Checkout", "released", thread_link, &starter_meta);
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
                None,
                "Checkout",
                "released",
                thread_link,
                &released,
                &merged_event,
            )
            .await?;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(
                    posted.len(),
                    1,
                    "merged updates parent to Done only, without duplicating thread.activity reply: {posted:?}"
                );
                assert_eq!(posted[0].0, "chat.update");
                assert_eq!(
                    posted[0].1.get("text").map(String::as_str),
                    Some("Checkout — Done · Started by Max Tuzzolino")
                );
                let blocks: Vec<Value> = serde_json::from_str(
                    posted[0].1.get("blocks").expect("updated parent blocks"),
                )
                .expect("valid blocks JSON");
                let elems = blocks[1]["elements"].as_array().unwrap();
                assert_eq!(elems.len(), 1);
                assert_eq!(elems[0]["type"], "mrkdwn");
                assert_eq!(elems[0]["text"], "✓ Done · Started by Max Tuzzolino");
            }

            // Two linked members, only one can read: the real parent.
            let split = Uuid::new_v4();
            show_in_list(
                &state,
                &install,
                "CSPLIT",
                split,
                None,
                "Checkout",
                "building",
                thread_link,
                &visible,
                &held_event,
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
            let quiet = channel_parent_card("Quiet", "building", thread_link, &starter_meta);
            show_in_list(
                &state,
                &install,
                "CNONE",
                secret,
                None,
                "Quiet",
                "building",
                thread_link,
                &quiet,
                &held_event,
            )
            .await?;
            assert_eq!(
                row(&pool, install_id, secret)
                    .await?
                    .expect("posted with no linked reader")
                    .parent_body_hash,
                quiet.render_hash()
            );

            // A parent previously rewritten to Hidden gets the clean live status card back.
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
                    None,
                    "Checkout",
                    "building",
                    thread_link,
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
                None,
                "Checkout",
                "building",
                thread_link,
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
                &state,
                &install,
                "CPUB",
                public,
                None,
                "Checkout",
                "building",
                thread_link,
                &visible,
                &held_event,
            )
            .await?;
            assert!(row(&pool, install_id, public).await?.is_none());
            upsert_row(&pool, install_id, public, "CSHARED", "7.1", "old").await?;
            calls.lock().unwrap().clear();
            show_in_list(&state, &install, "CSHARED", public, None, "Checkout",
                "building", thread_link, &visible, &held_event).await?;
            assert!(calls.lock().unwrap().is_empty(), "a stopped update must not post or edit");
            let stored = row(&pool, install_id, public).await?.expect("existing mirror parent");
            assert_eq!(stored.channel_id, "CSHARED");
            assert_eq!(stored.parent_ts, "7.1");
            assert_eq!(stored.parent_body_hash, "old");
            // A real replacement parent belongs in a channel with a linked reader of the thread.
            let (reader, _) =
                super::super::worker::tests::linked_member(&pool, org, install_id, "UREADER").await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org).bind(reader).execute(&pool).await?;
            // Every thread belongs to a project; a replacement parent shows the project's thread.
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Sync',$3)")
                .bind(project).bind(org).bind(format!("sync-{project}")).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id,project_id) VALUES($1,$2,'thread',$3,$4)")
                .bind(public).bind(org).bind(reader).bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Checkout','Fixture')")
                .bind(public).execute(&pool).await?;
            crate::media::tests::grant(&pool, org, public, reader, &["read"]).await;
            state.authz.check(reader, org, public, "read").await?;
            upsert_row(&pool, install_id, public, "CREAD", "7.1", "old").await?;
            assert!(reopen_parent(&state, &install, "CREAD", "7.1").await?.is_some());
            calls.lock().unwrap().clear();
            upsert_row(&pool, install_id, public, "CSHARED", "7.1", "old").await?;
            assert!(reopen_parent(&state, &install, "CSHARED", "7.1").await?.is_none());
            let (notice, _) = channel_notice(&state, &install, Some("CSHARED")).await?;
            assert_eq!(notice.as_deref(), Some(SAVE_OUTSIDE));
            assert!(calls.lock().unwrap().is_empty());
            Ok(())
        })
        .await
    }

    #[test]
    fn thread_url_builder_and_root_card_live_status_transitions() {
        let tid = Uuid::parse_str("63e03a8d-3ed2-4079-8e34-f91df3b53f2b").unwrap();
        let url = thread_url_for_origin("https://foundry.tryhamster.com/", tid);
        assert_eq!(
            url,
            "https://foundry.tryhamster.com/threads/63e03a8d-3ed2-4079-8e34-f91df3b53f2b"
        );
        let title = "Measure a delivery sandbox wake on Foundry (after fixes)";

        let working = channel_parent(
            title,
            "building",
            &url,
            &ParentMeta {
                starter: Some("Max Tuzzolino".into()),
                state: Some("running".into()),
                change: Some("started".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            working,
            format!("*<{url}|{title}>*\nWorking · Started by Max Tuzzolino")
        );

        let paused = channel_parent(
            title,
            "building",
            &url,
            &ParentMeta {
                starter: Some("Max Tuzzolino".into()),
                waiting_on: Some("Max Tuzzolino".into()),
                change: Some("question".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            paused,
            format!("*<{url}|{title}>*\nPaused · Waiting on Max Tuzzolino · Started by Max")
        );

        let done = channel_parent(
            title,
            "building",
            &url,
            &ParentMeta {
                starter: Some("Max Tuzzolino".into()),
                state: Some("completed".into()),
                change: Some("completed".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            done,
            format!("*<{url}|{title}>*\nDone · Started by Max Tuzzolino")
        );

        let closed = channel_parent(
            title,
            "closed",
            &url,
            &ParentMeta {
                starter: Some("Max Tuzzolino".into()),
                closed: true,
                ..Default::default()
            },
        );
        assert_eq!(
            closed,
            format!("*<{url}|{title}>*\nClosed · Started by Max Tuzzolino")
        );

        // Pipe and angle brackets in a title are safely escaped inside Slack <url|label>.
        let special = channel_parent(
            "Fix <tag> & a | b",
            "building",
            &url,
            &ParentMeta::default(),
        );
        assert_eq!(
            special,
            format!("*<{url}|Fix &lt;\u{200b}tag&gt; &amp; a ¦ b>*\nWorking")
        );
    }

    #[test]
    fn question_reply_formats_recipient_options_blockquote_and_strips_self_url() {
        let tid = Uuid::parse_str("63e03a8d-3ed2-4079-8e34-f91df3b53f2b").unwrap();
        let self_url = thread_url_for_origin("https://foundry.tryhamster.com", tid);
        let raw_question = concat!(
            "Should the measurement note say 'wake' or 'resume'?\n\n",
            "Answers: wake · resume\n\n",
            "Asked before any coding: this delivery measures how long a stopped delivery sandbox takes to wake, ",
            "and the only intended change is one line at the end of docs/authorization.md. ",
            "Only your own answer counts; it is written into that line as your word, exactly as answered.\n",
            "- This thread: https://foundry.tryhamster.com/#thread=63e03a8d-3ed2-4079-8e34-f91df3b53f2b"
        );

        let formatted =
            format_question_reply(raw_question, &[], Some("Max Tuzzolino"), &self_url, tid)
                .expect("formatted question");

        assert_eq!(
            formatted,
            concat!(
                "*Question for Max Tuzzolino*\n",
                "Should the measurement note say 'wake' or 'resume'?\n",
                "Options: wake · resume\n",
                "Asked before any coding: this delivery measures how long a stopped delivery sandbox takes to wake, ",
                "and the only intended change is one line at the end of docs/authorization.md. ",
                "Only your own answer counts; it is written into that line as your word, exactly as answered."
            )
        );
        assert!(!formatted.contains("foundry.tryhamster.com/#thread="));
        assert!(!formatted.contains("Needs your answer"));
        assert!(!formatted.contains("Asked a teammate"));

        // Fallback header when no recipient is named, plus external URL formatted as <url|label>.
        let with_external = concat!(
            "Which Slack endpoint should we use?\n\n",
            "See https://docs.slack.dev/reference/methods/chat.update for details.\n\n",
            "Second paragraph.\n",
            "- This thread: https://foundry.tryhamster.com/#thread=63e03a8d-3ed2-4079-8e34-f91df3b53f2b"
        );
        let fallback = format_question_reply(
            with_external,
            &["chat.update".into(), "chat.postMessage".into()],
            None,
            &self_url,
            tid,
        )
        .expect("fallback formatted question");
        assert_eq!(
            fallback,
            concat!(
                "*Question*\n",
                "Which Slack endpoint should we use?\n",
                "Options: chat.update · chat.postMessage\n",
                "See <https://docs.slack.dev/reference/methods/chat.update|docs.slack.dev/reference/methods/chat.update> for details.\n",
                "\n",
                "Second paragraph."
            )
        );

        // Deduplication key depends on question id, never on actor-personalized summary wording.
        let q1 = json!({
            "id": "c0d47edc-9ed4-4b0e-87e8-65dfb770c4d3",
            "question": raw_question,
            "respondentId": "69af003d-30a3-4454-b630-4ef581bcc05e"
        });
        assert_eq!(
            question_reply_key(&q1, tid),
            "question:c0d47edc-9ed4-4b0e-87e8-65dfb770c4d3"
        );
    }
    #[test]
    fn inline_image_replies_put_caption_in_image_title_not_message_body() {
        let origin = "https://foundry.tryhamster.com";
        let image_id = "11111111-1111-1111-1111-111111111111";
        let image2_id = "33333333-3333-3333-3333-333333333333";
        let video_id = "22222222-2222-2222-2222-222222222222";
        let preview_url = format!("http://localhost:31765/m/{image_id}/preview/999/sig");
        let public_preview_url = format!("{origin}/m/{image_id}/preview/999/sig");

        // 1. Single image-only upload: caption moves out of the message body into `image.title`.
        let caption = "One click on the first thread link opens the thread the decision came from, with the decision on its timeline.";
        let single_data = json!({
            "line": format!("Max Tuzzolino added an image to the thread: “{caption}”"),
            "media": [{
                "id": image_id,
                "kind": "image",
                "caption": caption,
                "access": true,
                "url": format!("http://localhost:31765/m/{image_id}/original/999/sig"),
                "previewUrl": preview_url,
            }]
        });
        let (mut single_images, single_other, _) =
            activity_media_from_payload(origin, &single_data);
        for image in &mut single_images {
            image.url = for_slack(origin, &image.url);
        }
        let single_other = slack_member_urls(origin, &single_other);
        let single_inline_line = fit_slack(
            &slack_safe(&inline_transcript_line(&single_data, &single_images).unwrap()),
            SLACK_FIT,
        );
        let single_fallback_line = fit_slack(
            &slack_safe(&transcript_line(&single_data).unwrap()),
            SLACK_FIT,
        );
        let single_text = reply_text(&single_inline_line, &single_other);
        assert_eq!(single_text, "Max Tuzzolino added an image to the thread");
        assert!(
            !single_text.contains(caption),
            "image-only message body must not repeat the caption"
        );
        assert!(!single_text.contains("/api/v1/media/"));
        assert!(!single_text.contains("/m/"));

        let single_blocks =
            super::super::slack::transcript_image_blocks(&single_text, &single_images)
                .expect("inline image blocks");
        assert_eq!(single_blocks.len(), 2);
        assert_eq!(single_blocks[0]["type"], "section");
        assert_eq!(
            single_blocks[0]["text"]["text"],
            "Max Tuzzolino added an image to the thread"
        );
        assert_eq!(single_blocks[1]["type"], "image");
        assert_eq!(single_blocks[1]["image_url"], public_preview_url);
        assert_eq!(single_blocks[1]["alt_text"], caption);
        assert_eq!(
            single_blocks[1]["title"],
            json!({"type": "plain_text", "text": caption})
        );

        // Fallback text (used only if Slack refuses blocks) still links the permanent media URL.
        let image_perm = format!("{origin}/api/v1/media/{image_id}");
        let single_fallback =
            fallback_reply_text(origin, &single_fallback_line, &single_images, &single_other);
        assert_eq!(
            single_fallback,
            format!("{single_fallback_line}\n<{image_perm}|{caption}>")
        );

        // 2. Reply with actual message text + attached image: keep real message text in section
        //    and show the image caption in `image.title` above the image.
        let comment_data = json!({
            "line": "Edwin Chow commented on the thread with an image",
            "body": "Here is the updated dark-mode layout.",
            "media": [{
                "id": image_id,
                "kind": "image",
                "caption": "Dark-mode layout after fix",
                "access": true,
                "url": format!("http://localhost:31765/m/{image_id}/original/999/sig"),
                "previewUrl": preview_url,
            }]
        });
        let (mut comment_images, comment_other, _) =
            activity_media_from_payload(origin, &comment_data);
        for image in &mut comment_images {
            image.url = for_slack(origin, &image.url);
        }
        let comment_line = fit_slack(
            &slack_safe(&inline_transcript_line(&comment_data, &comment_images).unwrap()),
            SLACK_FIT,
        );
        let comment_text = reply_text(&comment_line, &comment_other);
        assert_eq!(
            comment_text,
            "_Edwin Chow commented on the thread with an image_\nHere is the updated dark-mode layout."
        );
        assert!(!comment_text.contains("Dark-mode layout after fix"));
        let comment_blocks =
            super::super::slack::transcript_image_blocks(&comment_text, &comment_images)
                .expect("comment image blocks");
        assert_eq!(
            comment_blocks[1]["title"],
            json!({"type": "plain_text", "text": "Dark-mode layout after fix"})
        );
        assert_eq!(comment_blocks[1]["alt_text"], "Dark-mode layout after fix");

        // 3. Mixed media (image + video): inline image uses `image.title`, video keeps its link.
        let mixed_data = json!({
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
        let (mut mixed_images, mixed_other, _) = activity_media_from_payload(origin, &mixed_data);
        for image in &mut mixed_images {
            image.url = for_slack(origin, &image.url);
        }
        let mixed_other = slack_member_urls(origin, &mixed_other);
        let mixed_text = reply_text("Max added an image and a video to the thread", &mixed_other);
        let video_perm = format!("{origin}/api/v1/media/{video_id}");
        assert_eq!(mixed_text.matches(&image_perm).count(), 0);
        assert_eq!(mixed_text.matches(&video_perm).count(), 1);
        assert_eq!(
            mixed_text,
            format!("Max added an image and a video to the thread: <{video_perm}|Walkthrough>")
        );
        let mixed_blocks = super::super::slack::transcript_image_blocks(&mixed_text, &mixed_images)
            .expect("inline image blocks");
        assert_eq!(
            mixed_blocks[1]["alt_text"],
            "Before: held change stays held"
        );
        assert_eq!(
            mixed_blocks[1]["title"],
            json!({"type": "plain_text", "text": "Before: held change stays held"})
        );
        // Fallback text includes both permanent links.
        let mixed_fallback = fallback_reply_text(
            origin,
            "Max added an image and a video to the thread",
            &mixed_images,
            &mixed_other,
        );
        assert_eq!(
            mixed_fallback,
            format!(
                "Max added an image and a video to the thread\n<{image_perm}|Before: held change stays held>\n<{video_perm}|Walkthrough>"
            )
        );

        // 4. Multi-image burst: no hyperlinks in inline text, distinct titles on each block.
        let multi_images = vec![
            super::super::media::Image {
                media_id: None,
                url: public_preview_url.clone(),
                caption: "Before".into(),
                slack_file: None,
            },
            super::super::media::Image {
                media_id: None,
                url: format!("{origin}/m/{image2_id}/preview/999/sig"),
                caption: "After".into(),
                slack_file: None,
            },
        ];
        let multi_text = reply_text("Max added 2 images to the thread", "");
        let multi_blocks = super::super::slack::transcript_image_blocks(&multi_text, &multi_images)
            .expect("multi-image blocks");
        assert_eq!(multi_blocks.len(), 3);
        assert_eq!(
            multi_blocks[1]["title"],
            json!({"type": "plain_text", "text": "Before"})
        );
        assert_eq!(multi_blocks[1]["alt_text"], "Before");
        assert_eq!(
            multi_blocks[2]["title"],
            json!({"type": "plain_text", "text": "After"})
        );
        assert_eq!(multi_blocks[2]["alt_text"], "After");

        // 5. Long caption (> 2000 chars): stripped from lead-in text and cleanly truncated in
        //    `image.title` and `alt_text`.
        let long_caption = "a".repeat(2500);
        let long_data = json!({
            "line": format!("Max added an image to the thread: “{long_caption}”"),
            "media": [{
                "id": image_id,
                "kind": "image",
                "caption": long_caption,
                "access": true,
                "url": format!("http://localhost:31765/m/{image_id}/original/999/sig"),
                "previewUrl": preview_url,
            }]
        });
        let (mut long_images, _, _) = activity_media_from_payload(origin, &long_data);
        for image in &mut long_images {
            image.url = for_slack(origin, &image.url);
        }
        let long_inline = inline_transcript_line(&long_data, &long_images).unwrap();
        assert_eq!(long_inline, "Max added an image to the thread");
        let long_blocks = super::super::slack::transcript_image_blocks(&long_inline, &long_images)
            .expect("long caption blocks");
        let title_text = long_blocks[1]["title"]["text"].as_str().unwrap();
        assert_eq!(title_text.chars().count(), 2000);
        assert!(title_text.ends_with('…'));
        assert_eq!(long_blocks[1]["alt_text"], title_text);

        // 6. Empty caption: alt_text falls back to "Image", title omitted.
        let empty_img = vec![super::super::media::Image {
            media_id: None,
            url: public_preview_url,
            caption: "  ".into(),
            slack_file: None,
        }];
        let empty_blocks = super::super::slack::transcript_image_blocks(
            "Max added an image to the thread",
            &empty_img,
        )
        .expect("empty caption blocks");
        assert_eq!(empty_blocks[1]["alt_text"], "Image");
        assert!(empty_blocks[1].get("title").is_none());
        assert_eq!(
            fallback_reply_text(origin, "Max added an image to the thread", &empty_img, ""),
            format!("Max added an image to the thread\n<{image_perm}|Image>")
        );

        // 7. Video-only upload (no inline images): caption stays in lead-in text untouched.
        let video_only_data = json!({
            "line": "Max added a video to the thread: “Walkthrough”",
            "media": [{
                "id": video_id,
                "kind": "video",
                "caption": "Walkthrough",
                "access": true,
                "url": format!("http://localhost:31765/m/{video_id}/original/999/sig"),
            }]
        });
        let (video_images, _, _) = activity_media_from_payload(origin, &video_only_data);
        assert!(video_images.is_empty());
        assert_eq!(
            inline_transcript_line(&video_only_data, &video_images).unwrap(),
            "Max added a video to the thread: “Walkthrough”"
        );

        // 7b. An HTML page shows its picture inline and keeps the link that opens the page; without
        // a picture it is the link alone, never the page as an image.
        let page_id = "33333333-3333-3333-3333-333333333333";
        let page = |preview: Option<String>| {
            json!({
                "line": "Max added a chart to the thread",
                "media": [{
                    "id": page_id,
                    "kind": "html",
                    "caption": "Callback timings",
                    "access": true,
                    "url": format!("http://localhost:31765/m/{page_id}/original/999/sig"),
                    "previewUrl": preview,
                }]
            })
        };
        let with_picture = page(Some(format!(
            "http://localhost:31765/m/{page_id}/preview/999/sig"
        )));
        let (page_images, page_other, _) = activity_media_from_payload(origin, &with_picture);
        assert_eq!(page_images.len(), 1);
        assert!(page_images[0].url.contains("/preview/"));
        assert_eq!(
            page_other,
            format!("\n<{origin}/api/v1/media/{page_id}|Callback timings>")
        );
        let (bare_images, bare_other, _) = activity_media_from_payload(origin, &page(None));
        assert!(bare_images.is_empty());
        assert_eq!(bare_other, page_other);

        // 8. Legacy/fallback image without a UUID still falls back to linking image.url in fallback text.
        let legacy_img = super::super::media::Image {
            media_id: None,
            url: format!("{origin}/images/legacy.png"),
            caption: "Legacy shot".into(),
            slack_file: None,
        };
        assert_eq!(
            fallback_reply_text(origin, "Posted", std::slice::from_ref(&legacy_img), ""),
            format!("Posted\n<{}|Legacy shot>", legacy_img.url)
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_list_feed_without_a_chosen_project_picks_the_oldest_readable_project()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_thread_list_no_project", |pool| async move {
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
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT','token-ref',8,NULL,'C9')")
                .bind(install_id)
                .bind(org)
                .execute(&pool)
                .await?;

            ensure_list_feed(&state, install_id, owner, None).await?;
            assert!(list_connection(&pool, install_id).await?.is_some());
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_aged_thread_list_connection_renews_and_stays_subscribed() -> anyhow::Result<()>
    {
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

    #[test]
    fn change_activity_mrkdwn_hyperlinks_all_change_states() {
        let project = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let origin = "https://foundry.tryhamster.com/";
        let change_id = "submission:61cd791f-8d0e-820d-b576-4fe4bae57f05";
        let expected_url = "https://foundry.tryhamster.com/projects/6347876f-a50f-4660-8610-786d3694b582/changes/submission:61cd791f-8d0e-820d-b576-4fe4bae57f05";
        let title = "Remove duplicate caption text and hyperlink on Slack inline images";

        let cases = [
            (
                "raised",
                format!("Edwin Chow raised the change “{title}”"),
                format!("Edwin Chow raised the change <{expected_url}|{title}>"),
            ),
            (
                "raised_awaiting",
                format!("Edwin Chow raised the change “{title}”: awaiting review"),
                format!("Edwin Chow raised the change <{expected_url}|{title}>: awaiting review"),
            ),
            (
                "merged",
                format!("Edwin Chow merged the change “{title}”"),
                format!("Edwin Chow merged the change <{expected_url}|{title}>"),
            ),
            (
                "merged_live_in_production",
                format!("Edwin Chow merged the change “{title}” · live in production"),
                format!(
                    "Edwin Chow merged the change <{expected_url}|{title}> · live in production"
                ),
            ),
            (
                "merged_published",
                format!("Edwin Chow merged the change “{title}” · published"),
                format!("Edwin Chow merged the change <{expected_url}|{title}> · published"),
            ),
            (
                "dropped",
                format!("Edwin Chow dropped the change “{title}”"),
                format!("Edwin Chow dropped the change <{expected_url}|{title}>"),
            ),
            (
                "rejected",
                format!("Edwin Chow rejected the change “{title}”"),
                format!("Edwin Chow rejected the change <{expected_url}|{title}>"),
            ),
            (
                "published",
                format!("The change “{title}” is published"),
                format!("The change <{expected_url}|{title}> is published"),
            ),
            (
                "deployed",
                format!("The change “{title}” is live in production"),
                format!("The change <{expected_url}|{title}> is live in production"),
            ),
            (
                "straight_quotes",
                format!("Edwin Chow merged the change \"{title}\""),
                format!("Edwin Chow merged the change <{expected_url}|{title}>"),
            ),
        ];

        for (label, line, expected) in cases {
            let data = json!({
                "change": "change",
                "line": line,
                "about": {
                    "kind": "change",
                    "id": change_id,
                    "title": title,
                },
                "data": {
                    "state": label,
                    "title": title,
                }
            });
            assert_eq!(
                change_activity_mrkdwn(&data, origin, Some(project)).as_deref(),
                Some(expected.as_str()),
                "case {label} should hyperlink the change title without surrounding quotes"
            );
        }

        // Body text stays italic header + blockquote without quotes around the hyperlink.
        let with_body = json!({
            "change": "change",
            "line": format!("Edwin Chow raised the change “{title}”"),
            "body": "Ready for review",
            "about": {
                "kind": "change",
                "id": change_id,
                "title": title,
            },
            "data": {
                "state": "raised",
                "title": title,
            }
        });
        assert_eq!(
            change_activity_mrkdwn(&with_body, origin, Some(project)).as_deref(),
            Some(
                format!(
                    "_Edwin Chow raised the change <{expected_url}|{title}>_\nReady for review"
                )
                .as_str()
            )
        );

        // Resolves projectId directly from event data when the caller has None, and falls back
        // to data.title when about.title is omitted.
        let thread_change_id =
            "thread:34f92582-253a-4bb7-a2f0-236a3564451f:b7aee483-5fff-4c8d-a441-552a65b39a80";
        let from_payload = json!({
            "change": "change",
            "projectId": project.to_string(),
            "line": "Edwin Chow merged the change “Fix retries”",
            "about": {
                "kind": "change",
                "id": thread_change_id,
            },
            "data": {
                "state": "merged",
                "title": "Fix retries",
            }
        });
        assert_eq!(
            change_activity_mrkdwn(&from_payload, "https://foundry.tryhamster.com", None)
                .as_deref(),
            Some(
                "Edwin Chow merged the change <https://foundry.tryhamster.com/projects/6347876f-a50f-4660-8610-786d3694b582/changes/thread:34f92582-253a-4bb7-a2f0-236a3564451f:b7aee483-5fff-4c8d-a441-552a65b39a80|Fix retries>"
            )
        );
    }

    #[test]
    fn change_activity_mrkdwn_escapes_special_characters_and_fits_slack() {
        let project = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let origin = "https://foundry.tryhamster.com";
        let change_id = "submission:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let expected_url = "https://foundry.tryhamster.com/projects/6347876f-a50f-4660-8610-786d3694b582/changes/submission:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let tricky_title = "Fix <script> & \"quotes\" | pipe @channel";
        let data = json!({
            "change": "change",
            "line": format!("A & B <dev> @here merged the change “{tricky_title}” · live in <prod>"),
            "about": {
                "kind": "change",
                "id": change_id,
                "title": tricky_title,
            },
            "data": { "state": "merged" }
        });
        let rendered = change_activity_mrkdwn(&data, origin, Some(project))
            .expect("tricky title should still hyperlink safely");
        assert_eq!(
            rendered,
            format!(
                "A &amp; B &lt;\u{200b}dev&gt; @\u{200b}here merged the change <{expected_url}|Fix &lt;\u{200b}script&gt; &amp; \"quotes\" ¦ pipe @\u{200b}channel> · live in &lt;\u{200b}prod&gt;"
            )
        );

        // Very long title truncates inside the label without breaking `<url|label>` or suffix
        // and leaves no dangling quotes.
        let long_title = "x".repeat(SLACK_FIT + 500);
        let long_data = json!({
            "change": "change",
            "line": format!("Edwin Chow merged the change “{long_title}” · live in production"),
            "about": {
                "kind": "change",
                "id": change_id,
                "title": long_title,
            },
            "data": { "state": "merged" }
        });
        let long_rendered = change_activity_mrkdwn(&long_data, origin, Some(project))
            .expect("long title should fit");
        assert!(long_rendered.chars().count() <= SLACK_FIT);
        assert!(
            long_rendered.starts_with(&format!("Edwin Chow merged the change <{expected_url}|"))
        );
        assert!(long_rendered.ends_with("…> · live in production"));
        assert!(!long_rendered.contains('“') && !long_rendered.contains('”'));
    }

    #[test]
    fn change_activity_mrkdwn_falls_back_when_required_fields_missing() {
        let project = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let origin = "https://foundry.tryhamster.com";
        let base = json!({
            "change": "change",
            "line": "Edwin Chow merged the change “Fix retries”",
            "about": {
                "kind": "change",
                "id": "submission:61cd791f-8d0e-820d-b576-4fe4bae57f05",
                "title": "Fix retries",
            },
            "data": { "state": "merged", "title": "Fix retries" }
        });

        // Non-change activity kind.
        let mut comment = base.clone();
        comment["change"] = json!("comment");
        assert_eq!(
            change_activity_mrkdwn(&comment, origin, Some(project)),
            None
        );

        // Wrong about.kind.
        let mut proposal = base.clone();
        proposal["about"]["kind"] = json!("document");
        assert_eq!(
            change_activity_mrkdwn(&proposal, origin, Some(project)),
            None
        );

        // Missing about.id.
        let mut no_id = base.clone();
        no_id["about"]["id"] = json!("");
        assert_eq!(change_activity_mrkdwn(&no_id, origin, Some(project)), None);

        // Missing title in both about.title and data.title.
        let mut no_title = base.clone();
        no_title["about"]["title"] = json!(null);
        no_title["data"]["title"] = json!(null);
        assert_eq!(
            change_activity_mrkdwn(&no_title, origin, Some(project)),
            None
        );

        // Missing project_id (both arg and payload).
        assert_eq!(change_activity_mrkdwn(&base, origin, None), None);

        // Invalid public_origin.
        assert_eq!(change_activity_mrkdwn(&base, "", Some(project)), None);
        assert_eq!(
            change_activity_mrkdwn(&base, "not-a-url", Some(project)),
            None
        );

        // Line does not contain the quoted title.
        let mut unquoted = base.clone();
        unquoted["line"] = json!("Edwin Chow merged the change");
        assert_eq!(
            change_activity_mrkdwn(&unquoted, origin, Some(project)),
            None
        );

        // Plain fallback still produces the expected unlinked text.
        assert_eq!(
            transcript_line(&no_id).as_deref(),
            Some("Edwin Chow merged the change “Fix retries”")
        );
    }

    #[test]
    fn proposal_decision_activity_mrkdwn_hyperlinks_knowledge_urls() {
        let project = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let doc_id = "24848b0a-7c3e-4d1a-9f12-111122223333";
        let origin = "https://foundry.tryhamster.com/";
        let expected_url = "https://foundry.tryhamster.com/projects/6347876f-a50f-4660-8610-786d3694b582/knowledge/24848b0a-7c3e-4d1a-9f12-111122223333";
        let title = "In a Slack DM, a teammate's messages are grouped per sender";

        let cases = [
            (
                "proposal",
                format!("Edwin Chow brought the proposal “{title}” to the thread"),
                format!("Edwin Chow brought the proposal <{expected_url}|{title}> to the thread"),
                None,
            ),
            (
                "proposal",
                format!("Edwin Chow brought the proposal “{title}” to the thread, waiting on Max"),
                format!(
                    "Edwin Chow brought the proposal <{expected_url}|{title}> to the thread, waiting on Max"
                ),
                None,
            ),
            (
                "decision",
                format!("Max Tuzzolino accepted the proposal “{title}”"),
                format!("Max Tuzzolino accepted the proposal <{expected_url}|{title}>"),
                None,
            ),
            (
                "decision",
                format!("Max Tuzzolino rejected the proposal “{title}”"),
                format!(
                    "_Max Tuzzolino rejected the proposal <{expected_url}|{title}>_\nKeep one card per sender only for open prompts."
                ),
                Some("Keep one card per sender only for open prompts."),
            ),
            (
                "decision",
                format!("Max Tuzzolino retired the proposal “{title}”"),
                format!("Max Tuzzolino retired the proposal <{expected_url}|{title}>"),
                None,
            ),
            (
                "decision",
                format!("Max Tuzzolino accepted the proposal \"{title}\""),
                format!("Max Tuzzolino accepted the proposal <{expected_url}|{title}>"),
                None,
            ),
        ];

        for (kind, line, expected, body) in cases {
            let mut data = json!({
                "change": kind,
                "line": line,
                "about": {
                    "kind": "document",
                    "id": doc_id,
                    "title": title,
                },
                "data": {
                    "title": title,
                }
            });
            if let Some(body) = body {
                data["body"] = json!(body);
            }
            assert_eq!(
                proposal_decision_activity_mrkdwn(&data, origin, Some(project)).as_deref(),
                Some(expected.as_str()),
                "kind {kind} should hyperlink the document title to Hamster Knowledge without surrounding quotes"
            );
        }

        // Resolves projectId directly from payload when caller passes None, and falls back to data.title.
        let from_payload = json!({
            "change": "proposal",
            "projectId": project.to_string(),
            "line": "Edwin Chow brought the proposal “Retry twice” to the thread",
            "about": {
                "kind": "document",
                "id": doc_id,
            },
            "data": {
                "title": "Retry twice",
            }
        });
        assert_eq!(
            proposal_decision_activity_mrkdwn(
                &from_payload,
                "https://foundry.tryhamster.com",
                None
            )
            .as_deref(),
            Some(
                format!(
                    "Edwin Chow brought the proposal <{expected_url}|Retry twice> to the thread"
                )
                .as_str()
            )
        );
    }

    #[test]
    fn proposal_decision_activity_mrkdwn_escapes_special_characters_and_fits_slack() {
        let project = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let doc_id = "24848b0a-7c3e-4d1a-9f12-111122223333";
        let origin = "https://foundry.tryhamster.com";
        let expected_url = "https://foundry.tryhamster.com/projects/6347876f-a50f-4660-8610-786d3694b582/knowledge/24848b0a-7c3e-4d1a-9f12-111122223333";
        let tricky_title = "Use <foo> & bar | baz @channel";
        let data = json!({
            "change": "decision",
            "line": format!("A & B <dev> @here accepted the proposal “{tricky_title}”"),
            "body": "Reason: <ok> & @everyone",
            "about": {
                "kind": "document",
                "id": doc_id,
                "title": tricky_title,
            },
            "data": { "action": "accept" }
        });
        let rendered = proposal_decision_activity_mrkdwn(&data, origin, Some(project))
            .expect("tricky title should still hyperlink safely");
        assert_eq!(
            rendered,
            format!(
                "_A &amp; B &lt;\u{200b}dev&gt; @\u{200b}here accepted the proposal <{expected_url}|Use &lt;\u{200b}foo&gt; &amp; bar ¦ baz @\u{200b}channel>_\nReason: &lt;\u{200b}ok&gt; &amp; @\u{200b}everyone"
            )
        );

        // Very long title truncates inside the label without breaking `<url|label>` or suffix
        // and leaves no dangling quotes.
        let long_title = "y".repeat(SLACK_FIT + 500);
        let long_data = json!({
            "change": "proposal",
            "line": format!("Edwin Chow brought the proposal “{long_title}” to the thread, waiting on Max"),
            "about": {
                "kind": "document",
                "id": doc_id,
                "title": long_title,
            },
            "data": {}
        });
        let long_rendered = proposal_decision_activity_mrkdwn(&long_data, origin, Some(project))
            .expect("long title should fit");
        assert!(long_rendered.chars().count() <= SLACK_FIT);
        assert!(
            long_rendered.starts_with(&format!("Edwin Chow brought the proposal <{expected_url}|"))
        );
        assert!(long_rendered.ends_with("…> to the thread, waiting on Max"));
        assert!(!long_rendered.contains('“') && !long_rendered.contains('”'));
    }

    #[test]
    fn proposal_decision_activity_mrkdwn_falls_back_when_required_fields_missing() {
        let project = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let origin = "https://foundry.tryhamster.com";
        let base = json!({
            "change": "proposal",
            "line": "Edwin Chow brought the proposal “Retry twice” to the thread",
            "about": {
                "kind": "document",
                "id": "24848b0a-7c3e-4d1a-9f12-111122223333",
                "title": "Retry twice",
            },
            "data": { "title": "Retry twice" }
        });

        // Non-proposal/decision activity kind.
        let mut comment = base.clone();
        comment["change"] = json!("comment");
        assert_eq!(
            proposal_decision_activity_mrkdwn(&comment, origin, Some(project)),
            None
        );

        // Wrong about.kind.
        let mut wrong_about = base.clone();
        wrong_about["about"]["kind"] = json!("change");
        assert_eq!(
            proposal_decision_activity_mrkdwn(&wrong_about, origin, Some(project)),
            None
        );

        // Missing or non-UUID about.id.
        let mut no_id = base.clone();
        no_id["about"]["id"] = json!("");
        assert_eq!(
            proposal_decision_activity_mrkdwn(&no_id, origin, Some(project)),
            None
        );
        let mut bad_id = base.clone();
        bad_id["about"]["id"] = json!("not-a-uuid|inject");
        assert_eq!(
            proposal_decision_activity_mrkdwn(&bad_id, origin, Some(project)),
            None
        );

        // Missing title in both about.title and data.title.
        let mut no_title = base.clone();
        no_title["about"]["title"] = json!(null);
        no_title["data"]["title"] = json!(null);
        assert_eq!(
            proposal_decision_activity_mrkdwn(&no_title, origin, Some(project)),
            None
        );

        // Missing project_id (both arg and payload).
        assert_eq!(proposal_decision_activity_mrkdwn(&base, origin, None), None);

        // Invalid public_origin.
        assert_eq!(
            proposal_decision_activity_mrkdwn(&base, "", Some(project)),
            None
        );
        assert_eq!(
            proposal_decision_activity_mrkdwn(&base, "not-a-url", Some(project)),
            None
        );

        // Line does not contain the quoted title.
        let mut unquoted = base.clone();
        unquoted["line"] = json!("Edwin Chow brought a proposal to the thread");
        assert_eq!(
            proposal_decision_activity_mrkdwn(&unquoted, origin, Some(project)),
            None
        );

        // Plain fallback still produces the expected unlinked text.
        assert_eq!(
            transcript_line(&no_id).as_deref(),
            Some("Edwin Chow brought the proposal “Retry twice” to the thread")
        );
    }

    #[test]
    fn overlap_activity_mrkdwn_hyperlinks_thread_urls() {
        let other_thread_id = "1c175b41-badc-46c9-be7a-b6b81432a911";
        let origin = "https://foundry.tryhamster.com/";
        let expected_url =
            "https://foundry.tryhamster.com/threads/1c175b41-badc-46c9-be7a-b6b81432a911";
        let title = "Slack 2-way sync: change activity replies hyperlink the change title";

        // Curly quotes (standard thread_conversation.rs output).
        let curly = json!({
            "change": "overlap",
            "line": format!(
                "This thread overlaps “{title}”: the people on both threads were told, so they can work together or drop one"
            ),
            "about": null,
            "data": {
                "threadId": other_thread_id,
                "title": title,
                "matchedBy": "meaning",
                "p": 0.72,
            }
        });
        assert_eq!(
            overlap_activity_mrkdwn(&curly, origin).as_deref(),
            Some(
                format!(
                    "This thread overlaps <{expected_url}|{title}>: the people on both threads were told, so they can work together or drop one"
                )
                .as_str()
            )
        );

        // Straight quotes are also stripped cleanly.
        let straight = json!({
            "change": "overlap",
            "line": format!(
                "This thread overlaps \"{title}\": the people on both threads were told, so they can work together or drop one"
            ),
            "about": null,
            "data": {
                "threadId": other_thread_id,
                "title": title,
            }
        });
        assert_eq!(
            overlap_activity_mrkdwn(&straight, "https://foundry.tryhamster.com").as_deref(),
            Some(
                format!(
                    "This thread overlaps <{expected_url}|{title}>: the people on both threads were told, so they can work together or drop one"
                )
                .as_str()
            )
        );

        // Title containing an ellipsis matches verbatim.
        let ellipsis_title =
            "Slack 2-way sync: change activity replies hyperlink the change title to its Hamster…";
        let ellipsis = json!({
            "change": "overlap",
            "line": format!(
                "This thread overlaps “{ellipsis_title}”: the people on both threads were told, so they can work together or drop one"
            ),
            "about": null,
            "data": {
                "threadId": other_thread_id,
                "title": ellipsis_title,
            }
        });
        assert_eq!(
            overlap_activity_mrkdwn(&ellipsis, origin).as_deref(),
            Some(
                format!(
                    "This thread overlaps <{expected_url}|{ellipsis_title}>: the people on both threads were told, so they can work together or drop one"
                )
                .as_str()
            )
        );
    }

    #[test]
    fn overlap_activity_mrkdwn_escapes_special_characters_and_fits_slack() {
        let other_thread_id = "1c175b41-badc-46c9-be7a-b6b81432a911";
        let origin = "https://foundry.tryhamster.com";
        let expected_url =
            "https://foundry.tryhamster.com/threads/1c175b41-badc-46c9-be7a-b6b81432a911";
        let tricky_title = "Sync <foo> & bar | baz @channel";
        let data = json!({
            "change": "overlap",
            "line": format!(
                "This thread overlaps “{tricky_title}”: the people on both threads were told, so they can work together or drop one"
            ),
            "about": null,
            "data": {
                "threadId": other_thread_id,
                "title": tricky_title,
            }
        });
        let rendered = overlap_activity_mrkdwn(&data, origin)
            .expect("tricky overlap title should still hyperlink safely");
        assert_eq!(
            rendered,
            format!(
                "This thread overlaps <{expected_url}|Sync &lt;\u{200b}foo&gt; &amp; bar ¦ baz @\u{200b}channel>: the people on both threads were told, so they can work together or drop one"
            )
        );

        // Very long title truncates inside the link label without breaking `<url|label>` or suffix,
        // and leaves no surrounding quotes.
        let long_title = "z".repeat(SLACK_FIT + 500);
        let long_data = json!({
            "change": "overlap",
            "line": format!(
                "This thread overlaps “{long_title}”: the people on both threads were told, so they can work together or drop one"
            ),
            "about": null,
            "data": {
                "threadId": other_thread_id,
                "title": long_title,
            }
        });
        let long_rendered =
            overlap_activity_mrkdwn(&long_data, origin).expect("long overlap title should fit");
        assert!(long_rendered.chars().count() <= SLACK_FIT);
        assert!(long_rendered.starts_with(&format!("This thread overlaps <{expected_url}|")));
        assert!(long_rendered.ends_with(
            "…>: the people on both threads were told, so they can work together or drop one"
        ));
        assert!(!long_rendered.contains('“') && !long_rendered.contains('”'));
    }

    #[test]
    fn overlap_activity_mrkdwn_falls_back_for_private_and_missing_fields() {
        let origin = "https://foundry.tryhamster.com";
        let base = json!({
            "change": "overlap",
            "line": "This thread overlaps “Retry twice”: the people on both threads were told, so they can work together or drop one",
            "about": null,
            "data": {
                "threadId": "1c175b41-badc-46c9-be7a-b6b81432a911",
                "title": "Retry twice",
            }
        });

        // Private overlap stays plain text.
        let private = json!({
            "change": "overlap",
            "line": "This thread overlaps a private thread: the people on both threads were told",
            "about": null,
            "data": {
                "private": true,
                "matchedBy": "meaning",
            }
        });
        assert_eq!(overlap_activity_mrkdwn(&private, origin), None);
        assert_eq!(
            transcript_line(&private).as_deref(),
            Some("This thread overlaps a private thread: the people on both threads were told")
        );

        // Even if private=true is paired with stray fields, never link it.
        let mut private_with_fields = base.clone();
        private_with_fields["data"]["private"] = json!(true);
        assert_eq!(overlap_activity_mrkdwn(&private_with_fields, origin), None);

        // Non-overlap activity kind.
        let mut comment = base.clone();
        comment["change"] = json!("comment");
        assert_eq!(overlap_activity_mrkdwn(&comment, origin), None);

        // Wrong about.kind.
        let mut wrong_about = base.clone();
        wrong_about["about"] =
            json!({"kind": "document", "id": "1c175b41-badc-46c9-be7a-b6b81432a911"});
        assert_eq!(overlap_activity_mrkdwn(&wrong_about, origin), None);

        // Missing or non-UUID threadId.
        let mut no_id = base.clone();
        no_id["data"]["threadId"] = json!(null);
        assert_eq!(overlap_activity_mrkdwn(&no_id, origin), None);

        let mut bad_id = base.clone();
        bad_id["data"]["threadId"] = json!("not-a-uuid|inject");
        assert_eq!(overlap_activity_mrkdwn(&bad_id, origin), None);

        // Missing title.
        let mut no_title = base.clone();
        no_title["data"]["title"] = json!(null);
        assert_eq!(overlap_activity_mrkdwn(&no_title, origin), None);

        // Empty or invalid public_origin.
        assert_eq!(overlap_activity_mrkdwn(&base, ""), None);
        assert_eq!(overlap_activity_mrkdwn(&base, "not-a-url"), None);

        // Line does not contain the quoted title.
        let mut unquoted = base.clone();
        unquoted["line"] =
            json!("This thread overlaps another thread: the people on both threads were told");
        assert_eq!(overlap_activity_mrkdwn(&unquoted, origin), None);

        // Plain fallback still produces the expected unlinked text.
        assert_eq!(
            transcript_line(&no_id).as_deref(),
            Some(
                "This thread overlaps “Retry twice”: the people on both threads were told, so they can work together or drop one"
            )
        );
    }

    #[test]
    fn a_thread_without_a_model_links_both_settings_pages_in_its_slack_thread() {
        let reason = studio_core::error::ModelRefusal::ThreadHasNoModel.sentence();
        let event = |change: &str| {
            json!({
                "eventId": "evt-outcome-1",
                "name": "thread.activity",
                "data": {
                    "entryId": "entry-outcome-1",
                    "threadId": Uuid::new_v4().to_string(),
                    "change": change,
                    "by": null,
                    "about": null,
                    "body": null,
                    "data": {"state": "failed", "reason": reason},
                    "line": format!("Delivery failed: {}", reason.trim_end_matches('.')),
                    "media": [],
                },
            })
        };
        let linked = "Delivery failed: This thread has no AI model to use. Check your keys in \
             [Settings → Personal → Inference → Connections](https://studio.example/#settings/personal-inference?tab=connections), \
             or ask an admin to change the Default model in \
             [Settings → Instance → Inference → Models](https://studio.example/#settings/instance-inference?tab=models)";
        let reply = build_activity_reply(
            &event("outcome"),
            "https://studio.example",
            None,
            Vec::new(),
            "",
        )
        .expect("an outcome builds a reply");
        assert_eq!(reply.kind, ReplyKind::Standard);
        assert_eq!(reply.text, linked);
        assert_eq!(reply.fallback_text, linked);
        // Only why the work ended is Hamster's own text; other lines stay as they are.
        let other = build_activity_reply(
            &event("shared"),
            "https://studio.example",
            None,
            Vec::new(),
            "",
        )
        .expect("another line builds a reply");
        assert!(!other.text.contains("]("), "{}", other.text);
    }

    #[test]
    fn overlap_activity_reply_renders_as_raw_mrkdwn_and_falls_back_to_standard() {
        let origin = "https://foundry.tryhamster.com";
        let thread_id = Uuid::new_v4();
        let other_thread_id = Uuid::parse_str("1c175b41-badc-46c9-be7a-b6b81432a911").unwrap();
        let title = "Fix retry backoff";

        // Mirrors the exact `thread.activity` event shape produced by
        // workspace/overlap.rs -> thread_conversation.rs -> system_mcp/events/activity.rs::payload.
        let event = json!({
            "eventId": "evt-overlap-1",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-overlap-1",
                "threadId": thread_id.to_string(),
                "change": "overlap",
                "at": "2026-12-01T00:00:00Z",
                "by": null,
                "to": [],
                "about": null,
                "body": null,
                "data": {
                    "threadId": other_thread_id,
                    "title": title,
                    "matchedBy": "meaning",
                    "p": 0.81,
                },
                "line": format!(
                    "This thread overlaps “{title}”: the people on both threads were told, so they can work together or drop one"
                ),
                "you": false,
                "media": [],
            },
        });

        let reply = build_activity_reply(&event, origin, None, Vec::new(), "")
            .expect("public overlap event should build a reply");
        assert_eq!(reply.kind, ReplyKind::RawMrkdwn);
        assert_eq!(
            reply.text,
            format!(
                "This thread overlaps <{origin}/threads/{other_thread_id}|{title}>: the people on both threads were told, so they can work together or drop one"
            )
        );
        assert_eq!(reply.fallback_text, reply.text);

        // Private overlap falls back to Standard plain text.
        let private_event = json!({
            "eventId": "evt-overlap-2",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-overlap-2",
                "threadId": thread_id.to_string(),
                "change": "overlap",
                "at": "2026-12-01T00:00:00Z",
                "by": null,
                "to": [],
                "about": null,
                "body": null,
                "data": {
                    "private": true,
                    "matchedBy": "meaning",
                },
                "line": "This thread overlaps a private thread: the people on both threads were told",
                "you": false,
                "media": [],
            },
        });
        let private_reply = build_activity_reply(&private_event, origin, None, Vec::new(), "")
            .expect("private overlap event should build a plain reply");
        assert_eq!(private_reply.kind, ReplyKind::Standard);
        assert_eq!(
            private_reply.text,
            "This thread overlaps a private thread: the people on both threads were told"
        );
    }

    #[test]
    fn consecutive_image_grouping_rules_and_limits() {
        let img = |id: &str, caption: &str| super::super::media::Image {
            media_id: Uuid::parse_str(id).ok(),
            url: format!("https://foundry.tryhamster.com/m/{id}/preview/999/sig"),
            caption: caption.to_owned(),
            slack_file: None,
        };
        let i1 = img("11111111-1111-1111-1111-111111111111", "First screenshot");
        let i2 = img("22222222-2222-2222-2222-222222222222", "Second screenshot");
        let i3 = img("33333333-3333-3333-3333-333333333333", "");

        // Classification: image-only uploads vs mixed media / body text / other activity.
        assert!(is_image_only_upload(
            &json!({"change": "media", "by": {"memberId": "u1", "name": "Edwin Chow"}}),
            std::slice::from_ref(&i1),
            ""
        ));
        assert!(is_image_only_upload(
            &json!({"change": "comment", "about": null, "body": null}),
            std::slice::from_ref(&i1),
            ""
        ));
        assert!(
            !is_image_only_upload(
                &json!({"change": "media"}),
                std::slice::from_ref(&i1),
                "\n[Video](u)"
            ),
            "mixed image + video must not group as image-only"
        );
        assert!(
            !is_image_only_upload(
                &json!({"change": "comment", "about": null, "body": "Look at this"}),
                std::slice::from_ref(&i1),
                ""
            ),
            "comment with body text must preserve text and not group as image-only"
        );
        assert!(!is_image_only_upload(&json!({"change": "media"}), &[], ""));
        assert!(!is_image_only_upload(
            &json!({"change": "change"}),
            std::slice::from_ref(&i1),
            ""
        ));

        // Actor extraction and header formatting.
        assert_eq!(
            activity_actor(&json!({"by": {"memberId": "u1", "name": "Edwin Chow"}})),
            ("u1".into(), "Edwin Chow".into())
        );
        assert_eq!(
            activity_actor(&json!({"line": "Edwin Chow added an image to the thread: “hi”"})),
            ("Edwin Chow".into(), "Edwin Chow".into())
        );
        assert_eq!(
            activity_actor(&json!({})),
            (String::new(), "Someone".into())
        );
        assert_eq!(
            grouped_image_header("Edwin Chow", 1),
            "Edwin Chow shared an image"
        );
        assert_eq!(
            grouped_image_header("Edwin Chow", 2),
            "Edwin Chow shared 2 images"
        );
        assert_eq!(
            grouped_image_header("Edwin Chow", 3),
            "Edwin Chow shared 3 images"
        );
        assert_eq!(grouped_image_header("  ", 1), "Someone shared an image");

        // 1. First image -> Post.
        assert_eq!(
            plan_media_group_action(None, "u1", "Edwin Chow", std::slice::from_ref(&i1)),
            MediaGroupAction::Post {
                header: "Edwin Chow shared an image".into(),
                images: vec![i1.clone()],
            }
        );

        // 2. Consecutive 2nd and 3rd images from same person -> Update same ts.
        let group1 = MediaGroup {
            ts: "200.1".into(),
            actor: "u1".into(),
            images: vec![i1.clone()],
        };
        assert_eq!(
            plan_media_group_action(Some(&group1), "u1", "Edwin Chow", std::slice::from_ref(&i2)),
            MediaGroupAction::Update {
                ts: "200.1".into(),
                header: "Edwin Chow shared 2 images".into(),
                images: vec![i1.clone(), i2.clone()],
            }
        );
        let group2 = MediaGroup {
            ts: "200.1".into(),
            actor: "u1".into(),
            images: vec![i1.clone(), i2.clone()],
        };
        assert_eq!(
            plan_media_group_action(Some(&group2), "u1", "Edwin Chow", std::slice::from_ref(&i3)),
            MediaGroupAction::Update {
                ts: "200.1".into(),
                header: "Edwin Chow shared 3 images".into(),
                images: vec![i1.clone(), i2.clone(), i3.clone()],
            }
        );

        // 3. Different person starts a fresh reply.
        assert_eq!(
            plan_media_group_action(
                Some(&group2),
                "u2",
                "Max Tuzzolino",
                std::slice::from_ref(&i3)
            ),
            MediaGroupAction::Post {
                header: "Max Tuzzolino shared an image".into(),
                images: vec![i3.clone()],
            }
        );

        // 4. 49-image cap rolls over cleanly to a new reply at image 50.
        let full_49 = MediaGroup {
            ts: "200.1".into(),
            actor: "u1".into(),
            images: (0..super::super::slack::MAX_GROUPED_IMAGES)
                .map(|n| {
                    img(
                        &format!("00000000-0000-0000-0000-{n:012}"),
                        &format!("Shot {n}"),
                    )
                })
                .collect(),
        };
        assert_eq!(
            plan_media_group_action(
                Some(&full_49),
                "u1",
                "Edwin Chow",
                std::slice::from_ref(&i3)
            ),
            MediaGroupAction::Post {
                header: "Edwin Chow shared an image".into(),
                images: vec![i3.clone()],
            }
        );

        // 5. 48 existing + 1 new fits within the 49-image cap.
        let almost_full = MediaGroup {
            ts: "200.1".into(),
            actor: "u1".into(),
            images: full_49.images[..48].to_vec(),
        };
        match plan_media_group_action(
            Some(&almost_full),
            "u1",
            "Edwin Chow",
            std::slice::from_ref(&i3),
        ) {
            MediaGroupAction::Update { ts, header, images } => {
                assert_eq!(ts, "200.1");
                assert_eq!(header, "Edwin Chow shared 49 images");
                assert_eq!(images.len(), 49);
            }
            other => panic!("expected Update at 49 images, got {other:?}"),
        }

        // 6. Anonymous upload (empty actor_key) never groups.
        assert_eq!(
            plan_media_group_action(Some(&group1), "", "Someone", std::slice::from_ref(&i2)),
            MediaGroupAction::Post {
                header: "Someone shared an image".into(),
                images: vec![i2],
            }
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_groups_consecutive_images() -> anyhow::Result<()> {
        use axum::{Router, extract::Path, routing::post};
        use std::collections::HashMap;
        use std::sync::{
            Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        };

        let calls: RecordedFormCalls = Arc::new(Mutex::new(vec![]));
        let next_ts = Arc::new(AtomicU64::new(1));
        let fail_updates = Arc::new(AtomicBool::new(false));
        let recorded = calls.clone();
        let ts_counter = next_ts.clone();
        let update_flag = fail_updates.clone();

        let app = Router::new().route(
            "/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let recorded = recorded.clone();
                let ts_counter = ts_counter.clone();
                let update_flag = update_flag.clone();
                async move {
                    let fields: HashMap<String, String> =
                        url::form_urlencoded::parse(body.as_bytes())
                            .into_owned()
                            .collect();
                    if method == "chat.postMessage" || method == "chat.update" {
                        recorded.lock().unwrap().push((method.clone(), fields.clone()));
                    }
                    let response = match method.as_str() {
                        "conversations.info" => json!({
                            "ok": true,
                            "channel": {"id": "CGRP", "is_private": true, "is_archived": false, "is_member": true}
                        }),
                        "chat.postMessage" => {
                            let seq = ts_counter.fetch_add(1, Ordering::SeqCst);
                            let ts = format!("100.{seq}");
                            let mut resp = json!({"ok": true, "channel": "CGRP", "ts": ts});
                            if let Some(thread_ts) = fields.get("thread_ts") {
                                resp["message"] = json!({"thread_ts": thread_ts});
                            }
                            resp
                        }
                        "chat.update" => {
                            if update_flag.load(Ordering::SeqCst) {
                                json!({"ok": false, "error": "message_not_found"})
                            } else {
                                json!({"ok": true, "channel": "CGRP", "ts": fields.get("ts").cloned().unwrap_or_default()})
                            }
                        }
                        _ => json!({"ok": true}),
                    };
                    Json(response)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: ignored test runs isolated; restored before return.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };

        let result = studio_db::test_util::isolated("slack_thread_list_group_images", |pool| async move {
            let (_org, install_id) = super::super::worker::tests::install(&pool).await?;
            let state = test_state(pool.clone()).await;
            let install = Install {
                id: install_id,
                provider: Provider::Slack,
                app_user_id: "UBOT".into(),
                token: "xoxb-test".into(),
                app_version: super::super::slack::MANIFEST_VERSION_FILES,
                managed: true,
            };
            let thread_id = Uuid::new_v4();
            let thread_link = format!("https://foundry.tryhamster.com/#thread={thread_id}");
            let parent_text = channel_parent_card(
                "Group images",
                "building",
                &thread_link,
                &ParentMeta {
                    starter: Some("Edwin Chow".into()),
                    ..Default::default()
                },
            );

            let media_event = |entry_id: &str, member_id: &str, name: &str, media_id: &str, caption: &str| {
                json!({
                    "eventId": format!("evt-{entry_id}"),
                    "name": "thread.activity",
                    "data": {
                        "entryId": entry_id,
                        "threadId": thread_id.to_string(),
                        "change": "media",
                        "by": {"memberId": member_id, "name": name},
                        "line": format!("{name} added an image to the thread: “{caption}”"),
                        "media": [{
                            "id": media_id,
                            "kind": "image",
                            "caption": caption,
                            "access": true,
                            "url": format!("http://localhost/m/{media_id}/original/999/sig"),
                            "previewUrl": format!("http://localhost/m/{media_id}/preview/999/sig"),
                        }]
                    }
                })
            };

            let parse_blocks = |fields: &HashMap<String, String>| -> Vec<Value> {
                serde_json::from_str(fields.get("blocks").expect("blocks JSON")).expect("valid blocks")
            };

            // 1. First image by Edwin -> posts parent (100.1) + 1 image reply (100.2).
            let ev1 = media_event(
                "e1",
                "u-edwin",
                "Edwin Chow",
                "11111111-1111-1111-1111-111111111111",
                "Long caption for image one",
            );
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &ev1).await?;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(posted.len(), 2, "expected parent + 1st image reply: {posted:?}");
                assert_eq!(posted[1].0, "chat.postMessage");
                assert_eq!(posted[1].1.get("thread_ts").map(String::as_str), Some("100.1"));
                assert_eq!(posted[1].1.get("text").map(String::as_str), Some("Edwin Chow shared an image"));
                let blocks = parse_blocks(&posted[1].1);
                assert_eq!(blocks.len(), 2);
                assert_eq!(blocks[0]["text"]["text"], "Edwin Chow shared an image");
                assert_eq!(blocks[1]["alt_text"], "Long caption for image one");
                assert_eq!(
                    blocks[1]["title"],
                    json!({"type": "plain_text", "text": "Long caption for image one"})
                );
            }

            // 2. Second image by Edwin -> chat.update on 100.2 with 2 image blocks.
            calls.lock().unwrap().clear();
            let ev2 = media_event(
                "e2",
                "u-edwin",
                "Edwin Chow",
                "22222222-2222-2222-2222-222222222222",
                "Long caption for image two",
            );
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &ev2).await?;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(posted.len(), 1, "expected 1 chat.update: {posted:?}");
                assert_eq!(posted[0].0, "chat.update");
                assert_eq!(posted[0].1.get("ts").map(String::as_str), Some("100.2"));
                let blocks = parse_blocks(&posted[0].1);
                assert_eq!(blocks.len(), 3);
                assert_eq!(blocks[0]["text"]["text"], "Edwin Chow shared 2 images");
                assert_eq!(blocks[1]["alt_text"], "Long caption for image one");
                assert_eq!(blocks[2]["alt_text"], "Long caption for image two");
                assert_eq!(
                    blocks[1]["title"],
                    json!({"type": "plain_text", "text": "Long caption for image one"})
                );
                assert_eq!(
                    blocks[2]["title"],
                    json!({"type": "plain_text", "text": "Long caption for image two"})
                );
            }

            // 3. Replaying ev2 is deduplicated (no Slack call, no duplicate image block).
            calls.lock().unwrap().clear();
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &ev2).await?;
            assert!(calls.lock().unwrap().is_empty(), "replayed event must not call Slack");

            // 4. Third image by Edwin -> chat.update on 100.2 with 3 image blocks.
            calls.lock().unwrap().clear();
            let ev3 = media_event(
                "e3",
                "u-edwin",
                "Edwin Chow",
                "33333333-3333-3333-3333-333333333333",
                "",
            );
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &ev3).await?;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(posted.len(), 1);
                assert_eq!(posted[0].0, "chat.update");
                assert_eq!(posted[0].1.get("ts").map(String::as_str), Some("100.2"));
                let blocks = parse_blocks(&posted[0].1);
                assert_eq!(blocks.len(), 4);
                assert_eq!(blocks[0]["text"]["text"], "Edwin Chow shared 3 images");
                assert_eq!(blocks[3]["alt_text"], "Image");
                assert!(blocks[3].get("title").is_none());
            }

            // 5. Intervening non-image comment clears group state.
            calls.lock().unwrap().clear();
            let comment = json!({
                "eventId": "evt-c1",
                "name": "thread.activity",
                "data": {
                    "entryId": "c1",
                    "threadId": thread_id.to_string(),
                    "change": "comment",
                    "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                    "line": "Edwin Chow commented on the thread",
                    "body": "Looks good now!"
                }
            });
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &comment).await?;
            assert!(
                row(&pool, install_id, thread_id).await?.expect("row").last_media_group.is_none(),
                "non-image reply must clear last_media_group"
            );

            // 6. Next image by Edwin starts a fresh reply (100.4), not chat.update.
            calls.lock().unwrap().clear();
            let ev4 = media_event(
                "e4",
                "u-edwin",
                "Edwin Chow",
                "44444444-4444-4444-4444-444444444444",
                "After comment",
            );
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &ev4).await?;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(posted.len(), 1);
                assert_eq!(posted[0].0, "chat.postMessage");
                let blocks = parse_blocks(&posted[0].1);
                assert_eq!(blocks[0]["text"]["text"], "Edwin Chow shared an image");
            }

            // 7. Different person (Max) starts a fresh reply (100.5).
            calls.lock().unwrap().clear();
            let ev5 = media_event(
                "e5",
                "u-max",
                "Max Tuzzolino",
                "55555555-5555-5555-5555-555555555555",
                "Max shot 1",
            );
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &ev5).await?;
            let max_ts = row(&pool, install_id, thread_id)
                .await?
                .expect("row")
                .last_media_group
                .expect("max group")
                .ts;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(posted.len(), 1);
                assert_eq!(posted[0].0, "chat.postMessage");
                let blocks = parse_blocks(&posted[0].1);
                assert_eq!(blocks[0]["text"]["text"], "Max Tuzzolino shared an image");
            }

            // 8. chat.update error (message_not_found) falls back cleanly to chat.postMessage and records new ts.
            fail_updates.store(true, Ordering::SeqCst);
            calls.lock().unwrap().clear();
            let ev6 = media_event(
                "e6",
                "u-max",
                "Max Tuzzolino",
                "66666666-6666-6666-6666-666666666666",
                "Max shot 2",
            );
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &ev6).await?;
            fail_updates.store(false, Ordering::SeqCst);
            {
                let posted = calls.lock().unwrap();
                assert_eq!(posted.len(), 2, "expected failed chat.update then fallback chat.postMessage: {posted:?}");
                assert_eq!(posted[0].0, "chat.update");
                assert_eq!(posted[0].1.get("ts").map(String::as_str), Some(max_ts.as_str()));
                assert_eq!(posted[1].0, "chat.postMessage");
                let blocks = parse_blocks(&posted[1].1);
                assert_eq!(blocks.len(), 2);
                assert_eq!(blocks[0]["text"]["text"], "Max Tuzzolino shared an image");
                assert_eq!(blocks[1]["alt_text"], "Max shot 2");
            }
            let updated_group = row(&pool, install_id, thread_id)
                .await?
                .expect("row")
                .last_media_group
                .expect("new group recorded");
            assert_ne!(updated_group.ts, max_ts);
            assert_eq!(updated_group.images.len(), 1);

            // 9. Mixed comment with body text + image preserves text and clears group state.
            calls.lock().unwrap().clear();
            let mixed = json!({
                "eventId": "evt-m1",
                "name": "thread.activity",
                "data": {
                    "entryId": "m1",
                    "threadId": thread_id.to_string(),
                    "change": "comment",
                    "by": {"memberId": "u-max", "name": "Max Tuzzolino"},
                    "line": "Max Tuzzolino commented on the thread with an image",
                    "body": "Check this detail",
                    "media": [{
                        "id": "77777777-7777-7777-7777-777777777777",
                        "kind": "image",
                        "caption": "Detail crop",
                        "access": true,
                        "url": "http://localhost/m/77777777-7777-7777-7777-777777777777/original/999/sig",
                        "previewUrl": "http://localhost/m/77777777-7777-7777-7777-777777777777/preview/999/sig",
                    }]
                }
            });
            show_in_list(&state, &install, "CGRP", thread_id, None, "Group images", "building", &thread_link, &parent_text, &mixed).await?;
            {
                let posted = calls.lock().unwrap();
                assert_eq!(posted.len(), 1);
                assert_eq!(posted[0].0, "chat.postMessage");
                let blocks = parse_blocks(&posted[0].1);
                assert_eq!(blocks[0]["type"], "context");
                assert_eq!(blocks[1]["type"], "section");
                assert_eq!(blocks[1]["text"]["text"], "Check this detail");
                assert_eq!(blocks[2]["type"], "image");
            }
            assert!(
                row(&pool, install_id, thread_id).await?.expect("row").last_media_group.is_none(),
                "mixed comment must clear last_media_group"
            );

            Ok(())
        })
        .await;

        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();
        result
    }

    #[test]
    fn stop_admin_dm_text_covers_all_reasons_and_fallbacks() {
        let origin = Some("https://foundry.tryhamster.com/");
        let cases = [
            (
                StopReason::OutsideWorkspace,
                Some("product-sync"),
                "*Two-way sync paused for #product-sync*",
                "shared outside this workspace",
                "Unshare it in Slack",
            ),
            (
                StopReason::Public,
                Some("eng-threads"),
                "*Two-way sync paused for #eng-threads*",
                "now a public channel",
                "Make it private again in Slack",
            ),
            (
                StopReason::Archived,
                Some("eng-threads"),
                "*Two-way sync paused for #eng-threads*",
                "was archived",
                "Unarchive it in Slack",
            ),
            (
                StopReason::NotInChannel,
                None,
                "*Two-way sync paused for your saved Slack channel*",
                "app was removed from the channel",
                "Re-invite the app in Slack with `/invite`",
            ),
        ];
        for (reason, name, expected_header, expected_reason, expected_resume) in cases {
            let stop = ChannelStop {
                reason,
                channel_name: name.map(str::to_owned),
            };
            let dm = stop_admin_dm_text(&stop, origin);
            assert!(dm.contains(expected_header), "{reason:?}: {dm}");
            assert!(dm.contains(expected_reason), "{reason:?}: {dm}");
            assert!(dm.contains(expected_resume), "{reason:?}: {dm}");
            assert!(
                dm.contains("<https://foundry.tryhamster.com/#settings/organization-agents|Settings → Organization → Agents>"),
                "{reason:?}: {dm}"
            );
            assert!(dm.contains("Hamster"), "{reason:?}: {dm}");
            assert!(!dm.contains("Studio"), "{reason:?}: {dm}");
            assert!(!dm.contains("Supabuild"), "{reason:?}: {dm}");
        }

        // Plain-text fallback when public_origin is unavailable or invalid.
        let stop = ChannelStop {
            reason: StopReason::OutsideWorkspace,
            channel_name: Some("ops&eng".to_owned()),
        };
        let dm_no_origin = stop_admin_dm_text(&stop, None);
        assert!(dm_no_origin.contains("#ops&amp;eng"));
        assert!(dm_no_origin.contains("(Settings → Organization → Agents)"));
        assert!(!dm_no_origin.contains("<http"));
        assert_eq!(agents_settings_url_for_origin(""), None);
        assert_eq!(agents_settings_url_for_origin("not-a-url"), None);
        assert_eq!(
            agents_settings_url_for_origin("https://hamster.example/"),
            Some("https://hamster.example/#settings/organization-agents".to_owned())
        );

        // channel_stop_detail extracts channel name and classifies all 4 external-share flags.
        for flag in [
            "is_shared",
            "is_ext_shared",
            "is_org_shared",
            "is_pending_ext_shared",
        ] {
            let mut ch = json!({
                "name": "product-sync",
                "is_channel": true,
                "is_private": true,
                "is_member": true,
                "is_archived": false
            });
            ch[flag] = json!(true);
            assert_eq!(
                channel_stop_detail(&ch),
                Some(ChannelStop {
                    reason: StopReason::OutsideWorkspace,
                    channel_name: Some("product-sync".to_owned()),
                })
            );
        }
    }

    /// Full stop -> 1 DM to each linked org admin (not non-admin, skipping unlinked admins)
    /// -> retry after transient DM failure -> 0 duplicate DMs on repeat updates -> reset on
    /// channel recovery -> DM again on new stop -> reset on channel change -> all 4 stop reasons.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_stop_notifies_linked_org_admins_once() -> anyhow::Result<()>
    {
        use axum::{Router, extract::Path, routing::post};
        use std::sync::{Arc, Mutex};

        let channel_state: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({
            "ok": true,
            "channel": {
                "id": "CSYNC",
                "name": "product-sync",
                "is_private": true,
                "is_member": true,
                "is_archived": false,
                "is_ext_shared": true
            }
        })));
        let fail_dm_for: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("UADMIN2".into())));
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let state_ref = channel_state.clone();
        let fail_ref = fail_dm_for.clone();
        let calls_ref = calls.clone();

        let app = Router::new().route(
            "/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let state_ref = state_ref.clone();
                let fail_ref = fail_ref.clone();
                let calls_ref = calls_ref.clone();
                async move {
                    let parsed: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
                        serde_json::to_value(
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect::<std::collections::HashMap<String, String>>(),
                        )
                        .unwrap()
                    });
                    if method == "conversations.info" {
                        return axum::Json(state_ref.lock().unwrap().clone());
                    }
                    calls_ref
                        .lock()
                        .unwrap()
                        .push((method.clone(), parsed.clone()));
                    if method == "chat.postMessage" {
                        let target = parsed["channel"].as_str().unwrap_or("");
                        if fail_ref.lock().unwrap().as_deref() == Some(target) {
                            return axum::Json(json!({ "ok": false, "error": "ratelimited" }));
                        }
                        return axum::Json(json!({
                            "ok": true,
                            "channel": target,
                            "ts": "1700000000.000100"
                        }));
                    }
                    axum::Json(json!({ "ok": true, "ts": "1700000000.000100" }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: ignored test runs single-threaded against its own mock Slack server.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };

        let result = studio_db::test_util::isolated("slack_thread_list_stop_dm", |pool| async move {
            let (org, install_id) = super::super::worker::tests::install(&pool).await?;
            let state = test_state(pool.clone()).await;
            let install = Install {
                id: install_id,
                provider: Provider::Slack,
                app_user_id: "UBOT".into(),
                token: "xoxb-test".into(),
                app_version: super::super::slack::MANIFEST_VERSION_ACTIONS,
                managed: true,
            };

            // Create 2 linked org admins, 1 unlinked org admin, and 1 linked non-admin member.
            let (admin1, _) =
                super::super::worker::tests::linked_member(&pool, org, install_id, "UADMIN1")
                    .await?;
            let (admin2, _) =
                super::super::worker::tests::linked_member(&pool, org, install_id, "UADMIN2")
                    .await?;
            let (member, _) =
                super::super::worker::tests::linked_member(&pool, org, install_id, "UMEMBER")
                    .await?;
            let unlinked_admin = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Unlinked Admin')")
                .bind(unlinked_admin)
                .execute(&pool)
                .await?;

            for user in [admin1, admin2, member, unlinked_admin] {
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
                    .bind(org)
                    .bind(user)
                    .execute(&pool)
                    .await?;
            }
            sqlx::query(
                "INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2) ON CONFLICT DO NOTHING",
            )
            .bind(org)
            .bind(admin1)
            .execute(&pool)
            .await?;
            for admin in [admin1, admin2, unlinked_admin] {
                crate::media::tests::grant(&pool, org, org, admin, &["manage_org"]).await;
            }
            crate::media::tests::grant(&pool, org, org, member, &["read"]).await;

            set_channel(&pool, install_id, Some("CSYNC")).await?;

            let origin = "https://foundry.tryhamster.com";
            let thread_id = Uuid::new_v4();
            let thread_link = thread_url_for_origin(origin, thread_id);
            let card = channel_parent_card(
                "Checkout",
                "building",
                &thread_link,
                &ParentMeta::default(),
            );
            let event = json!({
                "eventId": "evt-stop-1",
                "name": "thread.updated",
                "data": { "change": "progress", "summary": "Working" }
            });

            // 1. Externally shared: UADMIN1 gets 1 DM; UADMIN2 fails transiently (claim released);
            //    UMEMBER gets 0 DMs; nothing is posted to CSYNC.
            calls.lock().unwrap().clear();
            show_in_list(
                &state,
                &install,
                "CSYNC",
                thread_id,
                None,
                "Checkout",
                "building",
                &thread_link,
                &card,
                &event,
            )
            .await?;
            {
                let posted = calls.lock().unwrap();
                let targets: Vec<&str> = posted
                    .iter()
                    .filter(|(m, _)| m == "chat.postMessage")
                    .filter_map(|(_, b)| b["channel"].as_str())
                    .collect();
                assert_eq!(targets, vec!["UADMIN1", "UADMIN2"]);
                let dm_text = posted[0].1["text"].as_str().unwrap_or("");
                assert!(dm_text.contains("#product-sync"), "dm: {dm_text}");
                assert!(dm_text.contains("shared outside this workspace"), "dm: {dm_text}");
                assert!(dm_text.contains("Settings → Organization → Agents"), "dm: {dm_text}");
                assert!(dm_text.contains("Hamster"), "dm: {dm_text}");
                assert!(!dm_text.contains("Studio"), "dm: {dm_text}");
                assert!(!dm_text.contains("Supabuild"), "dm: {dm_text}");
            }

            // 2. Second update while still stopped (UADMIN2's DM now succeeds):
            //    UADMIN1 is deduped (0 DMs); UADMIN2 is retried and gets 1 DM.
            *fail_dm_for.lock().unwrap() = None;
            calls.lock().unwrap().clear();
            show_in_list(
                &state,
                &install,
                "CSYNC",
                thread_id,
                None,
                "Checkout",
                "building",
                &thread_link,
                &card,
                &event,
            )
            .await?;
            {
                let posted = calls.lock().unwrap();
                let targets: Vec<&str> = posted
                    .iter()
                    .filter(|(m, _)| m == "chat.postMessage")
                    .filter_map(|(_, b)| b["channel"].as_str())
                    .collect();
                assert_eq!(targets, vec!["UADMIN2"]);
            }

            // 3. Third update while still stopped: 0 DMs to anyone.
            calls.lock().unwrap().clear();
            show_in_list(
                &state,
                &install,
                "CSYNC",
                thread_id,
                None,
                "Checkout",
                "building",
                &thread_link,
                &card,
                &event,
            )
            .await?;
            assert!(calls.lock().unwrap().is_empty(), "must not spam DMs on repeat updates");

            // 4. Channel unshared -> sync resumes and stop-notice state resets.
            *channel_state.lock().unwrap() = json!({
                "ok": true,
                "channel": {
                    "id": "CSYNC",
                    "name": "product-sync",
                    "is_private": true,
                    "is_member": true,
                    "is_archived": false,
                    "is_ext_shared": false
                }
            });
            calls.lock().unwrap().clear();
            show_in_list(
                &state,
                &install,
                "CSYNC",
                thread_id,
                None,
                "Checkout",
                "building",
                &thread_link,
                &card,
                &event,
            )
            .await?;
            {
                let posted = calls.lock().unwrap();
                assert!(
                    posted.iter().any(|(m, b)| m == "chat.postMessage" && b["channel"] == "CSYNC"),
                    "sync must resume posting to CSYNC: {posted:?}"
                );
            }

            // 5. Channel stops again -> both linked admins receive 1 fresh DM each.
            *channel_state.lock().unwrap() = json!({
                "ok": true,
                "channel": {
                    "id": "CSYNC",
                    "name": "product-sync",
                    "is_private": true,
                    "is_member": true,
                    "is_archived": false,
                    "is_ext_shared": true
                }
            });
            calls.lock().unwrap().clear();
            show_in_list(
                &state,
                &install,
                "CSYNC",
                thread_id,
                None,
                "Checkout",
                "building",
                &thread_link,
                &card,
                &event,
            )
            .await?;
            {
                let posted = calls.lock().unwrap();
                let targets: Vec<&str> = posted
                    .iter()
                    .filter(|(m, _)| m == "chat.postMessage")
                    .filter_map(|(_, b)| b["channel"].as_str())
                    .collect();
                assert_eq!(targets, vec!["UADMIN1", "UADMIN2"]);
            }

            // 6. Changing saved channel in Settings resets stop-notice state.
            set_channel(&pool, install_id, Some("COTHER")).await?;
            let remaining: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM slack_thread_list_stop_notices WHERE install_id=$1",
            )
            .bind(install_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(remaining, 0, "changing channel must clear stop notices");

            // 7. Verify remaining 3 stop reasons (public, archived, not_in_channel).
            let other_reasons = [
                (
                    json!({
                        "ok": true,
                        "channel": {
                            "id": "COTHER",
                            "name": "eng-threads",
                            "is_private": false,
                            "is_member": true,
                            "is_archived": false
                        }
                    }),
                    "now a public channel",
                ),
                (
                    json!({
                        "ok": true,
                        "channel": {
                            "id": "COTHER",
                            "name": "eng-threads",
                            "is_private": true,
                            "is_member": true,
                            "is_archived": true
                        }
                    }),
                    "was archived",
                ),
                (
                    json!({ "ok": false, "error": "not_in_channel" }),
                    "app was removed from the channel",
                ),
            ];
            for (mock_info, expected_phrase) in other_reasons {
                *channel_state.lock().unwrap() = mock_info;
                calls.lock().unwrap().clear();
                show_in_list(
                    &state,
                    &install,
                    "COTHER",
                    thread_id,
                    None,
                    "Checkout",
                    "building",
                    &thread_link,
                    &card,
                    &event,
                )
                .await?;
                let posted = calls.lock().unwrap();
                let targets: Vec<&str> = posted
                    .iter()
                    .filter(|(m, _)| m == "chat.postMessage")
                    .filter_map(|(_, b)| b["channel"].as_str())
                    .collect();
                assert_eq!(targets, vec!["UADMIN1", "UADMIN2"]);
                let dm_text = posted[0].1["text"].as_str().unwrap_or("");
                assert!(dm_text.contains(expected_phrase), "dm: {dm_text}");
            }

            Ok(())
        })
        .await;

        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();
        result
    }

    #[test]
    fn studio_media_line_avoids_double_escaping_through_gfm_to_slack_mrkdwn() {
        let origin = "https://studio.example";
        let id = "media-123";
        let url = format!("{origin}/api/v1/media/{id}");

        // `<id>` renders once-escaped (`&lt;\u{200b}id&gt;`), never `&amp;lt;...&amp;gt;`, both
        // directly (for `files.completeUploadExternal` `initial_comment`) and through
        // `gfm_to_slack_mrkdwn`.
        let id_line = studio_media_line(origin, id, "Fix <id> rendering");
        let expected_id = format!("\n<{url}|Fix &lt;\u{200b}id&gt; rendering>");
        assert_eq!(id_line, expected_id);
        let id_mrkdwn = super::super::slack::markdown::gfm_to_slack_mrkdwn(&id_line);
        assert_eq!(id_mrkdwn, expected_id);
        assert!(!id_mrkdwn.contains("&amp;lt;"));
        assert!(!id_mrkdwn.contains("&amp;gt;"));

        // `&`, `>`, `]`, `[`, `(`, `)`, `|`, and backticks stay single-escaped, preserve valid
        // punctuation (parentheses and brackets), and keep `<url|label>` link syntax intact.
        let special_line = studio_media_line(origin, id, "A & B > C ] [x](y) (14/14) | `<id>`");
        let expected_special =
            format!("\n<{url}|A &amp; B &gt; C ] [x](y) (14/14) ¦ &lt;\u{200b}id&gt;>");
        assert_eq!(special_line, expected_special);
        let special_mrkdwn = super::super::slack::markdown::gfm_to_slack_mrkdwn(&special_line);
        assert_eq!(special_mrkdwn, expected_special);
        assert!(!special_mrkdwn.contains("&amp;amp;"));
        assert!(!special_mrkdwn.contains("&amp;gt;"));
        assert_eq!(special_mrkdwn.matches('|').count(), 1);

        // Slack mentions, broadcasts, and autolinks remain neutralized in both mrkdwn and plain fallback.
        let mention_line = studio_media_line(
            origin,
            id,
            "Ping <@U123> <!here> <!channel> <#C123> @here @channel https://evil.test",
        );
        let expected_mention = format!(
            "\n<{url}|Ping &lt;\u{200b}@U123&gt; &lt;\u{200b}!here&gt; &lt;\u{200b}!channel&gt; &lt;\u{200b}#C123&gt; @\u{200b}here @\u{200b}channel https:\u{200b}//evil.test>"
        );
        assert_eq!(mention_line, expected_mention);
        let mention_mrkdwn = super::super::slack::markdown::gfm_to_slack_mrkdwn(&mention_line);
        assert_eq!(mention_mrkdwn, expected_mention);
        let mention_plain = crate::chat::slack::api::plain(&mention_line);
        assert!(!mention_plain.contains("<@U123>"));
        assert!(!mention_plain.contains("<!here>"));
        assert!(!mention_plain.contains("<!channel>"));
        assert!(!mention_plain.contains("<#C123>"));
        assert!(!mention_plain.contains("@here"));
        assert!(!mention_plain.contains("@channel"));
        assert!(!mention_plain.contains("https://"));

        // Adjacent `slack_safe()` callers outside links do not double-escape either.
        let plain_reply = reply_text(
            &fit_slack(
                &slack_safe("Show <id> & > [x](https://evil.test)"),
                SLACK_FIT,
            ),
            &id_line,
        );
        let rendered = crate::chat::slack::api::bounded_section(&plain_reply);
        assert_eq!(
            rendered,
            format!(
                "Show &lt;\u{200b}id&gt; &amp; &gt; [x]\u{200b}(https:\u{200b}//evil.test): <{url}|Fix &lt;\u{200b}id&gt; rendering>"
            )
        );
        assert!(!rendered.contains("&amp;lt;"));
        assert!(!rendered.contains("&amp;amp;"));
        assert!(!rendered.contains("&amp;gt;"));
    }

    #[test]
    fn slack_safe_link_label_neutralizes_backslashes_formatting_and_mixed_case_mentions() {
        let origin = "https://studio.example";
        let id = "media-456";
        let url = format!("{origin}/api/v1/media/{id}");

        // Trailing and mid-string backslashes remain neutralized in both mrkdwn and plain fallback.
        let trailing_bs = studio_media_line(origin, id, r"foo\");
        assert_eq!(trailing_bs, format!("\n<{url}|foo\\\u{200b}>"));
        assert_eq!(
            super::super::slack::markdown::gfm_to_slack_mrkdwn(&trailing_bs),
            format!("\n<{url}|foo\\\u{200b}>")
        );
        assert_eq!(
            crate::chat::slack::api::plain(&trailing_bs),
            "\nfoo\\\u{200b}"
        );

        let mid_bs = studio_media_line(origin, id, r"C:\Users\edwin");
        assert_eq!(
            mid_bs,
            format!("\n<{url}|C:\\\u{200b}Users\\\u{200b}edwin>")
        );
        assert_eq!(
            super::super::slack::markdown::gfm_to_slack_mrkdwn(&mid_bs),
            format!("\n<{url}|C:\\\u{200b}Users\\\u{200b}edwin>")
        );
        assert_eq!(
            crate::chat::slack::api::plain(&mid_bs),
            "\nC:\\\u{200b}Users\\\u{200b}edwin"
        );

        // Slack and GFM inline formatting delimiters are neutralized without altering text.
        let fmt_line = studio_media_line(
            origin,
            id,
            "*bold* **dbl** _italic_ studio_media_line ~strike~ ~~dbl~~",
        );
        let fmt_mrkdwn = super::super::slack::markdown::gfm_to_slack_mrkdwn(&fmt_line);
        assert_eq!(
            fmt_mrkdwn,
            format!(
                "\n<{url}|*\u{200b}bold*\u{200b} *\u{200b}*\u{200b}dbl*\u{200b}*\u{200b} _\u{200b}italic_\u{200b} studio_\u{200b}media_\u{200b}line ~\u{200b}strike~\u{200b} ~\u{200b}~\u{200b}dbl~\u{200b}~\u{200b}>"
            )
        );
        assert!(!fmt_mrkdwn.contains("**"));
        assert!(!fmt_mrkdwn.contains("~~"));
        assert!(!fmt_mrkdwn.contains("__"));

        // Mixed-case broadcast mentions are neutralized; word-boundary non-mentions stay intact.
        let mention_line =
            studio_media_line(origin, id, "Alert @HeRe @CHANNEL @EveryOne! @hereford");
        let mention_mrkdwn = super::super::slack::markdown::gfm_to_slack_mrkdwn(&mention_line);
        assert_eq!(
            mention_mrkdwn,
            format!("\n<{url}|Alert @\u{200b}HeRe @\u{200b}CHANNEL @\u{200b}EveryOne! @hereford>")
        );
        let mention_plain = crate::chat::slack::api::plain(&mention_line);
        assert!(!mention_plain.contains("@HeRe"));
        assert!(!mention_plain.contains("@CHANNEL"));
        assert!(!mention_plain.contains("@EveryOne"));
        assert!(mention_plain.contains("@hereford"));
    }

    #[test]
    fn html_page_verification_evidence_renders_slack_mrkdwn_link_with_punctuation_and_separator() {
        let origin = "https://foundry.tryhamster.com";
        let page_id = "9c15c433-22f4-8e5e-8d56-26dcd47d24f5";
        let caption = "Verification evidence at 1ebba05f: Studio provider_models (14/14), Agent model_selection (8/8), contracts/check_interfaces.py, clippy, and independent review (PASS).";
        let event = json!({
            "eventId": "evt-page-1",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-page-1",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "media",
                "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                "line": format!("Edwin Chow added a page to the thread: “{caption}”"),
                "media": [{
                    "id": page_id,
                    "kind": "html",
                    "caption": caption,
                    "access": true,
                    "url": format!("http://localhost:31765/m/{page_id}/original/999/sig"),
                    "previewUrl": format!("http://localhost:31765/m/{page_id}/preview/999/sig"),
                }]
            }
        });

        let (mut images, videos, other, _) =
            activity_media_from_payload_with_videos(origin, &event["data"], true);
        assert_eq!(images.len(), 1);
        assert!(videos.is_empty());
        for image in &mut images {
            image.url = for_slack(origin, &image.url);
        }
        let other = slack_member_urls(origin, &other);
        let reply = build_activity_reply_with_videos(&event, origin, None, images, videos, &other)
            .expect("html page reply");

        let expected_url = format!("{origin}/api/v1/media/{page_id}");
        // Native upload `initial_comment` path (when `files:write` is enabled).
        let initial_comment = native_image_initial_comment(&reply.kind, &reply.text);
        assert!(
            initial_comment.starts_with(&format!(
                "Edwin Chow added a page to the thread: <{expected_url}|"
            )),
            "expected clean `: <url|caption>` format: {initial_comment}"
        );
        assert!(
            !initial_comment.contains("]("),
            "must never emit raw Markdown link syntax to Slack: {initial_comment}"
        );
        assert!(
            initial_comment.contains("(14/14)")
                && initial_comment.contains("(8/8)")
                && initial_comment.contains("(PASS)"),
            "must preserve parenthesized counts and status in caption: {initial_comment}"
        );
        assert!(initial_comment.ends_with('>'), "{initial_comment}");

        // Block Kit `transcript_image_blocks` path (when `files:write` is absent).
        let blocks = super::super::slack::transcript_image_blocks(&reply.text, &reply.images)
            .expect("html page blocks");
        let section_text = blocks[0]["text"]["text"].as_str().unwrap();
        assert_eq!(section_text, initial_comment);
        assert!(!section_text.contains("]("));

        // Fallback text path (when Slack refuses blocks).
        let fallback_mrkdwn =
            super::super::slack::markdown::gfm_to_slack_mrkdwn(&reply.fallback_text);
        assert!(fallback_mrkdwn.contains(&format!("<{expected_url}|")));
        assert!(!fallback_mrkdwn.contains("]("));
        assert!(fallback_mrkdwn.contains("(14/14)"));
    }

    #[test]
    fn slack_media_link_escapes_special_chars_preserves_brackets_and_rejects_unsafe_urls() {
        let url =
            "https://foundry.tryhamster.com/api/v1/media/11111111-1111-1111-1111-111111111111";
        let caption = "[PASS] Suite (14/14) | A & B <tag> > 0";
        let link = slack_media_link(url, caption, "File");
        assert_eq!(
            link,
            format!("<{url}|[PASS] Suite (14/14) ¦ A &amp; B &lt;\u{200b}tag&gt; &gt; 0>")
        );
        assert_eq!(link.matches('|').count(), 1);
        assert_eq!(
            super::super::slack::markdown::gfm_to_slack_mrkdwn(&link),
            link
        );

        // Non-http(s) schemes, bare schemes, control chars, and Slack control chars are never linked.
        for bad in [
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "ftp://example.com/file",
            "http://",
            "https://",
            "https://example.com/a\x00b",
            "https://example.com/a\x1bb",
            "https://example.com/a|b",
            "https://example.com/a>b",
            "https://example.com/a b",
        ] {
            assert!(!is_valid_studio_url(bad), "must reject unsafe URL: {bad:?}");
            let safe = slack_media_link(bad, "Evidence (1/1)", "File");
            assert_eq!(safe, "Evidence (1/1)", "unsafe URL must not link: {bad:?}");
            assert!(!safe.contains('<') && !safe.contains('>'));
        }

        // Backtick-split and control-char-split broadcast mentions and autolinks are neutralized.
        let split_evasion = slack_safe_link_label(
            "Ping @`channel @\x00here https:`//evil.test https:\x1b//bad.test hi\x00there",
            "File",
        );
        assert_eq!(
            split_evasion,
            "Ping @\u{200b}channel @\u{200b}here https:\u{200b}//evil.test https:\u{200b}//bad.test hithere"
        );
        assert!(!split_evasion.contains("@channel"));
        assert!(!split_evasion.contains("@here"));
        assert!(!split_evasion.contains("https://"));
        assert!(!split_evasion.chars().any(char::is_control));

        // `api::plain` strips valid `<http(s)://url|label>` links but leaves malformed ones with
        // whitespace before `|` intact.
        assert_eq!(
            crate::chat::slack::api::plain("See <https://example.com/a|Evidence> now"),
            "See Evidence now"
        );
        assert_eq!(
            crate::chat::slack::api::plain("Keep <https://example.com foo | bar> intact"),
            "Keep <https://example.com foo | bar> intact"
        );

        // `timeline_media` for items without an `id` also emits Slack mrkdwn `<url|label>`.
        let no_id_payload = json!({
            "media": [{
                "kind": "video",
                "caption": "Clip [v2] (720p)",
                "access": true,
                "url": "http://127.0.0.1:31800/m/abc/original/1/sig",
            }]
        });
        let (images, other) = timeline_media(&no_id_payload);
        assert!(images.is_empty());
        let rewritten = slack_member_urls("https://foundry.tryhamster.com", &other);
        assert_eq!(
            rewritten,
            "\n<https://foundry.tryhamster.com/m/abc/original/1/sig|Clip [v2] (720p)>"
        );
    }

    #[test]
    fn video_mirroring_gates_on_manifest_v9_and_preserves_v8_link_fallback() {
        let origin = "https://foundry.tryhamster.com";
        let video_id = Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
        let event = json!({
            "eventId": "evt-vid-1",
            "name": "thread.activity",
            "data": {
                "entryId": "v1",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "media",
                "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                "line": "Edwin Chow added a video to the thread: “Demo clip”",
                "media": [{
                    "id": video_id.to_string(),
                    "kind": "video",
                    "caption": "Demo clip",
                    "access": true,
                    "url": format!("http://localhost/m/{video_id}/original/999/sig"),
                }]
            }
        });

        // v8 install (`writes_files(8) == false`): video stays a sign-in link in `other`.
        assert!(!super::super::slack::writes_files(8));
        let (v8_images, v8_videos, v8_other, _) =
            activity_media_from_payload_with_videos(origin, &event["data"], false);
        assert!(v8_images.is_empty());
        assert!(v8_videos.is_empty());
        assert!(
            v8_other.contains(&format!("{origin}/api/v1/media/{video_id}")),
            "v8 must keep sign-in link: {v8_other}"
        );
        let v8_reply =
            build_activity_reply_with_videos(&event, origin, None, v8_images, v8_videos, &v8_other)
                .expect("v8 reply");
        assert!(!v8_reply.video_only);
        assert!(v8_reply.videos.is_empty());

        // With video refs on, the parser returns the video, which posts as a thread-page link.
        assert!(super::super::slack::writes_files(9));
        let (v9_images, v9_videos, v9_other, _) =
            activity_media_from_payload_with_videos(origin, &event["data"], true);
        assert!(v9_images.is_empty());
        assert!(v9_other.is_empty());
        assert_eq!(
            v9_videos,
            vec![VideoRef {
                id: video_id,
                caption: "Demo clip".into(),
            }]
        );
        let v9_reply =
            build_activity_reply_with_videos(&event, origin, None, v9_images, v9_videos, &v9_other)
                .expect("v9 reply");
        assert!(v9_reply.video_only);
        assert_eq!(v9_reply.videos.len(), 1);
        assert_eq!(v9_reply.actor_name, "Edwin Chow");

        // A failed v9 upload links the thread page, where the video shows, not a file route.
        let thread_id = Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap();
        let fallback_links = video_fallback_links(origin, thread_id, &v9_reply.videos);
        assert_eq!(
            fallback_links,
            format!("\n<{origin}/threads/{thread_id}|Demo clip>")
        );
    }

    #[test]
    fn mixed_comment_with_body_and_video_is_not_video_only() {
        let origin = "https://foundry.tryhamster.com";
        let video_id = Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
        let event = json!({
            "eventId": "evt-vid-2",
            "name": "thread.activity",
            "data": {
                "entryId": "v2",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "comment",
                "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                "line": "Edwin Chow commented on the thread",
                "body": "Here is the repro recording",
                "media": [{
                    "id": video_id.to_string(),
                    "kind": "video",
                    "caption": "Repro",
                    "access": true,
                    "url": format!("http://localhost/m/{video_id}/original/999/sig"),
                }]
            }
        });
        let (images, videos, other, _) =
            activity_media_from_payload_with_videos(origin, &event["data"], true);
        let reply = build_activity_reply_with_videos(&event, origin, None, images, videos, &other)
            .expect("mixed reply");
        assert!(!reply.video_only);
        assert_eq!(reply.videos.len(), 1);
        assert!(reply.text.contains("Here is the repro recording"));
    }

    #[test]
    fn thread_comment_with_gfm_table_backtick_links_and_bold_code_builds_native_table_reply() {
        let origin = "https://foundry.tryhamster.com";
        let comment_body = "\
Phase 4 Wave 2 landed in [`submission:e091ebce`](https://foundry.tryhamster.com/changes/e091ebce) — cold-start latency dropped **`48.2`** / `37.5` ms (**`-86%` / `-89%`**).

| Metric | Before | After | Delta | Target | Status |
| :--- | ---: | ---: | ---: | ---: | :--- |
| P50 cold start | `340ms` | **`48.2`** | **`-86%`** | `<100ms` | Pass |
| P99 cold start | `350ms` | `37.5` | **`-89%`** | `<100ms` | Pass |

See [`submission:e091ebce`](https://foundry.tryhamster.com/changes/e091ebce) for details.";
        let event = json!({
            "eventId": "evt-md-table-1",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-md-table-1",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "comment",
                "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                "line": "Edwin Chow commented on the thread",
                "body": comment_body,
                "media": []
            }
        });
        let reply = build_activity_reply(&event, origin, None, Vec::new(), "")
            .expect("comment reply with GFM table");
        let ReplyKind::Formatted { blocks } = &reply.kind else {
            panic!("expected ReplyKind::Formatted, got {:?}", reply.kind);
        };
        assert_eq!(
            blocks.len(),
            4,
            "context + section + native table + trailing section"
        );
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            "*Edwin Chow* · commented on the thread"
        );
        assert_eq!(blocks[1]["type"], "section");
        assert_eq!(blocks[2]["type"], "table");
        assert_eq!(blocks[3]["type"], "section");
        assert!(
            blocks[1]["text"]["text"]
                .as_str()
                .unwrap()
                .contains("<https://foundry.tryhamster.com/changes/e091ebce|submission:e091ebce>")
        );
        assert!(
            !blocks[1]["text"]["text"].as_str().unwrap().contains("**"),
            "no stray ** around inline code"
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"blocks": blocks})),
            None
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"text": reply.fallback_text})),
            None
        );
        assert!(
            !reply.fallback_text.contains("| Metric |"),
            "fallback uses bulleted rows, never raw pipe table"
        );
        assert!(
            reply
                .fallback_text
                .contains("• *P50 cold start* — Before: `340ms` · After: `48.2` · Delta: `-86%`")
        );
    }

    #[test]
    fn attributed_thread_change_proposal_and_decision_comments_emit_context_and_section_blocks() {
        let origin = "https://foundry.tryhamster.com";
        let project = Uuid::parse_str("6347876f-a50f-4660-8610-786d3694b582").unwrap();
        let change_id = "submission:61cd791f-8d0e-820d-b576-4fe4bae57f05";
        let doc_id = "24848b0a-7c3e-4d1a-9f12-111122223333";
        let expected_change_url = format!("{origin}/projects/{project}/changes/{change_id}");
        let expected_doc_url = format!("{origin}/projects/{project}/knowledge/{doc_id}");

        // 1. Plain thread comment emits [context, section] with zero quote indents.
        let thread_comment = json!({
            "eventId": "evt-ctx-thread-1",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-ctx-thread-1",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "comment",
                "by": {"memberId": "u-max", "name": "Max Tuzzolino"},
                "line": "Max Tuzzolino commented on the thread",
                "body": "> Keep it clean\nChecked `context` + `section` layout.",
                "media": []
            }
        });
        let thread_reply =
            build_activity_reply(&thread_comment, origin, Some(project), Vec::new(), "")
                .expect("thread comment reply");
        let ReplyKind::Formatted { blocks } = &thread_reply.kind else {
            panic!("expected ReplyKind::Formatted, got {:?}", thread_reply.kind);
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            "*Max Tuzzolino* · commented on the thread"
        );
        assert_eq!(blocks[1]["type"], "section");
        assert_eq!(
            blocks[1]["text"]["text"],
            "Keep it clean\nChecked `context` + `section` layout."
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"blocks": blocks})),
            None
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(
                &json!({"text": thread_reply.fallback_text})
            ),
            None
        );

        // 2. Change activity with body emits [context(linked), section(formatted)].
        let change_with_body = json!({
            "eventId": "evt-ctx-change-1",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-ctx-change-1",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "change",
                "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                "line": "Edwin Chow raised the change “Fix Slack hierarchy”",
                "body": "Ready for review:\n- Emits `context` descriptor\n- Keeps **full-contrast** body",
                "about": {
                    "kind": "change",
                    "id": change_id,
                    "title": "Fix Slack hierarchy"
                },
                "data": {"state": "raised", "title": "Fix Slack hierarchy"},
                "media": []
            }
        });
        let change_reply =
            build_activity_reply(&change_with_body, origin, Some(project), Vec::new(), "")
                .expect("change activity with body");
        let ReplyKind::Formatted { blocks } = &change_reply.kind else {
            panic!("expected ReplyKind::Formatted, got {:?}", change_reply.kind);
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            format!("*Edwin Chow* · raised the change <{expected_change_url}|Fix Slack hierarchy>")
        );
        assert_eq!(blocks[1]["type"], "section");
        assert_eq!(
            blocks[1]["text"]["text"],
            "Ready for review:\n- Emits `context` descriptor\n- Keeps *full-contrast* body"
        );
        assert!(change_reply.fallback_text.starts_with(&format!(
            "_Edwin Chow raised the change <{expected_change_url}|Fix Slack hierarchy>_\n"
        )));
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"blocks": blocks})),
            None
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(
                &json!({"text": change_reply.fallback_text})
            ),
            None
        );

        // 3. Comment directly on a change hyperlinks the change title inside context block.
        let change_comment = json!({
            "eventId": "evt-ctx-change-comment-1",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-ctx-change-comment-1",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "comment",
                "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                "line": "Edwin Chow commented on the change “Fix Slack hierarchy”",
                "body": "Verified `find_quote_indent` returns `None`.",
                "about": {
                    "kind": "change",
                    "id": change_id,
                    "title": "Fix Slack hierarchy"
                },
                "media": []
            }
        });
        let change_comment_reply =
            build_activity_reply(&change_comment, origin, Some(project), Vec::new(), "")
                .expect("change comment reply");
        let ReplyKind::Formatted { blocks } = &change_comment_reply.kind else {
            panic!(
                "expected ReplyKind::Formatted, got {:?}",
                change_comment_reply.kind
            );
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            format!(
                "*Edwin Chow* · commented on the change <{expected_change_url}|Fix Slack hierarchy>"
            )
        );
        assert_eq!(blocks[1]["type"], "section");
        assert_eq!(
            blocks[1]["text"]["text"],
            "Verified `find_quote_indent` returns `None`."
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"blocks": blocks})),
            None
        );

        // 4. Decision with rationale body emits [context(linked), section].
        let decision_with_body = json!({
            "eventId": "evt-ctx-decision-1",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-ctx-decision-1",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "decision",
                "by": {"memberId": "u-max", "name": "Max Tuzzolino"},
                "line": "Max Tuzzolino rejected the proposal “Group DM cards”",
                "body": "> Old rationale\nKeep one card per sender only for open prompts.",
                "about": {
                    "kind": "document",
                    "id": doc_id,
                    "title": "Group DM cards"
                },
                "data": {"action": "reject", "title": "Group DM cards"},
                "media": []
            }
        });
        let decision_reply =
            build_activity_reply(&decision_with_body, origin, Some(project), Vec::new(), "")
                .expect("decision with body");
        let ReplyKind::Formatted { blocks } = &decision_reply.kind else {
            panic!(
                "expected ReplyKind::Formatted, got {:?}",
                decision_reply.kind
            );
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            format!("*Max Tuzzolino* · rejected the proposal <{expected_doc_url}|Group DM cards>")
        );
        assert_eq!(blocks[1]["type"], "section");
        assert_eq!(
            blocks[1]["text"]["text"],
            "Old rationale\nKeep one card per sender only for open prompts."
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"blocks": blocks})),
            None
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(
                &json!({"text": decision_reply.fallback_text})
            ),
            None
        );

        // 5. Body-less change status update stays ReplyKind::RawMrkdwn.
        let merged_status = json!({
            "eventId": "evt-ctx-change-merged",
            "name": "thread.activity",
            "data": {
                "entryId": "entry-ctx-change-merged",
                "threadId": "33333333-3333-3333-3333-333333333333",
                "change": "change",
                "by": {"memberId": "u-edwin", "name": "Edwin Chow"},
                "line": "Edwin Chow merged the change “Fix Slack hierarchy”",
                "body": null,
                "about": {
                    "kind": "change",
                    "id": change_id,
                    "title": "Fix Slack hierarchy"
                },
                "data": {"state": "merged", "title": "Fix Slack hierarchy"},
                "media": []
            }
        });
        let merged_reply =
            build_activity_reply(&merged_status, origin, Some(project), Vec::new(), "")
                .expect("merged status reply");
        assert_eq!(merged_reply.kind, ReplyKind::RawMrkdwn);
        assert_eq!(
            merged_reply.text,
            format!("Edwin Chow merged the change <{expected_change_url}|Fix Slack hierarchy>")
        );
    }

    #[test]
    fn permanent_list_error_distinguishes_dead_channel_from_transient_slack_failure() {
        for permanent in [
            "Slack refused chat.postMessage (not_in_channel).",
            "Slack refused chat.postMessage (channel_not_found).",
            "Slack refused chat.postMessage (is_archived).",
            "Slack refused chat.postMessage (invalid_auth).",
            "Slack refused chat.postMessage (account_inactive).",
            "Slack refused chat.postMessage (token_revoked).",
            "Slack refused chat.postMessage (missing_scope).",
            "Slack posted outside the thread.",
            "Slack refused chat.postMessage (no_permission).",
            "Slack refused chat.postMessage (restricted_action).",
            "Slack refused chat.postMessage (restricted_action_read_only_channel).",
            "Slack refused chat.postMessage (restricted_action_thread_only_channel).",
            "Slack refused chat.postMessage (restricted_action_non_threadable_channel).",
            "Slack refused chat.postMessage (restricted_action_thread_locked).",
            "Slack refused chat.postMessage (posting_to_channel_denied).",
            "Slack refused chat.postMessage (ekm_access_denied).",
            "Slack refused chat.postMessage (messages_tab_disabled).",
            "Slack refused chat.postMessage (token_expired).",
            "Slack refused chat.postMessage (not_authed).",
            "Slack refused chat.postMessage (not_allowed_token_type).",
            "Slack refused chat.postMessage (team_access_not_granted).",
        ] {
            let err = AppError::Unavailable(permanent.into());
            assert!(
                is_permanent_list_error(&err),
                "expected permanent Slack error: {permanent}"
            );
        }
        for transient in [
            "Slack refused chat.postMessage (ratelimited).",
            "Slack refused chat.postMessage (service_unavailable).",
            "Slack refused chat.postMessage (internal_error).",
            "Slack refused chat.postMessage (org_login_required).",
            "Slack returned HTTP 502 Bad Gateway",
            "connection reset by peer",
        ] {
            let err = AppError::Unavailable(transient.into());
            assert!(
                !is_permanent_list_error(&err),
                "expected transient Slack error to retry: {transient}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_origin_refusal_never_holds_the_sync_channel()
    -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path, http::StatusCode, routing::post};
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        // What the origin conversation answers, and every post that reached the sync channel.
        let refusal = Arc::new(Mutex::new("service_unavailable".to_owned()));
        let sync_posts: RecordedFormCalls = Arc::new(Mutex::new(Vec::new()));
        let ts_seq = Arc::new(AtomicUsize::new(1));
        let app = Router::new().route(
            "/{method}",
            post({
                let refusal = refusal.clone();
                let sync_posts = sync_posts.clone();
                let ts_seq = ts_seq.clone();
                move |Path(method): Path<String>, body: String| {
                    let refusal = refusal.clone();
                    let sync_posts = sync_posts.clone();
                    let ts_seq = ts_seq.clone();
                    async move {
                        let fields: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect();
                        let channel = fields.get("channel").cloned().unwrap_or_default();
                        match method.as_str() {
                            "conversations.info" => (
                                StatusCode::OK,
                                Json(json!({
                                    "ok": true,
                                    "channel": {
                                        "id": channel,
                                        "is_private": true,
                                        "is_archived": false,
                                        "is_mpim": false,
                                        "is_member": true
                                    }
                                })),
                            ),
                            "chat.postMessage" => {
                                if channel == "CORIGIN" {
                                    let code = refusal.lock().unwrap().clone();
                                    return (
                                        StatusCode::OK,
                                        Json(json!({"ok": false, "error": code})),
                                    );
                                }
                                sync_posts
                                    .lock()
                                    .unwrap()
                                    .push((channel.clone(), fields.clone()));
                                let n = ts_seq.fetch_add(1, Ordering::SeqCst);
                                (
                                    StatusCode::OK,
                                    Json(json!({"ok": true, "channel": channel, "ts": format!("1700.{n}")})),
                                )
                            }
                            "chat.update" => (
                                StatusCode::OK,
                                Json(json!({
                                    "ok": true,
                                    "channel": channel,
                                    "ts": fields.get("ts").cloned().unwrap_or_default()
                                })),
                            ),
                            _ => (StatusCode::OK, Json(json!({"ok": true}))),
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let _env_guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;
        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "test-harness-secret");
        }

        let calls = sync_posts.clone();
        let answer = refusal.clone();
        let result = studio_db::test_util::isolated("slack_origin_final_refusal", |pool| async move {
            let state = test_state(pool.clone()).await;
            let owner = Uuid::new_v4();
            let project_id = Uuid::new_v4();
            let install_id = Uuid::new_v4();

            sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'owner@final.test','Edwin Chow')")
                .bind(owner)
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                .bind(project_id)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$2,'project','{}',$4)")
                .bind(project_id)
                .bind(org)
                .bind(project_id)
                .bind(owner)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel,origin_feedback) \
                 VALUES($1,$2,'slack','TFINAL','UBOT',$3,9,$4,'CSYNC',true)",
            )
            .bind(install_id)
            .bind(org)
            .bind(format!("system-project-{install_id}-{}", Uuid::new_v4()))
            .bind(project_id)
            .execute(&pool)
            .await?;

            let thread = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)",
            )
            .bind(thread)
            .bind(org)
            .bind(project_id)
            .bind(owner)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Fix Slack app icon','Fix it','discovery')",
            )
            .bind(thread)
            .execute(&pool)
            .await?;
            // The thread started in a conversation that is not the sync channel, so the sync
            // channel posts its own card for the activity.
            sqlx::query(
                "INSERT INTO intelligence_channel_threads \
                 (org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread) \
                 VALUES($1,$2,'TFINAL','CORIGIN:1700.0001',$3,$4,ARRAY[$4],'CORIGIN','1700.0001')",
            )
            .bind(org)
            .bind(install_id)
            .bind(thread)
            .bind(owner)
            .execute(&pool)
            .await?;

            let activity = |entry: Uuid| {
                json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": thread.to_string(),
                        "entryId": entry.to_string(),
                        "change": "change",
                        "by": { "id": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow raised a change",
                        "about": { "id": Uuid::new_v4().to_string(), "title": "Update Hamster Slack icon" }
                    }
                })
                .to_string()
            };

            // A refusal that clears on its own still waits for the next sweep, and the sync
            // channel gets its post now.
            let refused = project(&state, &activity(Uuid::new_v4())).await;
            let error = refused.expect_err("a transient origin refusal stays queued for a retry");
            assert!(error.to_string().contains("service_unavailable"), "{error}");
            assert!(
                calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(channel, _)| channel == "CSYNC"),
                "the sync channel post must still happen: {:?}",
                calls.lock().unwrap()
            );

            // A refusal that cannot clear is not retried at all, and the feed stays unblocked.
            calls.lock().unwrap().clear();
            *answer.lock().unwrap() = "no_permission".to_owned();
            sqlx::query("DELETE FROM slack_thread_list_rows WHERE install_id=$1 AND resource_id=$2")
                .bind(install_id)
                .bind(thread)
                .execute(&pool)
                .await?;
            project(&state, &activity(Uuid::new_v4()))
                .await
                .expect("a final origin refusal must not hold the feed");
            assert!(
                calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(channel, _)| channel == "CSYNC"),
                "the sync channel post must still happen: {:?}",
                calls.lock().unwrap()
            );
            Ok(())
        })
        .await;

        // SAFETY: restore process environment after the stub calls complete.
        unsafe {
            match prev_slack {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
            match prev_gcloud {
                Some(value) => std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", value),
                None => std::env::remove_var("STUDIO_PROJECT_SECRETS_GCLOUD"),
            }
            match prev_project {
                Some(value) => std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", value),
                None => std::env::remove_var("STUDIO_PROJECT_SECRETS_PROJECT"),
            }
            match prev_secret {
                Some(value) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", value),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
        }
        if let Some(dir) = cli.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
        server.abort();
        result
    }

    fn fake_secret_cli() -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("thread-list-secret-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create fake secret dir");
        let path = dir.join("gcloud");
        std::fs::write(&path, "#!/bin/sh\nprintf xoxb-test\n").expect("write fake gcloud");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake gcloud");
        path
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_sweep_retries_failed_delivery_and_survives_mid_sweep_restart()
    -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path, http::StatusCode, routing::post};
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        // Mode: 0 = ok, 1 = transient HTTP 500 on chat.postMessage, 2 = permanent channel_not_found.
        let mode = Arc::new(AtomicUsize::new(1));
        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let ts_seq = Arc::new(AtomicUsize::new(1));

        let app = Router::new().route(
            "/{method}",
            post({
                let mode = mode.clone();
                let calls = calls.clone();
                let ts_seq = ts_seq.clone();
                move |Path(method): Path<String>, body: String| {
                    let mode = mode.clone();
                    let calls = calls.clone();
                    let ts_seq = ts_seq.clone();
                    async move {
                        let fields: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect();
                        if method == "chat.postMessage" || method == "chat.update" {
                            calls.lock().unwrap().push((method.clone(), fields.clone()));
                        }
                        match method.as_str() {
                            "conversations.info" => (
                                StatusCode::OK,
                                Json(json!({
                                    "ok": true,
                                    "channel": {"id": "CDUR", "is_private": true, "is_archived": false, "is_member": true}
                                })),
                            ),
                            "chat.postMessage" => match mode.load(Ordering::SeqCst) {
                                1 => (
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(json!({"ok": false, "error": "internal_error"})),
                                ),
                                2 => (
                                    StatusCode::OK,
                                    Json(json!({"ok": false, "error": "channel_not_found"})),
                                ),
                                _ => {
                                    let seq = ts_seq.fetch_add(1, Ordering::SeqCst);
                                    let ts = format!("200.{seq}");
                                    let mut resp =
                                        json!({"ok": true, "channel": "CDUR", "ts": ts});
                                    if let Some(thread_ts) = fields.get("thread_ts") {
                                        resp["message"] = json!({"thread_ts": thread_ts});
                                    }
                                    (StatusCode::OK, Json(resp))
                                }
                            },
                            "chat.update" => (
                                StatusCode::OK,
                                Json(json!({"ok": true, "channel": "CDUR", "ts": fields.get("ts").cloned().unwrap_or_default()})),
                            ),
                            _ => (StatusCode::OK, Json(json!({"ok": true}))),
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        // SAFETY: ignored database test runs isolated; env vars restored before return.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &url);
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "test-media-link-secret-for-isolated-smoke-0123456789",
            );
        }

        let result = studio_db::test_util::isolated("slack_sweep_durable_delivery", |pool| {
            let mode = mode.clone();
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Edwin Chow',$2)")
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
                let thread_id = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
                    .bind(thread_id)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Durable Slack Sync','Verify sweep commits after delivery','building')")
                    .bind(thread_id)
                    .execute(&pool)
                    .await?;

                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'CDUR')")
                    .bind(install_id)
                    .bind(org)
                    .bind(&token_ref)
                    .bind(project)
                    .execute(&pool)
                    .await?;

                ensure_list_feed(&state, install_id, owner, Some(project)).await?;
                let connection = list_connection(&pool, install_id)
                    .await?
                    .expect("thread_list_connection");
                let activity_sub: String = sqlx::query_scalar(
                    "SELECT id FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat-thread-list' AND event='thread.activity'",
                )
                .bind(connection)
                .fetch_one(&pool)
                .await?;
                let cursor_before: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                    "SELECT observed_through FROM mcp_event_subscriptions WHERE id=$1",
                )
                .bind(&activity_sub)
                .fetch_one(&pool)
                .await?;

                let mut conn = pool.acquire().await?;
                let entry_id = crate::thread_conversation::record(
                    &mut conn,
                    crate::thread_conversation::Entry {
                        org,
                        project: Some(project),
                        thread: Some(thread_id),
                        actor: Some(owner),
                        kind: "comment",
                        subject: None,
                        addressed: Vec::new(),
                        body: Some("Must survive Slack 500 and restart"),
                        data: json!({}),
                        operation: format!("comment:durable:{thread_id}"),
                    },
                )
                .await?;
                drop(conn);

                // 1. Transient Slack 500 during sweep: observation and cursor must NOT commit.
                mode.store(1, Ordering::SeqCst);
                crate::system_mcp::events::sweep(&state, &crate::webhooks::Sender::loopback())
                    .await?;

                let obs_after_fail: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
                )
                .bind(&activity_sub)
                .bind(entry_id)
                .fetch_one(&pool)
                .await?;
                let cursor_after_fail: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                    "SELECT observed_through FROM mcp_event_subscriptions WHERE id=$1",
                )
                .bind(&activity_sub)
                .fetch_one(&pool)
                .await?;
                let slack_events_after_fail: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_events WHERE install_id=$1 AND resource_id=$2",
                )
                .bind(install_id)
                .bind(thread_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(obs_after_fail, 0, "failed delivery must not commit observation");
                assert_eq!(
                    cursor_after_fail, cursor_before,
                    "failed delivery must not advance observed_through"
                );
                assert_eq!(slack_events_after_fail, 0);

                // 2. Slack recovers: next sweep retries durably from Postgres and commits.
                calls.lock().unwrap().clear();
                mode.store(0, Ordering::SeqCst);
                crate::system_mcp::events::sweep(&state, &crate::webhooks::Sender::loopback())
                    .await?;

                let obs_after_ok: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
                )
                .bind(&activity_sub)
                .bind(entry_id)
                .fetch_one(&pool)
                .await?;
                let cursor_after_ok: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                    "SELECT observed_through FROM mcp_event_subscriptions WHERE id=$1",
                )
                .bind(&activity_sub)
                .fetch_one(&pool)
                .await?;
                let slack_events_after_ok: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_events WHERE install_id=$1 AND resource_id=$2 AND event_key=$3",
                )
                .bind(install_id)
                .bind(thread_id)
                .bind(entry_id.to_string())
                .fetch_one(&pool)
                .await?;
                assert_eq!(obs_after_ok, 1, "observation must commit once delivery succeeds");
                assert!(
                    cursor_after_ok > cursor_before,
                    "observed_through must advance once all deliveries succeed"
                );
                assert_eq!(slack_events_after_ok, 1);
                {
                    let posted = calls.lock().unwrap();
                    assert_eq!(posted.len(), 2, "expected parent + comment reply: {posted:?}");
                    assert!(
                        posted[1]
                            .1
                            .get("text")
                            .is_some_and(|t| t.contains("Must survive Slack 500 and restart")),
                        "reply text should contain comment body: {:?}",
                        posted[1]
                    );
                }

                // 3. Simulated crash AFTER Slack delivery + slack_thread_list_events commit,
                //    BEFORE mcp_event_observations commit: replay must NOT duplicate Slack posts.
                sqlx::query(
                    "DELETE FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
                )
                .bind(&activity_sub)
                .bind(entry_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "UPDATE mcp_event_subscriptions SET observed_through=$2 WHERE id=$1",
                )
                .bind(&activity_sub)
                .bind(cursor_before)
                .execute(&pool)
                .await?;
                calls.lock().unwrap().clear();

                crate::system_mcp::events::sweep(&state, &crate::webhooks::Sender::loopback())
                    .await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "replay after mid-sweep crash must not duplicate Slack posts"
                );
                let obs_after_replay: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
                )
                .bind(&activity_sub)
                .bind(entry_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(obs_after_replay, 1, "replay must re-commit observation");

                // 4. Permanent channel error (channel_not_found) must skip and advance cursor
                //    so a dead channel never wedges the sweep.
                let mut conn = pool.acquire().await?;
                let second_entry = crate::thread_conversation::record(
                    &mut conn,
                    crate::thread_conversation::Entry {
                        org,
                        project: Some(project),
                        thread: Some(thread_id),
                        actor: Some(owner),
                        kind: "comment",
                        subject: None,
                        addressed: Vec::new(),
                        body: Some("Dead channel must not wedge"),
                        data: json!({}),
                        operation: format!("comment:dead-channel:{thread_id}"),
                    },
                )
                .await?;
                drop(conn);
                mode.store(2, Ordering::SeqCst);
                crate::system_mcp::events::sweep(&state, &crate::webhooks::Sender::loopback())
                    .await?;
                let obs_dead: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
                )
                .bind(&activity_sub)
                .bind(second_entry)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    obs_dead, 1,
                    "permanent Slack channel error must commit observation and not wedge sweep"
                );
                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
        }
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_media_attach_ready_records_and_mirrors_to_slack()
    -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path, routing::post};
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let ts_seq = Arc::new(AtomicUsize::new(1));

        let app = Router::new().route(
            "/{method}",
            post({
                let calls = calls.clone();
                let ts_seq = ts_seq.clone();
                move |Path(method): Path<String>, body: String| {
                    let calls = calls.clone();
                    let ts_seq = ts_seq.clone();
                    async move {
                        let fields: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect();
                        if method == "chat.postMessage" || method == "chat.update" {
                            calls.lock().unwrap().push((method.clone(), fields.clone()));
                        }
                        let response = match method.as_str() {
                            "conversations.info" => json!({
                                "ok": true,
                                "channel": {"id": "CMED", "is_private": true, "is_archived": false, "is_member": true}
                            }),
                            "chat.postMessage" => {
                                let seq = ts_seq.fetch_add(1, Ordering::SeqCst);
                                let ts = format!("300.{seq}");
                                let mut resp = json!({"ok": true, "channel": "CMED", "ts": ts});
                                if let Some(thread_ts) = fields.get("thread_ts") {
                                    resp["message"] = json!({"thread_ts": thread_ts});
                                }
                                resp
                            }
                            "chat.update" => {
                                json!({"ok": true, "channel": "CMED", "ts": fields.get("ts").cloned().unwrap_or_default()})
                            }
                            _ => json!({"ok": true}),
                        };
                        Json(response)
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        // SAFETY: ignored database test runs isolated; env vars restored before return.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &url);
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "test-media-link-secret-for-isolated-smoke-0123456789",
            );
        }

        let result = studio_db::test_util::isolated("slack_media_attach_ready", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Edwin Chow',$2)")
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
                let thread_id = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
                    .bind(thread_id)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Ready Media Attach','Attach already-ready media to thread','building')")
                    .bind(thread_id)
                    .execute(&pool)
                    .await?;

                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'CMED')")
                    .bind(install_id)
                    .bind(org)
                    .bind(&token_ref)
                    .bind(project)
                    .execute(&pool)
                    .await?;

                ensure_list_feed(&state, install_id, owner, Some(project)).await?;

                // Create an already-Ready media item with NO thread attachment yet.
                let media_id = Uuid::new_v4();
                let media_sha = "b".repeat(64);
                let object_ref = json!({
                    "store": "test",
                    "key": format!("media/{media_id}"),
                    "version": "v1",
                    "sha256": &media_sha,
                });
                sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',128,$5,'Pre-uploaded screenshot',$6,'ready',now())")
                    .bind(media_id)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .bind(&media_sha)
                    .bind(&object_ref)
                    .execute(&pool)
                    .await?;

                let before_count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='media'",
                )
                .bind(thread_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(before_count, 0, "no media activity before attach");

                // Attach Ready item to thread -> must write thread_activity(kind='media').
                let target = crate::media::Target {
                    target: crate::media::TargetRef::Thread(thread_id),
                    side: None,
                    pair: None,
                    source: crate::media::Source::Upload,
                    walkthrough: None,
                    head_sha: None,
                };
                crate::media::attach(&state, owner, media_id, target.clone()).await?;
                // Re-attaching the same Ready item must be idempotent (still 1 row).
                crate::media::attach(&state, owner, media_id, target).await?;

                let activity_rows: Vec<(Uuid, String)> = sqlx::query_as(
                    "SELECT id, operation_id FROM thread_activity WHERE thread_id=$1 AND kind='media'",
                )
                .bind(thread_id)
                .fetch_all(&pool)
                .await?;
                assert_eq!(
                    activity_rows.len(),
                    1,
                    "attach of Ready item must record exactly one thread_activity(kind='media')"
                );
                assert_eq!(
                    activity_rows[0].1,
                    format!("media:{media_id}:{thread_id}")
                );

                // Sweep must mirror the media activity to mock Slack.
                crate::system_mcp::events::sweep(&state, &crate::webhooks::Sender::loopback())
                    .await?;
                {
                    let posted = calls.lock().unwrap();
                    assert_eq!(
                        posted.len(),
                        2,
                        "expected parent card + inline image reply: {posted:?}"
                    );
                    assert_eq!(posted[1].0, "chat.postMessage");
                    let blocks = posted[1].1.get("blocks").cloned().unwrap_or_default();
                    assert!(
                        blocks.contains("Pre-uploaded screenshot"),
                        "mock Slack image reply should include media caption: {blocks}"
                    );
                }

                // Second sweep must be a no-op (no duplicate Slack posts).
                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &crate::webhooks::Sender::loopback())
                    .await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "second sweep must not repost already-synced media"
                );
                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
        }
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_cleanup_mirrored_media_on_detach() -> anyhow::Result<()> {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
            let recorded = recorded.clone();
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                let form: HashMap<String, String> =
                    url::form_urlencoded::parse(&body).into_owned().collect();
                recorded
                    .lock()
                    .unwrap()
                    .push((method.clone(), form.clone()));
                match method.as_str() {
                    "files.delete" => match form.get("file").map(String::as_str) {
                        Some("FVID_OK") => Json(json!({"ok": true})),
                        Some("FVID_GONE") => Json(json!({"ok": false, "error": "file_not_found"})),
                        Some("FVID_FAIL") => {
                            Json(json!({"ok": false, "error": "cant_delete_file"}))
                        }
                        _ => Json(json!({"ok": true})),
                    },
                    "chat.delete" => match form.get("ts").map(String::as_str) {
                        Some("1700.gone") => {
                            Json(json!({"ok": false, "error": "message_not_found"}))
                        }
                        _ => Json(json!({"ok": true})),
                    },
                    "chat.update" => Json(json!({"ok": true})),
                    other => panic!("unexpected Slack method: {other}"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        // SAFETY: ignored database test runs isolated; env vars restored before return.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &url);
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
        }

        let result = studio_db::test_util::isolated("slack_media_cleanup", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Edwin Chow',$2)")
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
                let thread_id = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
                    .bind(thread_id)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Media Cleanup','Clean up mirrored Slack media','building')")
                    .bind(thread_id)
                    .execute(&pool)
                    .await?;
                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'CCLN')")
                    .bind(install_id)
                    .bind(org)
                    .bind(&token_ref)
                    .bind(project)
                    .execute(&pool)
                    .await?;
                upsert_row(&pool, install_id, thread_id, "CCLN", "1700.0", "hash0").await?;

                // 1. Uploaded video -> files.delete + row removed.
                let vid_ok = Uuid::new_v4();
                record_mirrored_file(&pool, install_id, thread_id, vid_ok, "CCLN", "FVID_OK")
                    .await?;
                cleanup_mirrored_media(&state, thread_id, vid_ok).await;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert_eq!(log[0].0, "files.delete");
                    assert_eq!(log[0].1.get("file").map(String::as_str), Some("FVID_OK"));
                }
                let remaining: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media WHERE media_id=$1",
                )
                .bind(vid_ok)
                .fetch_one(&pool)
                .await?;
                assert_eq!(remaining, 0, "cleaned video mapping row must be deleted");

                // 2. Idempotent file_not_found -> treated as already cleaned up.
                calls.lock().unwrap().clear();
                let vid_gone = Uuid::new_v4();
                record_mirrored_file(
                    &pool,
                    install_id,
                    thread_id,
                    vid_gone,
                    "CCLN",
                    "FVID_GONE",
                )
                .await?;
                cleanup_mirrored_media(&state, thread_id, vid_gone).await;
                let remaining: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media WHERE media_id=$1",
                )
                .bind(vid_gone)
                .fetch_one(&pool)
                .await?;
                assert_eq!(remaining, 0, "file_not_found must clear mapping row");

                // 3. Grouped image-only reply with 2 images: first detach -> chat.update (1 image),
                //    second detach -> chat.delete + clear last_media_group.
                calls.lock().unwrap().clear();
                let img_a = Uuid::new_v4();
                let img_b = Uuid::new_v4();
                let group_imgs = vec![
                    super::super::media::Image {
                        media_id: Some(img_a),
                        url: format!("https://foundry.example/m/{img_a}/preview/1/sig"),
                        caption: "First shot".into(), slack_file: None,
                    },
                    super::super::media::Image {
                        media_id: Some(img_b),
                        url: format!("https://foundry.example/m/{img_b}/preview/1/sig"),
                        caption: "Second shot".into(), slack_file: None,
                    },
                ];
                record_mirrored_images(
                    &pool,
                    install_id,
                    thread_id,
                    "CCLN",
                    "1700.grp",
                    true,
                    None,
                    Some("Edwin Chow"),
                    &group_imgs,
                )
                .await?;
                set_last_media_group(&pool, install_id, thread_id, "1700.grp", "u1", &group_imgs)
                    .await?;

                cleanup_mirrored_media(&state, thread_id, img_a).await;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert_eq!(log[0].0, "chat.update");
                    assert_eq!(log[0].1.get("ts").map(String::as_str), Some("1700.grp"));
                    let blocks = log[0].1.get("blocks").cloned().unwrap_or_default();
                    assert!(!blocks.contains("First shot"), "deleted image must be removed: {blocks}");
                    assert!(blocks.contains("Second shot"), "remaining image must stay: {blocks}");
                    assert!(blocks.contains("Edwin Chow shared an image"), "header must update to singular: {blocks}");
                }
                let stored_group = row(&pool, install_id, thread_id)
                    .await?
                    .expect("row")
                    .last_media_group
                    .expect("group still active");
                assert_eq!(stored_group.images.len(), 1);
                assert_eq!(stored_group.images[0].media_id, Some(img_b));

                calls.lock().unwrap().clear();
                cleanup_mirrored_media(&state, thread_id, img_b).await;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert_eq!(log[0].0, "chat.delete");
                    assert_eq!(log[0].1.get("channel").map(String::as_str), Some("CCLN"));
                    assert_eq!(log[0].1.get("ts").map(String::as_str), Some("1700.grp"));
                }
                assert!(
                    row(&pool, install_id, thread_id)
                        .await?
                        .expect("row")
                        .last_media_group
                        .is_none(),
                    "deleting last image in group must clear last_media_group"
                );

                // 4. Media-only message_not_found -> idempotent cleanup.
                calls.lock().unwrap().clear();
                let img_gone = Uuid::new_v4();
                record_mirrored_images(
                    &pool,
                    install_id,
                    thread_id,
                    "CCLN",
                    "1700.gone",
                    true,
                    None,
                    Some("Edwin Chow"),
                    &[super::super::media::Image {
                        media_id: Some(img_gone),
                        url: format!("https://foundry.example/m/{img_gone}/preview/1/sig"),
                        caption: "Already deleted".into(), slack_file: None,
                    }],
                )
                .await?;
                cleanup_mirrored_media(&state, thread_id, img_gone).await;
                let remaining: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media WHERE media_id=$1",
                )
                .bind(img_gone)
                .fetch_one(&pool)
                .await?;
                assert_eq!(remaining, 0, "message_not_found must clear mapping row");

                // 5. Comment message with attached image -> chat.update removes image block and
                //    preserves comment text (never calls chat.delete).
                calls.lock().unwrap().clear();
                let img_comment = Uuid::new_v4();
                record_mirrored_images(
                    &pool,
                    install_id,
                    thread_id,
                    "CCLN",
                    "1700.cmt",
                    false,
                    Some("Edwin Chow commented:\n> Look at this trace"),
                    None,
                    &[super::super::media::Image {
                        media_id: Some(img_comment),
                        url: format!("https://foundry.example/m/{img_comment}/preview/1/sig"),
                        caption: "Trace screenshot".into(), slack_file: None,
                    }],
                )
                .await?;
                cleanup_mirrored_media(&state, thread_id, img_comment).await;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert_eq!(log[0].0, "chat.update");
                    assert_eq!(log[0].1.get("ts").map(String::as_str), Some("1700.cmt"));
                    let blocks: Value = serde_json::from_str(
                        log[0].1.get("blocks").map(String::as_str).unwrap_or("[]"),
                    )
                    .unwrap();
                    let arr = blocks.as_array().expect("blocks array");
                    assert_eq!(arr.len(), 1, "only text section block should remain: {blocks}");
                    assert_eq!(arr[0]["type"], "section");
                    assert!(
                        arr[0]["text"]["text"]
                            .as_str()
                            .unwrap_or("")
                            .contains("Look at this trace")
                    );
                }

                // 6. Slack error (cant_delete_file) must NEVER fail or roll back media::detach.
                calls.lock().unwrap().clear();
                let vid_fail = Uuid::new_v4();
                let vid_sha = "c".repeat(64);
                let vid_obj = json!({
                    "store": "test",
                    "key": format!("media/{vid_fail}"),
                    "version": "v1",
                    "sha256": &vid_sha,
                });
                sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'video','video/mp4',256,$5,'Broken delete',$6,'ready',now())")
                    .bind(vid_fail)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .bind(&vid_sha)
                    .bind(&vid_obj)
                    .execute(&pool)
                    .await?;
                let att_id = Uuid::new_v4();
                sqlx::query("INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,'thread',$3,'upload',$4)")
                    .bind(att_id)
                    .bind(vid_fail)
                    .bind(thread_id.to_string())
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                record_mirrored_file(
                    &pool,
                    install_id,
                    thread_id,
                    vid_fail,
                    "CCLN",
                    "FVID_FAIL",
                )
                .await?;
                let detached = crate::media::detach(&state, owner, att_id).await?;
                assert!(
                    detached.media_deleted,
                    "media::detach must succeed even when Slack files.delete fails"
                );
                // Give the spawned background cleanup a brief moment to hit mock Slack.
                for _ in 0..40 {
                    if !calls.lock().unwrap().is_empty() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "background cleanup should attempt files.delete");
                    assert_eq!(log[0].0, "files.delete");
                    assert_eq!(log[0].1.get("file").map(String::as_str), Some("FVID_FAIL"));
                }

                // 7. Concurrent detach of 2 sibling images in the same grouped message must
                //    serialize cleanly: one chat.update followed by one chat.delete.
                calls.lock().unwrap().clear();
                let img_c1 = Uuid::new_v4();
                let img_c2 = Uuid::new_v4();
                let conc_imgs = vec![
                    super::super::media::Image {
                        media_id: Some(img_c1),
                        url: format!("https://foundry.example/m/{img_c1}/preview/1/sig"),
                        caption: "Concurrent 1".into(), slack_file: None,
                    },
                    super::super::media::Image {
                        media_id: Some(img_c2),
                        url: format!("https://foundry.example/m/{img_c2}/preview/1/sig"),
                        caption: "Concurrent 2".into(), slack_file: None,
                    },
                ];
                record_mirrored_images(
                    &pool,
                    install_id,
                    thread_id,
                    "CCLN",
                    "1700.conc",
                    true,
                    None,
                    Some("Edwin Chow"),
                    &conc_imgs,
                )
                .await?;
                set_last_media_group(
                    &pool,
                    install_id,
                    thread_id,
                    "1700.conc",
                    "u1",
                    &conc_imgs,
                )
                .await?;
                tokio::join!(
                    cleanup_mirrored_media(&state, thread_id, img_c1),
                    cleanup_mirrored_media(&state, thread_id, img_c2),
                );
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 2, "expected chat.update then chat.delete: {log:?}");
                    assert_eq!(log[0].0, "chat.update");
                    assert_eq!(log[1].0, "chat.delete");
                    assert_eq!(log[1].1.get("ts").map(String::as_str), Some("1700.conc"));
                }
                assert!(
                    row(&pool, install_id, thread_id)
                        .await?
                        .expect("row")
                        .last_media_group
                        .is_none(),
                    "concurrent full group deletion must clear last_media_group"
                );

                // 8. Multi-video fallback message keeps Slack message until last video is removed.
                calls.lock().unwrap().clear();
                let fb1 = Uuid::new_v4();
                let fb2 = Uuid::new_v4();
                record_mirrored_fallback_video(
                    &pool,
                    install_id,
                    thread_id,
                    fb1,
                    "CCLN",
                    "1700.fb",
                    true,
                )
                .await?;
                record_mirrored_fallback_video(
                    &pool,
                    install_id,
                    thread_id,
                    fb2,
                    "CCLN",
                    "1700.fb",
                    true,
                )
                .await?;
                cleanup_mirrored_media(&state, thread_id, fb1).await;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "removing first of two fallback videos must not delete shared message"
                );
                cleanup_mirrored_media(&state, thread_id, fb2).await;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert_eq!(log[0].0, "chat.delete");
                    assert_eq!(log[0].1.get("ts").map(String::as_str), Some("1700.fb"));
                }
                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_image_upload_four_part_check_and_orphan_guard()
    -> anyhow::Result<()> {
        use axum::{Json, Router, body::Bytes, http::Uri};
        use std::sync::{Arc, Mutex};

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let recorded = recorded.clone();
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                let params: HashMap<String, String> =
                    url::form_urlencoded::parse(&body).into_owned().collect();
                let channel = params.get("channel").cloned().unwrap_or_default();
                let user = params.get("user").cloned().unwrap_or_default();
                recorded.lock().unwrap().push((method.clone(), params));
                match method.as_str() {
                    "conversations.info" => match channel.as_str() {
                        "C_PUB" => Json(json!({
                            "ok": true,
                            "channel": {"id": "C_PUB", "is_channel": true, "is_private": false}
                        })),
                        "C_EXT" => Json(json!({
                            "ok": true,
                            "channel": {"id": "C_EXT", "is_private": true, "is_ext_shared": true}
                        })),
                        "C_DOWN" => Json(json!({"ok": false, "error": "internal_error"})),
                        other => Json(json!({
                            "ok": true,
                            "channel": {"id": other, "is_private": true, "is_ext_shared": false}
                        })),
                    },
                    "conversations.members" => match channel.as_str() {
                        // Only its sharing keeps C_EXT out: every person there is linked.
                        "C_OK" | "C_EXT" => Json(json!({
                            "ok": true,
                            "members": ["UBOT", "U_OWNER", "U_OTHER_BOT"]
                        })),
                        "C_UNLINKED" => Json(json!({
                            "ok": true,
                            "members": ["UBOT", "U_OWNER", "U_STRANGER"]
                        })),
                        "C_NOREAD" => Json(json!({
                            "ok": true,
                            "members": ["UBOT", "U_OWNER", "U_NOACCESS"]
                        })),
                        "C_BIG" => {
                            let big: Vec<String> = (0..51).map(|i| format!("U_BIG_{i}")).collect();
                            Json(json!({"ok": true, "members": big}))
                        }
                        _ => Json(json!({"ok": true, "members": []})),
                    },
                    "users.info" => match user.as_str() {
                        "U_OTHER_BOT" => Json(json!({
                            "ok": true,
                            "user": {"id": "U_OTHER_BOT", "is_bot": true}
                        })),
                        other => Json(json!({
                            "ok": true,
                            "user": {"id": other, "is_bot": false}
                        })),
                    },
                    "files.delete" => Json(json!({"ok": true})),
                    other => panic!("unexpected mock Slack method: {other}"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let slack_url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &slack_url);
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-proj");
        }

        let result = studio_db::test_util::isolated("slack_video_4part_orphan", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Owner')")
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
                let thread_id = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
                    .bind(thread_id)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Video Check','Check 4-part rule','building')")
                    .bind(thread_id)
                    .execute(&pool)
                    .await?;

                // A second user who is NOT in the org/project (cannot read `thread_id`).
                let no_access = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'NoAccess')")
                    .bind(no_access)
                    .bind(format!("{no_access}@example.test"))
                    .execute(&pool)
                    .await?;

                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'C_OK')")
                    .bind(install_id)
                    .bind(org)
                    .bind(&token_ref)
                    .bind(project)
                    .execute(&pool)
                    .await?;

                let owner_conn = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Owner Slack','h1',now() + interval '1 day')")
                    .bind(owner_conn)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_OWNER',$3,$4)")
                    .bind(Uuid::new_v4())
                    .bind(install_id)
                    .bind(owner)
                    .bind(owner_conn)
                    .execute(&pool)
                    .await?;

                let no_access_conn = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','NoAccess Slack','h2',now() + interval '1 day')")
                    .bind(no_access_conn)
                    .bind(org)
                    .bind(project)
                    .bind(no_access)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_NOACCESS',$3,$4)")
                    .bind(Uuid::new_v4())
                    .bind(install_id)
                    .bind(no_access)
                    .bind(no_access_conn)
                    .execute(&pool)
                    .await?;

                let install = Install {
                    id: install_id,
                    provider: Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION_FILES_WRITE,
                    managed: true,
                };

                // --- Part A: the sync channel decides, not each person in it ---
                use pictures::NotUploaded;
                for (channel, expected) in [
                    ("C_OK", None),
                    ("C_UNLINKED", None),
                    ("C_NOREAD", None),
                    ("C_PUB", Some(NotUploaded::Public)),
                    ("C_EXT", Some(NotUploaded::Shared)),
                    ("C_BIG", Some(NotUploaded::TooManyPeople)),
                    ("C_DOWN", Some(NotUploaded::ChannelCheckFailed)),
                ] {
                    assert_eq!(
                        pictures::not_uploaded(&install, channel).await,
                        expected,
                        "{channel}"
                    );
                }
                let old_app = Install {
                    app_version: super::super::slack::MANIFEST_VERSION_FILES_WRITE - 1,
                    ..install.clone()
                };
                assert_eq!(
                    pictures::not_uploaded(&old_app, "C_OK").await,
                    Some(NotUploaded::OldApp)
                );

                // --- Part B: DB insert failure cleans up orphaned Slack file ---
                calls.lock().unwrap().clear();
                let bogus_install = Install {
                    id: Uuid::new_v4(), // FK violation on slack_thread_list_media.install_id
                    provider: Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION_FILES,
                    managed: true,
                };
                let vid_fk = Uuid::new_v4();
                let err = persist_or_cleanup_uploaded_file(
                    &state,
                    &bogus_install,
                    thread_id,
                    vid_fk,
                    "C_OK",
                    "F_ORPHAN_FK",
                )
                .await;
                assert!(err.is_err(), "FK violation must propagate DB error");
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "must call files.delete for orphaned file: {log:?}");
                    assert_eq!(log[0].0, "files.delete");
                    assert_eq!(log[0].1.get("file").map(String::as_str), Some("F_ORPHAN_FK"));
                }

                // --- Part C: Concurrent media::detach during upload triggers immediate cleanup ---
                calls.lock().unwrap().clear();
                let vid_race = Uuid::new_v4();
                let sha_race = "d".repeat(64);
                let obj_race = json!({"store": "test", "key": format!("media/{vid_race}"), "version": "v1", "sha256": &sha_race});
                sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'video','video/mp4',256,$5,'Race video',$6,'ready',now())")
                    .bind(vid_race)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .bind(&sha_race)
                    .bind(&obj_race)
                    .execute(&pool)
                    .await?;
                let att_race = Uuid::new_v4();
                sqlx::query("INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by,removed_at,removed_by) VALUES($1,$2,'thread',$3,'upload',$4,now(),$4)")
                    .bind(att_race)
                    .bind(vid_race)
                    .bind(thread_id.to_string())
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                persist_or_cleanup_uploaded_file(
                    &state,
                    &install,
                    thread_id,
                    vid_race,
                    "C_OK",
                    "F_RACE_DETACH",
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "concurrent detach must trigger immediate files.delete: {log:?}");
                    assert_eq!(log[0].0, "files.delete");
                    assert_eq!(log[0].1.get("file").map(String::as_str), Some("F_RACE_DETACH"));
                }
                let remaining: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media WHERE media_id=$1",
                )
                .bind(vid_race)
                .fetch_one(&pool)
                .await?;
                assert_eq!(remaining, 0, "tracking row must be cleaned up after concurrent detach");

                // --- Part D: Active video attachment persists cleanly without files.delete ---
                calls.lock().unwrap().clear();
                let vid_ok = Uuid::new_v4();
                let sha_ok = "e".repeat(64);
                let obj_ok = json!({"store": "test", "key": format!("media/{vid_ok}"), "version": "v1", "sha256": &sha_ok});
                sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'video','video/mp4',256,$5,'Active video',$6,'ready',now())")
                    .bind(vid_ok)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .bind(&sha_ok)
                    .bind(&obj_ok)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,'thread',$3,'upload',$4)")
                    .bind(Uuid::new_v4())
                    .bind(vid_ok)
                    .bind(thread_id.to_string())
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                persist_or_cleanup_uploaded_file(
                    &state,
                    &install,
                    thread_id,
                    vid_ok,
                    "C_OK",
                    "F_ACTIVE_OK",
                )
                .await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "active video must not be deleted"
                );
                let kept: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media WHERE media_id=$1 AND slack_file_id='F_ACTIVE_OK'",
                )
                .bind(vid_ok)
                .fetch_one(&pool)
                .await?;
                assert_eq!(kept, 1, "active video tracking row must be persisted");

                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_new_discovery_thread_and_local_session_join_sync()
    -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path, http::StatusCode, routing::post};
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let ts_seq = Arc::new(AtomicUsize::new(1));

        let app = Router::new().route(
            "/{method}",
            post({
                let calls = calls.clone();
                let ts_seq = ts_seq.clone();
                move |Path(method): Path<String>, body: String| {
                    let calls = calls.clone();
                    let ts_seq = ts_seq.clone();
                    async move {
                        let fields: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect();
                        if method == "chat.postMessage" || method == "chat.update" {
                            calls.lock().unwrap().push((method.clone(), fields.clone()));
                        }
                        match method.as_str() {
                            "conversations.info" => (
                                StatusCode::OK,
                                Json(json!({
                                    "ok": true,
                                    "channel": {"id": "CSYNC", "is_private": true, "is_archived": false, "is_member": true}
                                })),
                            ),
                            "chat.postMessage" => {
                                let seq = ts_seq.fetch_add(1, Ordering::SeqCst);
                                let ts = format!("300.{seq}");
                                let mut resp =
                                    json!({"ok": true, "channel": "CSYNC", "ts": ts});
                                if let Some(thread_ts) = fields.get("thread_ts") {
                                    resp["message"] = json!({"thread_ts": thread_ts});
                                }
                                (StatusCode::OK, Json(resp))
                            }
                            "chat.update" => (
                                StatusCode::OK,
                                Json(json!({
                                    "ok": true,
                                    "channel": "CSYNC",
                                    "ts": fields.get("ts").cloned().unwrap_or_default()
                                })),
                            ),
                            _ => (StatusCode::OK, Json(json!({"ok": true}))),
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        // SAFETY: ignored database test runs isolated; env vars restored before return.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &url);
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "test-media-link-secret-for-isolated-smoke-0123456789",
            );
        }

        let result = studio_db::test_util::isolated("slack_sync_gaps_1_2", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Edwin Chow',$2)")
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

                // Pre-enable thread created 2 minutes before sync is enabled (must not backfill).
                let old_thread = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id,created_at,updated_at) VALUES($1,$2,$3,$3,'thread','{}',$4,now()-interval '2 minutes',now()-interval '2 minutes')")
                    .bind(old_thread)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Pre-enable thread','Created before sync','discovery')")
                    .bind(old_thread)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')")
                    .bind(old_thread)
                    .bind(owner)
                    .execute(&pool)
                    .await?;

                // Pre-enable thread created only 5 seconds before sync is enabled (inside 30s overlap; still must not backfill).
                let recent_pre_enable = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id,created_at,updated_at) VALUES($1,$2,$3,$3,'thread','{}',$4,now()-interval '5 seconds',now()-interval '5 seconds')")
                    .bind(recent_pre_enable)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Recent pre-enable thread','Inside overlap window','discovery')")
                    .bind(recent_pre_enable)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')")
                    .bind(recent_pre_enable)
                    .bind(owner)
                    .execute(&pool)
                    .await?;

                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'CSYNC')")
                    .bind(install_id)
                    .bind(org)
                    .bind(&token_ref)
                    .bind(project)
                    .execute(&pool)
                    .await?;

                ensure_list_feed(&state, install_id, owner, Some(project)).await?;
                let sender = crate::webhooks::Sender::loopback();

                // Sweep right after enable: neither pre-enable thread should be backfilled.
                crate::system_mcp::events::sweep(&state, &sender).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "pre-enable threads must not backfill: {:?}",
                    calls.lock().unwrap()
                );
                assert!(row(&pool, install_id, old_thread).await?.is_none());
                assert!(row(&pool, install_id, recent_pre_enable).await?.is_none());

                // Quiet metadata bump (e.g. unfollow / remove_participant) on a pre-enable thread must NOT backfill it.
                sqlx::query("UPDATE resources SET version=version+1, updated_at=now() WHERE id=$1")
                    .bind(recent_pre_enable)
                    .execute(&pool)
                    .await?;
                crate::system_mcp::events::sweep(&state, &sender).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "quiet metadata update on pre-enable thread must not backfill: {:?}",
                    calls.lock().unwrap()
                );
                assert!(row(&pool, install_id, recent_pre_enable).await?.is_none());

                // Gap 1a: Create a brand-new Discovery / local-session thread (no team_work, no source_submissions, no thread_activity).
                let mut tx = pool.begin().await?;
                let new_thread = crate::workspace::create_thread_in_tx(
                    &state,
                    &mut tx,
                    owner,
                    crate::workspace::CreateThread {
                        org_id: org,
                        project_id: Some(project),
                        idea: "New discovery thread without delivery".into(),
                        operation_id: format!("create-new-{}", Uuid::new_v4()),
                        attachment_ids: Vec::new(),
                    },
                    None,
                    Some("New discovery thread"),
                )
                .await?;
                tx.commit().await?;

                // Gap 1b: Create another new thread that is already closed before first sweep (must NOT open a parent).
                let mut tx = pool.begin().await?;
                let closed_thread = crate::workspace::create_thread_in_tx(
                    &state,
                    &mut tx,
                    owner,
                    crate::workspace::CreateThread {
                        org_id: org,
                        project_id: Some(project),
                        idea: "Closed before first sweep".into(),
                        operation_id: format!("create-closed-{}", Uuid::new_v4()),
                        attachment_ids: Vec::new(),
                    },
                    None,
                    Some("Already closed thread"),
                )
                .await?;
                sqlx::query("INSERT INTO thread_closures(thread_id,state,reason,replaced_by,note,set_by) VALUES($1,'closed','finished',NULL,NULL,$2)")
                    .bind(closed_thread)
                    .bind(owner)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;

                // Sweep: only `new_thread` opens a parent card, with zero thread replies.
                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "expected exactly 1 parent post: {log:?}");
                    assert_eq!(log[0].0, "chat.postMessage");
                    assert!(
                        !log[0].1.contains_key("thread_ts"),
                        "new thread must post a parent card, not a reply"
                    );
                    assert!(
                        log[0]
                            .1
                            .get("text")
                            .is_some_and(|text| text.contains("New discovery thread")),
                        "unexpected parent text: {:?}",
                        log[0].1.get("text")
                    );
                }
                assert!(row(&pool, install_id, new_thread).await?.is_some());
                assert!(row(&pool, install_id, closed_thread).await?.is_none());

                // Second sweep must be a complete no-op (no duplicate parent card).
                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &sender).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "second sweep must not repost parent: {:?}",
                    calls.lock().unwrap()
                );

                // Gap 2a: Local-session join on the already-synced open thread must not duplicate the parent or post a noisy reply.
                let mut tx = pool.begin().await?;
                crate::workspace::join::join_in_tx(
                    &mut tx,
                    org,
                    owner,
                    new_thread,
                    &format!("join-new-{}", Uuid::new_v4()),
                    &json!({"repository": "gethamster/oss-system", "branch": "chowed/fix-slack-thread-list"}),
                )
                .await?;
                sqlx::query("UPDATE resources SET version=version+1, updated_at=now() WHERE id=$1")
                    .bind(new_thread)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;

                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &sender).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "joining an already-Working thread must not duplicate parent or post a quiet reply: {:?}",
                    calls.lock().unwrap()
                );

                // Gap 2b: Local-session join on the pre-enable open thread (no parent card yet) opens its parent card without a reply.
                let mut tx = pool.begin().await?;
                crate::workspace::join::join_in_tx(
                    &mut tx,
                    org,
                    owner,
                    old_thread,
                    &format!("join-old-{}", Uuid::new_v4()),
                    &json!({"repository": "gethamster/oss-system", "branch": "chowed/rejoin-old"}),
                )
                .await?;
                sqlx::query("UPDATE resources SET version=version+1, updated_at=now() WHERE id=$1")
                    .bind(old_thread)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;

                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "join on missing-parent thread should open 1 parent: {log:?}");
                    assert_eq!(log[0].0, "chat.postMessage");
                    assert!(!log[0].1.contains_key("thread_ts"));
                    assert!(
                        log[0]
                            .1
                            .get("text")
                            .is_some_and(|text| text.contains("Pre-enable thread")),
                        "unexpected parent text: {:?}",
                        log[0].1.get("text")
                    );
                }
                assert!(row(&pool, install_id, old_thread).await?.is_some());

                // Gap 2c: Rejoining a Done (completed) thread updates its existing parent card in place to Working.
                let work_conv = Uuid::new_v4();
                let list_conn = list_connection(&pool, install_id)
                    .await?
                    .expect("thread_list_connection");
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                    .bind(work_conv)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,$6,'system-agent')")
                    .bind(work_conv)
                    .bind(org)
                    .bind(old_thread)
                    .bind(project)
                    .bind(owner)
                    .bind(format!("conv-{work_conv}"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,updated_at) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','completed',now())")
                    .bind(old_thread)
                    .bind(org)
                    .bind(project)
                    .bind(work_conv)
                    .bind(owner)
                    .bind(list_conn)
                    .execute(&pool)
                    .await?;
                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "completed transition should update parent card to Done: {log:?}");
                    assert_eq!(log[0].0, "chat.update");
                    assert!(
                        log[0]
                            .1
                            .get("blocks")
                            .is_some_and(|blocks| blocks.contains("Done")),
                        "expected Done badge in parent blocks: {:?}",
                        log[0].1.get("blocks")
                    );
                }

                let mut tx = pool.begin().await?;
                crate::workspace::join::join_in_tx(
                    &mut tx,
                    org,
                    owner,
                    old_thread,
                    &format!("rejoin-done-{}", Uuid::new_v4()),
                    &json!({"repository": "gethamster/oss-system", "branch": "chowed/rejoin-done"}),
                )
                .await?;
                sqlx::query("UPDATE resources SET version=version+1, updated_at=now() WHERE id=$1")
                    .bind(old_thread)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;

                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "rejoining a Done thread should update parent card in place: {log:?}");
                    assert_eq!(log[0].0, "chat.update");
                    assert!(
                        log[0]
                            .1
                            .get("blocks")
                            .is_some_and(|blocks| blocks.contains("Working")),
                        "expected Working badge in parent blocks after rejoin: {:?}",
                        log[0].1.get("blocks")
                    );
                }

                // Follow-up comment on the rejoined Done thread must keep the parent card Working (not revert to Done).
                let mut conn = pool.acquire().await?;
                crate::thread_conversation::record(
                    &mut conn,
                    crate::thread_conversation::Entry {
                        org,
                        project: Some(project),
                        thread: Some(old_thread),
                        actor: Some(owner),
                        kind: "comment",
                        subject: None,
                        addressed: Vec::new(),
                        body: Some("Continuing follow-up work"),
                        data: json!({}),
                        operation: format!("comment-rejoined-{}", Uuid::new_v4()),
                    },
                )
                .await?;
                drop(conn);
                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "comment on rejoined thread should only post reply, not revert parent to Done: {log:?}");
                    assert_eq!(log[0].0, "chat.postMessage");
                    assert!(log[0].1.contains_key("thread_ts"));
                }

                // Regression check: renaming an already-synced thread still edits its parent card in place.
                sqlx::query("UPDATE workspace_threads SET title='Renamed discovery thread' WHERE id=$1")
                    .bind(new_thread)
                    .execute(&pool)
                    .await?;
                sqlx::query("UPDATE resources SET version=version+1, updated_at=now() WHERE id=$1")
                    .bind(new_thread)
                    .execute(&pool)
                    .await?;
                calls.lock().unwrap().clear();
                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "rename should edit parent card in place: {log:?}");
                    assert_eq!(log[0].0, "chat.update");
                    assert!(
                        log[0]
                            .1
                            .get("text")
                            .is_some_and(|text| text.contains("Renamed discovery thread")),
                        "unexpected renamed parent text: {:?}",
                        log[0].1.get("text")
                    );
                }

                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
        }
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_multi_project_sync_and_overrides() -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path, http::StatusCode, routing::post};
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let info_calls = Arc::new(AtomicUsize::new(0));
        let ts_seq = Arc::new(AtomicUsize::new(1));

        let app = Router::new().route(
            "/{method}",
            post({
                let calls = calls.clone();
                let info_calls = info_calls.clone();
                let ts_seq = ts_seq.clone();
                move |Path(method): Path<String>, body: String| {
                    let calls = calls.clone();
                    let info_calls = info_calls.clone();
                    let ts_seq = ts_seq.clone();
                    async move {
                        let fields: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect();
                        if method == "chat.postMessage" || method == "chat.update" {
                            calls.lock().unwrap().push((method.clone(), fields.clone()));
                        }
                        match method.as_str() {
                            "conversations.info" => {
                                info_calls.fetch_add(1, Ordering::SeqCst);
                                let ch = fields.get("channel").map(String::as_str).unwrap_or("");
                                let channel_json = match ch {
                                    "CPUB" => json!({
                                        "id": ch,
                                        "name": "public-chan",
                                        "is_private": false,
                                        "is_archived": false,
                                        "is_mpim": false,
                                        "is_member": true
                                    }),
                                    "CEXT" => json!({
                                        "id": ch,
                                        "name": "ext-shared",
                                        "is_private": true,
                                        "is_archived": false,
                                        "is_mpim": false,
                                        "is_member": true,
                                        "is_ext_shared": true
                                    }),
                                    _ => json!({
                                        "id": ch,
                                        "name": ch.to_ascii_lowercase(),
                                        "is_private": true,
                                        "is_archived": false,
                                        "is_mpim": false,
                                        "is_member": true
                                    }),
                                };
                                (
                                    StatusCode::OK,
                                    Json(json!({ "ok": true, "channel": channel_json })),
                                )
                            }
                            "chat.postMessage" => {
                                let n = ts_seq.fetch_add(1, Ordering::SeqCst);
                                let ch = fields.get("channel").cloned().unwrap_or_default();
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "channel": ch,
                                        "ts": format!("1700.{n}")
                                    })),
                                )
                            }
                            "chat.update" => {
                                let ch = fields.get("channel").cloned().unwrap_or_default();
                                let ts = fields.get("ts").cloned().unwrap_or_default();
                                (
                                    StatusCode::OK,
                                    Json(json!({ "ok": true, "channel": ch, "ts": ts })),
                                )
                            }
                            _ => (StatusCode::OK, Json(json!({ "ok": true }))),
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = std::env::temp_dir()
            .join(format!("studio-slack-multi-project-{}", Uuid::new_v4()))
            .join("gcloud");
        std::fs::create_dir_all(cli.parent().unwrap())?;
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = secrets ] && [ \"$2\" = versions ] && [ \"$3\" = access ]; then printf 'xoxb-multi-test'; exit 0; fi\nexit 0\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;
        }
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-gcp-project");
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48));
        }

        let result = studio_db::test_util::isolated("slack_thread_list_multi_project", |pool| {
            let calls = calls.clone();
            let info_calls = info_calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Edwin Chow',$2)")
                    .bind(owner)
                    .bind(format!("owner-{owner}@test.invalid"))
                    .execute(&pool)
                    .await?;
                let restricted_owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Secret Owner',$2)")
                    .bind(restricted_owner)
                    .bind(format!("other-{restricted_owner}@test.invalid"))
                    .execute(&pool)
                    .await?;

                // Bootstrap org with `restricted_owner` as org admin, then grant `owner` project-level read ONLY on
                // System, Platform, and Platform Operations (NOT on Restricted).
                let org = state.authz.bootstrap_org(restricted_owner).await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;

                async fn make_project(
                    pool: PgPool,
                    org: Uuid,
                    creator: Uuid,
                    name: &str,
                ) -> anyhow::Result<Uuid> {
                    let id = Uuid::new_v4();
                    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                        .bind(id)
                        .bind(org)
                        .bind(name)
                        .bind(format!("{}-{id}", name.to_ascii_lowercase().replace(' ', "-")))
                        .execute(&pool)
                        .await?;
                    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                        .bind(id)
                        .bind(org)
                        .bind(creator)
                        .execute(&pool)
                        .await?;
                    Ok(id)
                }

                let sys_project = make_project(pool.clone(), org, owner, "System").await?;
                let platform_project = make_project(pool.clone(), org, owner, "Platform").await?;
                let restricted_project =
                    make_project(pool.clone(), org, restricted_owner, "Restricted").await?;

                // Grant `owner` Contributor role on System and Platform only (not Restricted).
                for proj in [sys_project, platform_project] {
                    sqlx::query(
                        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                         SELECT $1,$2,$3,'user',$4,id,'allow','explicit' \
                         FROM authz_roles WHERE org_id=$2 AND name='Contributor'",
                    )
                    .bind(Uuid::new_v4())
                    .bind(org)
                    .bind(proj)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                }

                // Install Slack scoped initially only to `sys_project` as `chat_installs.project_id`.
                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'CDEF')")
                    .bind(install_id)
                    .bind(org)
                    .bind(&token_ref)
                    .bind(sys_project)
                    .execute(&pool)
                    .await?;

                ensure_list_feed(&state, install_id, owner, Some(sys_project)).await?;
                let sender = crate::webhooks::Sender::loopback();

                // Baseline sweep.
                crate::system_mcp::events::sweep(&state, &sender).await?;
                calls.lock().unwrap().clear();
                info_calls.store(0, Ordering::SeqCst);

                // Dynamically create a brand-new project AFTER `ensure_list_feed` ran, and grant `owner` read on it.
                let ops_project =
                    make_project(pool.clone(), org, owner, "Platform Operations").await?;
                sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                     SELECT $1,$2,$3,'user',$4,id,'allow','explicit' \
                     FROM authz_roles WHERE org_id=$2 AND name='Contributor'",
                )
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(ops_project)
                .bind(owner)
                .execute(&pool)
                .await?;

                async fn create_thread(
                    state: &AppState,
                    pool: &PgPool,
                    org: Uuid,
                    creator: Uuid,
                    project: Uuid,
                    title: &str,
                ) -> anyhow::Result<Uuid> {
                    let mut tx = pool.begin().await?;
                    let id = crate::workspace::create_thread_in_tx(
                        state,
                        &mut tx,
                        creator,
                        crate::workspace::CreateThread {
                            org_id: org,
                            project_id: Some(project),
                            idea: title.into(),
                            operation_id: format!("create-{}", Uuid::new_v4()),
                            attachment_ids: Vec::new(),
                        },
                        None,
                        Some(title),
                    )
                    .await?;
                    tx.commit().await?;
                    Ok(id)
                }

                // 1. Create threads in System, Platform, newly-created Platform Operations, AND Restricted.
                let t_sys =
                    create_thread(&state, &pool, org, owner, sys_project, "System thread").await?;
                let t_plat = create_thread(
                    &state,
                    &pool,
                    org,
                    owner,
                    platform_project,
                    "Platform thread",
                )
                .await?;
                let t_ops = create_thread(
                    &state,
                    &pool,
                    org,
                    owner,
                    ops_project,
                    "Ops thread in new project",
                )
                .await?;
                let t_secret = create_thread(
                    &state,
                    &pool,
                    org,
                    restricted_owner,
                    restricted_project,
                    "Top secret thread",
                )
                .await?;

                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(
                        log.len(),
                        3,
                        "expected System + Platform + new Platform Operations (and NO Restricted leak): {log:?}"
                    );
                    for (_, fields) in log.iter() {
                        assert_eq!(fields.get("channel").map(String::as_str), Some("CDEF"));
                    }
                    let texts: Vec<&str> = log
                        .iter()
                        .filter_map(|(_, f)| f.get("text").map(String::as_str))
                        .collect();
                    assert!(
                        texts.iter().any(|t| t.contains("System thread") && t.contains("Working · System ·")),
                        "System card must include project name: {texts:?}"
                    );
                    assert!(
                        texts.iter().any(|t| t.contains("Platform thread") && t.contains("Working · Platform ·")),
                        "Platform card must include project name: {texts:?}"
                    );
                    assert!(
                        texts.iter().any(|t| t.contains("Ops thread in new project") && t.contains("Working · Platform Operations ·")),
                        "New project card must sync and include project name: {texts:?}"
                    );
                    assert!(
                        !texts.iter().any(|t| t.contains("Top secret thread")),
                        "Restricted project thread must never leak: {texts:?}"
                    );
                }
                assert!(row(&pool, install_id, t_sys).await?.is_some());
                assert!(row(&pool, install_id, t_plat).await?.is_some());
                assert!(row(&pool, install_id, t_ops).await?.is_some());
                assert!(
                    row(&pool, install_id, t_secret).await?.is_none(),
                    "restricted project must not have a row"
                );
                // 2. Sweep-scoped Slack cache: 3 threads posted to CDEF must call conversations.info ONCE.
                assert_eq!(
                    info_calls.load(Ordering::SeqCst),
                    1,
                    "conversations.info must be cached once per channel per sweep"
                );

                // 3. Private + non-shared-outside-workspace validation on per-project override channels.
                let admin_user = CurrentUser {
                    user_id: restricted_owner,
                    session_id: Uuid::new_v4(),
                };
                let pub_err = set(
                    State(state.clone()),
                    admin_user,
                    Path((org, "slack".into())),
                    Json(ChannelInput {
                        channel: Some("CDEF".into()),
                        project_channels: Some(vec![ProjectChannelInput {
                            project_id: platform_project,
                            mode: ProjectChannelMode::Channel,
                            channel: Some("CPUB".into()),
                        }]),
                    }),
                )
                .await
                .unwrap_err();
                assert!(
                    pub_err.to_string().contains("private"),
                    "public override channel must be refused: {pub_err}"
                );

                let ext_err = set(
                    State(state.clone()),
                    admin_user,
                    Path((org, "slack".into())),
                    Json(ChannelInput {
                        channel: Some("CDEF".into()),
                        project_channels: Some(vec![ProjectChannelInput {
                            project_id: platform_project,
                            mode: ProjectChannelMode::Channel,
                            channel: Some("CEXT".into()),
                        }]),
                    }),
                )
                .await
                .unwrap_err();
                assert!(
                    ext_err.to_string().contains("outside"),
                    "externally shared override channel must be refused: {ext_err}"
                );

                // 4. Configure valid per-project overrides: Platform -> CPLAT, Platform Operations -> Off.
                calls.lock().unwrap().clear();
                let _ = set(
                    State(state.clone()),
                    admin_user,
                    Path((org, "slack".into())),
                    Json(ChannelInput {
                        channel: Some("CDEF".into()),
                        project_channels: Some(vec![
                            ProjectChannelInput {
                                project_id: platform_project,
                                mode: ProjectChannelMode::Channel,
                                channel: Some("CPLAT".into()),
                            },
                            ProjectChannelInput {
                                project_id: ops_project,
                                mode: ProjectChannelMode::Off,
                                channel: None,
                            },
                        ]),
                    }),
                )
                .await?;

                assert!(is_list_channel(&pool, install_id, "CDEF").await?);
                assert!(is_list_channel(&pool, install_id, "CPLAT").await?);
                assert!(is_list_channel_for_thread(&pool, install_id, t_sys, "CDEF").await?);
                assert!(is_list_channel_for_thread(&pool, install_id, t_plat, "CPLAT").await?);
                assert!(
                    !is_list_channel_for_thread(&pool, install_id, t_plat, "CDEF").await?,
                    "moved project must no longer treat old default channel as active"
                );
                assert!(
                    !is_list_channel_for_thread(&pool, install_id, t_ops, "CDEF").await?,
                    "Off project must not treat default channel as active"
                );

                // Changing the channel posts an introduction and moves the open Platform
                // thread in the background. Observe both before measuring the next sweep.
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    while !row(&pool, install_id, t_plat).await?.is_some_and(|p| p.channel_id == "CPLAT") {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                    AppResult::Ok(())
                }).await??;
                {
                    let moved = std::mem::take(&mut *calls.lock().unwrap());
                    assert_eq!(moved.len(), 2, "{moved:?}");
                    for (method, fields) in &moved {
                        assert_eq!(method, "chat.postMessage");
                        assert_eq!(fields["channel"], "CPLAT");
                    }
                    assert!(moved[0].1["markdown_text"].contains("This channel stays in sync both ways"));
                    assert!(moved[1].1["text"].contains("Platform thread"));
                }
                let t_sys_2 =
                    create_thread(&state, &pool, org, owner, sys_project, "System thread 2").await?;
                let t_plat_2 = create_thread(
                    &state,
                    &pool,
                    org,
                    owner,
                    platform_project,
                    "Platform thread 2",
                )
                .await?;
                let t_ops_2 = create_thread(
                    &state,
                    &pool,
                    org,
                    owner,
                    ops_project,
                    "Ops thread 2 (Off)",
                )
                .await?;

                crate::system_mcp::events::sweep(&state, &sender).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(
                        log.len(),
                        2,
                        "expected System -> CDEF and Platform -> CPLAT (Ops is Off): {log:?}"
                    );
                    assert!(
                        log.iter().any(|(_, f)| f.get("channel").map(String::as_str) == Some("CDEF")
                            && f.get("text").is_some_and(|t| t.contains("System thread 2"))),
                        "System thread 2 should post to CDEF: {log:?}"
                    );
                    assert!(
                        log.iter().any(|(_, f)| f.get("channel").map(String::as_str) == Some("CPLAT")
                            && f.get("text").is_some_and(|t| t.contains("Platform thread 2"))),
                        "Platform thread 2 should post to CPLAT: {log:?}"
                    );
                }
                assert_eq!(
                    row(&pool, install_id, t_sys_2)
                        .await?
                        .expect("sys_2 row")
                        .channel_id,
                    "CDEF"
                );
                assert_eq!(
                    row(&pool, install_id, t_plat_2)
                        .await?
                        .expect("plat_2 row")
                        .channel_id,
                    "CPLAT"
                );
                assert!(
                    row(&pool, install_id, t_ops_2).await?.is_none(),
                    "Off project thread must not post"
                );

                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
        }
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_origin_in_sync_channel_dedup_and_ask_context()
    -> anyhow::Result<()> {
        use axum::{
            Json, Router,
            body::Bytes,
            extract::Path,
            http::StatusCode,
            routing::{get, post, put},
        };
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let sample_png = Arc::new(crate::media::tests::png(16, 16));

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let s3_objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let shared = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let posting = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let ts_seq = Arc::new(AtomicUsize::new(100));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let app = Router::new()
            .route(
                "/test-bucket/{*key}",
                put({
                    let s3 = s3_objects.clone();
                    move |Path(key): Path<String>, body: Bytes| {
                        let s3 = s3.clone();
                        async move {
                            s3.lock().unwrap().insert(key, body.to_vec());
                            (
                                StatusCode::OK,
                                [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                            )
                        }
                    }
                })
                .get({
                    let s3 = s3_objects.clone();
                    move |Path(key): Path<String>| {
                        let s3 = s3.clone();
                        async move {
                            match s3.lock().unwrap().get(&key).cloned() {
                                Some(bytes) => Ok((
                                    StatusCode::OK,
                                    [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1"), ("last-modified", "Fri, 01 Jan 2021 00:00:00 GMT")],
                                    bytes,
                                )),
                                None => Err(StatusCode::NOT_FOUND),
                            }
                        }
                    }
                }),
            )
            .route(
                "/download/asset.png",
                get({
                    let sample_png = sample_png.clone();
                    move |headers: axum::http::HeaderMap| {
                        let sample_png = sample_png.clone();
                        async move {
                            if headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                != Some("Bearer xoxb-dedup-test")
                            {
                                return Err(StatusCode::FORBIDDEN);
                            }
                            Ok((*sample_png).clone())
                        }
                    }
                }),
            )
            .route(
                "/{method}",
                post({
                    let calls = calls.clone();
                    let shared = shared.clone();
                    let posting = posting.clone();
                    let resume = resume.clone();
                    let ts_seq = ts_seq.clone();
                    let sample_png = sample_png.clone();
                    move |Path(method): Path<String>, body: String| {
                        let calls = calls.clone();
                        let shared = shared.clone();
                        let posting = posting.clone();
                        let resume = resume.clone();
                        let ts_seq = ts_seq.clone();
                        let sample_png = sample_png.clone();
                        async move {
                            let fields: HashMap<String, String> =
                                url::form_urlencoded::parse(body.as_bytes())
                                    .into_owned()
                                    .collect();
                            if method == "chat.postMessage" || method == "chat.update" {
                                calls.lock().unwrap().push((method.clone(), fields.clone()));
                            }
                            match method.as_str() {
                                "files.info" => (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "file": {
                                            "id": "F_ASSET",
                                            "name": "new-asset.png",
                                            "title": "New asset",
                                            "mimetype": "image/png",
                                            "size": sample_png.len(),
                                            "url_private_download": format!("http://{addr}/download/asset.png"),
                                            "permalink": "https://workspace.slack.com/files/UOWNER/F_ASSET/new-asset.png"
                                        }
                                    })),
                                ),
                                "conversations.info" => {
                                    let ch = fields.get("channel").map(String::as_str).unwrap_or("");
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "channel": {
                                                "id": ch,
                                                "name": ch.to_ascii_lowercase(),
                                                "is_private": true,
                                                "is_archived": false,
                                                "is_mpim": false,
                                                "is_member": true,
                                                "is_ext_shared": shared.load(Ordering::SeqCst) || ch == "CCONNECT" || ch == "CEXTERNAL"
                                            }
                                        })),
                                    )
                                }
                                "conversations.members" => (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "members": if fields.get("channel").map(String::as_str) == Some("CEXTERNAL") {
                                            json!(["UOWNER", "UEXTERNAL"])
                                        } else {
                                            json!(["UOWNER"])
                                        },
                                        "response_metadata": { "next_cursor": "" }
                                    })),
                                ),
                                "chat.postMessage" => {
                                    if fields.get("text").is_some_and(|s| s.starts_with("*Retry failed imports*")) {
                                        posting.notify_one();
                                        resume.notified().await;
                                    }
                                    let n = ts_seq.fetch_add(1, Ordering::SeqCst);
                                    let ch = fields.get("channel").cloned().unwrap_or_default();
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "channel": ch,
                                            "ts": format!("1700.{n}")
                                        })),
                                    )
                                }
                                "chat.update" => {
                                    let ch = fields.get("channel").cloned().unwrap_or_default();
                                    let ts = fields.get("ts").cloned().unwrap_or_default();
                                    (
                                        StatusCode::OK,
                                        Json(json!({ "ok": true, "channel": ch, "ts": ts })),
                                    )
                                }
                                _ => (StatusCode::OK, Json(json!({ "ok": true }))),
                            }
                        }
                    }
                }),
            );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = std::env::temp_dir()
            .join(format!("studio-slack-dedup-{}", Uuid::new_v4()))
            .join("gcloud");
        std::fs::create_dir_all(cli.parent().unwrap())?;
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = secrets ] && [ \"$2\" = versions ] && [ \"$3\" = access ]; then printf 'xoxb-dedup-test'; exit 0; fi\nexit 0\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;
        }
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        let prev_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
        let prev_s3_bucket = std::env::var("SYSTEM_KNOWLEDGE_S3_BUCKET").ok();
        let prev_s3_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").ok();
        let prev_s3_sec = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "test-harness-secret");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", format!("http://{addr}"));
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
        }

        let result = studio_db::test_util::isolated("slack_origin_2way_dedup", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                let project_id = Uuid::new_v4();
                let install_id = Uuid::new_v4();
                let conn_id = Uuid::new_v4();
                let link_id = Uuid::new_v4();

                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'owner@dedup.test','Edwin Chow')")
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                    .bind(project_id)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                    .bind(project_id)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                     VALUES($1,$2,'slack','TDEDUP','UBOT',$3,9,$4,'CSYNC')",
                )
                .bind(install_id)
                .bind(org)
                .bind(&token_ref)
                .bind(project_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','Slack',md5(random()::text),now()+interval '1 day')",
                )
                .bind(conn_id)
                .bind(org)
                .bind(project_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'UOWNER',$3,$4)",
                )
                .bind(link_id)
                .bind(install_id)
                .bind(owner)
                .bind(conn_id)
                .execute(&pool)
                .await?;

                let insert_thread = |pool: PgPool, title: &'static str| async move {
                    let tid = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)",
                    )
                    .bind(tid)
                    .bind(org)
                    .bind(project_id)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,$2,'discovery')",
                    )
                    .bind(tid)
                    .bind(title)
                    .execute(&pool)
                    .await?;
                    Ok::<Uuid, anyhow::Error>(tid)
                };

                // 1. Thread started from top-level @mention in CSYNC (committed origin).
                let t_origin = insert_thread(pool.clone(), "Fix Slack app icon").await?;
                sqlx::query(
                    "INSERT INTO intelligence_channel_threads \
                     (org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread) \
                     VALUES($1,$2,'TDEDUP','CSYNC:1700.0001',$3,$4,ARRAY[$4],'CSYNC','1700.0001')",
                )
                .bind(org)
                .bind(install_id)
                .bind(t_origin)
                .bind(owner)
                .execute(&pool)
                .await?;

                assert_eq!(
                    origin_in_list_channel(&pool, install_id, t_origin, "CSYNC").await?,
                    Some("1700.0001".to_owned())
                );

                // Project thread.updated: must NOT post a duplicate top-level card in CSYNC.
                let updated_body = json!({
                    "name": "thread.updated",
                    "data": {
                        "threadId": t_origin.to_string(),
                        "title": "Fix Slack app icon",
                        "change": "started",
                        "state": "running"
                    }
                })
                .to_string();
                project(&state, &updated_body).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "must not post duplicate top-level card for thread originated in CSYNC: {:?}",
                    calls.lock().unwrap()
                );
                assert!(row(&pool, install_id, t_origin).await?.is_none());

                // Project review-worthy thread.activity (change raised): must post ONCE in origin
                // thread ("CSYNC", "1700.0001") via origin_mirror, with NO duplicate root card.
                let change_entry = Uuid::new_v4();
                let change_body = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_origin.to_string(),
                        "entryId": change_entry.to_string(),
                        "change": "change",
                        "by": { "id": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow raised a change",
                        "about": { "id": Uuid::new_v4().to_string(), "title": "Update Hamster Slack icon" }
                    }
                })
                .to_string();
                project(&state, &change_body).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "expected exactly 1 reply in origin thread: {log:?}");
                    assert_eq!(log[0].1.get("channel").map(String::as_str), Some("CSYNC"));
                    assert_eq!(log[0].1.get("thread_ts").map(String::as_str), Some("1700.0001"));
                }
                assert!(row(&pool, install_id, t_origin).await?.is_none());

                // Publish a proposal and two revisions through the agents' real grants.
                calls.lock().unwrap().clear();
                sqlx::query("UPDATE users SET name='Priya' WHERE id=$1").bind(owner).execute(&pool).await?;
                crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, org).await?;
                let mut agents = Vec::new();
                for (name, label) in [("Cleo", "Grok Bot"), ("Ben", "Claude Code"), ("Marco", "Review")] {
                    let actor = Uuid::new_v4();
                    let id = Uuid::new_v4();
                    sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,$3)")
                        .bind(actor).bind(format!("{name}@rollup.test")).bind(name).execute(&pool).await?;
                    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
                        .bind(org).bind(actor).execute(&pool).await?;
                    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
                        .bind(Uuid::new_v4()).bind(org).bind(project_id).bind(actor).execute(&pool).await?;
                    sqlx::query("INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'test',$5,md5(random()::text),now()+interval '1 day')")
                        .bind(id).bind(org).bind(project_id).bind(actor).bind(label).execute(&pool).await?;
                    agents.push(crate::agent_access::Grant {
                        id, actor_id: actor, org_id: org, project_id, client_id: "test".into(),
                    });
                }
                let reviewer = &agents[2];
                let content = format!("---\ntype: decision\ntitle: Retry failed imports\nsupabuild:\n  status: proposed\n  deciders: ['{owner}']\n---\nRetry once.\n");
                let mut receipt = crate::knowledge_files::execute(&state, &agents[0], "knowledge.create", &json!({
                    "operationId":"rollup-create","threadId":t_origin,"path":"decisions/retry.md","content":content
                })).await?;
                let doc = receipt["documentId"].clone();
                let mut last_event = String::new();
                for (kind, edit) in [
                    ("proposal", None),
                    ("revision", Some((&agents[0], "edit-retries", "Retry twice."))),
                    ("comment", None),
                    ("revision", Some((&agents[1], "edit-delay", "Wait five seconds between retries."))),
                ] {
                    if let Some((agent, operation, note)) = edit {
                        receipt = crate::knowledge_files::execute(&state, agent, "knowledge.revise", &json!({
                            "operationId":operation,"id":doc,"revision":receipt["revision"],
                            "reason":"Clarify retry policy.","content":content.replace("Retry once.",note)
                        })).await?;
                    } else if kind == "comment" {
                        crate::thread_conversation::operations::execute(&state, reviewer, "knowledge.comment", &json!({
                            "operationId":"rollup-review","id":doc,"body":"Why: Please add a delay."
                        })).await?;
                    }
                    let mut conn = pool.acquire().await?;
                    let entry = sqlx::query_scalar("SELECT id FROM thread_activity WHERE thread_id=$1 AND kind=$2 AND subject_id=$3 ORDER BY created_at DESC LIMIT 1")
                        .bind(t_origin).bind(kind).bind(doc.as_str()).fetch_one(&mut *conn).await?;
                    let (mut data, _, _) = crate::thread_conversation::entry(&mut conn, org, entry).await?.unwrap();
                    drop(conn);
                    assert!(data["data"].get("connection").is_none());
                    data["change"] = json!(kind);
                    data["line"] = data["summary"].clone();
                    last_event = json!({"name":"thread.activity","data":data}).to_string();
                    if kind == "proposal" {
                        // Two syncs race the first send. While Slack holds the response,
                        // the claim must be committed, unlocked and unavailable to a rival.
                        let concurrent = async {
                            posting.notified().await;
                            let key = format!("origin_proposal:CSYNC:1700.0001:{}", doc.as_str().unwrap());
                            let claimed: bool = sqlx::query_scalar(
                                "SELECT reply_claim_until > now() AND reply_ts IS NULL
                                 FROM slack_thread_list_events WHERE install_id=$1 AND resource_id=$2
                                 AND event_key=$3 FOR UPDATE NOWAIT")
                                .bind(install_id).bind(t_origin).bind(key).fetch_one(&pool).await?;
                            assert!(claimed);
                            let busy = Box::pin(project(&state, &last_event)).await.unwrap_err();
                            assert!(matches!(busy, AppError::Unavailable(_)) && !is_permanent_list_error(&busy));
                            resume.notify_one();
                            AppResult::Ok(())
                        };
                        tokio::time::timeout(std::time::Duration::from_secs(5), async {
                            tokio::try_join!(Box::pin(project(&state, &last_event)), concurrent)
                        }).await??;
                        // The losing sweep retries against the committed receipt.
                    }
                    project(&state, &last_event).await?;
                }
                // An abandoned claim expires without losing the existing Slack receipt.
                let expired = sqlx::query("UPDATE slack_thread_list_events SET reply_claim_until=now()-interval '1 second'
                    WHERE install_id=$1 AND resource_id=$2 AND reply_ts IS NOT NULL AND reply_claim_until IS NULL")
                    .bind(install_id).bind(t_origin).execute(&pool).await?;
                assert_eq!(expired.rows_affected(), 1);
                project(&state, &last_event).await?;
                let log = std::mem::take(&mut *calls.lock().unwrap());
                assert_eq!(log.len(), 4, "{log:?}");
                assert_eq!(log[0].0, "chat.postMessage");
                assert_eq!(log[0].1["thread_ts"], "1700.0001");
                for (method, fields) in &log[1..] {
                    assert_eq!(method, "chat.update");
                    assert_eq!(fields["ts"], log[1].1["ts"]);
                }
                assert!(log[0].1["text"].contains("Retry once.\nCleo's Grok Bot, 1 version\n"));
                assert!(log[1].1["text"].contains("Retry twice.\nCleo's Grok Bot, 2 versions\n"));
                // The notification is plain text. Slack renders the link in the section block.
                let blocks: Vec<Value> = serde_json::from_str(&log[3].1["blocks"])?;
                let final_text = blocks[0]["text"]["text"].as_str().expect("proposal section");
                assert!(log[3].1["text"].ends_with("Waiting for Priya. Decide in Hamster"));
                assert!(final_text.starts_with(concat!(
                    "*Retry failed imports*\nWait five seconds between retries.\n",
                    "Ben's Claude Code, 3 versions\nMarco wrote “Please add a delay.”\n",
                    "Waiting for Priya. <",
                )), "{final_text}");
                assert!(final_text.contains(doc.as_str().unwrap()) && final_text.ends_with("|Decide in Hamster>"));
                sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE id=$1").bind(link_id).execute(&pool).await?;
                project(&state, &last_event).await?;
                let redacted = std::mem::take(&mut *calls.lock().unwrap());
                assert_eq!(redacted.len(), 1);
                assert_eq!(redacted[0].0, "chat.update");
                assert_eq!(redacted[0].1["ts"], log[1].1["ts"]);
                let public = super::super::public_origin(&state);
                assert_eq!(redacted[0].1["text"], format!("A proposal changed. <{public}/threads/{t_origin}|Sign in to view the thread>"));
                sqlx::query("UPDATE chat_links SET revoked_at=NULL WHERE id=$1").bind(link_id).execute(&pool).await?;
                shared.store(true, Ordering::SeqCst);
                project(&state, &last_event).await?;
                // This also happens to be the sync channel. Its admin hears of the
                // pause privately. The channel itself gets no proposal, even on edit.
                let stopped = std::mem::take(&mut *calls.lock().unwrap());
                assert_eq!(stopped.len(), 1, "{stopped:?}");
                assert_eq!(stopped[0].0, "chat.postMessage");
                assert_eq!(stopped[0].1["channel"], "UOWNER");
                assert!(stopped[0].1["text"].contains("Two-way sync paused"));
                assert!(!stopped[0].1["text"].contains("Retry failed imports"));
                shared.store(false, Ordering::SeqCst);
                sqlx::query("UPDATE users SET name='Edwin Chow' WHERE id=$1").bind(owner).execute(&pool).await?;

                // Echo guard: comment with via="slack" must not post back.
                calls.lock().unwrap().clear();
                let slack_echo = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_origin.to_string(),
                        "entryId": Uuid::new_v4().to_string(),
                        "change": "comment",
                        "body": "Looks good!",
                        "data": { "via": "slack", "mediaIds": ["m1"] }
                    }
                })
                .to_string();
                project(&state, &slack_echo).await?;
                assert!(calls.lock().unwrap().is_empty(), "via=slack comment must not echo");

                // Only a ready working image and an explicitly chosen milestone reach the
                // origin. Replaying either entry or re-attaching the same media is quiet.
                let mut note = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_origin, "entryId": Uuid::new_v4(),
                        "change": "comment", "body": "The importer catches duplicate customers.",
                        "by": {"memberId": owner, "name": "Edwin Chow"},
                        "data": {"agent": crate::team_work::SANDBOX_AGENT, "mediaIds": []}
                    }
                });
                project(&state, &note.to_string()).await?;
                assert!(calls.lock().unwrap().is_empty());
                let png = crate::media::tests::png(16, 16);
                let caption = "Work in progress · 2 of 3 steps work.";
                let pending = crate::media::create(&state, crate::media::NewMedia {
                    org, project: project_id, uploader: owner, media_type: "image/png".into(),
                    size: png.len() as u64, sha256: crate::knowledge_files::digest(&png),
                    caption: caption.into(), poster: None,
                    targets: vec![crate::media::Target::new(crate::media::TargetRef::Thread(t_origin), crate::media::Source::Upload)],
                }).await?;
                let activity = "SELECT id FROM thread_activity WHERE thread_id=$1 AND kind='media' AND data->'mediaIds'->>0=$2";
                assert!(sqlx::query_scalar::<_, Uuid>(activity).bind(t_origin).bind(pending.id.to_string()).fetch_optional(&pool).await?.is_none());
                let image = crate::media::finish(&state, pending.id, owner, png).await?;
                let entry: Uuid = sqlx::query_scalar(activity).bind(t_origin).bind(image.id.to_string()).fetch_one(&pool).await?;
                let mut working = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_origin, "entryId": entry, "change": "media",
                        "by": {"memberId": owner, "name": "Edwin Chow"},
                        "data": {"mediaIds": [image.id], "kind":"image", "caption": caption},
                        "media": [{"id":image.id, "kind":"image", "caption":caption,
                            "previewUrl":format!("https://studio.example/m/{}/preview",image.id)}]
                    }
                });
                project(&state, &working.to_string()).await?;
                project(&state, &working.to_string()).await?;
                working["data"]["entryId"] = json!(Uuid::new_v4());
                project(&state, &working.to_string()).await?;
                note["data"]["data"]["milestone"] = json!(true);
                note["data"]["entryId"] = json!(Uuid::new_v4());
                project(&state, &note.to_string()).await?;
                project(&state, &note.to_string()).await?;
                {
                    let mut log = calls.lock().unwrap();
                    assert_eq!(log.len(), 2, "{log:?}");
                    for (method, post) in log.iter() {
                        assert_eq!(method, "chat.postMessage");
                        assert_eq!(post["channel"], "CSYNC");
                        assert_eq!(post["thread_ts"], "1700.0001");
                    }
                    let blocks = &log[0].1["blocks"];
                    assert!(blocks.contains(caption), "{blocks}");
                    assert!(blocks.contains(&format!("/threads/{t_origin}")), "{blocks}");
                    assert!(blocks.contains(&format!("/api/v1/media/{}|See the evidence>", image.id)), "{blocks}");
                    assert_eq!(blocks.matches("See the evidence").count(), 1);
                    let milestone = &log[1].1["text"];
                    assert!(milestone.starts_with("Delivery update\nThe importer catches duplicate customers.\n<"), "{milestone}");
                    assert!(milestone.ends_with(&format!("/threads/{t_origin}|Open in Hamster>")), "{milestone}");
                    assert!(!log[1].1.contains_key("blocks"));
                    log.clear();
                }

                // 1b. The origin conversation sees the content whoever is in it: one of our own
                //     private channels, a channel shared with another organization (Slack
                //     Connect), and a shared channel with an unlinked outside member all get the
                //     same full post for the same activity.
                let mut posted = Vec::new();
                for (channel, ts) in [
                    ("CPRIVATE", "1800.0001"),
                    ("CCONNECT", "1800.0002"),
                    ("CEXTERNAL", "1800.0003"),
                ] {
                    let thread = insert_thread(pool.clone(), "Shared channel thread").await?;
                    sqlx::query(
                        "INSERT INTO intelligence_channel_threads \
                         (org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread) \
                         VALUES($1,$2,'TDEDUP',$5,$3,$4,ARRAY[$4],$6,$7)",
                    )
                    .bind(org)
                    .bind(install_id)
                    .bind(thread)
                    .bind(owner)
                    .bind(format!("{channel}:{ts}"))
                    .bind(channel)
                    .bind(ts)
                    .execute(&pool)
                    .await?;
                    let change = json!({
                        "name": "thread.activity",
                        "data": {
                            "threadId": thread.to_string(),
                            "entryId": Uuid::new_v4().to_string(),
                            "change": "change",
                            "by": { "id": owner.to_string(), "name": "Edwin Chow" },
                            "line": "Edwin Chow raised the change Update the empty state",
                            "about": { "id": Uuid::new_v4().to_string(), "title": "Update the empty state" }
                        }
                    })
                    .to_string();
                    project(&state, &change).await?;
                    let log = calls.lock().unwrap();
                    let in_origin: Vec<_> = log
                        .iter()
                        .filter(|(_, f)| f.get("channel").map(String::as_str) == Some(channel))
                        .collect();
                    assert_eq!(in_origin.len(), 1, "expected 1 reply in {channel}: {log:?}");
                    let post = &in_origin[0].1;
                    assert_eq!(post.get("thread_ts").map(String::as_str), Some(ts));
                    posted.push((
                        post.get("text").map(|t| t.replace(&thread.to_string(), "<thread>")),
                        post.get("blocks").map(|b| b.replace(&thread.to_string(), "<thread>")),
                    ));
                }
                assert_eq!(posted[0], posted[1], "a shared channel gets what our own channel gets");
                assert_eq!(posted[0], posted[2], "an unlinked outside member changes nothing");
                assert!(
                    format!("{:?}", posted[2]).contains("Update the empty state"),
                    "the origin conversation sees the change's content, not the one-line form: {:?}",
                    posted[2]
                );
                calls.lock().unwrap().clear();

                // 2. In-flight delegation from CSYNC before remember_deliveries commits.
                let t_inflight = insert_thread(pool.clone(), "In-flight CSYNC thread").await?;
                let conv_inflight = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,kind,creator_id) VALUES($1,$2,$3,'conversation',$4)",
                )
                .bind(conv_inflight)
                .bind(org)
                .bind(project_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id,runtime_url) \
                     VALUES($1,$2,$3,$4,'mcp-invocation-inflight','system-agent','http://127.0.0.1:9')",
                )
                .bind(conv_inflight)
                .bind(org)
                .bind(project_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) \
                     VALUES($1,'CSYNC','1700.0002',$2,$3,'ev-inflight')",
                )
                .bind(install_id)
                .bind(link_id)
                .bind(conv_inflight)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) \
                     VALUES($1,$2,$3,$4,$5,$6,'op-1','sha-1','running')",
                )
                .bind(t_inflight)
                .bind(org)
                .bind(project_id)
                .bind(conv_inflight)
                .bind(owner)
                .bind(conn_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO team_delegations(conversation_id,operation_id,request_sha256,thread_id) \
                     VALUES($1,'op-1','sha-1',$2)",
                )
                .bind(conv_inflight)
                .bind(t_inflight)
                .execute(&pool)
                .await?;
                assert_eq!(
                    origin_in_list_channel(&pool, install_id, t_inflight, "CSYNC").await?,
                    Some("1700.0002".to_owned())
                );
                let inflight_body = json!({
                    "name": "thread.updated",
                    "data": {
                        "threadId": t_inflight.to_string(),
                        "title": "In-flight CSYNC thread",
                        "change": "started",
                        "state": "running"
                    }
                })
                .to_string();
                project(&state, &inflight_body).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "in-flight CSYNC origin must not post duplicate top-level card"
                );

                // 3. Second thread delegated from the SAME Slack thread ("CSYNC", "1700.0002"):
                //    NOT the canonical first origin, so it DOES get its own mirrored card.
                let t_second = insert_thread(pool.clone(), "Second thread in same ask").await?;
                let conv_second_work = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,kind,creator_id) VALUES($1,$2,$3,'conversation',$4)",
                )
                .bind(conv_second_work)
                .bind(org)
                .bind(project_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id,runtime_url) \
                     VALUES($1,$2,$3,$4,'team-work-second','system-agent','http://127.0.0.1:9')",
                )
                .bind(conv_second_work)
                .bind(org)
                .bind(project_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) \
                     VALUES($1,$2,$3,$4,$5,$6,'op-2','sha-2','running')",
                )
                .bind(t_second)
                .bind(org)
                .bind(project_id)
                .bind(conv_second_work)
                .bind(owner)
                .bind(conn_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO team_delegations(conversation_id,operation_id,request_sha256,thread_id,created_at) \
                     VALUES($1,'op-2','sha-2',$2,now()+interval '1 second')",
                )
                .bind(conv_inflight)
                .bind(t_second)
                .execute(&pool)
                .await?;
                assert_eq!(
                    origin_in_list_channel(&pool, install_id, t_second, "CSYNC").await?,
                    None
                );
                let second_body = json!({
                    "name": "thread.updated",
                    "data": {
                        "threadId": t_second.to_string(),
                        "title": "Second thread in same ask",
                        "change": "started",
                        "state": "running"
                    }
                })
                .to_string();
                project(&state, &second_body).await?;
                assert_eq!(calls.lock().unwrap().len(), 1);
                assert!(row(&pool, install_id, t_second).await?.is_some());

                // 4. Thread started inside an existing mirrored parent card in CSYNC:
                //    must still get its own top-level mirrored card.
                let t_parent = insert_thread(pool.clone(), "Existing mirrored parent").await?;
                upsert_row(&pool, install_id, t_parent, "CSYNC", "1700.0050", "h-parent").await?;
                let t_child = insert_thread(pool.clone(), "Child started inside card").await?;
                sqlx::query(
                    "INSERT INTO intelligence_channel_threads \
                     (org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread) \
                     VALUES($1,$2,'TDEDUP','CSYNC:1700.0050',$3,$4,ARRAY[$4],'CSYNC','1700.0050')",
                )
                .bind(org)
                .bind(install_id)
                .bind(t_child)
                .bind(owner)
                .execute(&pool)
                .await?;
                assert_eq!(
                    origin_in_list_channel(&pool, install_id, t_child, "CSYNC").await?,
                    None
                );

                // 5. Threads started outside CSYNC (Web UI, DM, other channel) still mirror as before.
                calls.lock().unwrap().clear();
                let t_web = insert_thread(pool.clone(), "Web UI thread").await?;
                let t_other = insert_thread(pool.clone(), "Other channel thread").await?;
                sqlx::query(
                    "INSERT INTO intelligence_channel_threads \
                     (org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread) \
                     VALUES($1,$2,'TDEDUP','COTHER:1700.0099',$3,$4,ARRAY[$4],'COTHER','1700.0099')",
                )
                .bind(org)
                .bind(install_id)
                .bind(t_other)
                .bind(owner)
                .execute(&pool)
                .await?;
                for (tid, title) in [(t_web, "Web UI thread"), (t_other, "Other channel thread")] {
                    let body = json!({
                        "name": "thread.updated",
                        "data": {
                            "threadId": tid.to_string(),
                            "title": title,
                            "change": "started",
                            "state": "running"
                        }
                    })
                    .to_string();
                    project(&state, &body).await?;
                }
                assert_eq!(calls.lock().unwrap().len(), 2);
                assert!(row(&pool, install_id, t_web).await?.is_some());
                assert!(row(&pool, install_id, t_other).await?.is_some());

                // 6. Verify Chief's Slack origin prompt context for DM, regular channel, and 2-way sync channel.
                let install = super::super::install(&state, install_id)
                    .await?
                    .expect("install");
                let msg = |conv: &str, direct: bool| super::super::Message {
                    conversation: conv.to_owned(),
                    thread: "1700.0001".to_owned(),
                    in_thread: false,
                    user: "UOWNER".to_owned(),
                    text: "I don't like the icon".to_owned(),
                    mention: !direct,
                    mentions_other: false,
                    direct,
                    files: Vec::new(),
                };
                // The words are the speaker's own, after their name; where they came from is
                // said beside them (`addressee::origin`).
                let sync = &msg("CSYNC", false);
                let sync_ask =
                    super::super::addressee::ask_text(&state, &install, sync, project_id).await;
                assert_eq!(sync_ask, "Edwin Chow: I don't like the icon");
                let origin =
                    super::super::addressee::origin(&state, &install, sync, project_id).await;
                assert_eq!(origin, serde_json::json!({"place":"sync","speaker":"Edwin Chow"}));
                let chan = &msg("COTHER", false);
                assert_eq!(
                    super::super::addressee::origin(&state, &install, chan, project_id).await["place"],
                    "channel"
                );
                let dm = &msg("D12345", true);
                let dm_ask =
                    super::super::addressee::ask_text(&state, &install, dm, project_id).await;
                assert!(!dm_ask.contains("Start your answer with") && !dm_ask.contains("Slack app"));
                assert_eq!(
                    super::super::addressee::origin(&state, &install, dm, project_id).await["place"],
                    "direct"
                );

                // 7. End-to-end image-only upload reply in the 2-way sync origin Slack thread:
                //    downloads PNG from Slack, attaches it to the Hamster thread as a `via=slack`
                //    comment, and builds Eve image preview parts for Chief / delivery answer text.
                let file_reply = super::super::Message {
                    conversation: "CSYNC".to_owned(),
                    thread: "1700.0001".to_owned(),
                    in_thread: true,
                    user: "UOWNER".to_owned(),
                    text: String::new(),
                    mention: false,
                    mentions_other: false,
                    direct: false,
                    files: vec![super::super::SharedFile {
                        id: "F_ASSET".to_owned(),
                        name: "new-asset.png".to_owned(),
                    }],
                };
                let routed =
                    super::super::origin_reply::route(&state, &install, &file_reply, "ev-file-1")
                        .await?;
                assert_eq!(routed, super::super::origin_reply::Outcome::Handled(true));

                let comment_data: Value = sqlx::query_scalar(
                    "SELECT data FROM thread_activity WHERE thread_id=$1 AND kind='comment' ORDER BY created_at DESC LIMIT 1",
                )
                .bind(t_origin)
                .fetch_one(&pool)
                .await?;
                assert_eq!(comment_data["via"], "slack");
                let uploaded_media_id = comment_data["mediaIds"][0]
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .expect("uploaded media id on thread comment");

                let mut budget = 1_500_000usize;
                let eve_parts = crate::media::agent_parts(
                    &state,
                    owner,
                    &[uploaded_media_id],
                    &mut budget,
                )
                .await?;
                assert!(
                    eve_parts.iter().any(|p| p["type"] == "file" && p["mediaType"] == "image/jpeg"),
                    "Chief should receive preview image part: {eve_parts:?}"
                );
                let answer = super::super::worker::answer_text_with_media("", &[uploaded_media_id]);
                assert!(answer.contains(&uploaded_media_id.to_string()));

                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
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

    #[test]
    fn image_filename_and_title_sanitize_and_bound() {
        let id = Uuid::parse_str("12345678-90ab-cdef-1234-567890abcdef").unwrap();
        assert_eq!(
            image_filename("Before: broken image.png", id, "png"),
            "before-broken-image.png"
        );
        assert_eq!(image_filename("   \n  ", id, "jpg"), "image-12345678.jpg");
        assert_eq!(
            image_filename("After\tfix!\nsecond line", id, "png"),
            "after-fix.png"
        );
        assert_eq!(
            image_title("Before: broken image\nsecond line"),
            "Before: broken image"
        );
        assert_eq!(image_title("   "), "Image");
        let long = "a".repeat(250);
        assert_eq!(image_title(&long).chars().count(), 200);
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_thread_list_postgres_native_image_upload_and_fallbacks() -> anyhow::Result<()> {
        use axum::{
            Json, Router,
            body::Bytes,
            extract::Path,
            http::{HeaderMap, StatusCode},
            routing::{post, put},
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        let _env_guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;
        type BinUploads = Arc<Mutex<Vec<(String, Option<String>, Vec<u8>)>>>;
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let bin_uploads: BinUploads = Arc::new(Mutex::new(Vec::new()));
        let s3_objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let ts_seq = Arc::new(AtomicUsize::new(100));
        let file_seq = Arc::new(AtomicUsize::new(0));
        let fail_upload_missing_scope = Arc::new(AtomicBool::new(false));
        let fail_upload_server_err = Arc::new(AtomicBool::new(false));
        let stranger_in_channel = Arc::new(AtomicBool::new(false));
        let upload_posts = Arc::new(AtomicUsize::new(0));
        // Slack is still processing a new file: it refuses this many edits that name one.
        let edits_refused = Arc::new(AtomicUsize::new(0));
        // Messages as Slack keeps them: ts -> fields of the last post or edit.
        let messages: Arc<Mutex<HashMap<String, HashMap<String, String>>>> = Arc::default();
        // What the sync channel turns into after one more look at it.
        let channel_turns = Arc::new(Mutex::new("private"));
        let looks = Arc::new(AtomicUsize::new(0));
        // Every post or edit in a channel that shows a link that ends after 24 hours.
        let ending: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        // Holds the upload with this number, so that the test can act while it runs.
        let hold_upload = Arc::new(AtomicUsize::new(0));
        let (held, resume) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let recorded = pictures::tests::Recorded::default();
        let _recording = recorded.start();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let app = Router::new()
            .route(
                "/test-bucket/{*key}",
                put({
                    let s3 = s3_objects.clone();
                    move |Path(key): Path<String>, body: Bytes| {
                        let s3 = s3.clone();
                        async move {
                            s3.lock().unwrap().insert(key, body.to_vec());
                            (
                                StatusCode::OK,
                                [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                            )
                        }
                    }
                })
                .get({
                    let s3 = s3_objects.clone();
                    move |Path(key): Path<String>| {
                        let s3 = s3.clone();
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
                    }
                }),
            )
            .route(
                "/upload/v1/{fid}",
                post({
                    let bin_uploads = bin_uploads.clone();
                    let fail_upload_server_err = fail_upload_server_err.clone();
                    let upload_posts = upload_posts.clone();
                    let (hold_upload, held, resume) =
                        (hold_upload.clone(), held.clone(), resume.clone());
                    move |Path(fid): Path<String>, headers: HeaderMap, body: Bytes| {
                        let bin_uploads = bin_uploads.clone();
                        let fail_upload_server_err = fail_upload_server_err.clone();
                        let upload_posts = upload_posts.clone();
                        let (hold_upload, held, resume) =
                            (hold_upload.clone(), held.clone(), resume.clone());
                        async move {
                            let number = upload_posts.fetch_add(1, Ordering::SeqCst) + 1;
                            if number == hold_upload.load(Ordering::SeqCst) {
                                held.notify_one();
                                resume.notified().await;
                            }
                            if fail_upload_server_err.load(Ordering::SeqCst) {
                                return (StatusCode::INTERNAL_SERVER_ERROR, "upload boom");
                            }
                            let auth = headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned);
                            bin_uploads.lock().unwrap().push((fid, auth, body.to_vec()));
                            (StatusCode::OK, "OK")
                        }
                    }
                }),
            )
            .route(
                "/{method}",
                post({
                    let calls = calls.clone();
                    let ts_seq = ts_seq.clone();
                    let file_seq = file_seq.clone();
                    let fail_upload_missing_scope = fail_upload_missing_scope.clone();
                    let stranger_in_channel = stranger_in_channel.clone();
                    let edits_refused = edits_refused.clone();
                    let messages = messages.clone();
                    let (channel_turns, looks, ending) =
                        (channel_turns.clone(), looks.clone(), ending.clone());
                    move |Path(method): Path<String>, body: String| {
                        let calls = calls.clone();
                        let ts_seq = ts_seq.clone();
                        let file_seq = file_seq.clone();
                        let fail_upload_missing_scope = fail_upload_missing_scope.clone();
                        let stranger_in_channel = stranger_in_channel.clone();
                        let edits_refused = edits_refused.clone();
                        let messages = messages.clone();
                        let (channel_turns, looks, ending) =
                            (channel_turns.clone(), looks.clone(), ending.clone());
                        async move {
                            let fields: HashMap<String, String> =
                                url::form_urlencoded::parse(body.as_bytes())
                                    .into_owned()
                                    .collect();
                            calls.lock().unwrap().push((method.clone(), fields.clone()));
                            if let Some(link) = fields.values().find(|v| v.contains("/m/")) {
                                ending
                                    .lock()
                                    .unwrap()
                                    .push((fields["channel"].clone(), link.clone()));
                            }
                            let turned = *channel_turns.lock().unwrap();
                            match method.as_str() {
                                "conversations.info" => {
                                    let ch =
                                        fields.get("channel").map(String::as_str).unwrap_or("");
                                    let turned = if looks.fetch_add(1, Ordering::SeqCst) == 0 {
                                        "private"
                                    } else {
                                        turned
                                    };
                                    if turned == "unread" {
                                        return (
                                            StatusCode::OK,
                                            Json(json!({"ok": false, "error": "access_denied"})),
                                        );
                                    }
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "channel": {
                                                "id": ch,
                                                "name": "priv-sync",
                                                "is_private": turned != "public",
                                                "is_archived": false,
                                                "is_mpim": false,
                                                "is_member": true,
                                                "is_ext_shared": turned == "shared"
                                            }
                                        })),
                                    )
                                }
                                "conversations.members" => {
                                    // A person with no Hamster link fails the image audience rule.
                                    let members = if stranger_in_channel.load(Ordering::SeqCst) {
                                        json!(["UBOT", "U_OWNER", "U_STRANGER"])
                                    } else if turned == "large" {
                                        json!((0..51).map(|n| format!("U{n}")).collect::<Vec<_>>())
                                    } else {
                                        json!(["UBOT", "U_OWNER"])
                                    };
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "members": members,
                                            "response_metadata": { "next_cursor": "" }
                                        })),
                                    )
                                }
                                "chat.postMessage" => {
                                    let n = ts_seq.fetch_add(1, Ordering::SeqCst);
                                    let ch = fields.get("channel").cloned().unwrap_or_default();
                                    messages.lock().unwrap().insert(format!("1700.{n}"), fields);
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "channel": ch,
                                            "ts": format!("1700.{n}")
                                        })),
                                    )
                                }
                                "conversations.replies" => {
                                    let ts = fields["ts"].clone();
                                    let kept = messages.lock().unwrap();
                                    let found: Vec<Value> = kept
                                        .get(&ts)
                                        .map(|m| {
                                            json!({
                                                "ts": ts,
                                                "text": m.get("text"),
                                                "blocks": m.get("blocks").and_then(|b| {
                                                    serde_json::from_str::<Value>(b).ok()
                                                }),
                                            })
                                        })
                                        .into_iter()
                                        .collect();
                                    (StatusCode::OK, Json(json!({"ok": true, "messages": found})))
                                }
                                "chat.update" => {
                                    if edits_refused.load(Ordering::SeqCst) > 0 {
                                        edits_refused.fetch_sub(1, Ordering::SeqCst);
                                        return (
                                            StatusCode::OK,
                                            Json(json!({"ok": false, "error": "invalid_blocks"})),
                                        );
                                    }
                                    messages
                                        .lock()
                                        .unwrap()
                                        .insert(fields["ts"].clone(), fields);
                                    (StatusCode::OK, Json(json!({ "ok": true })))
                                }
                                "files.getUploadURLExternal" => {
                                    if fail_upload_missing_scope.load(Ordering::SeqCst) {
                                        return (
                                            StatusCode::OK,
                                            Json(json!({ "ok": false, "error": "missing_scope" })),
                                        );
                                    }
                                    let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                    let fid = format!("F_IMG_{n}");
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "upload_url": format!("http://{addr}/upload/v1/{fid}"),
                                            "file_id": fid
                                        })),
                                    )
                                }
                                "files.completeUploadExternal" | "files.delete" => {
                                    (StatusCode::OK, Json(json!({ "ok": true })))
                                }
                                _ => (StatusCode::OK, Json(json!({ "ok": true }))),
                            }
                        }
                    }
                }),
            );

        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
        let prev_s3_bucket = std::env::var("SYSTEM_KNOWLEDGE_S3_BUCKET").ok();
        let prev_s3_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").ok();
        let prev_s3_sec = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-gcp-project");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", format!("http://{addr}"));
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
        }

        let result = studio_db::test_util::isolated("slack_native_img_upload", |pool| {
            let calls = calls.clone();
            let bin_uploads = bin_uploads.clone();
            let fail_upload_missing_scope = fail_upload_missing_scope.clone();
            let fail_upload_server_err = fail_upload_server_err.clone();
            let stranger_in_channel = stranger_in_channel.clone();
            let (upload_posts, edits_refused) = (upload_posts.clone(), edits_refused.clone());
            let (messages, recorded) = (messages.clone(), recorded.clone());
            let (channel_turns, looks, ending) =
                (channel_turns.clone(), looks.clone(), ending.clone());
            let (hold_upload, held, resume) = (hold_upload.clone(), held.clone(), resume.clone());
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Edwin Chow')")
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
                let thread_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)",
                )
                .bind(thread_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;

                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                     VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'C_SYNC')",
                )
                .bind(install_id)
                .bind(org)
                .bind(&token_ref)
                .bind(project)
                .execute(&pool)
                .await?;

                let owner_conn = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','Owner Slack','h1',now() + interval '1 day')",
                )
                .bind(owner_conn)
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
                .bind(owner_conn)
                .execute(&pool)
                .await?;

                let storage = crate::knowledge_files::Storage::configured()?;
                let insert_png = |pool: sqlx::PgPool,
                                  storage: crate::knowledge_files::Storage,
                                  caption: String,
                                  bytes: Vec<u8>| async move {
                    let mid = Uuid::new_v4();
                    let key = format!("media/{org}/{project}/{mid}");
                    let len = bytes.len() as i64;
                    let obj = storage.put(&key, bytes).await?;
                    let sha = obj.sha256().to_owned();
                    let obj_json = serde_json::to_value(&obj)?;
                    sqlx::query(
                        "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
                         VALUES($1,$2,$3,$4,'image','image/png',$5,$6,$7,$8,'ready',now())",
                    )
                    .bind(mid)
                    .bind(org)
                    .bind(project)
                    .bind(owner)
                    .bind(len)
                    .bind(&sha)
                    .bind(&caption)
                    .bind(&obj_json)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
                         VALUES($1,$2,'thread',$3,'upload',$4)",
                    )
                    .bind(Uuid::new_v4())
                    .bind(mid)
                    .bind(thread_id.to_string())
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                    Ok::<Uuid, anyhow::Error>(mid)
                };

                let m1 = insert_png(pool.clone(), storage.clone(), "First screenshot".into(), b"png-1".to_vec()).await?;
                let m2 = insert_png(pool.clone(), storage.clone(), "Second screenshot".into(), b"png-2".to_vec()).await?;
                let m3 = insert_png(pool.clone(), storage.clone(), "Standalone shot".into(), b"png-3".to_vec()).await?;

                let install_v9 = Install {
                    id: install_id,
                    provider: Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-native-img".into(),
                    app_version: super::super::slack::MANIFEST_VERSION_FILES_WRITE,
                    managed: true,
                };
                let thread_link = format!("https://foundry.tryhamster.com/#thread={thread_id}");
                let parent_card = channel_parent_card(
                    "Native images",
                    "building",
                    &thread_link,
                    &ParentMeta {
                        starter: Some("Edwin Chow".into()),
                        ..Default::default()
                    },
                );

                // 1. Multi-image comment on manifest v9+: ONE files.completeUploadExternal call
                //    preserving both images in order, captions as titles, and attribution + body.
                let multi_comment = json!({
                    "eventId": "evt-multi-1",
                    "name": "thread.activity",
                    "data": {
                        "entryId": "entry-multi-1",
                        "threadId": thread_id.to_string(),
                        "change": "comment",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "body": "Here are both screenshots",
                        "line": "Edwin Chow commented: Here are both screenshots",
                        "media": [
                            {
                                "id": m1.to_string(),
                                "kind": "image",
                                "caption": "First screenshot",
                                "access": true,
                                "url": format!("http://localhost/m/{m1}/original/999/sig1"),
                                "previewUrl": format!("http://localhost/m/{m1}/preview/999/sig1")
                            },
                            {
                                "id": m2.to_string(),
                                "kind": "image",
                                "caption": "Second screenshot",
                                "access": true,
                                "url": format!("http://localhost/m/{m2}/original/999/sig2"),
                                "previewUrl": format!("http://localhost/m/{m2}/preview/999/sig2")
                            }
                        ]
                    }
                });
                show_in_list(
                    &state,
                    &install_v9,
                    "C_SYNC",
                    thread_id,
                    Some(project),
                    "Native images",
                    "building",
                    &thread_link,
                    &parent_card,
                    &multi_comment,
                )
                .await?;

                {
                    let log = calls.lock().unwrap();
                    let get_urls: Vec<_> = log
                        .iter()
                        .filter(|(m, _)| m == "files.getUploadURLExternal")
                        .collect();
                    let completes: Vec<_> = log
                        .iter()
                        .filter(|(m, _)| m == "files.completeUploadExternal")
                        .collect();
                    let reply_posts: Vec<_> = log
                        .iter()
                        .filter(|(m, f)| m == "chat.postMessage" && f.contains_key("thread_ts"))
                        .collect();
                    assert_eq!(get_urls.len(), 2, "expected 2 staged uploads: {log:?}");
                    assert_eq!(
                        get_urls[0].1.get("alt_txt").map(String::as_str),
                        Some("First screenshot")
                    );
                    assert_eq!(
                        get_urls[1].1.get("alt_txt").map(String::as_str),
                        Some("Second screenshot")
                    );
                    assert_eq!(completes.len(), 1, "expected 1 batched completeUploadExternal: {log:?}");
                    assert!(
                        reply_posts.is_empty(),
                        "native upload must not duplicate comment via chat.postMessage: {reply_posts:?}"
                    );
                    assert_eq!(completes[0].1.get("channel_id").map(String::as_str), Some("C_SYNC"));
                    assert_eq!(completes[0].1.get("thread_ts").map(String::as_str), Some("1700.100"));
                    let comment_text = completes[0]
                        .1
                        .get("initial_comment")
                        .map(String::as_str)
                        .unwrap_or("");
                    assert!(
                        comment_text.contains("Edwin Chow") && comment_text.contains("Here are both screenshots"),
                        "initial_comment must preserve attribution and comment body: {comment_text}"
                    );
                    let files_json: Value = serde_json::from_str(
                        completes[0].1.get("files").map(String::as_str).unwrap_or("[]"),
                    )?;
                    assert_eq!(
                        files_json,
                        json!([
                            {"id": "F_IMG_1", "title": "First screenshot"},
                            {"id": "F_IMG_2", "title": "Second screenshot"}
                        ])
                    );
                }
                {
                    let bins = bin_uploads.lock().unwrap();
                    assert_eq!(bins.len(), 2);
                    assert!(bins[0].1.is_none(), "no auth header on upload_url");
                    assert_eq!(bins[0].2, b"png-1");
                    assert!(bins[1].1.is_none(), "no auth header on upload_url");
                    assert_eq!(bins[1].2, b"png-2");
                }
                // Tracking rows persisted so cleanup_mirrored_media calls files.delete.
                let tracked: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media \
                     WHERE resource_id=$1 AND slack_file_id IN ('F_IMG_1', 'F_IMG_2')",
                )
                .bind(thread_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(tracked, 2, "both uploaded images must be tracked for cleanup");

                // 2. Standalone image-only upload on manifest v9+: uploaded natively with header.
                calls.lock().unwrap().clear();
                bin_uploads.lock().unwrap().clear();
                let solo_event = json!({
                    "eventId": "evt-solo-1",
                    "name": "thread.activity",
                    "data": {
                        "entryId": "entry-solo-1",
                        "threadId": thread_id.to_string(),
                        "change": "media",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow added an image to the thread: “Standalone shot”",
                        "media": [{
                            "id": m3.to_string(),
                            "kind": "image",
                            "caption": "Standalone shot",
                            "access": true,
                            "url": format!("http://localhost/m/{m3}/original/999/sig3"),
                            "previewUrl": format!("http://localhost/m/{m3}/preview/999/sig3")
                        }]
                    }
                });
                show_in_list(
                    &state,
                    &install_v9,
                    "C_SYNC",
                    thread_id,
                    Some(project),
                    "Native images",
                    "building",
                    &thread_link,
                    &parent_card,
                    &solo_event,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let completes: Vec<_> = log
                        .iter()
                        .filter(|(m, _)| m == "files.completeUploadExternal")
                        .collect();
                    assert_eq!(completes.len(), 1, "expected native upload for standalone image: {log:?}");
                    assert_eq!(
                        completes[0].1.get("initial_comment").map(String::as_str),
                        Some("Edwin Chow shared an image")
                    );
                }

                // 2b. Videos never go into Slack as files. The video's own media event posts its
                //     caption and a link to the thread page; the comment that shows the same
                //     video, and a replay, post no second link (Foundry showed videos twice).
                let video = Uuid::new_v4();
                let object = storage
                    .put(&format!("media/{org}/{project}/{video}"), b"mp4-once".to_vec())
                    .await?;
                sqlx::query(
                    "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
                     VALUES($1,$2,$3,$4,'video','video/mp4',8,$5,'Once',$6,'ready',now())",
                )
                .bind(video)
                .bind(org)
                .bind(project)
                .bind(owner)
                .bind(object.sha256())
                .bind(serde_json::to_value(&object)?)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
                     VALUES($1,$2,'thread',$3,'upload',$4)",
                )
                .bind(Uuid::new_v4())
                .bind(video)
                .bind(thread_id.to_string())
                .bind(owner)
                .execute(&pool)
                .await?;
                let video_event = |entry: &str, change: &str| {
                    let mut data = json!({
                        "entryId": entry,
                        "threadId": thread_id.to_string(),
                        "change": change,
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "media": [{
                            "id": video.to_string(),
                            "kind": "video",
                            "caption": "Once",
                            "access": true,
                            "url": format!("http://localhost/m/{video}/original/999/sigv")
                        }]
                    });
                    if change == "comment" {
                        data["body"] = json!("Walkthrough attached");
                        data["line"] = json!("Edwin Chow commented on the thread with a video");
                        data["mediaIds"] = json!([video.to_string()]);
                    } else {
                        data["line"] = json!("Edwin Chow added a video to the thread: “Once”");
                    }
                    json!({ "eventId": format!("evt-{entry}"), "name": "thread.activity", "data": data })
                };
                calls.lock().unwrap().clear();
                bin_uploads.lock().unwrap().clear();
                for event in [
                    video_event("once-media", "media"),
                    video_event("once-comment", "comment"),
                    video_event("once-comment", "comment"),
                ] {
                    show_in_list(
                        &state,
                        &install_v9,
                        "C_SYNC",
                        thread_id,
                        Some(project),
                        "Native images",
                        "building",
                        &thread_link,
                        &parent_card,
                        &event,
                    )
                    .await?;
                }
                {
                    let log = calls.lock().unwrap();
                    assert!(
                        !log.iter().any(|(m, _)| m.starts_with("files.")),
                        "a video never uploads: {log:?}"
                    );
                    let page_link = format!("/threads/{thread_id}|Once>");
                    let links = log
                        .iter()
                        .filter(|(m, f)| {
                            m == "chat.postMessage"
                                && f.get("text").is_some_and(|t| t.contains(&page_link))
                        })
                        .count();
                    assert_eq!(links, 1, "one link to the thread page: {log:?}");
                    assert!(
                        !log.iter().any(|(_, f)| f
                            .values()
                            .any(|v| v.contains(&format!("/api/v1/media/{video}")))),
                        "no link to the download route: {log:?}"
                    );
                    assert!(
                        log.iter().any(|(m, f)| m == "chat.postMessage"
                            && f.get("text").is_some_and(|t| t.contains("Walkthrough attached"))),
                        "the comment's words still post: {log:?}"
                    );
                }
                assert!(bin_uploads.lock().unwrap().is_empty());
                let tracked: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media WHERE media_id=$1",
                )
                .bind(video)
                .fetch_one(&pool)
                .await?;
                assert_eq!(tracked, 0, "a link leaves no Slack file to track");

                // 3. Fallback when files:write is absent (manifest v8): uses signed image_url blocks.
                calls.lock().unwrap().clear();
                let install_v8 = Install {
                    id: install_id,
                    provider: Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-native-img".into(),
                    app_version: super::super::slack::MANIFEST_VERSION_FILES_WRITE - 1,
                    managed: true,
                };
                let v8_event = json!({
                    "eventId": "evt-v8-1",
                    "name": "thread.activity",
                    "data": {
                        "entryId": "entry-v8-1",
                        "threadId": thread_id.to_string(),
                        "change": "comment",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "body": "Legacy app without files:write",
                        "line": "Edwin Chow commented: Legacy app without files:write",
                        "media": [{
                            "id": m1.to_string(),
                            "kind": "image",
                            "caption": "First screenshot",
                            "access": true,
                            "url": format!("http://localhost/m/{m1}/original/999/sig1"),
                            "previewUrl": format!("http://localhost/m/{m1}/preview/999/sig1")
                        }]
                    }
                });
                show_in_list(
                    &state,
                    &install_v8,
                    "C_SYNC",
                    thread_id,
                    Some(project),
                    "Native images",
                    "building",
                    &thread_link,
                    &parent_card,
                    &v8_event,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    assert!(
                        !log.iter().any(|(m, _)| m.starts_with("files.")),
                        "manifest v8 must not call files.* APIs: {log:?}"
                    );
                    let post = log
                        .iter()
                        .find(|(m, f)| m == "chat.postMessage" && f.contains_key("thread_ts"))
                        .expect("expected chat.postMessage fallback");
                    let blocks: Value = serde_json::from_str(post.1.get("blocks").unwrap())?;
                    assert_eq!(blocks[0]["type"], "context");
                    assert_eq!(blocks[1]["type"], "section");
                    assert_eq!(blocks[2]["type"], "image");
                    assert!(blocks[2]["image_url"].as_str().unwrap().contains("/preview/"));
                }

                // 4. Failure fallback when files.getUploadURLExternal returns missing_scope or upload POST fails.
                calls.lock().unwrap().clear();
                fail_upload_missing_scope.store(true, Ordering::SeqCst);
                let missing_scope_event = json!({
                    "eventId": "evt-fail-scope",
                    "name": "thread.activity",
                    "data": {
                        "entryId": "entry-fail-scope",
                        "threadId": thread_id.to_string(),
                        "change": "comment",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "body": "Fallback on missing_scope",
                        "line": "Edwin Chow commented: Fallback on missing_scope",
                        "media": [{
                            "id": m1.to_string(),
                            "kind": "image",
                            "caption": "First screenshot",
                            "access": true,
                            "url": format!("http://localhost/m/{m1}/original/999/sig1"),
                            "previewUrl": format!("http://localhost/m/{m1}/preview/999/sig1")
                        }]
                    }
                });
                show_in_list(
                    &state,
                    &install_v9,
                    "C_SYNC",
                    thread_id,
                    Some(project),
                    "Native images",
                    "building",
                    &thread_link,
                    &parent_card,
                    &missing_scope_event,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let post = log
                        .iter()
                        .find(|(m, f)| m == "chat.postMessage" && f.contains_key("thread_ts"))
                        .expect("missing_scope must fall back to chat.postMessage");
                    let blocks: Value = serde_json::from_str(post.1.get("blocks").unwrap())?;
                    assert_eq!(blocks[0]["type"], "context");
                    assert_eq!(blocks[1]["type"], "section");
                    assert!(
                        blocks[2]["text"]["text"].as_str().unwrap()
                            .contains(&format!("/api/v1/media/{m1}|First screenshot>")),
                        "a sign-in link that does not end: {blocks}"
                    );
                    assert!(!post.1["blocks"].contains("image_url"), "{blocks}");
                }

                calls.lock().unwrap().clear();
                fail_upload_missing_scope.store(false, Ordering::SeqCst);
                fail_upload_server_err.store(true, Ordering::SeqCst);
                upload_posts.store(0, Ordering::SeqCst);
                let m4 = insert_png(
                    pool.clone(),
                    storage.clone(),
                    "Fallback shot".into(),
                    b"png-4".to_vec(),
                )
                .await?;
                let server_err_event = json!({
                    "eventId": "evt-fail-500",
                    "name": "thread.activity",
                    "data": {
                        "entryId": "entry-fail-500",
                        "threadId": thread_id.to_string(),
                        "change": "media",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow added an image to the thread: “Fallback shot”",
                        "media": [{
                            "id": m4.to_string(),
                            "kind": "image",
                            "caption": "Fallback shot",
                            "access": true,
                            "url": format!("http://localhost/m/{m4}/original/999/sig4"),
                            "previewUrl": format!("http://localhost/m/{m4}/preview/999/sig4")
                        }]
                    }
                });
                show_in_list(
                    &state,
                    &install_v9,
                    "C_SYNC",
                    thread_id,
                    Some(project),
                    "Native images",
                    "building",
                    &thread_link,
                    &parent_card,
                    &server_err_event,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let post = log
                        .iter()
                        .find(|(m, f)| m == "chat.postMessage" && f.contains_key("thread_ts"))
                        .expect("upload POST 500 must fall back to chat.postMessage");
                    let blocks: Value = serde_json::from_str(post.1.get("blocks").unwrap())?;
                    assert!(
                        blocks[1]["text"]["text"].as_str().unwrap()
                            .contains(&format!("/api/v1/media/{m4}|Fallback shot>")),
                        "a sign-in link that does not end: {blocks}"
                    );
                    assert!(!post.1["blocks"].contains("image_url"), "{blocks}");
                }
                assert_eq!(
                    upload_posts.load(Ordering::SeqCst),
                    3,
                    "a failed upload is tried again before the link"
                );
                for (level, reason) in [
                    ("WARN", "old_app"),
                    ("ERROR", "missing_scope"),
                    ("ERROR", "upload_failed"),
                ] {
                    assert_eq!(recorded.count(level, reason), 1, "{reason} is recorded once");
                }

                // 5. Who is in the private sync channel never decides it: a person who joins later
                //    with no Hamster link, and then a member whose link lapsed, both still get
                //    uploaded pictures. The first event also carries a video, which stays a link.
                fail_upload_server_err.store(false, Ordering::SeqCst);
                let v1 = Uuid::new_v4();
                let video_obj = storage
                    .put(&format!("media/{org}/{project}/{v1}"), b"mp4-1".to_vec())
                    .await?;
                sqlx::query(
                    "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
                     VALUES($1,$2,$3,$4,'video','video/mp4',5,$5,'Walkthrough',$6,'ready',now())",
                )
                .bind(v1)
                .bind(org)
                .bind(project)
                .bind(owner)
                .bind(video_obj.sha256())
                .bind(serde_json::to_value(&video_obj)?)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
                     VALUES($1,$2,'thread',$3,'upload',$4)",
                )
                .bind(Uuid::new_v4())
                .bind(v1)
                .bind(thread_id.to_string())
                .bind(owner)
                .execute(&pool)
                .await?;
                for case in ["joined-later", "lapsed-link"] {
                    if case == "joined-later" {
                        stranger_in_channel.store(true, Ordering::SeqCst);
                    } else {
                        stranger_in_channel.store(false, Ordering::SeqCst);
                        sqlx::query("UPDATE agent_connections SET expires_at=now() - interval '1 day' WHERE id=$1")
                            .bind(owner_conn)
                            .execute(&pool)
                            .await?;
                    }
                    // A member_joined event drops the cached membership, as Slack ingress does.
                    super::super::slack::invalidate_channel_caches("C_SYNC");
                    calls.lock().unwrap().clear();
                    bin_uploads.lock().unwrap().clear();
                    let shot = insert_png(
                        pool.clone(),
                        storage.clone(),
                        format!("Shot {case}"),
                        b"png-5".to_vec(),
                    )
                    .await?;
                    let mut media = vec![json!({
                        "id": shot.to_string(),
                        "kind": "image",
                        "caption": format!("Shot {case}"),
                        "access": true,
                        "url": format!("http://localhost/m/{shot}/original/999/sig5"),
                        "previewUrl": format!("http://localhost/m/{shot}/preview/999/sig5")
                    })];
                    if case == "joined-later" {
                        media.push(json!({
                            "id": v1.to_string(),
                            "kind": "video",
                            "caption": "Walkthrough",
                            "access": true,
                            "url": format!("http://localhost/m/{v1}/original/999/sigv")
                        }));
                    }
                    let event = json!({
                        "eventId": format!("evt-{case}"),
                        "name": "thread.activity",
                        "data": {
                            "entryId": format!("entry-{case}"),
                            "threadId": thread_id.to_string(),
                            "change": "media",
                            "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                            "line": "Edwin Chow added media to the thread",
                            "media": media
                        }
                    });
                    show_in_list(
                        &state,
                        &install_v9,
                        "C_SYNC",
                        thread_id,
                        Some(project),
                        "Native images",
                        "building",
                        &thread_link,
                        &parent_card,
                        &event,
                    )
                    .await?;
                    let log = calls.lock().unwrap();
                    let complete = log
                        .iter()
                        .find(|(m, _)| m == "files.completeUploadExternal")
                        .unwrap_or_else(|| panic!("{case}: the picture must upload: {log:?}"));
                    if case == "joined-later" {
                        assert!(
                            complete.1["initial_comment"]
                                .contains(&format!("/threads/{thread_id}|Walkthrough>")),
                            "the video links its thread page: {complete:?}"
                        );
                    }
                    assert!(
                        !log.iter().any(|(_, f)| f.values().any(|v| v.contains("image_url")
                            || v.contains("/m/"))),
                        "{case}: no picture goes out as a link that ends: {log:?}"
                    );
                    drop(log);
                    assert_eq!(bin_uploads.lock().unwrap().len(), 1, "{case}");
                }
                let tracked_video: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM slack_thread_list_media WHERE media_id=$1",
                )
                .bind(v1)
                .fetch_one(&pool)
                .await?;
                assert_eq!(tracked_video, 0, "a link leaves no Slack file to track");

                // 6. Three messages above hold no Slack file: one member link that ends (old
                //    app) and two sign-in links. A fourth holds a picture removed since. The
                //    repair puts a Slack file into the three and takes the fourth out.
                let gone = insert_png(pool.clone(), storage.clone(), "Gone".into(), b"png-6".to_vec()).await?;
                sqlx::query("UPDATE media_attachments SET removed_at=now(), removed_by=$2 WHERE media_id=$1")
                    .bind(gone)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                record_mirrored_images(
                    &pool,
                    install_id,
                    thread_id,
                    "C_SYNC",
                    "1600.1",
                    true,
                    None,
                    Some("Edwin Chow"),
                    &[super::super::media::Image {
                        media_id: Some(gone),
                        url: format!("http://localhost/m/{gone}/preview/999/sig6"),
                        caption: "Gone".into(),
                        slack_file: None,
                    }],
                )
                .await?;
                let age = || {
                    sqlx::query("UPDATE slack_thread_list_media SET created_at=now()-interval '9 days', updated_at=now()-interval '9 days'")
                        .execute(&pool)
                };
                assert_eq!(pictures::repair(&state).await?, 0, "nothing is due yet");
                age().await?;
                calls.lock().unwrap().clear();
                // Another Studio is at it: this one leaves it alone.
                let other = crate::db_lock::Exclusive::try_take(&pool, "studio.slack-picture-repair")
                    .await?
                    .expect("free");
                assert_eq!(pictures::repair(&state).await?, 0);
                assert!(calls.lock().unwrap().is_empty());
                other.release().await?;

                edits_refused.store(2, Ordering::SeqCst);
                pictures::repair(&state).await?;
                {
                    let log = calls.lock().unwrap();
                    let count = |method: &str| log.iter().filter(|(m, _)| m == method).count();
                    // The first screenshot is in the channel as a file already: no second upload.
                    assert_eq!(count("files.getUploadURLExternal"), 1, "{log:?}");
                    let complete = log
                        .iter()
                        .find(|(m, _)| m == "files.completeUploadExternal")
                        .expect("one upload");
                    assert!(!complete.1.contains_key("channel_id"), "posts no message: {complete:?}");
                    assert_eq!(count("chat.update"), 5, "three edits, two tried again: {log:?}");
                    assert_eq!(count("chat.postMessage"), 0);
                    assert!(
                        log.iter().any(|(m, f)| m == "chat.delete" && f["ts"] == "1600.1"),
                        "a removed picture never comes back: {log:?}"
                    );
                }
                {
                    let kept = messages.lock().unwrap();
                    let with_files: Vec<&String> = kept
                        .values()
                        .filter_map(|m| m.get("blocks"))
                        .filter(|blocks| blocks.contains("slack_file"))
                        .collect();
                    assert_eq!(with_files.len(), 3);
                    for blocks in with_files {
                        assert!(!blocks.contains("image_url") && !blocks.contains("/api/v1/media/"), "{blocks}");
                    }
                    assert!(
                        kept.values().any(|m| m.get("blocks").is_some_and(|b| b.contains("slack_file")
                            && b.contains("Legacy app without files:write"))),
                        "the words stay"
                    );
                }
                // Again, as after a restart: nothing left to do.
                age().await?;
                calls.lock().unwrap().clear();
                assert_eq!(pictures::repair(&state).await?, 0);
                assert!(calls.lock().unwrap().is_empty());

                // Removing a repaired picture deletes its file and its message.
                cleanup_mirrored_media(&state, thread_id, m4).await;
                {
                    let log = calls.lock().unwrap();
                    assert!(log.iter().any(|(m, _)| m == "files.delete"), "{log:?}");
                    assert!(log.iter().any(|(m, _)| m == "chat.delete"), "{log:?}");
                }

                // The later parts use new threads: one that started in the sync channel, one that
                // started in another private channel, and one that only the sync channel shows.
                Box::pin(async {
                    let new_thread = |origin: Option<(&'static str, &'static str)>| {
                        let pool = pool.clone();
                        async move {
                            let id = Uuid::new_v4();
                            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
                                .bind(id).bind(org).bind(project).bind(owner).execute(&pool).await?;
                            sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Later','Later','building')")
                                .bind(id).execute(&pool).await?;
                            if let Some((channel, ts)) = origin {
                                sqlx::query(
                                    "INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread) \
                                     VALUES($1,$2,'T1',$3,$4,$5,ARRAY[$5],$6,$7)",
                                )
                                .bind(org).bind(install_id).bind(format!("{channel}:{ts}")).bind(id)
                                .bind(owner).bind(channel).bind(ts).execute(&pool).await?;
                            }
                            Ok::<Uuid, anyhow::Error>(id)
                        }
                    };
                    let shot = |thread: Uuid, caption: &'static str| {
                        let (pool, storage) = (pool.clone(), storage.clone());
                        async move {
                            let id = insert_png(pool.clone(), storage, caption.into(), caption.into()).await?;
                            sqlx::query("UPDATE media_attachments SET target_id=$2 WHERE media_id=$1")
                                .bind(id).bind(thread.to_string()).execute(&pool).await?;
                            Ok::<Uuid, anyhow::Error>(id)
                        }
                    };
                    let activity = |thread: Uuid, change: &str, body: Option<&str>, shots: &[Uuid]| {
                        let media: Vec<Value> = shots
                            .iter()
                            .map(|id| json!({
                                "id": id, "kind": "image", "caption": "Later shot", "access": true,
                                "url": format!("http://localhost/m/{id}/original/999/sig"),
                                "previewUrl": format!("http://localhost/m/{id}/preview/999/sig"),
                            }))
                            .collect();
                        json!({"name": "thread.activity", "data": {
                            "entryId": Uuid::new_v4(), "threadId": thread, "change": change,
                            "by": {"memberId": owner, "name": "Edwin Chow"}, "body": body,
                            "line": "Edwin Chow added media to the thread", "media": media,
                        }})
                        .to_string()
                    };
                    let turn = |kind: &'static str| {
                        *channel_turns.lock().unwrap() = kind;
                        looks.store(0, Ordering::SeqCst);
                        super::super::slack::invalidate_channel_caches("C_SYNC");
                        calls.lock().unwrap().clear();
                        ending.lock().unwrap().clear();
                    };
                    let count = |method: &str| {
                        calls.lock().unwrap().iter().filter(|(m, _)| m == method).count()
                    };
                    let in_sync = new_thread(Some(("C_SYNC", "1650.1"))).await?;
                    let elsewhere = new_thread(Some(("C_OTHER", "1650.2"))).await?;
                    sqlx::query("UPDATE chat_installs SET thread_list_channel=NULL WHERE id=$1")
                        .bind(install_id).execute(&pool).await?;
                    let unsynced = shot(in_sync, "unsynced").await?;
                    turn("private");
                    super::project(&state, &activity(in_sync, "media", None, &[unsynced])).await?;
                    assert_eq!(count("files.getUploadURLExternal"), 0, "not a sync channel now");
                    sqlx::query("UPDATE chat_installs SET thread_list_channel='C_SYNC' WHERE id=$1")
                        .bind(install_id).execute(&pool).await?;

                    // 7. A thread that started inside the sync channel uploads its pictures there,
                    //    with and without words. Another conversation never gets an upload.
                    turn("private");
                    let first = shot(in_sync, "first").await?;
                    let second = shot(in_sync, "second").await?;
                    super::project(&state, &activity(in_sync, "media", None, &[first])).await?;
                    super::project(&state, &activity(in_sync, "comment", Some("Look here"), &[second])).await?;
                    {
                        let log = calls.lock().unwrap();
                        let done: Vec<_> = log
                            .iter()
                            .filter(|(m, _)| m == "files.completeUploadExternal")
                            .map(|(_, f)| (f["channel_id"].as_str(), f["thread_ts"].as_str(), f["initial_comment"].clone()))
                            .collect();
                        assert_eq!(done.len(), 2, "{log:?}");
                        assert!(done.iter().all(|(c, ts, _)| (*c, *ts) == ("C_SYNC", "1650.1")), "{done:?}");
                        assert_eq!(done[0].2, "Edwin Chow shared an image");
                        assert!(done[1].2.contains("Look here"), "{done:?}");
                    }
                    assert_eq!(count("chat.postMessage"), 0);
                    let other = shot(elsewhere, "other").await?;
                    super::project(&state, &activity(elsewhere, "media", None, &[other])).await?;
                    assert_eq!(count("files.getUploadURLExternal"), 2, "no upload elsewhere");
                    {
                        let shown = ending.lock().unwrap();
                        assert!(!shown.is_empty() && shown.iter().all(|(c, _)| c == "C_OTHER"), "{shown:?}");
                    }
                    cleanup_mirrored_media(&state, in_sync, first).await;
                    assert_eq!(count("files.delete"), 1, "removal finds the file");

                    // 8. One picture uses all its tries: the next one goes out as a link at once.
                    //    Repair then finds the message, also for a thread that started in Slack.
                    for thread in [in_sync, new_thread(None).await?] {
                        turn("private");
                        fail_upload_server_err.store(true, Ordering::SeqCst);
                        upload_posts.store(0, Ordering::SeqCst);
                        let pair = [shot(thread, "late").await?, shot(thread, "later").await?];
                        let mut sweep = SweepCache::default();
                        project_with_cache(&state, &activity(thread, "media", None, &pair), &mut sweep).await?;
                        let next = shot(thread, "next event").await?;
                        project_with_cache(&state, &activity(thread, "comment", Some("Next"), &[next]), &mut sweep).await?;
                        assert_eq!(upload_posts.load(Ordering::SeqCst), 3, "one picture is tried");
                        assert!(ending.lock().unwrap().is_empty(), "{ending:?}");
                        fail_upload_server_err.store(false, Ordering::SeqCst);
                        age().await?;
                        assert_eq!(pictures::repair(&state).await?, 2, "both messages");
                        for picture in pair.iter().chain([&next]) {
                            cleanup_mirrored_media(&state, thread, *picture).await;
                        }
                        assert_eq!(count("files.delete"), 3);
                    }

                    // 9. Each reason at the message: a sign-in link and no link that ends, except
                    //    where the rule keeps the old link, which is a warning.
                    let listed = new_thread(None).await?;
                    for (kind, reason, level) in [
                        ("public", "public", "ERROR"),
                        ("shared", "shared", "ERROR"),
                        ("unread", "channel_check_failed", "ERROR"),
                        ("large", "too_many_people", "WARN"),
                    ] {
                        let picture = shot(listed, kind).await?;
                        turn(kind);
                        let before = recorded.count(level, reason);
                        super::project(&state, &activity(listed, "media", None, &[picture])).await?;
                        assert_eq!(recorded.count(level, reason), before + 1, "{kind}");
                        assert_eq!(count("files.getUploadURLExternal"), 0, "{kind}");
                        let log = calls.lock().unwrap().clone();
                        let signed_in = log.iter().any(|(_, f)| {
                            f.get("blocks").is_some_and(|b| b.contains(&format!("/api/v1/media/{picture}|")))
                        });
                        assert_eq!(signed_in, kind != "large", "{kind}: {log:?}");
                        assert_eq!(ending.lock().unwrap().is_empty(), kind != "large", "{kind}");
                    }
                    // In a thread that started there, a failed check keeps the picture out too.
                    turn("unread");
                    looks.store(1, Ordering::SeqCst);
                    let unread = shot(in_sync, "unread there").await?;
                    // The sync card cannot check the channel either, so its event waits.
                    let waits = super::project(&state, &activity(in_sync, "media", None, &[unread])).await;
                    assert!(waits.is_err());
                    assert_eq!(count("chat.postMessage"), 1);
                    assert_eq!(count("files.getUploadURLExternal"), 0);
                    assert!(ending.lock().unwrap().is_empty(), "{ending:?}");

                    // 10. No kind of activity puts a link that ends into the private sync channel.
                    turn("private");
                    for thread in [listed, in_sync] {
                        for change in [
                            "media", "comment", "change", "question", "answer", "outcome", "joined",
                            "review", "release", "milestone", "decision", "revision", "proposal",
                        ] {
                            for body in [None, Some("With words")] {
                                let picture = shot(thread, "any kind").await?;
                                super::project(&state, &activity(thread, change, body, &[picture])).await?;
                            }
                        }
                    }
                    assert!(count("files.completeUploadExternal") >= 4);
                    assert!(ending.lock().unwrap().is_empty(), "{ending:?}");

                    // 11. The message's pictures change while repair uploads: one joins, one goes.
                    sqlx::query("DELETE FROM slack_thread_list_media").execute(&pool).await?;
                    let image = |id: Uuid| super::super::media::Image {
                        media_id: Some(id),
                        url: format!("https://h.example/api/v1/media/{id}"),
                        caption: "Later shot".into(),
                        slack_file: None,
                    };
                    let [stays, goes, joins] = [
                        shot(listed, "stays").await?,
                        shot(listed, "goes").await?,
                        shot(listed, "joins").await?,
                    ];
                    let posted = HashMap::from([
                        ("channel".to_owned(), "C_SYNC".to_owned()),
                        ("ts".to_owned(), "1660.1".to_owned()),
                        ("text".to_owned(), "Edwin Chow shared 2 images".to_owned()),
                    ]);
                    messages.lock().unwrap().insert("1660.1".into(), posted);
                    record_mirrored_images(
                        &pool, install_id, listed, "C_SYNC", "1660.1", true, None,
                        Some("Edwin Chow"), &[image(goes), image(stays)],
                    )
                    .await?;
                    set_last_media_group(
                        &pool, install_id, listed, "1660.1", &owner.to_string(),
                        &[image(goes), image(stays)],
                    )
                    .await?;
                    age().await?;
                    turn("private");
                    upload_posts.store(0, Ordering::SeqCst);
                    hold_upload.store(2, Ordering::SeqCst);
                    let meanwhile = async {
                        held.notified().await;
                        sqlx::query("UPDATE media_attachments SET removed_at=now(), removed_by=$2 WHERE media_id=$1")
                            .bind(goes).bind(owner).execute(&pool).await?;
                        cleanup_mirrored_media(&state, listed, goes).await;
                        record_mirrored_images(
                            &pool, install_id, listed, "C_SYNC", "1660.1", true, None,
                            Some("Edwin Chow"), &[image(stays), image(joins)],
                        )
                        .await?;
                        resume.notify_one();
                        anyhow::Ok(())
                    };
                    let (done, changed) = tokio::join!(pictures::repair(&state), meanwhile);
                    changed?;
                    assert_eq!(done?, 1);
                    hold_upload.store(0, Ordering::SeqCst);
                    let shown = messages.lock().unwrap()["1660.1"]["blocks"].clone();
                    assert_eq!(shown.matches("slack_file").count(), 2, "the new one and the old one: {shown}");
                    let lists: Vec<Value> = sqlx::query_scalar(
                        "SELECT images FROM slack_thread_list_media WHERE message_ts='1660.1'",
                    )
                    .fetch_all(&pool)
                    .await?;
                    assert_eq!(lists.len(), 2);
                    for list in lists {
                        let kept: Vec<super::super::media::Image> = serde_json::from_value(list)?;
                        let ids: Vec<_> = kept.iter().filter_map(|image| image.media_id).collect();
                        assert_eq!(ids, [stays, joins]);
                        assert!(kept.iter().all(|image| image.slack_file.is_some()), "{kept:?}");
                    }

                    // 12. A document was restricted after its picture was posted: repair leaves
                    //     the picture out and the message links to it.
                    let secret = shot(listed, "secret").await?;
                    let document = Uuid::new_v4();
                    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id,private) VALUES($1,$2,$3,$3,'document','{}',$4,true)")
                        .bind(document).bind(org).bind(project).bind(owner).execute(&pool).await?;
                    sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,body,data,operation_id) VALUES($1,$2,$3,$4,'comment','document',$5,'See this',$6,'secret-1')")
                        .bind(org).bind(project).bind(listed).bind(owner).bind(document.to_string())
                        .bind(json!({"mediaIds": [secret]})).execute(&pool).await?;
                    let posted = HashMap::from([("text".to_owned(), "See this".to_owned())]);
                    messages.lock().unwrap().insert("1660.2".into(), posted);
                    record_mirrored_images(
                        &pool, install_id, listed, "C_SYNC", "1660.2", false, Some("See this"), None,
                        &[image(secret)],
                    )
                    .await?;
                    age().await?;
                    stranger_in_channel.store(true, Ordering::SeqCst);
                    turn("private");
                    assert_eq!(pictures::repair(&state).await?, 0);
                    assert_eq!(count("files.getUploadURLExternal"), 0, "{calls:?}");
                    stranger_in_channel.store(false, Ordering::SeqCst);

                    // 13. An app update makes a new install. Removing a picture still deletes its
                    //     file, also when its record was left on the old install.
                    let fresh = Uuid::new_v4();
                    let connected = super::super::Connected {
                        workspace_id: "T1".into(),
                        workspace_name: "Acme".into(),
                        app_user_id: "UBOT".into(),
                    };
                    let mut tx = pool.begin().await?;
                    super::super::setup::swap(&mut tx, super::super::setup::Swap {
                        org,
                        provider: Provider::Slack,
                        install: fresh,
                        token_ref: format!("system-project-{fresh}-{}", Uuid::new_v4()),
                        verification_ref: None,
                        connected: &connected,
                        app: None,
                    })
                    .await?;
                    tx.commit().await?;
                    let on = |install: Uuid| {
                        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM slack_thread_list_media WHERE install_id=$1")
                            .bind(install)
                            .fetch_one(&pool)
                    };
                    assert_eq!(on(install_id).await?, 0, "the records move with the app");
                    turn("private");
                    cleanup_mirrored_media(&state, listed, stays).await;
                    assert!(count("files.delete") > 0, "{calls:?}");
                    for by_removal in [true, false] {
                        sqlx::query("UPDATE slack_thread_list_media SET install_id=$1")
                            .bind(install_id).execute(&pool).await?;
                        if by_removal {
                            turn("private");
                            cleanup_mirrored_media(&state, listed, joins).await;
                            assert!(count("files.delete") > 0, "{calls:?}");
                        } else {
                            pictures::repair(&state).await?;
                        }
                        assert_eq!(on(install_id).await?, 0);
                    }

                    // 14. Several installs hold the same record: the rest still move, no record
                    //     of a Slack file goes, and another workspace's records stay.
                    sqlx::query("DELETE FROM slack_thread_list_media").execute(&pool).await?;
                    let [older, elsewhere] = [Uuid::new_v4(), Uuid::new_v4()];
                    for (id, workspace) in [(older, "T1"), (elsewhere, "T2")] {
                        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,revoked_at) VALUES($1,$2,'slack',$3,'UBOT','gone',now())")
                            .bind(id).bind(org).bind(workspace).execute(&pool).await?;
                    }
                    let [twice, left, both, foreign] = [
                        Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
                    ];
                    for (install, media, actor) in [
                        (older, twice, "old"),
                        (install_id, twice, "old"),
                        (fresh, twice, "active"),
                        (older, left, "oldest"),
                        (install_id, left, "newest"),
                        (install_id, both, "old"),
                        (fresh, both, "active"),
                        (elsewhere, foreign, "other"),
                    ] {
                        record_mirrored_images(
                            &pool, install, listed, "C_SYNC", &format!("1670.{media}"), true, None,
                            Some(actor), &[image(media)],
                        )
                        .await?;
                    }
                    for (install, media, channel, file) in [
                        (install_id, left, "C_SYNC", "F_LEFT"),
                        (older, both, "C_BEFORE", "F_BOTH"),
                        (install_id, both, "C_SYNC", "F_BOTH"),
                        (install_id, both, "C_SYNC", "F_BOTH_2"),
                        (elsewhere, foreign, "C_SYNC", "F_OTHER"),
                    ] {
                        record_mirrored_file(&pool, install, listed, media, channel, file).await?;
                    }
                    turn("private");
                    pictures::adopt_records(&pool).await;
                    let mut kept: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
                        "SELECT install_id, media_id, coalesce(slack_file_id, actor_name) \
                         FROM slack_thread_list_media",
                    )
                    .fetch_all(&pool)
                    .await?;
                    let mut expected = vec![
                        (fresh, twice, "active".to_owned()),
                        (fresh, left, "newest".to_owned()),
                        (fresh, left, "F_LEFT".to_owned()),
                        (fresh, both, "active".to_owned()),
                        (fresh, both, "F_BOTH".to_owned()),
                        (fresh, both, "F_BOTH_2".to_owned()),
                        (elsewhere, foreign, "other".to_owned()),
                        (elsewhere, foreign, "F_OTHER".to_owned()),
                    ];
                    expected.sort();
                    kept.sort();
                    assert_eq!(kept, expected);
                    for (media, files) in [(left, vec!["F_LEFT"]), (both, vec!["F_BOTH", "F_BOTH_2"])] {
                        turn("private");
                        cleanup_mirrored_media(&state, listed, media).await;
                        let mut deleted: Vec<String> = calls.lock().unwrap().iter()
                            .filter(|(method, _)| method == "files.delete")
                            .filter_map(|(_, f)| f.get("file").cloned())
                            .collect();
                        deleted.sort();
                        assert_eq!(deleted, files, "{calls:?}");
                    }
                    assert_eq!(on(elsewhere).await?, 2);
                    anyhow::Ok(())
                })
                .await?;

                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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
    async fn postgres_thread_cards_follow_merged_open_and_closed_changes() -> anyhow::Result<()> {
        use axum::{Json, Router, http::Uri};
        use std::sync::{Arc, Mutex};

        type SlackCallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;
        let _env_guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;
        let calls: SlackCallLog = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let next_ts = Arc::new(std::sync::atomic::AtomicUsize::new(1));

        let app = Router::new().fallback(move |uri: Uri, body: String| {
            let recorded = recorded.clone();
            let next_ts = next_ts.clone();
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                let mut fields: HashMap<String, String> =
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&body) {
                        map.into_iter()
                            .map(|(k, v)| {
                                (
                                    k,
                                    v.as_str()
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| v.to_string()),
                                )
                            })
                            .collect()
                    } else {
                        url::form_urlencoded::parse(body.as_bytes())
                            .into_owned()
                            .collect()
                    };
                let channel = fields
                    .get("channel")
                    .cloned()
                    .unwrap_or_else(|| "CSYNC".into());
                fields.entry("channel".into()).or_insert(channel.clone());
                if method == "conversations.info" {
                    return Json(json!({
                        "ok": true,
                        "channel": { "id": channel, "is_private": true }
                    }));
                }
                if method == "conversations.history" {
                    return Json(json!({ "ok": true, "messages": [] }));
                }
                recorded.lock().unwrap().push((method, fields));
                let n = next_ts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Json(json!({"ok": true, "channel": channel, "ts": format!("1700.000{n}")}))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = std::env::temp_dir()
            .join(format!("slack-done-after-merge-{}", Uuid::new_v4()))
            .join("gcloud");
        std::fs::create_dir_all(cli.parent().unwrap())?;
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = secrets ] && [ \"$2\" = versions ] && [ \"$3\" = access ]; then printf 'xoxb-done-test'; exit 0; fi\nexit 0\n",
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
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
        }

        let result = studio_db::test_util::isolated("slack_done_after_merge", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                let project_id = Uuid::new_v4();
                let install_id = Uuid::new_v4();
                let repo_id = Uuid::new_v4();

                sqlx::query(
                    "INSERT INTO users(id,email,name) VALUES($1,'owner@done.test','Edwin Chow')",
                )
                .bind(owner)
                .execute(&pool)
                .await?;
                let org = state.authz.bootstrap_org(owner).await?;
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                    .bind(project_id)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(project_id)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                     VALUES($1,$2,'slack','TDONE','UBOT',$3,9,$4,'CSYNC')",
                )
                .bind(install_id)
                .bind(org)
                .bind(&token_ref)
                .bind(project_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) \
                     VALUES($1,'done-test','our-git','token','done','organization',$2,'done','done','done','active')",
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
                .bind(project_id)
                .execute(&pool)
                .await?;

                let insert_thread = |pool: PgPool, title: &'static str| async move {
                    let tid = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                         VALUES($1,$2,$3,$3,'thread','{}',$4)",
                    )
                    .bind(tid)
                    .bind(org)
                    .bind(project_id)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,$2,'discovery')",
                    )
                    .bind(tid)
                    .bind(title)
                    .execute(&pool)
                    .await?;
                    Ok::<Uuid, anyhow::Error>(tid)
                };

                // (a) Sandbox-free thread with a merged change: parent card becomes Done and
                //     stays Done across subsequent thread.activity events and link unfurls.
                let t_merged = insert_thread(pool.clone(), "Sandbox-free merged thread").await?;
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,approved_by,approved_at,merge_sha) \
                     VALUES($1,$2,$3,$4,'aaa','bbb','ccc','merged',$5,'edwin/fix',$5,now(),'ddd')",
                )
                .bind(Uuid::new_v4())
                .bind(project_id)
                .bind(t_merged)
                .bind(repo_id)
                .bind(owner)
                .execute(&pool)
                .await?;

                let merged_event = json!({
                    "eventId": "evt-merged-1",
                    "name": "thread.updated",
                    "data": {
                        "threadId": t_merged.to_string(),
                        "title": "Sandbox-free merged thread",
                        "change": "merged"
                    }
                })
                .to_string();
                project(&state, &merged_event).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "expected initial Done parent card post: {log:?}");
                    assert_eq!(log[0].0, "chat.postMessage");
                    assert!(
                        log[0]
                            .1
                            .get("text")
                            .is_some_and(|t| t.contains("Done")),
                        "initial card must show Done: {:?}",
                        log[0].1
                    );
                }

                // Follow-up comment (thread.activity) must NOT revert parent card to Working.
                calls.lock().unwrap().clear();
                let followup_comment = json!({
                    "eventId": "evt-comment-2",
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_merged.to_string(),
                        "entryId": Uuid::new_v4().to_string(),
                        "change": "comment",
                        "by": { "id": owner.to_string(), "name": "Edwin Chow" },
                        "body": "Verified after merge."
                    }
                })
                .to_string();
                project(&state, &followup_comment).await?;
                {
                    let log = calls.lock().unwrap();
                    let updates: Vec<_> = log
                        .iter()
                        .filter(|(m, _)| m == "chat.update")
                        .collect();
                    assert!(
                        updates.is_empty(),
                        "follow-up thread.activity must not revert Done parent card to Working: {updates:?}"
                    );
                    assert_eq!(
                        log.len(),
                        1,
                        "expected only the threaded comment reply, no parent edit: {log:?}"
                    );
                    assert_eq!(log[0].0, "chat.postMessage");
                    assert!(log[0].1.contains_key("thread_ts"));
                }

                // Link unfurl snapshot must also resolve to Done.
                let snap = load_thread_snapshot(&pool, t_merged)
                    .await?
                    .expect("merged thread snapshot");
                assert_eq!(
                    crate::chat::thread_card::ThreadCardState::resolve(
                        &snap.effective_phase,
                        &snap.meta
                    ),
                    crate::chat::thread_card::ThreadCardState::Done,
                    "link unfurl of merged sandbox-free thread must show Done"
                );

                // (b) Multi-change sandbox-free thread: one merged, one still pending -> stays Working.
                calls.lock().unwrap().clear();
                let t_multi = insert_thread(pool.clone(), "Multi-change thread").await?;
                let sub_b = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,approved_by,approved_at,merge_sha) \
                     VALUES($1,$2,$3,$4,'aaa','bbb','ccc','merged',$5,'edwin/part-1',$5,now(),'ddd')",
                )
                .bind(Uuid::new_v4())
                .bind(project_id)
                .bind(t_multi)
                .bind(repo_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch) \
                     VALUES($1,$2,$3,$4,'aaa','eee','fff','pending',$5,'edwin/part-2')",
                )
                .bind(sub_b)
                .bind(project_id)
                .bind(t_multi)
                .bind(repo_id)
                .bind(owner)
                .execute(&pool)
                .await?;

                let first_merge = json!({
                    "eventId": "evt-multi-1",
                    "name": "thread.updated",
                    "data": {
                        "threadId": t_multi.to_string(),
                        "title": "Multi-change thread",
                        "change": "merged"
                    }
                })
                .to_string();
                project(&state, &first_merge).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert!(
                        log[0]
                            .1
                            .get("text")
                            .is_some_and(|t| t.contains("Working")),
                        "thread with one merged and one pending change must stay Working: {:?}",
                        log[0].1
                    );
                }

                // Once the second change merges, a thread.activity event updates the card to Done
                // even without a thread.updated(change=merged) event.
                calls.lock().unwrap().clear();
                sqlx::query(
                    "UPDATE source_submissions SET state='merged',approved_by=$2,approved_at=now(),merge_sha='ggg',updated_at=now() WHERE id=$1",
                )
                .bind(sub_b)
                .bind(owner)
                .execute(&pool)
                .await?;
                let second_merge_activity = json!({
                    "eventId": "evt-multi-2",
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_multi.to_string(),
                        "entryId": Uuid::new_v4().to_string(),
                        "change": "change",
                        "by": { "id": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow merged part 2",
                        "about": { "id": sub_b.to_string(), "title": "Part 2" }
                    }
                })
                .to_string();
                project(&state, &second_merge_activity).await?;
                {
                    let log = calls.lock().unwrap();
                    let update = log
                        .iter()
                        .find(|(m, _)| m == "chat.update")
                        .expect("parent card must update to Done once all changes merge");
                    assert!(
                        update
                            .1
                            .get("text")
                            .is_some_and(|t| t.contains("Done")),
                        "parent card must read Done after all changes merge: {:?}",
                        update.1
                    );
                }

                // (c) "More coming:" close-out keeps a merged sandbox-free thread in Working.
                calls.lock().unwrap().clear();
                let t_more = insert_thread(pool.clone(), "More coming thread").await?;
                sqlx::query(
                    "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,approved_by,approved_at,merge_sha) \
                     VALUES($1,$2,$3,$4,'aaa','bbb','ccc','merged',$5,'edwin/part-1',$5,now(),'ddd')",
                )
                .bind(Uuid::new_v4())
                .bind(project_id)
                .bind(t_more)
                .bind(repo_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO thread_closeouts(thread_id,kind,reason) VALUES($1,'more_coming','follow-up PR next')",
                )
                .bind(t_more)
                .execute(&pool)
                .await?;

                let more_merged = json!({
                    "eventId": "evt-more-1",
                    "name": "thread.updated",
                    "data": {
                        "threadId": t_more.to_string(),
                        "title": "More coming thread",
                        "change": "merged"
                    }
                })
                .to_string();
                project(&state, &more_merged).await?;
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert!(
                        log[0]
                            .1
                            .get("text")
                            .is_some_and(|t| t.contains("Working")),
                        "thread with more_coming close-out must stay Working: {:?}",
                        log[0].1
                    );
                }
                let more_snap = load_thread_snapshot(&pool, t_more)
                    .await?
                    .expect("more_coming thread snapshot");
                assert_eq!(
                    crate::chat::thread_card::ThreadCardState::resolve(
                        &more_snap.effective_phase,
                        &more_snap.meta
                    ),
                    crate::chat::thread_card::ThreadCardState::Working,
                    "unfurl of more_coming thread must stay Working"
                );

                // (d) A completed delivery whose pull request is open reads In review on every
                //     card, then follows the stored link. Its reader is told of no change.
                let shown = async |thread: Uuid| -> anyhow::Result<&'static str> {
                    let snap = load_thread_snapshot(&pool, thread).await?.expect("snapshot");
                    Ok(crate::chat::thread_card::ThreadCardState::resolve(
                        &snap.effective_phase,
                        &snap.meta,
                    )
                    .descriptor()
                    .label)
                };
                let last = |channel: &str| -> String {
                    let log = calls.lock().unwrap();
                    log.iter()
                        .rev()
                        .find(|(m, f)| {
                            matches!(m.as_str(), "chat.postMessage" | "chat.update")
                                && f.get("channel").is_some_and(|c| c == channel)
                                && f.contains_key("blocks")
                        })
                        .map(|(_, f)| format!("{} {}", f["blocks"], f["text"]))
                        .unwrap_or_default()
                };
                let complete = async |thread: Uuid| -> anyhow::Result<()> {
                    let (conversation, grant) = (Uuid::new_v4(), Uuid::new_v4());
                    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                        .bind(conversation).bind(org).bind(project_id).bind(owner).execute(&pool).await?;
                    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,$6,'system-agent')")
                        .bind(conversation).bind(org).bind(thread).bind(project_id).bind(owner).bind(conversation.to_string()).execute(&pool).await?;
                    sqlx::query("INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'test','test',md5(random()::text),now()+interval '1 day')")
                        .bind(grant).bind(org).bind(project_id).bind(owner).execute(&pool).await?;
                    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','completed')")
                        .bind(thread).bind(org).bind(project_id).bind(conversation).bind(owner).bind(grant).execute(&pool).await?;
                    Ok(())
                };
                let event = |thread: Uuid, name: &str, change: &str| {
                    // Its title is the thread's on an update and the pull request's on activity.
                    let title = if name == "thread.updated" { "Open pull request" } else { "Secret PR" };
                    json!({"eventId": Uuid::new_v4(), "name": name, "data": {
                        "threadId": thread, "entryId": Uuid::new_v4(), "title": title,
                        "change": change, "state": "completed", "line": "Secret PR merged",
                        "about": {"id": "github:9:7", "title": "Secret PR"},
                        "sourceChange": {"id": "github:9:7", "title": "Secret PR", "state": "open",
                            "studioUrl": "https://studio.example/secret"}
                    }})
                    .to_string()
                };

                let t_our_git = insert_thread(pool.clone(), "Open Our Git change").await?;
                complete(t_our_git).await?;
                assert_eq!(shown(t_our_git).await?, "Done", "no change was raised");
                sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch) VALUES($1,$2,$3,$4,'aaa','bbb','ccc','pending',$5,'edwin/open')")
                    .bind(Uuid::new_v4()).bind(project_id).bind(t_our_git).bind(repo_id).bind(owner).execute(&pool).await?;
                assert_eq!(shown(t_our_git).await?, "In review");

                let t_open = insert_thread(pool.clone(), "Open pull request").await?;
                complete(t_open).await?;
                sqlx::query("INSERT INTO thread_external_changes(project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,'github','9','7',$3,$4)")
                    .bind(project_id).bind(t_open).bind(owner).bind(Uuid::new_v4()).execute(&pool).await?;
                sqlx::query("INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,last_notice,origin_channel,origin_thread) VALUES($1,$2,'TDONE','CORIGIN:1.1',$3,$4,ARRAY[$4],'building:0','CORIGIN','1.1')")
                    .bind(org).bind(install_id).bind(t_open).bind(owner).execute(&pool).await?;

                let completed = event(t_open, "thread.updated", "completed");
                crate::chat::notice::deliver(&state, &completed).await?;
                project(&state, &completed).await?;
                assert_eq!(shown(t_open).await?, "In review");
                assert!(last("CSYNC").contains("In review"), "{}", last("CSYNC"));
                assert!(last("CORIGIN").contains("In review"), "{}", last("CORIGIN"));

                let link = async |set: &str| {
                    sqlx::query(&format!(
                        "UPDATE thread_external_changes SET {set},updated_at=clock_timestamp() WHERE thread_id=$1"
                    ))
                    .bind(t_open)
                    .execute(&pool)
                    .await
                };
                // A close and a reopen reach the cards as an update that names no change.
                let bare = json!({"name": "thread.updated", "data": {"threadId": t_open}}).to_string();
                link("closed_at=now()").await?;
                project(&state, &bare).await?;
                assert!(last("CSYNC").contains("Done"), "{}", last("CSYNC"));
                assert!(last("CORIGIN").contains("*Done*"), "{}", last("CORIGIN"));
                link("closed_at=NULL").await?;
                project(&state, &bare).await?;
                assert!(last("CSYNC").contains("In review"), "{}", last("CSYNC"));
                assert!(last("CORIGIN").contains("*In review*"), "{}", last("CORIGIN"));
                link("merged_at=now()").await?;
                project(&state, &event(t_open, "thread.activity", "change")).await?;
                assert!(last("CSYNC").contains("Done"), "{}", last("CSYNC"));
                assert!(last("CORIGIN").contains("*Merged*"), "{}", last("CORIGIN"));
                let log = calls.lock().unwrap();
                let card: Vec<_> = log
                    .iter()
                    .filter(|(m, f)| m == "chat.update" && f["channel"] == "CORIGIN")
                    .chain(log.iter().find(|(_, f)| f.get("channel").is_some_and(|c| c == "CORIGIN")))
                    .collect();
                assert_eq!(card.len(), 4, "one post, then a close, a reopen and a merge");
                assert!(
                    !format!("{card:?}").to_lowercase().contains("secret"),
                    "the delivery card must not name the pull request: {card:?}"
                );
                drop(log);

                Ok(())
            }
        })
        .await;

        server.abort();
        let _ = std::fs::remove_dir_all(cli.parent().unwrap());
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

    #[test]
    fn timeline_media_prefers_original_url_for_gif_and_preview_for_other_images() {
        let (images, other) = timeline_media(&json!({
            "media": [
                {
                    "kind": "image",
                    "mediaType": "image/gif",
                    "caption": "Spinning loader",
                    "access": true,
                    "url": "https://studio.example/m/gif/original",
                    "previewUrl": "https://studio.example/m/gif/preview"
                },
                {
                    "kind": "image",
                    "mediaType": "image/gif",
                    "caption": "GIF without original",
                    "access": true,
                    "url": "",
                    "previewUrl": "https://studio.example/m/gif2/preview"
                },
                {
                    "kind": "image",
                    "mediaType": "image/gif",
                    "caption": "GIF missing url",
                    "access": true,
                    "previewUrl": "https://studio.example/m/gif3/preview"
                },
                {
                    "kind": "image",
                    "mediaType": "image/png",
                    "caption": "Static PNG",
                    "access": true,
                    "url": "https://studio.example/m/png/original",
                    "previewUrl": "https://studio.example/m/png/preview"
                },
                {
                    "kind": "image",
                    "caption": "Omitted mediaType",
                    "access": true,
                    "url": "https://studio.example/m/legacy/original",
                    "previewUrl": "https://studio.example/m/legacy/preview"
                },
                {
                    "kind": "html",
                    "mediaType": "image/gif",
                    "caption": "Page stays preview",
                    "access": true,
                    "url": "https://studio.example/m/page/original",
                    "previewUrl": "https://studio.example/m/page/preview"
                }
            ]
        }));
        assert_eq!(images.len(), 6);
        assert_eq!(images[0].url, "https://studio.example/m/gif/original");
        assert_eq!(images[1].url, "https://studio.example/m/gif2/preview");
        assert_eq!(images[2].url, "https://studio.example/m/gif3/preview");
        assert_eq!(images[3].url, "https://studio.example/m/png/preview");
        assert_eq!(images[4].url, "https://studio.example/m/legacy/preview");
        assert_eq!(images[5].url, "https://studio.example/m/page/preview");
        assert!(other.contains("https://studio.example/m/page/original"));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_activity_images_and_native_slack_upload_preserve_animated_gif()
    -> anyhow::Result<()> {
        use axum::{
            Json, Router,
            body::Bytes,
            extract::Path,
            http::{HeaderMap, StatusCode},
            routing::{post, put},
        };
        use futures::TryStreamExt;
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let _env_guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;

        // Valid 2-frame animated GIF89a (1x1 red -> blue, infinite loop).
        const ANIMATED_GIF: &[u8] = &[
            b'G', b'I', b'F', b'8', b'9', b'a', 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xFF,
            0x00, 0x00, 0x00, 0x00, 0xFF, 0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A',
            b'P', b'E', b'2', b'.', b'0', 0x03, 0x01, 0x00, 0x00, 0x00, 0x21, 0xF9, 0x04, 0x04,
            0x0A, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
            0x02, 0x02, 0x44, 0x01, 0x00, 0x21, 0xF9, 0x04, 0x04, 0x0A, 0x00, 0x00, 0x00, 0x2C,
            0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x4C, 0x01, 0x00,
            0x3B,
        ];
        const STATIC_JPEG_PREVIEW: &[u8] =
            b"\xFF\xD8\xFF\xE0static-first-frame-jpeg-preview\xFF\xD9";

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;
        type BinUploads = Arc<Mutex<Vec<(String, Option<String>, Vec<u8>)>>>;
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let bin_uploads: BinUploads = Arc::new(Mutex::new(Vec::new()));
        let s3_objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let file_seq = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let app = Router::new()
            .route(
                "/test-bucket/{*key}",
                put({
                    let s3 = s3_objects.clone();
                    move |Path(key): Path<String>, body: Bytes| {
                        let s3 = s3.clone();
                        async move {
                            s3.lock().unwrap().insert(key, body.to_vec());
                            (
                                StatusCode::OK,
                                [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                            )
                        }
                    }
                })
                .get({
                    let s3 = s3_objects.clone();
                    move |Path(key): Path<String>| {
                        let s3 = s3.clone();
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
                    }
                }),
            )
            .route(
                "/upload/v1/{fid}",
                post({
                    let bin_uploads = bin_uploads.clone();
                    move |Path(fid): Path<String>, headers: HeaderMap, body: Bytes| {
                        let bin_uploads = bin_uploads.clone();
                        async move {
                            let content_type = headers
                                .get(axum::http::header::CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned);
                            bin_uploads
                                .lock()
                                .unwrap()
                                .push((fid, content_type, body.to_vec()));
                            (StatusCode::OK, "OK")
                        }
                    }
                }),
            )
            .route(
                "/{method}",
                post({
                    let calls = calls.clone();
                    let file_seq = file_seq.clone();
                    move |Path(method): Path<String>, body: String| {
                        let calls = calls.clone();
                        let file_seq = file_seq.clone();
                        async move {
                            let fields: HashMap<String, String> =
                                url::form_urlencoded::parse(body.as_bytes())
                                    .into_owned()
                                    .collect();
                            calls.lock().unwrap().push((method.clone(), fields));
                            match method.as_str() {
                                "files.getUploadURLExternal" => {
                                    let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                    let fid = format!("F_GIF_{n}");
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "upload_url": format!("http://{addr}/upload/v1/{fid}"),
                                            "file_id": fid
                                        })),
                                    )
                                }
                                _ => (StatusCode::OK, Json(json!({ "ok": true }))),
                            }
                        }
                    }
                }),
            );

        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        let prev_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
        let prev_s3_bucket = std::env::var("SYSTEM_KNOWLEDGE_S3_BUCKET").ok();
        let prev_s3_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").ok();
        let prev_s3_sec = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "test-gif-media-signing-secret-0123456789",
            );
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", format!("http://{addr}"));
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
        }

        let result = studio_db::test_util::isolated("slack_gif_preservation", |pool| {
            let calls = calls.clone();
            let bin_uploads = bin_uploads.clone();
            async move {
                let mut state = test_state(pool.clone()).await;
                let mut config = (*state.config).clone();
                config.harness_service_secret = Some("test-gif-media-signing-secret-0123456789".into());
                state.config = Arc::new(config);
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Edwin Chow')")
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
                let thread_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)",
                )
                .bind(thread_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;

                let list_conn = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','List Feed','h-gif',now() + interval '1 day')",
                )
                .bind(list_conn)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;

                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel,thread_list_connection) \
                     VALUES($1,$2,'slack','T1','UBOT','tok-ref',9,$3,'C_SYNC',$4)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .bind(list_conn)
                .execute(&pool)
                .await?;

                let storage = crate::knowledge_files::Storage::configured()?;
                let gif_id = Uuid::new_v4();
                let gif_obj = storage
                    .put(
                        &format!("media/{org}/{project}/{gif_id}"),
                        ANIMATED_GIF.to_vec(),
                    )
                    .await?;
                let gif_preview_obj = storage
                    .put(
                        &format!("media/{org}/{project}/{gif_id}/preview.jpg"),
                        STATIC_JPEG_PREVIEW.to_vec(),
                    )
                    .await?;
                sqlx::query(
                    "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,preview_object,state,ready_at) \
                     VALUES($1,$2,$3,$4,'image','image/gif',$5,$6,'Animated demo',$7,$8,'ready',now())",
                )
                .bind(gif_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .bind(ANIMATED_GIF.len() as i64)
                .bind(gif_obj.sha256())
                .bind(serde_json::to_value(&gif_obj)?)
                .bind(serde_json::to_value(&gif_preview_obj)?)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
                     VALUES($1,$2,'thread',$3,'upload',$4)",
                )
                .bind(Uuid::new_v4())
                .bind(gif_id)
                .bind(thread_id.to_string())
                .bind(owner)
                .execute(&pool)
                .await?;

                let install = Install {
                    id: install_id,
                    provider: Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-gif-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION_FILES_WRITE,
                    managed: true,
                };

                // 1. activity_images DB expansion returns /original/ URL (not /preview/) for image/gif.
                let (images, videos, other) = activity_images(
                    &state,
                    &install,
                    &json!({ "mediaIds": [gif_id.to_string()] }),
                )
                .await;
                assert!(videos.is_empty());
                assert!(other.is_empty());
                assert_eq!(images.len(), 1);
                assert_eq!(images[0].media_id, Some(gif_id));
                assert!(
                    images[0].url.contains("/original/"),
                    "GIF expansion must use /original/ URL, got: {}",
                    images[0].url
                );
                assert!(
                    !images[0].url.contains("/preview/"),
                    "GIF expansion must not use /preview/ URL, got: {}",
                    images[0].url
                );

                // 2. stream_slack_image returns MediaType::Gif and exact original animated GIF bytes.
                let item = crate::media::item(&state, gif_id).await?;
                let streamed = crate::media::stream_slack_image(&state, &item).await?;
                assert_eq!(streamed.media_type, crate::media::MediaType::Gif);
                assert_eq!(streamed.size, ANIMATED_GIF.len() as u64);
                let mut streamed_bytes = Vec::new();
                let mut s = streamed.stream;
                while let Some(chunk) = s.try_next().await? {
                    streamed_bytes.extend_from_slice(&chunk);
                }
                assert_eq!(
                    streamed_bytes, ANIMATED_GIF,
                    "stream_slack_image must stream exact animated GIF89a bytes, not JPEG preview"
                );

                // 3. Native Slack GIF upload path sends .gif filename, Content-Type: image/gif, and exact GIF bytes.
                let staged = stage_image_for_slack(&state, &install, &images[0]).await?;
                assert_eq!(staged.media_id, gif_id);
                {
                    let log = calls.lock().unwrap();
                    let get_url = log
                        .iter()
                        .find(|(m, _)| m == "files.getUploadURLExternal")
                        .expect("expected files.getUploadURLExternal call");
                    let filename = get_url
                        .1
                        .get("filename")
                        .map(String::as_str)
                        .unwrap_or("");
                    assert!(
                        filename.ends_with(".gif"),
                        "expected .gif filename, got: {filename}"
                    );
                }
                {
                    let uploads = bin_uploads.lock().unwrap();
                    assert_eq!(uploads.len(), 1);
                    assert_eq!(
                        uploads[0].1.as_deref(),
                        Some("image/gif"),
                        "expected Content-Type: image/gif"
                    );
                    assert_eq!(
                        uploads[0].2, ANIMATED_GIF,
                        "expected exact original animated GIF89a bytes in Slack upload"
                    );
                }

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
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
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

    #[test]
    fn event_media_ids_extracts_unique_accessible_ids() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let blocked = Uuid::new_v4();
        let data = json!({
            "media": [
                { "id": a.to_string(), "access": true },
                { "id": blocked.to_string(), "access": false }
            ],
            "mediaIds": [a.to_string(), b.to_string(), blocked.to_string()],
            "data": { "mediaIds": [b.to_string(), blocked.to_string()] },
            "body": format!("See [media:{c}] and [media:{a}] and [media:{blocked}]")
        });
        assert_eq!(event_media_ids(&data), vec![a, b, c]);
    }

    #[test]
    fn media_event_keys_are_distinct_per_channel_and_origin() {
        let m = Uuid::new_v4();
        assert_ne!(
            list_media_event_key("C_ONE", m),
            list_media_event_key("C_TWO", m)
        );
        assert_ne!(
            super::super::origin_mirror::origin_media_key("C1", "1700.1", m),
            super::super::origin_mirror::origin_media_key("C1", "1700.2", m)
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_slack_sync_deduplicates_media_and_comment_previews() -> anyhow::Result<()> {
        let _env_guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;

        use axum::{
            Json, Router,
            body::Bytes,
            extract::Path,
            http::StatusCode,
            routing::{post, put},
        };
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let ts_seq = Arc::new(AtomicUsize::new(1));
        let file_seq = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let app = Router::new()
            .route(
                "/test-bucket/{*key}",
                put({
                    let objects = objects.clone();
                    move |Path(key): Path<String>, body: Bytes| {
                        let objects = objects.clone();
                        async move {
                            objects.lock().unwrap().insert(key, body.to_vec());
                            (
                                StatusCode::OK,
                                [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                            )
                        }
                    }
                })
                .get({
                    let objects = objects.clone();
                    move |Path(key): Path<String>| {
                        let objects = objects.clone();
                        async move {
                            match objects.lock().unwrap().get(&key).cloned() {
                                Some(bytes) => Ok((
                                    StatusCode::OK,
                                    [("etag", "\"mock-etag\""), ("x-amz-version-id", "v1")],
                                    bytes,
                                )),
                                None => Err(StatusCode::NOT_FOUND),
                            }
                        }
                    }
                }),
            )
            .route(
                "/upload/v1/{file_id}",
                post(|Path(_file_id): Path<String>, _body: Bytes| async move { StatusCode::OK }),
            )
            .route(
                "/{method}",
                post({
                    let calls = calls.clone();
                    let ts_seq = ts_seq.clone();
                    let file_seq = file_seq.clone();
                    move |Path(method): Path<String>, body: String| {
                        let calls = calls.clone();
                        let ts_seq = ts_seq.clone();
                        let file_seq = file_seq.clone();
                        async move {
                            let payload: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
                                let map: serde_json::Map<String, Value> =
                                    url::form_urlencoded::parse(body.as_bytes())
                                        .map(|(k, v)| {
                                            (k.into_owned(), Value::String(v.into_owned()))
                                        })
                                        .collect();
                                Value::Object(map)
                            });
                            calls
                                .lock()
                                .unwrap()
                                .push((method.clone(), payload.clone()));
                            match method.as_str() {
                                "conversations.info" => {
                                    let ch = payload["channel"].as_str().unwrap_or("");
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "channel": {
                                                "id": ch,
                                                "name": "priv-sync",
                                                "is_private": true,
                                                "is_archived": false,
                                                "is_mpim": false,
                                                "is_member": true,
                                                "is_ext_shared": false
                                            }
                                        })),
                                    )
                                }
                                "conversations.members" => (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "members": ["UBOT", "U_OWNER"],
                                        "response_metadata": { "next_cursor": "" }
                                    })),
                                ),
                                "chat.postMessage" => {
                                    let n = ts_seq.fetch_add(1, Ordering::SeqCst);
                                    let ch = payload["channel"].as_str().unwrap_or("").to_owned();
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "channel": ch,
                                            "ts": format!("1700.{n}")
                                        })),
                                    )
                                }
                                "files.getUploadURLExternal" => {
                                    let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                    let fid = format!("F_DEDUP_{n}");
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "ok": true,
                                            "upload_url": format!("http://{addr}/upload/v1/{fid}"),
                                            "file_id": fid
                                        })),
                                    )
                                }
                                _ => (StatusCode::OK, Json(json!({ "ok": true }))),
                            }
                        }
                    }
                }),
            );

        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = fake_secret_cli();
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        let prev_gcloud = std::env::var("STUDIO_PROJECT_SECRETS_GCLOUD").ok();
        let prev_project = std::env::var("STUDIO_PROJECT_SECRETS_PROJECT").ok();
        let prev_s3_ep = std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT").ok();
        let prev_s3_bucket = std::env::var("SYSTEM_KNOWLEDGE_S3_BUCKET").ok();
        let prev_s3_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").ok();
        let prev_s3_sec = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").ok();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-gcp-project");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", format!("http://{addr}"));
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "test-bucket");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test-key");
            std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test-secret");
        }

        let result = studio_db::test_util::isolated("slack_sync_dedup_media", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Edwin Chow')")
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
                let thread_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)",
                )
                .bind(thread_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Dedup test','Dedup test','building')",
                )
                .bind(thread_id)
                .execute(&pool)
                .await?;

                let install_id = Uuid::new_v4();
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                     VALUES($1,$2,'slack','T1','UBOT',$3,9,$4,'C_SYNC')",
                )
                .bind(install_id)
                .bind(org)
                .bind(&token_ref)
                .bind(project)
                .execute(&pool)
                .await?;
                let owner_conn = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','Owner Slack','h1',now() + interval '1 day')",
                )
                .bind(owner_conn)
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
                .bind(owner_conn)
                .execute(&pool)
                .await?;

                let storage = crate::knowledge_files::Storage::configured()?;
                let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde".to_vec();

                let insert_html_with_poster = |caption: &str| {
                    let pool = pool.clone();
                    let storage = storage.clone();
                    let png_bytes = png_bytes.clone();
                    let caption = caption.to_owned();
                    async move {
                        let mid = Uuid::new_v4();
                        let html_obj = storage
                            .put(&format!("media/{org}/{project}/{mid}.html"), b"<!doctype html><p>ok</p>".to_vec())
                            .await?;
                        let preview_obj = storage
                            .put(&format!("media/{org}/{project}/{mid}.png"), png_bytes)
                            .await?;
                        let sha = html_obj.sha256().to_owned();
                        sqlx::query(
                            "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,preview_object,state,ready_at) \
                             VALUES($1,$2,$3,$4,'html','text/html',25,$5,$6,$7,$8,'ready',now())",
                        )
                        .bind(mid)
                        .bind(org)
                        .bind(project)
                        .bind(owner)
                        .bind(&sha)
                        .bind(&caption)
                        .bind(serde_json::to_value(&html_obj)?)
                        .bind(serde_json::to_value(&preview_obj)?)
                        .execute(&pool)
                        .await?;
                        sqlx::query(
                            "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
                             VALUES($1,$2,'thread',$3,'upload',$4)",
                        )
                        .bind(Uuid::new_v4())
                        .bind(mid)
                        .bind(thread_id.to_string())
                        .bind(owner)
                        .execute(&pool)
                        .await?;
                        Ok::<Uuid, anyhow::Error>(mid)
                    }
                };

                let insert_png = |caption: &str| {
                    let pool = pool.clone();
                    let storage = storage.clone();
                    let png_bytes = png_bytes.clone();
                    let caption = caption.to_owned();
                    async move {
                        let mid = Uuid::new_v4();
                        let obj = storage
                            .put(&format!("media/{org}/{project}/{mid}.png"), png_bytes.clone())
                            .await?;
                        let sha = obj.sha256().to_owned();
                        sqlx::query(
                            "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
                             VALUES($1,$2,$3,$4,'image','image/png',$5,$6,$7,$8,'ready',now())",
                        )
                        .bind(mid)
                        .bind(org)
                        .bind(project)
                        .bind(owner)
                        .bind(png_bytes.len() as i64)
                        .bind(&sha)
                        .bind(&caption)
                        .bind(serde_json::to_value(&obj)?)
                        .execute(&pool)
                        .await?;
                        sqlx::query(
                            "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
                             VALUES($1,$2,'thread',$3,'upload',$4)",
                        )
                        .bind(Uuid::new_v4())
                        .bind(mid)
                        .bind(thread_id.to_string())
                        .bind(owner)
                        .execute(&pool)
                        .await?;
                        Ok::<Uuid, anyhow::Error>(mid)
                    }
                };

                let install = Install {
                    id: install_id,
                    provider: Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    app_version: super::super::slack::MANIFEST_VERSION_FILES_WRITE,
                    managed: true,
                };
                let self_url = format!("https://studio.example/threads/{thread_id}");
                let card = channel_parent_card(
                    "Dedup test",
                    "building",
                    &self_url,
                    &ParentMeta::default(),
                );

                // Scenario 1 (63-second gap): HTML page with poster uploaded and mirrored first,
                // then a comment attaches the same page later -> preview uploaded ONCE, comment
                // posts text + compact link without a second preview upload or image block.
                let page_delayed = insert_html_with_poster("Observed verification table").await?;
                let media_ev_1 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": Uuid::new_v4().to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "media",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow added a page to the thread: “Observed verification table”",
                        "media": [{
                            "id": page_delayed.to_string(),
                            "kind": "html",
                            "mediaType": "text/html",
                            "caption": "Observed verification table",
                            "access": true,
                            "url": format!("https://studio.example/m/{page_delayed}/original"),
                            "previewUrl": format!("https://studio.example/m/{page_delayed}/preview")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &media_ev_1,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let uploads = log.iter().filter(|(m, _)| m == "files.completeUploadExternal").count();
                    assert_eq!(uploads, 1, "standalone HTML page upload should mirror preview once");
                }
                calls.lock().unwrap().clear();

                let comment_ev_1 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": Uuid::new_v4().to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "comment",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow commented on the thread with a page",
                        "body": "The pre-raise review came back clean and the change is raised.",
                        "data": { "mediaIds": [page_delayed.to_string()] },
                        "media": [{
                            "id": page_delayed.to_string(),
                            "kind": "html",
                            "mediaType": "text/html",
                            "caption": "Observed verification table",
                            "access": true,
                            "url": format!("https://studio.example/m/{page_delayed}/original"),
                            "previewUrl": format!("https://studio.example/m/{page_delayed}/preview")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &comment_ev_1,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let uploads = log.iter().filter(|(m, _)| m == "files.completeUploadExternal").count();
                    assert_eq!(uploads, 0, "delayed comment must NOT re-upload already-mirrored preview: {log:?}");
                    let posts: Vec<_> = log.iter().filter(|(m, _)| m == "chat.postMessage").collect();
                    assert_eq!(posts.len(), 1, "delayed comment should still post its text reply: {posts:?}");
                    let post_json = posts[0].1.to_string();
                    assert!(
                        !post_json.contains("\"type\":\"image\""),
                        "delayed comment must NOT include duplicate image block: {post_json}"
                    );
                    assert!(
                        post_json.contains("The pre-raise review came back clean"),
                        "delayed comment must preserve comment text: {post_json}"
                    );
                    assert!(
                        post_json.contains(&format!("/api/v1/media/{page_delayed}")),
                        "delayed comment should keep compact page link: {post_json}"
                    );
                }
                calls.lock().unwrap().clear();

                // Scenario 2 (same sweep): comment already exists in thread_activity referencing
                // the HTML page before the standalone `media` event is projected -> `media` is
                // suppressed (0 Slack posts), and `comment` posts ONCE with the preview image.
                let page_same_sweep = insert_html_with_poster("Same-sweep evidence").await?;
                let comment_entry_2 = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,body,data,operation_id) \
                     VALUES($1,$2,$3,$4,$5,'comment','Attached evidence for review.',$6,$7)",
                )
                .bind(comment_entry_2)
                .bind(org)
                .bind(project)
                .bind(thread_id)
                .bind(owner)
                .bind(json!({ "mediaIds": [page_same_sweep.to_string()] }))
                .bind(format!("comment:{comment_entry_2}"))
                .execute(&pool)
                .await?;

                let media_ev_2 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": Uuid::new_v4().to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "media",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow added a page to the thread: “Same-sweep evidence”",
                        "media": [{
                            "id": page_same_sweep.to_string(),
                            "kind": "html",
                            "mediaType": "text/html",
                            "caption": "Same-sweep evidence",
                            "access": true,
                            "url": format!("https://studio.example/m/{page_same_sweep}/original"),
                            "previewUrl": format!("https://studio.example/m/{page_same_sweep}/preview")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &media_ev_2,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let slack_writes = log
                        .iter()
                        .filter(|(m, _)| m == "chat.postMessage" || m == "files.completeUploadExternal")
                        .count();
                    assert_eq!(slack_writes, 0, "standalone media covered by pending comment must be suppressed: {log:?}");
                }
                calls.lock().unwrap().clear();

                let comment_ev_2 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": comment_entry_2.to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "comment",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow commented on the thread with a page",
                        "body": "Attached evidence for review.",
                        "data": { "mediaIds": [page_same_sweep.to_string()] },
                        "media": [{
                            "id": page_same_sweep.to_string(),
                            "kind": "html",
                            "mediaType": "text/html",
                            "caption": "Same-sweep evidence",
                            "access": true,
                            "url": format!("https://studio.example/m/{page_same_sweep}/original"),
                            "previewUrl": format!("https://studio.example/m/{page_same_sweep}/preview")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &comment_ev_2,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let uploads: Vec<_> = log
                        .iter()
                        .filter(|(m, _)| m == "files.completeUploadExternal")
                        .collect();
                    assert_eq!(uploads.len(), 1, "comment must post the preview image once: {log:?}");
                    let initial = uploads[0].1["initial_comment"].as_str().unwrap_or("");
                    assert!(
                        initial.contains("Attached evidence for review."),
                        "uploaded preview must carry the comment text: {initial}"
                    );
                }
                calls.lock().unwrap().clear();

                // Scenario 3: Standalone PNG upload with NO comment mirrors immediately (1 post),
                // and a subsequent empty-body comment referencing that same PNG is suppressed.
                let standalone_png = insert_png("Standalone screenshot").await?;
                let media_ev_3 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": Uuid::new_v4().to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "media",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow added an image to the thread: “Standalone screenshot”",
                        "media": [{
                            "id": standalone_png.to_string(),
                            "kind": "image",
                            "mediaType": "image/png",
                            "caption": "Standalone screenshot",
                            "access": true,
                            "url": format!("https://studio.example/m/{standalone_png}/original"),
                            "previewUrl": format!("https://studio.example/m/{standalone_png}/preview")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &media_ev_3,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let uploads = log.iter().filter(|(m, _)| m == "files.completeUploadExternal").count();
                    assert_eq!(uploads, 1, "standalone PNG upload with no comment must mirror immediately");
                }
                calls.lock().unwrap().clear();

                let empty_comment_ev_3 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": Uuid::new_v4().to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "comment",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow commented on the thread with an image",
                        "body": null,
                        "data": { "mediaIds": [standalone_png.to_string()] },
                        "media": [{
                            "id": standalone_png.to_string(),
                            "kind": "image",
                            "mediaType": "image/png",
                            "caption": "Standalone screenshot",
                            "access": true,
                            "url": format!("https://studio.example/m/{standalone_png}/original"),
                            "previewUrl": format!("https://studio.example/m/{standalone_png}/preview")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &empty_comment_ev_3,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let slack_writes = log
                        .iter()
                        .filter(|(m, _)| m == "chat.postMessage" || m == "files.completeUploadExternal")
                        .count();
                    assert_eq!(slack_writes, 0, "empty-body comment for already-mirrored PNG must be suppressed: {log:?}");
                }
                calls.lock().unwrap().clear();

                // Scenario 4: Posterless HTML page (link-only) -> `media` mirrors link once,
                // subsequent empty-body comment referencing it is suppressed via slack_thread_list_events.
                let link_only_page = Uuid::new_v4();
                let media_ev_4 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": Uuid::new_v4().to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "media",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow added a page to the thread: “Posterless report”",
                        "media": [{
                            "id": link_only_page.to_string(),
                            "kind": "html",
                            "mediaType": "text/html",
                            "caption": "Posterless report",
                            "access": true,
                            "url": format!("https://studio.example/m/{link_only_page}/original")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &media_ev_4,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let posts = log.iter().filter(|(m, _)| m == "chat.postMessage").count();
                    assert_eq!(posts, 1, "posterless HTML page must mirror once");
                }
                calls.lock().unwrap().clear();

                let empty_comment_ev_4 = json!({
                    "name": "thread.activity",
                    "data": {
                        "entryId": Uuid::new_v4().to_string(),
                        "threadId": thread_id.to_string(),
                        "change": "comment",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "line": "Edwin Chow commented on the thread with a page",
                        "body": "",
                        "data": { "mediaIds": [link_only_page.to_string()] },
                        "media": [{
                            "id": link_only_page.to_string(),
                            "kind": "html",
                            "mediaType": "text/html",
                            "caption": "Posterless report",
                            "access": true,
                            "url": format!("https://studio.example/m/{link_only_page}/original")
                        }]
                    }
                });
                show_in_list(
                    &state, &install, "C_SYNC", thread_id, Some(project), "Dedup test", "building",
                    &self_url, &card, &empty_comment_ev_4,
                )
                .await?;
                {
                    let log = calls.lock().unwrap();
                    let posts = log.iter().filter(|(m, _)| m == "chat.postMessage").count();
                    assert_eq!(posts, 0, "empty-body comment for already-mirrored posterless page must be suppressed: {log:?}");
                }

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
            match prev_gcloud {
                Some(v) => std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", v),
                None => std::env::remove_var("STUDIO_PROJECT_SECRETS_GCLOUD"),
            }
            match prev_project {
                Some(v) => std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", v),
                None => std::env::remove_var("STUDIO_PROJECT_SECRETS_PROJECT"),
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
    async fn human_web_comment_on_slack_dm_record_only_thread_mirrors_once() -> anyhow::Result<()> {
        use axum::{Json, extract::Path, http::StatusCode};
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };
        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let ts_seq = Arc::new(AtomicUsize::new(1));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = axum::Router::new().route(
            "/{method}",
            axum::routing::post({
                let calls = calls.clone();
                let ts_seq = ts_seq.clone();
                move |Path(method): Path<String>, body: String| {
                    let calls = calls.clone();
                    let ts_seq = ts_seq.clone();
                    async move {
                        let fields: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect();
                        if matches!(
                            method.as_str(),
                            "chat.postMessage" | "chat.update" | "reactions.add"
                        ) {
                            calls.lock().unwrap().push((method.clone(), fields.clone()));
                        }
                        match method.as_str() {
                            "conversations.info" => {
                                let ch = fields.get("channel").map(String::as_str).unwrap_or("");
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "channel": {
                                            "id": ch,
                                            "is_im": ch.starts_with('D'),
                                            "is_private": true,
                                            "is_archived": false,
                                            "is_mpim": false,
                                            "is_member": true,
                                            "is_ext_shared": false
                                        }
                                    })),
                                )
                            }
                            "chat.postMessage" => {
                                let n = ts_seq.fetch_add(1, Ordering::SeqCst);
                                let ch = fields.get("channel").cloned().unwrap_or_default();
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "channel": ch,
                                        "ts": format!("1900.{n}")
                                    })),
                                )
                            }
                            _ => (StatusCode::OK, Json(json!({ "ok": true }))),
                        }
                    }
                }
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = std::env::temp_dir()
            .join(format!("studio-slack-comment-mirror-{}", Uuid::new_v4()))
            .join("gcloud");
        std::fs::create_dir_all(cli.parent().unwrap())?;
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = secrets ] && [ \"$2\" = versions ] && [ \"$3\" = access ]; then printf 'xoxb-comment-mirror-test'; exit 0; fi\nexit 0\n",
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
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
        }

        let result = studio_db::test_util::isolated("slack_dm_record_only_comment_mirror", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                let project_id = Uuid::new_v4();
                let install_id = Uuid::new_v4();
                let conn_id = Uuid::new_v4();
                let link_id = Uuid::new_v4();

                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'owner@comment.test','Edwin Chow')")
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                    .bind(project_id)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                    .bind(project_id)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                     VALUES($1,$2,'slack','TCOMMENT','UBOT',$3,9,$4,'CSYNC')",
                )
                .bind(install_id)
                .bind(org)
                .bind(&token_ref)
                .bind(project_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','Slack',md5(random()::text),now()+interval '1 day')",
                )
                .bind(conn_id)
                .bind(org)
                .bind(project_id)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'UOWNER',$3,$4)",
                )
                .bind(link_id)
                .bind(install_id)
                .bind(owner)
                .bind(conn_id)
                .execute(&pool)
                .await?;

                let insert_thread = |pool: PgPool, title: &'static str, phase: &'static str| async move {
                    let tid = Uuid::new_v4();
                    sqlx::query(
                        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)",
                    )
                    .bind(tid)
                    .bind(org)
                    .bind(project_id)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,$2,$3)",
                    )
                    .bind(tid)
                    .bind(title)
                    .bind(phase)
                    .execute(&pool)
                    .await?;
                    Ok::<Uuid, anyhow::Error>(tid)
                };

                // 1. Create a first thread from Slack DM ("D_DM", "1700.0001"), then create a
                //    second record-only thread (startDelivery: false -> discovery phase) from the
                //    same Slack DM thread. remember_deliveries must upsert resource_id to the new
                //    thread rather than silently dropping it via ON CONFLICT DO NOTHING.
                let t_first = insert_thread(pool.clone(), "First DM ask", "delivery").await?;
                let t_record = insert_thread(pool.clone(), "Record-only DM thread", "discovery").await?;
                let install = crate::chat::install(&state, install_id)
                    .await?
                    .expect("install");
                let dm_ask = crate::chat::worker::Ask {
                    event_id: String::new(),
                    install: install_id,
                    conversation: "D_DM".into(),
                    thread: "1700.0001".into(),
                    state: "working",
                };
                crate::chat::worker::remember_deliveries(
                    &state,
                    &install,
                    &dm_ask,
                    link_id,
                    &json!({"startedThreads": [{"threadId": t_first}]}),
                )
                .await?;
                sqlx::query("UPDATE intelligence_channel_threads SET notice_card=$1 WHERE resource_id=$2")
                    .bind(json!({"ts":"1700.0042"})).bind(t_first).execute(&pool).await?;
                crate::chat::worker::remember_deliveries(
                    &state,
                    &install,
                    &dm_ask,
                    link_id,
                    &json!({"startedThreads": [{"threadId": t_record}]}),
                )
                .await?;
                let (mapped, card): (Uuid, Option<Value>) = sqlx::query_as(
                    "SELECT resource_id, notice_card FROM intelligence_channel_threads \
                     WHERE org_id=$1 AND connection_id=$2 AND provider_workspace='TCOMMENT' AND thread_key='D_DM:1700.0001'",
                )
                .bind(org)
                .bind(install_id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    mapped, t_record,
                    "creating a second thread from the same Slack thread must update resource_id"
                );
                assert!(card.is_none(), "a different delivery cannot edit the previous card");
                calls.lock().unwrap().clear();

                // 2. Project thread.updated so #thread-updates (CSYNC) has its root card, then
                //    project a Studio Web human text-only comment on the record-only thread.
                //    The comment must mirror ONCE to the originating Slack DM thread ("D_DM",
                //    "1700.0001") and must NOT post any duplicate comment preview in CSYNC.
                let updated_body = json!({
                    "name": "thread.updated",
                    "data": {
                        "threadId": t_record.to_string(),
                        "title": "Record-only DM thread",
                        "change": "started",
                        "state": "running"
                    }
                })
                .to_string();
                project(&state, &updated_body).await?;
                calls.lock().unwrap().clear();

                let comment_entry = Uuid::new_v4();
                let web_comment = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_record.to_string(),
                        "entryId": comment_entry.to_string(),
                        "change": "comment",
                        "body": "Ship this after the staging check passes.",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "data": { "mediaIds": [] }
                    }
                })
                .to_string();
                project(&state, &web_comment).await?;
                {
                    let log = calls.lock().unwrap();
                    let dm_posts: Vec<_> = log
                        .iter()
                        .filter(|(_, f)| f.get("channel").map(String::as_str) == Some("D_DM"))
                        .collect();
                    let sync_posts: Vec<_> = log
                        .iter()
                        .filter(|(_, f)| f.get("channel").map(String::as_str) == Some("CSYNC"))
                        .collect();
                    assert_eq!(dm_posts.len(), 1, "expected exactly 1 DM reply: {log:?}");
                    assert!(
                        sync_posts.is_empty(),
                        "must not post duplicate comment preview in #thread-updates: {sync_posts:?}"
                    );
                    assert_eq!(dm_posts[0].0, "chat.postMessage");
                    assert_eq!(dm_posts[0].1.get("thread_ts").map(String::as_str), Some("1700.0001"));
                    let text = dm_posts[0].1.get("text").map(String::as_str).unwrap_or_default();
                    assert!(
                        text.contains("Edwin Chow commented on the thread"),
                        "missing actor header: {text}"
                    );
                    assert!(
                        text.contains("Ship this after the staging check passes."),
                        "missing comment body: {text}"
                    );
                    // The link is in the formatted blocks; `text` is their plain fallback.
                    let blocks = dm_posts[0].1.get("blocks").map(String::as_str).unwrap_or_default();
                    assert!(
                        blocks.contains(&format!("<http://localhost/threads/{t_record}|Open in Hamster>")),
                        "missing Open in Hamster link: {blocks}"
                    );
                }

                // 3. Replaying the same entryId is idempotent (post-once).
                calls.lock().unwrap().clear();
                project(&state, &web_comment).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "replayed comment entry must not post twice"
                );

                // A comment that did not land reaches the original conversation once, even
                // when the member's comment already came from that Slack conversation.
                let receipt = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_record, "entryId": Uuid::new_v4(), "change": "comment",
                        "by": { "memberId": owner, "name": "Edwin Chow" },
                        "body": "The build did not confirm receipt of the comment from Edwin Chow.",
                        "data": { "agent": "delivery-sandbox", "deliveryReceipt": true,
                                  "replyTo": { "via": "slack", "entryId": Uuid::new_v4() } }
                    }
                }).to_string();
                project(&state, &receipt).await?;
                project(&state, &receipt).await?;
                {
                    let mut log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    let (method, fields) = &log[0];
                    assert_eq!(method, "chat.postMessage");
                    assert_eq!(fields["channel"], "D_DM");
                    assert_eq!(fields["thread_ts"], "1700.0001");
                    assert_eq!(fields["text"], "The build did not confirm receipt of the comment from Edwin Chow.");
                    log.clear();
                }

                // A build that takes a Slack reply puts :eyes: on that reply and posts nothing.
                let reply = Uuid::new_v4();
                sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,body,data,operation_id) VALUES($1,$2,$3,$4,$5,'comment','Use weekly totals.',$6,$7)")
                    .bind(reply).bind(org).bind(project_id).bind(t_record).bind(owner)
                    .bind(json!({"via": "slack", "chatProven": true, "mediaIds": [],
                                 "slackMessage": {"install": install_id, "channel": "CSYNC", "ts": "1700.0077"}}))
                    .bind(format!("slack-reply-{reply}"))
                    .execute(&pool).await?;
                crate::chat::comment_receipt::acknowledge(&state, Some(reply)).await;
                {
                    let mut log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1, "one reaction and no message: {log:?}");
                    let (method, fields) = &log[0];
                    assert_eq!(method, "reactions.add");
                    assert_eq!(fields["channel"], "CSYNC");
                    assert_eq!(fields["timestamp"], "1700.0077");
                    assert_eq!(fields["name"], "eyes");
                    log.clear();
                }

                // 4. Slack-originated comment (via="slack") never echoes back.
                let slack_echo = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_record.to_string(),
                        "entryId": Uuid::new_v4().to_string(),
                        "change": "comment",
                        "body": "Reply from Slack DM",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "data": { "via": "slack", "mediaIds": [] }
                    }
                })
                .to_string();
                project(&state, &slack_echo).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "via=slack comment must not echo back"
                );

                // 5. Delivery-sandbox progress comment never leaks to Slack.
                let agent_comment = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_record.to_string(),
                        "entryId": Uuid::new_v4().to_string(),
                        "change": "comment",
                        "body": "Running cargo test...",
                        "by": { "memberId": owner.to_string(), "name": "Edwin Chow" },
                        "data": { "agent": "delivery-sandbox", "mediaIds": [] }
                    }
                })
                .to_string();
                project(&state, &agent_comment).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "delivery-sandbox comment must not leak to Slack"
                );

                // 6. Unattributed system comment never leaks to Slack.
                let system_comment = json!({
                    "name": "thread.activity",
                    "data": {
                        "threadId": t_record.to_string(),
                        "entryId": Uuid::new_v4().to_string(),
                        "change": "comment",
                        "body": "Automated status check",
                        "by": null,
                        "data": { "mediaIds": [] }
                    }
                })
                .to_string();
                project(&state, &system_comment).await?;
                assert!(
                    calls.lock().unwrap().is_empty(),
                    "unattributed system comment must not leak to Slack"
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn ensure_sync_link_concurrent_with_project_posts_single_parent_and_guards_suppression()
    -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path as AxumPath, http::StatusCode, routing::post};
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        type CallLog = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let ts_seq = Arc::new(AtomicUsize::new(100));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = Router::new().route(
            "/{method}",
            post({
                let calls = calls.clone();
                let ts_seq = ts_seq.clone();
                move |AxumPath(method): AxumPath<String>, body: String| {
                    let calls = calls.clone();
                    let ts_seq = ts_seq.clone();
                    async move {
                        let fields: HashMap<String, String> =
                            if let Ok(json_val) = serde_json::from_str::<Value>(&body) {
                                json_val
                                    .as_object()
                                    .into_iter()
                                    .flatten()
                                    .map(|(k, v)| {
                                        (
                                            k.clone(),
                                            v.as_str()
                                                .map(str::to_owned)
                                                .unwrap_or_else(|| v.to_string()),
                                        )
                                    })
                                    .collect()
                            } else {
                                url::form_urlencoded::parse(body.as_bytes())
                                    .into_owned()
                                    .collect()
                            };
                        if method == "chat.postMessage" {
                            // Brief delay so concurrent `ensure_sync_link` and `project_with_cache`
                            // genuinely race if the per-(install, thread) lock is missing.
                            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        }
                        calls.lock().unwrap().push((method.clone(), fields.clone()));
                        match method.as_str() {
                            "conversations.info" => {
                                let ch = fields.get("channel").cloned().unwrap_or_default();
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "channel": {
                                            "id": ch,
                                            "is_im": ch.starts_with('D'),
                                            "is_private": true,
                                            "is_archived": false,
                                            "is_mpim": false,
                                            "is_member": true,
                                            "is_ext_shared": false
                                        }
                                    })),
                                )
                            }
                            "chat.postMessage" => {
                                let n = ts_seq.fetch_add(1, Ordering::SeqCst);
                                let ch = fields.get("channel").cloned().unwrap_or_default();
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "ok": true,
                                        "channel": ch,
                                        "ts": format!("1900.{n}")
                                    })),
                                )
                            }
                            _ => (StatusCode::OK, Json(json!({ "ok": true }))),
                        }
                    }
                }
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cli = std::env::temp_dir()
            .join(format!("studio-slack-sync-link-{}", Uuid::new_v4()))
            .join("gcloud");
        std::fs::create_dir_all(cli.parent().unwrap())?;
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = secrets ] && [ \"$2\" = versions ] && [ \"$3\" = access ]; then printf 'xoxb-sync-link-test'; exit 0; fi\nexit 0\n",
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
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
        }

        let result = studio_db::test_util::isolated("ensure_sync_link_concurrency_and_guards", |pool| {
            let calls = calls.clone();
            async move {
                let state = test_state(pool.clone()).await;
                let owner = Uuid::new_v4();
                let project_id = Uuid::new_v4();
                let install_id = Uuid::new_v4();
                let thread_id = Uuid::new_v4();
                let list_origin_thread = Uuid::new_v4();

                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'owner@synclink.test','Edwin Chow')")
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                    .bind(project_id)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                    .bind(project_id)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let token_ref = format!("system-project-{install_id}-{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                     VALUES($1,$2,'slack','TSYNC','UBOT',$3,9,$4,'CSYNC')",
                )
                .bind(install_id)
                .bind(org)
                .bind(&token_ref)
                .bind(project_id)
                .execute(&pool)
                .await?;
                for (tid, title) in [
                    (thread_id, "Share synced Slack thread link"),
                    (list_origin_thread, "Started directly in sync channel"),
                ] {
                    sqlx::query(
                        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)",
                    )
                    .bind(tid)
                    .bind(org)
                    .bind(project_id)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                    sqlx::query(
                        "INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,$2,'delivery')",
                    )
                    .bind(tid)
                    .bind(title)
                    .execute(&pool)
                    .await?;
                }
                // Record `list_origin_thread` as originating directly inside `CSYNC`.
                sqlx::query(
                    "INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread) \
                     VALUES($1,$2,'TSYNC','CSYNC:1700.1',$3,$4,ARRAY[$4],'CSYNC','1700.1')",
                )
                .bind(org)
                .bind(install_id)
                .bind(list_origin_thread)
                .bind(owner)
                .execute(&pool)
                .await?;

                let install = crate::chat::install(&state, install_id)
                    .await?
                    .expect("install");

                // 1. Concurrent `ensure_sync_link` + `project_with_cache` (then its retry, as the
                //    next sweep pass) posts exactly 1 parent card.
                let updated_body = json!({
                    "name": "thread.updated",
                    "data": {
                        "threadId": thread_id.to_string(),
                        "title": "Share synced Slack thread link",
                        "phase": "delivery",
                        "change": "started"
                    }
                })
                .to_string();
                let mut cache = SweepCache::default();
                let (sync_res, proj_res) = tokio::join!(
                    ensure_sync_link(&state, &install, thread_id, Some("C_KICKOFF"), false),
                    project_with_cache(&state, &updated_body, &mut cache),
                );
                let sync = sync_res?.expect("sync thread link");
                // The sweep does not wait for a card lock: when the sync link held it, the
                // event fails and the next pass delivers it, still without a second card.
                if let Err(error) = proj_res {
                    assert!(error.to_string().contains("Another Studio is writing"), "{error}");
                    project_with_cache(&state, &updated_body, &mut SweepCache::default()).await?;
                }
                assert_eq!(sync.channel_id, "CSYNC");
                assert_eq!(
                    sync.permalink,
                    format!("https://slack.com/archives/CSYNC/p{}", sync.parent_ts.replace('.', ""))
                );
                assert!(sync.studio_url.ends_with(&format!("/threads/{thread_id}")));
                let post_count = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(m, f)| {
                        m == "chat.postMessage"
                            && f.get("channel").map(String::as_str) == Some("CSYNC")
                            && f.get("thread_ts").is_none()
                    })
                    .count();
                assert_eq!(
                    post_count, 1,
                    "concurrent ensure_sync_link + project_with_cache must post exactly 1 parent card"
                );

                // 2. Subsequent call reuses existing parent with zero new posts.
                calls.lock().unwrap().clear();
                let again = ensure_sync_link(&state, &install, thread_id, Some("C_KICKOFF"), false)
                    .await?
                    .expect("cached sync link");
                assert_eq!(again, sync);
                assert!(calls.lock().unwrap().is_empty());

                // 3. Self-link suppression: source_channel == list_channel returns None.
                let same_channel = ensure_sync_link(&state, &install, thread_id, Some("CSYNC"), false).await?;
                assert!(same_channel.is_none());

                // 4. Self-link suppression: thread originating in list_channel returns None.
                let origin_same =
                    ensure_sync_link(&state, &install, list_origin_thread, Some("C_KICKOFF"), false)
                        .await?;
                assert!(origin_same.is_none());

                // 5. Slack Connect (source_external = true) suppression returns None and posts nothing.
                let external =
                    ensure_sync_link(&state, &install, thread_id, Some("C_EXTERNAL"), true).await?;
                assert!(external.is_none());
                assert!(calls.lock().unwrap().is_empty());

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

    /// Two Studio copies (two pools on one database, as replicas or a rolling deploy) that
    /// both see no card post exactly one. A copy whose post fails leaves no lock behind.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn two_studio_copies_post_one_parent_card_and_a_failed_post_leaves_no_lock()
    -> anyhow::Result<()> {
        use axum::{Router, extract::Path as AxumPath, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        let posts = Arc::new(AtomicUsize::new(0));
        let fail_next_post = Arc::new(AtomicBool::new(false));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = Router::new().route(
            "/{method}",
            post({
                let (posts, fail_next_post) = (posts.clone(), fail_next_post.clone());
                move |AxumPath(method): AxumPath<String>| {
                    let (posts, fail_next_post) = (posts.clone(), fail_next_post.clone());
                    async move {
                        axum::Json(match method.as_str() {
                            "conversations.info" => json!({"ok": true, "channel": {
                                "id": "CSYNC", "is_private": true, "is_archived": false,
                                "is_member": true, "is_ext_shared": false}}),
                            "chat.postMessage" => {
                                // Long enough that both copies are past their row read.
                                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                                if fail_next_post.swap(false, Ordering::SeqCst) {
                                    json!({"ok": false, "error": "restricted_action"})
                                } else {
                                    let n = posts.fetch_add(1, Ordering::SeqCst);
                                    json!({"ok": true, "channel": "CSYNC", "ts": format!("1900.{n}")})
                                }
                            }
                            _ => json!({"ok": true}),
                        })
                    }
                }
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let cli = std::env::temp_dir()
            .join(format!("studio-slack-two-copies-{}", Uuid::new_v4()))
            .join("gcloud");
        std::fs::create_dir_all(cli.parent().unwrap())?;
        std::fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = secrets ] && [ \"$2\" = versions ] && [ \"$3\" = access ]; then printf 'xoxb-two-copies-test'; exit 0; fi\nexit 0\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;
        }
        let prev: Vec<(&str, Option<String>)> = [
            "STUDIO_SLACK_API_URL",
            "STUDIO_PROJECT_SECRETS_GCLOUD",
            "STUDIO_PROJECT_SECRETS_PROJECT",
        ]
        .into_iter()
        .map(|name| (name, std::env::var(name).ok()))
        .collect();
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}"));
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
        }

        let result = studio_db::test_util::isolated("thread_list_two_copies", |pool| {
            let (posts, fail_next_post) = (posts.clone(), fail_next_post.clone());
            async move {
                let other_pool = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(4)
                    .connect_with(pool.connect_options().as_ref().clone())
                    .await?;
                let (copy_a, copy_b) = (test_state(pool.clone()).await, test_state(other_pool).await);
                let owner = Uuid::new_v4();
                let project = Uuid::new_v4();
                let install_id = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'owner@two-copies.test','Ada')")
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                let org = copy_a.authz.bootstrap_org(owner).await?;
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                    .bind(project)
                    .bind(org)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                    .bind(project)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                     VALUES($1,$2,'slack','TSYNC','UBOT',$3,9,$4,'CSYNC')",
                )
                .bind(install_id)
                .bind(org)
                .bind(format!("system-project-{install_id}-{}", Uuid::new_v4()))
                .bind(project)
                .execute(&pool)
                .await?;
                let mut threads = Vec::new();
                for title in ["Raced card", "Failed then posted", "Busy card", "Other card"] {
                    let thread = Uuid::new_v4();
                    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
                        .bind(thread)
                        .bind(org)
                        .bind(project)
                        .bind(owner)
                        .execute(&pool)
                        .await?;
                    sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,$2,'delivery')")
                        .bind(thread)
                        .bind(title)
                        .execute(&pool)
                        .await?;
                    threads.push(thread);
                }
                let install_a = crate::chat::install(&copy_a, install_id).await?.expect("install");
                let install_b = crate::chat::install(&copy_b, install_id).await?.expect("install");

                // 1. Both copies race on a thread with no card: one post, both get its link.
                let (a, b) = tokio::join!(
                    ensure_sync_link(&copy_a, &install_a, threads[0], Some("C_KICKOFF"), false),
                    ensure_sync_link(&copy_b, &install_b, threads[0], Some("C_KICKOFF"), false),
                );
                let (a, b) = (a?.expect("copy A link"), b?.expect("copy B link"));
                assert_eq!(posts.load(Ordering::SeqCst), 1, "two copies must post one card");
                assert_eq!(a, b);

                // 2. Copy A's post fails. Copy B then posts at once: no lock is left behind.
                fail_next_post.store(true, Ordering::SeqCst);
                assert!(
                    ensure_sync_link(&copy_a, &install_a, threads[1], Some("C_KICKOFF"), false)
                        .await
                        .is_err()
                );
                let later = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    ensure_sync_link(&copy_b, &install_b, threads[1], Some("C_KICKOFF"), false),
                )
                .await
                .expect("a failed post must not leave its lock held")?;
                assert!(later.is_some());
                assert_eq!(posts.load(Ordering::SeqCst), 2);
                // 3. The sweep does not wait on a card lock another Studio holds: that thread's
                //    events fail at once (the next pass retries them) and other threads post.
                let event = |thread: Uuid, title: &str| {
                    json!({"name": "thread.updated", "data": {
                        "threadId": thread.to_string(), "title": title,
                        "phase": "delivery", "change": "started"}})
                    .to_string()
                };
                let lock_key = |thread: Uuid| format!("studio.thread-list-parent:{install_id}:{thread}");
                let held = crate::db_lock::Exclusive::try_take(&pool, &lock_key(threads[2]))
                    .await?
                    .expect("no one holds the busy card's lock");
                let mut sweep = SweepCache::default();
                let started = std::time::Instant::now();
                assert!(project_with_cache(&copy_a, &event(threads[2], "Busy card"), &mut sweep).await.is_err());
                assert!(project_with_cache(&copy_a, &event(threads[2], "Busy card"), &mut sweep).await.is_err());
                project_with_cache(&copy_a, &event(threads[3], "Other card"), &mut sweep).await?;
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(5),
                    "a held card lock must not stall the sweep: {:?}",
                    started.elapsed()
                );
                assert_eq!(posts.load(Ordering::SeqCst), 3, "only the other thread posted");
                held.release().await?;

                // 4. An event that changes no card takes no lock: it succeeds while another
                //    Studio holds the thread's lock (the sweep would fail it at once otherwise).
                project_with_cache(&copy_a, &event(threads[3], "Other card"), &mut SweepCache::default()).await?;
                let held = crate::db_lock::Exclusive::try_take(&pool, &lock_key(threads[3]))
                    .await?
                    .expect("no one holds the other card's lock");
                project_with_cache(&copy_b, &event(threads[3], "Other card"), &mut SweepCache::default())
                    .await
                    .expect("an unchanged card must not wait for or take the card lock");
                assert_eq!(posts.load(Ordering::SeqCst), 3);
                held.release().await?;

                // No card lock outlives its write. A dropped lock's session ends a moment later.
                let keys: Vec<String> = threads
                    .iter()
                    .map(|thread| format!("studio.thread-list-parent:{install_id}:{thread}"))
                    .collect();
                let mut held = 1_i64;
                for _ in 0..40 {
                    held = sqlx::query_scalar(
                        "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND granted \
                           AND ((classid::bigint<<32)|objid::bigint) \
                               IN (SELECT hashtextextended(k,0) FROM unnest($1::text[]) k)",
                    )
                    .bind(&keys)
                    .fetch_one(&pool)
                    .await?;
                    if held == 0 {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                assert_eq!(held, 0);
                Ok(())
            }
        })
        .await;

        server.abort();
        unsafe {
            for (name, value) in prev {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        result
    }
}
