//! The thread's walkthrough: the captioned PNGs a Delivery thread's agent chose to show its change.
//!
//! `delivery_run` sends one item with `team.delivery_screenshot` (`save`). An item has its
//! place (`index`, 0 to 7), a plain-text `caption`, and `side` when it is half of a Before /
//! After pair. The operation's shape never changes, so delivery sandboxes already running keep
//! working.
//!
//! Each item is a media item (accepted decision 622a0587, section 4.3) attached to the thread
//! with source `walkthrough`, its sandbox generation and index on the attachment, and to the
//! thread's open Our Git change; a change raised later gets the thread's walkthrough items
//! then (`to_change`). A later item at the same index of the same generation replaces it (a
//! retake): the item it replaces is detached. One `thread.screenshot` audit event per item
//! records the operation, so a retry gets the item it stored.
//!
//! Before media, the audit event was the item itself and pinned the stored PNG. Reads accept
//! both forms side by side (`items`), and `backfill` moves those items into media under their
//! old ids, so every link keeps working. A member who can read the thread fetches
//! `/api/v1/threads/{id}/screenshots/{screenshot}`, and an assistant reading a delivered thread
//! gets the newest generation's images, each with its caption (`walkthrough`).
use super::*;
use crate::{
    auth::CurrentUser,
    knowledge_files::{Storage, storage::ObjectRef},
    media,
};
use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::Engine;

const ACTION: &str = "thread.screenshot";
/// One PNG; its base64 request stays inside the 2 MiB body and relay limits.
pub(crate) const MAX_BYTES: usize = 1024 * 1024;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// A generation's walkthrough holds at most this many items, at the indexes below it.
const ITEMS: u64 = 8;
/// A caption's length, in characters.
const CAPTION: usize = 200;
const SIDES: [&str; 2] = ["before", "after"];

mod backfill;
mod items;
pub(crate) mod jpeg;
mod pull_request;
#[cfg(test)]
mod store_tests;
pub(crate) use backfill::backfill;
pub(super) use pull_request::publish;

/// The Studio path that serves one screenshot.
pub(crate) fn path(thread: Uuid, id: Uuid) -> String {
    format!("/api/v1/threads/{thread}/screenshots/{id}")
}

/// Whether a walkthrough event that never moved into media pins the stored version `object`.
pub(crate) async fn records(state: &AppState, org: Uuid, object: &Value) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM audit_events e WHERE e.org_id=$1 AND e.action=$2 AND e.data->'object'=$3 AND NOT EXISTS(SELECT 1 FROM media m WHERE m.id::text=e.data->>'id'))",
    )
    .bind(org)
    .bind(ACTION)
    .bind(object)
    .fetch_one(&state.pool)
    .await?)
}

/// Validated `team.delivery_screenshot` arguments.
struct Shot<'a> {
    index: u64,
    caption: &'a str,
    side: Option<&'a str>,
    operation: &'a str,
    png: Vec<u8>,
}

fn arguments(args: &Value) -> AppResult<Shot<'_>> {
    let operation = text(args, "operationId", 128)?;
    // An agent from before walkthrough items sent `{label}` with a tool Studio no longer offers.
    if args.get("label").is_some() {
        return Err(AppError::Invalid(
            "Send an item with index, kind and caption; this operation takes no label.".into(),
        ));
    }
    let index = args["index"]
        .as_u64()
        .filter(|index| *index < ITEMS)
        .ok_or_else(|| AppError::Invalid("Place the item at an index from 0 to 7.".into()))?;
    if args["kind"] != "image" {
        return Err(AppError::Invalid("Send an image item.".into()));
    }
    // Agent text that every surface escapes; one line, so it never reads as markup or more items.
    let caption = args["caption"]
        .as_str()
        .filter(|caption| {
            !caption.trim().is_empty()
                && caption.chars().count() <= CAPTION
                && !caption.chars().any(char::is_control)
        })
        .ok_or_else(|| {
            AppError::Invalid(
                "Caption the item with one line of plain text, at most 200 characters.".into(),
            )
        })?;
    let side = match &args["side"] {
        Value::Null => None,
        side => Some(
            side.as_str()
                .filter(|side| SIDES.contains(side))
                .ok_or_else(|| {
                    AppError::Invalid("Set side to before or after, or leave it out.".into())
                })?,
        ),
    };
    Ok(Shot {
        index,
        caption,
        side,
        operation,
        png: png(args)?,
    })
}

