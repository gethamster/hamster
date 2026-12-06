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

/// How long an introspection answer that a token is active stands in for a new one while
/// the identity service gives no answer (no connection, no reply in time, or a 502-504):
/// long enough to ride out a restart of the identity service, short enough that a token
/// revoked just before it keeps working only that long. A negative answer is never
/// stood in for, and the token's own expiry still applies (`verify`).
pub const RIDE_THROUGH: Duration = Duration::from_secs(120);
/// The most introspection answers kept for [`RIDE_THROUGH`]; the oldest go first.
const RIDE_THROUGH_ENTRIES: usize = 4096;

/// Recent introspection answers by token digest: when an active answer's question was
/// asked and for whom (`Some`), or when the token was last refused (`None`), so an
/// active answer to an older question cannot put a refused token back.
type Introspected = std::collections::HashMap<[u8; 32], (Instant, Option<String>)>;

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
    issuer_transport_origin: Option<Arc<Url>>,
    /// The installation CA given at construction, kept to rebuild the client for an
    /// HTTPS transport origin.
    issuer_ca: Option<Arc<[u8]>>,
    client: reqwest::Client,
    metadata: Arc<Mutex<Option<Metadata>>>,
    /// When the identity service last said a token was active, by the token's digest,
    /// with the subject it named ([`RIDE_THROUGH`]).
    introspected: Arc<std::sync::Mutex<Introspected>>,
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
        Ok(Self {
            issuer: issuer.into(),
            issuer_transport_origin: None,
            issuer_ca: ca_pem.map(Arc::from),
            client: client(ca_pem, |builder| builder)?,
            metadata: Arc::new(Mutex::new(None)),
            introspected: Arc::default(),
        })
    }

    /// Route this issuer's requests to an operator-configured private listener. The
    /// public issuer remains the authority for metadata and token verification: every
    /// request carries the public host, and discovery must still name the public issuer.
    ///
    /// The origin is one of:
    /// - plain HTTP on a literal loopback address, such as a proxy in the same pod;
    /// - HTTPS to an in-cluster Service name that ends in `.svc.cluster.local`. TLS
    ///   verifies it against `origin_ca_pem`, or else against the issuer CA given to
    ///   [`Self::new`], and the requests use HTTP/1.1 only, so the `Host` header names
    ///   the public issuer.
    ///
    /// # Errors
    /// Rejects any other origin, an origin with a path, query, fragment, credentials or
    /// port 0, a CA given with a loopback origin, and a malformed CA.
    pub fn with_transport_origin(
        self,
        origin: &str,
        origin_ca_pem: Option<&[u8]>,
    ) -> Result<Self, Error> {
        self.with_resolved_transport_origin(origin, origin_ca_pem, None)
    }

    /// As [`Self::with_transport_origin`]; tests pin the origin's name to a local address.
    pub(crate) fn with_resolved_transport_origin(
        self,
        origin: &str,
        origin_ca_pem: Option<&[u8]>,
        resolve: Option<std::net::SocketAddr>,
    ) -> Result<Self, Error> {
        let origin = Url::parse(origin).map_err(|_| Error::InvalidTrust)?;
        if origin.port() == Some(0)
            || origin.path() != "/"
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err(Error::InvalidTrust);
        }
        let client = match (origin.scheme(), origin.host()) {
            ("http", Some(url::Host::Ipv4(address))) if address.is_loopback() => None,
            ("http", Some(url::Host::Ipv6(address))) if address.is_loopback() => None,
            ("https", Some(url::Host::Domain(host))) if cluster_service(host) => {
                let roots = origin_ca_pem.or(self.issuer_ca.as_deref());
                Some(client(roots, |builder| {
                    let builder = builder.http1_only();
                    match resolve {
                        Some(address) => builder.resolve(host, address),
                        None => builder,
                    }
                })?)
            }
            _ => return Err(Error::InvalidTrust),
        };
        // A CA belongs only with an HTTPS origin, and must hold a certificate: the client
        // would otherwise accept it and fail only at the first handshake.
        if let Some(pem) = origin_ca_pem
            && (client.is_none()
                || reqwest::Certificate::from_pem_bundle(pem).map_or(true, |c| c.is_empty()))
        {
            return Err(Error::InvalidTrust);
        }
        Ok(Self {
            issuer_transport_origin: Some(Arc::new(origin)),
            client: client.unwrap_or(self.client),
            ..self
        })
    }

    /// The private listener that this issuer's requests go to, when one is configured
    /// ([`Self::with_transport_origin`]). Absent, they go to the issuer's own address.
    pub fn transport_origin(&self) -> Option<&str> {
        self.issuer_transport_origin
            .as_deref()
            .map(|origin| origin.as_str())
    }

    fn request(&self, method: reqwest::Method, endpoint: Url) -> reqwest::RequestBuilder {
        let Some(origin) = &self.issuer_transport_origin else {
            return self.client.request(method, endpoint);
        };
        let mut target = Url::clone(origin);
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
    /// While the issuer gives no answer ([`Error::Unavailable`]), an answer that this
    /// token was active for the same subject, received within [`RIDE_THROUGH`], stands
    /// in for a new one, and the use is logged. A negative answer always refuses and is
    /// forgotten.
    ///
    /// # Errors
    /// Rejects revoked tokens, a changed introspected subject, and issuer outages longer
    /// than the ride-through.
    pub async fn verify_active(
        &self,
        token: &str,
        audience: &str,
        max_lifetime_seconds: u64,
        client_id: &str,
        client_secret: &str,
    ) -> Result<VerifiedToken, Error> {
        let verified = self.verify(token, audience, max_lifetime_seconds).await?;
        let mut key = [0u8; 32];
        key.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref());
        let subject = verified.principal.subject().to_owned();
        // Stamped before the question goes out: an answer that settles late is no fresher
        // than its question, and never outruns a refusal given meanwhile.
        let asked = Instant::now();
        match self.introspect(token, client_id, client_secret).await {
            Ok((true, Some(answered))) if answered == subject => {
                self.remember_active(key, subject, asked);
                Ok(verified)
            }
            Ok(_) => {
                self.forget_active(key);
                Err(Error::InvalidToken)
            }
            // A ride-through is not a new answer: the pass keeps its time and is never
            // extended.
            Err(Error::Unavailable) => match self.recently_active(&key, &subject) {
                Some(age) => {
                    tracing::warn!(
                        subject = %subject,
                        answered_seconds_ago = age.as_secs(),
                        "identity service gave no answer; the token's recent active answer stands in"
                    );
                    Ok(verified)
                }
                None => Err(Error::Unavailable),
            },
            // A refusal or a failed answer (a 4xx, a 500) is an answer too: it clears the pass.
            Err(error) => {
                self.forget_active(key);
                Err(error)
            }
        }
    }

    /// The issuer's introspection answer: whether the token is active, and its subject.
    async fn introspect(
        &self,
        token: &str,
        client_id: &str,
        client_secret: &str,
    ) -> Result<(bool, Option<String>), Error> {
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
        .await
        // A connection closed or cut off before a reply is no answer either; an
        // untrusted certificate (`InvalidTrust`) is not.
        .map_err(|error| match error {
            Error::Failed => Error::Unavailable,
            error => error,
        })?;
        #[derive(Deserialize)]
        struct Status {
            active: bool,
            sub: Option<String>,
        }
        // A status is an answer (a 4xx refuses, a 500 fails). A success whose reply is
        // cut off, too large or not the expected JSON says nothing about the token: it
        // counts as no answer, never as a pass.
        if !response.status().is_success() {
            return Err(Error::from_status(response.status()));
        }
        let status: Status = self.read(response).await.map_err(|_| Error::Unavailable)?;
        Ok((status.active, status.sub))
    }

    /// Remembers an active answer to a question asked at `asked`, unless the token was
    /// refused after that question went out or a newer pass is already kept.
    fn remember_active(&self, key: [u8; 32], subject: String, asked: Instant) {
        let mut entries = self.introspected.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, (at, _)| at.elapsed() <= RIDE_THROUGH);
        if entries.get(&key).is_some_and(|(at, _)| *at >= asked) {
            return;
        }
        if entries.len() >= RIDE_THROUGH_ENTRIES
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| *key)
        {
            entries.remove(&oldest);
        }
        entries.insert(key, (asked, Some(subject)));
    }

    /// Forgets a token's pass, and records when, so an older question's late active
    /// answer cannot bring it back.
    fn forget_active(&self, key: [u8; 32]) {
        self.introspected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (Instant::now(), None));
    }

    /// How long ago the question was asked whose answer said this token was active for
    /// `subject`, within [`RIDE_THROUGH`].
    fn recently_active(&self, key: &[u8; 32], subject: &str) -> Option<Duration> {
        let entries = self.introspected.lock().unwrap_or_else(|e| e.into_inner());
        let (at, answered) = entries.get(key)?;
        let age = at.elapsed();
        (age <= RIDE_THROUGH && answered.as_deref() == Some(subject)).then_some(age)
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

/// The HTTP client for identity requests, trusting `ca_pem` beside the built-in roots.
fn client(
    ca_pem: Option<&[u8]>,
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> Result<reqwest::Client, Error> {
    let mut builder = reqwest::Client::builder()
        .user_agent(concat!(
            "hamster-system-identity/",
            env!("CARGO_PKG_VERSION")
        ))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5));
    if let Some(pem) = ca_pem {
        let certificates =
            reqwest::Certificate::from_pem_bundle(pem).map_err(|_| Error::InvalidTrust)?;
        if certificates.is_empty() {
            return Err(Error::InvalidTrust);
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    configure(builder).build().map_err(|_| Error::InvalidTrust)
}

/// A Kubernetes Service name such as `studio-internal.team-a.svc.cluster.local`: at
/// least a service and a namespace label before the cluster suffix, none empty.
fn cluster_service(host: &str) -> bool {
    host.strip_suffix(".svc.cluster.local").is_some_and(|name| {
        name.split('.').count() >= 2 && name.split('.').all(|label| !label.is_empty())
    })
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

#[cfg(test)]
#[path = "cluster_transport_tests.rs"]
mod cluster_transport_tests;
