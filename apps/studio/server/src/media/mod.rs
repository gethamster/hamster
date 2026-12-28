//! Media: one stored image or short video with a caption, attached to threads, changes and
//! releases (accepted decision 622a0587, "Media on threads, changes and releases").
//!
//! # What an item is
//!
//! An image (PNG, JPEG, WebP, GIF; at most 10 MiB and 8,000 px on its longest side) or a
//! video (MP4, WebM; at most 50 MiB), with a one-line caption of at most 200 characters that
//! is also its alt text. The type is decided from the bytes ([`kind::sniff`]); SVG, HEIC,
//! QuickTime and other files are refused. An image gets one still preview, a JPEG of at most
//! 1,600 px. A video may name a poster: another, ready image item of the same project.
//!
//! Bytes live in the knowledge object store at `media/<org>/<project>/<id>` and
//! `…/<id>-preview`; the record pins each exact `ObjectRef` version, and no key or version
//! ever leaves Studio.
//!
//! An HTML item (decision 8ca7f39e) is one page of at most 2 MiB, told from its bytes like
//! the rest. It is always served isolated ([`html`]): its scripts run in an opaque origin
//! that reaches only three CDNs. Like a video's poster, its picture is another ready image
//! item the uploader names; its preview is that picture's preview. A walkthrough item moved in from before media keeps its original at
//! its old key (`threads/<thread>/screenshots/…`). Records live in `media` and `media_attachments` (migration 0177).
//!
//! # Retention
//!
//! - An item lives while at least one attachment lives.
//! - An item nobody attached is readable only by its uploader and is swept 24 hours after
//!   its upload finished; an upload that never finished is swept after 1 hour.
//! - When the last attachment is removed, the item becomes `deleted` at once (every read
//!   checks the state), and [`sweep`] deletes every stored version within 24 hours.
//!
//! # Internal API (for build steps 2–11)
//!
//! Every call takes the acting member and checks their access itself; callers never check
//! first. Access refusals for things the member cannot see are `NotFound`.
//!
//! 1. [`create`] with a [`NewMedia`]: org, project, uploader, the declared media type, size,
//!    SHA-256 and caption, an optional poster, and the [`Target`]s it should show on (may
//!    be empty). The uploader needs `Comment` access on every target ([`Access`]), and
//!    thread limits (500 items, 2 GiB) are checked. Returns the `uploading` [`Item`]; the
//!    upload must finish within an hour.
//! 2. [`finish`] with the item id, the uploader and the bytes. Size, digest and the type
//!    from the bytes must match what [`create`] declared; images are measured and get
//!    their preview. Returns the `ready` item. A second finish is a `Conflict` ("This item
//!    is already uploaded.").
//! 3. [`attach`] an existing item to another [`Target`] (no bytes are copied). Attaching
//!    to an Our Git submission (`change:submission:<id>`) records the submission's head
//!    and also attaches to its thread. A retry returns the live attachment.
//! 4. [`detach`] one attachment, for the uploader or anyone who may comment on the target.
//!    [`Detached::media_deleted`] says whether that was the last one.
//!    Inside a transaction that holds locks, use [`detach_all_in_tx`]: a second connection
//!    would wait for them.
//! 5. [`read`] an item's original or preview bytes ([`Rendition`]) for a member who can
//!    read at least one target (or the uploader of an unattached item); [`readable`] for
//!    the record alone, [`attachments`] for where it shows.
//! 6. [`issue_member_links`] with a connection grant id and item ids: a member-scoped
//!    `url` and `previewUrl` ([`MemberLinks`]) for each item the connection's member can read now, for
//!    MCP read results (build step 6). Items they cannot read are left out.
//! 7. [`import`] keeps an image stored before media (a delivery walkthrough item) as a
//!    ready item with its old id, time and stored version, for moving such records into
//!    media. It checks no member's access.
//! 8. [`on_target`] lists a target's ready items with their attachment, for a member who can
//!    read the target (otherwise `NotFound`); [`can_add`] says whether they may add more.
//! 9. [`layout`] writes media as files on disk (section 5.3): `index.md`, item files and
//!    metadata, and one Markdown file per thread, change and release, for the items every
//!    viewer can see, within a byte budget. Chief's workspace syncs it into
//!    `/workspace/media` through the `media.read` capability; [`layout::place`] gives a
//!    whole placement with its bytes for a delivery sandbox (build step 10).
//!
//! Targets are written `thread:<id>`, `change:submission:<id>`,
//! `change:github:<repository>:<number>` or `release:<64-hex build id>`
//! ([`TargetRef::parse`]). Attachments carry an optional before/after `side` and `pair`
//! key, a [`Source`] (`upload`, `walkthrough`, `local`, `composer`), a walkthrough's
//! generation and index, and a change's head SHA.
//!
//! # Routes
//!
//! `GET /api/v1/media/{id}` and `GET /api/v1/media/{id}/preview` serve a signed-in Studio
//! session under the read rule above, and 404 to anyone else. A video's preview is its
//! poster's preview. Responses carry the stored type, `nosniff`, `Content-Disposition:
//! inline` and, except for a video, `Content-Security-Policy: sandbox` (Chrome does not play a
//! video opened in its own tab under it); Studio's API boundary makes them
//! `no-store`. Single byte ranges are served, so video can seek.
//!
//! `POST /api/v1/media` creates an item for Studio's composer under the signed-in session and
//! returns its upload link; a message that refers to the item (`mediaIds`) attaches it to the
//! thread, and the thread detail lists the thread's media for its timeline (see `composer`).
//! `GET` and `POST /api/v1/admin/organizations/{org}/projects/{project}/media` list a
//! target's items (`?target=`) and create one for a target with its upload link, for the
//! Evidence sections on the change review screen and a Releases build ([`session`]).
// Build steps 2–11 call the internal API; until they land only the routes, the sweeper and
// the tests do.
#![allow(dead_code, unused_imports)]
mod access;
pub(crate) mod chief;
#[cfg(test)]
mod chief_tests;
mod composer;
mod html;
#[cfg(test)]
mod html_tests;
mod kind;
pub(crate) mod layout;
mod listing;
mod member_link;
mod read;
mod sent;
mod session;
pub(crate) mod share_link;
#[cfg(test)]
mod share_link_tests;
pub(crate) mod store;
mod sweep;
#[cfg(test)]
pub(crate) mod tests;
mod text_preview;
mod upload;

