//! Pictures in the two-way sync channel go to Slack as files, so they never end. This module
//! says when a picture may not go that way, records every time one does not, and puts the
//! picture into messages that hold only a link to it: messages from before this rule, and
//! messages whose upload failed.
//!
//! Who may see them: everyone in the channel, now and later (decision
//! slack-inline-media-who-may-see). The channel already copies the words of every synced
//! thread to the same people, so no person is checked one by one.
use super::super::{Install, audience, media::Image, slack};
use super::{AppError, AppResult, AppState, PgPool, Uuid};
use serde_json::{Value, json};
use sqlx::Row;
use std::time::Duration;

/// Why a picture for the sync channel is not uploaded to Slack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::chat) enum NotUploaded {
    /// The Slack app has no permission to write files until an admin updates it.
    OldApp,
    /// The app's version says it can write files, but Slack says it cannot.
    MissingScope,
    Public,
    Shared,
    TooManyPeople,
    /// Slack did not say who the channel is open to.
    ChannelCheckFailed,
    UploadFailed,
}

impl NotUploaded {
    fn key(self) -> &'static str {
        match self {
            Self::OldApp => "old_app",
            Self::MissingScope => "missing_scope",
            Self::Public => "public",
            Self::Shared => "shared",
            Self::TooManyPeople => "too_many_people",
            Self::ChannelCheckFailed => "channel_check_failed",
            Self::UploadFailed => "upload_failed",
        }
    }

    /// Whether the picture still shows through a member link, which ends after 24 hours. Every
    /// other reason leaves the caption with a sign-in link that does not end.
    pub(super) fn shows_member_link(self) -> bool {
        matches!(self, Self::OldApp | Self::TooManyPeople)
    }
}

/// Records pictures that did not go to Slack as files. A fault is an error: only errors reach
/// the issues Hamster keeps about itself, so a rise shows the same day. An old app and a large
/// channel last until a person changes them, so they are warnings, which are counted only.
pub(super) fn record_not_uploaded(install: Uuid, reason: NotUploaded, pictures: usize) {
    let error = reason.key();
    if reason.shows_member_link() {
        tracing::warn!(error, %install, pictures, "Slack sync pictures were not uploaded");
    } else {
        tracing::error!(error, %install, pictures, "Slack sync pictures were not uploaded");
    }
}

/// Why pictures may not be uploaded to this sync channel, or `None` when they may.
pub(super) async fn not_uploaded(install: &Install, channel: &str) -> Option<NotUploaded> {
    if !slack::writes_files(install.app_version) {
        return Some(NotUploaded::OldApp);
    }
    match channel_blocks(&install.token, channel).await {
        Ok(blocked) => blocked,
        Err(error) => {
            tracing::warn!(%error, install = %install.id, "sync channel check failed");
            Some(NotUploaded::ChannelCheckFailed)
        }
    }
}

async fn channel_blocks(token: &str, channel: &str) -> AppResult<Option<NotUploaded>> {
    let info = slack::channel_info(token, channel).await?;
    if info.external {
        return Ok(Some(NotUploaded::Shared));
    }
    if !info.closed_audience {
        return Ok(Some(NotUploaded::Public));
    }
    // The size limit. Remove this check to lift it for the sync channel.
    if slack::private_members(token, channel, super::super::audience::MAX_MEMBERS)
        .await?
        .is_none()
    {
        return Ok(Some(NotUploaded::TooManyPeople));
    }
    Ok(None)
}

/// What [`not_uploaded`] says when `channel` is the private sync channel of `project`, and
/// `None` for every other conversation, which never gets an upload.
pub(in crate::chat) async fn in_sync_channel(
    pool: &PgPool,
    install: &Install,
    project: Option<Uuid>,
    channel: &str,
) -> AppResult<Option<Option<NotUploaded>>> {
    let Some(project) = project else {
        return Ok(None);
    };
    if !super::backfill::still_routed(pool, install.id, project, channel).await? {
        return Ok(None);
    }
    Ok(match not_uploaded(install, channel).await {
        Some(NotUploaded::Public | NotUploaded::Shared) => None,
        answer => Some(answer),
    })
}

/// Records why `images` are not uploaded, if they are not, and gives each the link it shows.
pub(in crate::chat) fn set_links(
    install: Uuid,
    origin: &str,
    images: &mut [Image],
    not_uploaded: Option<NotUploaded>,
) {
    if let Some(reason) = not_uploaded
        && !images.is_empty()
    {
        record_not_uploaded(install, reason, images.len());
    }
    for image in images {
        if not_uploaded.is_some_and(|reason| !reason.shows_member_link()) {
            *image = with_lasting_link(origin, image);
        } else {
            // Member links are minted on the instance origin. Slack fetches and shows the
            // public host.
            image.url = super::for_slack(origin, &image.url);
        }
    }
}