/// The item's PNG: base64 `data` decoding to a PNG of at most [`MAX_BYTES`].
fn png(args: &Value) -> AppResult<Vec<u8>> {
    let png = args["data"]
        .as_str()
        .filter(|data| data.len() <= MAX_BYTES.div_ceil(3) * 4)
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        .filter(|png| png.len() <= MAX_BYTES)
        .ok_or_else(|| AppError::Invalid("Send a PNG of at most 1 MiB.".into()))?;
    if !png.starts_with(PNG) {
        return Err(AppError::Invalid("Send a PNG image.".into()));
    }
    Ok(png)
}

/// The generation's item that `operation` recorded, if any.
async fn recorded<'e>(
    db: impl sqlx::PgExecutor<'e>,
    binding: &minion::Binding,
    operation: &str,
) -> AppResult<Option<(Value, chrono::DateTime<chrono::Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND data->>'operationId'=$5 ORDER BY id LIMIT 1",
    )
    .bind(binding.org)
    .bind(binding.thread)
    .bind(ACTION)
    .bind(binding.generation)
    .bind(operation)
    .fetch_optional(db)
    .await?)
}

/// A retry gets the item it stored; the same operation for another index is refused.
fn replay(
    found: (Value, chrono::DateTime<chrono::Utc>),
    index: u64,
) -> AppResult<(Value, chrono::DateTime<chrono::Utc>)> {
    if found.0["index"] != index {
        return Err(AppError::Conflict(format!(
            "This operationId already sent walkthrough item {}.",
            found.0["index"]
        )));
    }
    Ok(found)
}

/// The pair key of a walkthrough item's media attachment: a Before at an index pairs with the
/// After at the next index, as the thread page and the pull request show them. An After pairs
/// only when the item before it (`previous`, its side) is a Before.
pub(crate) fn pair(
    generation: i64,
    index: u64,
    side: Option<media::Side>,
    previous: Option<&str>,
) -> Option<String> {
    let first = match side? {
        media::Side::Before => index,
        media::Side::After if previous == Some("before") => index.checked_sub(1)?,
        media::Side::After => return None,
    };
    Some(format!("walkthrough-{generation}-{first}"))
}

/// The attachment of a walkthrough item at `index` of `generation` to `target`.
pub(crate) fn placed(
    target: media::TargetRef,
    (generation, index): (i64, u64),
    side: Option<media::Side>,
    pair: Option<String>,
) -> media::Target {
    media::Target {
        side,
        pair,
        walkthrough: Some((generation, index as u8)),
        ..media::Target::new(target, media::Source::Walkthrough)
    }
}

/// `team.delivery_screenshot`: stores one item of the current generation's walkthrough as a
/// media item, replacing any earlier one at its index.
pub(super) async fn save(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    let mut shot = arguments(args)?;
    if let Some(found) = recorded(&state.pool, binding, shot.operation).await? {
        let (data, at) = replay(found, shot.index)?;
        return Ok(json!({"screenshot": item(binding.thread, data, at)}));
    }
    let project: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread'",
    )
    .bind(binding.thread)
    .bind(binding.org)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let side = shot.side.map(media::Side::parse).transpose()?;
    let previous = items::current(state, binding.org, binding.thread)
        .await?
        .into_iter()
        .find(|entry| {
            entry.data["generation"] == binding.generation
                && entry.data["index"].as_u64().map(|index| index + 1) == Some(shot.index)
        })
        .and_then(|entry| entry.data["side"].as_str().map(str::to_owned));
    let target = placed(
        media::TargetRef::Thread(binding.thread),
        (binding.generation, shot.index),
        side,
        pair(binding.generation, shot.index, side, previous.as_deref()),
    );
    // The upload runs outside the thread lock. A racing retry or a failure after it leaves an
    // item that `discard` detaches; an upload that never finished is swept within an hour.
    let size = shot.png.len();
    let created = media::create(
        state,
        media::NewMedia {
            org: binding.org,
            project: project.ok_or(AppError::NotFound)?,
            uploader: binding.actor,
            media_type: "image/png".into(),
            size: size as u64,
            sha256: crate::knowledge_files::digest(&shot.png),
            caption: shot.caption.to_owned(),
            poster: None,
            targets: vec![target.clone()],
        },
    )
    .await?;
    let ready = media::finish(
        state,
        created.id,
        binding.actor,
        std::mem::take(&mut shot.png),
    )
    .await?;
    let saved = record(state, context, binding, &shot, &ready).await;
    match saved {
        Ok((data, at, true)) => {
            to_open_changes(state, binding.actor, binding.thread, ready.id, &target).await;
            Ok(json!({"screenshot": item(binding.thread, data, at)}))
        }
        Ok((data, at, false)) => {
            discard(state, binding.actor, ready.id).await;
            Ok(json!({"screenshot": item(binding.thread, data, at)}))
        }
        Err(error) => {
            discard(state, binding.actor, ready.id).await;
            Err(error)
        }
    }
}

