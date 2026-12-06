//! An HTTPS transport origin on an in-cluster Service name, verified by an installation CA.
use super::*;
use crate::tests::{fixture, token};
use serde_json::{Value, json};
use std::net::SocketAddr;
use tokio_rustls::rustls::{
    self,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, header, method, path},
};

const ISSUER: &str = "https://identity.example";
const SERVICE: &str = "studio-internal.team-test.svc.cluster.local";

/// A test CA, and a leaf it signed for `names`.
struct Pki {
    ca_pem: String,
    leaf_der: rustls::pki_types::CertificateDer<'static>,
    leaf_key: Vec<u8>,
}

fn pki(names: &[&str]) -> Pki {
    pki_algorithm(names, &rcgen::PKCS_ECDSA_P256_SHA256)
}

fn pki_algorithm(names: &[&str], algorithm: &'static rcgen::SignatureAlgorithm) -> Pki {
    let ca_key = rcgen::KeyPair::generate_for(algorithm).unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = rcgen::CertifiedIssuer::self_signed(ca_params, ca_key).unwrap();
    let leaf_key = rcgen::KeyPair::generate_for(algorithm).unwrap();
    let leaf =
        rcgen::CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
            .unwrap()
            .signed_by(&leaf_key, &ca)
            .unwrap();
    Pki {
        ca_pem: ca.pem(),
        leaf_der: leaf.der().clone(),
        leaf_key: leaf_key.serialize_der(),
    }
}

/// Both generations must work while a private issuer changes its serving key.
#[tokio::test]
async fn cluster_origin_trust_bundle_accepts_old_and_p384_roots() {
    let backend = MockServer::start().await;
    public_request("GET", "/.well-known/openid-configuration")
        .respond_with(ResponseTemplate::new(200).set_body_json(discovery()))
        .expect(2)
        .mount(&backend)
        .await;
    public_request("GET", "/keys")
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys":[]})))
        .expect(2)
        .mount(&backend)
        .await;
    let old = pki(&[SERVICE]);
    let new = pki_algorithm(&[SERVICE], &rcgen::PKCS_ECDSA_P384_SHA384);
    let bundle = format!("{}\n{}", old.ca_pem, new.ca_pem);
    for served in [&old, &new] {
        let front = tls_front(served, *backend.address()).await;
        let authority = Authority::new(ISSUER, None)
            .unwrap()
            .with_resolved_transport_origin(
                &format!("https://{SERVICE}:{}", front.port()),
                Some(bundle.as_bytes()),
                Some(front),
            )
            .unwrap();
        assert_eq!(
            authority.verify("not-a-token", "system", 60).await.err(),
            Some(Error::InvalidToken)
        );
    }
    let retired = tls_front(&old, *backend.address()).await;
    let new_only = Authority::new(ISSUER, None)
        .unwrap()
        .with_resolved_transport_origin(
            &format!("https://{SERVICE}:{}", retired.port()),
            Some(new.ca_pem.as_bytes()),
            Some(retired),
        )
        .unwrap();
    assert_eq!(
        new_only.verify("not-a-token", "system", 60).await.err(),
        Some(Error::InvalidTrust)
    );
    let wrong_name = pki_algorithm(
        &["other.team-test.svc.cluster.local"],
        &rcgen::PKCS_ECDSA_P384_SHA384,
    );
    let front = tls_front(&wrong_name, *backend.address()).await;
    let authority = Authority::new(ISSUER, None)
        .unwrap()
        .with_resolved_transport_origin(
            &format!("https://{SERVICE}:{}", front.port()),
            Some(wrong_name.ca_pem.as_bytes()),
            Some(front),
        )
        .unwrap();
    assert_eq!(
        authority.verify("not-a-token", "system", 60).await.err(),
        Some(Error::InvalidTrust)
    );
    backend.verify().await;
}

