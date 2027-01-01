//! Review-worthy thread activity in the Slack conversation a thread started from (decision
//! "A thread started from a Slack conversation posts its review-worthy progress back there").
//!
//! A thread has a Slack origin when it was started from the brainstorm card or by asking the
//! app in a Slack thread: both record `intelligence_channel_threads.origin_*`. The live status
//! card there ([`super::notice`]) already carries questions and results. This adds what people
//! review: images, human comments, answers to Slack replies, a change raised and a decision proposal.
//! Ordinary agent/system progress comments and other timeline lines stay off Slack.
//!
//! Proposal summaries recheck the audience on every edit (see [`proposal`]). Other posts
//! show their content (titles, images, the change) to everyone in the
//! origin conversation, unlinked and outside members included (Max's decision of 6 Dec 2026):
//! the person who started the thread there chose that audience. The inline-media check
//! ([`super::audience`]) still governs every other conversation. Each entry posts once per origin (`slack_thread_list_events`, keyed
//! [`origin_key`]), and an entry that came from Slack never posts back. A Closed thread gets
//! nothing. Slack Connect is excluded from proposal summaries.
//!
//! When the conversation is also the private sync channel, its pictures upload under that
//! channel's rule, with the same records ([`super::thread_list::pictures`]).
mod proposal;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::media::Image;
use super::thread_list::{self as list, pictures};
use crate::AppState;
use crate::error::AppResult;

/// What one activity entry is, for the origin conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Item {
    /// Images, videos or pages added to the thread, alone or on a comment.
    Media,
    /// A human text-only comment posted on the thread (not from Slack, agent, or system).
    Comment,
    /// A delivery result the coding session explicitly chose to share.
    Milestone,
    /// A change raised on the thread.
    Change,
    /// A decision proposal published on the thread.
    Proposal,
    /// An answer to a Slack reply (`replyTo`): it goes back to the Slack thread the reply came
    /// from (decision "A member's own comments reach the agent working that thread", rule 5).
    Answer,
    /// A notice that a comment did not reach the running build. One the build took gets an
    /// :eyes: reaction on the Slack reply instead (`super::comment_receipt`).
    DeliveryReceipt,
}

/// The post-once key of an entry in an origin conversation. Distinct from the sync channel's own
/// key for the same entry, so each place posts it once.
pub(crate) fn origin_key(entry: &str) -> String {
    format!("origin:{entry}").chars().take(256).collect()
}

/// Post-once key recording that `media_id` was already mirrored into `(channel, thread_ts)`.
pub(crate) fn origin_media_key(channel: &str, thread_ts: &str, media_id: Uuid) -> String {
    format!("origin_media:{channel}:{thread_ts}:{media_id}")
        .chars()
        .take(256)
        .collect()
}

async fn already_mirrored_origin_media(
    pool: &sqlx::PgPool,
    install: Uuid,
    thread: Uuid,
    origin: &Origin,
    media_ids: &[Uuid],
) -> AppResult<std::collections::HashSet<Uuid>> {
    if media_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let key_pairs: Vec<(String, Uuid)> = media_ids
        .iter()
        .copied()
        .map(|id| (origin_media_key(&origin.channel, &origin.thread, id), id))
        .collect();
    let keys: Vec<String> = key_pairs.iter().map(|(k, _)| k.clone()).collect();
    let existing: Vec<String> = sqlx::query_scalar(
        "SELECT event_key FROM slack_thread_list_events \
         WHERE install_id=$1 AND resource_id=$2 AND event_key=ANY($3)",
    )
    .bind(install)
    .bind(thread)
    .bind(&keys)
    .fetch_all(pool)
    .await?;
    let mut mirrored = std::collections::HashSet::new();
    for key in existing {
        if let Some((_, id)) = key_pairs.iter().find(|(k, _)| k == &key) {
            mirrored.insert(*id);
        }
    }
    Ok(mirrored)
}

