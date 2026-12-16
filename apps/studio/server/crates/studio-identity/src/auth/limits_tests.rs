//! Who shares a budget. Behind a proxy every request reaches Studio from loopback. Only
//! where Studio started that proxy (`OwnProxy`) and the request carries that proxy's
//! secret does `X-Real-IP` name the client; any other request is keyed by the peer,
//! whatever headers it carries. The limits are shared by every test in this process, so
//! each test uses its own addresses. Within one minute these tests admit 363 of the 600
//! sign-in requests, 41 of the 60 registrations and 3,005 of the 4,096 keys the request
//! boundary holds; the limiter has no reset for tests.
use super::super::{identity_tests, router};
use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{HeaderValue, Method, Request, StatusCode, header},
    routing::{get, post},
};
use std::net::SocketAddr;
use studio_core::http::{OwnProxy, PROXY_SECRET_HEADER};
use tower::ServiceExt;
use uuid::Uuid;

const SECRET: &str = "4d2c7a0f9e8b1c3d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5";

/// A request from browser `n` as it reaches Studio from `peer`. Even browsers carry exactly
/// the hosted nginx's headers; odd ones also carry a distinct client address in every
/// forwarded-address header a proxy could set.
fn browser(method: Method, path: &str, peer: SocketAddr, n: usize) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "acme.tryhamster.dev")
        .header("x-forwarded-proto", "https")
        .header(header::COOKIE, format!("browser-{n}={}", Uuid::new_v4()));
    if n % 2 == 1 {
        let client = format!("203.0.113.{}", n % 250 + 1);
        request = request
            .header("x-forwarded-for", &client)
            .header("x-real-ip", &client)
            .header("forwarded", format!("for={client}"));
    }
    let mut request = request.body(Body::empty()).unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    request
}

/// A request as an instance's own nginx sends it: from loopback, with `X-Real-IP` set to
/// `client`, the address that nginx worked out. A client's own `X-Forwarded-For` rides along.
fn through_own_proxy(method: Method, path: &str, client: &str, port: u16) -> Request<Body> {
    from_peer(
        method,
        path,
        client,
        SocketAddr::from(([127, 0, 0, 1], port)),
    )
}

/// A request from `peer` carrying `X-Real-IP: real_ip` and the secret of the nginx Studio
/// started.
fn from_peer(method: Method, path: &str, real_ip: &str, peer: SocketAddr) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "acme.tryhamster.dev")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", "198.18.0.1, 104.22.0.1, 136.81.0.1")
        .header("x-real-ip", real_ip)
        .header(PROXY_SECRET_HEADER, SECRET)
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    request
        .extensions_mut()
        .insert(OwnProxy::new(SECRET.into()));
    request
}

async fn status(app: &Router, request: Request<Body>) -> anyhow::Result<StatusCode> {
    Ok(app.clone().oneshot(request).await?.status())
}

/// Sends `requests` and counts those that were not refused with 429.
async fn admitted(
    app: &Router,
    requests: impl IntoIterator<Item = Request<Body>>,
) -> anyhow::Result<usize> {
    let mut count = 0;
    for request in requests {
        if status(app, request).await? != StatusCode::TOO_MANY_REQUESTS {
            count += 1;
        }
    }
    Ok(count)
}

/// The client address numbered `n` in the network `10.{network}.0.0/16`.
fn numbered(network: u8, n: usize) -> String {
    format!("10.{network}.{}.{}", n / 256, n % 256)
}

