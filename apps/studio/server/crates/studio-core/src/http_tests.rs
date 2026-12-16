use super::*;
use axum::{body::Body, http::HeaderValue};

const SECRET: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

/// A request from `peer`. With `own_proxy`, Studio started its nginx and the request
/// carries that nginx's secret.
fn request(peer: &str, real_ip: Option<&str>, own_proxy: bool) -> Request {
    let mut builder = Request::builder()
        .uri("/auth/session")
        .header("x-forwarded-for", "198.18.0.9, 104.22.0.1");
    if let Some(value) = real_ip {
        builder = builder.header("x-real-ip", value);
    }
    let mut request = builder.body(Body::empty()).unwrap();
    let peer: SocketAddr = peer.parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    if own_proxy {
        request
            .extensions_mut()
            .insert(OwnProxy::new(SECRET.into()));
        request
            .headers_mut()
            .insert(PROXY_SECRET_HEADER, HeaderValue::from_static(SECRET));
    }
    request
}

fn address(value: &str) -> Option<IpAddr> {
    Some(value.parse().unwrap())
}

#[test]
fn only_studios_own_proxy_on_loopback_names_the_client() {
    let client = Some("203.0.113.7");
    for loopback in ["127.0.0.1:40000", "[::1]:40000", "[::ffff:127.0.0.1]:40000"] {
        assert_eq!(
            client_address(&request(loopback, client, true)),
            address("203.0.113.7"),
            "{loopback}"
        );
    }
    assert_eq!(
        client_address(&request("127.0.0.1:40000", client, false)),
        address("127.0.0.1"),
        "a proxy Studio did not start may pass a client's header through"
    );
    assert_eq!(
        client_address(&request("10.64.3.41:40000", client, true)),
        address("10.64.3.41"),
        "a peer that is not loopback did not come through Studio's proxy"
    );
}

#[test]
fn a_loopback_request_without_the_proxys_secret_counts_the_peer() {
    let client = Some("203.0.113.7");
    let mut missing = request("127.0.0.1:40000", client, true);
    missing.headers_mut().remove(PROXY_SECRET_HEADER);
    assert_eq!(
        client_address(&missing),
        address("127.0.0.1"),
        "another process on loopback sends no secret"
    );
    let wrong_secrets = [
        "",
        "guess",
        &SECRET[..SECRET.len() - 1],
        &format!("{SECRET}0"),
        &SECRET.to_uppercase(),
    ];
    for wrong in wrong_secrets {
        let mut forged = request("127.0.0.1:40000", client, true);
        forged
            .headers_mut()
            .insert(PROXY_SECRET_HEADER, HeaderValue::from_str(wrong).unwrap());
        assert_eq!(client_address(&forged), address("127.0.0.1"), "{wrong:?}");
    }
}

#[test]
fn the_secret_stays_out_of_debug_output() {
    let own_proxy = OwnProxy::new(SECRET.into());
    assert_eq!(format!("{own_proxy:?}"), "OwnProxy");
}

#[test]
fn a_missing_or_unreadable_header_counts_the_peer() {
    for value in [
        None,
        Some(""),
        Some("garbage"),
        Some("203.0.113.7, 203.0.113.8"),
        Some("203.0.113.7:443"),
        Some(" 203.0.113.7"),
        Some("[2001:db8::1]"),
        Some("2001:db8::/64"),
    ] {
        assert_eq!(
            client_address(&request("127.0.0.1:40000", value, true)),
            address("127.0.0.1"),
            "{value:?}"
        );
    }
}

#[test]
fn ipv6_counts_as_its_64_bit_network() {
    for (real_ip, key) in [
        ("2001:db8:1:2:aaaa:bbbb:cccc:dddd", "2001:db8:1:2::"),
        ("2001:db8:1:2::1", "2001:db8:1:2::"),
        ("2001:db8:1:3::1", "2001:db8:1:3::"),
        ("::ffff:203.0.113.7", "203.0.113.7"),
    ] {
        assert_eq!(
            client_address(&request("127.0.0.1:40000", Some(real_ip), true)),
            address(key),
            "{real_ip}"
        );
    }
    assert_eq!(
        client_address(&request("[2001:db8:9:9:1:2:3:4]:40000", None, false)),
        address("2001:db8:9:9::"),
        "a peer is counted the same way"
    );
}

#[test]
fn a_request_without_a_socket_has_no_address() {
    let request = Request::builder().body(Body::empty()).unwrap();
    assert_eq!(client_address(&request), None);
}