/// Whether an entry came from a Slack reply: such an entry is already in Slack.
pub(crate) fn from_slack(data: &Value) -> bool {
    data["data"]["via"] == "slack"
}

/// The line over an answer: a person's own answer, or the agent's that answered for them.
pub(crate) fn answer_header(data: &Value) -> String {
    let name = actor_name(data);
    if data["data"]["via"].is_string() {
        format!("{name} answered on the thread")
    } else {
        let owner = if name.ends_with('s') { "'" } else { "'s" };
        format!("{name}{owner} agent answered on the thread")
    }
}

fn has_media(data: &Value) -> bool {
    let listed = |value: &Value| value.as_array().is_some_and(|items| !items.is_empty());
    listed(&data["media"])
        || listed(&data["mediaIds"])
        || listed(&data["data"]["mediaIds"])
        || !list::event_media_ids(data).is_empty()
}

fn from_agent_or_system(data: &Value) -> bool {
    data["data"]["agent"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
        || data["by"].is_null()
        || data["by"]["memberId"].is_null()
}

fn has_body(data: &Value) -> bool {
    data["body"].as_str().is_some_and(|b| !b.trim().is_empty())
}

/// The item an activity event's payload is, or `None` when it does not post to the origin.
pub(crate) fn item(data: &Value) -> Option<Item> {
    if from_slack(data) {
        return None;
    }
    match data["change"].as_str()? {
        "comment" if data["data"]["deliveryReceipt"] == true => Some(Item::DeliveryReceipt),
        "comment" | "media" if has_media(data) => Some(Item::Media),
        "comment" if has_body(data) && data["data"]["replyTo"]["via"] == "slack" => {
            Some(Item::Answer)
        }
        // A local agent answers as its member. Only an answer to Slack goes back there.
        "comment" if data["data"]["replyTo"].is_object() && !data["data"]["via"].is_string() => {
            None
        }
        "comment"
            if has_body(data)
                && data["by"]["memberId"].is_string()
                && data["data"]["agent"] == crate::team_work::SANDBOX_AGENT
                && data["data"]["milestone"] == true =>
        {
            Some(Item::Milestone)
        }
        "comment" if has_body(data) && !from_agent_or_system(data) => Some(Item::Comment),
        "change" => Some(Item::Change),
        "proposal" => Some(Item::Proposal),
        "revision" | "decision" if data["about"]["kind"] == "document" => {
            (data["data"]["amended"] != true).then_some(Item::Proposal)
        }
        _ => None,
    }
}

/// One Slack thread a thread started from.
struct Origin {
    install: Uuid,
    channel: String,
    thread: String,
}

async fn origins(pool: &sqlx::PgPool, thread: Uuid) -> AppResult<Vec<Origin>> {
    let rows = sqlx::query(
        "SELECT connection_id, origin_channel, origin_thread FROM intelligence_channel_threads \
         WHERE resource_id=$1 AND origin_channel IS NOT NULL AND origin_thread IS NOT NULL",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Origin {
            install: row.get("connection_id"),
            channel: row.get("origin_channel"),
            thread: row.get("origin_thread"),
        })
        .collect())
}

