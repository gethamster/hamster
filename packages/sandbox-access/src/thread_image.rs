//! The runtime's thread image for the owner's snapshot builds.
//!
//! A hosted build sandbox's Docker daemon (in the Kata guest) holds no registry
//! credential, so it cannot pull the thread image a snapshot is built on.
//! Access reads the registry with its own credential (the one it pushes
//! snapshots with) and streams that one image to the authenticated owner as an
//! image archive (OCI layout plus the `manifest.json` `docker load` reads).
//! Every document and blob is checked against its digest, starting from the
//! digest the runtime pins; the owner checks the archive again before loading
//! it. Only the runtime's configured thread image is served, never an
//! owner-chosen reference.
use crate::{
    ApiError, App,
    snapshot_push::{PushAuth, Registry},
};
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The largest thread image (the sum of its blobs) access serves.
const MAX_IMAGE: u64 = 16 * 1024 * 1024 * 1024;
/// The thread image archives access streams at once; each holds a registry
/// download for minutes. Another request is refused as busy (the owner retries).
const CONCURRENT: usize = 2;
static SERVING: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(CONCURRENT));
/// The longest access waits for a registry response or the next chunk of a blob.
const IDLE: std::time::Duration = std::time::Duration::from_secs(60);
/// The largest manifest or index access reads.
const MAX_DOCUMENT: usize = 4 * 1024 * 1024;
const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, \
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, \
    application/vnd.docker.distribution.manifest.v2+json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    runtime: String,
}

fn refused(status: StatusCode, code: &'static str) -> ApiError {
    ApiError(status, code)
}

/// A manifest or index as the registry stores it.
struct Document {
    digest: String,
    media_type: String,
    bytes: Vec<u8>,
    value: Value,
}

/// The single image a pinned thread image names.
struct Resolved {
    /// The pinned document, and the platform manifest when it is an index.
    documents: Vec<Document>,
    config: (String, u64),
    layers: Vec<(String, u64)>,
}

impl Resolved {
    fn manifest(&self) -> &Document {
        self.documents.last().expect("at least the pinned document")
    }
}

