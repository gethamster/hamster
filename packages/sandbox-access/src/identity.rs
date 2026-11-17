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

/// A private validation cause paired with the unchanged public response.
#[derive(Debug)]
pub(crate) struct IdentityRefusal {
    pub(crate) reason: &'static str,
    pub(crate) error: ApiError,
}

#[derive(Clone, Copy)]
pub(crate) enum IdentityContext {
    Validator,
    Authenticate,
    Forward,
    Renewal,
}

impl IdentityRefusal {
    pub(crate) fn diagnostic(
        &self,
        context: IdentityContext,
    ) -> Option<(&'static str, &'static str)> {
        let site = match context {
            IdentityContext::Validator => return None,
            IdentityContext::Authenticate => "access_authenticate",
            IdentityContext::Forward => "forward_identity_authentication",
            IdentityContext::Renewal => "stream_renewal",
        };
        Some((site, self.reason))
    }

    pub(crate) fn report(self, context: IdentityContext) -> Self {
        if let Some((site, reason)) = self.diagnostic(context) {
            tracing::warn!(site, reason, "sandbox_identity_refused");
        }
        self
    }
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
    /// The in-cluster route to each tenant's identity service, when configured.
    issuer_transport: Option<IssuerTransport>,
}

/// [`Config::tenant_issuer_transport_origin_template`] and the CA that signs its TLS.
#[derive(Clone)]
struct IssuerTransport {
    template: String,
    ca_pem: Arc<[u8]>,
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
        let issuer_transport = config
            .tenant_issuer_transport_origin_template
            .as_ref()
            .map(|template| -> anyhow::Result<_> {
                Ok(IssuerTransport {
                    template: template.clone(),
                    ca_pem: std::fs::read(&config.private_ca_file)
                        .context("read the private CA for the tenant issuer transport")?
                        .into(),
                })
            })
            .transpose()?;
        Ok(Self {
            policy,
            google: Arc::new(RwLock::new(None)),
            local_provisioner,
            authorities: Default::default(),
            issuer_transport,
        })
    }
    pub async fn authenticate(
        &self,
        store: &crate::store::Store,
        headers: &HeaderMap,
    ) -> Result<system_identity::Principal, ApiError> {
        let presented = self
            .authenticate_token(store, bearer(headers)?)
            .await
            .map_err(|refusal| refusal.report(IdentityContext::Authenticate).error)?;
        Ok(presented.principal)
    }
    /// The tenant issuer's authority, reached through the configured in-cluster origin.
    fn authority(
        &self,
        principal: &system_identity::Principal,
        registration: &crate::store::Registration,
        team_namespace: &str,
    ) -> Result<system_identity::Authority, system_identity::Error> {
        let authority = system_identity::Authority::new(
            principal.issuer(),
            registration.issuer_ca_pem.as_deref().map(str::as_bytes),
        )?;
        match &self.issuer_transport {
            Some(transport) => authority.with_transport_origin(
                &crate::config::tenant_issuer_transport_origin(&transport.template, team_namespace),
                Some(&transport.ca_pem),
            ),
            None => Ok(authority),
        }
    }

    /// The registered caller a token belongs to and when the token expires, however it
    /// arrived: in a request's `authorization` header, or in an open stream's renewal
    /// frame.
    pub(crate) async fn authenticate_token(
        &self,
        store: &crate::store::Store,
        token: &str,
    ) -> Result<Presented, IdentityRefusal> {
        let principal = token_principal(token).map_err(|reason| {
            identity_refusal(reason, StatusCode::UNAUTHORIZED, "invalid_identity")
        })?;
        let (registration, binding) = store
            .registration_for(&principal)
            .map_err(|_| {
                identity_refusal(
                    "registration_lookup_failed",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "identity_unavailable",
                )
            })?
            .ok_or_else(|| {
                identity_refusal(
                    "registration_missing",
                    StatusCode::UNAUTHORIZED,
                    "invalid_identity",
                )
            })?;
        let key =
            serde_json::to_string(&(&registration, &binding.team_namespace)).map_err(|_| {
                identity_refusal(
                    "registration_serialization_failed",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "identity_unavailable",
                )
            })?;
        let authority = {
            let mut authorities = self.authorities.lock().await;
            if authorities.len() >= 1000 {
                authorities.clear();
            }
            match authorities.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                std::collections::hash_map::Entry::Vacant(entry) => entry
                    .insert(
                        self.authority(&principal, &registration, &binding.team_namespace)
                            .map_err(|_| {
                                identity_refusal(
                                    "authority_configuration_invalid",
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    "identity_unavailable",
                                )
                            })?,
                    )
                    .clone(),
            }
        };
        let verified = authority
            .verify(token, &registration.audience, 300)
            .await
            .map_err(|error| verification_refusal(&error))?;
        if verified.principal != principal {
            return Err(identity_refusal(
                "verified_principal_mismatch",
                StatusCode::UNAUTHORIZED,
                "invalid_identity",
            ));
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

fn identity_refusal(
    reason: &'static str,
    status: StatusCode,
    code: &'static str,
) -> IdentityRefusal {
    IdentityRefusal {
        reason,
        error: ApiError(status, code),
    }
    .report(IdentityContext::Validator)
}

fn token_principal(token: &str) -> Result<system_identity::Principal, &'static str> {
    use base64::Engine;
    if token.len() > 32768 {
        return Err("token_too_large");
    }
    let payload = token.split('.').nth(1).ok_or("token_payload_missing")?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| "token_payload_encoding_invalid")?;
    #[derive(Deserialize)]
    struct Selection {
        iss: String,
        sub: String,
    }
    let selection: Selection =
        serde_json::from_slice(&bytes).map_err(|_| "token_payload_invalid")?;
    system_identity::Principal::new(selection.iss, selection.sub)
        .map_err(|_| "token_principal_invalid")
}