#[test]
fn service_routes_do_not_share_an_address_window() {
    // A host proxy sends edge authorization subrequests and service calls from loopback.
    assert!(!super::counted("/internal/git/authorize"));
    assert!(!super::counted("/internal/managed-releases/t/p/execution"));
    assert!(super::counted("/api/v1/threads"));
    assert!(super::counted("/git/owner/repo.git/info/refs"));
    assert!(super::counted("/internalish"));
}

#[tokio::test]
async fn spa_headers_sets_clickjacking_and_csp_while_boundary_keeps_stricter_consent_policy() {
    use axum::{Router, routing::get};
    use tower::ServiceExt;

    let app = Router::new()
        .route("/", get(|| async { "<!doctype html>app" }))
        .route("/login", get(|| async { "<!doctype html>login" }))
        .route("/agent-consent", get(|| async { "<!doctype html>consent" }))
        .layer(axum::middleware::from_fn(spa_headers))
        .route(
            "/api/v1/media/1",
            get(|| async {
                (
                    [(
                        header::CONTENT_SECURITY_POLICY,
                        "sandbox allow-scripts; frame-ancestors 'self'",
                    )],
                    "html-shell",
                )
            }),
        )
        .layer(axum::middleware::from_fn(boundary));

    for path in ["/", "/login"] {
        let response = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::X_FRAME_OPTIONS],
            "DENY",
            "{path}"
        );
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            SPA_CONTENT_SECURITY_POLICY,
            "{path}"
        );
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff",
            "{path}"
        );
    }

    let consent = app
        .clone()
        .oneshot(Request::get("/agent-consent").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(consent.headers()[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(consent.headers()[header::REFERRER_POLICY], "no-referrer");
    assert_eq!(consent.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        consent.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .starts_with("default-src 'none';"),
        "consent route must keep stricter policy"
    );

    let media = app
        .oneshot(Request::get("/api/v1/media/1").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(
        media.headers().get(header::X_FRAME_OPTIONS).is_none(),
        "HTML media route must remain frameable by HtmlFrame"
    );
    assert_eq!(
        media.headers()[header::CONTENT_SECURITY_POLICY],
        "sandbox allow-scripts; frame-ancestors 'self'"
    );
}

#[test]
fn rate_limit_table_sweeps_at_most_once_per_window_and_resets_per_client() {
    let start = Instant::now();
    let mut table = RateLimitTable::new(start);
    let client: IpAddr = "203.0.113.10".parse().unwrap();

    for i in 0..MAX_REQUESTS_PER_WINDOW {
        let t = start + Duration::from_millis(i as u64);
        assert!(table.admit(client, t), "request {i} should be admitted");
    }
    assert_eq!(table.sweeps, 0, "no full sweep during the first 60s window");
    assert!(
        !table.admit(client, start + Duration::from_secs(59)),
        "3001st request within 60s must be rejected"
    );

    // After 60s, the periodic sweep fires once and the client's window resets.
    let next_window = start + WINDOW_DURATION;
    assert!(table.admit(client, next_window));
    assert_eq!(table.sweeps, 1);

    // Subsequent requests in the new window do not trigger another sweep.
    for i in 1..20 {
        assert!(table.admit(client, next_window + Duration::from_secs(i)));
    }
    assert_eq!(table.sweeps, 1);
}

#[test]
fn rate_limit_table_enforces_client_cap_and_evicts_expired_on_capacity() {
    let start = Instant::now();
    let mut table = RateLimitTable::new(start);

    for i in 0..MAX_TRACKED_CLIENTS {
        let ip = IpAddr::V4(std::net::Ipv4Addr::new(
            10,
            0,
            ((i >> 8) & 0xff) as u8,
            (i & 0xff) as u8,
        ));
        assert!(table.admit(ip, start));
    }
    let overflow: IpAddr = "198.51.100.1".parse().unwrap();
    // All 4096 entries are active: a new address sweeps, as before, and is refused.
    assert!(!table.admit(overflow, start + Duration::from_secs(10)));
    assert_eq!(table.sweeps, 1);
    // A tracked address in a full table never sweeps.
    let tracked = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1));
    assert!(table.admit(tracked, start + Duration::from_secs(11)));
    assert_eq!(table.sweeps, 1);

    // Once the 60s window elapses, expired clients are evicted and the new IP is admitted.
    assert!(table.admit(overflow, start + WINDOW_DURATION));
    assert_eq!(table.windows.len(), 1);
}
