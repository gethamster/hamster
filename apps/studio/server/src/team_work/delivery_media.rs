//! Media from and for a delivery sandbox (accepted decision 622a0587, sections 4.3.3 and 5.3).
//!
//! `team.media` sends larger images and video from the sandbox in parts of at most
//! [`PART_BYTES`] over the existing agent-to-Studio channel, so the sandbox needs no new
//! network host and no Studio credential. It also reads the thread's media, which the
//! sandbox places read-only at `/sandbox/media`.
//!
//! Upload, by the delivery's member, onto the thread:
//!
//! 1. `begin` with an `operationId`, the file's `mediaType`, `size`, `sha256`, a `caption`,
//!    and an optional `side`, `pair` and `posterId` (a video's poster or an HTML page's
//!    picture). With `picture: true` the item goes on no target: it is a picture to name as
//!    an HTML page's `posterId` next (decision 8ca7f39e). The item's id derives from the thread
//!    and the operation, so a retry finds the item it made. Returns the item, `partBytes`,
//!    the number of `parts` and the indexes already `received`.
//! 2. `part` with the `mediaId`, an `index` and base64 `data`: every part is `partBytes`
//!    long except the last. Each part is stored as its own object and recorded as a
//!    `media.part` audit event; a part sent again replaces the earlier one.
//! 3. `finish` with the `mediaId`: the parts are joined and checked like any upload
//!    (`media::finish`), the item becomes ready, and the part objects are deleted.
//!
//! Read, for the delivery's member, of the thread's media and its changes' evidence:
//! `layout` plans `/sandbox/media` and `read` returns one item file's part. The thread owner
//! reads the same at generation boot through its lifecycle actions `thread_media` and
//! `thread_media_part` ([`owner_layout`], [`owner_part`]).
use super::minion;
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
    knowledge_files::{Storage, storage::ObjectRef},
    media::{
        self, Item, NewMedia, Side, Source, State, Target, TargetRef,
        layout::{self, Part, Scope},
    },
};
use base64::Engine;
use serde_json::{Value, json};
use uuid::Uuid;

/// Raw bytes in one uploaded part: its base64 stays inside the agent's 2 MiB request.
pub(crate) const PART_BYTES: usize = 1 << 20;
const PART_ACTION: &str = "media.part";

/// The targets a delivery sandbox's media come from: the thread and its Our Git changes.
async fn targets(state: &AppState, thread: Uuid) -> AppResult<Vec<TargetRef>> {
    let submissions: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM source_submissions WHERE thread_id=$1 ORDER BY id")
            .bind(thread)
            .fetch_all(&state.pool)
            .await?;
    let mut targets = vec![TargetRef::Thread(thread)];
    targets.extend(
        submissions
            .into_iter()
            .map(|id| TargetRef::Change(format!("submission:{id}"))),
    );
    Ok(targets)
}

/// The thread's org, project and the member its delivery acts for.
async fn work(state: &AppState, thread: Uuid) -> AppResult<(Uuid, Uuid, Uuid)> {
    sqlx::query_as("SELECT org_id,project_id,actor_id FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)
}

/// The plan of `/sandbox/media` for the thread's member, from the records alone.
async fn plan(state: &AppState, thread: Uuid) -> AppResult<Value> {
    let (org, project, actor) = work(state, thread).await?;
    let scope = Scope::Targets(targets(state, thread).await?);
    let planned = layout::layout(state, &[actor], org, project, &scope, layout::BUDGET).await?;
    Ok(serde_json::to_value(planned).map_err(anyhow::Error::from)?)
}

/// One part of an item file the thread's layout places, read for the thread's member.
async fn file_part(state: &AppState, thread: Uuid, args: &Value) -> AppResult<Value> {
    let (_, project, actor) = work(state, thread).await?;
    let media = media_id(args)?;
    let rendition: Part = serde_json::from_value(args["rendition"].clone())
        .map_err(|_| AppError::Invalid("Set rendition to original or preview.".into()))?;
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let item = media::item(state, media).await?;
    let targets: Vec<String> = targets(state, thread)
        .await?
        .iter()
        .map(ToString::to_string)
        .collect();
    let shown: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_attachments WHERE media_id=$1 AND removed_at IS NULL AND target_kind||':'||target_id=ANY($2))",
    )
    .bind(media)
    .bind(&targets)
    .fetch_one(&state.pool)
    .await?;
    // A video's preview is its poster's, read through the video.
    if item.project != project || !shown {
        return Err(AppError::NotFound);
    }
    layout::part(state, &[actor], media, rendition, offset).await
}

/// `thread_media`: the thread owner plans `/sandbox/media` when a generation boots.
pub(crate) async fn owner_layout(state: &AppState, thread: Uuid) -> AppResult<Value> {
    plan(state, thread).await
}

/// `thread_media_part`: one part of an item file, for the thread owner's boot placement.
pub(crate) async fn owner_part(state: &AppState, thread: Uuid, args: &Value) -> AppResult<Value> {
    file_part(state, thread, args).await
}

