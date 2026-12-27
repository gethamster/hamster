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
    /// A video's poster or an HTML page's picture: a ready image item of the same project.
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
        AppError::Invalid(
            "Send a PNG, JPEG, WebP or GIF image, an MP4 or WebM video, or a chart, table or prototype as one .html file (text/html)."
                .into(),
        )
    })?;
    if new.size == 0 || new.size > media_type.max_bytes() {
        return Err(AppError::Invalid(
            match media_type.kind() {
                kind::Kind::Image => "An image can be at most 10 MiB. Send a smaller image.",
                kind::Kind::Video => {
                    "A video can be at most 50 MiB. Send a shorter or smaller video."
                }
                kind::Kind::Html => {
                    "A chart, table or prototype can be at most 2 MiB. Keep it to one .html file with inline styles and SVG."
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
        if poster == id {
            // A retried key that made the poster: this call declares another item.
            return Err(AppError::Conflict(
                "This key was already used for another media item. Use a new key.".into(),
            ));
        }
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
    if media_type.kind() == kind::Kind::Image {
        return Err(AppError::Invalid(
            "Only a video, or a chart, table or prototype sent as .html, takes a poster (its picture).".into(),
        ));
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

/// How large a preview is, and how large an image may be decoded to make it.
pub(super) const PREVIEW_BOUNDS: jpeg::Bounds = jpeg::Bounds {
    width: kind::PREVIEW_SIDE,
    height: kind::PREVIEW_SIDE,
    decode_width: kind::MAX_IMAGE_SIDE,
    decode_height: kind::MAX_IMAGE_SIDE,
    decode_alloc: (kind::MAX_IMAGE_SIDE as u64).pow(2) * 4 + (64 << 20),
};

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
    let fitted = tokio::task::spawn_blocking(move || {
        jpeg::fit_image(&bytes, format, &PREVIEW_BOUNDS, kind::PREVIEW_BYTES)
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

/// Renders a bounded JPEG preview for a poster-less HTML page (plain `<pre>` text dumps, styled
/// HTML reports and pages of one embedded picture) under [`DECODES`] so Slack and Studio show an
/// inline preview immediately.
async fn html_text_preview(bytes: Vec<u8>, caption: String) -> AppResult<Option<Vec<u8>>> {
    let _permit = DECODES.acquire().await.map_err(anyhow::Error::from)?;
    tokio::task::spawn_blocking(move || super::text_preview::render(&bytes, &caption))
        .await
        .map_err(anyhow::Error::from)
        .map_err(AppError::from)
}

fn saving_failed(error: AppError) -> AppError {
    match error {
        AppError::Unavailable(_) => {
            AppError::Unavailable("Hamster could not save the media item. Try again.".into())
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
    let (still, html_preview) = match found.image_format() {
        Some(format) => (Some(still(bytes.clone(), format).await?), None),
        None if found == kind::MediaType::Html && item.poster.is_none() => (
            None,
            html_text_preview(bytes.clone(), item.caption.clone()).await?,
        ),
        None => (None, None),
    };
    let storage = Storage::configured()?;
    let key = super::object_key(&item);
    let object = storage.put(&key, bytes).await.map_err(saving_failed)?;
    let preview_bytes = still
        .as_ref()
        .map(|still| still.preview.clone())
        .or(html_preview);
    let preview = match preview_bytes {
        Some(preview_bytes) => Some(
            storage
                .put(&format!("{key}-preview"), preview_bytes)
                .await
                .map_err(saving_failed)?,
        ),
        None => None,
    };
    let mut tx = state.pool.begin().await?;
    access::lock_organization(&mut tx, &[media]).await?;
    // Lock separately so the next statement sees attachments committed while this one waits.
    sqlx::query("SELECT id FROM media WHERE id=$1 FOR UPDATE")
        .bind(media)
        .execute(&mut *tx)
        .await?;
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
    // Followers of each thread it is on hear of it, with a preview (`thread_conversation`).
    crate::thread_conversation::record_media(&mut tx, media).await?;
    super::layout::changed(&mut tx, &[media]).await?;
    tx.commit().await?;
    super::item(state, media).await
}

/// A stored image from before media, to keep as a `ready` item (see [`import`]).
#[derive(Clone, Debug)]
pub(crate) struct Imported {
    /// The item's id: the record it moves keeps its id, so its links keep working.
    pub(crate) id: Uuid,
    pub(crate) org: Uuid,
    pub(crate) project: Uuid,
    pub(crate) uploader: Uuid,
    pub(crate) caption: String,
    /// The stored version, which the item pins as its original. No bytes are copied.
    pub(crate) object: ObjectRef,
    pub(crate) target: access::Target,
    /// When the record was made: the item's upload time and its attachment's time.
    pub(crate) at: chrono::DateTime<chrono::Utc>,
}

/// Keeps an image Studio stored before media as a `ready` item with one attachment, for
/// moving such records into media. It checks no member's access: the record was already
/// shown on its target. The stored version becomes the item's original, so deleting the
/// item later deletes it; only the preview is new. Returns false when an item with this id
/// already exists, so a second run changes nothing.
pub(crate) async fn import(state: &AppState, imported: Imported) -> AppResult<bool> {
    if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM media WHERE id=$1)")
        .bind(imported.id)
        .fetch_one(&state.pool)
        .await?
    {
        return Ok(false);
    }
    let caption = kind::caption(&imported.caption)?.to_owned();
    let storage = Storage::configured()?;
    let bytes = storage.read(&imported.object).await?;
    if crate::knowledge_files::digest(&bytes) != imported.object.sha256() {
        return Err(anyhow::anyhow!(
            "media {} has bytes that do not match their digest",
            imported.id
        )
        .into());
    }
    let media_type = kind::sniff(&bytes)?;
    let format = media_type
        .image_format()
        .ok_or_else(|| AppError::Invalid("Only an image can be moved into media.".into()))?;
    let size = bytes.len() as i64;
    let sha256 = imported.object.sha256().to_owned();
    let still = still(bytes, format).await?;
    let draft = Item {
        id: imported.id,
        org: imported.org,
        project: imported.project,
        uploader: imported.uploader,
        kind: media_type.kind(),
        media_type,
        size,
        sha256: sha256.clone(),
        width: Some(i64::from(still.width)),
        height: Some(i64::from(still.height)),
        caption: caption.clone(),
        poster: None,
        state: State::Ready,
        created_at: imported.at,
        ready_at: Some(imported.at),
        object: Some(imported.object.clone()),
        preview_object: None,
    };
    let preview = storage
        .put(
            &format!("{}-preview", super::object_key(&draft)),
            still.preview,
        )
        .await
        .map_err(saving_failed)?;
    let mut tx = state.pool.begin().await?;
    let inserted = sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,width,height,caption,object,preview_object,state,created_at,ready_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,'ready',$14,$14) ON CONFLICT (id) DO NOTHING")
        .bind(draft.id).bind(draft.org).bind(draft.project).bind(draft.uploader)
        .bind(draft.kind.as_str()).bind(media_type.as_str()).bind(size).bind(&sha256)
        .bind(draft.width).bind(draft.height).bind(&caption)
        .bind(serde_json::to_value(&imported.object).map_err(anyhow::Error::from)?)
        .bind(serde_json::to_value(&preview).map_err(anyhow::Error::from)?)
        .bind(imported.at)
        .execute(&mut *tx).await?.rows_affected() > 0;
    let attached = match inserted {
        true => access::attach_in_tx(&mut tx, &draft, imported.uploader, &imported.target)
            .await
            .map(Some),
        false => Ok(None),
    };
    let attachment = match attached {
        Ok(Some(attachment)) => attachment,
        outcome => {
            tx.rollback().await?;
            purge_quietly(&storage, [Some(&preview)]).await;
            return outcome.map(|_| false);
        }
    };
    sqlx::query("UPDATE media_attachments SET attached_at=$2 WHERE id=$1")
        .bind(attachment.id)
        .bind(imported.at)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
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

/// Fixed UUID v5 namespace for deterministic cross-project media copies handed off to a thread.
const THREAD_COPY_NAMESPACE: Uuid = Uuid::from_bytes([
    0x6d, 0x65, 0x64, 0x69, 0x61, 0x2d, 0x74, 0x68, 0x72, 0x65, 0x61, 0x64, 0x2d, 0x63, 0x6f, 0x70,
]);

/// Deterministic ID for a cross-project media copy handed off to `thread`.
pub(crate) fn thread_copy_id(thread: Uuid, source: Uuid) -> Uuid {
    Uuid::new_v5(
        &THREAD_COPY_NAMESPACE,
        format!("item:{thread}:{source}").as_bytes(),
    )
}

/// Copies a ready media item (and its ready poster image, when present) into `target_project`
/// with isolated object storage keys, attaching the copied item to `thread`.
///
/// IDs are derived deterministically from `(thread, source.id)` so retries are idempotent.
pub(crate) async fn copy_for_thread(
    state: &AppState,
    actor: Uuid,
    target_project: Uuid,
    thread: Uuid,
    source: &Item,
    attach_source: access::Source,
) -> AppResult<Uuid> {
    let storage = Storage::configured()?;
    let copied_poster = if let Some(poster_id) = source.poster {
        match item(state, poster_id).await {
            Ok(poster)
                if poster.state == State::Ready
                    && poster.kind == kind::Kind::Image
                    && poster.org == source.org =>
            {
                if let Some(poster_obj) = poster.object.as_ref() {
                    let copied_poster_id = Uuid::new_v5(
                        &THREAD_COPY_NAMESPACE,
                        format!("poster:{thread}:{poster_id}").as_bytes(),
                    );
                    let poster_bytes = storage.read(poster_obj).await?;
                    let poster_sha = crate::knowledge_files::digest(&poster_bytes);
                    let created = create_with_id(
                        state,
                        copied_poster_id,
                        NewMedia {
                            org: source.org,
                            project: target_project,
                            uploader: actor,
                            media_type: poster.media_type.as_str().to_owned(),
                            size: poster_bytes.len() as u64,
                            sha256: poster_sha.clone(),
                            caption: poster.caption.clone(),
                            poster: None,
                            targets: vec![],
                        },
                    )
                    .await;
                    match created {
                        Ok(_) => {
                            finish(state, copied_poster_id, actor, poster_bytes).await?;
                            Some(copied_poster_id)
                        }
                        Err(AppError::Conflict(_)) => {
                            let existing = item(state, copied_poster_id).await?;
                            if existing.org == source.org
                                && existing.project == target_project
                                && existing.kind == kind::Kind::Image
                            {
                                match existing.state {
                                    State::Ready => Some(copied_poster_id),
                                    State::Uploading if existing.sha256 == poster_sha => {
                                        finish(state, copied_poster_id, actor, poster_bytes)
                                            .await?;
                                        Some(copied_poster_id)
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            }
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    } else {
        None
    };

    let source_obj = source.object.as_ref().ok_or(AppError::NotFound)?;
    let bytes = storage.read(source_obj).await?;
    let sha256 = crate::knowledge_files::digest(&bytes);
    let copied_id = thread_copy_id(thread, source.id);
    let target = access::Target::new(access::TargetRef::Thread(thread), attach_source);

    let created = create_with_id(
        state,
        copied_id,
        NewMedia {
            org: source.org,
            project: target_project,
            uploader: actor,
            media_type: source.media_type.as_str().to_owned(),
            size: bytes.len() as u64,
            sha256: sha256.clone(),
            caption: source.caption.clone(),
            poster: copied_poster,
            targets: vec![target.clone()],
        },
    )
    .await;

    match created {
        Ok(_) => {
            finish(state, copied_id, actor, bytes).await?;
            Ok(copied_id)
        }
        Err(AppError::Conflict(_)) => {
            let existing = item(state, copied_id).await?;
            if existing.org != source.org || existing.project != target_project {
                return Err(AppError::Conflict(
                    "This media item could not be attached to the thread.".into(),
                ));
            }
            match existing.state {
                State::Ready => {
                    access::attach(state, actor, copied_id, target).await?;
                    Ok(copied_id)
                }
                State::Uploading if existing.sha256 == sha256 => {
                    finish(state, copied_id, actor, bytes).await?;
                    access::attach(state, actor, copied_id, target).await?;
                    Ok(copied_id)
                }
                _ => Err(AppError::Conflict(
                    "This media item could not be attached to the thread.".into(),
                )),
            }
        }
        Err(error) => Err(error),
    }
}
