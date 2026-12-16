//! Home images reach Slack as files the app uploads without sharing them in any channel, and
//! blocks name them as `slack_file`: Slack cannot fetch from a private instance, so an
//! `image_url` would not load. The same bytes upload once per install; a picture of the
//! same numbers is the same file.
use super::super::api;
use crate::error::AppResult;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use uuid::Uuid;

/// At most this many uploaded files are remembered; the oldest is forgotten first.
const REMEMBERED: usize = 2048;

type Key = (Uuid, [u8; 32]);

#[derive(Default)]
struct Uploaded {
    files: HashMap<Key, (String, u64)>,
    tick: u64,
}

static UPLOADED: LazyLock<Mutex<Uploaded>> = LazyLock::new(Mutex::default);

fn key(install: Uuid, bytes: &[u8]) -> Key {
    (install, Sha256::digest(bytes).into())
}

pub(super) fn remembered(key: &Key) -> Option<String> {
    let mut cache = UPLOADED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.tick += 1;
    let tick = cache.tick;
    cache.files.get_mut(key).map(|(file, used)| {
        *used = tick;
        file.clone()
    })
}

pub(super) fn remember(key: Key, file: &str) {
    let mut cache = UPLOADED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.tick += 1;
    let tick = cache.tick;
    if cache.files.len() >= REMEMBERED
        && let Some(oldest) = cache
            .files
            .iter()
            .min_by_key(|(_, (_, used))| *used)
            .map(|(k, _)| *k)
    {
        cache.files.remove(&oldest);
    }
    cache.files.insert(key, (file.to_owned(), tick));
}

/// Forgets every file of `install`, after Slack said one of them is gone.
pub(super) fn forget(install: Uuid) {
    let mut cache = UPLOADED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.files.retain(|(owner, _), _| *owner != install);
}

async fn upload_file(
    token: &str,
    key: Key,
    bytes: Vec<u8>,
    name: &str,
    media_type: &str,
    alt: &str,
) -> AppResult<String> {
    let length = bytes.len() as u64;
    let stream =
        futures::stream::once(
            async move { Ok::<_, std::io::Error>(axum::body::Bytes::from(bytes)) },
        );
    let id = api::stage_external_file(
        token,
        &api::StagedUpload {
            filename: name,
            content_type: media_type,
            length,
            alt_txt: Some(alt),
        },
        stream,
    )
    .await?;
    // No channel: the file stays private to the app, and only its own views show it.
    api::call(
        token,
        "files.completeUploadExternal",
        json!({"files":[{"id":id,"title":name}]}),
    )
    .await?;
    remember(key, &id);
    Ok(id)
}

/// The Slack file id for `bytes`, uploading them the first time.
pub(super) async fn file(
    token: &str,
    install: Uuid,
    bytes: Vec<u8>,
    name: &str,
    media_type: &str,
    alt: &str,
) -> AppResult<String> {
    let key = key(install, &bytes);
    if let Some(file) = remembered(&key) {
        return Ok(file);
    }
    upload_file(token, key, bytes, name, media_type, alt).await
}

/// A PNG the app drew, as a Slack file id.
pub(super) async fn png(
    token: &str,
    install: Uuid,
    bytes: Vec<u8>,
    name: &str,
    alt: &str,
) -> AppResult<String> {
    file(token, install, bytes, name, "image/png", alt).await
}

/// A pre-encoded PNG with a precomputed SHA-256 digest, avoiding re-hashing and cloning on warm
/// hits while still recovering automatically after [`forget`].
pub(super) async fn png_cached(
    token: &str,
    install: Uuid,
    sha256: [u8; 32],
    bytes: &[u8],
    name: &str,
    alt: &str,
) -> AppResult<String> {
    let key = (install, sha256);
    if let Some(file) = remembered(&key) {
        return Ok(file);
    }
    upload_file(token, key, bytes.to_vec(), name, "image/png", alt).await
}

/// An image block showing an uploaded file.
pub(super) fn block(file: &str, alt: &str) -> Value {
    json!({"type":"image","slack_file":{"id":file},"alt_text":super::cut(alt, 1900)})
}

/// A small image element (for context blocks) showing an uploaded file.
pub(super) fn element(file: &str, alt: &str) -> Value {
    json!({"type":"image","slack_file":{"id":file},"alt_text":super::cut(alt, 1900)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_bytes_are_one_file_per_install() {
        let install = Uuid::new_v4();
        let k = key(install, b"pulse");
        assert!(remembered(&k).is_none());
        remember(k, "F1");
        assert_eq!(remembered(&key(install, b"pulse")).as_deref(), Some("F1"));
        assert!(remembered(&key(Uuid::new_v4(), b"pulse")).is_none());
        forget(install);
        assert!(remembered(&k).is_none());
    }

    #[tokio::test]
    async fn png_cached_hits_memory_and_clears_on_forget() {
        let install = Uuid::new_v4();
        let icon = super::super::charts::kind_icon_cached(super::super::charts::Kind::Build);
        remember((install, icon.sha256), "F_ICON_1");
        let file = png_cached(
            "invalid-token",
            install,
            icon.sha256,
            &icon.bytes,
            "build.png",
            "Building",
        )
        .await
        .expect("warm cache hit must not call Slack");
        assert_eq!(file, "F_ICON_1");

        forget(install);
        assert!(
            remembered(&(install, icon.sha256)).is_none(),
            "forget must evict cached kind icon so next upload recovers"
        );
        // Re-populating (as a fresh upload does) restores the warm path.
        remember((install, icon.sha256), "F_ICON_2");
        let recovered = png_cached(
            "invalid-token",
            install,
            icon.sha256,
            &icon.bytes,
            "build.png",
            "Building",
        )
        .await
        .expect("recovered cache hit");
        assert_eq!(recovered, "F_ICON_2");
        forget(install);
    }
}
