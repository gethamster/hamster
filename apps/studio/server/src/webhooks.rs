//! Signed webhook delivery to endpoints outside Studio, following Standard Webhooks
//! (`webhook-id`, `webhook-timestamp`, `webhook-signature`), with the SSRF guards MCP Events
//! requires: HTTPS only, every resolved address public, the vetted address pinned for the
//! connection, redirects refused. One request carries one event of at most 256 KiB; a
//! retryable failure is retried with the same message ID, while permanent client errors
//! (4xx other than `408` and `429`), unfollowed redirects, and non-public addresses are not
//! retried; `410` means the receiver is gone and `413` that it refuses this event. MCP Events
//! subscriptions use it today; other Studio-configured
//! webhooks reuse it, and a Claude routine gets the event as its `text`. `cargo dev`
//! explicitly allows loopback callbacks on a loopback-bound server with a local origin;
//! signatures and delivery checks remain.
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::borrow::Cow;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub const MAX_BODY: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Waits before each retry after the first attempt: up to three retries.
const RETRY_WAITS: &[Duration] = &[
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
];
/// A receiver's answer is only read for the verification challenge; bound what is buffered.
const MAX_RESPONSE: usize = 64 * 1024;

/// A receiver's signing secret: `whsec_` + base64 of 24–64 bytes.
#[derive(Clone)]
pub struct Secret {
    key: Vec<u8>,
    /// The secret this one replaced, still signed with while a rotation settles.
    previous: Option<Vec<u8>>,
}

impl Secret {
    pub fn parse(value: &str) -> Result<Self> {
        let key = value
            .strip_prefix("whsec_")
            .context("secret must start with whsec_")?;
        let bytes = STANDARD.decode(key).context("secret is not base64")?;
        if !(24..=64).contains(&bytes.len()) {
            bail!("secret must decode to 24-64 bytes");
        }
        Ok(Self {
            key: bytes,
            previous: None,
        })
    }

    /// Also sign with `previous`, the secret this one replaced.
    pub fn rotated_from(mut self, previous: Secret) -> Self {
        self.previous = Some(previous.key);
        self
    }

    /// The `webhook-signature` value: `v1,` + base64 HMAC-SHA256 over `{id}.{timestamp}.{body}`,
    /// then the previous secret's signature after a space while one is kept.
    pub fn sign(&self, id: &str, timestamp: i64, body: &[u8]) -> String {
        let mut header = signature(&self.key, id, timestamp, body);
        if let Some(previous) = &self.previous {
            header.push(' ');
            header.push_str(&signature(previous, id, timestamp, body));
        }
        header
    }
}

fn signature(key: &[u8], id: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(format!("{id}.{timestamp}.").as_bytes());
    mac.update(body);
    format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// One signed request's answer.
#[derive(Debug)]
pub enum Outcome {
    /// 2xx, with the (bounded) response body.
    Delivered(Vec<u8>),
    /// The receiver is gone (410) or refuses this event's size (413): never retried.
    Rejected(u16),
}

/// Why a signed request failed, in categories safe to report to the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The URL's host is, or resolves to, a loopback or private network address this
    /// installation does not send to.
    Address,
    /// Studio would not send it: the URL or the body broke another rule, or the host does not
    /// resolve.
    Refused,
    /// No connection, or it closed before an answer.
    Connect,
    Timeout,
    /// The TLS handshake failed, for example on an untrusted certificate.
    Tls,
    /// A status other than 2xx, 410 or 413.
    Status(u16),
    /// A 2xx answer whose body could not be read within the bound.
    Response,
}

