//! Owner-built project snapshots, verified and pushed by access.
//!
//! A tenant's lifecycle owner uploads one image archive (`docker save` of the
//! snapshot and the thread-minion image it was built on, OCI layout) for one of
//! its projects. Access alone chooses the destination,
//! `<runtime snapshot prefix>/<authenticated tenant>/<project UUID>`, checks
//! that the archive holds the runtime's current thread-minion image (by content
//! digest) and a snapshot that only adds layers to it without changing how it
//! starts, and pushes the snapshot with its own registry credential, which never
//! leaves access. It answers `<repository>@sha256:<manifest digest>`.
use crate::{ApiError, App, project_snapshot::snapshot_repository};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// The largest snapshot archive access accepts.
pub const MAX_UPLOAD_BYTES: u64 = 24 * 1024 * 1024 * 1024;
/// The most archive entries access reads.
const MAX_ENTRIES: usize = 4096;
/// The largest JSON document (index, manifest, config) access parses.
const MAX_DOCUMENT: u64 = 4 * 1024 * 1024;
/// The longest a small registry request (not a blob transfer) may take.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";

/// How access authenticates to the snapshot registry.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PushAuth {
    /// A local development registry without authentication.
    None,
    /// The access service's own Google identity (GKE Workload Identity, or a
    /// standalone VM's service account) from the metadata server.
    GoogleMetadata,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    runtime: String,
    project: Uuid,
    /// Push to the project's candidate repository (checked on the target
    /// runtime before the owner pushes it to the served repository).
    #[serde(default)]
    candidate: bool,
}

fn refused(status: StatusCode, code: &'static str) -> ApiError {
    ApiError(status, code)
}

/// A refused upload: the code, and for a snapshot that failed verification the
/// reason, so the owner can record why. The reason describes only the owner's
/// own archive.
#[derive(Debug)]
pub struct Refusal(ApiError, Option<String>);

impl From<ApiError> for Refusal {
    fn from(error: ApiError) -> Self {
        Self(error, None)
    }
}

impl axum::response::IntoResponse for Refusal {
    fn into_response(self) -> axum::response::Response {
        let Self(ApiError(status, code), reason) = self;
        let message = reason.unwrap_or_else(|| code.to_owned());
        (
            status,
            Json(json!({"error": {"code": code, "message": message}})),
        )
            .into_response()
    }
}