fn hex_of(digest: &str) -> Result<&str> {
    digest
        .strip_prefix("sha256:")
        .filter(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .context("invalid digest")
}

fn descriptor(value: &Value) -> Result<(String, u64)> {
    let digest = value["digest"].as_str().context("descriptor digest")?;
    hex_of(digest)?;
    let size = value["size"].as_u64().context("descriptor size")?;
    Ok((digest.to_owned(), size))
}

impl Registry {
    /// The manifest or index `digest`, checked against it.
    async fn document(&self, digest: &str) -> Result<Document> {
        let response = self
            .request(
                reqwest::Method::GET,
                &format!("{}/v2/{}/manifests/{digest}", self.base, self.name),
            )
            .header(reqwest::header::ACCEPT, ACCEPT)
            .timeout(IDLE)
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "the registry returned {} for {digest}",
            response.status()
        );
        let media_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = response.bytes().await?.to_vec();
        ensure!(bytes.len() <= MAX_DOCUMENT, "{digest} is too large");
        ensure!(
            format!("sha256:{:x}", Sha256::digest(&bytes)) == digest,
            "the registry's {digest} does not match its digest"
        );
        let value: Value = serde_json::from_slice(&bytes)?;
        let media_type = value["mediaType"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or(media_type);
        Ok(Document {
            digest: digest.to_owned(),
            media_type,
            bytes,
            value,
        })
    }

    /// The registry's response for blob `digest` (its body not yet read).
    async fn blob_response(&self, digest: &str) -> Result<reqwest::Response> {
        let request = self
            .request(
                reqwest::Method::GET,
                &format!("{}/v2/{}/blobs/{digest}", self.base, self.name),
            )
            .send();
        let response = tokio::time::timeout(IDLE, request)
            .await
            .with_context(|| format!("the registry did not answer for {digest}"))??;
        ensure!(
            response.status().is_success(),
            "the registry returned {} for {digest}",
            response.status()
        );
        Ok(response)
    }

    /// The one image `pinned` names: a manifest, or an index of exactly one
    /// image (attestations aside).
    async fn resolve(&self, pinned: &str) -> Result<Resolved> {
        let mut documents = vec![self.document(pinned).await?];
        if let Some(manifests) = documents[0].value["manifests"].as_array() {
            let images: Vec<&Value> = manifests
                .iter()
                .filter(|entry| entry["platform"]["os"] != "unknown")
                .collect();
            ensure!(
                images.len() == 1,
                "the thread image index names {} images; one is supported",
                images.len()
            );
            let (digest, _) = descriptor(images[0])?;
            documents.push(self.document(&digest).await?);
        }
        let manifest = &documents.last().expect("pinned").value;
        let config = descriptor(&manifest["config"])?;
        let layers = manifest["layers"]
            .as_array()
            .context("the manifest has no layers")?
            .iter()
            .map(descriptor)
            .collect::<Result<Vec<_>>>()?;
        Ok(Resolved {
            documents,
            config,
            layers,
        })
    }
}

/// The image config digest (hex) of a registry-pinned thread image, or `None`
/// for a local image ID or when the registry cannot say.
pub(crate) async fn config_digest(auth: PushAuth, thread: &str) -> Option<String> {
    let (repository, hex) = thread.rsplit_once("@sha256:")?;
    let registry = Registry::new(auth, repository).await.ok()?;
    let resolved = registry.resolve(&format!("sha256:{hex}")).await.ok()?;
    hex_of(&resolved.config.0).ok().map(str::to_owned)
}

/// One archive member: bytes access already holds, or a registry blob of a
/// size its descriptor gives.
enum Member {
    Bytes(String, Vec<u8>),
    Blob(String, u64),
}

impl Member {
    fn size(&self) -> u64 {
        match self {
            Member::Bytes(_, bytes) => bytes.len() as u64,
            Member::Blob(_, size) => *size,
        }
    }
}

fn blob_name(digest: &str) -> String {
    format!("blobs/sha256/{}", &digest[7..])
}

/// The archive's members in order: `oci-layout`, `index.json`,
/// `manifest.json`, the documents, then the config and layer blobs.
fn members(resolved: &Resolved) -> Result<Vec<Member>> {
    let pinned = &resolved.documents[0];
    let mut members = vec![
        Member::Bytes(
            "oci-layout".into(),
            br#"{"imageLayoutVersion":"1.0.0"}"#.to_vec(),
        ),
        Member::Bytes(
            "index.json".into(),
            serde_json::to_vec(&json!({"schemaVersion": 2,
                "mediaType": "application/vnd.oci.image.index.v1+json",
                "manifests": [{"mediaType": pinned.media_type, "digest": pinned.digest,
                               "size": pinned.bytes.len()}]}))?,
        ),
        Member::Bytes(
            "manifest.json".into(),
            serde_json::to_vec(&json!([{
                "Config": blob_name(&resolved.config.0),
                "RepoTags": null,
                "Layers": resolved.layers.iter().map(|(digest, _)| blob_name(digest)).collect::<Vec<_>>(),
            }]))?,
        ),
    ];
    for document in &resolved.documents {
        members.push(Member::Bytes(
            blob_name(&document.digest),
            document.bytes.clone(),
        ));
    }
    for (digest, size) in std::iter::once(&resolved.config).chain(&resolved.layers) {
        members.push(Member::Blob(digest.clone(), *size));
    }
    Ok(members)
}

/// The ustar header of a member.
fn header(name: &str, size: u64) -> Result<bytes::Bytes> {
    let mut header = tar::Header::new_ustar();
    header.set_path(name)?;
    header.set_size(size);
    header.set_mode(0o644);
    header.set_cksum();
    Ok(bytes::Bytes::copy_from_slice(header.as_bytes()))
}

/// The zero bytes that end a member's data on a 512-byte block.
fn padding(size: u64) -> bytes::Bytes {
    bytes::Bytes::from(vec![0; ((512 - size % 512) % 512) as usize])
}

/// The archive's length: each member's header, data and padding, then the
/// two zero blocks that end a tar archive.
fn archive_length(members: &[Member]) -> u64 {
    members
        .iter()
        .map(|member| 512 + member.size().div_ceil(512) * 512)
        .sum::<u64>()
        + 1024
}

/// The archive as a stream: documents from memory and each blob straight from
/// the registry, checked against its descriptor's size and digest as it
/// passes, so access writes nothing to disk. A blob that does not match, or a
/// registry that stalls for [`IDLE`], ends the stream with an error (the
/// owner then has a truncated archive, which it refuses).
fn archive(
    registry: Registry,
    members: Vec<Member>,
) -> impl futures::Stream<Item = std::io::Result<bytes::Bytes>> + Send + 'static {
    fn io(error: impl std::fmt::Display) -> std::io::Error {
        std::io::Error::other(error.to_string())
    }
    async_stream::try_stream! {
        for member in members {
            match member {
                Member::Bytes(name, bytes) => {
                    let size = bytes.len() as u64;
                    yield header(&name, size).map_err(io)?;
                    yield bytes::Bytes::from(bytes);
                    yield padding(size);
                }
                Member::Blob(digest, size) => {
                    yield header(&blob_name(&digest), size).map_err(io)?;
                    let response = registry.blob_response(&digest).await.map_err(io)?;
                    let mut hasher = Sha256::new();
                    let mut read = 0u64;
                    let mut body = response.bytes_stream();
                    while let Some(chunk) = tokio::time::timeout(IDLE, body.next())
                        .await
                        .map_err(|_| io(format!("the registry stalled on {digest}")))?
                    {
                        let chunk = chunk.map_err(io)?;
                        read += chunk.len() as u64;
                        if read > size {
                            Err(io(format!("{digest} is larger than its descriptor")))?;
                        }
                        hasher.update(&chunk);
                        yield chunk;
                    }
                    if read != size || format!("sha256:{:x}", hasher.finalize()) != digest {
                        Err(io(format!("the registry's {digest} does not match its digest")))?;
                    }
                    yield padding(size);
                }
            }
        }
        yield bytes::Bytes::from(vec![0; 1024]);
    }
}

