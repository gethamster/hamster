//! Scoped OpenShell machine tokens and authenticated platform provisioning.
use crate::{ApiError, App, config::Config};
use anyhow::Context;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::RwLock;

/// Signing and verification state. Private keys are never exposed in Debug.
#[derive(Clone)]
pub struct Identity {
    key: Arc<EncodingKey>,
    jwks: Value,
    issuer: String,
    audience: String,
    kid: String,
    google: Arc<RwLock<Option<(Instant, JwkSet)>>>,
}
#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    aud: &'a str,
    sub: &'a str,
    iat: u64,
    exp: u64,
    realm_access: Roles<'a>,
    scope: &'a str,
}
#[derive(Serialize)]
struct Roles<'a> {
    roles: Vec<&'a str>,
}
impl Identity {
    #[cfg(test)]
    pub(crate) async fn seed_google_keys(&self, keys: JwkSet) {
        *self.google.write().await = Some((Instant::now(), keys));
    }
    /// Load a private ES256 signer and verify it matches the mounted public JWKS.
    pub fn load(config: &Config) -> anyhow::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::metadata(&config.signing_key_file)?;
        anyhow::ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o007 == 0,
            "signing key must not be accessible to other users"
        );
        let key = EncodingKey::from_ec_pem(&std::fs::read(&config.signing_key_file)?)?;
        let jwks: Value = serde_json::from_slice(&std::fs::read(&config.jwks_file)?)?;
        let keys = jwks
            .get("keys")
            .and_then(Value::as_array)
            .context("public JWKS keys required")?;
        anyhow::ensure!(
            !keys.is_empty() && keys.len() <= 8,
            "bounded public key set required"
        );
        for value in keys {
            let object = value.as_object().context("public JWK object required")?;
            anyhow::ensure!(
                object.keys().all(
                    |key| ["kty", "crv", "x", "y", "kid", "alg", "use", "key_ops"]
                        .contains(&key.as_str())
                ),
                "private or unsupported JWK material rejected"
            );
            anyhow::ensure!(
                value["kty"] == "EC" && value["crv"] == "P-256" && value["alg"] == "ES256",
                "ES256 public keys required"
            );
        }
        let set: JwkSet = serde_json::from_value(jwks.clone())?;
        let public = set
            .find(&config.signing_key_id)
            .context("signing key missing from JWKS")?;
        let identity = Self {
            key: Arc::new(key),
            jwks,
            issuer: config.issuer.clone(),
            audience: config.audience.clone(),
            kid: config.signing_key_id.clone(),
            google: Arc::new(RwLock::new(None)),
        };
        let token = identity.token("self-check", "sandbox:read")?;
        let mut validation = Validation::new(Algorithm::ES256);
        validation.set_issuer(&[&identity.issuer]);
        validation.set_audience(&[&identity.audience]);
        jsonwebtoken::decode::<Value>(&token, &DecodingKey::from_jwk(public)?, &validation)?;
        Ok(identity)
    }
    /// Mint a one-minute downstream token with tenant-only authority.
    pub(crate) fn token(&self, subject: &str, scope: &str) -> anyhow::Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let claims = Claims {
            iss: &self.issuer,
            aud: &self.audience,
            sub: subject,
            iat: now,
            exp: now + 60,
            realm_access: Roles {
                roles: vec!["openshell-user"],
            },
            scope,
        };
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(self.kid.clone());
        Ok(jsonwebtoken::encode(&header, &claims, &self.key)?)
    }
    /// Validate a Google service-account token against fresh, pinned Google JWKS.
    pub async fn provisioner(
        &self,
        config: &Config,
        http: &reqwest::Client,
        headers: &HeaderMap,
    ) -> Result<(), ApiError> {
        let token = bearer(headers)?;
        let header = jsonwebtoken::decode_header(token)
            .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        if header.alg != Algorithm::RS256 {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"));
        }
        let kid = header
            .kid
            .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        let mut cache = self.google.write().await;
        if cache.as_ref().is_none_or(|(when, keys)| {
            when.elapsed() > Duration::from_secs(300) || keys.find(&kid).is_none()
        }) {
            let response = http
                .get("https://www.googleapis.com/oauth2/v3/certs")
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?;
            if !response.status().is_success() {
                return Err(ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "identity_unavailable",
                ));
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?;
            if bytes.len() > 262144 {
                return Err(ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "identity_unavailable",
                ));
            }
            *cache = Some((
                Instant::now(),
                serde_json::from_slice(&bytes).map_err(|_| {
                    ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable")
                })?,
            ));
        }
        let key = cache
            .as_ref()
            .and_then(|(_, keys)| keys.find(&kid))
            .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&["https://accounts.google.com", "accounts.google.com"]);
        validation.set_audience(&[&config.google_audience]);
        validation.leeway = 0;
        validation.validate_nbf = true;
        #[derive(Deserialize)]
        struct Google {
            email: String,
            email_verified: bool,
            sub: String,
        }
        let claims = jsonwebtoken::decode::<Google>(
            token,
            &DecodingKey::from_jwk(key)
                .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?,
            &validation,
        )
        .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?
        .claims;
        if !claims.email_verified
            || claims.sub.is_empty()
            || !config.provisioner_emails.contains(&claims.email)
        {
            return Err(ApiError(StatusCode::FORBIDDEN, "forbidden"));
        }
        Ok(())
    }
}
pub(crate) fn bearer(headers: &HeaderMap) -> Result<&str, ApiError> {
    ensure_single(headers, "authorization")?;
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty() && v.len() <= 16384)
        .ok_or(ApiError(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
        ))
}
pub(crate) fn ensure_single(headers: &HeaderMap, name: &str) -> Result<(), ApiError> {
    if headers.get_all(name).iter().count() != 1 {
        Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
        ))
    } else {
        Ok(())
    }
}
/// Public discovery advertises only the internal machine issuer.
pub async fn discovery(State(app): State<App>) -> Json<Value> {
    Json(
        json!({"issuer":app.config.issuer,"jwks_uri":format!("{}/.well-known/jwks.json",app.config.issuer.trim_end_matches('/')),"id_token_signing_alg_values_supported":["ES256"]}),
    )
}
/// Public keys contain no tenant credentials or private signing material.
pub async fn jwks(State(app): State<App>) -> Json<Value> {
    Json(app.identity.jwks.clone())
}

