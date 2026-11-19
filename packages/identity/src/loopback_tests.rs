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
    service_with(Some(origin), None)
}

/// A service whose configuration file names `configured`, loaded with `given`.
fn service_with(
    configured: Option<&str>,
    given: Option<&str>,
) -> Result<(tempfile::TempDir, ServiceClient), Error> {
    let directory = tempfile::tempdir().unwrap();
    let secret = directory.path().join("secret");
    std::fs::write(&secret, "synthetic-secret").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = directory.path().join("identity.json");
    let mut value = json!({
        "issuer": ISSUER,
        "subject": "agent-123",
        "audience": "system",
        "client_id": "client",
        "client_secret_file": secret,
        "introspection_client_id": "client",
        "introspection_client_secret_file": secret,
        "scopes": ["system:call"]
    });
    if let Some(origin) = configured {
        value["issuer_transport_origin"] = json!(origin);
    }
    std::fs::write(&config, value.to_string()).unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    let identity = ServiceClient::load_with_transport_origin(&config, given)?;
    Ok((directory, identity))
}

/// An origin given at load reaches the issuer for a configuration that names none, under
/// the same loopback rule. The configuration's own origin wins over a given one.
#[tokio::test]
async fn an_origin_given_at_load_serves_a_configuration_that_names_none() {
    let given = MockServer::start().await;
    public_request("GET", "/.well-known/openid-configuration")
        .respond_with(ResponseTemplate::new(200).set_body_json(discovery()))
        .expect(1)
        .mount(&given)
        .await;
    public_request("GET", "/keys")
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys": []})))
        .expect(1)
        .mount(&given)
        .await;
    let (_directory, identity) = service_with(None, Some(&given.uri())).unwrap();
    // No key signs this token: the issuer was reached, and the token is refused.
    assert_eq!(
        identity.verify_peer("not-a-token").await.err(),
        Some(Error::InvalidToken)
    );
    given.verify().await;

    assert!(service_with(None, Some("http://10.0.0.1:8081")).is_err());
    assert!(service_with(None, Some("https://127.0.0.1:8081")).is_err());

    let configured = MockServer::start().await;
    public_request("GET", "/.well-known/openid-configuration")
        .respond_with(ResponseTemplate::new(200).set_body_json(discovery()))
        .expect(1)
        .mount(&configured)
        .await;
    public_request("GET", "/keys")
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys": []})))
        .mount(&configured)
        .await;
    let unused = MockServer::start().await;
    let (_directory, identity) =
        service_with(Some(&configured.uri()), Some(&unused.uri())).unwrap();
    assert!(identity.verify_peer("not-a-token").await.is_err());
    configured.verify().await;
    assert!(unused.received_requests().await.unwrap().is_empty());
}

/// A deployment names the origin in its environment. An earlier release ignores the
/// variable, where it would refuse the same setting as a key of the identity file.
#[tokio::test]
async fn a_deployment_setting_names_the_origin_for_a_configuration_that_names_none() {
    let local = MockServer::start().await;
    public_request("GET", "/.well-known/openid-configuration")
        .respond_with(ResponseTemplate::new(200).set_body_json(discovery()))
        .expect(1)
        .mount(&local)
        .await;
    public_request("GET", "/keys")
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys": []})))
        .expect(1)
        .mount(&local)
        .await;
    let (directory, _) = service_with(None, None).unwrap();
    let config = directory.path().join("identity.json");
    let settings = |origin: &'static str, ca: &'static str| {
        let origin = origin.replace("{local}", &local.uri());
        move |name: &str| match name {
            crate::ISSUER_TRANSPORT_ORIGIN => Some(origin.clone().into()),
            crate::ISSUER_TRANSPORT_CA_FILE => Some(ca.into()),
            _ => None,
        }
    };
    let identity = ServiceClient::load_with_settings(&config, settings("{local}", "")).unwrap();
    assert_eq!(
        identity.issuer_transport_origin(),
        Some(format!("{}/", local.uri()).as_str())
    );
    assert_eq!(
        identity.verify_peer("not-a-token").await.err(),
        Some(Error::InvalidToken)
    );
    local.verify().await;

    // No origin: the public address, and a CA file alone changes nothing.
    let public = ServiceClient::load_with_settings(&config, settings("", "/missing/ca.crt"));
    assert_eq!(public.unwrap().issuer_transport_origin(), None);
    // The rule for an origin holds here too.
    assert!(
        ServiceClient::load_with_settings(&config, settings("http://10.0.0.1:8081", "")).is_err()
    );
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
