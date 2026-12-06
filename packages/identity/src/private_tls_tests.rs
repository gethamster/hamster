use super::*;
use rustls::{
    ServerConfig,
    crypto::ring::{cipher_suite, kx_group},
    pki_types::{PrivatePkcs8KeyDer, ServerName},
};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

async fn handshake(
    group: &'static dyn rustls::crypto::SupportedKxGroup,
    weak_cipher: bool,
    trusted: bool,
    hostname: &str,
) -> (bool, bool) {
    handshake_with_leaf(
        group,
        weak_cipher,
        trusted,
        hostname,
        &rcgen::PKCS_ECDSA_P384_SHA384,
    )
    .await
}

async fn handshake_with_leaf(
    group: &'static dyn rustls::crypto::SupportedKxGroup,
    weak_cipher: bool,
    trusted: bool,
    hostname: &str,
    leaf_algorithm: &'static rcgen::SignatureAlgorithm,
) -> (bool, bool) {
    let key = rcgen::KeyPair::generate_for(leaf_algorithm).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = vec![group];
    provider.cipher_suites = vec![if weak_cipher {
        cipher_suite::TLS13_AES_128_GCM_SHA256
    } else {
        cipher_suite::TLS13_AES_256_GCM_SHA384
    }];
    let server = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let serving = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        TlsAcceptor::from(Arc::new(server))
            .accept(socket)
            .await
            .is_ok()
    });
    let unrelated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let client = client_config(
        if trusted {
            cert.pem()
        } else {
            unrelated.cert.pem()
        }
        .as_bytes(),
    )
    .unwrap();
    let client = TlsConnector::from(Arc::new(client))
        .connect(
            ServerName::try_from(hostname.to_owned()).unwrap(),
            TcpStream::connect(address).await.unwrap(),
        )
        .await;
    let success = client.is_ok();
    if let Ok(stream) = &client {
        assert_eq!(
            stream
                .get_ref()
                .1
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::secp384r1
        );
        assert_eq!(
            stream
                .get_ref()
                .1
                .negotiated_cipher_suite()
                .unwrap()
                .suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
        );
    }
    drop(client);
    (success, serving.await.unwrap())
}

#[tokio::test]
async fn migrating_p256_certificate_can_authenticate_p384_key_exchange() {
    assert_eq!(
        handshake_with_leaf(
            kx_group::SECP384R1,
            false,
            true,
            "localhost",
            &rcgen::PKCS_ECDSA_P256_SHA256
        )
        .await,
        (true, true)
    );
}

#[tokio::test]
async fn p384_peer_connects_but_weak_groups_and_cipher_do_not() {
    assert_eq!(
        handshake(kx_group::SECP384R1, false, true, "localhost").await,
        (true, true)
    );
    for group in [kx_group::X25519, kx_group::SECP256R1] {
        assert_eq!(
            handshake(group, false, true, "localhost").await,
            (false, false)
        );
    }
    assert_eq!(
        handshake(kx_group::SECP384R1, true, true, "localhost").await,
        (false, false)
    );
}

#[tokio::test]
async fn enrolled_ca_and_hostname_remain_required() {
    assert!(
        !handshake(kx_group::SECP384R1, false, false, "localhost")
            .await
            .0
    );
    assert!(
        !handshake(kx_group::SECP384R1, false, true, "another.invalid")
            .await
            .0
    );
}

#[test]
fn no_supported_group_fails_instead_of_falling_back() {
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = vec![kx_group::X25519];
    assert!(restricted(provider).is_err());
    assert!(client_config(b"").is_err());
}