/// Validated request context forwarded only to the enrolled tenant's Foundry.
#[derive(Clone, Debug, Serialize)]
pub struct ContextClaims {
    pub actor_id: uuid::Uuid,
    pub organization_id: uuid::Uuid,
    pub conversation_id: uuid::Uuid,
    pub operation_id: uuid::Uuid,
    pub project_id: Option<String>,
    pub external_grant_id: Option<uuid::Uuid>,
}
impl ContextClaims {
    /// Require unambiguous UUID context headers; backend project labels are not UUIDs.
    pub fn parse(headers: &HeaderMap) -> Result<Self, ApiError> {
        fn id(headers: &HeaderMap, key: &str) -> Result<uuid::Uuid, ApiError> {
            ensure_single(headers, key)?;
            headers
                .get(key)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| uuid::Uuid::parse_str(v).ok())
                .filter(|v| !v.is_nil())
                .ok_or(ApiError(StatusCode::BAD_REQUEST, "invalid_context"))
        }
        let project_id = match headers.get("x-foundry-project-id") {
            Some(v) => {
                ensure_single(headers, "x-foundry-project-id")?;
                Some(
                    v.to_str()
                        .ok()
                        .filter(|v| !v.is_empty() && v.len() <= 256)
                        .ok_or(ApiError(StatusCode::BAD_REQUEST, "invalid_context"))?
                        .to_owned(),
                )
            }
            None => None,
        };
        Ok(Self {
            actor_id: id(headers, "x-foundry-actor-id")?,
            organization_id: id(headers, "x-foundry-organization-id")?,
            conversation_id: id(headers, "x-foundry-conversation-id")?,
            operation_id: id(headers, "x-foundry-operation-id")?,
            project_id,
            external_grant_id: if headers.contains_key("x-foundry-external-grant-id") {
                Some(id(headers, "x-foundry-external-grant-id")?)
            } else {
                None
            },
        })
    }
    pub(crate) fn value(&self) -> Value {
        let mut value = serde_json::to_value(self).expect("request context serializes");
        if let Some(object) = value.as_object_mut() {
            object.remove("project_id");
            object.insert("backend_project".into(), json!(self.project_id));
        }
        value
    }
}