/// `image` with a link that opens after sign-in and does not end, in place of its member link.
/// [`slack::image_block`] shows it as a link line.
pub(super) fn with_lasting_link(origin: &str, image: &Image) -> Image {
    let mut image = image.clone();
    if let Some(id) = image.media_id {
        image.url = format!("{}/api/v1/media/{id}", origin.trim_end_matches('/'));
    }
    image
}

/// How often one Studio looks for messages to repair, and the most it repairs each time.
pub(crate) const REPAIR_EVERY: Duration = Duration::from_secs(300);
const REPAIR_BATCH: i64 = 20;
/// Slack allows about one post or edit per second per channel.
const SPACING: Duration = Duration::from_millis(1_100);
/// Slack refuses a block that names a file it is still processing, usually for a second or two.
const FILE_READY_TRIES: usize = 5;
const FILE_READY_WAIT: Duration = Duration::from_secs(2);
/// How often one repair starts again because the message's pictures changed while it ran.
const ROUNDS: usize = 5;

/// Moves records to the active install of the same workspace. An app update or a reconnect makes
/// a new install; what stays on the old one can be neither repaired nor removed from Slack.
pub(super) async fn adopt_records(pool: &PgPool) {
    if let Err(error) = move_records(pool).await {
        tracing::warn!(%error, "Slack picture records not moved to the new install");
    }
}

async fn move_records(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    // Several installs can hold the same record, and one copy too many stops the whole move. The
    // active install's copy stays, or else the newest. What counts as the same follows the two
    // unique indexes: records of different Slack files, or with and without one, all stay.
    sqlx::query(
        "WITH s AS ( \
           SELECT m.id, row_number() OVER ( \
             PARTITION BY fresh.id, m.resource_id, m.media_id, m.slack_file_id, \
               CASE WHEN m.slack_file_id IS NULL THEN m.channel_id END, \
               CASE WHEN m.slack_file_id IS NULL THEN m.message_ts END \
             ORDER BY m.install_id=fresh.id DESC, m.updated_at DESC) n \
           FROM slack_thread_list_media m \
           JOIN chat_installs i ON i.id=m.install_id \
           JOIN chat_installs fresh ON fresh.org_id=i.org_id AND fresh.provider=i.provider \
            AND fresh.workspace_id=i.workspace_id AND fresh.revoked_at IS NULL) \
         DELETE FROM slack_thread_list_media m USING s WHERE m.id=s.id AND s.n>1",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE slack_thread_list_media m SET install_id=fresh.id \
         FROM chat_installs old JOIN chat_installs fresh \
           ON fresh.org_id=old.org_id AND fresh.provider=old.provider \
          AND fresh.workspace_id=old.workspace_id AND fresh.revoked_at IS NULL \
         WHERE old.id=m.install_id AND old.revoked_at IS NOT NULL",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// One message that shows a picture without a Slack file.
struct Message {
    install: Uuid,
    thread: Uuid,
    channel: String,
    ts: String,
}

/// Newest first. A message that fails waits longer each time, at most a day.
async fn messages_to_repair(pool: &PgPool) -> AppResult<Vec<Message>> {
    let rows = sqlx::query(
        "SELECT install_id, resource_id, channel_id, message_ts FROM slack_thread_list_media \
         WHERE message_ts IS NOT NULL AND slack_file_id IS NULL \
           AND jsonb_path_exists(images, '$[*] ? (exists(@.media_id) && !exists(@.slack_file))') \
         GROUP BY install_id, resource_id, channel_id, message_ts \
         HAVING now() - max(updated_at) >= least(greatest( \
             max(updated_at) - min(created_at), interval '5 minutes'), interval '1 day') \
         ORDER BY max(created_at) DESC LIMIT $1",
    )
    .bind(REPAIR_BATCH)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Message {
            install: row.get("install_id"),
            thread: row.get("resource_id"),
            channel: row.get("channel_id"),
            ts: row.get("message_ts"),
        })
        .collect())
}

