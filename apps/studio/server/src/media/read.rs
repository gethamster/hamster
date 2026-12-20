//! Reading an item: the access rule, its bytes, and the signed-in session routes.
use super::{Item, Kind, State, access, item};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    knowledge_files::Storage,
};
use axum::{
    Router,
    body::Body,
    extract::{Path, Query, State as Extract},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use uuid::Uuid;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/media/{id}", get(original))
        .route("/api/v1/media/{id}/preview", get(preview))
}

/// Which bytes of an item to serve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rendition {
    /// The uploaded file.
    Original,
    /// An image's JPEG preview, or the preview of a video's poster or an HTML page's
    /// picture.
    Preview,
}

/// Bytes to serve, with their type.
pub(crate) struct Served {
    pub(crate) bytes: Vec<u8>,
    pub(crate) media_type: &'static str,
    /// The item's caption: the name people see for an HTML item's frame.
    pub(crate) caption: String,
}

/// A streaming read of an item's original bytes without buffering the file in memory.
pub(crate) struct Streamed {
    pub(crate) size: u64,
    pub(crate) media_type: super::MediaType,
    pub(crate) stream:
        futures::stream::BoxStream<'static, Result<axum::body::Bytes, std::io::Error>>,
}

/// Streams the original bytes of a ready item from object storage without buffering in RAM.
pub(crate) async fn stream_original(item: &Item) -> AppResult<Streamed> {
    let object = item.object.as_ref().ok_or(AppError::NotFound)?;
    stream_object(item.id, object, item.media_type).await
}

/// The exact stored object and media type that [`stream_slack_image`] streams for an item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlackImageObject {
    pub(crate) object: crate::knowledge_files::storage::ObjectRef,
    pub(crate) media_type: super::MediaType,
}

/// Resolves the stored object for an item when no poster lookup is needed (images and HTML
/// items that already have their own `preview_object`).
pub(crate) fn direct_slack_image_object(item: &Item) -> Option<SlackImageObject> {
    match item.kind {
        Kind::Image => {
            if item.media_type == super::MediaType::Webp
                && let Some(preview) = item.preview_object.clone()
            {
                return Some(SlackImageObject {
                    object: preview,
                    media_type: super::MediaType::Jpeg,
                });
            }
            Some(SlackImageObject {
                object: item.object.clone()?,
                media_type: item.media_type,
            })
        }
        Kind::Html => item.preview_object.clone().map(|preview| SlackImageObject {
            object: preview,
            media_type: super::MediaType::Jpeg,
        }),
        Kind::Video => None,
    }
}

/// Resolves the exact stored object and media type that [`stream_slack_image`] would stream,
/// without opening an object-storage stream.
pub(crate) async fn slack_image_object(
    state: &AppState,
    item: &Item,
) -> AppResult<SlackImageObject> {
    if let Some(resolved) = direct_slack_image_object(item) {
        return Ok(resolved);
    }
    match item.kind {
        Kind::Html => {
            let preview = poster_preview(state, item.poster)
                .await?
                .ok_or(AppError::NotFound)?;
            Ok(SlackImageObject {
                object: preview,
                media_type: super::MediaType::Jpeg,
            })
        }
        Kind::Image | Kind::Video => Err(AppError::NotFound),
    }
}

/// Streams a previously resolved [`SlackImageObject`] from object storage.
pub(crate) async fn stream_slack_image_object(
    media: Uuid,
    resolved: &SlackImageObject,
) -> AppResult<Streamed> {
    stream_object(media, &resolved.object, resolved.media_type).await
}

/// Streams image bytes suitable for native Slack upload (`files.getUploadURLExternal`):
/// - PNG, JPEG, and GIF images stream their original bytes.
/// - WebP images stream their JPEG preview when present (falling back to original WebP) so all
///   Slack clients render inline consistently.
/// - HTML pages stream their own server-rendered JPEG preview when present, otherwise their
///   poster's JPEG preview.
pub(crate) async fn stream_slack_image(state: &AppState, item: &Item) -> AppResult<Streamed> {
    let resolved = slack_image_object(state, item).await?;
    stream_slack_image_object(item.id, &resolved).await
}

/// The preview object of an item's ready poster, if one is set and ready.
async fn poster_preview(
    state: &AppState,
    poster: Option<Uuid>,
) -> AppResult<Option<crate::knowledge_files::storage::ObjectRef>> {
    let Some(poster_id) = poster else {
        return Ok(None);
    };
    let poster = super::item(state, poster_id).await?;
    Ok((poster.state == State::Ready)
        .then_some(poster.preview_object)
        .flatten())
}

