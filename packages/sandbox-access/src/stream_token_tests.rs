//! An open `ForwardTcp` stream and the token its authorization rechecks present.
//!
//! The fixture rechecks every second, its Studio answers 401 to an expired token, and
//! its gateway records every message it receives and sends it back.
use crate::{
    proto::openshell::v1::{
        TcpForwardFrame, TcpForwardInit, TcpRelayTarget, tcp_forward_frame::Payload,
        tcp_forward_init::Target,
    },
    test_fixture::{Fixture, fixture, frame, mint, mint_for, request},
};
use axum::{body::Body, http::StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use prost::Message;
use std::{sync::atomic::Ordering, time::Duration};
use tower::ServiceExt;

const RUNTIME: &str = "tenant:tenant-a";

fn init() -> Vec<u8> {
    TcpForwardFrame {
        payload: Some(Payload::Init(TcpForwardInit {
            sandbox: "job".into(),
            workspace: "tenant-a".into(),
            target: Some(Target::Tcp(TcpRelayTarget {
                host: "127.0.0.1".into(),
                port: 3000,
            })),
            ..Default::default()
        })),
    }
    .encode_to_vec()
}

fn data(bytes: &[u8]) -> Vec<u8> {
    TcpForwardFrame {
        payload: Some(Payload::Data(bytes.to_vec())),
    }
    .encode_to_vec()
}

/// A renewal frame as a caller encodes it: one string field with the shared number.
fn renewal(token: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    prost::encoding::string::encode(
        system_identity::STREAM_RENEWAL_FIELD,
        &token.to_owned(),
        &mut bytes,
    );
    bytes
}

/// One open stream: what the caller sends after its first frame, and what it reads.
struct Open {
    later: tokio::sync::mpsc::Sender<Bytes>,
    headers: axum::http::HeaderMap,
    body: Body,
}

impl Open {
    async fn send(&self, message: Vec<u8>) {
        self.later.send(frame(message)).await.expect("stream open");
    }

    /// Whether the stream ends within `within`. Data that arrives meanwhile is read
    /// and dropped.
    async fn ends_within(&mut self, within: Duration) -> bool {
        tokio::time::timeout(within, async {
            while let Some(Ok(_)) = self.body.frame().await {}
        })
        .await
        .is_ok()
    }
}

/// Opens a `ForwardTcp` stream as the tenant runtime with `token`.
async fn open(f: &Fixture, token: &str) -> Open {
    let mut request = request(f, "ForwardTcp", init());
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}").parse().expect("bearer"),
    );
    let (later, mut messages) = tokio::sync::mpsc::channel::<Bytes>(8);
    *request.body_mut() = Body::from_stream(async_stream::stream! {
        yield Ok::<_, std::io::Error>(frame(init()));
        while let Some(message) = messages.recv().await {
            yield Ok(message);
        }
    });
    let response = crate::router(f.app.clone())
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let (parts, body) = response.into_parts();
    Open {
        later,
        headers: parts.headers,
        body,
    }
}

fn forwarded(f: &Fixture) -> Vec<Vec<u8>> {
    f.state.forwarded.lock().expect("forwards").clone()
}

fn studio_saw(f: &Fixture, token: &str) -> bool {
    f.state
        .studio_tokens
        .lock()
        .expect("tokens")
        .iter()
        .any(|seen| seen == token)
}

async fn until(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(4), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// Old caller, new sandbox access: the caller reads no header and sends no newer token,
/// so its stream ends at the first recheck after its token expires, as before.
#[tokio::test]
async fn a_stream_without_a_newer_token_ends_when_its_token_expires() {
    let f = fixture().await;
    let token = mint_for(&f.state, RUNTIME, 3);
    let mut stream = open(&f, &token).await;
    assert_eq!(
        stream.headers[system_identity::STREAM_RENEWAL_HEADER],
        system_identity::STREAM_RENEWAL_VERSION
    );
    assert!(
        !stream.ends_within(Duration::from_millis(1500)).await,
        "the stream stays open while its token is valid"
    );
    assert!(
        stream.ends_within(Duration::from_secs(5)).await,
        "the stream ends when Studio no longer accepts its token"
    );
    assert_eq!(forwarded(&f), [init()]);
}

/// Only a `ForwardTcp` stream takes a renewal frame, so only it says so.
#[tokio::test]
async fn other_calls_do_not_offer_renewal() {
    let f = fixture().await;
    let get = crate::proto::openshell::v1::GetSandboxRequest {
        name: "job".into(),
        workspace_scope: Some(crate::proto::openshell::datamodel::v1::WorkspaceSelector {
            selection: Some(
                crate::proto::openshell::datamodel::v1::workspace_selector::Selection::Workspace(
                    "tenant-a".into(),
                ),
            ),
        }),
    }
    .encode_to_vec();
    let response = crate::router(f.app.clone())
        .oneshot(request(&f, "GetSandbox", get))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        !response
            .headers()
            .contains_key(system_identity::STREAM_RENEWAL_HEADER)
    );
}

