use axum::body::Body;
use bytes::Bytes;
use http_body_util::{BodyExt, StreamBody};
use hyper::{Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::{
    CipherSuite, NamedGroup, ServerConfig,
    crypto::ring::{cipher_suite, kx_group},
    pki_types::PrivatePkcs8KeyDer,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use system_sandbox_access::proxy::Upstream;

struct Peer {
    uri: String,
    pem: String,
    seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn peer(group: &'static dyn rustls::crypto::SupportedKxGroup, name: &str) -> Peer {
    let key =
        rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("generate peer key");
    let cert = rcgen::CertificateParams::new(vec![name.into()])
        .expect("certificate parameters")
        .self_signed(&key)
        .expect("sign peer certificate");
    let pem = cert.pem();
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = vec![group];
    provider.cipher_suites = vec![cipher_suite::TLS13_AES_256_GCM_SHA384];
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("build TLS config")
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .expect("configure peer");
    config.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind peer");
    let uri = format!(
        "https://localhost:{}/openshell.v1.OpenShell/ListSandboxes",
        listener.local_addr().expect("peer address").port()
    );
    let seen = Arc::new(Mutex::new(vec![]));
    let observed = seen.clone();
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("accept client");
        let mut byte = [0];
        socket.peek(&mut byte).await.expect("peek client byte");
        observed
            .lock()
            .expect("accept TLS")
            .push(format!("first-byte:{}", byte[0]));
        let Ok(stream) = acceptor.accept(socket).await else {
            return;
        };
        assert_eq!(
            stream
                .get_ref()
                .1
                .negotiated_key_exchange_group()
                .expect("serve connection")
                .name(),
            NamedGroup::secp384r1
        );
        assert_eq!(
            stream
                .get_ref()
                .1
                .negotiated_cipher_suite()
                .expect("read frame")
                .suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
        );
        let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
            observed.lock().expect("peer observations").push(format!(
                "{:?}:{}",
                request.version(),
                request.uri().scheme_str().unwrap_or("missing")
            ));
            async {
                let mut trailers = http::HeaderMap::new();
                trailers.insert("grpc-status", "0".parse().expect("valid gRPC status"));
                let frames = futures::stream::iter([
                    Ok::<_, Infallible>(hyper::body::Frame::data(Bytes::from_static(b"reply"))),
                    Ok(hyper::body::Frame::trailers(trailers)),
                ]);
                Ok::<_, Infallible>(Response::new(StreamBody::new(frames)))
            }
        });
        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(stream), service)
            .await;
    });
    Peer {
        uri,
        pem,
        seen,
        task,
    }
}

#[tokio::test]
async fn upstream_uses_p384_http2_and_preserves_trailers() {
    let peer = peer(kx_group::SECP384R1, "localhost").await;
    let upstream = Upstream::new(peer.pem.as_bytes()).expect("peer trust");
    let request = Request::builder()
        .uri(&peer.uri)
        .body(Body::empty())
        .expect("request");
    let response =
        tokio::time::timeout(std::time::Duration::from_secs(3), upstream.request(request))
            .await
            .expect("request deadline")
            .expect("response");
    let collected = response.into_body().collect().await.expect("response body");
    assert_eq!(
        collected.trailers().expect("gRPC trailers")["grpc-status"],
        "0"
    );
    assert_eq!(collected.to_bytes(), "reply");
    assert_eq!(
        *peer.seen.lock().expect("peer observations"),
        ["first-byte:22", "HTTP/2.0:https"]
    );
}

#[tokio::test]
async fn upstream_refuses_weak_exchange_groups() {
    for group in [kx_group::X25519, kx_group::SECP256R1] {
        let peer = peer(group, "localhost").await;
        let upstream = Upstream::new(peer.pem.as_bytes()).expect("peer trust");
        let request = Request::builder()
            .uri(&peer.uri)
            .body(Body::empty())
            .expect("request");
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(3), upstream.request(request))
                .await
                .expect("request deadline")
                .is_err()
        );
    }
}

#[tokio::test]
async fn upstream_still_checks_enrolled_ca_and_hostname() {
    for wrong_ca in [false, true] {
        let peer = peer(
            kx_group::SECP384R1,
            if wrong_ca {
                "localhost"
            } else {
                "another.invalid"
            },
        )
        .await;
        let other = rcgen::generate_simple_self_signed(vec!["localhost".into()])
            .expect("generate unrelated key");
        let ca = if wrong_ca {
            other.cert.pem()
        } else {
            peer.pem.clone()
        };
        let upstream = Upstream::new(ca.as_bytes()).expect("fixture trust");
        let request = Request::builder()
            .uri(&peer.uri)
            .body(Body::empty())
            .expect("request");
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(3), upstream.request(request))
                .await
                .expect("request deadline")
                .is_err()
        );
    }
}