/// Records the operation for `ready` under the thread lock and detaches the item it replaces.
/// A racing retry that recorded first wins: its item is returned with `false`.
async fn record(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    shot: &Shot<'_>,
    ready: &media::Item,
) -> AppResult<(Value, chrono::DateTime<chrono::Utc>, bool)> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .sharing_revision()
        .check_in_tx(
            &mut tx,
            context.actor_id,
            context.organization_id,
            binding.thread,
            "execute",
        )
        .await?;
    sqlx::query("SELECT state FROM team_work WHERE thread_id=$1 FOR UPDATE")
        .bind(binding.thread)
        .fetch_one(&mut *tx)
        .await?;
    if let Some(found) = recorded(&mut *tx, binding, shot.operation).await? {
        let (data, at) = replay(found, shot.index)?;
        return Ok((data, at, false));
    }
    // The record keeps the pre-media shape, stored version included, so a Studio of an
    // earlier release still reads it while releases are mixed.
    let mut data = json!({"id":ready.id,"index":shot.index,"kind":"image",
        "caption":shot.caption,"operationId":shot.operation,"size":ready.size,"sha256":ready.sha256,
        "sandboxId":binding.sandbox_name,"generation":binding.generation,
        "object":ready.object});
    if let Some(side) = shot.side {
        data["side"] = json!(side);
    }
    let at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,$3,$4) RETURNING created_at",
    )
    .bind(binding.org)
    .bind(binding.thread)
    .bind(ACTION)
    .bind(&data)
    .fetch_one(&mut *tx)
    .await?;
    // Chosen under the lock, so a later retake at this index is never among them. Detached after
    // it, as that takes connections of its own; until then this newest item already reads as
    // the current one.
    let replaced: Vec<Uuid> = items::placed_media(&mut *tx, binding.thread)
        .await?
        .into_iter()
        .filter(|placed| {
            placed.media != ready.id
                && placed.generation == binding.generation
                && placed.index == shot.index as i64
        })
        .map(|placed| placed.media)
        .collect();
    tx.commit().await?;
    for media in replaced {
        discard(state, binding.actor, media).await;
    }
    Ok((data, at, true))
}

/// Detaches `media` from everything it is attached to. A failure is logged: a retake reads
/// as the newest item at its place either way.
async fn discard(state: &AppState, actor: Uuid, media: Uuid) {
    let attachments = match media::attachments(state, media).await {
        Ok(attachments) => attachments,
        Err(error) => {
            tracing::warn!(%media, %error, "A replaced walkthrough item could not be read");
            return;
        }
    };
    for attachment in attachments {
        if let Err(error) = media::detach(state, actor, attachment.id).await {
            tracing::warn!(%media, %error, "A replaced walkthrough item could not be detached");
        }
    }
}

