//! Review-worthy thread activity in the Slack conversation a thread started from (decision
//! "A thread started from a Slack conversation posts its review-worthy progress back there").
//!
//! A thread has a Slack origin when it was started from the brainstorm card or by asking the
//! app in a Slack thread: both record `intelligence_channel_threads.origin_*`. The live status
//! card there ([`super::notice`]) already carries questions and results. This adds what people
//! review: images, a change raised and a decision proposal. Text-only progress comments and
//! other timeline lines stay off Slack.
//!
//! What a post shows depends on who reads the conversation, with the inline-media check
//! ([`super::audience`]): a DM, or a private conversation where every person is a linked member
//! who reads the thread, sees images and titles; any other conversation gets one line with the
//! thread's sign-in link. Each entry posts once per origin (`slack_thread_list_events`, keyed
//! [`origin_key`]), and an entry that came from Slack never posts back. A Closed thread and a
//! conversation shared outside the workspace (Slack Connect) get nothing.
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::thread_list::{self as list, VideoRef};
use crate::AppState;
use crate::error::AppResult;

/// What one activity entry is, for the origin conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Item {
    /// Images, videos or pages added to the thread, alone or on a comment.
    Media,
    /// A change raised on the thread.
    Change,
    /// A decision proposal published on the thread.
    Proposal,
}

/// The post-once key of an entry in an origin conversation. Distinct from the sync channel's own
/// key for the same entry, so each place posts it once.
pub(crate) fn origin_key(entry: &str) -> String {
    format!("origin:{entry}").chars().take(256).collect()
}

/// Whether an entry came from a Slack reply: such an entry is already in Slack.
pub(crate) fn from_slack(data: &Value) -> bool {
    data["data"]["via"] == "slack"
}

fn has_media(data: &Value) -> bool {
    let listed = |value: &Value| value.as_array().is_some_and(|items| !items.is_empty());
    listed(&data["media"]) || listed(&data["data"]["mediaIds"])
}