#[tokio::test]
async fn without_studios_own_proxy_the_signin_budget_is_shared_by_every_browser()
-> anyhow::Result<()> {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let app = router().with_state(identity_tests::state(pool).await?);
    let nginx = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
    let browsers =
        (0..120).map(|n| browser(Method::GET, "/auth/session", nginx(40000 + n as u16), n));
    assert_eq!(admitted(&app, browsers).await?, 120);

    // Browsers 121 to 123, never seen before, one with its own forwarded address.
    let begin = browser(Method::POST, "/auth/passkeys/begin", nginx(50000), 120);
    let callback = browser(
        Method::GET,
        "/auth/callback?code=x&state=y",
        nginx(50001),
        121,
    );
    let session = browser(Method::GET, "/auth/session", nginx(50002), 122);
    for request in [begin, callback, session] {
        let path = request.uri().path().to_owned();
        assert_eq!(
            status(&app, request).await?,
            StatusCode::TOO_MANY_REQUESTS,
            "{path}"
        );
    }
    // Control: the same new browser arriving from another socket address.
    let other = SocketAddr::from(([198, 51, 100, 7], 50003));
    let control = browser(Method::GET, "/auth/session", other, 123);
    assert_ne!(status(&app, control).await?, StatusCode::TOO_MANY_REQUESTS);
    Ok(())
}

#[tokio::test]
async fn behind_studios_own_proxy_each_client_has_its_own_signin_budget() -> anyhow::Result<()> {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let app = router().with_state(identity_tests::state(pool).await?);
    let session =
        |client: &str, port: u16| through_own_proxy(Method::GET, "/auth/session", client, port);
    let clients = (0..121).map(|n| session(&numbered(20, n), 40000 + n as u16));
    assert_eq!(admitted(&app, clients).await?, 121, "121 different clients");

    let one = (0..120).map(|n| session("192.0.2.50", 41000 + n as u16));
    assert_eq!(admitted(&app, one).await?, 120);
    assert_eq!(
        status(&app, session("192.0.2.50", 42000)).await?,
        StatusCode::TOO_MANY_REQUESTS,
        "the 121st request from one client"
    );
    assert_ne!(
        status(&app, session("192.0.2.51", 42001)).await?,
        StatusCode::TOO_MANY_REQUESTS,
        "the next client"
    );
    Ok(())
}

/// The whole-application boundary in front of every route keys by the same socket address.
#[tokio::test]
async fn without_studios_own_proxy_the_request_boundary_is_shared_by_every_browser()
-> anyhow::Result<()> {
    let app = boundary_app();
    let nginx = |port: u16| SocketAddr::from(([127, 0, 0, 2], port));
    let browsers =
        (0..3000).map(|n| browser(Method::GET, "/api/v1/anything", nginx(n as u16 + 1), n));
    assert_eq!(admitted(&app, browsers).await?, 3000);
    let next = browser(Method::GET, "/api/v1/anything", nginx(60000), 3001);
    assert_eq!(status(&app, next).await?, StatusCode::TOO_MANY_REQUESTS);
    let other = SocketAddr::from(([198, 51, 100, 8], 60001));
    let control = browser(Method::GET, "/api/v1/anything", other, 3002);
    assert_eq!(status(&app, control).await?, StatusCode::OK);
    Ok(())
}

fn boundary_app() -> Router {
    Router::new()
        .route("/api/v1/anything", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn(studio_core::http::boundary))
}

#[tokio::test]
async fn behind_studios_own_proxy_each_client_has_its_own_request_budget() -> anyhow::Result<()> {
    let app = boundary_app();
    let path = "/api/v1/anything";
    let port = |n: usize| (n % 60000) as u16 + 1;
    let clients =
        (0..3001).map(|n| through_own_proxy(Method::GET, path, &numbered(30, n), port(n)));
    assert_eq!(
        admitted(&app, clients).await?,
        3001,
        "3001 different clients"
    );

    let one = (0..3000).map(|n| through_own_proxy(Method::GET, path, "192.0.2.60", port(n)));
    assert_eq!(admitted(&app, one).await?, 3000);
    let limited = through_own_proxy(Method::GET, path, "192.0.2.60", 60000);
    assert_eq!(status(&app, limited).await?, StatusCode::TOO_MANY_REQUESTS);

    // With no trusted hop, the nginx names the hop that connected to it for everyone.
    let hop = (0..3000).map(|n| through_own_proxy(Method::GET, path, "10.64.3.41", port(n)));
    assert_eq!(admitted(&app, hop).await?, 3000);
    let shared = through_own_proxy(Method::GET, path, "10.64.3.41", 60001);
    assert_eq!(status(&app, shared).await?, StatusCode::TOO_MANY_REQUESTS);
    Ok(())
}