async fn stream_object(
    media: Uuid,
    object: &crate::knowledge_files::storage::ObjectRef,
    media_type: super::MediaType,
) -> AppResult<Streamed> {
    let (size, stream) = Storage::configured()?
        .read_stream(object)
        .await
        .map_err(|error| {
            tracing::warn!(%media, %error, "A media file stream can't be opened");
            match error {
                AppError::Unavailable(_) => AppError::Unavailable(
                    "Hamster could not read the media item. Try again.".into(),
                ),
                other => other,
            }
        })?;
    Ok(Streamed {
        size: size as u64,
        media_type,
        stream,
    })
}

/// The `ready` item, when `actor` may see it: anyone who can read at least one target it is
/// attached to, or its uploader while it has no attachment. Otherwise `NotFound`.
pub(crate) async fn readable(state: &AppState, actor: Uuid, media: Uuid) -> AppResult<Item> {
    let item = item(state, media).await?;
    if item.state != State::Ready || !access::can_read(state, actor, &item).await? {
        return Err(AppError::NotFound);
    }
    Ok(item)
}

/// The bytes of `rendition` of `media`, for a member who may see it (see [`readable`]).
pub(crate) async fn read(
    state: &AppState,
    actor: Uuid,
    media: Uuid,
    rendition: Rendition,
) -> AppResult<Served> {
    bytes(state, &readable(state, actor, media).await?, rendition).await
}

/// The bytes of `rendition` of an item the caller already found readable.
pub(super) async fn bytes(
    state: &AppState,
    item: &Item,
    rendition: Rendition,
) -> AppResult<Served> {
    let media = item.id;
    let (object, media_type) = match (rendition, item.kind) {
        (Rendition::Original, _) => (item.object.clone(), item.media_type.as_str()),
        (Rendition::Preview, Kind::Image) => (item.preview_object.clone(), "image/jpeg"),
        (Rendition::Preview, Kind::Html) => {
            // Serve the page's own server-rendered preview when present, else its poster's preview.
            let object = match item.preview_object.clone() {
                Some(preview) => Some(preview),
                None => poster_preview(state, item.poster).await?,
            };
            (object, "image/jpeg")
        }
        (Rendition::Preview, Kind::Video) => {
            // The poster is the video's own still: it is shown under the item's own access.
            (poster_preview(state, item.poster).await?, "image/jpeg")
        }
    };
    let object = object.ok_or(AppError::NotFound)?;
    let bytes = Storage::configured()?
        .read(&object)
        .await
        .map_err(|error| {
            tracing::warn!(%media, %error, "A media file can't be read");
            match error {
                AppError::Unavailable(_) => AppError::Unavailable(
                    "Hamster could not read the media item. Try again.".into(),
                ),
                other => other,
            }
        })?;
    Ok(Served {
        bytes,
        media_type,
        caption: item.caption.clone(),
    })
}

/// Whether the request is a top-level browser document navigation rather than an API call,
/// subresource fetch (`<img>`, `<iframe>`, `<video>`, `fetch()`), or CLI client.
pub(crate) fn is_document_navigation(headers: &HeaderMap) -> bool {
    if let Some(dest) = headers.get("sec-fetch-dest") {
        let Ok(dest) = dest.to_str() else {
            return false;
        };
        if !dest.trim().eq_ignore_ascii_case("document") {
            return false;
        }
        if let Some(mode) = headers.get("sec-fetch-mode") {
            let Ok(mode) = mode.to_str() else {
                return false;
            };
            if !mode.trim().eq_ignore_ascii_case("navigate") {
                return false;
            }
        }
        return true;
    }
    headers.get_all(header::ACCEPT).iter().any(|value| {
        value.to_str().is_ok_and(|raw| {
            raw.split(',').any(|part| {
                let mut segments = part.split(';');
                let media_type = segments.next().unwrap_or_default().trim();
                if !media_type.eq_ignore_ascii_case("text/html") {
                    return false;
                }
                !segments.any(|param| {
                    param.trim().split_once('=').is_some_and(|(k, v)| {
                        k.trim().eq_ignore_ascii_case("q")
                            && v.trim().parse::<f32>().is_ok_and(|q| q <= 0.0)
                    })
                })
            })
        })
    })
}