/// Posts one `thread.activity` event into each Slack conversation its thread started from.
/// A Slack failure that a retry cannot fix is logged and skipped; any other returns `Err` so the
/// sweep retries the event, and the post-once key keeps the retry from posting twice.
/// `uploads_failing` holds the installs whose pictures go out as links for the rest of the sweep.
pub(crate) async fn project(
    state: &AppState,
    event: &Value,
    uploads_failing: &mut std::collections::HashSet<Uuid>,
) -> AppResult<()> {
    if event["name"] != "thread.activity" {
        return Ok(());
    }
    let data = &event["data"];
    let Some(item) = item(data) else {
        return Ok(());
    };
    let (Some(thread), Some(entry)) = (
        data["threadId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok()),
        data["entryId"].as_str().filter(|id| !id.is_empty()),
    ) else {
        return Ok(());
    };
    let origins = origins(&state.pool, thread).await?;
    if origins.is_empty() {
        return Ok(());
    }
    let Some(owner) = sqlx::query(
        "SELECT r.org_id, r.project_id, \
                EXISTS(SELECT 1 FROM thread_closures k WHERE k.thread_id=r.id AND k.state='closed') \
                  OR COALESCE(t.phase='closed', false) AS closed \
         FROM resources r LEFT JOIN workspace_threads t ON t.id=r.id WHERE r.id=$1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(());
    };
    // A Closed thread posts nothing more to Slack.
    if owner.get::<bool, _>("closed") {
        return Ok(());
    }
    let project: Option<Uuid> = owner.get("project_id");
    // A comment on a reference document stays an ordinary comment. Only public
    // discussion attached to this proposal joins the editable reply.
    let item = if item == Item::Comment
        && data["about"]["kind"] == "document"
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM thread_activity
             WHERE thread_id=$1 AND subject_kind='document'
               AND ((kind='proposal' AND subject_id=$2)
                 OR (kind='revision' AND data->>'documentId'=$2 AND data->>'amended' IS DISTINCT FROM 'true')))",
        )
        .bind(thread)
        .bind(data["about"]["id"].as_str())
        .fetch_one(&state.pool)
        .await?
    {
        Item::Proposal
    } else {
        item
    };
    let key = origin_key(entry);
    let event_media = if item == Item::Media {
        list::event_media_ids(data)
    } else {
        Vec::new()
    };
    for origin in origins {
        let Some(install) = super::install(state, origin.install).await? else {
            continue;
        };
        // An admin can switch the loop off per install (`origin_switch`).
        if !super::origin_switch::enabled(&state.pool, install.id).await? {
            continue;
        }
        if item == Item::Proposal {
            if let Some(project) = project
                && let Err(error) = proposal::sync(
                    state,
                    &install,
                    &origin,
                    owner.get("org_id"),
                    project,
                    thread,
                    data,
                )
                .await
            {
                if !list::is_permanent_list_error(&error) && !super::slack::api::lost_thread(&error)
                {
                    return Err(error);
                }
                tracing::warn!(%error, install = %install.id, "origin proposal reply unavailable");
                super::setup::note_refused_token(&state.pool, install.id, &error).await;
            }
            continue;
        }
        if !super::audience::may_copy_entry(state, &install, &origin.channel, thread, data).await {
            continue;
        }
        let already_mirrored = if item == Item::Media && !event_media.is_empty() {
            let mirrored = already_mirrored_origin_media(
                &state.pool,
                install.id,
                thread,
                &origin,
                &event_media,
            )
            .await?;
            if data["change"].as_str() == Some("media") {
                let covered = list::media_covered_by_comment(
                    &state.pool,
                    install.id,
                    thread,
                    &event_media,
                    "origin:",
                )
                .await?;
                if event_media
                    .iter()
                    .all(|id| mirrored.contains(id) || covered.contains(id))
                {
                    list::remember_event(&state.pool, install.id, thread, &key).await?;
                    continue;
                }
            }
            mirrored
        } else {
            std::collections::HashSet::new()
        };
        if !list::remember_event(&state.pool, install.id, thread, &key).await? {
            continue;
        }
        // The person who started the thread in this conversation chose its audience, so
        // everyone there sees the content, unlinked and outside members included.
        let posted = post_full(
            state,
            &install,
            &origin,
            item,
            thread,
            project,
            data,
            &event_media,
            &already_mirrored,
            uploads_failing,
        )
        .await;
        match posted {
            Ok(true) => {
                for media_id in &event_media {
                    if !already_mirrored.contains(media_id) {
                        list::remember_event(
                            &state.pool,
                            install.id,
                            thread,
                            &origin_media_key(&origin.channel, &origin.thread, *media_id),
                        )
                        .await?;
                    }
                }
            }
            Ok(false) => {}
            Err(error) => {
                if list::is_permanent_list_error(&error) || super::slack::api::lost_thread(&error) {
                    tracing::warn!(%error, install = %install.id, "origin conversation skipped a post");
                    super::setup::note_refused_token(&state.pool, install.id, &error).await;
                    continue;
                }
                // Let the next sweep try again.
                forget(&state.pool, install.id, thread, &key).await?;
                return Err(error);
            }
        }
    }
    Ok(())
}