/// Attaches a new item to the thread's open Our Git changes.
async fn to_open_changes(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    media: Uuid,
    target: &media::Target,
) {
    let open: Vec<Uuid> = match sqlx::query_scalar(
        "SELECT id FROM source_submissions WHERE thread_id=$1 AND state IN ('pending','held','approved') ORDER BY created_at",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await
    {
        Ok(open) => open,
        Err(error) => {
            tracing::warn!(%thread, %error, "The thread's changes could not be read for its walkthrough");
            return;
        }
    };
    for submission in open {
        let change = media::Target {
            target: media::TargetRef::Change(format!("submission:{submission}")),
            ..target.clone()
        };
        if let Err(error) = media::attach(state, actor, media, change).await {
            tracing::warn!(%thread, %submission, %error, "A walkthrough item could not be attached to the thread's change");
        }
    }
}

/// Attaches the thread's current walkthrough items to `change`, as `actor`, or as each item's
/// uploader when `actor` is None. Attaching an item twice keeps its first attachment. A
/// failure is logged and never stops the caller.
pub(crate) async fn to_change(
    state: &AppState,
    actor: Option<Uuid>,
    thread: Uuid,
    change: media::TargetRef,
    head_sha: Option<&str>,
) {
    let placed = match items::placed_media(&state.pool, thread).await {
        Ok(placed) => placed,
        Err(error) => {
            tracing::warn!(%thread, %error, "The thread's walkthrough could not be read for its change");
            return;
        }
    };
    for item in placed {
        let side = item
            .side
            .as_deref()
            .and_then(|side| media::Side::parse(side).ok());
        let mut target = placed_target(change.clone(), &item, side);
        target.head_sha = head_sha.map(str::to_owned);
        let actor = actor.unwrap_or(item.uploader);
        if let Err(error) = media::attach(state, actor, item.media, target).await {
            tracing::warn!(%thread, %change, media = %item.media, %error, "A walkthrough item could not be attached to the thread's change");
        }
    }
}

fn placed_target(
    target: media::TargetRef,
    item: &items::Placed,
    side: Option<media::Side>,
) -> media::Target {
    placed(
        target,
        (item.generation, item.index as u64),
        side,
        item.pair.clone(),
    )
}

/// The thread's walkthrough items for its newest Our Git change, raised by `actor`.
pub(crate) async fn to_submission(state: &AppState, actor: Uuid, submission: Uuid) {
    let thread: Option<Uuid> = match sqlx::query_scalar(
        "SELECT thread_id FROM source_submissions WHERE id=$1",
    )
    .bind(submission)
    .fetch_optional(&state.pool)
    .await
    {
        Ok(thread) => thread,
        Err(error) => {
            tracing::warn!(%submission, %error, "A raised change's thread could not be read for its walkthrough");
            return;
        }
    };
    if let Some(thread) = thread {
        to_change(
            state,
            Some(actor),
            thread,
            media::TargetRef::Change(format!("submission:{submission}")),
            None,
        )
        .await;
    }
}

/// An item's caption as the pull request and the assistant show it: a side first, as in
/// "Before · …". The thread page does the same (`walkthrough-line.mjs`).
fn shown(item: &Value) -> String {
    let caption = item["caption"].as_str().unwrap_or_default().trim();
    match item["side"].as_str() {
        Some("before") => format!("Before · {caption}"),
        Some("after") => format!("After · {caption}"),
        _ => caption.to_owned(),
    }
}

/// What the thread shows: never the storage reference.
fn item(thread: Uuid, mut data: Value, at: chrono::DateTime<chrono::Utc>) -> Value {
    if let Some(fields) = data.as_object_mut() {
        fields.remove("object");
    }
    let id = data["id"].as_str().and_then(|id| Uuid::parse_str(id).ok());
    data["at"] = json!(at);
    data["path"] = json!(id.map(|id| path(thread, id)));
    data
}

/// The thread's walkthroughs: each generation's current items, oldest generation first, each in
/// index order.
pub(super) async fn list(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Value>> {
    Ok(items::current(state, org, thread)
        .await?
        .into_iter()
        .map(|entry| item(thread, entry.data, entry.at))
        .collect())
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/threads/{id}/screenshots/{screenshot}",
        get(download),
    )
}

/// The stored PNG, for a member who can read the thread. Anyone else gets 404. An item moved
/// into media is served from media, and only while it is attached to this thread.
pub(super) async fn download(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((thread, screenshot)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let org = crate::workspace::resource_org(&state, thread).await?;
    state
        .authz
        .check(user.user_id, org, thread, "read")
        .await
        .map_err(|_| AppError::NotFound)?;
    let (bytes, media_type) = match items::in_media(&state, thread, screenshot).await? {
        Some(true) => {
            let served =
                media::read(&state, user.user_id, screenshot, media::Rendition::Original).await?;
            (served.bytes, served.media_type)
        }
        Some(false) => return Err(AppError::NotFound),
        None => {
            let data: Value = sqlx::query_scalar(
                "SELECT data FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND data->>'id'=$4",
            )
            .bind(org)
            .bind(thread)
            .bind(ACTION)
            .bind(screenshot.to_string())
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
            let object: ObjectRef =
                serde_json::from_value(data["object"].clone()).map_err(anyhow::Error::from)?;
            (Storage::configured()?.read(&object).await?, "image/png")
        }
    };
    let media_type = walkthrough_type(media_type)?;
    // Studio's API boundary adds `nosniff` and `no-store` to every /api/ response.
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(media_type));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox"),
    );
    Ok(response)
}