impl Failure {
    /// A fixed sentence for whoever set up the webhook: the category, never the receiver's
    /// status line or Studio's connection detail.
    pub fn describe(self) -> &'static str {
        match self {
            Failure::Timeout => "The webhook did not answer in time.",
            Failure::Address => NotPublic::MESSAGE,
            Failure::Refused | Failure::Connect => concat!(
                studio_core::product_name!(),
                " could not connect to the webhook."
            ),
            Failure::Tls => "The TLS handshake with the webhook failed.",
            Failure::Status(400..=499) => "The webhook answered with a client error status.",
            Failure::Status(500..=599) => "The webhook answered with a server error status.",
            Failure::Status(_) => "The webhook did not answer with a success status.",
            Failure::Response => "The webhook's answer could not be read.",
        }
    }

    /// Whether retrying with the same payload and endpoint could reasonably succeed.
    /// Non-public addresses, unfollowed redirects, and permanent 4xx statuses are not retried.
    pub fn is_retryable(self) -> bool {
        match self {
            Failure::Address => false,
            Failure::Status(code) => matches!(code, 408 | 429 | 500..=599),
            Failure::Connect
            | Failure::Timeout
            | Failure::Tls
            | Failure::Response
            | Failure::Refused => true,
        }
    }
}

/// A failed request: its category, and the detail that is only for Studio's logs.
#[derive(Debug)]
pub struct PostError {
    pub failure: Failure,
    detail: anyhow::Error,
}

impl PostError {
    fn new(failure: Failure, detail: impl Into<anyhow::Error>) -> Self {
        Self {
            failure,
            detail: detail.into(),
        }
    }

    /// Timeouts and TLS failures by their typed causes; any other transport error is a failed
    /// connection.
    fn transport(error: reqwest::Error) -> Self {
        let failure = caused(std::error::Error::source(&error)).unwrap_or(if error.is_timeout() {
            Failure::Timeout
        } else {
            Failure::Connect
        });
        Self::new(failure, error)
    }
}

/// What a transport error's causes show: a TLS failure anywhere wins over a timeout.
fn caused(mut cause: Option<&(dyn std::error::Error + 'static)>) -> Option<Failure> {
    let mut found = None;
    while let Some(current) = cause {
        if current.is::<rustls::Error>() {
            return Some(Failure::Tls);
        }
        // An I/O error hides its inner error from `source`, and hyper-rustls wraps a
        // handshake error in more than one: step into the inner error instead.
        let io = current.downcast_ref::<std::io::Error>();
        if io.is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut) {
            found = Some(Failure::Timeout);
        }
        cause = match io.and_then(std::io::Error::get_ref) {
            Some(inner) => Some(inner as &(dyn std::error::Error + 'static)),
            None => current.source(),
        };
    }
    found
}

impl std::fmt::Display for PostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.detail.fmt(f)
    }
}

impl std::error::Error for PostError {}

/// What a delivery with retries came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    /// 410: drop whatever routes events to this receiver.
    Gone,
    /// 413: drop this event only.
    TooLarge,
    /// Every attempt failed or the request could not be sent safely; the last attempt's category.
    Failed(Failure),
}

/// A callback address that is loopback or private where only public ones are allowed.
#[derive(Debug)]
struct NotPublic;

impl NotPublic {
    const MESSAGE: &str = concat!(
        "The webhook address is a loopback or private network address, which ",
        studio_core::product_name!(),
        " does not send to. Use a public HTTPS address."
    );
}

impl std::fmt::Display for NotPublic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Callers prefix it with the field ("Webhook URL: ...").
        f.write_str("use a public HTTPS address, not a loopback or private network address")
    }
}

impl std::error::Error for NotPublic {}

/// `Address` for a loopback or private address, else `Refused`.
fn refused(error: anyhow::Error) -> PostError {
    let failure = if error.downcast_ref::<NotPublic>().is_some() {
        Failure::Address
    } else {
        Failure::Refused
    };
    PostError::new(failure, error)
}

/// Which callback addresses may be contacted. Default installations use public HTTPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddressPolicy {
    Public,
    /// Explicit local-development server: public HTTPS plus loopback callbacks.
    Development,
    /// Plain HTTP must resolve entirely to loopback, even in development.
    Loopback,
}