fn media_id(args: &Value) -> AppResult<Uuid> {
    args["mediaId"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| AppError::Invalid("Name the item by its mediaId.".into()))
}

/// The item a `begin` with `operation` makes for `thread`.
fn item_id(thread: Uuid, operation: &str) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("team.media:{thread}:{operation}").as_bytes(),
    )
}

fn parts(size: i64) -> u64 {
    (size.max(0) as u64).div_ceil(PART_BYTES as u64)
}

/// The newest stored object of each part of `media`, by index.
async fn stored_parts(state: &AppState, item: &Item) -> AppResult<Vec<(u64, ObjectRef)>> {
    let rows: Vec<(Value,)> = sqlx::query_as(
        "SELECT DISTINCT ON ((data->>'index')::bigint) data FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY (data->>'index')::bigint,id DESC",
    )
    .bind(item.org)
    .bind(item.id)
    .bind(PART_ACTION)
    .fetch_all(&state.pool)
    .await?;
    rows.into_iter()
        .map(|(data,)| {
            let index = data["index"].as_u64().unwrap_or(u64::MAX);
            let object = serde_json::from_value(data["object"].clone())
                .map_err(|error| AppError::from(anyhow::Error::from(error)))?;
            Ok((index, object))
        })
        .collect()
}

/// Every object stored for `media`'s parts, including replaced ones.
async fn every_part(state: &AppState, org: Uuid, media: Uuid) -> AppResult<Vec<ObjectRef>> {
    let rows: Vec<(Value,)> = sqlx::query_as(
        "SELECT data->'object' FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3",
    )
    .bind(org)
    .bind(media)
    .bind(PART_ACTION)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(object,)| serde_json::from_value(object).ok())
        .collect())
}

/// Deletes every stored part of `media`. The media sweeper calls it for an upload that
/// never finished; a finished upload calls it itself.
pub(crate) async fn purge_parts(state: &AppState, org: Uuid, media: Uuid) -> AppResult<()> {
    let objects = every_part(state, org, media).await?;
    if objects.is_empty() {
        return Ok(());
    }
    let storage = Storage::configured()?;
    for object in &objects {
        storage.purge(object).await?;
    }
    Ok(())
}

/// What the sandbox sees of an item it uploads: its record, the part size and count, and
/// the parts Studio holds.
async fn upload_state(state: &AppState, item: Item) -> AppResult<Value> {
    let received: Vec<u64> = match item.state {
        State::Uploading => stored_parts(state, &item)
            .await?
            .into_iter()
            .map(|(index, _)| index)
            .collect(),
        _ => Vec::new(),
    };
    Ok(json!({
        "mediaId": item.id,
        "state": item.state,
        "partBytes": PART_BYTES,
        "parts": parts(item.size),
        "received": received,
        "media": item,
    }))
}

/// The delivery's own item, still in its project.
async fn own(state: &AppState, binding: &minion::Binding, media: Uuid) -> AppResult<Item> {
    let item = media::item(state, media).await?;
    if item.uploader != binding.actor || item.org != binding.org || item.state == State::Deleted {
        return Err(AppError::NotFound);
    }
    Ok(item)
}

async fn begin(state: &AppState, binding: &minion::Binding, args: &Value) -> AppResult<Value> {
    let operation = args["operationId"]
        .as_str()
        .filter(|op| !op.trim().is_empty() && op.len() <= 128)
        .ok_or_else(|| {
            AppError::Invalid("Provide an operationId of 1 to 128 characters.".into())
        })?;
    let (_, project, _) = work(state, binding.thread).await?;
    let mut target = Target::new(TargetRef::Thread(binding.thread), Source::Upload);
    if let Some(side) = args["side"].as_str() {
        target.side = Some(Side::parse(side)?);
    }
    target.pair = args["pair"].as_str().map(str::to_owned);
    // A picture for an HTML page (`picture: true`) goes on no target: it shows only as that
    // page's still, and lives while the page lives.
    let picture = args["picture"].as_bool().unwrap_or(false);
    if picture && (target.side.is_some() || target.pair.is_some()) {
        return Err(AppError::Invalid(
            "A picture goes on no target, so it takes no side or pair. Put them on its page."
                .into(),
        ));
    }
    let poster = match args["posterId"].as_str() {
        Some(poster) => Some(
            poster
                .parse::<Uuid>()
                .map_err(|_| AppError::Invalid("Name the poster by its mediaId.".into()))?,
        ),
        None => None,
    };
    let text = |name: &str| args[name].as_str().unwrap_or_default().to_owned();
    let new = NewMedia {
        org: binding.org,
        project,
        uploader: binding.actor,
        media_type: text("mediaType"),
        size: args["size"].as_u64().unwrap_or(0),
        sha256: text("sha256"),
        caption: text("caption"),
        poster,
        targets: if picture { Vec::new() } else { vec![target] },
    };
    let id = item_id(binding.thread, operation);
    let item = match media::create_with_id(state, id, new.clone()).await {
        Ok(item) => item,
        // A retry of the same operation: the item it made, when it declares the same file.
        Err(AppError::Conflict(_)) => {
            let item = own(state, binding, id).await?;
            if item.size != new.size as i64 || item.sha256 != new.sha256.to_ascii_lowercase() {
                return Err(AppError::Conflict(
                    "This operationId already sent another file. Use a new operationId.".into(),
                ));
            }
            item
        }
        Err(error) => return Err(error),
    };
    upload_state(state, item).await
}