/// New caller, new sandbox access: the stream outlives the token that opened it, the
/// gateway never receives the renewal frame, and Studio's revocation still ends the
/// stream within one recheck.
#[tokio::test]
async fn a_newer_token_keeps_the_stream_open_and_revocation_still_ends_it() {
    let f = fixture().await;
    let opening = mint_for(&f.state, RUNTIME, 3);
    let mut stream = open(&f, &opening).await;
    let opened = std::time::Instant::now();
    stream.send(data(b"one")).await;
    let newer = mint(&f.state, RUNTIME);
    stream.send(renewal(&newer)).await;
    // Studio decides on the newer token at once, not at the next recheck.
    until("Studio is asked with the newer token", || {
        studio_saw(&f, &newer)
    })
    .await;
    // Past the opening token's expiry and at least two rechecks after it.
    let still_open = Duration::from_secs(6).saturating_sub(opened.elapsed());
    assert!(
        !stream.ends_within(still_open).await,
        "the stream outlives the token that opened it"
    );
    stream.send(data(b"two")).await;
    until("later data reaches the gateway", || {
        forwarded(&f).len() == 3
    })
    .await;
    assert_eq!(forwarded(&f), [init(), data(b"one"), data(b"two")]);
    assert_eq!(
        f.state
            .studio_tokens
            .lock()
            .expect("tokens")
            .last()
            .map(String::as_str),
        Some(newer.as_str()),
        "rechecks present the newer token"
    );
    f.state.allowed.store(false, Ordering::SeqCst);
    let revoked = std::time::Instant::now();
    assert!(
        stream.ends_within(Duration::from_secs(3)).await,
        "a revoked stream ends within one recheck"
    );
    assert!(revoked.elapsed() < Duration::from_millis(2500));
}

/// A stream takes only a valid token of the caller that opened it. Anything else is
/// dropped, and the stream ends when the token it has expires.
#[tokio::test]
async fn a_token_that_is_not_the_callers_own_does_not_renew_the_stream() {
    let f = fixture().await;
    // The tenant's Studio is a second registered caller with its own valid tokens.
    let mut registration = f
        .app
        .store
        .registration("tenant-a")
        .expect("store")
        .expect("registration");
    registration.studio_subject = Some("tenant:tenant-a:studio".into());
    f.app
        .store
        .register_identity("tenant-a", &registration)
        .expect("register Studio");
    let other = mint(&f.state, "tenant:tenant-a:studio");
    let expired = mint_for(&f.state, RUNTIME, 1);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    for offered in [other.as_str(), "not-a-token", expired.as_str()] {
        let before = forwarded(&f).len();
        let opening = mint_for(&f.state, RUNTIME, 3);
        let mut stream = open(&f, &opening).await;
        stream.send(renewal(offered)).await;
        stream.send(data(b"after")).await;
        until("data after the refused renewal still passes", || {
            forwarded(&f)[before..] == [init(), data(b"after")]
        })
        .await;
        assert!(
            stream.ends_within(Duration::from_secs(6)).await,
            "the stream ends when its own token expires"
        );
        assert!(!studio_saw(&f, offered), "Studio is not asked");
        assert!(
            !forwarded(&f).contains(&renewal(offered)),
            "a refused renewal frame does not reach the gateway either"
        );
    }
}

