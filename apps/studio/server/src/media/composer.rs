//! Media from Studio's thread page: the composer's images and videos, and the thread
//! timeline's list of a thread's media (decision 622a0587, sections 4.2 and 6.1).
//!
//! The composer's "+" creates an item with `POST /api/v1/media` under the signed-in session,
//! then uploads the file to the returned link (the same `PUT /api/v1/media/uploads/{token}`
//! route MCP clients use). The item has no attachment until the message that refers to it is
//! stored: [`attach_to_message`] then attaches it to the thread (source `composer`), so the
//! timeline shows it at the time the message was sent, and an item whose chip was removed is
//! swept 24 hours later as any unattached item is. The agent gets each item's preview as a
//! file part within the message's file budget ([`agent_parts`]).
use super::{Item, Kind, Rendition, State, Target, TargetRef, access, item, read};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{Json, Router, extract::State as Extract, routing::post};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// Media items one message may refer to.
pub(crate) const MAX_MESSAGE_MEDIA: usize = 8;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/media", post(create))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NewComposerMedia {
    thread_id: Uuid,
    media_type: String,
    size: u64,
    sha256: String,
    caption: String,
}

/// Records an item for the signed-in member, who may comment on the thread, and returns it
/// with its upload link. The item is attached when a message refers to it.
async fn create(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Json(new): Json<NewComposerMedia>,
) -> AppResult<Json<Value>> {
    let (org, project) = thread_project(&state, new.thread_id).await?;
    // A thread the member cannot read is not found, as every media target is; one they
    // read but may not comment on is forbidden.
    if let Err(refused) = state
        .authz
        .check(user.user_id, org, new.thread_id, "comment")
        .await
    {
        let reads = state
            .authz
            .check(user.user_id, org, new.thread_id, "read")
            .await
            .is_ok();
        return Err(if reads { refused } else { AppError::NotFound });
    }
    let item = super::create(
        &state,
        super::NewMedia {
            org,
            project,
            uploader: user.user_id,
            media_type: new.media_type,
            size: new.size,
            sha256: new.sha256.to_ascii_lowercase(),
            caption: caption(&new.caption),
            poster: None,
            targets: vec![],
        },
    )
    .await?;
    let link = super::link(&item)?;
    Ok(Json(
        json!({"media":item,"uploadUrl":link.path,"expiresAt":link.expires_at}),
    ))
}

/// A file name as a caption: one line of at most 200 characters with no control characters,
/// or "Image" when nothing is left. The composer sends the file's name.
fn caption(name: &str) -> String {
    let line: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let short: String = line.chars().take(200).collect();
    if short.is_empty() {
        "Image".into()
    } else {
        short
    }
}

/// The thread's organization and project; a thread without a project has no media.
async fn thread_project(state: &AppState, thread: Uuid) -> AppResult<(Uuid, Uuid)> {
    let row: Option<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT org_id,project_id FROM resources WHERE id=$1 AND kind='thread'")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?;
    match row {
        Some((org, Some(project))) => Ok((org, project)),
        Some(_) => Err(AppError::Invalid(
            "This thread has no project, so it can't hold images or videos. Attach them as files."
                .into(),
        )),
        None => Err(AppError::NotFound),
    }
}

/// The optional `mediaIds` of a message command: at most [`MAX_MESSAGE_MEDIA`] distinct ids.
pub(crate) fn payload_ids(payload: &Value) -> AppResult<Vec<Uuid>> {
    let ids = match payload.get("mediaIds") {
        None => vec![],
        Some(value) => serde_json::from_value::<Vec<Uuid>>(value.clone()).map_err(|_| {
            AppError::Invalid(
                "Some images or videos can't be sent. Remove them and add them again.".into(),
            )
        })?,
    };
    let distinct: std::collections::HashSet<_> = ids.iter().collect();
    if ids.len() > MAX_MESSAGE_MEDIA || distinct.len() != ids.len() {
        return Err(AppError::Invalid(format!(
            "Add up to {MAX_MESSAGE_MEDIA} different images or videos per message."
        )));
    }
    Ok(ids)
}

