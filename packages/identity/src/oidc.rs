//! Shared OIDC discovery, verification and subject-preserving token exchange.
use super::{Error, Principal, Trust, VerifiedToken, verify};
use jsonwebtoken::jwk::JwkSet;
use serde::Deserialize;
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use url::Url;

const MAX_RESPONSE: usize = 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(30);

/// OIDC access token whose value is never included in debug output.
#[derive(Clone)]
pub struct Token {
    value: String,
    principal: Principal,
    expires_at: u64,
}

impl Token {
    /// The authenticated principal preserved across token exchanges.
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// The issuer-authenticated token expiry.
    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }

    /// Borrow the credential only when constructing the authenticated request.
    pub fn expose(&self) -> &str {
        &self.value
    }
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
    token_endpoint: String,
    introspection_endpoint: String,
}

struct Metadata {
    loaded: Instant,
    keys: JwkSet,
    token_endpoint: Url,
    introspection_endpoint: Url,
}

/// One trusted issuer shared by every deployment's internal service clients.
#[derive(Clone)]
pub struct Authority {
    issuer: String,
    client: reqwest::Client,
    metadata: Arc<Mutex<Option<Metadata>>>,
}

impl Authority {
    /// Configure an HTTPS or host-loopback issuer and optional installation CA.
    ///
    /// # Errors
    /// Rejects insecure issuer URLs, malformed CA certificates and invalid HTTP configuration.
    pub fn new(issuer: &str, ca_pem: Option<&[u8]>) -> Result<Self, Error> {
        let url = Url::parse(issuer).map_err(|_| Error::InvalidTrust)?;
        let loopback = match url.host() {
            Some(url::Host::Domain(host)) => host == "localhost",
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        };
        if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::InvalidTrust);
        }
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!(
                "hamster-system-identity/",
                env!("CARGO_PKG_VERSION")
            ))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5));
        if let Some(pem) = ca_pem {
            builder = builder.add_root_certificate(
                reqwest::Certificate::from_pem(pem).map_err(|_| Error::InvalidTrust)?,
            );
        }
        Ok(Self {
            issuer: issuer.into(),
            client: builder.build().map_err(|_| Error::InvalidTrust)?,
            metadata: Arc::new(Mutex::new(None)),
        })
    }

    async fn read<T: serde::de::DeserializeOwned>(
        &self,
        mut response: reqwest::Response,
    ) -> Result<T, Error> {
        if matches!(response.status().as_u16(), 502..=504) {
            return Err(Error::Unavailable);
        }
        if response.status().is_client_error() {
            return Err(Error::Rejected);
        }
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|size| size > MAX_RESPONSE as u64)
        {
            return Err(Error::Failed);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE {
                return Err(Error::Failed);
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| Error::Failed)
    }

    fn endpoint(&self, value: &str) -> Result<Url, Error> {
        let issuer = Url::parse(&self.issuer).map_err(|_| Error::InvalidTrust)?;
        let endpoint = Url::parse(value).map_err(|_| Error::InvalidTrust)?;
        if endpoint.origin() != issuer.origin()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(Error::InvalidTrust);
        }
        Ok(endpoint)
    }

    async fn metadata(&self) -> Result<tokio::sync::MutexGuard<'_, Option<Metadata>>, Error> {
        let mut cached = self.metadata.lock().await;
        if cached
            .as_ref()
            .is_some_and(|v| v.loaded.elapsed() < CACHE_TTL)
        {
            return Ok(cached);
        }
        let discovery: Discovery = self
            .read(
                self.client
                    .get(format!(
                        "{}/.well-known/openid-configuration",
                        self.issuer.trim_end_matches('/')
                    ))
                    .send()
                    .await
                    .map_err(transport)?,
            )
            .await?;
        if discovery.issuer != self.issuer {
            return Err(Error::InvalidTrust);
        }
        let token_endpoint = self.endpoint(&discovery.token_endpoint)?;
        let introspection_endpoint = self.endpoint(&discovery.introspection_endpoint)?;
        let keys = self
            .read(
                self.client
                    .get(self.endpoint(&discovery.jwks_uri)?)
                    .send()
                    .await
                    .map_err(transport)?,
            )
            .await?;
        *cached = Some(Metadata {
            loaded: Instant::now(),
            keys,
            token_endpoint,
            introspection_endpoint,
        });
        Ok(cached)
    }

    /// Verify the issuer, audience, signature and bounded lifetime with the shared contract.
    ///
    /// # Errors
    /// Rejects invalid or expired credentials and unavailable or inconsistent issuer metadata.
    pub async fn verify(
        &self,
        token: &str,
        audience: &str,
        max_lifetime_seconds: u64,
    ) -> Result<VerifiedToken, Error> {
        let metadata = self.metadata().await?;
        let keys = &metadata.as_ref().ok_or(Error::Unavailable)?.keys;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_secs();
        verify(
            token,
            keys,
            &Trust {
                issuer: &self.issuer,
                audience,
                max_lifetime_seconds,
            },
            now,
        )
    }

    /// Verify a token and ask its issuer whether its authorization remains active.
    ///
    /// # Errors
    /// Rejects revoked tokens, a changed introspected subject, and issuer outages.
    pub async fn verify_active(
        &self,
        token: &str,
        audience: &str,
        max_lifetime_seconds: u64,
        client_id: &str,
        client_secret: &str,
    ) -> Result<VerifiedToken, Error> {
        let verified = self.verify(token, audience, max_lifetime_seconds).await?;
        let endpoint = self
            .metadata()
            .await?
            .as_ref()
            .ok_or(Error::Unavailable)?
            .introspection_endpoint
            .clone();
        let response = self
            .client_auth(self.client.post(endpoint), client_id, client_secret)
            .form(&[("token", token), ("token_type_hint", "access_token")])
            .send()
            .await
            .map_err(transport)?;
        #[derive(Deserialize)]
        struct Status {
            active: bool,
            sub: Option<String>,
        }
        let status: Status = self.read(response).await?;
        if !status.active || status.sub.as_deref() != Some(verified.principal.subject()) {
            return Err(Error::InvalidToken);
        }
        Ok(verified)
    }

    fn client_auth(
        &self,
        request: reqwest::RequestBuilder,
        id: &str,
        secret: &str,
    ) -> reqwest::RequestBuilder {
        let encoded = |value: &str| {
            url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
        };
        request.basic_auth(encoded(id), Some(encoded(secret)))
    }

    /// Authenticate a registered service principal with the issuer's client-credentials grant.
    ///
    /// # Errors
    /// Rejects failed grants, a changed principal, invalid tokens or authority outside the request.
    pub async fn client_credentials(
        &self,
        expected: &Principal,
        audience: &str,
        scopes: &[&str],
        client_id: &str,
        client_secret: &str,
        max_lifetime_seconds: u64,
    ) -> Result<Token, Error> {
        if expected.issuer() != self.issuer || client_id.is_empty() || client_secret.is_empty() {
            return Err(Error::InvalidTrust);
        }
        let endpoint = self
            .metadata()
            .await?
            .as_ref()
            .ok_or(Error::Unavailable)?
            .token_endpoint
            .clone();
        let response = self
            .client_auth(self.client.post(endpoint), client_id, client_secret)
            .form(&[
                ("grant_type", "client_credentials"),
                ("scope", &scopes.join(" ")),
            ])
            .send()
            .await
            .map_err(transport)?;
        #[derive(Deserialize)]
        struct Response {
            access_token: String,
            token_type: String,
            #[serde(default)]
            scope: Option<String>,
        }
        let response: Response = self.read(response).await?;
        if !response.token_type.eq_ignore_ascii_case("bearer")
            || response.scope.as_deref().is_some_and(|granted| {
                granted
                    .split_whitespace()
                    .any(|scope| !scopes.contains(&scope))
            })
        {
            return Err(Error::InvalidToken);
        }
        let verified = self
            .verify(&response.access_token, audience, max_lifetime_seconds)
            .await?;
        if &verified.principal != expected {
            return Err(Error::InvalidToken);
        }
        Ok(Token {
            value: response.access_token,
            principal: verified.principal,
            expires_at: verified.expires_at,
        })
    }

    /// Exchange an existing access token for the same principal at one destination.
    ///
    /// # Errors
    /// Rejects issuer failures, non-bearer responses, changed subjects and invalid resulting tokens.
    /// The subject token must already authorize the requested audience and scopes.
    pub async fn exchange(
        &self,
        subject: &Token,
        audience: &str,
        scopes: &[&str],
        client_id: &str,
        client_secret: &str,
        max_lifetime_seconds: u64,
    ) -> Result<Token, Error> {
        let endpoint = self
            .metadata()
            .await?
            .as_ref()
            .ok_or(Error::Unavailable)?
            .token_endpoint
            .clone();
        let response = self
            .client_auth(self.client.post(endpoint), client_id, client_secret)
            .form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                (
                    "subject_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
                (
                    "requested_token_type",
                    "urn:ietf:params:oauth:token-type:jwt",
                ),
                ("subject_token", subject.expose()),
                ("audience", audience),
                ("scope", &scopes.join(" ")),
            ])
            .send()
            .await
            .map_err(transport)?;
        #[derive(Deserialize)]
        struct Response {
            access_token: String,
            token_type: String,
            issued_token_type: String,
            #[serde(default)]
            scope: Option<String>,
        }
        let response: Response = self.read(response).await?;
        if !response.token_type.eq_ignore_ascii_case("bearer")
            || response.issued_token_type != "urn:ietf:params:oauth:token-type:jwt"
        {
            return Err(Error::InvalidToken);
        }
        let verified = self
            .verify(&response.access_token, audience, max_lifetime_seconds)
            .await?;
        if verified.principal != subject.principal
            || verified.expires_at > subject.expires_at
            || response.scope.as_deref().is_some_and(|granted| {
                granted
                    .split_whitespace()
                    .any(|scope| !scopes.contains(&scope))
            })
        {
            return Err(Error::InvalidToken);
        }
        Ok(Token {
            value: response.access_token,
            principal: verified.principal,
            expires_at: verified.expires_at,
        })
    }

    /// Adopt a verified access token for subsequent subject-preserving exchange.
    ///
    /// # Errors
    /// Applies the same verification rules as [`Self::verify`].
    pub async fn token(
        &self,
        token: String,
        audience: &str,
        max_lifetime_seconds: u64,
    ) -> Result<Token, Error> {
        let verified = self.verify(&token, audience, max_lifetime_seconds).await?;
        Ok(Token {
            value: token,
            principal: verified.principal,
            expires_at: verified.expires_at,
        })
    }
}

/// Only a connection that was never made or a reply that did not complete in time,
/// including one that stalls mid-body past the client's timeout, means the identity
/// service could not answer. A reply cut off after it began for any other reason is a
/// failed answer.
fn transport(error: reqwest::Error) -> Error {
    if error.is_connect() || error.is_timeout() {
        Error::Unavailable
    } else {
        Error::Failed
    }
}

#[cfg(test)]
#[path = "oidc_tests.rs"]
mod tests;
