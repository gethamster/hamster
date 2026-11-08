use super::*;
use crate::{
    ServiceClient,
    tests::{fixture, token},
};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, header, method, path},
};

const ISSUER: &str = "https://identity.example:8443";

fn service(origin: &str) -> Result<(tempfile::TempDir, ServiceClient), Error> {
    let directory = tempfile::tempdir().unwrap();
    let secret = directory.path().join("secret");
    std::fs::write(&secret, "synthetic-secret").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = directory.path().join("identity.json");
    std::fs::write(
        &config,
        json!({
            "issuer": ISSUER,
            "issuer_transport_origin": origin,
            "subject": "agent-123",
            "audience": "system",
            "client_id": "client",
            "client_secret_file": secret,
            "introspection_client_id": "client",
            "introspection_client_secret_file": secret,
            "scopes": ["system:call"]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    let identity = ServiceClient::load(&config)?;
    Ok((directory, identity))
}

fn public_request(verb: &str, route: &str) -> wiremock::MockBuilder {
    Mock::given(method(verb))
        .and(path(route))
        .and(header("host", "identity.example:8443"))
        .and(header("x-forwarded-host", "identity.example:8443"))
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

#[tokio::test]
async fn service_uses_loopback_transport_and_keeps_public_identity_and_live_revocation() {
    let server = MockServer::start().await;
    let (_directory, identity) = service(&server.uri()).unwrap();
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
        .mount(&server)
        .await;
    public_request("GET", "/keys")
        .respond_with(ResponseTemplate::new(200).set_body_json(keys))
        .expect(1)
        .mount(&server)
        .await;
    public_request("POST", "/token")
        .and(body_string_contains("grant_type=client_credentials"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": access, "token_type": "Bearer", "scope": "system:call"
        })))
        .expect(1)
        .mount(&server)
        .await;
    public_request("POST", "/introspect")
        .and(body_string_contains("token_type_hint=access_token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"active":true,"sub":"agent-123"})),
        )
        .expect(1)
        .mount(&server)
        .await;

    assert_eq!(identity.bearer().await.unwrap(), access);
    let verified = identity.verify_peer(&access).await.unwrap();
    assert_eq!(verified.principal.issuer(), ISSUER);
    assert_eq!(verified.principal.subject(), "agent-123");
    claims["iss"] = json!(server.uri());
    assert_eq!(
        identity.verify_peer(&token(&key, &claims)).await.err(),
        Some(Error::InvalidToken)
    );

    server.verify().await;
    server.reset().await;
    public_request("POST", "/introspect")
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"active":false,"sub":"agent-123"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        identity.verify_peer(&access).await.err(),
        Some(Error::InvalidToken)
    );
}

#[test]
fn service_rejects_non_loopback_or_ambiguous_transport_origins() {
    for origin in [
        "https://127.0.0.1:17314",
        "http://localhost:17314",
        "http://identity.example",
        "http://0.0.0.0:17314",
        "http://169.254.169.254",
        "http://127.0.0.1:0",
        "http://127.0.0.1:17314/path",
        "http://127.0.0.1:17314//",
        "http://127.0.0.1:17314?query",
        "http://127.0.0.1:17314#fragment",
        "http://user@127.0.0.1:17314",
        "http://127.0.0.1:17314@identity.example",
    ] {
        assert!(service(origin).is_err(), "{origin}");
    }
    for origin in ["http://127.0.0.1:17314", "http://[::1]:17314"] {
        assert!(service(origin).is_ok(), "{origin}");
    }
}

#[test]
fn service_accepts_existing_configuration_without_a_transport_origin() {
    let (directory, _) = service("http://127.0.0.1:17314").unwrap();
    let path = directory.path().join("identity.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config
        .as_object_mut()
        .unwrap()
        .remove("issuer_transport_origin");
    std::fs::write(&path, config.to_string()).unwrap();
    assert!(ServiceClient::load(&path).is_ok());
}

#[tokio::test]
async fn loopback_transport_rejects_discovery_with_a_different_authority() {
    for field in [
        "issuer",
        "jwks_uri",
        "token_endpoint",
        "introspection_endpoint",
    ] {
        let server = MockServer::start().await;
        let (_directory, identity) = service(&server.uri()).unwrap();
        let mut document = discovery();
        document[field] = json!(format!("{}/untrusted", server.uri()));
        public_request("GET", "/.well-known/openid-configuration")
            .respond_with(ResponseTemplate::new(200).set_body_json(document))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            identity.bearer().await.err(),
            Some(Error::InvalidTrust),
            "{field}"
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "{field}"
        );
    }
}