/// Puts the picture back into messages that hold only a link to it. Returns how many it
/// repaired. One Studio at a time; a second one does nothing this time.
pub(crate) async fn repair(state: &AppState) -> AppResult<usize> {
    let Some(lock) =
        crate::db_lock::Exclusive::try_take(&state.pool, "studio.slack-picture-repair").await?
    else {
        return Ok(0);
    };
    adopt_records(&state.pool).await;
    let mut repaired = 0;
    for (index, message) in messages_to_repair(&state.pool)
        .await?
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            tokio::time::sleep(SPACING).await;
        }
        let done = match repair_message(state, &message).await {
            Ok(done) => done,
            Err(error) => {
                tracing::warn!(%error, install = %message.install, thread = %message.thread, "Slack picture not put back; will try again");
                false
            }
        };
        if done {
            repaired += 1;
        } else {
            wait_longer(&state.pool, &message).await?;
        }
    }
    lock.release().await?;
    if repaired > 0 {
        tracing::info!(repaired, "Slack pictures put back");
    }
    Ok(repaired)
}

async fn wait_longer(pool: &PgPool, message: &Message) -> AppResult<()> {
    sqlx::query(
        "UPDATE slack_thread_list_media SET updated_at=now() \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL",
    )
    .bind(message.install)
    .bind(&message.channel)
    .bind(&message.ts)
    .execute(pool)
    .await?;
    Ok(())
}

/// The message no longer exists or can no longer change: there is nothing left to repair.
async fn forget(pool: &PgPool, message: &Message) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM slack_thread_list_media \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL",
    )
    .bind(message.install)
    .bind(&message.channel)
    .bind(&message.ts)
    .execute(pool)
    .await?;
    Ok(())
}

/// Whether every picture in the message is a Slack file now.
async fn repair_message(state: &AppState, message: &Message) -> AppResult<bool> {
    let pool = &state.pool;
    let Some(install) = super::super::install(state, message.install).await? else {
        return Ok(false);
    };
    let project: Option<Uuid> = sqlx::query_scalar(
        "SELECT r.project_id FROM resources r JOIN chat_installs i ON i.org_id=r.org_id \
         WHERE r.id=$1 AND i.id=$2 AND r.project_id IS NOT NULL",
    )
    .bind(message.thread)
    .bind(install.id)
    .fetch_optional(pool)
    .await?;
    let Some(project) = project else {
        return Ok(false);
    };
    if !super::backfill::still_routed(pool, install.id, project, &message.channel).await?
        || not_uploaded(&install, &message.channel).await.is_some()
    {
        return Ok(false);
    }

    let origin = super::super::public_origin(state);
    // Every picture any round read, so a later round also takes out what an earlier one put in.
    let mut seen: Vec<Image> = Vec::new();
    let mut complete = None;
    for round in 0..ROUNDS {
        let stored = stored_images(&mut *pool.acquire().await?, &install, message).await?;
        let Some(stored) = stored else {
            // Every picture was removed while this ran, and the last edit may have put one back.
            if round > 0 {
                edit(&install, message, &seen, &[]).await?;
            }
            complete = Some(round > 0);
            break;
        };
        let before: Vec<Image> = serde_json::from_value(stored.clone()).unwrap_or_default();
        let mut images = Vec::with_capacity(before.len());
        for image in &before {
            let Some(media) = image.media_id else {
                images.push(image.clone());
                continue;
            };
            let mut image = with_lasting_link(&origin, image);
            if !seen.iter().any(|known| known.media_id == Some(media)) {
                seen.push(image.clone());
            }
            // A picture removed in Hamster stays removed.
            if !super::is_media_active_on_thread(pool, message.thread, media).await? {
                continue;
            }
            if image.slack_file.is_none() && may_show(state, &install, message, media).await? {
                match slack_file(state, &install, message, media, &image).await {
                    Ok(file) => image.slack_file = Some(file),
                    Err(error) => {
                        tracing::warn!(%error, %media, install = %install.id, "Slack picture upload failed in a repair");
                    }
                }
            }
            images.push(image);
        }
        complete = Some(images.iter().all(|image| image.slack_file.is_some()));
        // A later round edits even when nothing else changed: the message still shows the list
        // of the round before.
        if images.is_empty() || (round == 0 && images == before) {
            break;
        }
        if !edit(&install, message, &seen, &images).await? {
            forget(pool, message).await?;
            return Ok(true);
        }
        if save(pool, &install, message, &stored, &images).await? {
            break;
        }
        complete = None;
    }
    // Last, so a picture removed while this ran, here or on another Studio, comes out again.
    for media in seen.iter().filter_map(|image| image.media_id) {
        if !super::is_media_active_on_thread(pool, message.thread, media).await? {
            super::cleanup_mirrored_media(state, message.thread, media).await;
        }
    }
    complete.ok_or_else(|| AppError::Unavailable("The message's pictures kept changing.".into()))
}