/// The type a walkthrough route serves: only an image. Anything else that a screenshot id
/// names (an HTML page moved in under that id) is not served here: it opens only through the
/// media routes, which isolate it.
fn walkthrough_type(media_type: &'static str) -> AppResult<&'static str> {
    if media_type.starts_with("image/") {
        Ok(media_type)
    } else {
        Err(AppError::NotFound)
    }
}

/// The newest sandbox generation's walkthrough items that can be read, in index order, each
/// as its record and PNG. An item that can't be read is left out.
async fn newest(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<(Value, Vec<u8>)>> {
    let mut entries = items::current(state, org, thread).await?;
    let Some(generation) = entries.last().map(|entry| entry.data["generation"].clone()) else {
        return Ok(Vec::new());
    };
    entries.retain(|entry| entry.data["generation"] == generation);
    let storage = Storage::configured()?;
    let mut images = Vec::with_capacity(entries.len());
    for entry in entries {
        match storage.read(&entry.object).await {
            Ok(png) => images.push((entry.data, png)),
            Err(error) => {
                tracing::warn!(%thread, index = %entry.data["index"], ?error, "A walkthrough image can't be read")
            }
        }
    }
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_walkthrough_route_serves_only_images() {
        for image in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
            assert_eq!(walkthrough_type(image).unwrap(), image);
        }
        for other in ["text/html", "video/mp4", "image", ""] {
            assert!(
                matches!(walkthrough_type(other), Err(AppError::NotFound)),
                "{other}"
            );
        }
    }

    fn shot(index: u64, png: &[u8]) -> Value {
        json!({"operationId":"shot-1","index":index,"kind":"image","caption":"The plan picker on a phone",
            "data":base64::engine::general_purpose::STANDARD.encode(png)})
    }

    #[test]
    fn a_walkthrough_item_is_one_captioned_png_up_to_one_mebibyte() {
        let mut png = PNG.to_vec();
        png.resize(MAX_BYTES, 0);
        let args = shot(7, &png);
        let largest = arguments(&args).unwrap();
        assert_eq!(
            (
                largest.index,
                largest.caption,
                largest.side,
                largest.operation,
                largest.png.len()
            ),
            (7, "The plan picker on a phone", None, "shot-1", MAX_BYTES)
        );
        let mut paired = shot(0, PNG);
        paired["side"] = json!("before");
        assert_eq!(arguments(&paired).unwrap().side, Some("before"));
        paired["caption"] = json!("é".repeat(200));
        assert!(arguments(&paired).is_ok(), "200 characters, not bytes");
        png.push(0);
        let with = |key: &str, value: Value| {
            let mut args = shot(0, PNG);
            args[key] = value;
            args
        };
        for bad in [
            shot(0, &png),
            shot(8, PNG),
            shot(0, b"GIF89a"),
            shot(0, b""),
            with("index", json!(-1)),
            with("index", json!(1.5)),
            with("index", json!("0")),
            with("kind", json!("video")),
            with("side", json!("during")),
            with("caption", json!("")),
            with("caption", json!("   ")),
            with("caption", json!("x".repeat(201))),
            with("caption", json!("two\nlines")),
            with("data", json!("not base64")),
            with("operationId", json!("")),
        ] {
            assert!(arguments(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_delivery_operation_takes_only_the_item_shape() {
        // The label of #804's `thread_screenshot`, even beside a whole item.
        let mut label = shot(1, PNG);
        label["label"] = json!("after");
        assert!(matches!(arguments(&label), Err(AppError::Invalid(message))
                if message == "Send an item with index, kind and caption; this operation takes no label."),);
    }

    #[test]
    fn a_before_pairs_with_the_after_at_the_next_index() {
        use media::Side::{After, Before};
        assert_eq!(
            pair(7, 2, Some(Before), None).as_deref(),
            Some("walkthrough-7-2")
        );
        assert_eq!(
            pair(7, 3, Some(After), Some("before")).as_deref(),
            Some("walkthrough-7-2")
        );
        assert_eq!(
            pair(7, 3, Some(After), Some("after")),
            None,
            "an After after an After pairs with nothing"
        );
        assert_eq!(pair(7, 3, Some(After), None), None);
        assert_eq!(pair(7, 0, Some(After), Some("before")), None);
        assert_eq!(pair(7, 4, None, Some("before")), None);
        let longest = pair(i64::MAX, 7, Some(Before), None).unwrap();
        assert!(
            longest.len() <= 40,
            "a pair key holds at most 40 characters: {longest}"
        );
    }

    #[test]
    fn the_thread_never_sees_the_storage_reference() {
        let thread = Uuid::new_v4();
        let id = Uuid::new_v4();
        let shown = item(
            thread,
            json!({"id":id,"index":0,"object":{"key":"threads/x"}}),
            chrono::Utc::now(),
        );
        assert!(shown.get("object").is_none());
        assert_eq!(shown["path"], path(thread, id));
    }
}