/// An issuer that gave no answer decided nothing about the token: the caller waits and
/// asks again. Only the issuer's or the token's own fault is an invalid identity.
fn verification_refusal(error: &system_identity::Error) -> IdentityRefusal {
    use system_identity::Error;
    match error {
        Error::Unavailable | Error::Failed => identity_refusal(
            verification_reason(error),
            StatusCode::SERVICE_UNAVAILABLE,
            "identity_unavailable",
        ),
        _ => identity_refusal(
            verification_reason(error),
            StatusCode::UNAUTHORIZED,
            "invalid_identity",
        ),
    }
}

fn verification_reason(error: &system_identity::Error) -> &'static str {
    use system_identity::Error;
    match error {
        Error::InvalidPrincipal => "invalid_principal",
        Error::InvalidTrust => "invalid_trust",
        Error::InvalidToken => "invalid_token",
        Error::Unavailable => "identity_unavailable",
        Error::Rejected => "identity_rejected",
        Error::NotServed => "identity_not_served",
        Error::Failed => "identity_failed",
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

#[cfg(test)]
mod refusal_tests {
    use super::*;
    use axum::response::IntoResponse;
    use base64::Engine;

    #[test]
    fn token_selection_refusals_preserve_the_actual_parse_cause() {
        let payload = |value: &str| {
            format!(
                "header.{}.signature",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value)
            )
        };
        for (token, reason) in [
            ("x".repeat(32769), "token_too_large"),
            ("not-a-token".into(), "token_payload_missing"),
            (
                "header.!.signature".into(),
                "token_payload_encoding_invalid",
            ),
            (payload("not JSON"), "token_payload_invalid"),
            (
                payload(r#"{"iss":"","sub":"caller"}"#),
                "token_principal_invalid",
            ),
        ] {
            assert_eq!(token_principal(&token).err(), Some(reason));
        }
    }

    #[tokio::test]
    async fn typed_verification_refusals_keep_identical_invalid_identity_responses() {
        use system_identity::Error;
        for (error, reason) in [
            (Error::InvalidPrincipal, "invalid_principal"),
            (Error::InvalidTrust, "invalid_trust"),
            (Error::InvalidToken, "invalid_token"),
            (Error::Unavailable, "identity_unavailable"),
            (Error::Rejected, "identity_rejected"),
            (Error::NotServed, "identity_not_served"),
            (Error::Failed, "identity_failed"),
        ] {
            assert_eq!(verification_reason(&error), reason);
            // An issuer that gave no answer is an outage the caller waits out, not an
            // invalid identity: a 401 ends the caller's open streams and its binding.
            let unanswered = matches!(error, Error::Unavailable | Error::Failed);
            let response = verification_refusal(&error).error.into_response();
            let (status, body): (_, &[u8]) = if unanswered {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    br#"{"error":{"code":"identity_unavailable","message":"identity_unavailable"}}"#,
                )
            } else {
                (
                    StatusCode::UNAUTHORIZED,
                    br#"{"error":{"code":"invalid_identity","message":"invalid_identity"}}"#,
                )
            };
            assert_eq!(response.status(), status, "{reason}");
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .expect("body")
                    .as_ref(),
                body,
            );
        }
    }

    #[tokio::test]
    async fn malformed_unregistered_and_invalid_tokens_keep_identical_public_responses() {
        use crate::test_fixture::{fixture, mint};
        let f = fixture().await;
        let payload = |value: &str| {
            format!(
                "header.{}.signature",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value)
            )
        };
        for (token, reason) in [
            ("x".repeat(32769), "token_too_large"),
            ("not-a-token".into(), "token_payload_missing"),
            (
                "header.!.signature".into(),
                "token_payload_encoding_invalid",
            ),
            (payload("not JSON"), "token_payload_invalid"),
            (
                payload(r#"{"iss":"","sub":"caller"}"#),
                "token_principal_invalid",
            ),
            (mint(&f.state, "unregistered"), "registration_missing"),
            (
                format!("{}.invalid", mint(&f.state, "tenant:tenant-a")),
                "invalid_token",
            ),
        ] {
            let error = match f
                .app
                .identity
                .authenticate_token(&f.app.store, &token)
                .await
            {
                Err(error) => error,
                Ok(_) => panic!("token must be refused"),
            };
            assert_eq!(error.reason, reason);
            assert_eq!(error.diagnostic(IdentityContext::Validator), None);
            assert_eq!(
                error.diagnostic(IdentityContext::Authenticate),
                Some(("access_authenticate", reason)),
            );
            assert_eq!(
                error.diagnostic(IdentityContext::Forward),
                Some(("forward_identity_authentication", reason)),
            );
            let response = error.error.into_response();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .expect("body")
                    .as_ref(),
                br#"{"error":{"code":"invalid_identity","message":"invalid_identity"}}"#,
            );
        }
    }
}

#[cfg(test)]
mod local_refusal_response_tests {
    use super::*;
    use axum::response::IntoResponse;

    #[tokio::test]
    async fn local_identity_causes_do_not_change_public_response_bytes() {
        for (reason, status, code) in [
            (
                "registration_lookup_failed",
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_unavailable",
            ),
            (
                "registration_serialization_failed",
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_unavailable",
            ),
            (
                "authority_configuration_invalid",
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_unavailable",
            ),
            (
                "registration_missing",
                StatusCode::UNAUTHORIZED,
                "invalid_identity",
            ),
            (
                "verified_principal_mismatch",
                StatusCode::UNAUTHORIZED,
                "invalid_identity",
            ),
        ] {
            let response = identity_refusal(reason, status, code).error.into_response();
            assert_eq!(response.status(), status);
            let expected: &[u8] = if status == StatusCode::UNAUTHORIZED {
                br#"{"error":{"code":"invalid_identity","message":"invalid_identity"}}"#
            } else {
                br#"{"error":{"code":"identity_unavailable","message":"identity_unavailable"}}"#
            };
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .expect("body")
                    .as_ref(),
                expected,
            );
        }
    }
}