async fn forget(pool: &sqlx::PgPool, install: Uuid, thread: Uuid, key: &str) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM slack_thread_list_events WHERE install_id=$1 AND resource_id=$2 AND event_key=$3",
    )
    .bind(install)
    .bind(thread)
    .bind(key)
    .execute(pool)
    .await?;
    Ok(())
}

fn actor_name(data: &Value) -> String {
    let (_, name) = list::activity_actor(data);
    let name = list::fit_slack(&list::slack_safe(name.trim()), 120);
    if name.is_empty() {
        "Someone".to_owned()
    } else {
        name
    }
}

/// The text over a media post: who shared what, followed by the comment's own words as plain text.
pub(crate) fn media_text(data: &Value, images: usize, other: &str) -> String {
    let name = actor_name(data);
    let mut text = if images > 0 {
        list::grouped_image_header(&name, images)
    } else {
        format!("{name} shared media on the thread")
    };
    if let Some(body) = data["body"]
        .as_str()
        .map(str::trim)
        .filter(|body| !body.is_empty())
    {
        let plain: String = super::slack::markdown::strip_quote_indents(body)
            .lines()
            .map(list::slack_safe)
            .collect::<Vec<_>>()
            .join("\n");
        text = format!("_{text}_\n{}", list::fit_slack(&plain, list::SLACK_FIT));
    }
    list::reply_text(&text, other)
}

/// The words of a media post, with a plain version that links the pictures when Slack refuses
/// the blocks. `blocks` is set for a comment with words of its own.
struct MediaPost {
    text: String,
    fallback: String,
    blocks: Option<Vec<Value>>,
}

impl MediaPost {
    /// The words as Slack wants them beside uploaded files.
    fn comment(&self) -> String {
        if self.blocks.is_some() {
            self.text.clone()
        } else {
            super::slack::markdown::gfm_to_slack_mrkdwn(&self.text)
        }
    }
}

