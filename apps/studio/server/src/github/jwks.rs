//! Cached Dashboard public JWKS for verifying hosted GitHub webhook event tokens.
//!
//! Fetches `{dashboard_origin}/.well-known/jwks.json` over HTTPS (no redirects, 5 s
//! timeout, 64 KiB body cap), accepts only EC P-256 signing keys, caches the key set
//! for 1 hour, throttles unknown-`kid` refetches to once per 60 s process-wide,
//! replaces (never merges) the cached set on success, and caps stale reuse on fetch
//! failure at 24 hours. Fails closed whenever no valid key is available.
use jsonwebtoken::{
    DecodingKey,
    jwk::{AlgorithmParameters, EllipticCurve, JwkSet, KeyAlgorithm, PublicKeyUse},
};
use std::{
    collections::HashMap,
    future::Future,
    sync::OnceLock,
    time::{Duration, Instant},
};

/// How long a fetched JWKS is treated as fresh for known key IDs.
pub(crate) const FRESH: Duration = Duration::from_secs(3600);
/// Minimum interval between outbound JWKS fetch attempts process-wide.
pub(crate) const UNKNOWN_KID_THROTTLE: Duration = Duration::from_secs(60);
/// Maximum age of a cached JWKS that may still be used when refetch fails.
pub(crate) const MAX_STALE: Duration = Duration::from_secs(24 * 3600);
/// Outbound JWKS request timeout.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum accepted JWKS response body size (64 KiB).
const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JwksError {
    UnknownKey,
    FetchFailed,
    ResponseTooLarge,
    InvalidDocument,
}

#[derive(Default)]
struct CacheState {
    origin: Option<String>,
    keys: HashMap<String, DecodingKey>,
    fetched_at: Option<Instant>,
    last_attempt_at: Option<Instant>,
}

/// Process-wide (or test-scoped) cache of Dashboard ES256 public keys.
#[derive(Default)]
pub(crate) struct JwksCache {
    state: tokio::sync::Mutex<CacheState>,
    client: OnceLock<Result<reqwest::Client, ()>>,
}

impl JwksCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn client(&self) -> Result<&reqwest::Client, JwksError> {
        self.client
            .get_or_init(|| {
                reqwest::Client::builder()
                    .timeout(FETCH_TIMEOUT)
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|_| ())
            })
            .as_ref()
            .map_err(|_| JwksError::FetchFailed)
    }

    pub(crate) async fn key(&self, origin: &str, kid: &str) -> Result<DecodingKey, JwksError> {
        self.key_with(origin, kid, Instant::now(), || self.fetch(origin))
            .await
    }

    pub(crate) async fn key_with<F, Fut>(
        &self,
        origin: &str,
        kid: &str,
        now: Instant,
        fetch: F,
    ) -> Result<DecodingKey, JwksError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<HashMap<String, DecodingKey>, JwksError>>,
    {
        let mut state = self.state.lock().await;
        if state.origin.as_deref() != Some(origin) {
            *state = CacheState {
                origin: Some(origin.to_owned()),
                ..CacheState::default()
            };
        }

        if let Some(fetched_at) = state.fetched_at {
            let age = now.saturating_duration_since(fetched_at);
            if age >= MAX_STALE {
                state.keys.clear();
                state.fetched_at = None;
            } else if age < FRESH
                && let Some(key) = state.keys.get(kid)
            {
                return Ok(key.clone());
            }
        }

        if let Some(attempt) = state.last_attempt_at
            && now.saturating_duration_since(attempt) < UNKNOWN_KID_THROTTLE
        {
            return state.keys.get(kid).cloned().ok_or(JwksError::UnknownKey);
        }

        state.last_attempt_at = Some(now);
        match fetch().await {
            Ok(new_keys) => {
                // Replace the cached set; never merge withdrawn keys.
                state.keys = new_keys;
                state.fetched_at = Some(now);
                state.keys.get(kid).cloned().ok_or(JwksError::UnknownKey)
            }
            Err(err) => {
                // Keep the last good set only while within MAX_STALE (already pruned above).
                state.keys.get(kid).cloned().ok_or(err)
            }
        }
    }

    async fn fetch(&self, origin: &str) -> Result<HashMap<String, DecodingKey>, JwksError> {
        let client = self.client()?;
        let url = format!("{}/.well-known/jwks.json", origin.trim_end_matches('/'));
        let mut response = client
            .get(&url)
            .send()
            .await
            .map_err(|_| JwksError::FetchFailed)?;
        if !response.status().is_success() {
            return Err(JwksError::FetchFailed);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| JwksError::FetchFailed)? {
            if body.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
                return Err(JwksError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        parse_es256_keys(&body)
    }
}

/// Parses a JWKS document and extracts only EC P-256 signature verification keys.
pub(crate) fn parse_es256_keys(bytes: &[u8]) -> Result<HashMap<String, DecodingKey>, JwksError> {
    let set: JwkSet = serde_json::from_slice(bytes).map_err(|_| JwksError::InvalidDocument)?;
    let mut keys = HashMap::new();
    for jwk in set.keys {
        let Some(kid) = jwk
            .common
            .key_id
            .as_deref()
            .filter(|k| !k.is_empty() && k.len() <= 256)
        else {
            continue;
        };
        if let Some(use_kind) = &jwk.common.public_key_use
            && *use_kind != PublicKeyUse::Signature
        {
            continue;
        }
        if let Some(alg) = jwk.common.key_algorithm
            && alg != KeyAlgorithm::ES256
        {
            continue;
        }
        let AlgorithmParameters::EllipticCurve(ec) = &jwk.algorithm else {
            continue;
        };
        if ec.curve != EllipticCurve::P256 {
            continue;
        }
        if let Ok(key) = DecodingKey::from_ec_components(&ec.x, &ec.y) {
            keys.insert(kid.to_owned(), key);
        }
    }
    Ok(keys)
}
