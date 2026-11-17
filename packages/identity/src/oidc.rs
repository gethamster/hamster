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
/// How long cached issuer metadata stays in use while the issuer gives no answer to a
/// refresh. A signing key the issuer withdrew stays trusted for at most this long, and
/// only while the issuer cannot be asked; a token's own lifetime and, where the caller
/// asks for it, live introspection still apply.
const STALE_LIMIT: Duration = Duration::from_secs(600);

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
    /// When the last refresh of this entry got no answer; the next one waits `CACHE_TTL`.
    unanswered: Option<Instant>,
    keys: JwkSet,
    token_endpoint: Url,
    introspection_endpoint: Url,
}

/// One trusted issuer shared by every deployment's internal service clients.
#[derive(Clone)]
pub struct Authority {
    issuer: String,
    issuer_transport_origin: Option<Url>,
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
            issuer_transport_origin: None,
            client: builder.build().map_err(|_| Error::InvalidTrust)?,
            metadata: Arc::new(Mutex::new(None)),
        })
    }

    /// Route this issuer's requests to its operator-configured local listener.
    /// The public issuer remains the authority for metadata and token verification.
    pub(crate) fn with_transport_origin(self, origin: &str) -> Result<Self, Error> {
        let origin = Url::parse(origin).map_err(|_| Error::InvalidTrust)?;
        let loopback = match origin.host() {
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            _ => false,
        };
        if origin.scheme() != "http"
            || !loopback
            || origin.port() == Some(0)
            || origin.path() != "/"
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err(Error::InvalidTrust);
        }
        Ok(Self {
            issuer_transport_origin: Some(origin),
            ..self
        })
    }

    fn request(&self, method: reqwest::Method, endpoint: Url) -> reqwest::RequestBuilder {
        let Some(origin) = &self.issuer_transport_origin else {
            return self.client.request(method, endpoint);
        };
        let mut target = origin.clone();
        target.set_path(endpoint.path());
        target.set_query(endpoint.query());
        let host = &endpoint[url::Position::BeforeHost..url::Position::AfterPort];
        self.client
            .request(method, target)
            .header(reqwest::header::HOST, host)
            .header("X-Forwarded-Host", host)
            .header("X-Forwarded-Proto", endpoint.scheme())
    }

    async fn read<T: serde::de::DeserializeOwned>(
        &self,
        mut response: reqwest::Response,
    ) -> Result<T, Error> {
        if !response.status().is_success() {
            return Err(Error::from_status(response.status()));
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_RESPONSE as u64)
        {
            return Err(Error::Failed);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Error::from_transport)? {
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE {
                return Err(Error::Failed);
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|error| {
            tracing::warn!(%error, bytes = body.len(), "identity service reply is not the expected JSON");
            Error::Failed
        })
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
        if cached.as_ref().is_some_and(|v| {
            v.loaded.elapsed() < CACHE_TTL
                || v.unanswered
                    .is_some_and(|at| at.elapsed() < CACHE_TTL && v.loaded.elapsed() < STALE_LIMIT)
        }) {
            return Ok(cached);
        }
        match self.load().await {
            Ok(loaded) => *cached = Some(loaded),
            // The issuer decided nothing, so what it last published still stands. Only
            // an issuer that gave no answer keeps it: a refusal or a changed trust does not.
            Err(error @ (Error::Unavailable | Error::Failed)) => {
                match cached.as_mut().filter(|v| v.loaded.elapsed() < STALE_LIMIT) {
                    Some(stale) => {
                        tracing::warn!(
                            age_seconds = stale.loaded.elapsed().as_secs(),
                            "identity service gave no answer; using its cached metadata"
                        );
                        stale.unanswered = Some(Instant::now());
                    }
                    None => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
        Ok(cached)
    }

    async fn load(&self) -> Result<Metadata, Error> {
        let response = send(self.request(
            reqwest::Method::GET,
            self.endpoint(&format!(
                "{}/.well-known/openid-configuration",
                self.issuer.trim_end_matches('/')
            ))?,
        ))
        .await?;
        // No credential was sent yet: a 404 here is a missing route, not a refusal.
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(Error::NotServed);
        }
        let discovery: Discovery = self.read(response).await?;
        if discovery.issuer != self.issuer {
            return Err(Error::InvalidTrust);
        }
        let token_endpoint = self.endpoint(&discovery.token_endpoint)?;
        let introspection_endpoint = self.endpoint(&discovery.introspection_endpoint)?;
        let keys = self
            .read(
                send(self.request(reqwest::Method::GET, self.endpoint(&discovery.jwks_uri)?))
                    .await?,
            )
            .await?;
        Ok(Metadata {
            loaded: Instant::now(),
            unanswered: None,
            keys,
            token_endpoint,
            introspection_endpoint,
        })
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
        let response = send(
            self.client_auth(
                self.request(reqwest::Method::POST, endpoint),
                client_id,
                client_secret,
            )
            .form(&[("token", token), ("token_type_hint", "access_token")]),
        )
        .await?;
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
        let response = send(
            self.client_auth(
                self.request(reqwest::Method::POST, endpoint),
                client_id,
                client_secret,
            )
            .form(&[
                ("grant_type", "client_credentials"),
                ("scope", &scopes.join(" ")),
            ]),
        )
        .await?;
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
        let response = send(
            self.client_auth(
                self.request(reqwest::Method::POST, endpoint),
                client_id,
                client_secret,
            )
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
            ]),
        )
        .await?;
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

/// Sends an identity request, and sends it once more when the connection was reset
/// before any reply. A pooled connection that the route to the issuer dropped while idle
/// (seen in production on the hosted public route) resets the next request sent on it;
/// the retry takes a fresh connection. Every identity request is safe to repeat:
/// discovery, keys and introspection read, and a token grant only issues another token.
async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response, Error> {
    let retry = request.try_clone();
    match (request.send().await, retry) {
        (Err(error), Some(retry)) if reset_before_reply(&error) => {
            tracing::info!(error = %error.without_url(), "identity connection was reset; sending once more");
            retry.send().await.map_err(Error::from_transport)
        }
        (result, _) => result.map_err(Error::from_transport),
    }
}

/// Whether the connection was reset or closed under a request that got no reply yet.
fn reset_before_reply(error: &reqwest::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
    if !error.is_request() {
        return false;
    }
    let mut cause = std::error::Error::source(error);
    while let Some(current) = cause {
        if current
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| matches!(io.kind(), ConnectionReset | BrokenPipe | ConnectionAborted))
        {
            return true;
        }
        cause = current.source();
    }
    false
}

#[cfg(test)]
#[path = "oidc_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "loopback_tests.rs"]
mod loopback_tests;
