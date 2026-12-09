//! Read-only System track visibility through the installation's Releases authority.
use super::{authorize, installed_status, wire};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use reqwest::{Client as HttpClient, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const UPSTREAM_CACHE_TTL: Duration = Duration::from_secs(120);
const MAX_CACHE_ENTRIES: usize = 64;

type CacheKey = (String, Option<String>);

struct CacheEntry {
    overview: Overview,
    expires_at: Instant,
}

struct UpstreamCache {
    ttl: Duration,
    max_entries: usize,
    store: Mutex<(HashMap<CacheKey, CacheEntry>, VecDeque<CacheKey>)>,
    refresh_lock: tokio::sync::Mutex<()>,
}

static UPSTREAM_CACHE: OnceLock<UpstreamCache> = OnceLock::new();

impl UpstreamCache {
    fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            store: Mutex::new((HashMap::new(), VecDeque::new())),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn shared() -> &'static Self {
        UPSTREAM_CACHE.get_or_init(|| Self::new(UPSTREAM_CACHE_TTL, MAX_CACHE_ENTRIES))
    }

    fn get(&self, key: &CacheKey, now: Instant) -> Option<Overview> {
        let guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.0.get(key)?;
        (entry.expires_at > now).then(|| entry.overview.clone())
    }

    fn insert(&self, key: CacheKey, overview: Overview, now: Instant) {
        let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let (entries, order) = &mut *guard;
        entries.retain(|_, entry| entry.expires_at > now);
        order.retain(|existing| entries.contains_key(existing));
        if !entries.contains_key(&key) {
            while entries.len() >= self.max_entries {
                let Some(oldest) = order.pop_front() else {
                    break;
                };
                entries.remove(&oldest);
            }
            order.push_back(key.clone());
        }
        entries.insert(
            key,
            CacheEntry {
                overview,
                expires_at: now + self.ttl,
            },
        );
    }

    async fn read(&self, client: &Client, digest: Option<&str>) -> AppResult<Overview> {
        let key = (
            client.endpoint.as_str().to_owned(),
            digest.map(str::to_owned),
        );
        if let Some(cached) = self.get(&key, Instant::now()) {
            return Ok(cached);
        }
        let _refresh = self.refresh_lock.lock().await;
        if let Some(cached) = self.get(&key, Instant::now()) {
            return Ok(cached);
        }
        let overview = client.read(digest).await?;
        self.insert(key, overview.clone(), Instant::now());
        Ok(overview)
    }
}

pub(super) async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<Value>> {
    authorize(&state, &user).await?;
    response(None).await.map(Json)
}

pub(super) async fn candidate(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(digest): Path<String>,
) -> AppResult<Json<Value>> {
    authorize(&state, &user).await?;
    if !valid_digest(&digest) {
        return Err(AppError::NotFound);
    }
    response(Some(&digest)).await.map(Json)
}

async fn response(digest: Option<&str>) -> AppResult<Value> {
    let mut value = match Client::configured()? {
        Some(client) => serde_json::to_value(UpstreamCache::shared().read(&client, digest).await?)
            .map_err(|_| unavailable())?,
        None => json!({"available":false}),
    };
    // A damaged or temporarily absent local snapshot must not conceal published tracks.
    let installed = match installed_status().await {
        Ok(status) => installed(status.as_ref()),
        Err(_) => {
            tracing::warn!("installed release snapshot is unavailable for the track overview");
            Value::Null
        }
    };
    value["installed"] = installed;
    Ok(value)
}

fn installed(status: Option<&wire::Status>) -> Value {
    let Some(status) = status else {
        return Value::Null;
    };
    let (Some(track), Some(digest), Some(release_id)) = (
        status.installed_track,
        status
            .manifest_digest
            .as_deref()
            .filter(|value| valid_digest(value)),
        status
            .installed
            .as_ref()
            .and_then(|value| value["release_id"].as_str()),
    ) else {
        return Value::Null;
    };
    if !bounded_text(release_id, 128) || release_id.is_empty() {
        return Value::Null;
    }
    json!({"track":track,"releaseId":release_id,"manifestDigest":digest})
}

struct Client {
    http: HttpClient,
    endpoint: Url,
    token: String,
}

impl Client {
    fn configured() -> AppResult<Option<Self>> {
        Self::from_parts(
            studio_core::env::var("STUDIO_SYSTEM_RELEASES_URL")
                .ok()
                .as_deref(),
            studio_core::env::var("STUDIO_SYSTEM_RELEASES_TOKEN")
                .ok()
                .as_deref(),
        )
    }