#[derive(Debug, Clone)]
pub struct Sender {
    policy: AddressPolicy,
    retry_waits: &'static [Duration],
}

impl Default for Sender {
    fn default() -> Self {
        Self {
            policy: AddressPolicy::Public,
            retry_waits: RETRY_WAITS,
        }
    }
}

/// `localhost` and its subdomains, which resolvers answer with loopback.
fn localhost(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost")
}

fn loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

impl Sender {
    /// cargo dev opts in explicitly, and only a loopback-bound, local-origin server
    /// can honor the opt-in. Ordinary installations keep public HTTPS callbacks.
    pub fn for_config(config: &crate::config::Config) -> Self {
        Self::development(
            studio_core::env::var("STUDIO_DEV_WEBHOOKS").as_deref() == Ok("loopback"),
            config.bind,
            config.origin(),
        )
    }

    fn development(enabled: bool, bind: SocketAddr, origin: &str) -> Self {
        let local = enabled
            && bind.ip().is_loopback()
            && url::Url::parse(origin).is_ok_and(|url| loopback_host(&url));
        Self {
            policy: if local {
                AddressPolicy::Development
            } else {
                AddressPolicy::Public
            },
            retry_waits: RETRY_WAITS,
        }
    }
    /// The same sender with these waits before each retry instead: `&[]` tries once. A caller
    /// that waits on the outcome bounds its wait this way, never by cancelling a POST mid-flight.
    pub fn with_retry_waits(self, retry_waits: &'static [Duration]) -> Self {
        Self {
            retry_waits,
            ..self
        }
    }

    /// Tests only: deliver to a loopback HTTP listener without waiting between retries.
    #[cfg(test)]
    pub fn loopback() -> Self {
        Self {
            policy: AddressPolicy::Loopback,
            retry_waits: &[Duration::ZERO; 3],
        }
    }

    /// The URL must be usable before any address is resolved: HTTPS, a host, no credentials.
    pub fn check_url(&self, url: &str) -> Result<url::Url> {
        let parsed = url::Url::parse(url).context("invalid callback URL")?;
        let scheme_ok = match self.policy {
            AddressPolicy::Public => parsed.scheme() == "https",
            AddressPolicy::Development => {
                parsed.scheme() == "https" || (parsed.scheme() == "http" && loopback_host(&parsed))
            }
            AddressPolicy::Loopback => parsed.scheme() == "http",
        };
        if !scheme_ok {
            bail!("callback must be https");
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            bail!("callback URL must not carry credentials");
        }
        if parsed.host_str().is_none_or(str::is_empty) {
            bail!("callback has no host");
        }
        Ok(parsed)
    }