/// The item an activity event's payload is, or `None` when it does not post to the origin.
pub(crate) fn item(data: &Value) -> Option<Item> {
    if from_slack(data) {
        return None;
    }
    match data["change"].as_str()? {
        "comment" | "media" if has_media(data) => Some(Item::Media),
        "change" => Some(Item::Change),
        "proposal" => Some(Item::Proposal),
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
pub(crate) async fn project(state: &AppState, event: &Value) -> AppResult<()> {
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
    let org: Uuid = owner.get("org_id");
    let project: Option<Uuid> = owner.get("project_id");
    let key = origin_key(entry);
    for origin in origins {
        let Some(install) = super::install(state, origin.install).await? else {
            continue;
        };
        // An admin can switch the loop off per install (`origin_switch`).
        if !super::origin_switch::enabled(&state.pool, install.id).await? {
            continue;
        }
        // Slack Connect is left alone both ways.
        if super::slack::shared_outside(&install.token, &origin.channel).await {
            continue;
        }
        if !list::remember_event(&state.pool, install.id, thread, &key).await? {
            continue;
        }
        let full = match project {
            Some(project) => {
                super::audience::may_inline_in_project(
                    state,
                    &install,
                    org,
                    project,
                    &origin.channel,
                    &[thread],
                )
                .await
            }
            None => false,
        };
        let posted = if full {
            post_full(state, &install, &origin, item, thread, project, data).await
        } else {
            post_short(state, &install, &origin, item, thread, data).await
        };
        if let Err(error) = posted {
            if list::is_permanent_list_error(&error) || super::slack::api::lost_thread(&error) {
                tracing::warn!(%error, install = %install.id, "origin conversation skipped a post");
                continue;
            }
            // Let the next sweep try again.
            forget(&state.pool, install.id, thread, &key).await?;
            return Err(error);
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

/// The line a conversation that may not see the thread's content gets: who did what, and the
/// thread's sign-in link. No title, caption, body or image.
pub(crate) fn short_line(item: Item, data: &Value, thread_url: &str) -> String {
    let name = actor_name(data);
    let what = match item {
        Item::Media => {
            let count = data["media"]
                .as_array()
                .map(Vec::len)
                .filter(|count| *count > 0)
                .or_else(|| data["data"]["mediaIds"].as_array().map(Vec::len))
                .unwrap_or(1);
            if count == 1 {
                "shared an image or video on the thread".to_owned()
            } else {
                format!("shared {count} images or videos on the thread")
            }
        }
        Item::Change => "raised a change on the thread".to_owned(),
        Item::Proposal => "published a decision proposal on the thread".to_owned(),
    };
    format!("{name} {what} · <{thread_url}|Open in Hamster>")
}

async fn post_short(
    state: &AppState,
    install: &super::Install,
    origin: &Origin,
    item: Item,
    thread: Uuid,
    data: &Value,
) -> AppResult<()> {
    let url = list::thread_url_for_origin(&super::public_origin(state), thread);
    super::slack::api::post_in_thread_raw_mrkdwn(
        &install.token,
        &origin.channel,
        &origin.thread,
        &short_line(item, data, &url),
    )
    .await
}

/// The text over a media post: who shared what, the comment's own words quoted.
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
        let quoted: String = body
            .lines()
            .map(|line| format!("> {}", list::slack_safe(line)))
            .collect::<Vec<_>>()
            .join("\n");
        text = format!("_{text}_\n{}", list::fit_slack(&quoted, list::SLACK_FIT));
    }
    list::reply_text(&text, other)
}

async fn post_full(
    state: &AppState,
    install: &super::Install,
    origin: &Origin,
    item: Item,
    thread: Uuid,
    project: Option<Uuid>,
    data: &Value,
) -> AppResult<()> {
    let public = super::public_origin(state);
    match item {
        Item::Media => {
            let (mut images, videos, other) = list::activity_images(state, install, data).await;
            let videos: Vec<VideoRef> = videos;
            for image in &mut images {
                image.url = list::for_slack(&public, &image.url);
            }
            let mut other = list::slack_member_urls(&public, &other);
            // Videos go as links here: uploading them is the sync channel's job.
            other.push_str(&list::video_fallback_links(&public, &videos));
            let text = media_text(data, images.len(), &other);
            let fallback = list::fallback_reply_text(&public, &text, &images, "");
            list::post_reply(
                install,
                &origin.channel,
                &origin.thread,
                &text,
                &fallback,
                &images,
            )
            .await?;
            Ok(())
        }
        Item::Change | Item::Proposal => {
            let linked = match item {
                Item::Change => list::change_activity_mrkdwn(data, &public, project),
                _ => list::proposal_decision_activity_mrkdwn(data, &public, project),
            };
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
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_review_worthy_entries_post() {
        let with_media = json!({"change": "comment", "data": {"mediaIds": ["m"]}, "by": {"name": "Max"}});
        assert_eq!(item(&with_media), Some(Item::Media));
        let text_only = json!({"change": "comment", "body": "step done", "data": {"mediaIds": []}});
        assert_eq!(item(&text_only), None);
        assert_eq!(item(&json!({"change": "change"})), Some(Item::Change));
        assert_eq!(item(&json!({"change": "proposal"})), Some(Item::Proposal));
        for quiet in ["joined", "revision", "nudge", "outcome", "decision", "shared"] {
            assert_eq!(item(&json!({"change": quiet})), None, "{quiet}");
        }
    }

    #[test]
    fn a_reply_from_slack_never_posts_back() {
        let linked_reply = json!({"change": "comment", "data": {"mediaIds": ["m"], "via": "slack"}});
        assert_eq!(item(&linked_reply), None);
    }

    #[test]
    fn a_short_line_carries_no_content() {
        let data = json!({
            "change": "comment", "body": "secret words",
            "by": {"name": "Max"}, "media": [{"id": "a", "caption": "secret caption"}, {"id": "b"}],
        });
        let line = short_line(Item::Media, &data, "https://h.example/#thread=t");
        assert_eq!(
            line,
            "Max shared 2 images or videos on the thread · <https://h.example/#thread=t|Open in Hamster>"
        );
        let change = json!({"change": "change", "by": {"name": "Max"}, "about": {"title": "Secret title"}});
        assert!(!short_line(Item::Change, &change, "u").contains("Secret"));
    }

    #[test]
    fn media_text_quotes_the_comment() {
        let data = json!({"by": {"name": "Max"}, "body": "Look at the header"});
        assert_eq!(
            media_text(&data, 2, ""),
            "_Max shared 2 images_\n> Look at the header"
        );
        assert_eq!(media_text(&json!({"by": {"name": "Max"}}), 1, ""), "Max shared an image");
    }
}