    fn from_parts(base: Option<&str>, token: Option<&str>) -> AppResult<Option<Self>> {
        let (base, token) = match (base, token) {
            (None, None) => return Ok(None),
            (Some(base), Some(token)) => (base, token),
            _ => return Err(unavailable()),
        };
        if token.len() < 32 || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(unavailable());
        }
        let mut endpoint = Url::parse(base).map_err(|_| unavailable())?;
        if !matches!(endpoint.scheme(), "https" | "http")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(unavailable());
        }
        endpoint
            .path_segments_mut()
            .map_err(|_| unavailable())?
            .pop_if_empty()
            .extend(["v1", "system", "releases"]);
        let http = HttpClient::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| unavailable())?;
        Ok(Some(Self {
            http,
            endpoint,
            token: token.into(),
        }))
    }

    async fn read(&self, digest: Option<&str>) -> AppResult<Overview> {
        let mut endpoint = self.endpoint.clone();
        if let Some(digest) = digest {
            if !valid_digest(digest) {
                return Err(AppError::NotFound);
            }
            endpoint
                .path_segments_mut()
                .map_err(|_| unavailable())?
                .extend(["candidates", digest]);
        }
        let mut response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| unavailable())?;
        match response.status() {
            reqwest::StatusCode::OK => {}
            reqwest::StatusCode::NOT_FOUND => return Err(AppError::NotFound),
            _ => return Err(unavailable()),
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_RESPONSE as u64)
        {
            return Err(unavailable());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE {
                return Err(unavailable());
            }
            body.extend_from_slice(&chunk);
        }
        let overview: Overview = serde_json::from_slice(&body).map_err(|_| unavailable())?;
        overview.validate()?;
        if let Some(digest) = digest {
            let mut records = overview
                .candidates
                .iter()
                .chain(&overview.history)
                .peekable();
            if records.peek().is_none() || records.any(|record| record.id != digest) {
                return Err(unavailable());
            }
        }
        Ok(overview)
    }
}

// Reserializing these projections prevents internal service fields reaching a browser.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Overview {
    available: bool,
    policy: Policy,
    observed_at: String,
    tracks: Vec<Track>,
    #[serde(default)]
    candidates: Vec<Progress>,
    #[serde(default)]
    history: Vec<Progress>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Policy {
    Automatic,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    id: wire::Track,
    digest: String,
    release_id: String,
    generation: u64,
    components: Vec<Component>,
    targets: Vec<String>,
    feature_flags: BTreeMap<String, bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Component {
    id: String,
    version: String,
    source_commit: String,
    artifacts: Vec<Artifact>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Artifact {
    target: String,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(rename = "sourceCommit", skip_serializing_if = "Option::is_none")]
    source_commit: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    id: String,
    source: wire::Track,
    destination: wire::Track,
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
}

impl Overview {
    fn validate(&self) -> AppResult<()> {
        let ids = self
            .tracks
            .iter()
            .map(|track| track.id)
            .collect::<std::collections::BTreeSet<_>>();
        let valid = self.available
            && chrono::DateTime::parse_from_rfc3339(&self.observed_at).is_ok()
            && self.tracks.len() == 3
            && ids.len() == 3
            && self.tracks.iter().all(Track::valid)
            && self.candidates.len() <= 100
            && self.history.len() <= 100
            && self
                .candidates
                .iter()
                .chain(&self.history)
                .all(Progress::valid);
        if valid { Ok(()) } else { Err(unavailable()) }
    }
}

impl Track {
    fn valid(&self) -> bool {
        valid_digest(&self.digest)
            && self.generation > 0
            && !self.release_id.is_empty()
            && bounded_text(&self.release_id, 256)
            && self.components.len() <= 128
            && self.components.iter().all(Component::valid)
            && self.targets.len() <= 64
            && self.targets.iter().all(|value| bounded_text(value, 128))
            && self.feature_flags.len() <= 256
            && self
                .feature_flags
                .keys()
                .all(|value| bounded_text(value, 128))
    }
}

impl Component {
    fn valid(&self) -> bool {
        !self.id.is_empty()
            && bounded_text(&self.id, 128)
            && bounded_text(&self.version, 256)
            && valid_commit(&self.source_commit)
            && self.artifacts.len() <= 64
            && self.artifacts.iter().all(|artifact| {
                bounded_text(&artifact.target, 128)
                    && valid_digest(&artifact.sha256)
                    && artifact
                        .version
                        .as_ref()
                        .is_none_or(|value| bounded_text(value, 256))
                    && artifact
                        .source_commit
                        .as_ref()
                        .is_none_or(|value| valid_commit(value))
            })
    }
}

impl Progress {
    fn valid(&self) -> bool {
        valid_digest(&self.id)
            && bounded_text(&self.state, 128)
            && self
                .reason
                .as_ref()
                .is_none_or(|value| bounded_text(value, 2048))
            && self
                .updated_at
                .as_ref()
                .is_none_or(|value| bounded_text(value, 128))
            && self
                .at
                .as_ref()
                .is_none_or(|value| bounded_text(value, 128))
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn bounded_text(value: &str, limit: usize) -> bool {
    value.len() <= limit && !value.chars().any(char::is_control)
}

fn unavailable() -> AppError {
    AppError::Unavailable("System release tracks are unavailable. Try again shortly.".into())
}

#[cfg(test)]
mod tests;
