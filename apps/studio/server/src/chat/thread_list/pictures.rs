//! Pictures in the two-way sync channel go to Slack as files, so they never end. This module
//! says when a picture may not go that way, records every time one does not, and puts the
//! picture into messages that hold only a link to it: messages from before this rule, and
//! messages whose upload failed.
//!
//! Who may see them: everyone in the channel, now and later (decision
//! slack-inline-media-who-may-see). The channel already copies the words of every synced
//! thread to the same people, so no person is checked one by one.
use super::super::{Install, media::Image, slack};
use super::{AppError, AppResult, AppState, PgPool, Uuid};
use serde_json::{Value, json};
use sqlx::Row;
use std::time::Duration;

/// Why a picture for the sync channel is not uploaded to Slack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotUploaded {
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

/// Records pictures that did not go to Slack as files. An error, not a warning: only errors
/// reach the issues and alerts Hamster keeps about itself, so a rise shows the same day.
pub(super) fn record_not_uploaded(install: Uuid, reason: NotUploaded, pictures: usize) {
    tracing::error!(
        error = reason.key(),
        %install,
        pictures,
        "Slack sync pictures were not uploaded"
    );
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
    let Some(row) = sqlx::query(
        "SELECT media_only, message_text, actor_name, images FROM slack_thread_list_media \
         WHERE install_id=$1 AND channel_id=$2 AND message_ts=$3 AND slack_file_id IS NULL \
           AND images IS NOT NULL LIMIT 1",
    )
    .bind(install.id)
    .bind(&message.channel)
    .bind(&message.ts)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(false);
    };
    let before: Vec<Image> = serde_json::from_value(row.get("images")).unwrap_or_default();

    let origin = super::super::public_origin(state);
    let mut images = Vec::with_capacity(before.len());
    for image in &before {
        let Some(media) = image.media_id else {
            images.push(image.clone());
            continue;
        };
        // A picture removed in Hamster stays removed.
        if !super::is_media_active_on_thread(pool, message.thread, media).await? {
            continue;
        }
        let mut image = with_lasting_link(&origin, image);
        if image.slack_file.is_none() {
            match slack_file(state, &install, message, media, &image).await {
                Ok(file) => image.slack_file = Some(file),
                Err(error) => {
                    tracing::warn!(%error, %media, install = %install.id, "Slack picture upload failed in a repair");
                }
            }
        }
        images.push(image);
    }
    if !images.is_empty() && images != before {
        if !edit(&install, message, &images).await? {
            forget(pool, message).await?;
            return Ok(true);
        }
        super::record_mirrored_images(
            pool,
            install.id,
            message.thread,
            &message.channel,
            &message.ts,
            row.get("media_only"),
            row.get::<Option<&str>, _>("message_text"),
            row.get::<Option<&str>, _>("actor_name"),
            &images,
        )
        .await?;
        super::update_last_media_group_if_ts(
            pool,
            install.id,
            message.thread,
            &message.ts,
            &images,
        )
        .await?;
    }
    // Last, so a picture removed while this ran, here or on another Studio, comes out again.
    for media in before.iter().filter_map(|image| image.media_id) {
        if !super::is_media_active_on_thread(pool, message.thread, media).await? {
            super::cleanup_mirrored_media(state, message.thread, media).await;
        }
    }
    Ok(images.iter().all(|image| image.slack_file.is_some()))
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

/// Replaces the pictures of the message and keeps its other blocks as Slack has them.
/// `false` when the message is gone or can no longer change.
async fn edit(install: &Install, message: &Message, images: &[Image]) -> AppResult<bool> {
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
    let blocks = blocks_with(posted, text, images);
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

/// The message's own blocks without its pictures and their link lines, then `images`.
fn blocks_with(posted: &Value, text: &str, images: &[Image]) -> Vec<Value> {
    let link_line = |block: &Value| {
        let line = block["text"]["text"].as_str().unwrap_or_default();
        block["type"] == json!("section")
            && images.iter().any(|image| {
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

    /// The errors this thread logs while [`Recorded::start`]'s guard lives.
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
                    .with_max_level(tracing::Level::ERROR)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish(),
            )
        }

        pub(in super::super) fn count(&self, reason: &str) -> usize {
            String::from_utf8_lossy(&self.0.lock().unwrap())
                .lines()
                .filter(|line| {
                    line.contains("Slack sync pictures were not uploaded")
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
        let blocks = blocks_with(&posted, "See", std::slice::from_ref(&image));
        assert_eq!(blocks, vec![words, slack::image_block(&image)]);
        assert_eq!(blocks[1]["slack_file"]["id"], "F1");

        // A message Slack keeps as text alone keeps that text.
        let blocks = blocks_with(&json!({}), "Words", &[image]);
        assert_eq!(blocks[0]["text"]["text"], "Words");
        assert_eq!(blocks.len(), 2);
    }
}
