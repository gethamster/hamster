//! Adopted GitHub PR synchronization and opt-in Signals intake.
//!
//! Public route (`POST /api/v1/github/webhook`) with two configuration-selected
//! authentication modes (never selected from request headers):
//!
//! 1. **Self-hosted (`STUDIO_GITHUB_WEBHOOK_SECRET_FILE` / `STUDIO_GITHUB_WEBHOOK_SECRET` set):**
//!    Verifies GitHub's `X-Hub-Signature-256` HMAC-SHA256 signature over the raw JSON body in
//!    constant time. Dashboard event tokens are never examined.
//! 2. **Hosted (no local webhook secret, and both `STUDIO_FEDERATION_DASHBOARD_ORIGIN` and
//!    `STUDIO_FEDERATION_TENANT_ID` resolve and validate):**
//!    Verifies an ES384 compact JWS (`typ: hamster-github-event+jwt`) signed by the Dashboard's
//!    public JWKS (`{origin}/.well-known/jwks.json`), bound to `aud: hamster-tenant:<tenant_id>`
//!    with bounded lifetime and `jti` replay protection. `X-Hub-Signature-256` is ignored.
//! 3. **Neither configured:** fails closed with `401 Unauthorized`.
//!
//! Unmatched repositories, installations, or PRs return `200 OK` with no side effects and no
//! information disclosure.
mod intake;

use crate::{
    AppState,
    auth::federation::config::{FederationConfig, identifier, origin as validate_origin},
    error::AppResult,
    github::{
        app::GitHub,
        jwks::{JwksCache, JwksError},
        repositories::{sync_renamed_repository, valid_repository_name},
    },
    signal_discovery::github::{self as findings, Delivery, Details, Event},
    source::changes::{
        cache,
        external::{self, Host},
    },
    team_work::spend,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm, Validation, decode, decode_header};
use serde::Deserialize;
use sha2::Sha256;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[cfg(test)]
#[path = "webhook_tests.rs"]
mod tests;

/// Maximum accepted GitHub webhook payload size (1 MiB) for self-hosted raw JSON deliveries.
pub(super) const BODY_LIMIT: usize = 1024 * 1024;
/// Maximum accepted hosted event token size (4 KiB).
const MAX_EVENT_TOKEN_BYTES: usize = 4096;
/// Required JOSE `typ` header for Dashboard-signed GitHub webhook event tokens.
pub(crate) const EVENT_TOKEN_TYP: &str = "hamster-github-event+jwt";
/// Clock skew leeway in seconds for hosted event token `exp` and `iat` checks.
const CLOCK_LEEWAY_SECS: i64 = 30;
/// Maximum permitted token lifetime (`exp - iat`) in seconds.
const MAX_TOKEN_LIFETIME_SECS: i64 = 300;
/// Maximum `jti` entries retained in memory for replay protection.
const MAX_REPLAY_ENTRIES: usize = 16_384;

type HmacSha256 = Hmac<Sha256>;

static DASHBOARD_JWKS: LazyLock<JwksCache> = LazyLock::new(JwksCache::new);
static EVENT_TOKEN_REPLAYS: LazyLock<ReplayCache> = LazyLock::new(ReplayCache::new);

/// Why HMAC-SHA256 verification failed. Never carries the secret or digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerifyError {
    Unconfigured,
    MissingSignature,
    InvalidSignature,
}

/// Why hosted event token verification failed. Logged at `debug` only; response is always `401`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventTokenError {
    TooLarge,
    InvalidShape,
    InvalidHeader,
    WrongAlgorithm,
    WrongType,
    MissingKeyId,
    Jwks(JwksError),
    InvalidToken,
    FutureIssuedAt,
    LifetimeTooLong,
    Expired,
    InvalidJti,
    ReplayedJti,
    UnsupportedEventType,
    UnsupportedAction,
    InvalidHeadSha,
    InvalidRepositoryName,
}