/// `GET /v1/owner/thread-image?runtime=<runtime>`: the runtime's thread image
/// as an image archive, for the authenticated owner.
pub async fn download(
    State(app): State<App>,
    Query(target): Query<Target>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let principal = app.identity.authenticate(&app.store, &headers).await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| refused(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(refused(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != crate::store::Caller::Owner {
        return Err(refused(StatusCode::FORBIDDEN, "owner_required"));
    }
    let auth = app
        .config
        .snapshot_push
        .ok_or(refused(StatusCode::NOT_FOUND, "snapshot_push_disabled"))?;
    let runtime = crate::runtime::Runtime::parse(&target.runtime)
        .ok_or(refused(StatusCode::BAD_REQUEST, "invalid_runtime"))?;
    let config = app
        .config
        .for_runtime(runtime)
        .map_err(|_| refused(StatusCode::BAD_REQUEST, "invalid_runtime"))?;
    let thread = config
        .thread_image()
        .ok_or(refused(StatusCode::CONFLICT, "no_thread_image"))?
        .to_owned();
    let Some((repository, hex)) = thread.rsplit_once("@sha256:") else {
        return Err(refused(
            StatusCode::CONFLICT,
            "thread_image_not_in_registry",
        ));
    };
    let permit = app
        .limits
        .admit(&binding.tenant_id, crate::limits::LIFECYCLE_LIMIT)
        .await?;
    let serving = SERVING
        .try_acquire()
        .map_err(|_| refused(StatusCode::TOO_MANY_REQUESTS, "thread_image_busy"))?;
    let unavailable = |error: anyhow::Error| {
        tracing::warn!(%error, %thread, "thread image unavailable");
        refused(StatusCode::BAD_GATEWAY, "thread_image_unavailable")
    };
    let registry = Registry::new(auth, repository).await.map_err(unavailable)?;
    let resolved = registry
        .resolve(&format!("sha256:{hex}"))
        .await
        .map_err(unavailable)?;
    let total: u64 = std::iter::once(&resolved.config)
        .chain(&resolved.layers)
        .map(|(_, size)| *size)
        .sum();
    if total > MAX_IMAGE {
        return Err(refused(
            StatusCode::PAYLOAD_TOO_LARGE,
            "thread_image_too_large",
        ));
    }
    let members = members(&resolved).map_err(unavailable)?;
    let length = archive_length(&members);
    tracing::info!(%thread, manifest = %resolved.manifest().digest, bytes = length, "thread image served");
    // The permits live until the body ends.
    let stream = archive(registry, members);
    let body = async_stream::stream! {
        let _keep = (permit, serving);
        let mut stream = std::pin::pin!(stream);
        while let Some(chunk) = stream.next().await {
            if let Err(error) = &chunk {
                tracing::warn!(%error, "thread image stream failed");
            }
            yield chunk;
        }
    };
    Response::builder()
        .header(header::CONTENT_TYPE, "application/x-tar")
        .header(header::CONTENT_LENGTH, length)
        .body(Body::from_stream(body))
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "archive_failed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry that serves `blob` for every blob request.
    async fn registry(blob: &'static [u8]) -> Registry {
        let app = axum::Router::new().route(
            "/v2/{a}/{b}/blobs/{digest}",
            axum::routing::get(move || async move { blob }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test fixture");
        let port = listener.local_addr().expect("test fixture").port();
        tokio::spawn(async move { axum::serve(listener, app).await.expect("test fixture") });
        Registry::new(PushAuth::None, &format!("127.0.0.1:{port}/a/b"))
            .await
            .expect("test fixture")
    }

    async fn collect(registry: Registry, members: Vec<Member>) -> std::io::Result<Vec<u8>> {
        let mut stream = std::pin::pin!(archive(registry, members));
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        Ok(bytes)
    }

    #[tokio::test]
    async fn the_archive_streams_checked_blobs_at_its_announced_length() {
        const LAYER: &[u8] = b"layer bytes that are not a multiple of 512";
        let digest = format!("sha256:{:x}", Sha256::digest(LAYER));
        let members = vec![
            Member::Bytes("index.json".into(), b"{}".to_vec()),
            Member::Blob(digest.clone(), LAYER.len() as u64),
        ];
        let length = archive_length(&members);
        let bytes = collect(registry(LAYER).await, members)
            .await
            .expect("archive");
        assert_eq!(bytes.len() as u64, length);
        let mut archive = tar::Archive::new(bytes.as_slice());
        let entries: Vec<(String, Vec<u8>)> = archive
            .entries()
            .expect("entries")
            .map(|entry| {
                let mut entry = entry.expect("entry");
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut data).expect("data");
                (entry.path().expect("path").display().to_string(), data)
            })
            .collect();
        assert_eq!(
            entries,
            [
                ("index.json".to_owned(), b"{}".to_vec()),
                (blob_name(&digest), LAYER.to_vec())
            ]
        );
    }

    #[tokio::test]
    async fn a_blob_that_does_not_match_its_digest_ends_the_stream() {
        let digest = format!("sha256:{:x}", Sha256::digest(b"expected"));
        let members = vec![Member::Blob(digest, 8)];
        assert!(collect(registry(b"tampered").await, members).await.is_err());
    }
}