/// Attaches the message's media to `thread` inside the transaction that stores the message.
/// Each item must be ready, in the thread's project, and visible to `actor` (its uploader, or
/// a reader of a place it already shows). A replay finds the live attachments.
pub(crate) async fn attach_to_message(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    thread: Uuid,
    ids: &[Uuid],
) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let (org, project) = thread_project(state, thread).await?;
    let target = Target::new(TargetRef::Thread(thread), super::Source::Composer);
    for id in ids {
        let item = item(state, *id).await?;
        let visible = item.org == org
            && item.state != State::Deleted
            && (item.uploader == actor || access::can_read(state, actor, &item).await?);
        if !visible {
            return Err(AppError::Invalid(
                "An image or video in this message is missing. Remove it and add it again.".into(),
            ));
        }
        if item.state != State::Ready {
            return Err(AppError::Invalid(
                "An image or video is still uploading. Wait for it, then send again.".into(),
            ));
        }
        if item.project != project {
            return Err(AppError::Invalid(
                "An image or video belongs to another project. Remove it and add it again.".into(),
            ));
        }
        access::attach_in_tx(conn, &item, actor, &target).await?;
    }
    Ok(())
}

/// Eve message parts that show the agent the message's media: a line naming each item, then
/// its preview (an image's JPEG, or a video's poster) as a file part while `budget` bytes
/// remain. Every agent request is capped at 2 MiB, so previews share the message's file
/// budget; an item past it reaches the agent as its line alone.
pub(crate) async fn agent_parts(
    state: &AppState,
    actor: Uuid,
    ids: &[Uuid],
    budget: &mut usize,
) -> AppResult<Vec<Value>> {
    let mut parts = Vec::with_capacity(ids.len() * 2);
    for id in ids {
        let item = match super::readable(state, actor, *id).await {
            Ok(item) => item,
            Err(AppError::NotFound) => continue,
            Err(error) => return Err(error),
        };
        let preview = match read(state, actor, item.id, Rendition::Preview).await {
            Ok(served) if served.bytes.len() <= *budget => Some(served.bytes),
            Ok(_) | Err(AppError::NotFound) => None,
            Err(error) => return Err(error),
        };
        parts.push(json!({"type":"text","text":line(&item, preview.is_some())}));
        if let Some(bytes) = preview {
            *budget -= bytes.len();
            parts.push(json!({"type":"file","mediaType":"image/jpeg","filename":format!("{}.preview.jpg", item.id),"data":STANDARD.encode(&bytes)}));
        }
    }
    Ok(parts)
}

/// How the agent hears of one item; the caption is quoted content.
fn line(item: &Item, preview: bool) -> String {
    let kind = match item.kind {
        Kind::Image => "image",
        Kind::Video => "video",
        Kind::Html => "chart, table or prototype (a live view)",
    };
    let shown = match (item.kind, preview) {
        (Kind::Image, true) => "its preview follows",
        (Kind::Video, true) => "its poster follows",
        (Kind::Html, true) => "its picture follows; read media/<id> for its source",
        (Kind::Image, false) => "no preview was sent",
        (Kind::Video, false) => "no poster was sent",
        (Kind::Html, false) => "no picture was sent; read media/<id> for its source",
    };
    format!(
        "[media {}: {kind} on the thread timeline, captioned {:?}; {shown}]",
        item.id, item.caption
    )
}

