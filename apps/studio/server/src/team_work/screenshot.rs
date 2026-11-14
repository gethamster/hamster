//! The thread's walkthrough: the captioned PNGs a Delivery thread's agent chose to show its change.
//!
//! `delivery_run` sends one item with `team.delivery_screenshot` (`save_item`); a delivery
//! agent is not permitted `team.screenshot` (`save`). An item has its place (`index`,
//! 0 to 7), a plain-text `caption`, and `side` when it is half of a Before / After pair. Studio
//! stores the bytes in knowledge object storage and keeps one `thread.screenshot` audit event
//! per item, like `thread.start_image`; a later item at the same index of the same sandbox
//! generation replaces it (a retake). A member who can read the thread fetches
//! `/api/v1/threads/{id}/screenshots/{screenshot}`, and an assistant reading a delivered thread
//! gets the newest generation's images, each with its caption (`walkthrough`).
use super::*;
use crate::{
    auth::CurrentUser,
    knowledge_files::{Storage, storage::ObjectRef},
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

mod jpeg;
mod pull_request;
pub(super) use pull_request::publish;

/// The Studio path that serves one screenshot.
pub(crate) fn path(thread: Uuid, id: Uuid) -> String {
    format!("/api/v1/threads/{thread}/screenshots/{id}")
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
    // An agent from before walkthrough items sends `{label}` instead of an item: thread images
    // roll out separately from Studio, so those agents still run. Its label becomes the item
    // migration 0111 made of the same label: before at index 0, after at index 1.
    if let Some(label) = args.get("label") {
        let (index, caption, side) = match label.as_str() {
            Some("before") => (0, "The base commit", "before"),
            Some("after") => (1, "The final commit", "after"),
            _ => return Err(AppError::Invalid("Set label to before or after.".into())),
        };
        return Ok(Shot {
            index,
            caption,
            side: Some(side),
            operation,
            png: png(args)?,
        });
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

/// Stores one item of the current generation's walkthrough, replacing any earlier one at its
/// index. Only [`save_item`] (`team.delivery_screenshot`) reaches it. `native` still sends
/// `team.screenshot` here with the `{label}` shape (`arguments`), but no caller holds that
/// capability: `minion_permits` and `scope` withhold it.
pub(super) async fn save(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    let Shot {
        index,
        caption,
        side,
        operation,
        png,
    } = arguments(args)?;
    if let Some(found) = recorded(&state.pool, binding, operation).await? {
        let (data, at) = replay(found, index)?;
        return Ok(json!({"screenshot": item(binding.thread, data, at)}));
    }
    // The upload runs outside the thread lock. Its key names the generation and index, so a
    // retake or a racing retry leaves only a non-current version of the same key, never a new
    // key; each record pins the exact version it stored.
    let size = png.len();
    let object = Storage::configured()?
        .put(
            &format!(
                "threads/{}/screenshots/{}-{index}",
                binding.thread, binding.generation
            ),
            png,
        )
        .await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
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
    let (data, at) = match recorded(&mut *tx, binding, operation).await? {
        Some(found) => replay(found, index)?,
        None => {
            let mut data = json!({"id":Uuid::new_v4(),"index":index,"kind":"image",
                "caption":caption,"operationId":operation,"size":size,"sha256":object.sha256(),
                "sandboxId":binding.sandbox_name,"generation":binding.generation,
                "object":object});
            if let Some(side) = side {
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
            (data, at)
        }
    };
    tx.commit().await?;
    Ok(json!({"screenshot": item(binding.thread, data, at)}))
}

/// `team.delivery_screenshot`: [`save`] for the item shape only. `delivery_run` never sends a
/// label, and a label skips the index, kind, caption and side checks.
pub(super) async fn save_item(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    item_only(args)?;
    save(state, context, binding, args).await
}

fn item_only(args: &Value) -> AppResult<()> {
    if args.get("label").is_some() {
        return Err(AppError::Invalid(
            "Send an item with index, kind and caption; this operation takes no label.".into(),
        ));
    }
    Ok(())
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

/// Each generation's walkthrough as stored: the newest item at each index, by generation, then
/// index.
async fn current(
    state: &AppState,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<(Value, chrono::DateTime<chrono::Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT data,created_at FROM (SELECT DISTINCT ON ((data->>'generation')::bigint,(data->>'index')::int) data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY (data->>'generation')::bigint,(data->>'index')::int,id DESC) items ORDER BY (data->>'generation')::bigint,(data->>'index')::int",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .fetch_all(&state.pool)
    .await?)
}

/// The thread's walkthroughs: each generation's current items, oldest generation first, each in
/// index order.
pub(super) async fn list(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Value>> {
    Ok(current(state, org, thread)
        .await?
        .into_iter()
        .map(|(data, at)| item(thread, data, at))
        .collect())
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/threads/{id}/screenshots/{screenshot}",
        get(download),
    )
}

/// The stored PNG, for a member who can read the thread. Anyone else gets 404.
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
    let bytes = Storage::configured()?.read(&object).await?;
    // Studio's API boundary adds `nosniff` and `no-store` to every /api/ response.
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    Ok(response)
}

/// The newest sandbox generation's walkthrough items that can be read, in index order, each
/// as its record and PNG. An item that can't be read is left out.
async fn newest(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<(Value, Vec<u8>)>> {
    let mut items: Vec<Value> = current(state, org, thread)
        .await?
        .into_iter()
        .map(|(data, _)| data)
        .collect();
    let Some(generation) = items.last().map(|item| item["generation"].clone()) else {
        return Ok(Vec::new());
    };
    items.retain(|item| item["generation"] == generation);
    let storage = Storage::configured()?;
    let mut images = Vec::with_capacity(items.len());
    for item in items {
        let object: ObjectRef =
            serde_json::from_value(item["object"].clone()).map_err(anyhow::Error::from)?;
        match storage.read(&object).await {
            Ok(png) => images.push((item, png)),
            Err(error) => {
                tracing::warn!(%thread, index = %item["index"], ?error, "A walkthrough image can't be read")
            }
        }
    }
    Ok(images)
}

/// One walkthrough image for an agent host: its caption (as `shown`), its side of a
/// before-and-after pair when it has one, and the JPEG.
pub(crate) struct Walkthrough {
    pub(crate) caption: String,
    pub(crate) side: Option<String>,
    pub(crate) jpeg: Vec<u8>,
}

/// The newest sandbox generation's walkthrough for a member who can read the thread, each
/// item as a JPEG that fits its share of a tool result, in order. An item that can't be read,
/// decoded or fitted is left out. Anyone else gets 404.
pub(crate) async fn walkthrough(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Walkthrough>> {
    state
        .authz
        .check(actor, org, thread, "read")
        .await
        .map_err(|_| AppError::NotFound)?;
    let items = newest(state, org, thread).await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let share = jpeg::BUDGET / items.len();
    Ok(tokio::task::spawn_blocking(move || {
        let mut images = Vec::with_capacity(items.len());
        for (item, png) in items {
            if let Some(jpeg) = jpeg::fit(&png, share)? {
                images.push(Walkthrough {
                    caption: shown(&item),
                    side: item["side"].as_str().map(str::to_owned),
                    jpeg,
                });
            }
        }
        image::ImageResult::Ok(images)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(anyhow::Error::from)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            json!({"operationId":"s","label":"before","data":""}),
            json!({"operationId":"s","label":"during",
                "data":base64::engine::general_purpose::STANDARD.encode(PNG)}),
        ] {
            assert!(arguments(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_agent_from_before_walkthrough_items_still_sends_its_label() {
        // The shape of #804's `thread_screenshot`, which agents on older thread images send.
        for (label, index, caption) in [
            ("before", 0, "The base commit"),
            ("after", 1, "The final commit"),
        ] {
            let args = json!({"operationId":"shot-1","label":label,
                "data":base64::engine::general_purpose::STANDARD.encode(PNG)});
            let shot = arguments(&args).unwrap();
            assert_eq!(
                (
                    shot.index,
                    shot.caption,
                    shot.side,
                    shot.operation,
                    shot.png.as_slice()
                ),
                (index, caption, Some(label), "shot-1", PNG)
            );
        }
    }

    #[test]
    fn the_delivery_operation_takes_only_the_item_shape() {
        let label = json!({"operationId":"shot-1","label":"after",
            "data":base64::engine::general_purpose::STANDARD.encode(PNG)});
        assert!(matches!(item_only(&label), Err(AppError::Invalid(message))
                if message == "Send an item with index, kind and caption; this operation takes no label."),);
        // `arguments` still reads the label shape (see the test above); only `team.screenshot`,
        // which no caller holds, would send it.
        assert!(arguments(&label).is_ok());
        assert!(item_only(&shot(0, PNG)).is_ok());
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