/// `?theme=light|dark`: Studio's theme, which an HTML page follows (see [`super::html`]).
/// Optional `identityError`, `mfa`, and `enroll` parameters are lifted to the outer `/`
/// sign-in URL when an unauthenticated document navigation is redirected so OIDC error and
/// MFA flows do not loop.
#[derive(serde::Deserialize)]
struct Shown {
    theme: Option<String>,
    #[serde(rename = "identityError")]
    identity_error: Option<String>,
    mfa: Option<String>,
    enroll: Option<String>,
}

async fn original(
    Extract(state): Extract<AppState>,
    user: Result<CurrentUser, AppError>,
    Path(id): Path<Uuid>,
    Query(shown): Query<Shown>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let user = match user {
        Ok(user) => user,
        Err(AppError::Unauthorized) if is_document_navigation(&headers) => {
            let mut next = format!("/api/v1/media/{id}");
            if let Some(theme) = shown.theme.as_deref().and_then(super::html::Theme::parse) {
                next.push_str(match theme {
                    super::html::Theme::Light => "?theme=light",
                    super::html::Theme::Dark => "?theme=dark",
                });
            }
            let mut qs = url::form_urlencoded::Serializer::new(String::new());
            if let Some(err) = shown.identity_error.as_deref().filter(|v| !v.is_empty()) {
                qs.append_pair("identityError", err);
            }
            if let Some(mfa) = shown.mfa.as_deref().filter(|v| !v.is_empty()) {
                qs.append_pair("mfa", mfa);
            }
            if let Some(enroll) = shown.enroll.as_deref().filter(|v| !v.is_empty()) {
                qs.append_pair("enroll", enroll);
            }
            qs.append_pair("next", &next);
            let location = format!("/?{}", qs.finish());
            return Ok((
                StatusCode::SEE_OTHER,
                [
                    (header::LOCATION, header_value(&location)?),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                    (
                        header::REFERRER_POLICY,
                        HeaderValue::from_static("no-referrer"),
                    ),
                ],
            )
                .into_response());
        }
        Err(error) => return Err(error),
    };
    let served = read(&state, user.user_id, id, Rendition::Original).await?;
    let theme = shown.theme.as_deref().and_then(super::html::Theme::parse);
    respond_themed(served, &headers, theme)
}

async fn preview(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> AppResult<Response> {
    serve(&state, user.user_id, id, Rendition::Preview, &headers).await
}

async fn serve(
    state: &AppState,
    actor: Uuid,
    media: Uuid,
    rendition: Rendition,
    request: &HeaderMap,
) -> AppResult<Response> {
    respond(read(state, actor, media, rendition).await?, request)
}

/// The response for `served`: one byte range when `request` asks for a single one, else the
/// whole file, with the stored type, `nosniff`, `inline` and, except for a video,
/// `Content-Security-Policy: sandbox`. Callers set `Cache-Control`.
pub(super) fn respond(served: Served, request: &HeaderMap) -> AppResult<Response> {
    respond_themed(served, request, None)
}

/// [`respond`], with Studio's theme for an HTML page.
pub(super) fn respond_themed(
    served: Served,
    request: &HeaderMap,
    theme: Option<super::html::Theme>,
) -> AppResult<Response> {
    if served.media_type == super::MediaType::Html.as_str() {
        return Ok(page(&served.bytes, &served.caption, theme));
    }
    let total = served.bytes.len();
    let range = request
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(|value| byte_range(value, total));
    let mut response = match range {
        Some(Some(Ok((start, end)))) => {
            let mut response = (
                StatusCode::PARTIAL_CONTENT,
                Body::from(served.bytes[start..=end].to_vec()),
            )
                .into_response();
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                header_value(&format!("bytes {start}-{end}/{total}"))?,
            );
            response
        }
        Some(Some(Err(()))) => {
            let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                header_value(&format!("bytes */{total}"))?,
            );
            return Ok(response);
        }
        // No range, or one this route does not serve (several ranges): the whole file.
        _ => served.bytes.into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(served.media_type),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    if sandboxed(served.media_type) {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox"),
        );
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    Ok(response)
}

/// Whether `media_type` gets `Content-Security-Policy: sandbox`. A video does not: Chrome
/// does not load a video opened as its own tab under that policy, so a link to it does not
/// play. With `nosniff`, a `video/*` type never runs as a page, so the policy adds nothing.
fn sandboxed(media_type: &str) -> bool {
    !media_type.starts_with("video/")
}

