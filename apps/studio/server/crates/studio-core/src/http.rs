use axum::{
    extract::{ConnectInfo, Request},
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

/// The header Studio's own nginx sends its secret in.
pub const PROXY_SECRET_HEADER: &str = "x-studio-proxy-secret";

/// Studio's own nginx (`proxy_child`), on every request when Studio started it. That nginx
/// sets `X-Real-IP` to the client address it worked out and [`PROXY_SECRET_HEADER`] to
/// this run's secret, replacing whatever a client sent. Another process that reaches
/// Studio over loopback does not know the secret.
#[derive(Clone)]
pub struct OwnProxy {
    secret: Arc<str>,
}

impl OwnProxy {
    pub fn new(secret: String) -> Self {
        assert!(!secret.is_empty(), "the proxy secret is never empty");
        Self {
            secret: secret.into(),
        }
    }

    /// Whether Studio's own nginx sent `request`.
    fn sent(&self, request: &Request) -> bool {
        request
            .headers()
            .get(PROXY_SECRET_HEADER)
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(self.secret.as_bytes())))
    }
}

/// The secret stays out of logs.
impl std::fmt::Debug for OwnProxy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("OwnProxy")
    }
}

/// The address Studio's request limits count a request against, or `None` for a request
/// that did not come over a socket. It is `X-Real-IP` only when the peer is loopback and
/// the request carries the secret of the nginx Studio started ([`OwnProxy`]): another
/// process or proxy on loopback may pass a client's header through. Otherwise, and when
/// the header is not one address, it is the peer. An IPv6 address counts as its /64,
/// which one household or device commonly holds whole.
pub fn client_address(request: &Request) -> Option<IpAddr> {
    let ConnectInfo(peer) = request.extensions().get::<ConnectInfo<SocketAddr>>()?;
    let peer = peer.ip().to_canonical();
    let own_proxy = peer.is_loopback()
        && request
            .extensions()
            .get::<OwnProxy>()
            .is_some_and(|own_proxy| own_proxy.sent(request));
    let forwarded = own_proxy
        .then(|| request.headers().get("x-real-ip"))
        .flatten()
        .and_then(|value| value.to_str().ok()?.parse::<IpAddr>().ok());
    let address = forwarded.map_or(peer, |address| address.to_canonical());
    Some(match address {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & IPV6_NETWORK)),
        IpAddr::V4(_) => address,
    })
}

/// The /64 network part of an IPv6 address.
const IPV6_NETWORK: u128 = u128::MAX << 64;

const WINDOW_DURATION: Duration = Duration::from_secs(60);
const MAX_TRACKED_CLIENTS: usize = 4096;
const MAX_REQUESTS_PER_WINDOW: u32 = 3000;

struct Window {
    started: Instant,
    count: u32,
}

struct RateLimitTable {
    windows: HashMap<IpAddr, Window>,
    last_sweep: Instant,
    #[cfg(test)]
    sweeps: usize,
}

impl RateLimitTable {
    fn new(now: Instant) -> Self {
        Self {
            windows: HashMap::new(),
            last_sweep: now,
            #[cfg(test)]
            sweeps: 0,
        }
    }

    fn admit(&mut self, client: IpAddr, now: Instant) -> bool {
        let elapsed_since_sweep = now.saturating_duration_since(self.last_sweep);
        let periodic_sweep = elapsed_since_sweep >= WINDOW_DURATION;
        // ponytail: a full table still sweeps per new client, exactly as before, so an
        // expired entry never refuses a new address.
        let capacity_sweep =
            self.windows.len() >= MAX_TRACKED_CLIENTS && !self.windows.contains_key(&client);
        if periodic_sweep || capacity_sweep {
            self.windows.retain(|_, window| {
                now.saturating_duration_since(window.started) < WINDOW_DURATION
            });
            self.last_sweep = now;
            #[cfg(test)]
            {
                self.sweeps += 1;
            }
        }
        if self.windows.len() >= MAX_TRACKED_CLIENTS && !self.windows.contains_key(&client) {
            return false;
        }
        let window = self.windows.entry(client).or_insert(Window {
            started: now,
            count: 0,
        });
        if now.saturating_duration_since(window.started) >= WINDOW_DURATION {
            window.started = now;
            window.count = 0;
        }
        window.count += 1;
        window.count <= MAX_REQUESTS_PER_WINDOW
    }
}

static WINDOWS: OnceLock<Mutex<RateLimitTable>> = OnceLock::new();

/// Whether a request counts against its address's request limit. Service routes under
/// `/internal/` do not: each carries a service credential or, for an edge authorization
/// subrequest, the credential of the request it authorizes. A host proxy sends all of them
/// from loopback, so counting them would put every client of the installation, and Studio's
/// own Git calls, in one window: past it the edge answered 503 for every Git request.
fn counted(path: &str) -> bool {
    !path.starts_with("/internal/")
}

/// Baseline Content-Security-Policy for the Studio SPA shell: blocks framing, external images,
/// plugins, and `<base>` injection while allowing same-origin scripts/API/WebSockets, inline
/// styles, local `data:`/`blob:` previews, and isolated prototype preview frames.
pub const SPA_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; connect-src 'self' ws: wss:; frame-src 'self' https: http:; frame-ancestors 'none'; object-src 'none'; base-uri 'none'";

/// Adds clickjacking and CSP headers to Studio SPA responses without overwriting stricter
/// route-specific headers (such as `/agent-consent` or `/git-device`, which [`boundary`] sets).
pub async fn spa_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .entry(header::X_FRAME_OPTIONS)
        .or_insert_with(|| header::HeaderValue::from_static("DENY"));
    response
        .headers_mut()
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert_with(|| header::HeaderValue::from_static(SPA_CONTENT_SECURITY_POLICY));
    response
}

pub async fn boundary(request: Request, next: Next) -> Response {
    // The agent consent page and the Git device approval page grant access: no framing,
    // no referrer, no caching, scripts from this origin only.
    let consent = matches!(
        request.uri().path(),
        "/agent-consent" | "/git-device" | "/build-runner"
    );
    let api =
        request.uri().path().starts_with("/api/") || request.uri().path().starts_with("/internal/");
    if let Some(client) = client_address(&request).filter(|_| counted(request.uri().path())) {
        let now = Instant::now();
        let admitted = match WINDOWS
            .get_or_init(|| Mutex::new(RateLimitTable::new(now)))
            .lock()
        {
            Ok(mut table) => table.admit(client, now),
            Err(_) => false,
        };
        if !admitted {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [
                    (header::RETRY_AFTER, "60"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                axum::Json(serde_json::json!({"error":"Too many requests. Try again shortly."})),
            )
                .into_response();
        }
    }
    let mut response = next.run(request).await;
    if consent {
        for (name, value) in [
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'",
            ),
        ] {
            response
                .headers_mut()
                .insert(name, header::HeaderValue::from_static(value));
        }
    }
    if api {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    response
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