/// Studio decides on the newer token. Its refusal is a revocation for the stream, which
/// ends at once: here the rechecks present the opening token, which Studio authorizes,
/// so only the renewal can have ended the stream.
#[tokio::test]
async fn a_newer_token_studio_refuses_ends_the_stream() {
    let f = fixture().await;
    let opening = mint(&f.state, RUNTIME);
    let mut stream = open(&f, &opening).await;
    until("the stream is authorized", || studio_saw(&f, &opening)).await;
    let newer = mint(&f.state, RUNTIME);
    *f.state.studio_refuses.lock().expect("refuses") = Some(newer.clone());
    stream.send(renewal(&newer)).await;
    let offered = std::time::Instant::now();
    assert!(
        stream.ends_within(Duration::from_secs(3)).await,
        "Studio's refusal of the newer token ends the stream"
    );
    assert!(offered.elapsed() < Duration::from_millis(900), "at once");
    let asked = f.state.studio_asked.lock().expect("asked").clone();
    assert_eq!(
        asked.iter().filter(|seen| **seen == newer).count(),
        1,
        "only the renewal itself presented the refused token"
    );
    assert_eq!(
        forwarded(&f),
        [init()],
        "the renewal frame did not reach the gateway"
    );
}

fn studio_answers(f: &Fixture, status: Option<StatusCode>) {
    *f.state.studio_status.lock().expect("status") = status;
}

/// Studio restarts: for a while it decides nothing. The stream stays open on the token
/// it holds and carries data meanwhile. Once Studio answers again, its refusal ends the
/// stream within one recheck, as before.
#[tokio::test]
async fn a_stream_stays_open_while_studio_gives_no_decision_and_a_refusal_still_ends_it() {
    let f = fixture().await;
    let token = mint(&f.state, RUNTIME);
    let mut stream = open(&f, &token).await;
    until("the stream is authorized", || studio_saw(&f, &token)).await;
    studio_answers(&f, Some(StatusCode::SERVICE_UNAVAILABLE));
    assert!(
        !stream.ends_within(Duration::from_millis(3500)).await,
        "three rechecks without a decision do not end the stream"
    );
    stream.send(data(b"meanwhile")).await;
    until("data passes while Studio gives no decision", || {
        forwarded(&f) == [init(), data(b"meanwhile")]
    })
    .await;
    studio_answers(&f, None);
    assert!(
        !stream.ends_within(Duration::from_millis(1500)).await,
        "the stream stays open when Studio authorizes it again"
    );
    f.state.allowed.store(false, Ordering::SeqCst);
    let revoked = std::time::Instant::now();
    assert!(
        stream.ends_within(Duration::from_secs(3)).await,
        "a revoked stream ends within one recheck"
    );
    assert!(revoked.elapsed() < Duration::from_millis(2500));
}

/// The token a stream holds bounds it. While Studio gives no decision the stream takes
/// no newer token, so it ends when the one it holds expires.
#[tokio::test]
async fn a_stream_ends_when_its_token_expires_before_studio_decides() {
    let f = fixture().await;
    let opening = mint_for(&f.state, RUNTIME, 4);
    let mut stream = open(&f, &opening).await;
    let opened = std::time::Instant::now();
    studio_answers(&f, Some(StatusCode::BAD_GATEWAY));
    let newer = mint(&f.state, RUNTIME);
    stream.send(renewal(&newer)).await;
    stream.send(data(b"after")).await;
    until("data after the dropped renewal still passes", || {
        forwarded(&f) == [init(), data(b"after")]
    })
    .await;
    let still_open = Duration::from_millis(2500).saturating_sub(opened.elapsed());
    assert!(
        !stream.ends_within(still_open).await,
        "the stream stays open while its token is valid"
    );
    assert!(
        stream.ends_within(Duration::from_secs(4)).await,
        "the stream ends when the token it holds expires"
    );
    assert!(
        opened.elapsed() < Duration::from_millis(6500),
        "the newer token did not move the bound"
    );
    let asked = f.state.studio_asked.lock().expect("asked").clone();
    assert!(
        asked.contains(&newer),
        "the newer token was offered to Studio, which gave no decision on it"
    );
    assert_eq!(
        asked.last().map(String::as_str),
        Some(opening.as_str()),
        "the rechecks presented the opening token to the end"
    );
}
