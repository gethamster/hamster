//! Scoped OpenShell machine tokens and authenticated platform provisioning.
use crate::{ApiError, config::Config};
use anyhow::Context;
use axum::http::{HeaderMap, StatusCode};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::RwLock;

/// A caller's verified token: whose it is and the moment it expires, which is at most
/// 300 seconds after its issuer made it.
pub(crate) struct Presented {
    pub(crate) principal: system_identity::Principal,
    pub(crate) expires: tokio::time::Instant,
}

/// Canonical issuer verification and a separate host-only policy service identity.
#[derive(Clone)]
pub struct Identity {
    policy: system_identity::ServiceClient,
    google: Arc<RwLock<Option<(Instant, JwkSet)>>>,
    /// SHA-256 of the local provisioner token, read once at startup. When present
    /// it is the only provisioner credential.
    local_provisioner: Option<[u8; 32]>,
    authorities:
        Arc<tokio::sync::Mutex<std::collections::HashMap<String, system_identity::Authority>>>,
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
        let local_provisioner = config
            .local_provisioner_token_file
            .as_deref()
            .map(load_local_provisioner_token)
            .transpose()?;
        Ok(Self {
            policy,
            google: Arc::new(RwLock::new(None)),
            local_provisioner,
            authorities: Default::default(),
        })
    }
    pub async fn authenticate(
        &self,
        store: &crate::store::Store,
        headers: &HeaderMap,
    ) -> Result<system_identity::Principal, ApiError> {
        let presented = self.authenticate_token(store, bearer(headers)?).await?;
        Ok(presented.principal)
    }
    /// The registered caller a token belongs to and when the token expires, however it
    /// arrived: in a request's `authorization` header, or in an open stream's renewal
    /// frame.
    pub(crate) async fn authenticate_token(
        &self,
        store: &crate::store::Store,
        token: &str,
    ) -> Result<Presented, ApiError> {
        use base64::Engine;
        if token.len() > 32768 {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"));
        }
        let payload = token
            .split('.')
            .nth(1)
            .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        #[derive(Deserialize)]
        struct Selection {
            iss: String,
            sub: String,
        }
        let selection: Selection = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        let principal = system_identity::Principal::new(selection.iss, selection.sub)
            .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        let registration = store
            .registration_for(&principal)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
            .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        let key = serde_json::to_string(&registration)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?;
        let authority = {
            let mut authorities = self.authorities.lock().await;
            if authorities.len() >= 1000 {
                authorities.clear();
            }
            authorities
                .entry(key)
                .or_insert(
                    system_identity::Authority::new(
                        principal.issuer(),
                        registration.issuer_ca_pem.as_deref().map(str::as_bytes),
                    )
                    .map_err(|_| {
                        ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable")
                    })?,
                )
                .clone()
        };
        let verified = authority
            .verify(token, &registration.audience, 300)
            .await
            .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
        if verified.principal != principal {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"));
        }
        let left = (std::time::UNIX_EPOCH + Duration::from_secs(verified.expires_at))
            .duration_since(std::time::SystemTime::now())
            .unwrap_or_default();
        Ok(Presented {
            principal: verified.principal,
            expires: tokio::time::Instant::now() + left,
        })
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
    /// Authenticate the platform provisioner: the local token when one is
    /// configured (and then nothing else), otherwise a Google service-account
    /// token checked against fresh, pinned Google JWKS.
    pub async fn provisioner(
        &self,
        config: &Config,
        http: &reqwest::Client,
        headers: &HeaderMap,
    ) -> Result<(), ApiError> {
        let token = bearer(headers)?;
        if let Some(expected) = &self.local_provisioner {
            use subtle::ConstantTimeEq;
            let presented: [u8; 32] = Sha256::digest(token.as_bytes()).into();
            return if bool::from(presented.ct_eq(expected)) {
                Ok(())
            } else {
                Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))
            };
        }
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
/// Read the local provisioner token once: a regular file, not readable by group or
/// others, holding at least 32 bytes of printable ASCII after trimming. Only a
/// digest is kept in memory.
fn load_local_provisioner_token(path: &std::path::Path) -> anyhow::Result<[u8; 32]> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).context("open local provisioner token file")?;
    let metadata = file
        .metadata()
        .context("stat local provisioner token file")?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() <= 4096,
        "local provisioner token file must be a small regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "local provisioner token file must not be accessible by group or others"
        );
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .context("read local provisioner token file")?;
    let token = contents.trim();
    anyhow::ensure!(
        token.len() >= 32 && token.bytes().all(|b| b.is_ascii_graphic()),
        "local provisioner token must be at least 32 printable ASCII bytes"
    );
    Ok(Sha256::digest(token.as_bytes()).into())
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
/// Validated request context forwarded only to the enrolled tenant's Studio.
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