/// Validated hosted webhook verification configuration (Dashboard origin + tenant id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostedWebhookConfig {
    pub(crate) origin: String,
    pub(crate) tenant_id: String,
}

/// Resolves hosted webhook verification settings using the same federation/env fallback as
/// `team_work::spend`, so both `Mode::Tenant` and Zitadel-identity tenants resolve identically.
pub(crate) fn resolve_hosted_config(
    config: &FederationConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Option<HostedWebhookConfig> {
    let (raw_origin, raw_tenant) = spend::hosted_origin_and_tenant(config, env)?;
    let trimmed_origin = raw_origin.trim();
    let canonical_origin = trimmed_origin.strip_suffix('/').unwrap_or(trimmed_origin);
    validate_origin(canonical_origin, config.allow_loopback).ok()?;
    let tenant_id = raw_tenant.trim();
    if !identifier(tenant_id) {
        return None;
    }
    Some(HostedWebhookConfig {
        origin: canonical_origin.to_owned(),
        tenant_id: tenant_id.to_owned(),
    })
}

/// In-process bounded `jti -> expires_at_unix` replay cache for verified hosted event tokens.
#[derive(Default)]
pub(crate) struct ReplayCache {
    seen: Mutex<HashMap<String, i64>>,
}

impl ReplayCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Rejects `jti` if it has already been seen and has not expired; otherwise records it
    /// until `expires_at_unix`. Only call AFTER cryptographic verification succeeds.
    pub(crate) fn check_and_record(
        &self,
        jti: &str,
        expires_at_unix: i64,
        now_unix: i64,
    ) -> Result<(), EventTokenError> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.retain(|_, exp| *exp >= now_unix);
        if seen.contains_key(jti) {
            return Err(EventTokenError::ReplayedJti);
        }
        if seen.len() >= MAX_REPLAY_ENTRIES
            && let Some(oldest_key) = seen
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
        {
            seen.remove(&oldest_key);
        }
        seen.insert(jti.to_owned(), expires_at_unix);
        Ok(())
    }

    /// Removes `jti` when downstream processing fails transiently (e.g. `503`), so a retry
    /// can succeed while concurrent and post-success replays stay blocked.
    pub(crate) fn release(&self, jti: &str) {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.remove(jti);
    }
}

/// Computes `sha256=<lowercase-hex>` for `body` under `secret`.
#[cfg(test)]
pub(crate) fn sign_payload(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Verifies GitHub's `X-Hub-Signature-256` header against `body` using constant-time comparison.
/// Fails closed if `secret` is missing/empty or `signature` is missing/malformed/mismatched.
pub(crate) fn verify_signature(
    secret: Option<&[u8]>,
    signature: Option<&str>,
    body: &[u8],
) -> Result<(), VerifyError> {
    let secret = secret
        .filter(|s| !s.is_empty())
        .ok_or(VerifyError::Unconfigured)?;
    let signature = signature.ok_or(VerifyError::MissingSignature)?;
    let hex_digest = signature
        .strip_prefix("sha256=")
        .ok_or(VerifyError::InvalidSignature)?;
    let provided = hex::decode(hex_digest).map_err(|_| VerifyError::InvalidSignature)?;
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| VerifyError::Unconfigured)?;
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    if provided.len() == expected.len() && bool::from(expected.as_slice().ct_eq(&provided)) {
        Ok(())
    } else {
        Err(VerifyError::InvalidSignature)
    }
}

#[derive(Deserialize)]
struct PushEvent {
    #[serde(default)]
    installation: Option<EventInstallation>,
    repository: EventRepository,
}

#[derive(Deserialize)]
struct PullRequestEvent {
    action: String,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    installation: Option<EventInstallation>,
    repository: EventRepository,
    pull_request: EventPullRequest,
}

#[derive(Deserialize)]
struct EventInstallation {
    id: i64,
}

#[derive(Deserialize)]
struct EventRepository {
    id: i64,
    #[serde(default)]
    full_name: Option<String>,
    #[serde(default)]
    default_branch: Option<String>,
}

