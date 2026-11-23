//! Creating an item and finishing its upload: the bytes, their checks, and the preview.
use super::{Item, State, access, item, kind};
use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::{Storage, storage::ObjectRef},
    team_work::screenshot::jpeg,
};
use std::sync::LazyLock;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// An item to create, as its uploader declares it before sending the bytes.
#[derive(Clone, Debug)]
pub(crate) struct NewMedia {
    pub(crate) org: Uuid,
    pub(crate) project: Uuid,
    pub(crate) uploader: Uuid,
    /// The declared media type; the bytes must turn out to be this type.
    pub(crate) media_type: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
    pub(crate) caption: String,
    /// A video's poster: a ready image item of the same project.
    pub(crate) poster: Option<Uuid>,
    /// Where the item shows once uploaded. May be empty: the item is then readable only by
    /// its uploader, and swept after 24 hours unless something attaches it.
    pub(crate) targets: Vec<access::Target>,
}

/// Records a new item, `uploading`, with its attachments. The uploader needs
/// [`access::Access::Comment`] on every target, and the item must fit every limit. The
/// upload must finish within an hour.
pub(crate) async fn create(state: &AppState, new: NewMedia) -> AppResult<Item> {
    create_with_id(state, Uuid::new_v4(), new).await
}

/// [`create`] with the item's id chosen by the caller, so a keyed request that is retried
/// finds the item it made (`create media?key=` derives the id from its key). An id already
/// taken is a `Conflict`; the caller reads that item instead.
pub(crate) async fn create_with_id(state: &AppState, id: Uuid, new: NewMedia) -> AppResult<Item> {
    let media_type = kind::MediaType::parse(&new.media_type).ok_or_else(|| {
        AppError::Invalid("Send a PNG, JPEG, WebP or GIF image, or an MP4 or WebM video.".into())
    })?;
    if new.size == 0 || new.size > media_type.max_bytes() {
        return Err(AppError::Invalid(
            match media_type.kind() {
                kind::Kind::Image => "An image can be at most 10 MiB. Send a smaller image.",
                kind::Kind::Video => {
                    "A video can be at most 50 MiB. Send a shorter or smaller video."
                }
            }
            .into(),
        ));
    }
    let sha256 = kind::sha256(&new.sha256)?;
    let caption = kind::caption(&new.caption)?.to_owned();
    let open: bool =
        sqlx::query_scalar("SELECT archived_at IS NULL FROM projects WHERE id=$1 AND org_id=$2")
            .bind(new.project)
            .bind(new.org)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    if !open {
        return Err(AppError::Invalid(
            "This project is archived. Restore it before adding media.".into(),
        ));
    }
    if let Some(poster) = new.poster {
        check_poster(state, &new, media_type, poster).await?;
    }
    let draft = Item {
        id,
        org: new.org,
        project: new.project,
        uploader: new.uploader,
        kind: media_type.kind(),
        media_type,
        size: new.size as i64,
        sha256: sha256.clone(),
        width: None,
        height: None,
        caption: caption.clone(),
        poster: new.poster,
        state: State::Uploading,
        created_at: chrono::Utc::now(),
        ready_at: None,
        object: None,
        preview_object: None,
    };
    let mut targets = Vec::new();
    for target in new.targets {
        targets.extend(access::with_change_thread(state, new.uploader, &draft, target).await?);
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,poster_id,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,now()+interval '1 hour')")
        .bind(draft.id).bind(draft.org).bind(draft.project).bind(draft.uploader)
        .bind(draft.kind.as_str()).bind(media_type.as_str()).bind(draft.size).bind(&sha256)
        .bind(&caption).bind(draft.poster)
        .execute(&mut *tx).await
        .map_err(|error| match &error {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                AppError::Conflict("This media item already exists.".into())
            }
            _ => error.into(),
        })?;
    for target in &targets {
        access::attach_in_tx(&mut tx, &draft, new.uploader, target).await?;
    }
    tx.commit().await?;
    item(state, draft.id).await
}

async fn check_poster(
    state: &AppState,
    new: &NewMedia,
    media_type: kind::MediaType,
    poster: Uuid,
) -> AppResult<()> {
    if media_type.kind() != kind::Kind::Video {
        return Err(AppError::Invalid("Only a video takes a poster.".into()));
    }
    let found = item(state, poster).await.ok();
    let usable = found.is_some_and(|poster| {
        poster.project == new.project
            && poster.kind == kind::Kind::Image
            && poster.state == State::Ready
    });
    if !usable {
        return Err(AppError::Invalid(
            "The poster must be an uploaded image in the same project. Upload the poster first."
                .into(),
        ));
    }
    Ok(())
}

/// Decoding a large image for its preview can take a few hundred MiB: at most two at once.
static DECODES: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

/// An image's size in pixels and its preview JPEG.
struct Still {
    width: u32,
    height: u32,
    preview: Vec<u8>,
}