pub(crate) use access::{
    Access, Attachment, Detached, Side, Source, Target, TargetRef, after_detach, allows, attach,
    attach_in_tx, attachment_media, attachments, can_read, detach, detach_all_in_tx,
    with_change_thread,
};
pub(crate) use composer::{
    MAX_MESSAGE_MEDIA, agent_parts, attach_to_message, change_evidence, payload_ids, target_media,
    thread_media,
};
pub(crate) use kind::{Kind, MediaType, sniff};
pub(crate) use listing::{Shown, can_add, on_target};
pub(crate) use member_link::{
    LIFE as MEMBER_LINK_LIFE, MemberLinks, issue as issue_member_links,
    issue_for as issue_member_links_for,
};
pub(crate) use read::{
    Rendition, Served, SlackImageObject, Streamed, direct_slack_image_object,
    is_document_navigation, read, readable, slack_image_object, stream_original,
    stream_slack_image, stream_slack_image_object,
};
pub(crate) use sent::{Readers, withheld};
pub(crate) use store::{
    Imported, NewMedia, copy_for_thread, create, create_with_id, finish, import, thread_copy_id,
};
pub use sweep::run;
pub(crate) use sweep::sweep;
pub(crate) use upload::{INLINE_BYTES, LINK_LIFE, Link, inline_image, link};

use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::storage::ObjectRef,
};
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

pub fn router() -> axum::Router<AppState> {
    read::routes()
        .merge(upload::routes())
        .merge(member_link::routes())
        .merge(share_link::routes())
        .merge(composer::routes())
        .merge(session::routes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum State {
    Uploading,
    Ready,
    Deleted,
}

/// One media item's record. Its stored objects never leave Studio, so they are not
/// serialized.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub(crate) id: Uuid,
    #[serde(skip)]
    pub(crate) org: Uuid,
    #[serde(skip)]
    pub(crate) project: Uuid,
    #[serde(rename = "uploadedBy")]
    pub(crate) uploader: Uuid,
    #[serde(serialize_with = "kind_name")]
    pub(crate) kind: Kind,
    #[serde(serialize_with = "media_type_name")]
    pub(crate) media_type: MediaType,
    pub(crate) size: i64,
    pub(crate) sha256: String,
    pub(crate) width: Option<i64>,
    pub(crate) height: Option<i64>,
    pub(crate) caption: String,
    #[serde(rename = "posterId")]
    pub(crate) poster: Option<Uuid>,
    pub(crate) state: State,
    pub(crate) created_at: chrono::DateTime<chrono::Utc>,
    pub(crate) ready_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip)]
    pub(crate) object: Option<ObjectRef>,
    #[serde(skip)]
    pub(crate) preview_object: Option<ObjectRef>,
}

fn kind_name<S: serde::Serializer>(kind: &Kind, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(kind.as_str())
}

fn media_type_name<S: serde::Serializer>(
    media_type: &MediaType,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(media_type.as_str())
}

/// Where an item's bytes are stored; the preview adds `-preview`.
fn object_key(item: &Item) -> String {
    format!("media/{}/{}/{}", item.org, item.project, item.id)
}

const ITEM_COLUMNS: &str = "id,org_id,project_id,uploader_id,kind,media_type,size,sha256,width,height,caption,poster_id,state,created_at,ready_at,object,preview_object";

/// The item's record, whatever its state, with no access check.
pub(crate) async fn item(state: &AppState, id: Uuid) -> AppResult<Item> {
    let row = sqlx::query(&format!("SELECT {ITEM_COLUMNS} FROM media WHERE id=$1"))
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    from_row(&row)
}

/// The records of `ids` that exist, whatever their state, with no access check.
pub(crate) async fn items(state: &AppState, ids: &[Uuid]) -> AppResult<Vec<Item>> {
    sqlx::query(&format!(
        "SELECT {ITEM_COLUMNS} FROM media WHERE id=ANY($1)"
    ))
    .bind(ids)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(from_row)
    .collect()
}

fn from_row(row: &sqlx::postgres::PgRow) -> AppResult<Item> {
    let id: Uuid = row.get("id");
    let object = |column: &str| -> AppResult<Option<ObjectRef>> {
        row.get::<Option<serde_json::Value>, _>(column)
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| anyhow::Error::from(error).into())
    };
    let media_type = MediaType::parse(row.get("media_type"))
        .ok_or_else(|| anyhow::anyhow!("media {id} has an unknown media type"))?;
    Ok(Item {
        id,
        org: row.get("org_id"),
        project: row.get("project_id"),
        uploader: row.get("uploader_id"),
        kind: media_type.kind(),
        media_type,
        size: row.get("size"),
        sha256: row.get("sha256"),
        width: row.get("width"),
        height: row.get("height"),
        caption: row.get("caption"),
        poster: row.get("poster_id"),
        state: match row.get::<&str, _>("state") {
            "ready" => State::Ready,
            "deleted" => State::Deleted,
            _ => State::Uploading,
        },
        created_at: row.get("created_at"),
        ready_at: row.get("ready_at"),
        object: object("object")?,
        preview_object: object("preview_object")?,
    })
}