#[derive(Deserialize)]
struct RepositoryEvent {
    action: String,
    #[serde(default)]
    installation: Option<EventInstallation>,
    repository: EventRepository,
}

#[derive(Deserialize)]
struct EventPullRequest {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    merged_at: Option<DateTime<Utc>>,
    #[serde(default)]
    closed_at: Option<DateTime<Utc>>,
    head: EventHead,
    #[serde(default)]
    base: Option<EventBase>,
}

#[derive(Deserialize)]
struct EventHead {
    sha: String,
    #[serde(default, deserialize_with = "deserialize_present_option")]
    repo: Option<Option<EventRepository>>,
}

#[derive(Deserialize)]
struct EventBase {
    #[serde(default, deserialize_with = "deserialize_present_option")]
    repo: Option<Option<EventRepository>>,
}

#[derive(Deserialize)]
struct EventTokenClaims {
    #[allow(dead_code)]
    iss: String,
    #[allow(dead_code)]
    aud: String,
    iat: i64,
    exp: i64,
    jti: String,
    event: HostedEvent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostedEvent {
    #[serde(rename = "type")]
    kind: String,
    action: String,
    installation_id: i64,
    repository_id: i64,
    #[serde(default)]
    number: u64,
    #[serde(default)]
    head_sha: String,
    delivery_id: Option<String>,
    finding: Option<Details>,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    merged_at: Option<DateTime<Utc>>,
    #[serde(default)]
    closed_at: Option<DateTime<Utc>>,
    /// GitHub's current name, on a `repository` event.
    #[serde(default)]
    full_name: Option<String>,
    #[serde(default)]
    default_branch: Option<String>,
}

/// GitHub's current name for the repository a `repository` event is about.
struct Renamed {
    full_name: String,
    default_branch: Option<String>,
}

/// The PR synchronization fields stay separate from opt-in finding metadata.
struct VerifiedEvent {
    sync: bool,
    renamed: Option<Renamed>,
    delivery: Option<Delivery>,
    action: String,
    installation_id: i64,
    repository_id: i64,
    number: u64,
    title: Option<String>,
    head_sha: String,
    before: Option<String>,
    merged: bool,
    merged_at: Option<DateTime<Utc>>,
    closed_at: Option<DateTime<Utc>>,
}

fn deserialize_present_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn matches_repo(repo: Option<&Option<EventRepository>>, repo_id: i64) -> bool {
    match repo {
        None => true,
        Some(Some(repo)) => repo.id == repo_id,
        Some(None) => false,
    }
}

fn is_valid_head_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_compact_jws(bytes: &[u8]) -> Option<&str> {
    if bytes.is_empty() || bytes.len() > MAX_EVENT_TOKEN_BYTES || !bytes.is_ascii() {
        return None;
    }
    let token = std::str::from_utf8(bytes).ok()?;
    let mut parts = token.split('.');
    let header = parts.next()?;
    let payload = parts.next()?;
    let signature = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let is_b64url = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    (is_b64url(header) && is_b64url(payload) && is_b64url(signature)).then_some(token)
}

/// Verifies a Dashboard-signed `hamster-github-event+jwt` compact JWS body.
async fn verify_event_token(
    hosted: &HostedWebhookConfig,
    jwks: &JwksCache,
    replays: &ReplayCache,
    now_unix: i64,
    body: &[u8],
) -> Result<(String, VerifiedEvent), EventTokenError> {
    if body.len() > MAX_EVENT_TOKEN_BYTES {
        return Err(EventTokenError::TooLarge);
    }
    let token = is_compact_jws(body).ok_or(EventTokenError::InvalidShape)?;
    let header = decode_header(token).map_err(|_| EventTokenError::InvalidHeader)?;
    if header.alg != Algorithm::ES384 {
        return Err(EventTokenError::WrongAlgorithm);
    }
    if header.typ.as_deref() != Some(EVENT_TOKEN_TYP) {
        return Err(EventTokenError::WrongType);
    }
    let kid = header
        .kid
        .as_deref()
        .filter(|k| !k.is_empty() && k.len() <= 256)
        .ok_or(EventTokenError::MissingKeyId)?;

    let key = jwks
        .key(&hosted.origin, kid)
        .await
        .map_err(EventTokenError::Jwks)?;

    // Algorithm is pinned in code, never taken from the token.
    let mut validation = Validation::new(Algorithm::ES384);
    validation.set_issuer(&[hosted.origin.as_str()]);
    let expected_aud = format!("hamster-tenant:{}", hosted.tenant_id);
    validation.set_audience(&[expected_aud.as_str()]);
    validation.validate_exp = true;
    validation.validate_nbf = true;
    validation.leeway = CLOCK_LEEWAY_SECS as u64;
    validation.set_required_spec_claims(&["iss", "aud", "exp", "iat", "jti"]);

    let claims = decode::<EventTokenClaims>(token, &key, &validation)
        .map_err(|_| EventTokenError::InvalidToken)?
        .claims;

    if claims.iat > now_unix + CLOCK_LEEWAY_SECS {
        return Err(EventTokenError::FutureIssuedAt);
    }
    if claims.exp < claims.iat || claims.exp - claims.iat > MAX_TOKEN_LIFETIME_SECS {
        return Err(EventTokenError::LifetimeTooLong);
    }
    if claims.exp + CLOCK_LEEWAY_SECS < now_unix {
        return Err(EventTokenError::Expired);
    }
    if claims.jti.trim().is_empty() || claims.jti.len() > 256 {
        return Err(EventTokenError::InvalidJti);
    }
    let sync = claims.event.kind == "pull_request"
        && matches!(
            claims.event.action.as_str(),
            "closed" | "reopened" | "synchronize"
        );
    if claims.event.kind == "pull_request"
        && (claims.event.number == 0 || !is_valid_head_sha(claims.event.head_sha.trim()))
    {
        return Err(EventTokenError::InvalidHeadSha);
    }
    let renamed = if claims.event.kind == "repository" {
        if !matches!(claims.event.action.as_str(), "renamed" | "transferred") {
            return Err(EventTokenError::UnsupportedAction);
        }
        let full_name = claims
            .event
            .full_name
            .filter(|name| valid_repository_name(name))
            .ok_or(EventTokenError::InvalidRepositoryName)?;
        Some(Renamed {
            full_name,
            default_branch: claims.event.default_branch,
        })
    } else {
        None
    };
    let delivery = match (claims.event.finding, claims.event.delivery_id) {
        (None, None) if sync || renamed.is_some() => None,
        (Some(details), Some(id)) => {
            let event = Event::parse(&claims.event.kind, &claims.event.action)
                .ok_or(EventTokenError::UnsupportedAction)?;
            intake::bounded(Delivery {
                event,
                details,
                id,
                repository: claims.event.repository_id,
                installation: claims.event.installation_id,
                number: (claims.event.number != 0).then_some(claims.event.number),
            })
        }
        _ => return Err(EventTokenError::UnsupportedEventType),
    };

    replays.check_and_record(&claims.jti, claims.exp + CLOCK_LEEWAY_SECS, now_unix)?;

    let sync = VerifiedEvent {
        sync,
        renamed,
        delivery,
        action: claims.event.action,
        installation_id: claims.event.installation_id,
        repository_id: claims.event.repository_id,
        number: claims.event.number,
        title: None,
        head_sha: claims.event.head_sha,
        before: claims.event.before,
        merged: claims.event.merged,
        merged_at: claims.event.merged_at,
        closed_at: claims.event.closed_at,
    };
    Ok((claims.jti, sync))
}

/// `POST /api/v1/github/webhook`.
pub(super) async fn receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(secret) = GitHub::configured_webhook_secret() {
        return handle_with_secret(&state, Some(secret.as_bytes()), &headers, &body).await;
    }
    if let Some(hosted) = resolve_hosted_config(&state.config.federation, spend::env) {
        return handle_hosted(
            &state,
            &hosted,
            &DASHBOARD_JWKS,
            &EVENT_TOKEN_REPLAYS,
            Utc::now().timestamp(),
            &body,
        )
        .await;
    }
    tracing::debug!(
        "rejected GitHub webhook delivery: neither webhook secret nor hosted federation configured"
    );
    StatusCode::UNAUTHORIZED.into_response()
}