/// `None` when nothing is left to show. `videos` go as links in `other`.
#[allow(clippy::too_many_arguments)]
fn media_post(
    data: &Value,
    public: &str,
    thread: Uuid,
    images: &[Image],
    videos: usize,
    other: &str,
    all_mirrored: bool,
) -> Option<MediaPost> {
    if let Some(body) = data["body"]
        .as_str()
        .map(str::trim)
        .filter(|body| !body.is_empty())
    {
        let name = actor_name(data);
        let header = if images.is_empty() && all_mirrored {
            format!("{name} commented on the thread")
        } else if images.is_empty() {
            format!("{name} shared media on the thread")
        } else {
            list::grouped_image_header(&name, images.len())
        };
        let rendered =
            super::slack::markdown::format_comment_for_slack(Some(&header), body, images, other);
        let links = list::fallback_reply_text(public, "", images, "");
        let mut fallback = rendered.fallback_mrkdwn.clone();
        if !links.is_empty() {
            fallback.push_str(&super::slack::markdown::gfm_to_slack_mrkdwn(&links));
        }
        return Some(MediaPost {
            text: rendered.fallback_mrkdwn,
            fallback,
            blocks: Some(rendered.blocks.unwrap_or_default()),
        });
    }
    if images.is_empty() && videos == 0 && (other.is_empty() || all_mirrored) {
        return None;
    }
    // A working screenshot is a standalone ready image. Keep the permanent
    // link in this same post (and its text fallback), under the media replay key.
    if let [image] = images
        && data["change"] == "media"
        && image.caption.starts_with("Work in progress · ")
        && let Some(id) = image.media_id
        && !public.is_empty()
    {
        let url = list::thread_url_for_origin(public, thread);
        let link = list::studio_media_line(public, &id.to_string(), "See the evidence");
        let text = format!("[Open thread]({url}) · {}", link.trim());
        let fallback = format!("{}\n{text}", list::slack_safe(&image.caption));
        return Some(MediaPost {
            text,
            fallback,
            blocks: None,
        });
    }
    let text = media_text(data, images.len(), other);
    let fallback = list::fallback_reply_text(public, &text, images, "");
    Some(MediaPost {
        text,
        fallback,
        blocks: None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn post_full(
    state: &AppState,
    install: &super::Install,
    origin: &Origin,
    item: Item,
    thread: Uuid,
    project: Option<Uuid>,
    data: &Value,
    event_media: &[Uuid],
    already_mirrored: &std::collections::HashSet<Uuid>,
    uploads_failing: &mut std::collections::HashSet<Uuid>,
) -> AppResult<bool> {
    let public = super::public_origin(state);
    match item {
        Item::DeliveryReceipt => {
            let Some(body) = data["body"].as_str() else {
                return Ok(false);
            };
            super::slack::api::post_in_thread_raw_mrkdwn(
                &install.token,
                &origin.channel,
                &origin.thread,
                &list::mrkdwn_escape_text(body),
            )
            .await?;
            Ok(true)
        }
        Item::Media => {
            let (mut images, mut videos, other) = list::activity_images(state, install, data).await;
            if !already_mirrored.is_empty() {
                images.retain(|img| {
                    img.media_id
                        .is_none_or(|id| !already_mirrored.contains(&id))
                });
                videos.retain(|video| !already_mirrored.contains(&video.id));
            }
            let sync_channel =
                pictures::in_sync_channel(&state.pool, install, project, &origin.channel).await?;
            pictures::set_links(install.id, &public, &mut images, sync_channel.flatten());
            let mut other = list::slack_member_urls(&public, &other);
            // Videos go as links to their thread page: they never upload into Slack.
            other.push_str(&list::video_fallback_links(&public, thread, &videos));
            let all_media_already_mirrored = !event_media.is_empty()
                && event_media.iter().all(|id| already_mirrored.contains(id));
            let words = |images: &[Image]| {
                media_post(
                    data,
                    &public,
                    thread,
                    images,
                    videos.len(),
                    &other,
                    all_media_already_mirrored,
                )
            };
            let Some(mut post) = words(&images) else {
                return Ok(false);
            };
            if sync_channel == Some(None) && !images.is_empty() {
                let uploaded = list::upload_images_to_thread(
                    state,
                    install,
                    &origin.channel,
                    thread,
                    None,
                    &mut origin.thread.clone(),
                    &post.comment(),
                    &images,
                    uploads_failing,
                )
                .await?;
                let list::ImageUploadOutcome::Done {
                    uploaded_count,
                    fallback_images,
                } = uploaded
                else {
                    return Ok(false);
                };
                images = fallback_images;
                if uploaded_count > 0 && images.is_empty() {
                    return Ok(true);
                }
                if uploaded_count > 0 {
                    // The words went with the files; what is left goes under a line of its own.
                    let text = list::grouped_image_header(&actor_name(data), images.len());
                    let fallback = list::fallback_reply_text(&public, &text, &images, "");
                    post = MediaPost {
                        text,
                        fallback,
                        blocks: None,
                    };
                } else if let Some(links) = words(&images) {
                    post = links;
                } else {
                    return Ok(false);
                }
            }
            let (channel, parent) = (&origin.channel, &origin.thread);
            let ts = match &post.blocks {
                Some(blocks) => {
                    list::post_formatted_reply(
                        install,
                        channel,
                        parent,
                        &post.text,
                        &post.fallback,
                        blocks,
                    )
                    .await?
                }
                None => {
                    list::post_reply(
                        install,
                        channel,
                        parent,
                        &post.text,
                        &post.fallback,
                        &images,
                    )
                    .await?
                }
            };
            if sync_channel.is_some() {
                let name = actor_name(data);
                let only_pictures = post.blocks.is_none()
                    && post.text == list::grouped_image_header(&name, images.len());
                list::record_mirrored_images(
                    &state.pool,
                    install.id,
                    thread,
                    channel,
                    &ts,
                    only_pictures,
                    (!only_pictures).then_some(post.text.as_str()),
                    Some(&name),
                    &images,
                )
                .await?;
            }
            Ok(true)
        }
        Item::Comment | Item::Answer | Item::Milestone => {
            let Some(body) = data["body"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(false);
            };
            if item == Item::Milestone {
                let mut text = format!("Delivery update\n{}", list::slack_safe(body));
                if !public.trim().is_empty() {
                    let url = list::thread_url_for_origin(&public, thread);
                    text.push_str(&format!("\n<{url}|Open in Hamster>"));
                }
                super::slack::api::post_in_thread_raw_mrkdwn(
                    &install.token,
                    &origin.channel,
                    &origin.thread,
                    &text,
                )
                .await?;
                return Ok(true);
            }
            let header = if item == Item::Answer {
                answer_header(data)
            } else {
                format!("{} commented on the thread", actor_name(data))
            };
            let other = if item == Item::Answer || public.trim().is_empty() {
                String::new()
            } else {
                let url = list::thread_url_for_origin(&public, thread);
                format!("\n[Open in Hamster]({url})")
            };
            let rendered =
                super::slack::markdown::format_comment_for_slack(Some(&header), body, &[], &other);
            list::post_formatted_reply(
                install,
                &origin.channel,
                &origin.thread,
                &rendered.fallback_mrkdwn,
                &rendered.fallback_mrkdwn,
                rendered.blocks.as_deref().unwrap_or(&[]),
            )
            .await?;
            Ok(true)
        }
        Item::Proposal => unreachable!("proposal replies are edited in place"),
        Item::Change => {
            if let Some(rendered) =
                list::linked_activity_comment_rendered(data, &public, project, &[], "")
            {
                list::post_formatted_reply(
                    install,
                    &origin.channel,
                    &origin.thread,
                    &rendered.fallback_mrkdwn,
                    &rendered.fallback_mrkdwn,
                    rendered.blocks.as_deref().unwrap_or(&[]),
                )
                .await?;
                return Ok(true);
            }
            let linked = list::change_activity_mrkdwn(data, &public, project);
            let text = linked.unwrap_or_else(|| {
                let url = list::thread_url_for_origin(&public, thread);
                let line = data["line"].as_str().unwrap_or_default().trim();
                format!(
                    "{} · <{url}|Open in Hamster>",
                    list::fit_slack(&list::mrkdwn_escape_text(line), list::SLACK_FIT - 200)
                )
            });
            super::slack::api::post_in_thread_raw_mrkdwn(
                &install.token,
                &origin.channel,
                &origin.thread,
                &text,
            )
            .await?;
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_review_worthy_entries_post() {
        let with_media = json!({
            "change": "comment",
            "body": "Look at this screenshot",
            "data": {"mediaIds": ["m"]},
            "by": {"memberId": "u1", "name": "Max"}
        });
        assert_eq!(item(&with_media), Some(Item::Media));

        let human_text_only = json!({
            "change": "comment",
            "body": "Can we ship this today?",
            "data": {"mediaIds": []},
            "by": {"memberId": "u1", "name": "Max"}
        });
        assert_eq!(item(&human_text_only), Some(Item::Comment));

        let blank_human = json!({
            "change": "comment",
            "body": "   \n  ",
            "data": {"mediaIds": []},
            "by": {"memberId": "u1", "name": "Max"}
        });
        assert_eq!(item(&blank_human), None);

        let agent_text_only = json!({
            "change": "comment",
            "body": "step done",
            "data": {"agent": "delivery-sandbox", "mediaIds": []},
            "by": {"memberId": "u1", "name": "Max"}
        });
        assert_eq!(item(&agent_text_only), None);
        let mut milestone = agent_text_only;
        milestone["data"]["milestone"] = json!(true);
        assert_eq!(item(&milestone), Some(Item::Milestone));
        milestone["data"]["via"] = json!("slack");
        assert_eq!(item(&milestone), None);
        milestone["data"]["via"] = Value::Null;
        milestone["data"]["agent"] = json!("another-agent");
        assert_eq!(item(&milestone), None);

        let system_null_by = json!({
            "change": "comment",
            "body": "system note",
            "data": {"mediaIds": []},
            "by": null
        });
        assert_eq!(item(&system_null_by), None);

        let system_no_member_id = json!({
            "change": "comment",
            "body": "step done",
            "data": {"mediaIds": []},
            "by": {"name": "System"}
        });
        assert_eq!(item(&system_no_member_id), None);

        let from_slack_text_only = json!({
            "change": "comment",
            "body": "reply from slack",
            "data": {"via": "slack", "mediaIds": []},
            "by": {"memberId": "u1", "name": "Max"}
        });
        assert_eq!(item(&from_slack_text_only), None);

        assert_eq!(item(&json!({"change": "change"})), Some(Item::Change));
        assert_eq!(item(&json!({"change": "proposal"})), Some(Item::Proposal));
        for quiet in [
            "joined", "revision", "nudge", "outcome", "decision", "shared",
        ] {
            assert_eq!(item(&json!({"change": quiet})), None, "{quiet}");
        }
    }

    #[test]
    fn an_answer_to_a_slack_reply_goes_back_to_slack() {
        let answer = json!({"change": "comment", "body": "Fixed: the header now wraps.", "by": {"name": "Max"},
            "data": {"mediaIds": [], "replyTo": {"entryId": "e", "via": "slack"}}});
        assert_eq!(item(&answer), Some(Item::Answer));
        assert_eq!(answer_header(&answer), "Max's agent answered on the thread");
        let mut by_hand = answer.clone();
        by_hand["by"]["memberId"] = json!("u1");
        by_hand["data"]["via"] = json!("studio");
        assert_eq!(item(&by_hand), Some(Item::Answer));
        assert_eq!(answer_header(&by_hand), "Max answered on the thread");
        // An agent answering a Studio comment has no Slack reply to return to.
        let mut studio = by_hand;
        studio["data"]["replyTo"]["via"] = json!("studio");
        assert_eq!(item(&studio), Some(Item::Comment));
        studio["data"]["via"] = Value::Null;
        assert_eq!(item(&studio), None);
        // A Slack reply that answers another is already in Slack.
        let echo = json!({"change": "comment", "body": "ok", "data": {"via": "slack", "replyTo": {"entryId": "e", "via": "slack"}}});
        assert_eq!(item(&echo), None);
    }

    #[test]
    fn a_reply_from_slack_never_posts_back() {
        let linked_reply =
            json!({"change": "comment", "data": {"mediaIds": ["m"], "via": "slack"}});
        assert_eq!(item(&linked_reply), None);
    }

    #[test]
    fn media_text_renders_comment_as_plain_text_without_quote_indent() {
        let data = json!({"by": {"name": "Max"}, "body": "Look at the header"});
        assert_eq!(
            media_text(&data, 2, ""),
            "_Max shared 2 images_\nLook at the header"
        );
        assert_eq!(
            media_text(&json!({"by": {"name": "Max"}}), 1, ""),
            "Max shared an image"
        );
    }
}
