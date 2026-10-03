//! Adapted from gethamster/adam crates/adam-runs/src/auth.rs.
//! Provider verification stays independent of agent execution and project permissions.
use crate::error::{AppError, AppResult};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{Jwk, JwkSet},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::RwLock;

#[derive(Debug, Deserialize)]
pub(super) struct Claims {
    pub sub: String,
    pub exp: i64,
    pub nonce: Option<String>,
    pub aud: serde_json::Value,
    pub azp: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub email_verified: Option<bool>,
}
struct Keys {
    fetched_at: Option<Instant>,
    last_attempt: Option<Instant>,
    keys: HashMap<String, Jwk>,
}
struct Provider {
    client: reqwest::Client,
    keys: RwLock<Keys>,
}
static PROVIDER: OnceLock<Provider> = OnceLock::new();
fn unavailable() -> AppError {
    AppError::Unavailable("Google authentication is unavailable. Try again.".into())
}
pub(super) fn client() -> AppResult<&'static reqwest::Client> {
    Ok(&provider()?.client)
}
fn provider() -> AppResult<&'static Provider> {
    if let Some(provider) = PROVIDER.get() {
        return Ok(provider);
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| unavailable())?;
    let _ = PROVIDER.set(Provider {
        client,
        keys: RwLock::new(Keys {
            fetched_at: None,
            last_attempt: None,
            keys: HashMap::new(),
        }),
    });
    PROVIDER.get().ok_or_else(unavailable)
}
pub(super) async fn bounded_body(
    mut response: reqwest::Response,
    limit: usize,
) -> AppResult<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > limit {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
async fn key(kid: &str) -> AppResult<Jwk> {
    let provider = provider()?;
    let mut cache = provider.keys.write().await;
    if cache
        .fetched_at
        .is_some_and(|at| at.elapsed() < Duration::from_secs(300))
    {
        if let Some(key) = cache.keys.get(kid) {
            return Ok(key.clone());
        }
    }
    // Unknown key ids cannot trigger unbounded upstream requests.
    if cache
        .last_attempt
        .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
    {
        return Err(AppError::Unauthorized);
    }
    cache.last_attempt = Some(Instant::now());
    let response = provider
        .client
        .get("https://www.googleapis.com/oauth2/v3/certs")
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let bytes = bounded_body(response, 256 * 1024).await?;
    let keys: JwkSet = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    let keys: HashMap<String, Jwk> = keys
        .keys
        .into_iter()
        .filter_map(|key| key.common.key_id.clone().map(|kid| (kid, key)))
        .collect();
    if keys.is_empty() {
        return Err(unavailable());
    }
    cache.keys = keys;
    cache.fetched_at = Some(Instant::now());
    cache.keys.get(kid).cloned().ok_or(AppError::Unauthorized)
}
pub(super) async fn verify(token: &str, nonce: &str, audience: &str) -> AppResult<Claims> {
    if token.len() > 32768 {
        return Err(AppError::Unauthorized);
    }
    let header = decode_header(token).map_err(|_| AppError::Unauthorized)?;
    if !matches!(header.alg, Algorithm::RS256 | Algorithm::ES256) {
        return Err(AppError::Unauthorized);
    }
    let kid = header
        .kid
        .filter(|kid| kid.len() <= 256)
        .ok_or(AppError::Unauthorized)?;
    let key = DecodingKey::from_jwk(&key(&kid).await?).map_err(|_| AppError::Unauthorized)?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&["https://accounts.google.com"]);
    validation.set_audience(&[audience]);
    validation.validate_nbf = true;
    validation.leeway = 0;
    validation.required_spec_claims.insert("sub".into());
    let claims = decode::<Claims>(token, &key, &validation)
        .map_err(|_| AppError::Unauthorized)?
        .claims;
    let audience_matches =
        claims.aud == serde_json::json!(audience) || claims.aud == serde_json::json!([audience]);
    if claims.sub.is_empty()
        || claims.sub.len() > 255
        || !audience_matches
        || claims.nonce.as_deref() != Some(nonce)
        || claims.azp.as_deref().is_some_and(|azp| azp != audience)
    {
        return Err(AppError::Unauthorized);
    }
    Ok(claims)
}