/// `POST /v1/owner/project-snapshots?runtime=<runtime>&project=<uuid>`, body the archive.
pub async fn upload(
    State(app): State<App>,
    Query(target): Query<Target>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, Refusal> {
    let principal = app.identity.authenticate(&app.store, &headers).await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| refused(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(refused(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != crate::store::Caller::Owner {
        return Err(refused(StatusCode::FORBIDDEN, "owner_required").into());
    }
    let auth = app
        .config
        .snapshot_push
        .ok_or(refused(StatusCode::NOT_FOUND, "snapshot_push_disabled"))?;
    let runtime = crate::runtime::Runtime::parse(&target.runtime)
        .ok_or(refused(StatusCode::BAD_REQUEST, "invalid_runtime"))?;
    if target.project.is_nil() {
        return Err(refused(StatusCode::BAD_REQUEST, "invalid_project").into());
    }
    let config = app
        .config
        .for_runtime(runtime)
        .map_err(|_| refused(StatusCode::BAD_REQUEST, "invalid_runtime"))?;
    let (Some(prefix), Some(thread)) = (config.snapshot_prefix(), config.thread_image()) else {
        return Err(refused(StatusCode::CONFLICT, "no_snapshot_registry").into());
    };
    let repository = if target.candidate {
        crate::project_snapshot::candidate_repository(&prefix, &binding.tenant_id, target.project)
    } else {
        snapshot_repository(&prefix, &binding.tenant_id, target.project)
    };
    if headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|length| length > MAX_UPLOAD_BYTES)
    {
        return Err(refused(StatusCode::PAYLOAD_TOO_LARGE, "snapshot_too_large").into());
    }
    let _permit = app
        .limits
        .admit(&binding.tenant_id, crate::limits::LIFECYCLE_LIMIT)
        .await?;
    let directory = tempfile::tempdir()
        .map_err(|_| refused(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"))?;
    let archive = directory.path().join("snapshot.tar");
    receive(body, &archive).await?;
    let layout = directory.path().join("layout");
    // A daemon that loaded the thread image (rather than pulling it) saves it
    // with a manifest of its own; its config digest still names the image.
    let thread_config = crate::thread_image::config_digest(auth, thread).await;
    let thread = thread.to_owned();
    let image = tokio::task::spawn_blocking(move || {
        unpack(&archive, &layout)?;
        std::fs::remove_file(&archive)?;
        select_with(&layout, &thread, thread_config.as_deref())
    })
    .await
    .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "verification_failed"))?
    .map_err(|error| {
        tracing::info!(%error, tenant = %binding.tenant_id, project = %target.project, "snapshot refused");
        Refusal(
            refused(StatusCode::UNPROCESSABLE_ENTITY, "invalid_snapshot"),
            Some(format!("{error:#}").chars().take(500).collect()),
        )
    })?;
    let pushed = push(auth, &repository, &directory.path().join("layout"), &image)
        .await
        .map_err(|error| {
            tracing::warn!(%error, %repository, "snapshot push failed");
            refused(StatusCode::BAD_GATEWAY, "snapshot_push_failed")
        })?;
    tracing::info!(image = %pushed, "snapshot pushed");
    Ok(Json(json!({ "image": pushed })))
}

/// Streams the request body to `path`, refusing more than [`MAX_UPLOAD_BYTES`].
async fn receive(body: Body, path: &Path) -> Result<(), ApiError> {
    use tokio::io::AsyncWriteExt;
    let unavailable = || refused(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable");
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|_| unavailable())?;
    let mut stream = body.into_data_stream();
    let mut size = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| refused(StatusCode::BAD_REQUEST, "upload_interrupted"))?;
        size += chunk.len() as u64;
        if size > MAX_UPLOAD_BYTES {
            return Err(refused(StatusCode::PAYLOAD_TOO_LARGE, "snapshot_too_large"));
        }
        file.write_all(&chunk).await.map_err(|_| unavailable())?;
    }
    file.flush().await.map_err(|_| unavailable())?;
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Extracts `index.json` and the content-addressed blobs of an OCI layout,
/// checking each blob's digest. Other entries (links, `manifest.json`) are
/// ignored; nothing is written outside `layout`.
fn unpack(archive: &Path, layout: &Path) -> Result<()> {
    std::fs::create_dir_all(layout.join("blobs"))?;
    let mut archive = tar::Archive::new(std::fs::File::open(archive)?);
    for (count, entry) in archive.entries()?.enumerate() {
        ensure!(count < MAX_ENTRIES, "too many archive entries");
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.to_string_lossy().into_owned();
        let target = match path.trim_start_matches("./") {
            "index.json" => {
                ensure!(entry.size() <= MAX_DOCUMENT, "index.json is too large");
                layout.join("index.json")
            }
            name => match name.strip_prefix("blobs/sha256/") {
                Some(hex) if is_hex64(hex) => layout.join("blobs").join(hex),
                _ => continue,
            },
        };
        let mut file = std::fs::File::create(&target)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 1 << 20];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            file.write_all(&buffer[..read])?;
        }
        if let Some(hex) = target
            .parent()
            .filter(|parent| parent.ends_with("blobs"))
            .and(target.file_name())
        {
            ensure!(
                hex::encode(hasher.finalize()) == hex.to_string_lossy(),
                "blob digest does not match its content"
            );
        }
    }
    ensure!(
        layout.join("index.json").is_file(),
        "the archive has no OCI index"
    );
    Ok(())
}

fn blob_path(layout: &Path, digest: &str) -> Result<PathBuf> {
    let hex = digest
        .strip_prefix("sha256:")
        .filter(|hex| is_hex64(hex))
        .context("invalid digest")?;
    let path = layout.join("blobs").join(hex);
    ensure!(path.is_file(), "the archive lacks blob {digest}");
    Ok(path)
}

fn document(layout: &Path, digest: &str) -> Result<(Vec<u8>, Value)> {
    let path = blob_path(layout, digest)?;
    ensure!(
        std::fs::metadata(&path)?.len() <= MAX_DOCUMENT,
        "document is too large"
    );
    let bytes = std::fs::read(path)?;
    let value = serde_json::from_slice(&bytes)?;
    Ok((bytes, value))
}

/// One image of the archive: its manifest digest, config digest and config.
#[derive(Debug)]
pub struct Image {
    manifest: String,
    config_digest: String,
    config: Value,
    layers: Vec<String>,
}

