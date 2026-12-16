use super::LiveBackend;
use crate::proto::openshell::v1::{ListSandboxesRequest, open_shell_client::OpenShellClient};
use axum::body::Body;
use bytes::Bytes;
use http_body_util::StreamBody;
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

struct Peer {
    origin: String,
    pem: String,
    seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn peer(
    group: &'static dyn rustls::crypto::SupportedKxGroup,
    name: &str,
    weak_cipher: bool,
) -> Peer {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384)
        .expect("generate test signing key");
    let cert = rcgen::CertificateParams::new(vec![name.into()])
        .expect("configure test certificate")
        .self_signed(&key)
        .expect("sign test certificate");
    let pem = cert.pem();
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = vec![group];
    provider.cipher_suites = vec![if weak_cipher {
        cipher_suite::TLS13_AES_128_GCM_SHA256
    } else {
        cipher_suite::TLS13_AES_256_GCM_SHA384
    }];
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("enable TLS 1.3 for the peer")
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .expect("set peer certificate and key");
    config.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback peer");
    let origin = format!(
        "https://localhost:{}",
        listener.local_addr().expect("get test peer address").port()
    );
    let seen = Arc::new(Mutex::new(vec![]));
    let observed = seen.clone();
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("accept test connection");
        let mut byte = [0];
        socket
            .peek(&mut byte)
            .await
            .expect("inspect the first protocol byte");
        observed
            .lock()
            .expect("lock observed peer data")
            .push(format!("first-byte:{}", byte[0]));
        let Ok(stream) = acceptor.accept(socket).await else {
            return;
        };
        assert_eq!(
            stream
                .get_ref()
                .1
                .negotiated_key_exchange_group()
                .expect("negotiate key exchange")
                .name(),
            NamedGroup::secp384r1
        );
        assert_eq!(
            stream
                .get_ref()
                .1
                .negotiated_cipher_suite()
                .expect("negotiate cipher suite")
                .suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
        );
        let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
            observed.lock().expect("record test request").push(format!(
                "{:?}:{}",
                request.version(),
                request.uri().scheme_str().unwrap_or("missing")
            ));
            async {
                let mut trailers = http::HeaderMap::new();
                trailers.insert(
                    "grpc-status",
                    "0".parse().expect("encode successful gRPC status"),
                );
                let frames = futures::stream::iter([
                    Ok::<_, Infallible>(hyper::body::Frame::data(Bytes::from_static(&[
                        0, 0, 0, 0, 0,
                    ]))),
                    Ok(hyper::body::Frame::trailers(trailers)),
                ]);
                Ok::<_, Infallible>(
                    Response::builder()
                        .header("content-type", "application/grpc")
                        .body(Body::new(StreamBody::new(frames)))
                        .expect("build test gRPC response"),
                )
            }
        });
        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(stream), service)
            .await;
    });
    Peer {
        origin,
        pem,
        seen,
        task,
    }
}

#[tokio::test]
async fn p384_channel_preserves_https_origin_and_one_tls_layer() {
    let peer = peer(kx_group::SECP384R1, "localhost", false).await;
    let backend = LiveBackend {
        access: peer.origin.clone(),
        ca: peer.pem.clone(),
    };
    let channel = backend.channel().await.expect("open test backend channel");
    OpenShellClient::new(channel)
        .list_sandboxes(ListSandboxesRequest::default())
        .await
        .expect("complete test RPC");
    assert_eq!(
        *peer.seen.lock().expect("read observed peer data"),
        ["first-byte:22", "HTTP/2.0:https"]
    );
}

#[tokio::test]
async fn channel_refuses_weak_groups_and_aes128() {
    for (group, weak_cipher) in [
        (kx_group::X25519, false),
        (kx_group::SECP256R1, false),
        (kx_group::SECP384R1, true),
    ] {
        let peer = peer(group, "localhost", weak_cipher).await;
        let backend = LiveBackend {
            access: peer.origin.clone(),
            ca: peer.pem.clone(),
        };
        assert!(backend.channel().await.is_err());
    }
}

#[tokio::test]
async fn channel_requires_enrolled_ca_and_hostname() {
    for wrong_ca in [false, true] {
        let peer = peer(
            kx_group::SECP384R1,
            if wrong_ca {
                "localhost"
            } else {
                "another.invalid"
            },
            false,
        )
        .await;
        let other = rcgen::generate_simple_self_signed(vec!["localhost".into()])
            .expect("generate unrelated test certificate");
        let backend = LiveBackend {
            access: peer.origin.clone(),
            ca: if wrong_ca {
                other.cert.pem()
            } else {
                peer.pem.clone()
            },
        };
        assert!(backend.channel().await.is_err());
    }
    let backend = LiveBackend {
        access: "http://127.0.0.1:1".into(),
        ca: String::new(),
    };
    assert!(backend.channel().await.is_err());
}
