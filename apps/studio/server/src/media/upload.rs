//! Upload links: a one-time link on the Studio origin that takes one item's file, and the
//! `PUT /api/v1/media/uploads/{token}` route behind it.
//!
//! A link is bound to one item, its declared size and SHA-256 digest, and its uploader, and
//! lasts [`LINK_LIFE`]. The token is signed with a key derived from the Studio service secret
//! (`STUDIO_HARNESS_SERVICE_SECRET`), so Studio keeps no link record: the item's own state
//! makes a link one-time, because [`super::finish`] refuses a second upload with "This item is
//! already uploaded.". A fresh link for the same pending item may be issued at any time (a
//! retry of `create media` with the same key); whichever upload finishes first wins.
//!
//! The route needs no Studio session: the link is the uploader's authority for that one file.
use super::{Item, State, kind};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, State as Extract},
    routing::put,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;

/// How long an upload link works.
pub(crate) const LINK_LIFE: chrono::Duration = chrono::Duration::minutes(15);
/// The route a link names, before its token.
const ROUTE_PREFIX: &str = "/api/v1/media/uploads/";
/// The token layout's version: its first byte.
const VERSION: u8 = 1;
/// Version, media id, uploader, size, SHA-256 digest, expiry (Unix seconds).
const CLAIMS_LEN: usize = 1 + 16 + 16 + 8 + 32 + 8;
const MAC_LEN: usize = 32;
const KEY_CONTEXT: &[u8] = b"studio media upload link v1";

pub(super) fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/media/uploads/{token}",
        // The handler reads the body itself, at most the item's declared size.
        put(upload).layer(DefaultBodyLimit::disable()),
    )
}

/// A link to upload one item's file.
#[derive(Clone, Debug)]
pub(crate) struct Link {
    /// The route and token, relative to the Studio origin.
    pub(crate) path: String,
    pub(crate) expires_at: DateTime<Utc>,
}

/// What a token binds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Claims {
    media: Uuid,
    uploader: Uuid,
    size: u64,
    sha256: [u8; 32],
    expires_at: i64,
}

/// A fresh upload link for `item`, which must still be uploading.
pub(crate) fn link(item: &Item) -> AppResult<Link> {
    if item.state != State::Uploading {
        return Err(AppError::Conflict("This item is already uploaded.".into()));
    }
    let expires_at = Utc::now() + LINK_LIFE;
    let claims = Claims {
        media: item.id,
        uploader: item.uploader,
        size: u64::try_from(item.size).map_err(anyhow::Error::from)?,
        sha256: digest_bytes(&item.sha256)?,
        expires_at: expires_at.timestamp(),
    };
    Ok(Link {
        path: format!("{ROUTE_PREFIX}{}", sign(&secret()?, &claims)),
        expires_at,
    })
}

fn digest_bytes(sha256: &str) -> AppResult<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(sha256, &mut out).map_err(anyhow::Error::from)?;
    Ok(out)
}

/// The Studio service secret every deployment already holds.
fn secret() -> AppResult<String> {
    studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .ok()
        .filter(|secret| secret.len() >= 32)
        .ok_or_else(|| {
            AppError::NotConfigured(
                "Media uploads are not available: Studio has no service secret. Set STUDIO_HARNESS_SERVICE_SECRET.".into(),
            )
        })
}

fn mac(secret: &str) -> Hmac<Sha256> {
    let mut derive =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    derive.update(KEY_CONTEXT);
    let key = derive.finalize().into_bytes();
    Hmac::<Sha256>::new_from_slice(&key).expect("HMAC takes a key of any length")
}

