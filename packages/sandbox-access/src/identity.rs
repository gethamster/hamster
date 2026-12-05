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
    /// The token's claimed issuer and subject. Neither is secret. Unset until the token parses.
    pub(crate) principal: Option<(String, String)>,
    /// The owner-facing route that asked, when the caller named one.
    pub(crate) route: Option<&'static str>,
}

/// The least time between two logged refusals for one principal and reason.
const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(600);
const REFUSAL_LOG_CAPACITY: usize = 1024;

/// Lets the first refusal for a principal through, then at most one per interval, and
/// counts the ones it held back so the next logged line can say so.
#[derive(Default)]
pub(crate) struct RefusalLimiter {
    seen: std::collections::HashMap<String, (Instant, u64)>,
}

impl RefusalLimiter {
    /// `Some(suppressed)` when the refusal should be logged, with the count held back
    /// since the last logged one; `None` when it should stay quiet.
    pub(crate) fn admit(&mut self, key: &str, now: Instant, interval: Duration) -> Option<u64> {
        if self.seen.len() >= REFUSAL_LOG_CAPACITY && !self.seen.contains_key(key) {
            self.seen
                .retain(|_, (logged, _)| now.duration_since(*logged) < interval);
            if self.seen.len() >= REFUSAL_LOG_CAPACITY {
                return Some(0);
            }
        }
        match self.seen.get_mut(key) {
            Some((logged, suppressed)) if now.duration_since(*logged) < interval => {
                *suppressed += 1;
                None
            }
            Some((logged, suppressed)) => {
                let held = std::mem::take(suppressed);
                *logged = now;
                Some(held)
            }
            None => {
                self.seen.insert(key.to_owned(), (now, 0));
                Some(0)
            }
        }
    }
}

static REFUSAL_LIMITER: std::sync::Mutex<Option<RefusalLimiter>> = std::sync::Mutex::new(None);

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

    pub(crate) fn with_route(mut self, route: &'static str) -> Self {
        self.route = Some(route);
        self
    }

    fn with_principal(mut self, principal: &system_identity::Principal) -> Self {
        self.principal = Some((
            principal.issuer().to_owned(),
            principal.subject().to_owned(),
        ));
        self
    }

    pub(crate) fn report(self, context: IdentityContext) -> Self {
        if let Some((site, reason)) = self.diagnostic(context) {
            let route = self.route.unwrap_or("unspecified");
            match &self.principal {
                Some((issuer, subject)) => {
                    let key = format!("{issuer}\n{subject}\n{reason}");
                    let admitted = REFUSAL_LIMITER
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .get_or_insert_with(RefusalLimiter::default)
                        .admit(&key, Instant::now(), REFUSAL_LOG_INTERVAL);
                    if let Some(suppressed) = admitted {
                        tracing::warn!(
                            site,
                            route,
                            reason,
                            issuer = %issuer,
                            subject = %subject,
                            suppressed,
                            "sandbox_identity_refused"
                        );
                    }
                }
                None => tracing::warn!(site, route, reason, "sandbox_identity_refused"),
            }
        }
        self
    }
}

/// Canonical issuer verification and a separate host-only policy service identity.
#[derive(Clone)]
pub struct Identity {
    policy: system_identity::ServiceClient,
    google: Arc<RwLock<Option<(Instant, JwkSet)>>>,
    /// SHA-256 of the configured provisioner token, read once at startup. When present
    /// it is the only provisioner credential.
    provisioner_token: Option<[u8; 32]>,
    authorities: Arc<tokio::sync::Mutex<std::collections::HashMap<String, TenantAuthority>>>,
    /// The in-cluster route to each tenant's identity service, when configured.
    issuer_transport: Option<IssuerTransport>,
}

/// [`Config::tenant_issuer_transport_origin_template`] and the namespaces it serves.
#[derive(Clone)]
struct IssuerTransport {
    template: String,
    namespaces: Option<std::collections::BTreeSet<String>>,
}

