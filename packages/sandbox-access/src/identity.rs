//! Scoped OpenShell machine tokens and authenticated platform provisioning.
use crate::{ApiError, config::Config};
use axum::http::{HeaderMap, StatusCode};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::RwLock;

/// Canonical issuer verification and a separate host-only policy service identity.
#[derive(Clone)]
pub struct Identity {
    service: system_identity::ServiceClient,
    policy: system_identity::ServiceClient,
    google: Arc<RwLock<Option<(Instant, JwkSet)>>>,
}
impl Identity {
    #[cfg(test)]
    pub(crate) async fn seed_google_keys(&self, keys: JwkSet) {
        *self.google.write().await = Some((Instant::now(), keys));
    }
    pub fn load(config: &Config) -> anyhow::Result<Self> {
        let service = system_identity::ServiceClient::load(&config.service_identity_file)?;
        let policy = system_identity::ServiceClient::load(&config.policy_identity_file)?;
        anyhow::ensure!(
            service.principal().issuer() == config.issuer
                && policy.principal().issuer() == config.issuer,
            "service identities must use the configured issuer"
        );
        anyhow::ensure!(
            service.audience() == config.audience && policy.audience() == config.audience,
            "service identities must use the configured resource audience"
        );
        Ok(Self {
            service,
            policy,
            google: Arc::new(RwLock::new(None)),
        })
    }
    pub async fn authenticate(
        &self,
        headers: &HeaderMap,
    ) -> Result<system_identity::Principal, ApiError> {
        self.service
            .verify_peer(bearer(headers)?)
            .await
            .map(|token| token.principal)
            .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))
    }
    pub(crate) fn policy_principal(&self) -> &system_identity::Principal {
        self.policy.principal()
    }
    pub(crate) async fn policy_token(&self) -> Result<String, ApiError> {
        self.policy
            .bearer()
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))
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
        let project_id = match headers.get("x-studio-project-id") {
            Some(v) => {
                ensure_single(headers, "x-studio-project-id")?;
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
            actor_id: id(headers, "x-studio-actor-id")?,
            organization_id: id(headers, "x-studio-organization-id")?,
            conversation_id: id(headers, "x-studio-conversation-id")?,
            operation_id: id(headers, "x-studio-operation-id")?,
            project_id,
            external_grant_id: if headers.contains_key("x-studio-external-grant-id") {
                Some(id(headers, "x-studio-external-grant-id")?)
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