/// The pictures the message shows: the latest list any of its records holds.
async fn stored_images(
    conn: &mut sqlx::PgConnection,
    install: &Install,
    message: &Message,
) -> AppResult<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT images FROM slack_thread_list_media \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL \
           AND images IS NOT NULL \
         ORDER BY updated_at DESC, jsonb_array_length(images) DESC LIMIT 1",
    )
    .bind(install.id)
    .bind(&message.channel)
    .bind(&message.ts)
    .fetch_optional(conn)
    .await?)
}

/// Saves the repaired list, unless the stored one is no longer `read`: a picture can join or
/// leave the message while its files upload, and the list read before would lose that.
async fn save(
    pool: &PgPool,
    install: &Install,
    message: &Message,
    read: &Value,
    images: &[Image],
) -> AppResult<bool> {
    let images = json!(images);
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT 1 FROM slack_thread_list_media \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL \
         ORDER BY id FOR UPDATE",
    )
    .bind(install.id)
    .bind(&message.channel)
    .bind(&message.ts)
    .execute(&mut *tx)
    .await?;
    if stored_images(&mut tx, install, message).await?.as_ref() != Some(read) {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE slack_thread_list_media SET images=$4, updated_at=now() \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL \
           AND images IS NOT NULL",
    )
    .bind(install.id)
    .bind(&message.channel)
    .bind(&message.ts)
    .bind(&images)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE slack_thread_list_rows SET last_media_images=$5, updated_at=now() \
         WHERE install_id=$1 AND resource_id=$2 AND last_media_ts=$3 AND last_media_images=$4",
    )
    .bind(install.id)
    .bind(message.thread)
    .bind(&message.ts)
    .bind(read)
    .bind(&images)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Whether the channel may still get `media`: every entry that shows it passes the check a new
