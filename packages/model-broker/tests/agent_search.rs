use serde_json::{Value, json};

/// Send the shared agent request through the broker's HTTP route and policy.
/// Studio refuses the fixture permit after recording its claim: no paid call.
#[tokio::test]
async fn broker_admits_agent_search() {
    mod fixture {
        include!("../../../apps/agent/src/web_research/openrouter_search_fixture.rs");
    }
    let bytes = fixture::REQUEST.as_bytes();
    use http_body_util::{BodyExt, Full};
    use hyper::{Request, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use tokio_rustls::{TlsAcceptor, rustls};

    let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![certificate.cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certificate.signing_key.serialize_der(),
        )),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (claims, mut received) = tokio::sync::mpsc::channel(1);
    let authority = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let tls = TlsAcceptor::from(Arc::new(tls))
            .accept(socket)
            .await
            .unwrap();
        let service = service_fn(move |request: Request<hyper::body::Incoming>| {
            let claims = claims.clone();
            async move {
                assert_eq!(request.uri().path(), "/internal/models/claim");
                let body = request.into_body().collect().await.unwrap().to_bytes();
                claims
                    .send(serde_json::from_slice::<Value>(&body).unwrap())
                    .await
                    .unwrap();
                Ok::<_, hyper::Error>(
                    Response::builder()
                        .status(403)
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                )
            }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(tls), service)
            .await;
    });
    let directory = tempfile::tempdir().unwrap();
    let credential = directory.path().join("authority");
    std::fs::write(&credential, "fixture-authority-token-0000000000").unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = directory.path().join("broker.json");
    let ingress = "a".repeat(64);
    std::fs::write(
        &config,
        json!({
            "google_subject":"100000000000000000000",
            "google_email":"fixture@local.iam.gserviceaccount.com",
            "tenants":[{
                "tenant_id":"search-fixture",
                "ingress_token_sha256":format!("{:x}", Sha256::digest(ingress.as_bytes())),
                "studio_url":format!("https://localhost:{}/", address.port()),
                "studio_ca_pem":certificate.cert.pem(),
                "studio_authority_file":credential,
                "connections":[]
            }]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    let broker = system_model_broker::Broker::load(&config).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, broker.router()).await.unwrap() });
    let response = reqwest::Client::new()
        .post(format!("http://{address}/openrouter/v1/chat/completions"))
        .bearer_auth("fixture-permit")
        .header("x-model-service-authorization", format!("Bearer {ingress}"))
        .header("content-type", "application/json")
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let claim = tokio::time::timeout(std::time::Duration::from_secs(1), received.recv()).await;
    server.abort();
    authority.abort();
    assert_eq!(
        status,
        reqwest::StatusCode::FORBIDDEN,
        "the real search must pass broker policy and reach Studio's fixture refusal"
    );
    let claim = claim
        .expect("broker claimed the search")
        .expect("claim body");
    assert_eq!(claim["route"], "openrouter.chat");
    assert_eq!(claim["model_id"], "particle-ai/particle-1");
    assert_eq!(claim["web_search_capable"], true);
    assert_eq!(claim["wire_sha256"], format!("{:x}", Sha256::digest(bytes)));
    println!(
        "Agent search fixture passed broker policy and reached Studio admission (fixture refused permit)."
    );
}