    /// `check_url`, and a literal loopback or private address (or `localhost`) is refused too,
    /// in words for the person saving a webhook, before anything is sent. A name is vetted
    /// again on every resolution. MCP Events subscriptions keep `check_url`: their spec reports
    /// such an address as a failed challenge.
    pub fn check_destination(&self, url: &str) -> Result<url::Url> {
        let parsed = self.check_url(url)?;
        let literal = match parsed.host() {
            Some(url::Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
            Some(url::Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
            Some(url::Host::Domain(host)) if localhost(host) => Some(IpAddr::from([127, 0, 0, 1])),
            _ => None,
        };
        if let Some(ip) = literal
            && !self.allowed(ip)
        {
            return Err(NotPublic.into());
        }
        Ok(parsed)
    }

    /// One signed POST. `headers`, and any the receiver's API requires, are added beside the
    /// Standard Webhooks headers.
    pub async fn post(
        &self,
        url: &str,
        id: &str,
        secret: &Secret,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Outcome, PostError> {
        self.post_if(url, id, secret, headers, body, false, &|| async {
            Ok(true)
        })
        .await
        .map(|outcome| outcome.expect("unconditional POST"))
    }

    async fn post_if<F, Fut>(
        &self,
        url: &str,
        id: &str,
        secret: &Secret,
        headers: &[(&str, &str)],
        body: &[u8],
        raw: bool,
        current: &F,
    ) -> Result<Option<Outcome>, PostError>
    where
        F: Fn() -> Fut + Sync,
        Fut: Future<Output = crate::error::AppResult<bool>> + Send,
    {
        let observation = headers
            .iter()
            .any(|(name, _)| *name == crate::system_mcp::events::SUBSCRIPTION_HEADER)
            .then(|| crate::system_mcp::telemetry::Trace::new("outbound", "events/delivery"));
        let result = async {
            if body.len() > MAX_BODY {
                return Err(PostError::new(
                    Failure::Refused,
                    anyhow!("event body exceeds 256 KiB"),
                ));
            }
            let url = self.check_url(url).map_err(refused)?;
            let body = if raw {
                Cow::Borrowed(body)
            } else {
                receiver_body(&url, body)
                    .map_err(|error| PostError::new(Failure::Refused, error))?
            };
            let client = self.pinned(&url).await.map_err(refused)?;
            let timestamp = chrono::Utc::now().timestamp();
            let required = if raw { &[][..] } else { receiver_headers(&url) };
            let mut request = client
                .post(url)
                .header("content-type", "application/json")
                .header("webhook-id", id)
                .header("webhook-timestamp", timestamp.to_string())
                .header("webhook-signature", secret.sign(id, timestamp, &body));
            for (name, value) in headers.iter().chain(required) {
                request = request.header(*name, *value);
            }
            if !current()
                .await
                .map_err(|error| PostError::new(Failure::Refused, error))?
            {
                return Ok(None);
            }
            let mut response = request
                .body(body.into_owned())
                .send()
                .await
                .map_err(PostError::transport)?;
            let status = response.status().as_u16();
            match status {
                410 | 413 => Ok(Some(Outcome::Rejected(status))),
                200..=299 => {
                    let mut read = Vec::new();
                    while let Some(chunk) = response.chunk().await.map_err(|error| {
                        let failure = if error.is_timeout() {
                            Failure::Timeout
                        } else {
                            Failure::Response
                        };
                        PostError::new(failure, error)
                    })? {
                        if read.len() + chunk.len() > MAX_RESPONSE {
                            return Err(PostError::new(
                                Failure::Response,
                                anyhow!("callback response is too large"),
                            ));
                        }
                        read.extend_from_slice(&chunk);
                    }
                    Ok(Some(Outcome::Delivered(read)))
                }
                _ => Err(PostError::new(
                    Failure::Status(status),
                    anyhow!("callback answered {status}"),
                )),
            }
        }
        .await;
        if let Some(trace) = observation {
            match &result {
                Ok(Some(Outcome::Delivered(_)) | None) => {}
                Ok(Some(Outcome::Rejected(status))) => trace.failure(
                    "rejected",
                    "http",
                    &status.to_string(),
                    "MCP event receiver rejected delivery",
                ),
                Err(error) => {
                    let code = match error.failure {
                        Failure::Timeout => "timeout",
                        Failure::Tls => "tls",
                        Failure::Connect => "connect",
                        Failure::Address => "address",
                        Failure::Refused => "refused",
                        Failure::Response => "response",
                        Failure::Status(_) => "http_status",
                    };
                    trace.failure(
                        "provider_error",
                        "transport",
                        code,
                        error.failure.describe(),
                    );
                }
            }
            trace.finish(true);
        }
        result
    }

    /// A client that connects only to a vetted address of the URL's host.
    async fn pinned(&self, url: &url::Url) -> Result<reqwest::Client> {
        let loopback = Self {
            policy: AddressPolicy::Loopback,
            retry_waits: self.retry_waits,
        };
        let addresses = if self.policy == AddressPolicy::Development && url.scheme() == "http" {
            &loopback
        } else {
            self
        };
        let port = url
            .port_or_known_default()
            .context("callback has no port")?;
        let mut client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT);
        match url.host().context("callback has no host")? {
            url::Host::Domain(host) => {
                let address = addresses.vetted_address(host, port).await?;
                // Connect to the vetted address only; TLS still verifies the host name.
                client = client.resolve(host, address);
            }
            url::Host::Ipv4(ip) => addresses.vet(&ip.to_string(), &[IpAddr::V4(ip)])?,
            url::Host::Ipv6(ip) => addresses.vet(&ip.to_string(), &[IpAddr::V6(ip)])?,
        }
        Ok(client.build()?)
    }

    /// Up to three retries with the same message ID for retryable failures; 410, 413, permanent
    /// client errors (4xx other than 408/429), unfollowed redirects, and non-public addresses end
    /// delivery at once.
    pub async fn deliver(
        &self,
        url: &str,
        id: &str,
        secret: &Secret,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Delivery {
        self.deliver_if(url, id, secret, headers, body, &|| async { Ok(true) })
            .await
            .expect("unconditional delivery")
    }

    /// Recheck currency before every POST, including retries; stale messages are dropped.
    pub(crate) async fn deliver_if<F, Fut>(
        &self,
        url: &str,
        id: &str,
        secret: &Secret,
        headers: &[(&str, &str)],
        body: &[u8],
        current: &F,
    ) -> Option<Delivery>
    where
        F: Fn() -> Fut + Sync,
        Fut: Future<Output = crate::error::AppResult<bool>> + Send,
    {
        self.deliver_formatted_if(url, id, secret, headers, body, false, current)
            .await
    }

    /// Send the caller's exact JSON bytes to a custom API, retaining address and retry checks.
    pub(crate) async fn raw_deliver_if<F, Fut>(
        &self,
        url: &str,
        id: &str,
        secret: &Secret,
        headers: &[(&str, &str)],
        body: &[u8],
        current: &F,
    ) -> Option<Delivery>
    where
        F: Fn() -> Fut + Sync,
        Fut: Future<Output = crate::error::AppResult<bool>> + Send,
    {
        self.deliver_formatted_if(url, id, secret, headers, body, true, current)
            .await
    }

    async fn deliver_formatted_if<F, Fut>(
        &self,
        url: &str,
        id: &str,
        secret: &Secret,
        headers: &[(&str, &str)],
        body: &[u8],
        raw: bool,
        current: &F,
    ) -> Option<Delivery>
    where
        F: Fn() -> Fut + Sync,
        Fut: Future<Output = crate::error::AppResult<bool>> + Send,
    {
        if body.len() > MAX_BODY {
            tracing::warn!(
                id,
                size = body.len(),
                "webhook event exceeds 256 KiB; dropped"
            );
            return Some(Delivery::TooLarge);
        }
        let waits = std::iter::once(Duration::ZERO).chain(self.retry_waits.iter().copied());
        let mut last = Failure::Connect;
        for (attempt, wait) in waits.enumerate() {
            tokio::time::sleep(wait).await;
            match current().await {
                Ok(true) => {}
                Ok(false) => return None,
                Err(error) => {
                    tracing::warn!(id, attempt, %error, "webhook currency could not be verified; attempt not sent");
                    last = Failure::Refused;
                    continue;
                }
            }
            if let Some(trace) = crate::system_mcp::telemetry::Trace::current() {
                trace.attribute("mcp.retry_count", serde_json::json!(attempt));
            }
            match self
                .post_if(url, id, secret, headers, body, raw, current)
                .await
            {
                Ok(None) => return None,
                Ok(Some(Outcome::Delivered(_))) => return Some(Delivery::Delivered),
                Ok(Some(Outcome::Rejected(410))) => return Some(Delivery::Gone),
                Ok(Some(Outcome::Rejected(_))) => return Some(Delivery::TooLarge),
                Err(error) => {
                    if raw {
                        tracing::warn!(
                            id,
                            attempt,
                            failure = error.failure.describe(),
                            "webhook delivery failed"
                        );
                    } else {
                        tracing::warn!(id, attempt, %error, "webhook delivery failed");
                    }
                    last = error.failure;
                    if !error.failure.is_retryable() {
                        break;
                    }
                }
            }
        }
        Some(Delivery::Failed(last))
    }

    async fn vetted_address(&self, host: &str, port: u16) -> Result<SocketAddr> {
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
        let Some(first) = addresses.first().copied() else {
            bail!("callback host {host} does not resolve");
        };
        let ips: Vec<IpAddr> = addresses.iter().map(SocketAddr::ip).collect();
        self.vet(host, &ips)?;
        Ok(first)
    }

    /// Every address the host resolves to must be allowed, not just the first.
    fn vet(&self, host: &str, ips: &[IpAddr]) -> Result<()> {
        if let Some(bad) = ips.iter().find(|ip| !self.allowed(**ip)) {
            return Err(anyhow::Error::new(NotPublic).context(format!(
                "callback host {host} resolves to non-public address {bad}"
            )));
        }
        Ok(())
    }

    fn allowed(&self, ip: IpAddr) -> bool {
        match self.policy {
            AddressPolicy::Public => is_public(ip),
            AddressPolicy::Development => is_public(ip) || ip.is_loopback(),
            AddressPolicy::Loopback => ip.is_loopback(),
        }
    }
}

/// Whether an address is globally routable: never private, loopback, link-local, shared,
/// reserved, documentation, multicast or an IPv6 form of one of those.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0)
                || (a == 198 && (18..20).contains(&b))
                || a >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let segments = v6.segments();
            let first = segments[0];
            // NAT64 (64:ff9b::/96) can reach any IPv4 address, private ones included.
            let nat64 = first == 0x64 && segments[1] == 0xff9b;
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || nat64
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || (first == 0x2001 && segments[1] == 0x0db8))
        }
    }
}