/// An HTML page in its shell, isolated as [`super::html`] says. It is served whole: a page
/// needs no ranges.
fn page(bytes: &[u8], caption: &str, theme: Option<super::html::Theme>) -> Response {
    let mut response = super::html::shell(bytes, caption, theme).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(super::html::POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("x-dns-prefetch-control"),
        HeaderValue::from_static("off"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn header_value(value: &str) -> AppResult<HeaderValue> {
    HeaderValue::from_str(value).map_err(|error| anyhow::Error::from(error).into())
}

/// One `bytes=` range of a `total`-byte file, as inclusive offsets. None for a header this
/// route does not serve (another unit, several ranges, or malformed), which gets the whole
/// file; `Err` for a range that starts past the end.
fn byte_range(header: &str, total: usize) -> Option<Result<(usize, usize), ()>> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let (start, end) = (start.trim(), end.trim());
    let range = match (start.is_empty(), end.is_empty()) {
        (true, true) => return None,
        // The last `end` bytes.
        (true, false) => {
            let suffix: usize = end.parse().ok()?;
            if suffix == 0 || total == 0 {
                return Some(Err(()));
            }
            (total.saturating_sub(suffix), total - 1)
        }
        (false, _) => {
            let start: usize = start.parse().ok()?;
            let end = if end.is_empty() {
                total.saturating_sub(1)
            } else {
                end.parse::<usize>().ok()?.min(total.saturating_sub(1))
            };
            if start >= total || end < start {
                return Some(Err(()));
            }
            (start, end)
        }
    };
    Some(Ok(range))
}

#[cfg(test)]
mod tests {
    use super::{byte_range, is_document_navigation, sandboxed};

    #[test]
    fn videos_open_in_their_own_tab_without_the_sandbox_policy() {
        assert!(!sandboxed("video/mp4") && !sandboxed("video/webm"));
        assert!(sandboxed("image/png") && sandboxed("image/svg+xml") && sandboxed("image/gif"));
    }
    use axum::http::{HeaderMap, HeaderValue, header};

    #[test]
    fn document_navigation_detection_handles_fetch_metadata_and_accept() {
        let mut h = HeaderMap::new();
        assert!(!is_document_navigation(&h));

        h.insert("sec-fetch-dest", HeaderValue::from_static("document"));
        assert!(is_document_navigation(&h));
        h.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
        assert!(is_document_navigation(&h));
        h.insert("sec-fetch-mode", HeaderValue::from_static("cors"));
        assert!(!is_document_navigation(&h));

        for dest in ["image", "iframe", "empty", "video"] {
            let mut h = HeaderMap::new();
            h.insert("sec-fetch-dest", HeaderValue::from_static(dest));
            h.insert(header::ACCEPT, HeaderValue::from_static("text/html,*/*"));
            assert!(!is_document_navigation(&h), "{dest}");
        }

        let mut html = HeaderMap::new();
        html.insert(
            header::ACCEPT,
            HeaderValue::from_static("text/html,application/xhtml+xml,*/*;q=0.8"),
        );
        assert!(is_document_navigation(&html));

        let mut star = HeaderMap::new();
        star.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        assert!(!is_document_navigation(&star));

        let mut json = HeaderMap::new();
        json.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        assert!(!is_document_navigation(&json));

        let mut q0 = HeaderMap::new();
        q0.insert(header::ACCEPT, HeaderValue::from_static("text/html;q=0"));
        assert!(!is_document_navigation(&q0));
    }

    #[test]
    fn single_byte_ranges_are_served_and_others_get_the_whole_file() {
        assert_eq!(byte_range("bytes=0-99", 1000), Some(Ok((0, 99))));
        assert_eq!(byte_range("bytes=900-", 1000), Some(Ok((900, 999))));
        assert_eq!(byte_range("bytes=-100", 1000), Some(Ok((900, 999))));
        assert_eq!(byte_range("bytes=990-5000", 1000), Some(Ok((990, 999))));
        assert_eq!(byte_range("bytes=-5000", 1000), Some(Ok((0, 999))));
        assert_eq!(byte_range("bytes=1000-", 1000), Some(Err(())));
        assert_eq!(byte_range("bytes=5-4", 1000), Some(Err(())));
        assert_eq!(byte_range("bytes=0-1,5-6", 1000), None);
        assert_eq!(byte_range("items=0-1", 1000), None);
        assert_eq!(byte_range("bytes=x-1", 1000), None);
    }
}