fn sign(secret: &str, claims: &Claims) -> String {
    let mut bytes = Vec::with_capacity(CLAIMS_LEN + MAC_LEN);
    bytes.push(VERSION);
    bytes.extend_from_slice(claims.media.as_bytes());
    bytes.extend_from_slice(claims.uploader.as_bytes());
    bytes.extend_from_slice(&claims.size.to_be_bytes());
    bytes.extend_from_slice(&claims.sha256);
    bytes.extend_from_slice(&claims.expires_at.to_be_bytes());
    let mut mac = mac(secret);
    mac.update(&bytes);
    bytes.extend_from_slice(&mac.finalize().into_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The claims of a token Studio signed, whether or not it expired. Anything else is `None`.
fn verify(secret: &str, token: &str) -> Option<Claims> {
    let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
    if bytes.len() != CLAIMS_LEN + MAC_LEN || bytes[0] != VERSION {
        return None;
    }
    let (claims, tag) = bytes.split_at(CLAIMS_LEN);
    let mut mac = mac(secret);
    mac.update(claims);
    mac.verify_slice(tag).ok()?;
    let field = |from: usize, to: usize| &claims[from..to];
    Some(Claims {
        media: Uuid::from_slice(field(1, 17)).ok()?,
        uploader: Uuid::from_slice(field(17, 33)).ok()?,
        size: u64::from_be_bytes(field(33, 41).try_into().ok()?),
        sha256: field(41, 73).try_into().ok()?,
        expires_at: i64::from_be_bytes(field(73, 81).try_into().ok()?),
    })
}

/// `PUT /api/v1/media/uploads/{token}`: takes the item's file, checks it and makes the item
/// ready ([`super::finish`]), and returns the item and where it shows.
async fn upload(
    Extract(state): Extract<AppState>,
    Path(token): Path<String>,
    body: Body,
) -> AppResult<Json<Value>> {
    let claims = verify(&secret()?, &token).ok_or(AppError::NotFound)?;
    let item = super::item(&state, claims.media).await?;
    let bound = item.uploader == claims.uploader
        && u64::try_from(item.size).ok() == Some(claims.size)
        && digest_bytes(&item.sha256).ok() == Some(claims.sha256);
    if !bound {
        return Err(AppError::NotFound);
    }
    match item.state {
        State::Uploading => {}
        State::Ready => return Err(AppError::Conflict("This item is already uploaded.".into())),
        State::Deleted => return Err(AppError::NotFound),
    }
    if Utc::now().timestamp() >= claims.expires_at {
        return Err(AppError::Invalid(
            "This upload link expired. Ask for a new link: create the item again with the same key, then upload within 15 minutes.".into(),
        ));
    }
    let limit = usize::try_from(claims.size).map_err(anyhow::Error::from)?;
    let bytes = axum::body::to_bytes(body, limit).await.map_err(|_| {
        AppError::Invalid(format!(
            "The file is larger than the {limit} bytes the item was created for. Create the item again with the file's size."
        ))
    })?;
    let ready = super::finish(&state, item.id, claims.uploader, bytes.to_vec()).await?;
    let attachments = super::attachments(&state, ready.id).await?;
    Ok(Json(json!({ "media": ready, "attachments": attachments })))
}

/// Decodes the inline fallback for chat-only clients: one `data:` URL of an image or an HTML
/// page of at most [`INLINE_BYTES`]. Returns the declared media type and the bytes.
pub(crate) fn inline_image(url: &str) -> AppResult<(String, Vec<u8>)> {
    let refused = || {
        AppError::Invalid(
            "Send the image, or the chart, table or prototype, as one data URL: data:image/png;base64,<data> or data:text/html;base64,<data>. A video needs the upload link.".into(),
        )
    };
    let rest = url.trim().strip_prefix("data:").ok_or_else(refused)?;
    let (header, data) = rest.split_once(',').ok_or_else(refused)?;
    let media_type = header.strip_suffix(";base64").ok_or_else(refused)?;
    let parsed = kind::MediaType::parse(media_type).ok_or_else(refused)?;
    if parsed.kind() == kind::Kind::Video {
        return Err(refused());
    }
    // Base64 is 4 characters for every 3 bytes: refuse an oversized one before decoding it.
    let compact: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let too_big = || {
        AppError::Invalid(
            "An inline file can be at most 1 MiB. Upload a larger one through the upload link."
                .into(),
        )
    };
    if compact.len() > INLINE_BYTES.div_ceil(3) * 4 {
        return Err(too_big());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(compact.trim_end_matches('='))
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(&compact))
        .map_err(|_| refused())?;
    if bytes.is_empty() {
        return Err(refused());
    }
    if bytes.len() > INLINE_BYTES {
        return Err(too_big());
    }
    Ok((parsed.as_str().to_owned(), bytes))
}

/// The largest inline image, in bytes: the walkthrough and feedback screenshot limit.
pub(crate) const INLINE_BYTES: usize = 1 << 20;

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "a-test-service-secret-of-32-chars-or-more";

    fn claims(expires_at: i64) -> Claims {
        Claims {
            media: Uuid::new_v4(),
            uploader: Uuid::new_v4(),
            size: 1234,
            sha256: [7; 32],
            expires_at,
        }
    }

    #[test]
    fn a_signed_token_reads_back_and_a_changed_one_does_not() {
        let claims = claims(Utc::now().timestamp() + 900);
        let token = sign(SECRET, &claims);
        assert_eq!(verify(SECRET, &token), Some(claims.clone()));
        assert_eq!(
            verify("another-secret-of-thirty-two-characters", &token),
            None
        );
        let mut bytes = URL_SAFE_NO_PAD.decode(&token).unwrap();
        bytes[40] ^= 1; // the size
        assert_eq!(verify(SECRET, &URL_SAFE_NO_PAD.encode(&bytes)), None);
        assert_eq!(verify(SECRET, "not-a-token"), None);
        assert_eq!(verify(SECRET, &token[..token.len() - 2]), None);
    }

    #[test]
    fn the_inline_fallback_takes_one_small_image() {
        let png = [0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0];
        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        );
        assert_eq!(
            inline_image(&url).unwrap(),
            ("image/png".into(), png.to_vec())
        );
        let page = b"<!doctype html><p>Hi</p>";
        let url = format!(
            "data:text/html;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(page)
        );
        assert_eq!(
            inline_image(&url).unwrap(),
            ("text/html".into(), page.to_vec())
        );
        for bad in [
            "image/png;base64,AAAA",
            "data:image/svg+xml;base64,PHN2Zz4=",
            "data:video/mp4;base64,AAAA",
            "data:image/png,plain",
            "data:image/png;base64,",
        ] {
            assert!(inline_image(bad).is_err(), "{bad}");
        }
        let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; INLINE_BYTES + 1]);
        let refused = inline_image(&format!("data:image/png;base64,{big}")).unwrap_err();
        assert!(refused.to_string().contains("1 MiB"), "{refused}");
    }
}