/// A tenant issuer's authority, and whether it goes through the in-cluster route.
#[derive(Clone)]
struct TenantAuthority {
    authority: system_identity::Authority,
    in_cluster: bool,
}
impl Identity {
    #[cfg(test)]
    pub(crate) async fn seed_google_keys(&self, keys: JwkSet) {
        *self.google.write().await = Some((Instant::now(), keys));
    }
    pub fn load(config: &Config) -> anyhow::Result<Self> {
        // A Standalone names its identity service's loopback listener in the environment
        // (`SYSTEM_ISSUER_TRANSPORT_ORIGIN`) or in the identity file.
        let service =
            system_identity::ServiceClient::load_for_deployment(&config.service_identity_file)?;
        let policy =
            system_identity::ServiceClient::load_for_deployment(&config.policy_identity_file)?;
        anyhow::ensure!(
            service.principal().issuer() == config.issuer
                && policy.principal().issuer() == config.issuer,
            "service identities must use the configured issuer"
        );
        anyhow::ensure!(
            service.audience() == config.audience && policy.audience() == config.audience,
            "service identities must use the configured resource audience"
        );
        let provisioner_token = config
            .provisioner_token_file
            .as_deref()
            .or(config.local_provisioner_token_file.as_deref())
            .map(load_provisioner_token)
            .transpose()?;
        let issuer_transport =
            config
                .tenant_issuer_transport_origin_template
                .as_ref()
                .map(|template| IssuerTransport {
                    template: template.clone(),
                    namespaces: config.tenant_issuer_transport_namespaces.clone(),
                });
        Ok(Self {
            policy,
            google: Arc::new(RwLock::new(None)),
            provisioner_token,
            authorities: Default::default(),
            issuer_transport,
        })
    }
    pub async fn authenticate(
        &self,
        store: &crate::store::Store,
        headers: &HeaderMap,
        route: &'static str,
    ) -> Result<system_identity::Principal, ApiError> {
        let presented = self
            .authenticate_token(store, bearer(headers)?)
            .await
            .map_err(|refusal| {
                refusal
                    .with_route(route)
                    .report(IdentityContext::Authenticate)
                    .error
            })?;
        Ok(presented.principal)
    }
    /// The tenant issuer's authority. It goes through the configured in-cluster origin
    /// when the tenant is in scope and has an enrolled Studio CA: that CA signs the
    /// tenant's private listener, as the Studio authorization call trusts it. Otherwise
    /// it goes through this installation's loopback listener when the issuer is this
    /// service's own ([`Self::local_issuer_transport`]), and else to the public address.
    fn authority(
        &self,
        principal: &system_identity::Principal,
        registration: &crate::store::Registration,
        binding: &crate::store::Binding,
    ) -> Result<TenantAuthority, system_identity::Error> {
        let authority = Self::public_authority(principal, registration)?;
        let transport = self.issuer_transport.as_ref().filter(|transport| {
            transport
                .namespaces
                .as_ref()
                .is_none_or(|namespaces| namespaces.contains(&binding.team_namespace))
        });
        Ok(match (transport, &binding.studio_ca_pem) {
            (Some(transport), Some(studio_ca)) => TenantAuthority {
                authority: authority.with_transport_origin(
                    &crate::config::tenant_issuer_transport_origin(
                        &transport.template,
                        &binding.team_namespace,
                    ),
                    Some(studio_ca.as_bytes()),
                )?,
                in_cluster: true,
            },
            _ => TenantAuthority {
                authority: match self.local_issuer_transport(principal) {
                    Some(origin) => authority.with_transport_origin(origin, None)?,
                    None => authority,
                },
                in_cluster: false,
            },
        })
    }

    /// The loopback listener of this installation's own identity service, for a token
    /// of the issuer that this service's own identity uses. The operator names it in
    /// the environment (`SYSTEM_ISSUER_TRANSPORT_ORIGIN`), as a Standalone's installer
    /// does, or in the policy identity file (`issuer_transport_origin`), as its identity
    /// launcher does. The token is still verified against the public issuer; only the
    /// discovery and key requests stay on this host. That listener is the issuer, so
    /// there is no other route to try when it does not answer.
    fn local_issuer_transport(&self, principal: &system_identity::Principal) -> Option<&str> {
        self.policy.issuer_transport_origin().filter(|origin| {
            origin.starts_with("http://") && principal.issuer() == self.policy.principal().issuer()
        })
    }

    fn public_authority(
        principal: &system_identity::Principal,
        registration: &crate::store::Registration,
    ) -> Result<system_identity::Authority, system_identity::Error> {
        system_identity::Authority::new(
            principal.issuer(),
            registration.issuer_ca_pem.as_deref().map(str::as_bytes),
        )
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
        self.authenticate_principal(store, token, &principal)
            .await
            .map_err(|refusal| refusal.with_principal(&principal))
    }