/// The thread's live media for its timeline as `actor` sees it, oldest first: each ready item
/// with where and when it was attached and by whom. The caller has already checked `read` on
/// the thread. Items sent only where `actor` may not read are left out, with one more query
/// when the thread has items from messages ([`super::withheld`]).
pub(crate) async fn thread_media(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Value>> {
    let items = target_media(state, &TargetRef::Thread(thread)).await?;
    let id = |item: &Value| item["id"].as_str().and_then(|id| id.parse::<Uuid>().ok());
    let sent: Vec<Uuid> = items
        .iter()
        .filter(|item| item["source"] == "composer")
        .filter_map(id)
        .collect();
    let withheld = super::withheld(state, org, &sent, super::Readers::Members(&[actor])).await?;
    Ok(items
        .into_iter()
        .filter(|item| id(item).is_some_and(|id| !withheld.contains(&(id, thread))))
        .collect())
}

/// `target`'s live media, oldest first, as [`thread_media`] lists a thread's; an item on a
/// change also has the change's `headSha` when it was attached. The caller has already
/// checked that the reader may read `target`; a thread's is read with [`thread_media`].
pub(crate) async fn target_media(state: &AppState, target: &TargetRef) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT m.id,m.kind,m.media_type,m.caption,m.width,m.height,m.poster_id,a.id AS attachment_id,a.side,a.pair,a.source,a.generation,a.walkthrough_index,a.head_sha,a.attached_by,a.attached_at,u.name AS attached_by_name \
         FROM media_attachments a JOIN media m ON m.id=a.media_id LEFT JOIN users u ON u.id=a.attached_by \
         WHERE a.target_kind=$1 AND a.target_id=$2 AND a.removed_at IS NULL AND m.state='ready' \
         ORDER BY a.attached_at,a.id LIMIT 500",
    )
    .bind(target.kind())
    .bind(target.id())
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let mut item = json!({
                "id": row.get::<Uuid, _>("id"),
                "attachmentId": row.get::<Uuid, _>("attachment_id"),
                "kind": row.get::<String, _>("kind"),
                "mediaType": row.get::<String, _>("media_type"),
                "caption": row.get::<String, _>("caption"),
                "width": row.get::<Option<i64>, _>("width"),
                "height": row.get::<Option<i64>, _>("height"),
                "posterId": row.get::<Option<Uuid>, _>("poster_id"),
                "side": row.get::<Option<String>, _>("side"),
                "pair": row.get::<Option<String>, _>("pair"),
                "source": row.get::<String, _>("source"),
                "generation": row.get::<Option<i64>, _>("generation"),
                "index": row.get::<Option<i64>, _>("walkthrough_index"),
                "byId": row.get::<Uuid, _>("attached_by"),
                "by": row.get::<Option<String>, _>("attached_by_name"),
                "at": row.get::<chrono::DateTime<chrono::Utc>, _>("attached_at"),
            });
            if let Some(head) = row.get::<Option<String>, _>("head_sha") {
                item["headSha"] = json!(head);
            }
            item
        })
        .collect())
}

/// The changes each of `media` is live evidence on, with the change's head when it was
/// attached: `(mediaId, changeId, headSha)`, oldest first.
pub(crate) async fn change_evidence(
    state: &AppState,
    media: &[Uuid],
) -> AppResult<Vec<(Uuid, String, Option<String>)>> {
    if media.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT media_id,target_id,head_sha FROM media_attachments \
         WHERE target_kind='change' AND removed_at IS NULL AND media_id=ANY($1) ORDER BY attached_at,id",
    )
    .bind(media)
    .fetch_all(&state.pool)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_becomes_a_one_line_caption() {
        assert_eq!(caption("Screen Shot 1.png"), "Screen Shot 1.png");
        assert_eq!(caption("a\nb\u{7}\tc"), "a b c");
        assert_eq!(caption(" \n "), "Image");
        assert_eq!(caption(&"x".repeat(300)).chars().count(), 200);
    }

    #[test]
    fn a_message_refers_to_at_most_eight_distinct_items() {
        let id = Uuid::new_v4();
        assert!(payload_ids(&json!({})).unwrap().is_empty());
        assert_eq!(payload_ids(&json!({"mediaIds":[id]})).unwrap(), vec![id]);
        assert!(payload_ids(&json!({"mediaIds":[id,id]})).is_err());
        assert!(payload_ids(&json!({"mediaIds":["x"]})).is_err());
        let many: Vec<Uuid> = (0..9).map(|_| Uuid::new_v4()).collect();
        assert!(payload_ids(&json!({ "mediaIds": many })).is_err());
    }
}