/// A TLS listener with `pki`'s leaf that forwards each connection to `backend`, as the
/// tenant's private nginx listener forwards to the identity service.
async fn tls_front(pki: &Pki, backend: SocketAddr) -> SocketAddr {
    let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![pki.leaf_der.clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pki.leaf_key.clone())),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(socket).await else {
                    return;
                };
                let mut upstream = tokio::net::TcpStream::connect(backend).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
            });
        }
    });
    address
}

fn public_request(verb: &str, route: &str) -> wiremock::MockBuilder {
    Mock::given(method(verb))
        .and(path(route))
        .and(header("host", "identity.example"))
        .and(header("x-forwarded-host", "identity.example"))
        .and(header("x-forwarded-proto", "https"))
}

fn discovery() -> Value {
    json!({
        "issuer": ISSUER,
        "jwks_uri": format!("{ISSUER}/keys"),
        "token_endpoint": format!("{ISSUER}/token"),
        "introspection_endpoint": format!("{ISSUER}/introspect")
    })
}

/// Discovery, keys, the token grant and introspection all reach the in-cluster origin
/// over TLS that the installation CA verifies, and carry the public issuer host. The
/// issued token is still verified against the public issuer.
#[tokio::test]
async fn cluster_origin_carries_the_public_host_over_verified_tls() {
    let backend = MockServer::start().await;
    let pki = pki(&[SERVICE]);
    let front = tls_front(&pki, *backend.address()).await;
    let origin = format!("https://{SERVICE}:{}", front.port());
    let authority = Authority::new(ISSUER, None)
        .unwrap()
        .with_resolved_transport_origin(&origin, Some(pki.ca_pem.as_bytes()), Some(front))
        .unwrap();
    let (key, keys, mut claims) = fixture();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    claims["iss"] = json!(ISSUER);
    claims["iat"] = json!(now);
    claims["exp"] = json!(now + 60);
    let access = token(&key, &claims);
    public_request("GET", "/.well-known/openid-configuration")
        .respond_with(ResponseTemplate::new(200).set_body_json(discovery()))
        .expect(1)
        .mount(&backend)
        .await;
    public_request("GET", "/keys")
        .respond_with(ResponseTemplate::new(200).set_body_json(keys))
        .expect(1)
        .mount(&backend)
        .await;
    public_request("POST", "/token")
        .and(body_string_contains("grant_type=client_credentials"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": access, "token_type": "Bearer", "scope": "system:call"
        })))
        .expect(1)
        .mount(&backend)
        .await;
    public_request("POST", "/introspect")
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"active":true,"sub":"agent-123"})),
        )
        .expect(1)
        .mount(&backend)
        .await;

    let principal = Principal::new(ISSUER, "agent-123").unwrap();
    let granted = authority
        .client_credentials(
            &principal,
            "system",
            &["system:call"],
            "client",
            "secret",
            300,
        )
        .await
        .unwrap();
    assert_eq!(granted.expose(), access);
    let verified = authority
        .verify_active(&access, "system", 300, "client", "secret")
        .await
        .unwrap();
    assert_eq!(verified.principal, principal);
    backend.verify().await;
}

/// TLS to the origin is verified: a certificate from another CA, or for another name,
/// gets no request through.
#[tokio::test]
async fn cluster_origin_refuses_a_certificate_the_ca_did_not_sign_for_its_name() {
    let backend = MockServer::start().await;
    let trusted = pki(&[SERVICE]);
    for served in [pki(&[SERVICE]), {
        let mut other = pki(&["other.team-test.svc.cluster.local"]);
        other.ca_pem = trusted.ca_pem.clone();
        other
    }] {
        let front = tls_front(&served, *backend.address()).await;
        let authority = Authority::new(ISSUER, None)
            .unwrap()
            .with_resolved_transport_origin(
                &format!("https://{SERVICE}:{}", front.port()),
                Some(trusted.ca_pem.as_bytes()),
                Some(front),
            )
            .unwrap();
        assert_eq!(
            authority.verify("not-a-token", "system", 60).await.err(),
            Some(Error::InvalidTrust)
        );
    }
    assert!(backend.received_requests().await.unwrap().is_empty());
}