/// post passes. A document can be restricted after its picture was posted.
async fn may_show(
    state: &AppState,
    install: &Install,
    message: &Message,
    media: Uuid,
) -> AppResult<bool> {
    let entries: Vec<(Option<String>, Option<String>, Value)> = sqlx::query_as(
        "SELECT subject_kind, subject_id, data FROM thread_activity \
         WHERE thread_id=$1 AND (data->'mediaIds' ? $2 OR strpos(body, $2) > 0)",
    )
    .bind(message.thread)
    .bind(media.to_string())
    .fetch_all(&state.pool)
    .await?;
    for (kind, id, data) in entries {
        let entry = json!({"about": {"kind": kind, "id": id}, "data": data});
        if !audience::may_copy_entry(state, install, &message.channel, message.thread, &entry).await
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The Slack file of `media` for this channel: the one already there, or a new upload. A new
/// one is recorded before any message shows it, so removing the picture deletes the file.
async fn slack_file(
    state: &AppState,
    install: &Install,
    message: &Message,
    media: Uuid,
    image: &Image,
) -> AppResult<String> {
    let known: Option<String> = sqlx::query_scalar(
        "SELECT slack_file_id FROM slack_thread_list_media \
         WHERE install_id=$1 AND resource_id=$2 AND media_id=$3 AND channel_id=$4 \
           AND slack_file_id IS NOT NULL ORDER BY created_at DESC LIMIT 1",
    )
    .bind(install.id)
    .bind(message.thread)
    .bind(media)
    .bind(&message.channel)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(file) = known {
        return Ok(file);
    }
    let staged = super::stage_image_for_slack(state, install, image).await?;
    // No channel: the file posts no message of its own. The edited message shows it.
    if let Err(error) = slack::api::complete_external_uploads(
        &install.token,
        "",
        "",
        &[slack::api::CompletedExternalFile {
            id: staged.file_id.clone(),
            title: staged.title.clone(),
        }],
        "",
    )
    .await
    {
        super::cleanup_staged_files(&install.token, &[staged]).await;
        return Err(error);
    }
    super::persist_or_cleanup_uploaded_file(
        state,
        install,
        message.thread,
        media,
        &message.channel,
        &staged.file_id,
    )
    .await?;
    Ok(staged.file_id)
}

/// Replaces the pictures of the message, `seen` ones and their link lines included, and keeps
/// its other blocks as Slack has them. `false` when the message is gone or can no longer change.
async fn edit(
    install: &Install,
    message: &Message,
    seen: &[Image],
    images: &[Image],
) -> AppResult<bool> {
    let posted =
        match slack::api::thread_replies(&install.token, &message.channel, &message.ts, 1).await {
            Ok(posted) => posted,
            Err(error) if error.to_string().contains("(thread_not_found)") => return Ok(false),
            Err(error) => return Err(error),
        };
    let posted = posted
        .iter()
        .find(|posted| posted["ts"] == message.ts.as_str())
        .ok_or_else(|| AppError::Unavailable("Slack did not return the message.".into()))?;
    let text = posted["text"].as_str().unwrap_or_default();
    let blocks = blocks_with(posted, text, seen, images);
    for attempt in 1.. {
        match slack::api::edit_blocks(
            &install.token,
            &message.channel,
            &message.ts,
            text,
            blocks.clone(),
        )
        .await
        {
            slack::api::Edit::Done => return Ok(true),
            slack::api::Edit::Never(code)
                if matches!(
                    code.as_str(),
                    "message_not_found" | "cant_update_message" | "edit_window_closed"
                ) =>
            {
                return Ok(false);
            }
            slack::api::Edit::Never(code)
                if code.starts_with("invalid_") && attempt < FILE_READY_TRIES =>
            {
                tokio::time::sleep(FILE_READY_WAIT).await;
            }
            slack::api::Edit::Never(code) => {
                return Err(AppError::Unavailable(format!(
                    "Slack refused the edit ({code})."
                )));
            }
            slack::api::Edit::Later => {
                return Err(AppError::Unavailable("Slack did not take the edit.".into()));
            }
        }
    }
    unreachable!("the last attempt returns")
}

/// The message's own blocks without its pictures and the link lines of `seen`, then `images`.
fn blocks_with(posted: &Value, text: &str, seen: &[Image], images: &[Image]) -> Vec<Value> {
    let link_line = |block: &Value| {
        let line = block["text"]["text"].as_str().unwrap_or_default();
        block["type"] == json!("section")
            && seen.iter().any(|image| {
                line.strip_prefix('<')
                    .and_then(|line| line.strip_prefix(image.url.as_str()))
                    .is_some_and(|rest| {
                        rest.starts_with('|') && rest.find('>') == Some(rest.len() - 1)
                    })
            })
    };
    let mut blocks: Vec<Value> = posted["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] != json!("image") && !link_line(block))
        .cloned()
        .collect();
    if blocks.is_empty() {
        blocks = slack::transcript_text_only_blocks(text);
    }
    blocks.extend(images.iter().map(slack::image_block));
    blocks
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    /// The errors and warnings this thread logs while [`Recorded::start`]'s guard lives.
    #[derive(Clone, Default)]
    pub(in super::super) struct Recorded(Arc<Mutex<Vec<u8>>>);

    impl Write for Recorded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Recorded {
        pub(in super::super) fn start(&self) -> tracing::subscriber::DefaultGuard {
            let writer = self.clone();
            tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::WARN)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish(),
            )
        }

        pub(in super::super) fn count(&self, level: &str, reason: &str) -> usize {
            String::from_utf8_lossy(&self.0.lock().unwrap())
                .lines()
                .filter(|line| {
                    line.contains(level)
                        && line.contains("Slack sync pictures were not uploaded")
                        && line.contains(&format!("error=\"{reason}\""))
                })
                .count()
        }
    }

    #[test]
    fn a_repaired_message_keeps_its_words_and_loses_dead_pictures_and_their_links() {
        let image = Image {
            media_id: Some(Uuid::nil()),
            url: "https://h.example/api/v1/media/1".into(),
            caption: "A > B".into(),
            slack_file: Some("F1".into()),
        };
        let mut link = image.clone();
        link.slack_file = None;
        let words = json!({"type":"section","text":{"type":"mrkdwn","text":"See <https://h.example/api/v1/media/1|this> now"}});
        let posted = json!({"blocks":[
            words,
            {"type":"image","image_url":"https://h.example/m/1/preview/9/sig","alt_text":"A"},
            slack::image_block(&link),
        ]});
        let blocks = blocks_with(
            &posted,
            "See",
            std::slice::from_ref(&link),
            std::slice::from_ref(&image),
        );
        assert_eq!(blocks, vec![words, slack::image_block(&image)]);
        assert_eq!(blocks[1]["slack_file"]["id"], "F1");

        // A message Slack keeps as text alone keeps that text.
        let blocks = blocks_with(&json!({}), "Words", &[], &[image]);
        assert_eq!(blocks[0]["text"]["text"], "Words");
        assert_eq!(blocks.len(), 2);
    }
}