fn images(layout: &Path) -> Result<Vec<Image>> {
    let index: Value = serde_json::from_slice(&std::fs::read(layout.join("index.json"))?)?;
    let mut pending: Vec<Value> = index["manifests"]
        .as_array()
        .context("index.json has no manifests")?
        .clone();
    let mut images = Vec::new();
    let mut depth = 0;
    while !pending.is_empty() {
        ensure!(
            depth < 3 && pending.len() <= 64,
            "the archive index is too deep"
        );
        depth += 1;
        let mut next = Vec::new();
        for descriptor in pending {
            let digest = descriptor["digest"].as_str().context("descriptor digest")?;
            if descriptor["platform"]["os"] == "unknown" {
                continue; // An attestation, not an image.
            }
            let (bytes, value) = document(layout, digest)?;
            ensure!(
                sha256_hex(&bytes) == digest[7..],
                "manifest digest mismatch"
            );
            if let Some(manifests) = value["manifests"].as_array() {
                next.extend(manifests.iter().cloned());
                continue;
            }
            let config_digest = value["config"]["digest"]
                .as_str()
                .context("manifest config")?
                .to_owned();
            let (_, config) = document(layout, &config_digest)?;
            let layers = value["layers"]
                .as_array()
                .context("manifest layers")?
                .iter()
                .map(|layer| layer["digest"].as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .context("layer digest")?;
            images.push(Image {
                manifest: digest.to_owned(),
                config_digest,
                config,
                layers,
            });
        }
        pending = next;
    }
    Ok(images)
}

/// The 64 hex digits of a `sha256:<hex>` image ID or `<repository>@sha256:<hex>`.
fn digest_of(reference: &str) -> Option<&str> {
    let hex = match reference.rsplit_once("@sha256:") {
        Some((_, hex)) => hex,
        None => reference.strip_prefix("sha256:")?,
    };
    is_hex64(hex).then_some(hex)
}

/// The fields that decide how a sandbox starts from an image.
fn runtime_fields(config: &Value) -> Value {
    let inner = &config["config"];
    json!([
        inner["WorkingDir"],
        inner["User"],
        inner["Entrypoint"],
        inner["Cmd"],
        inner["Env"],
        config["os"],
        config["architecture"],
        config["variant"],
    ])
}

/// The snapshot of the archive, verified against the runtime's thread image
/// `thread`: the archive holds that exact image (manifest or config digest),
/// and exactly one other image whose layers extend it and which starts the
/// same way.
pub fn select(layout: &Path, thread: &str) -> Result<Image> {
    select_with(layout, thread, None)
}

/// [`select`], also accepting the thread image by `config`, its image config
/// digest (hex), which access read from the registry.
pub fn select_with(layout: &Path, thread: &str, config: Option<&str>) -> Result<Image> {
    let wanted = digest_of(thread).context("the runtime's thread image is not pinned")?;
    let images = images(layout)?;
    let (bases, others): (Vec<Image>, Vec<Image>) = images.into_iter().partition(|image| {
        let config_hex = image.config_digest.get(7..);
        image.manifest[7..] == *wanted
            || config_hex == Some(wanted)
            || (config.is_some() && config_hex == config)
    });
    let base = bases
        .first()
        .context("the archive does not hold the runtime's current thread image")?;
    let mut others: Vec<Image> = others
        .into_iter()
        .filter(|image| image.config_digest != base.config_digest)
        .collect();
    ensure!(
        others.len() == 1,
        "the archive must hold exactly one snapshot"
    );
    let snapshot = others.remove(0);
    let diff_ids = |image: &Image| -> Result<Vec<String>> {
        Ok(serde_json::from_value(
            image.config["rootfs"]["diff_ids"].clone(),
        )?)
    };
    let (base_layers, layers) = (diff_ids(base)?, diff_ids(&snapshot)?);
    ensure!(
        !base_layers.is_empty()
            && layers.len() > base_layers.len()
            && layers.starts_with(&base_layers),
        "the snapshot's layers do not extend the thread image"
    );
    ensure!(
        snapshot.layers.len() == layers.len(),
        "the snapshot manifest and config disagree"
    );
    ensure!(
        runtime_fields(&snapshot.config) == runtime_fields(&base.config),
        "the snapshot changes how the sandbox starts"
    );
    Ok(snapshot)
}

/// A registry endpoint for `repository` (`host[:port]/name`).
pub(crate) struct Registry {
    pub(crate) http: reqwest::Client,
    pub(crate) base: String,
    pub(crate) name: String,
    authorization: Option<String>,
}

impl Registry {
    pub(crate) async fn new(auth: PushAuth, repository: &str) -> Result<Self> {
        let (host, name) = repository.split_once('/').context("repository host")?;
        let local =
            host.starts_with("localhost:") || host == "localhost" || host.starts_with("127.0.0.1");
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()?;
        let authorization = match auth {
            PushAuth::None => None,
            PushAuth::GoogleMetadata => Some(format!("Bearer {}", google_token(&http).await?)),
        };
        Ok(Self {
            http,
            base: format!("{}://{host}", if local { "http" } else { "https" }),
            name: name.to_owned(),
            authorization,
        })
    }

    pub(crate) fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, url);
        match &self.authorization {
            Some(value) => request.header(reqwest::header::AUTHORIZATION, value),
            None => request,
        }
    }

    async fn blob(&self, path: &Path, digest: &str) -> Result<()> {
        let url = format!("{}/v2/{}/blobs/{digest}", self.base, self.name);
        if self
            .request(reqwest::Method::HEAD, &url)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?
            .status()
            .is_success()
        {
            return Ok(());
        }
        let started = self
            .request(
                reqwest::Method::POST,
                &format!("{}/v2/{}/blobs/uploads/", self.base, self.name),
            )
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?;
        ensure!(
            started.status() == reqwest::StatusCode::ACCEPTED,
            "upload start returned {}",
            started.status()
        );
        let location = started
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .context("upload location")?;
        let mut location = if location.starts_with('/') {
            format!("{}{location}", self.base)
        } else {
            location.to_owned()
        };
        location.push(if location.contains('?') { '&' } else { '?' });
        location.push_str(&format!("digest={digest}"));
        let file = tokio::fs::File::open(path).await?;
        let size = file.metadata().await?.len();
        let finished = self
            .request(reqwest::Method::PUT, &location)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(reqwest::Body::from(file))
            .send()
            .await?;
        ensure!(
            finished.status() == reqwest::StatusCode::CREATED,
            "blob upload returned {}",
            finished.status()
        );
        Ok(())
    }

    async fn manifest(&self, bytes: Vec<u8>, digest: &str) -> Result<()> {
        let response = self
            .request(
                reqwest::Method::PUT,
                &format!("{}/v2/{}/manifests/{digest}", self.base, self.name),
            )
            .header(reqwest::header::CONTENT_TYPE, OCI_MANIFEST)
            .body(bytes)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?;
        ensure!(
            response.status() == reqwest::StatusCode::CREATED,
            "manifest upload returned {}",
            response.status()
        );
        Ok(())
    }
}