#[cfg(test)]
mod tests;

/// Headers a known receiver's API requires beyond `Authorization`, which the webhook settings
/// carry. A Claude routine's API trigger (`/v1/claude_code/routines/<id>/fire`) is an Anthropic
/// API endpoint: it refuses a POST without `anthropic-version`. No other receiver gets them.
fn receiver_headers(url: &url::Url) -> &'static [(&'static str, &'static str)] {
    if claude_routine(url) {
        &[("anthropic-version", "2023-06-01")]
    } else {
        &[]
    }
}

/// A Claude routine's API trigger, matched on the exact host and path.
pub(crate) fn claude_routine(url: &url::Url) -> bool {
    let path = url.path();
    url.scheme() == "https"
        && url.host_str() == Some("api.anthropic.com")
        && url.port().is_none()
        && path.starts_with("/v1/claude_code/routines/")
        && path.ends_with("/fire")
}

/// A grok.com automation's webhook trigger (`grok.com/webhook/automation/<id>`). Grok verifies
/// a Standard Webhooks signature made with the trigger's own `whsec_` signing secret.
pub(crate) fn grok_automation(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("grok.com")
        && url.port().is_none()
        && url.path().starts_with("/webhook/automation/")
}

/// The most characters of `text` a Claude routine's API trigger accepts.
const CLAUDE_FIRE_TEXT: usize = 65_536;