fn registration_app() -> Router {
    Router::new()
        .route("/oauth/register", post(|| async { "ok" }))
        .layer(axum::middleware::from_fn(super::registration))
}

fn register(real_ip: &str, peer: SocketAddr) -> Request<Body> {
    from_peer(Method::POST, "/oauth/register", real_ip, peer)
}

#[tokio::test]
async fn an_address_header_from_a_peer_that_is_not_loopback_is_not_believed() -> anyhow::Result<()>
{
    let app = registration_app();
    let peer = |port: u16| SocketAddr::from(([198, 51, 100, 30], port));
    let forged = (0..10).map(|n| register(&numbered(40, n), peer(30000 + n as u16)));
    assert_eq!(admitted(&app, forged).await?, 10);
    let eleventh = register("192.0.2.70", peer(30010));
    assert_eq!(status(&app, eleventh).await?, StatusCode::TOO_MANY_REQUESTS);
    Ok(())
}

#[tokio::test]
async fn a_loopback_request_without_the_proxys_secret_is_keyed_by_the_peer() -> anyhow::Result<()> {
    let app = registration_app();
    let other_process = |n: u16| {
        let peer = SocketAddr::from(([127, 0, 0, 4], 33000 + n));
        let mut request = register(&numbered(50, n.into()), peer);
        if n.is_multiple_of(2) {
            request.headers_mut().remove(PROXY_SECRET_HEADER);
        } else {
            let wrong = HeaderValue::from_static("a-guessed-secret");
            request.headers_mut().insert(PROXY_SECRET_HEADER, wrong);
        }
        request
    };
    assert_eq!(admitted(&app, (0..10).map(other_process)).await?, 10);
    assert_eq!(
        status(&app, other_process(10)).await?,
        StatusCode::TOO_MANY_REQUESTS,
        "an 11th forged X-Real-IP from 127.0.0.4"
    );
    Ok(())
}

#[tokio::test]
async fn an_ipv6_client_is_keyed_by_its_64_bit_network() -> anyhow::Result<()> {
    let app = registration_app();
    let nginx = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
    let household = (0..10).map(|n| register(&format!("2001:db8:1:2::{n:x}"), nginx(31000 + n)));
    assert_eq!(admitted(&app, household).await?, 10);
    let same = register("2001:db8:1:2:ffff::", nginx(31010));
    assert_eq!(
        status(&app, same).await?,
        StatusCode::TOO_MANY_REQUESTS,
        "the same /64"
    );
    let next = register("2001:db8:1:3::1", nginx(31011));
    assert_ne!(
        status(&app, next).await?,
        StatusCode::TOO_MANY_REQUESTS,
        "the next /64"
    );
    Ok(())
}

#[tokio::test]
async fn an_unreadable_address_header_falls_back_to_the_peer() -> anyhow::Result<()> {
    let app = registration_app();
    let nginx = |port: u16| SocketAddr::from(([127, 0, 0, 3], port));
    let unreadable = [
        "garbage",
        "192.0.2.80, 192.0.2.81",
        "192.0.2.82:443",
        "[2001:db8::1]",
        "192.0.2.300",
        " 192.0.2.83",
        "",
        "unknown",
        "2001:db8::/64",
        "192.0.2.84/32",
    ];
    let requests = unreadable
        .iter()
        .zip(32000..)
        .map(|(value, port)| register(value, nginx(port)));
    assert_eq!(admitted(&app, requests).await?, 10);
    let eleventh = register("nonsense", nginx(32010));
    assert_eq!(status(&app, eleventh).await?, StatusCode::TOO_MANY_REQUESTS);
    Ok(())
}