#[test]
fn cluster_origin_accepts_only_a_service_name_origin() {
    let ca = pki(&[SERVICE]).ca_pem;
    let with = |origin: &str, ca: Option<&[u8]>| {
        Authority::new(ISSUER, None)
            .unwrap()
            .with_transport_origin(origin, ca)
    };
    for origin in [
        "https://studio-internal.team-a.svc.cluster.local",
        "https://studio-internal.team-a.svc.cluster.local:8443",
        "https://studio-internal.team-a.svc.cluster.local/",
    ] {
        assert!(with(origin, Some(ca.as_bytes())).is_ok(), "{origin}");
        assert!(with(origin, None).is_ok(), "{origin}");
    }
    for origin in [
        "http://studio-internal.team-a.svc.cluster.local",
        "https://studio-internal.team-a.svc.cluster.local/path",
        "https://studio-internal.team-a.svc.cluster.local?query",
        "https://studio-internal.team-a.svc.cluster.local#fragment",
        "https://user@studio-internal.team-a.svc.cluster.local",
        "https://user:pass@studio-internal.team-a.svc.cluster.local",
        "https://studio-internal.team-a.svc.cluster.local:0",
        "https://studio-internal.team-a.svc.cluster.local.",
        "https://studio-internal.team-a.svc.cluster.local.evil.example",
        "https://studio-internal.svc.cluster.local",
        "https://svc.cluster.local",
        "https://.team-a.svc.cluster.local",
        "https://identity.example",
        "https://127.0.0.1:8443",
        "https://localhost:8443",
    ] {
        assert!(with(origin, Some(ca.as_bytes())).is_err(), "{origin}");
    }
    // A CA belongs only with an HTTPS origin, and must hold a certificate.
    assert!(with("http://127.0.0.1:17314", Some(ca.as_bytes())).is_err());
    assert!(
        with(
            "https://studio-internal.team-a.svc.cluster.local",
            Some(b"not a PEM")
        )
        .is_err()
    );
}

/// The given origin's CA file is a public certificate: it may be a world-readable
/// symbolic link, as a ConfigMap mount is. The configuration's own origin still wins.
#[test]
fn service_reads_a_shared_ca_file_for_a_given_cluster_origin() {
    use crate::ServiceClient;
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let private = |path: &std::path::Path, content: &str| {
        std::fs::write(path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    let secret = directory.path().join("secret");
    private(&secret, "synthetic-secret");
    let mut value = json!({
        "issuer": ISSUER, "subject": "agent-123", "audience": "system",
        "client_id": "client", "client_secret_file": secret,
        "introspection_client_id": "client", "introspection_client_secret_file": secret,
        "scopes": ["system:call"]
    });
    let config = directory.path().join("identity.json");
    private(&config, &value.to_string());
    let data = directory.path().join("..data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("ca.crt"), pki(&[SERVICE]).ca_pem).unwrap();
    std::fs::set_permissions(data.join("ca.crt"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let ca = directory.path().join("ca.crt");
    std::os::unix::fs::symlink(data.join("ca.crt"), &ca).unwrap();
    let origin = format!("https://{SERVICE}");
    let load = |origin: Option<&str>, ca: Option<&std::path::Path>| {
        ServiceClient::load_with_transport(&config, origin, ca)
    };

    assert!(load(Some(&origin), Some(&ca)).is_ok());
    assert!(load(Some(&origin), None).is_ok());
    assert!(load(Some(&origin), Some(std::path::Path::new("ca.crt"))).is_err());
    assert!(load(Some(&origin), Some(&directory.path().join("missing"))).is_err());
    assert!(load(Some(&origin), Some(&secret)).is_err());
    assert!(load(Some("http://127.0.0.1:17314"), Some(&ca)).is_err());
    assert!(
        load(
            Some("http://studio-internal.team-test.svc.cluster.local"),
            None
        )
        .is_err()
    );

    value["issuer_transport_origin"] = json!("http://127.0.0.1:17314");
    private(&config, &value.to_string());
    assert!(load(Some(&origin), Some(&ca)).is_ok());
}
