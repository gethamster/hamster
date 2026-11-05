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
use std::path::Path;

/// The largest thread image (the sum of its blobs) access serves.
const MAX_IMAGE: u64 = 16 * 1024 * 1024 * 1024;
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

    /// Downloads blob `digest` of `size` bytes to `path`, checked against both.
    async fn download(&self, digest: &str, size: u64, path: &Path) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let response = self
            .request(
                reqwest::Method::GET,
                &format!("{}/v2/{}/blobs/{digest}", self.base, self.name),
            )
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "the registry returned {} for {digest}",
            response.status()
        );
        let mut file = tokio::fs::File::create(path).await?;
        let mut hasher = Sha256::new();
        let mut read = 0u64;
        let mut body = response.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            read += chunk.len() as u64;
            ensure!(read <= size, "{digest} is larger than its descriptor");
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        ensure!(
            read == size && format!("sha256:{:x}", hasher.finalize()) == digest,
            "the registry's {digest} does not match its digest"
        );
        Ok(())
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

/// Writes the archive: `oci-layout`, `index.json`, `manifest.json` and blobs.
fn write_archive(path: &Path, blobs: &Path, resolved: &Resolved) -> Result<()> {
    let mut builder = tar::Builder::new(std::fs::File::create(path)?);
    let mut add = |name: &str, bytes: &[u8]| -> Result<()> {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes)?;
        Ok(())
    };
    let pinned = &resolved.documents[0];
    add("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#)?;
    add(
        "index.json",
        &serde_json::to_vec(&json!({"schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [{"mediaType": pinned.media_type, "digest": pinned.digest,
                           "size": pinned.bytes.len()}]}))?,
    )?;
    let blob = |digest: &str| format!("blobs/sha256/{}", &digest[7..]);
    add(
        "manifest.json",
        &serde_json::to_vec(&json!([{
            "Config": blob(&resolved.config.0),
            "RepoTags": null,
            "Layers": resolved.layers.iter().map(|(digest, _)| blob(digest)).collect::<Vec<_>>(),
        }]))?,
    )?;
    for document in &resolved.documents {
        add(&blob(&document.digest), &document.bytes)?;
    }
    for (digest, _) in std::iter::once(&resolved.config).chain(&resolved.layers) {
        let file = std::fs::File::open(blobs.join(&digest[7..]))?;
        let mut header = tar::Header::new_ustar();
        header.set_size(file.metadata()?.len());
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, blob(digest), file)?;
    }
    builder.into_inner()?.sync_all()?;
    Ok(())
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
    let permit = app.limits.admit(&binding.tenant_id).await?;
    let unavailable = |error: anyhow::Error| {
        tracing::warn!(%error, %thread, "thread image unavailable");
        refused(StatusCode::BAD_GATEWAY, "thread_image_unavailable")
    };
    let directory = tempfile::tempdir()
        .map_err(|_| refused(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"))?;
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
    let blobs = directory.path().join("blobs");
    std::fs::create_dir_all(&blobs)
        .map_err(|_| refused(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"))?;
    for (digest, size) in std::iter::once(&resolved.config).chain(&resolved.layers) {
        registry
            .download(digest, *size, &blobs.join(&digest[7..]))
            .await
            .map_err(unavailable)?;
    }
    let archive = directory.path().join("thread-image.tar");
    let written = archive.clone();
    let manifest = resolved.manifest().digest.clone();
    tokio::task::spawn_blocking(move || {
        write_archive(&written, &blobs, &resolved)?;
        std::fs::remove_dir_all(&blobs)?;
        anyhow::Ok(())
    })
    .await
    .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "archive_failed"))?
    .map_err(unavailable)?;
    let file = tokio::fs::File::open(&archive)
        .await
        .map_err(|_| refused(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"))?;
    let length = file
        .metadata()
        .await
        .map_err(|_| refused(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"))?
        .len();
    tracing::info!(%thread, %manifest, bytes = length, "thread image served");
    // The temporary directory and the stream permit live until the body ends.
    let body = async_stream::stream! {
        let _keep = (directory, permit);
        let mut reader = tokio::io::BufReader::with_capacity(1 << 20, file);
        loop {
            use tokio::io::AsyncReadExt;
            let mut chunk = vec![0; 1 << 20];
            match reader.read(&mut chunk).await {
                Ok(0) => break,
                Ok(read) => {
                    chunk.truncate(read);
                    yield Ok::<_, std::io::Error>(bytes::Bytes::from(chunk));
                }
                Err(error) => {
                    yield Err(error);
                    break;
                }
            }
        }
    };
    Response::builder()
        .header(header::CONTENT_TYPE, "application/x-tar")
        .header(header::CONTENT_LENGTH, length)
        .body(Body::from_stream(body))
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "archive_failed"))
}