/// What a receiver gets for one event. A Claude routine's API trigger reads the run's input
/// only from a `text` string and ignores every other field, so it gets `{"text": <the event
/// JSON>}`, or nothing when that is longer than it accepts. Every other receiver gets the
/// event's bytes unchanged.
fn receiver_body<'a>(url: &url::Url, body: &'a [u8]) -> Result<Cow<'a, [u8]>> {
    if !claude_routine(url) {
        return Ok(Cow::Borrowed(body));
    }
    let text = std::str::from_utf8(body).context("event is not UTF-8")?;
    if text.chars().count() > CLAUDE_FIRE_TEXT {
        bail!("event exceeds the 65,536 characters a Claude routine accepts");
    }
    Ok(Cow::Owned(serde_json::to_vec(
        &serde_json::json!({ "text": text }),
    )?))
}

#[cfg(test)]
mod receiver_header_tests {
    use super::{Cow, grok_automation, receiver_body, receiver_headers};
    use serde_json::{Value, json};

    fn url(address: &str) -> url::Url {
        url::Url::parse(address).unwrap()
    }

    const ROUTINE: &str = "https://api.anthropic.com/v1/claude_code/routines/trig_01abc/fire";

    #[test]
    fn only_claude_routine_triggers_get_anthropic_headers() {
        let routine =
            url::Url::parse("https://api.anthropic.com/v1/claude_code/routines/trig_01abc/fire")
                .unwrap();
        assert_eq!(
            receiver_headers(&routine),
            &[("anthropic-version", "2023-06-01")]
        );
        for other in [
            "https://example.com/v1/claude_code/routines/trig_01abc/fire",
            "https://api.anthropic.com/v1/messages",
            "https://api.anthropic.com.example.com/v1/claude_code/routines/t/fire",
            "https://api.anthropic.com:8443/v1/claude_code/routines/t/fire",
        ] {
            assert!(
                receiver_headers(&url::Url::parse(other).unwrap()).is_empty(),
                "{other}"
            );
        }
    }