/// An access token for access's own Google service account.
async fn google_token(http: &reqwest::Client) -> Result<String> {
    let value: Value = http
        .get("http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token")
        .header("Metadata-Flavor", "Google")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    value["access_token"]
        .as_str()
        .map(str::to_owned)
        .context("metadata server returned no token")
}

/// The OCI media type of a layer blob, from its first bytes.
fn layer_type(path: &Path) -> Result<&'static str> {
    let mut magic = [0u8; 4];
    let read = std::fs::File::open(path)?.read(&mut magic)?;
    Ok(match &magic[..read] {
        [0x1f, 0x8b, ..] => "application/vnd.oci.image.layer.v1.tar+gzip",
        [0x28, 0xb5, 0x2f, 0xfd] => "application/vnd.oci.image.layer.v1.tar+zstd",
        _ => "application/vnd.oci.image.layer.v1.tar",
    })
}

/// The OCI manifest access pushes for `image`: its own config and layer blobs.
fn manifest(layout: &Path, image: &Image) -> Result<Vec<u8>> {
    let descriptor = |digest: &str, media: &str| -> Result<Value> {
        let size = std::fs::metadata(blob_path(layout, digest)?)?.len();
        Ok(json!({"mediaType": media, "digest": digest, "size": size}))
    };
    let mut layers = Vec::new();
    for layer in &image.layers {
        layers.push(descriptor(layer, layer_type(&blob_path(layout, layer)?)?)?);
    }
    let manifest: BTreeMap<&str, Value> = BTreeMap::from([
        ("schemaVersion", json!(2)),
        ("mediaType", json!(OCI_MANIFEST)),
        ("config", descriptor(&image.config_digest, OCI_CONFIG)?),
        ("layers", json!(layers)),
    ]);
    Ok(serde_json::to_vec(&manifest)?)
}

/// Pushes `image` to `repository` and returns `<repository>@sha256:<digest>`.
async fn push(auth: PushAuth, repository: &str, layout: &Path, image: &Image) -> Result<String> {
    let registry = Registry::new(auth, repository).await?;
    for digest in image.layers.iter().chain([&image.config_digest]) {
        registry.blob(&blob_path(layout, digest)?, digest).await?;
    }
    let bytes = manifest(layout, image)?;
    let digest = format!("sha256:{}", sha256_hex(&bytes));
    registry.manifest(bytes, &digest).await?;
    if !repository.contains('/') {
        bail!("invalid repository");
    }
    Ok(format!("{repository}@{digest}"))
}

#[cfg(test)]
#[path = "snapshot_push_tests.rs"]
mod tests;