    async fn authenticate_principal(
        &self,
        store: &crate::store::Store,
        token: &str,
        principal: &system_identity::Principal,
    ) -> Result<Presented, IdentityRefusal> {
        let (registration, binding) = store
            .registration_for(principal)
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
        let key = serde_json::to_string(&(
            &registration,
            &binding.team_namespace,
            binding
                .studio_ca_pem
                .as_deref()
                .map(crate::studio_trust::fingerprint),
        ))
        .map_err(|_| {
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
            match authorities.entry(key.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                std::collections::hash_map::Entry::Vacant(entry) => entry
                    .insert(
                        self.authority(principal, &registration, &binding)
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
        let verified = match authority
            .authority
            .verify(token, &registration.audience, 300)
            .await
        {
            Err(error) if authority.in_cluster && in_cluster_route_failed(&error) => {
                tracing::warn!(
                    team_namespace = %binding.team_namespace,
                    reason = verification_reason(&error),
                    "in-cluster identity route failed; using the public issuer address"
                );
                let public = Self::public_authority(principal, &registration)
                    .map_err(|error| verification_refusal(&error))?;
                // A route that cannot work as configured stays off for this tenant until
                // restart; an unanswered request retries it next time.
                if !matches!(
                    error,
                    system_identity::Error::Unavailable | system_identity::Error::Failed
                ) {
                    self.authorities.lock().await.insert(
                        key,
                        TenantAuthority {
                            authority: public.clone(),
                            in_cluster: false,
                        },
                    );
                }
                public.verify(token, &registration.audience, 300).await
            }
            result => result,
        }
        .map_err(|error| verification_refusal(&error))?;
        if verified.principal != *principal {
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
    /// Authenticate the platform provisioner: the dedicated token when one is
    /// configured (and then nothing else), otherwise a Google service-account
    /// token checked against fresh, pinned Google JWKS.
    pub async fn provisioner(
        &self,
        config: &Config,
        http: &reqwest::Client,
        headers: &HeaderMap,
    ) -> Result<(), ApiError> {
        let token = bearer(headers)?;
        if let Some(expected) = &self.provisioner_token {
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
        principal: None,
        route: None,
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
/// An in-cluster failure the public route may not share. A token or principal the
/// issuer refused is final on either route.
fn in_cluster_route_failed(error: &system_identity::Error) -> bool {
    !matches!(
        error,
        system_identity::Error::InvalidToken | system_identity::Error::InvalidPrincipal
    )
}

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
/// Read the provisioner token once: a regular file, not readable by group or
/// others, holding at least 32 bytes of printable ASCII after trimming. Only a
/// digest is kept in memory.
fn load_provisioner_token(path: &std::path::Path) -> anyhow::Result<[u8; 32]> {
    use std::io::Read;
    let before = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(
        !before.file_type().is_symlink(),
        "provisioner token must not be a symlink"
    );
    let file = std::fs::File::open(path).context("open provisioner token file")?;
    let metadata = file.metadata().context("stat provisioner token file")?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() <= 4096,
        "provisioner token file must be a small regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        anyhow::ensure!(
            before.dev() == metadata.dev() && before.ino() == metadata.ino(),
            "provisioner token file changed while opening"
        );
        anyhow::ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "provisioner token file must not be accessible by group or others"
        );
    }
    let mut contents = String::new();
    file.take(4097)
        .read_to_string(&mut contents)
        .context("read provisioner token file")?;
    let token = contents.trim();
    anyhow::ensure!(
        contents.len() <= 4096 && token.len() >= 32 && token.bytes().all(|b| b.is_ascii_graphic()),
        "provisioner token must be at least 32 printable ASCII bytes"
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

#[cfg(test)]
mod issuer_transport_tests {
    use super::*;
    use crate::test_fixture::{fixture, mint};

    const TEMPLATE: &str = "https://studio-internal.{team_namespace}.svc.cluster.local";

    fn with_transport(identity: &Identity, namespaces: Option<&[&str]>) -> Identity {
        Identity {
            issuer_transport: Some(IssuerTransport {
                template: TEMPLATE.into(),
                namespaces: namespaces.map(|n| n.iter().map(|s| s.to_string()).collect()),
            }),
            authorities: Default::default(),
            ..identity.clone()
        }
    }

    /// The in-cluster route trusts the tenant's enrolled Studio CA, not
    /// `private_ca_file`, and only for tenants in scope that have one.
    #[tokio::test]
    async fn the_in_cluster_route_trusts_the_tenant_studio_ca_in_scope() {
        let f = fixture().await;
        let (registration, binding) = f
            .app
            .store
            .registration_for(
                &system_identity::Principal::new(&f.app.config.issuer, "tenant:tenant-a")
                    .expect("principal"),
            )
            .expect("registration lookup")
            .expect("tenant-a is registered");
        let principal = registration.principal.clone();
        let route = |identity: &Identity, binding: &crate::store::Binding| {
            identity
                .authority(&principal, &registration, binding)
                .map(|authority| authority.in_cluster)
        };
        let all = with_transport(&f.app.identity, None);
        assert_eq!(route(&all, &binding).ok(), Some(true));
        // The Studio CA, not the private CA, signs the route: a bad one is refused.
        let bad_ca = crate::store::Binding {
            studio_ca_pem: Some("not a certificate".into()),
            ..binding.clone()
        };
        assert!(route(&all, &bad_ca).is_err());
        let no_ca = crate::store::Binding {
            studio_ca_pem: None,
            ..binding.clone()
        };
        assert_eq!(route(&all, &no_ca).ok(), Some(false));
        let other = with_transport(&f.app.identity, Some(&["team-other"]));
        assert_eq!(route(&other, &binding).ok(), Some(false));
        let listed = with_transport(&f.app.identity, Some(&[binding.team_namespace.as_str()]));
        assert_eq!(route(&listed, &binding).ok(), Some(true));
    }

    /// A tenant whose in-cluster route cannot be reached is still verified, through
    /// its public issuer address.
    #[tokio::test]
    async fn a_failed_in_cluster_route_falls_back_to_the_public_issuer() {
        let f = fixture().await;
        let identity = with_transport(&f.app.identity, None);
        let token = mint(&f.state, "tenant:tenant-a");
        let presented = identity
            .authenticate_token(&f.app.store, &token)
            .await
            .unwrap_or_else(|refusal| panic!("refused: {}", refusal.reason));
        assert_eq!(presented.principal.subject(), "tenant:tenant-a");
        // A refused token stays refused on the fallback.
        let refused = identity
            .authenticate_token(&f.app.store, &format!("{token}.invalid"))
            .await
            .err()
            .expect("token must be refused");
        assert_eq!(refused.reason, "invalid_token");
    }

    #[tokio::test]
    async fn changed_studio_trust_builds_a_fresh_cached_authority() {
        let f = fixture().await;
        let token = mint(&f.state, "tenant:tenant-a");
        f.app
            .identity
            .authenticate_token(&f.app.store, &token)
            .await
            .unwrap_or_else(|refusal| panic!("refused: {}", refusal.reason));
        let cached = f.app.identity.authorities.lock().await.len();
        let binding = f
            .app
            .store
            .binding("tenant-a")
            .expect("binding")
            .expect("tenant");
        let old = binding.studio_ca_pem.expect("trust");
        let overlap = format!("{old}\n{old}");
        {
            let _guard = f.app.store.mutation.lock().await;
            f.app
                .store
                .replace_studio_trust("tenant-a", &crate::studio_trust::fingerprint(&old), overlap)
                .expect("stored trust")
                .expect("matching fingerprint");
        }
        f.app
            .identity
            .authenticate_token(&f.app.store, &token)
            .await
            .unwrap_or_else(|refusal| panic!("refused: {}", refusal.reason));
        assert_eq!(f.app.identity.authorities.lock().await.len(), cached + 1);
    }

    /// The fixture's identity with a policy identity file that names `origin` as its
    /// `issuer_transport_origin`.
    fn with_policy_origin(f: &crate::test_fixture::Fixture, origin: &str) -> Identity {
        use std::os::unix::fs::PermissionsExt;
        let mut value: Value = serde_json::from_slice(
            &std::fs::read(&f.app.config.policy_identity_file).expect("policy identity"),
        )
        .expect("policy identity JSON");
        value["issuer_transport_origin"] = json!(origin);
        let path = f._dir.path().join("policy-with-origin.json");
        std::fs::write(&path, value.to_string()).expect("policy identity with origin");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("private policy identity");
        Identity {
            policy: system_identity::ServiceClient::load(&path).expect("policy identity loads"),
            authorities: Default::default(),
            ..f.app.identity.clone()
        }
    }

    /// On a Standalone the policy identity file names the identity service's loopback
    /// listener. A registered token of that issuer is verified with keys read there,
    /// under the public issuer's host, and not at the public issuer address.
    #[tokio::test]
    async fn a_registered_token_of_the_own_issuer_is_verified_on_the_loopback_listener() {
        use axum::{Json, Router, extract::State, routing::get};
        let f = fixture().await;
        let issuer = f.app.config.issuer.clone();
        type Hosts = Arc<std::sync::Mutex<Vec<String>>>;
        let hosts = Hosts::default();
        // Answers `body`, and records the host the request named.
        let answer = |body: Value| {
            get(
                move |State(hosts): State<Hosts>, headers: HeaderMap| async move {
                    let host = headers["host"].to_str().unwrap_or_default().to_owned();
                    hosts.lock().expect("hosts").push(host);
                    Json(body)
                },
            )
        };
        let local = Router::new()
            .route(
                "/.well-known/openid-configuration",
                answer(json!({
                    "issuer": issuer, "jwks_uri": format!("{issuer}/keys"),
                    "token_endpoint": format!("{issuer}/token"),
                    "introspection_endpoint": format!("{issuer}/introspect"),
                })),
            )
            .route("/keys", answer(json!({"keys": [f.state.jwk]})))
            .with_state(hosts.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let origin = format!("http://{}", listener.local_addr().expect("address"));
        let server = tokio::spawn(async move { axum::serve(listener, local).await });

        let identity = with_policy_origin(&f, &origin);
        let presented = identity
            .authenticate_token(&f.app.store, &mint(&f.state, "tenant:tenant-a"))
            .await
            .unwrap_or_else(|refusal| panic!("refused: {}", refusal.reason));
        assert_eq!(presented.principal.subject(), "tenant:tenant-a");
        // Discovery and keys were read on the loopback listener, as the public issuer.
        let public_host = issuer.strip_prefix("https://").expect("HTTPS issuer");
        assert_eq!(*hosts.lock().expect("hosts"), [public_host, public_host]);
        // The token is still checked against those keys: a changed one is refused.
        let refused = identity
            .authenticate_token(
                &f.app.store,
                &format!("{}.invalid", mint(&f.state, "tenant:tenant-a")),
            )
            .await
            .err()
            .expect("token must be refused");
        assert_eq!(refused.reason, "invalid_token");
        server.abort();
    }

    /// Only a loopback origin, and only for the issuer the policy identity itself
    /// uses, moves a registered token's check off the public issuer address.
    #[tokio::test]
    async fn the_loopback_route_serves_only_the_own_issuer_and_a_loopback_origin() {
        let f = fixture().await;
        let own = system_identity::Principal::new(&f.app.config.issuer, "tenant:tenant-a")
            .expect("principal");
        let other = system_identity::Principal::new("https://other.example", "tenant:tenant-a")
            .expect("principal");
        assert_eq!(f.app.identity.local_issuer_transport(&own), None);
        let local = with_policy_origin(&f, "http://127.0.0.1:17314");
        assert_eq!(
            local.local_issuer_transport(&own),
            Some("http://127.0.0.1:17314/")
        );
        assert_eq!(local.local_issuer_transport(&other), None);
        // An in-cluster origin needs the tenant's CA, which the template route supplies.
        let cluster = with_policy_origin(&f, "https://studio-internal.team-a.svc.cluster.local");
        assert_eq!(cluster.local_issuer_transport(&own), None);
    }
}

#[cfg(test)]
mod refusal_limiter_tests {
    use super::*;

    #[test]
    fn first_refusal_logs_then_one_per_interval_with_a_suppressed_count() {
        let mut limiter = RefusalLimiter::default();
        let start = Instant::now();
        let interval = Duration::from_secs(600);
        assert_eq!(limiter.admit("a", start, interval), Some(0));
        for second in 1..=20 {
            assert_eq!(
                limiter.admit("a", start + Duration::from_secs(second), interval),
                None
            );
        }
        // A different principal is not held back by the first.
        assert_eq!(limiter.admit("b", start, interval), Some(0));
        assert_eq!(
            limiter.admit("a", start + Duration::from_secs(601), interval),
            Some(20)
        );
        assert_eq!(
            limiter.admit("a", start + Duration::from_secs(602), interval),
            None
        );
    }

    #[test]
    fn a_full_table_never_grows_and_still_logs_new_principals() {
        let mut limiter = RefusalLimiter::default();
        let now = Instant::now();
        let interval = Duration::from_secs(600);
        for n in 0..REFUSAL_LOG_CAPACITY {
            limiter.admit(&n.to_string(), now, interval);
        }
        assert_eq!(limiter.admit("new", now, interval), Some(0));
        assert!(limiter.seen.len() <= REFUSAL_LOG_CAPACITY);
    }

    #[test]
    fn a_refusal_carries_the_principal_and_route() {
        let principal = system_identity::Principal::new(
            "https://issuer.example".to_owned(),
            "tenant:a".to_owned(),
        )
        .expect("principal");
        let refusal = identity_refusal("registration_missing", StatusCode::UNAUTHORIZED, "x")
            .with_principal(&principal)
            .with_route("drain");
        assert_eq!(
            refusal.principal,
            Some(("https://issuer.example".into(), "tenant:a".into()))
        );
        assert_eq!(refusal.route, Some("drain"));
    }
}