/// Checks an image's size and makes its preview: at most [`kind::PREVIEW_SIDE`] px on its
/// longest side and [`kind::PREVIEW_BYTES`] bytes.
async fn still(bytes: Vec<u8>, format: image::ImageFormat) -> AppResult<Still> {
    let unreadable = || {
        AppError::Invalid(
            "Studio could not read this image. Check that the file opens, then upload it again."
                .into(),
        )
    };
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format);
    let (width, height) = reader.into_dimensions().map_err(|_| unreadable())?;
    if width.max(height) > kind::MAX_IMAGE_SIDE {
        return Err(AppError::Invalid(
            "An image can be at most 8,000 pixels on its longest side. Send a smaller image."
                .into(),
        ));
    }
    let _permit = DECODES.acquire().await.map_err(anyhow::Error::from)?;
    let bounds = jpeg::Bounds {
        width: kind::PREVIEW_SIDE,
        height: kind::PREVIEW_SIDE,
        decode_width: kind::MAX_IMAGE_SIDE,
        decode_height: kind::MAX_IMAGE_SIDE,
        decode_alloc: u64::from(kind::MAX_IMAGE_SIDE).pow(2) * 4 + (64 << 20),
    };
    let fitted = tokio::task::spawn_blocking(move || {
        jpeg::fit_image(&bytes, format, &bounds, kind::PREVIEW_BYTES)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(|_| unreadable())?
    .ok_or_else(unreadable)?;
    Ok(Still {
        width,
        height,
        preview: fitted,
    })
}

fn saving_failed(error: AppError) -> AppError {
    match error {
        AppError::Unavailable(_) => {
            AppError::Unavailable("Studio could not save the media item. Try again.".into())
        }
        other => other,
    }
}

/// Finishes `media`'s upload with its bytes, for its uploader only. The bytes must match the
/// declared size, SHA-256 digest and type. An image's preview is made here. The item
/// becomes `ready`, its attachments take this moment as their time, and an item without
/// attachments expires in 24 hours.
pub(crate) async fn finish(
    state: &AppState,
    media: Uuid,
    uploader: Uuid,
    bytes: Vec<u8>,
) -> AppResult<Item> {
    let item = item(state, media).await?;
    if item.uploader != uploader {
        return Err(AppError::NotFound);
    }
    match item.state {
        State::Uploading => {}
        State::Ready => {
            return Err(AppError::Conflict("This item is already uploaded.".into()));
        }
        State::Deleted => return Err(AppError::NotFound),
    }
    if bytes.len() as i64 != item.size {
        return Err(AppError::Invalid(format!(
            "The file is {} bytes, but the item was created for {} bytes. Create the item again with the file's size.",
            bytes.len(),
            item.size
        )));
    }
    if crate::knowledge_files::digest(&bytes) != item.sha256 {
        return Err(AppError::Invalid(
            "The file's SHA-256 digest does not match the item. Create the item again with the file's digest.".into(),
        ));
    }
    let found = kind::sniff(&bytes)?;
    if found != item.media_type {
        return Err(AppError::Invalid(format!(
            "The file is {}, but the item was created as {}. Create the item again with the file's type.",
            found.as_str(),
            item.media_type.as_str()
        )));
    }
    let still = match found.image_format() {
        Some(format) => Some(still(bytes.clone(), format).await?),
        None => None,
    };
    let storage = Storage::configured()?;
    let key = super::object_key(&item);
    let object = storage.put(&key, bytes).await.map_err(saving_failed)?;
    let preview = match &still {
        Some(still) => Some(
            storage
                .put(&format!("{key}-preview"), still.preview.clone())
                .await
                .map_err(saving_failed)?,
        ),
        None => None,
    };
    let mut tx = state.pool.begin().await?;
    let finished = sqlx::query("UPDATE media SET state='ready',object=$2,preview_object=$3,width=$4,height=$5,ready_at=now(),expires_at=CASE WHEN EXISTS(SELECT 1 FROM media_attachments WHERE media_id=$1 AND removed_at IS NULL) THEN NULL ELSE now()+interval '24 hours' END WHERE id=$1 AND state='uploading' AND expires_at>now()")
        .bind(media)
        .bind(serde_json::to_value(&object).map_err(anyhow::Error::from)?)
        .bind(preview.as_ref().map(serde_json::to_value).transpose().map_err(anyhow::Error::from)?)
        .bind(still.as_ref().map(|still| i64::from(still.width)))
        .bind(still.as_ref().map(|still| i64::from(still.height)))
        .execute(&mut *tx).await?.rows_affected() > 0;
    if !finished {
        tx.rollback().await?;
        // Another finish won, or the upload expired: nothing may keep these versions.
        purge_quietly(&storage, [Some(&object), preview.as_ref()]).await;
        return Err(match super::item(state, media).await?.state {
            State::Ready => AppError::Conflict("This item is already uploaded.".into()),
            _ => AppError::Invalid(
                "This upload expired. Create the item again, then upload the file within an hour."
                    .into(),
            ),
        });
    }
    sqlx::query(
        "UPDATE media_attachments SET attached_at=now() WHERE media_id=$1 AND removed_at IS NULL",
    )
    .bind(media)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    super::item(state, media).await
}

/// Deletes object versions nothing refers to. A failure is logged: the versions are orphans
/// either way.
async fn purge_quietly<'a>(
    storage: &Storage,
    objects: impl IntoIterator<Item = Option<&'a ObjectRef>>,
) {
    for object in objects.into_iter().flatten() {
        if let Err(error) = storage.purge(object).await {
            tracing::warn!(%error, "An unused media file version could not be deleted");
        }
    }
}