    /// Anthropic reads a fired run's input only from `text` and ignores other fields, so a
    /// Claude routine gets the whole event as that text, and no more than it accepts.
    #[test]
    fn a_claude_routine_gets_the_event_as_its_text() {
        let event = r#"{"eventId":"evt_1","name":"message.updated","data":{"body":"say \"hi\"\n"},"cursor":null}"#;
        let sent: Value =
            serde_json::from_slice(&receiver_body(&url(ROUTINE), event.as_bytes()).unwrap())
                .unwrap();
        assert_eq!(sent, json!({ "text": event }));
        let longest = format!(r#""{}""#, "é".repeat(65_534));
        assert!(receiver_body(&url(ROUTINE), longest.as_bytes()).is_ok());
        let longer = format!(r#""{}""#, "é".repeat(65_535));
        assert!(receiver_body(&url(ROUTINE), longer.as_bytes()).is_err());
    }

    /// Every receiver that is not a Claude routine gets the event's bytes unchanged.
    #[test]
    fn other_receivers_get_the_event_byte_for_byte() {
        let event = b"{ \"eventId\" : \"evt_1\",\n\"text\":\"t\" }";
        for other in [
            "https://example.com/hook",
            "https://api2.cursor.sh/automations/webhook/abc",
            "https://grok.com/webhook/automation/abc",
            "https://example.com/v1/claude_code/routines/trig_01abc/fire",
            "https://api.anthropic.com/v1/messages",
            "https://api.anthropic.com.example.com/v1/claude_code/routines/t/fire",
            "https://api.anthropic.com:8443/v1/claude_code/routines/t/fire",
        ] {
            let sent = receiver_body(&url(other), event).unwrap();
            assert!(
                matches!(sent, Cow::Borrowed(sent) if sent == event),
                "{other}"
            );
        }
    }

    #[test]
    fn only_grok_chat_automation_addresses_are_grok_automations() {
        assert!(grok_automation(&url(
            "https://grok.com/webhook/automation/abc123"
        )));
        for other in [
            "https://api2.cursor.sh/automations/webhook/abc",
            "https://grok.com.example.com/webhook/automation/abc",
            "https://grok.com:8443/webhook/automation/abc",
            "https://grok.com/webhook/other/abc",
            "http://grok.com/webhook/automation/abc",
        ] {
            assert!(!grok_automation(&url(other)), "{other}");
        }
    }
}