/// Hosted event token webhook handler (testable with injected JWKS/replay caches and clock).
pub(crate) async fn handle_hosted(
    state: &AppState,
    hosted: &HostedWebhookConfig,
    jwks: &JwksCache,
    replays: &ReplayCache,
    now_unix: i64,
    body: &[u8],
) -> Response {
    let (jti, sync) = match verify_event_token(hosted, jwks, replays, now_unix, body).await {
        Ok(verified) => verified,
        Err(reason) => {
            tracing::debug!(?reason, "rejected hosted GitHub webhook event token");
            return StatusCode::UNAUTHORIZED.into_response();
        }
    };

    let result: AppResult<()> = async {
        if let Some(renamed) = &sync.renamed {
            sync_renamed_repository(
                &state.pool,
                sync.installation_id,
                sync.repository_id,
                &renamed.full_name,
                renamed.default_branch.as_deref(),
            )
            .await?;
        }
        if sync.sync {
            sync_pull_request(state, &sync).await?;
        }
        if let Some(delivery) = &sync.delivery {
            findings::receive(state, delivery).await?;
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => StatusCode::OK.into_response(),
        Err(error) => {
            replays.release(&jti);
            tracing::warn!(
                jti = %jti,
                action = %sync.action,
                repository = sync.repository_id,
                pr = sync.number,
                %error,
                "failed to process a hosted GitHub event"
            );
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// Core self-hosted webhook handler with explicit secret injection for unit and integration tests.
pub(crate) async fn handle_with_secret(
    state: &AppState,
    secret: Option<&[u8]>,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|value| value.to_str().ok());
    if let Err(reason) = verify_signature(secret, signature, body) {
        tracing::debug!(?reason, "rejected GitHub webhook delivery");
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let event = headers
        .get("x-github-event")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if event == "repository" {
        return handle_repository(state, body).await;
    }
    if event == "push" {
        if let Ok(payload) = serde_json::from_slice::<PushEvent>(body)
            && let Some(installation_id) = payload.installation.as_ref().map(|i| i.id)
            && let Err(error) = async {
                adopt_event_name(&state.pool, installation_id, &payload.repository).await?;
                invalidate_projects_for_repository(
                    &state.pool,
                    installation_id,
                    payload.repository.id,
                )
                .await
            }
            .await
        {
            tracing::warn!(
                repository = payload.repository.id,
                %error,
                "failed to invalidate cached GitHub change lists from push webhook"
            );
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return StatusCode::OK.into_response();
    }
    // Preserve the existing PR path, including its fork checks and cache
    // invalidation, even for bot events and while Signals is unavailable.
    if event == "pull_request" {
        let response = handle_pull_request(state, body).await;
        if !response.status().is_success() {
            return response;
        }
    }
    if let Some(id) = headers
        .get("x-github-delivery")
        .and_then(|v| v.to_str().ok())
        && let Some(delivery) = intake::raw(event, id, body)
        && let Err(error) = findings::receive(state, &delivery).await
    {
        tracing::warn!(%error,"failed to process a GitHub finding");
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    StatusCode::OK.into_response()
}

/// GitHub renamed, transferred or edited a repository. One no project selects under this
/// installation, or with a name Studio does not accept, changes nothing.
async fn handle_repository(state: &AppState, body: &[u8]) -> Response {
    let Ok(payload) = serde_json::from_slice::<RepositoryEvent>(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let RepositoryEvent {
        action,
        installation: Some(EventInstallation { id: installation }),
        repository,
    } = payload
    else {
        return StatusCode::OK.into_response();
    };
    if !matches!(action.as_str(), "renamed" | "transferred" | "edited") {
        return StatusCode::OK.into_response();
    }
    let Some(full_name) = repository.full_name.as_deref() else {
        return StatusCode::OK.into_response();
    };
    match sync_renamed_repository(
        &state.pool,
        installation,
        repository.id,
        full_name,
        repository.default_branch.as_deref(),
    )
    .await
    {
        Ok(_) => StatusCode::OK.into_response(),
        Err(error) => {
            tracing::warn!(
                %action,
                repository = repository.id,
                %error,
                "failed to store a repository's new name from webhook"
            );
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// Every event carries the repository's current name, so one after a `repository` event that
/// never arrived brings the stored name up to date.
async fn adopt_event_name(
    pool: &sqlx::PgPool,
    installation: i64,
    repository: &EventRepository,
) -> AppResult<()> {
    if let Some(full_name) = repository.full_name.as_deref() {
        sync_renamed_repository(pool, installation, repository.id, full_name, None).await?;
    }
    Ok(())
}

async fn handle_pull_request(state: &AppState, body: &[u8]) -> Response {
    let payload: PullRequestEvent = match serde_json::from_slice(body) {
        Ok(payload) => payload,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };

    let Some(installation_id) = payload.installation.as_ref().map(|i| i.id) else {
        // Fail closed on payloads without an installation id so a non-App or malformed
        // delivery can never fan out across tenants/installations.
        return StatusCode::OK.into_response();
    };
    let repo_id = payload.repository.id;
    if let Err(error) = adopt_event_name(&state.pool, installation_id, &payload.repository).await {
        tracing::warn!(
            repository = repo_id,
            %error,
            "failed to store a repository's current name from pull_request webhook"
        );
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    // Reject fork PRs (including deleted-fork `head.repo: null`) and cross-repository bases.
    if !matches_repo(payload.pull_request.head.repo.as_ref(), repo_id)
        || !matches_repo(
            payload
                .pull_request
                .base
                .as_ref()
                .and_then(|b| b.repo.as_ref()),
            repo_id,
        )
    {
        return StatusCode::OK.into_response();
    }

    if !matches!(
        payload.action.as_str(),
        "closed" | "reopened" | "synchronize"
    ) {
        // Unadopted or metadata-only PR events (e.g. `opened`, `edited`, `ready_for_review`)
        // still change the GitHub PR list, so invalidate cached lists for matching projects.
        if let Err(error) =
            invalidate_projects_for_repository(&state.pool, installation_id, repo_id).await
        {
            tracing::warn!(
                action = %payload.action,
                repository = repo_id,
                pr = payload.pull_request.number,
                %error,
                "failed to invalidate cached GitHub change lists from pull_request webhook"
            );
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return StatusCode::OK.into_response();
    }

    let title =
        (!payload.pull_request.title.trim().is_empty()).then_some(payload.pull_request.title);
    let sync = VerifiedEvent {
        sync: true,
        renamed: None,
        delivery: None,
        action: payload.action,
        installation_id,
        repository_id: repo_id,
        number: payload.pull_request.number,
        title,
        head_sha: payload.pull_request.head.sha,
        before: payload.before,
        merged: payload.pull_request.merged,
        merged_at: payload.pull_request.merged_at,
        closed_at: payload.pull_request.closed_at,
    };

    match sync_pull_request(state, &sync).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(error) => {
            tracing::warn!(
                action = %sync.action,
                repository = sync.repository_id,
                pr = sync.number,
                %error,
                "failed to synchronize adopted GitHub pull request from webhook"
            );
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// Invalidates cached change lists for every project selecting `(repository_id, installation_id)`
/// under a connected GitHub installation (whether or not a specific PR is adopted).
async fn invalidate_projects_for_repository(
    pool: &sqlx::PgPool,
    installation_id: i64,
    repository_id: i64,
) -> AppResult<()> {
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT r.project_id
         FROM project_repositories r
         JOIN github_installations i
           ON i.org_id = r.org_id
          AND i.installation_id = r.installation_id
         JOIN projects p
           ON p.id = r.project_id
          AND p.org_id = r.org_id
         WHERE r.repository_id = $1
           AND r.installation_id = $2",
    )
    .bind(repository_id)
    .bind(installation_id)
    .fetch_all(pool)
    .await?;
    for project in projects {
        cache::invalidate_project(project);
    }
    Ok(())
}

async fn sync_pull_request(state: &AppState, event: &VerifiedEvent) -> AppResult<()> {
    let repo_id = event.repository_id;
    let repo_str = repo_id.to_string();
    let pr_str = event.number.to_string();

    // Always invalidate cached GitHub PR lists for projects selecting this repository,
    // even when the PR is not yet adopted in `thread_external_changes`.
    invalidate_projects_for_repository(&state.pool, event.installation_id, repo_id).await?;

    // Match only projects that currently select this repository under a connected
    // installation matching the webhook's installation id and have not switched to Our Git.
    let targets: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT x.project_id, x.thread_id
         FROM thread_external_changes x
         JOIN project_repositories r
           ON r.project_id = x.project_id
          AND r.repository_id = $1
         JOIN github_installations i
           ON i.org_id = r.org_id
          AND i.installation_id = r.installation_id
         JOIN projects p
           ON p.id = x.project_id
          AND p.org_id = r.org_id
         WHERE x.provider = 'github'
           AND x.external_repository_id = $2
           AND x.external_change_id = $3
           AND r.installation_id = $4
           AND NOT EXISTS (
             SELECT 1 FROM our_git_repositories og
             WHERE og.project_id = x.project_id AND og.selected
           )",
    )
    .bind(repo_id)
    .bind(&repo_str)
    .bind(&pr_str)
    .bind(event.installation_id)
    .fetch_all(&state.pool)
    .await?;

    if targets.is_empty() {
        return Ok(());
    }

    let title = event.title.as_deref();
    let head = event.head_sha.trim();

    for (project, thread_id) in targets {
        match event.action.as_str() {
            "closed" if event.merged => {
                // Record same-repository merges (including stacked PRs targeting another branch
                // in the same repository) as merged so webhook state matches lazy reconcile and
                // Studio-driven merges.
                let merged_at = event.merged_at.unwrap_or_else(Utc::now);
                let mut tx = state.pool.begin().await?;
                let recorded = external::record_merged_in_tx(
                    &mut tx,
                    project,
                    Host::Github,
                    &repo_str,
                    &pr_str,
                    merged_at,
                    None,
                    title,
                    head,
                )
                .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
                if let Some(merged_thread) = recorded {
                    crate::chat::unfurl::mark_dirty(&state.pool, "thread", merged_thread).await;
                }
            }
            "closed" => {
                let closed_at = event.closed_at.unwrap_or_else(Utc::now);
                let mut tx = state.pool.begin().await?;
                let recorded = external::record_closed_in_tx(
                    &mut tx,
                    project,
                    Host::Github,
                    &repo_str,
                    &pr_str,
                    closed_at,
                )
                .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
                if recorded {
                    crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
                    crate::chat::thread_list::refresh_soon(state, thread_id);
                }
            }
            "reopened" => {
                let mut tx = state.pool.begin().await?;
                let recorded = external::record_reopened_in_tx(
                    &mut tx,
                    project,
                    Host::Github,
                    &repo_str,
                    &pr_str,
                )
                .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
                if recorded {
                    crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
                    crate::chat::thread_list::refresh_soon(state, thread_id);
                }
            }
            "synchronize" => {
                if !is_valid_head_sha(head) {
                    cache::invalidate_project(project);
                    continue;
                }
                let previous = event
                    .before
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut tx = state.pool.begin().await?;
                let recorded = external::record_updated_in_tx(
                    &mut tx,
                    project,
                    Host::Github,
                    &repo_str,
                    &pr_str,
                    title,
                    head,
                    previous,
                )
                .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
                if recorded {
                    crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
                }
            }
            _ => {}
        }
    }

    Ok(())
}