async fn part(state: &AppState, binding: &minion::Binding, args: &Value) -> AppResult<Value> {
    let item = own(state, binding, media_id(args)?).await?;
    if item.state != State::Uploading {
        return Err(AppError::Conflict("This item is already uploaded.".into()));
    }
    let count = parts(item.size);
    let index = args["index"]
        .as_u64()
        .filter(|index| *index < count)
        .ok_or_else(|| {
            AppError::Invalid(format!(
                "Send a part index from 0 to {}.",
                count.saturating_sub(1)
            ))
        })?;
    let expected = if index + 1 == count {
        item.size as usize - PART_BYTES * index as usize
    } else {
        PART_BYTES
    };
    let bytes = args["data"]
        .as_str()
        .filter(|data| data.len() <= PART_BYTES.div_ceil(3) * 4)
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        .filter(|bytes| bytes.len() == expected)
        .ok_or_else(|| {
            AppError::Invalid(format!(
                "Part {index} must be {expected} bytes, sent as base64 data."
            ))
        })?;
    let object = Storage::configured()?
        .put(
            &format!(
                "media/{}/{}/{}-part-{index}",
                item.org, item.project, item.id
            ),
            bytes,
        )
        .await?;
    sqlx::query(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,$3,$4)",
    )
    .bind(item.org)
    .bind(item.id)
    .bind(PART_ACTION)
    .bind(json!({"mediaId": item.id, "index": index, "threadId": binding.thread,
        "generation": binding.generation, "object": object}))
    .execute(&state.pool)
    .await?;
    upload_state(state, item).await
}

async fn finish(state: &AppState, binding: &minion::Binding, args: &Value) -> AppResult<Value> {
    let item = own(state, binding, media_id(args)?).await?;
    if item.state == State::Ready {
        return upload_state(state, item).await;
    }
    let stored = stored_parts(state, &item).await?;
    let count = parts(item.size);
    let missing: Vec<u64> = (0..count)
        .filter(|index| !stored.iter().any(|(stored, _)| stored == index))
        .collect();
    if !missing.is_empty() {
        return Err(AppError::Invalid(format!(
            "Studio does not have parts {missing:?} yet. Send them, then finish again."
        )));
    }
    let storage = Storage::configured()?;
    let mut bytes = Vec::with_capacity(item.size as usize);
    for (_, object) in &stored {
        bytes.extend(storage.read(object).await?);
    }
    let ready = match media::finish(state, item.id, binding.actor, bytes).await {
        Ok(ready) => ready,
        // A racing finish made it ready first.
        Err(AppError::Conflict(_)) => own(state, binding, item.id).await?,
        Err(error) => return Err(error),
    };
    if let Err(error) = purge_parts(state, ready.org, ready.id).await {
        // The sweeper never sees a ready item's parts again; they cost space, not access.
        tracing::warn!(media = %ready.id, %error, "Uploaded media parts were not deleted");
    }
    upload_state(state, ready).await
}

/// `team.media`, from a delivery sandbox's current generation.
pub(super) async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    if binding.actor != context.actor_id {
        return Err(AppError::Forbidden);
    }
    act(state, binding, args).await
}

/// One `team.media` action for the generation `binding` names.
pub(crate) async fn act(
    state: &AppState,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    match args["action"].as_str().unwrap_or_default() {
        "begin" => begin(state, binding, args).await,
        "part" => part(state, binding, args).await,
        "finish" => finish(state, binding, args).await,
        "layout" => plan(state, binding.thread).await,
        "read" => file_part(state, binding.thread, args).await,
        _ => Err(AppError::Invalid(
            "Set action to begin, part, finish, layout or read.".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_operation_names_one_item_per_thread() {
        let thread = Uuid::new_v4();
        assert_eq!(item_id(thread, "a"), item_id(thread, "a"));
        assert_ne!(item_id(thread, "a"), item_id(thread, "b"));
        assert_ne!(item_id(thread, "a"), item_id(Uuid::new_v4(), "a"));
    }

    #[test]
    fn parts_cover_the_file() {
        assert_eq!(parts(1), 1);
        assert_eq!(parts(PART_BYTES as i64), 1);
        assert_eq!(parts(PART_BYTES as i64 + 1), 2);
        assert_eq!(parts(50 << 20), 50);
    }
}
