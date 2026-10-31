use super::*;
use crate::tests::{fixture, token};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

async fn setup() -> (
    MockServer,
    Authority,
    jsonwebtoken::EncodingKey,
    serde_json::Value,
) {
    let server = MockServer::start().await;
    // A test-only HTTP issuer permits observing protocol messages. Production
    // constructors always require HTTPS, including for local deployments.
    let authority = Authority {
        issuer: server.uri(),
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        metadata: Arc::new(Mutex::new(None)),
    };
    let (key, keys, mut claims) = fixture();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    claims["iss"] = json!(server.uri());
    claims["iat"] = json!(now);
    claims["exp"] = json!(now + 60);
    Mock::given(method("GET")).and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"issuer":server.uri(),
            "jwks_uri":format!("{}/keys",server.uri()),"token_endpoint":format!("{}/token",server.uri()), "introspection_endpoint":format!("{}/introspect",server.uri())})))
        .mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(keys))
        .mount(&server)
        .await;
    (server, authority, key, claims)
}

#[test]
fn production_authority_requires_secure_unambiguous_issuer() {
    assert!(Authority::new("https://identity.example", None).is_ok());
    for value in [
        "http://127.0.0.1:8080",
        "http://identity.example",
        "https://user@identity.example",
        "https://identity.example?x=1",
    ] {
        assert!(Authority::new(value, None).is_err(), "{value}");
    }
}

#[tokio::test]
async fn verifies_and_exchanges_without_changing_the_actor() {
    let (server, authority, key, mut claims) = setup().await;
    let original = authority
        .token(token(&key, &claims), "system", 60)
        .await
        .unwrap();
    claims["aud"] = json!("openshell");
    Mock::given(method("POST")).and(path("/token"))
        .and(body_string_contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token":token(&key,&claims),
            "token_type":"Bearer","issued_token_type":"urn:ietf:params:oauth:token-type:jwt","scope":"sandbox:read"})))
        .expect(1).mount(&server).await;
    let exchanged = authority
        .exchange(
            &original,
            "openshell",
            &["sandbox:read"],
            "client",
            "synthetic-secret",
            60,
        )
        .await
        .unwrap();
    assert_eq!(original.principal(), exchanged.principal());
    assert_eq!(original.expires_at(), exchanged.expires_at());
}

#[tokio::test]
async fn rejects_exchange_that_changes_subject_or_extends_authority() {
    for bad in ["subject", "scope", "expiry"] {
        let (server, authority, key, mut claims) = setup().await;
        let original = authority
            .token(token(&key, &claims), "system", 120)
            .await
            .unwrap();
        claims["aud"] = json!("openshell");
        if bad == "subject" {
            claims["sub"] = json!("another-agent");
        }
        if bad == "expiry" {
            claims["exp"] = json!(claims["exp"].as_u64().unwrap() + 1);
        }
        let scope = if bad == "scope" {
            "sandbox:write"
        } else {
            "sandbox:read"
        };
        Mock::given(method("POST")).and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token":token(&key,&claims),
                "token_type":"Bearer","issued_token_type":"urn:ietf:params:oauth:token-type:jwt","scope":scope})))
            .mount(&server).await;
        assert!(
            authority
                .exchange(
                    &original,
                    "openshell",
                    &["sandbox:read"],
                    "client",
                    "synthetic-secret",
                    120
                )
                .await
                .is_err(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn rejects_metadata_that_redirects_identity_trust() {
    let (server, authority, _, _) = setup().await;
    assert!(authority.endpoint("https://another.example/keys").is_err());
    assert!(
        authority
            .endpoint(&format!(
                "http://user@127.0.0.1:{}/keys",
                server.address().port()
            ))
            .is_err()
    );
    server.reset().await;
    Mock::given(method("GET")).and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"issuer":"https://another.example",
            "jwks_uri":format!("{}/keys",server.uri()),"token_endpoint":format!("{}/token",server.uri()), "introspection_endpoint":format!("{}/introspect",server.uri())})))
        .mount(&server).await;
    assert!(authority.verify("irrelevant", "system", 60).await.is_err());
}

#[tokio::test]
async fn service_authentication_requires_its_registered_principal() {
    let (server, authority, key, claims) = setup().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=client_credentials"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"access_token":token(&key,&claims),
            "token_type":"Bearer","scope":"system:call"})),
        )
        .mount(&server)
        .await;
    let expected = Principal::new(server.uri(), "agent-123").unwrap();
    let issued = authority
        .client_credentials(
            &expected,
            "system",
            &["system:call"],
            "client",
            "synthetic",
            60,
        )
        .await
        .unwrap();
    assert_eq!(issued.principal(), &expected);
    let other = Principal::new(server.uri(), "another-agent").unwrap();
    assert!(
        authority
            .client_credentials(
                &other,
                "system",
                &["system:call"],
                "client",
                "synthetic",
                60
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn live_authorization_refuses_revocation_and_changed_subject() {
    for (active, subject, allowed) in [
        (true, "agent-123", true),
        (false, "agent-123", false),
        (true, "another-agent", false),
    ] {
        let (server, authority, key, claims) = setup().await;
        Mock::given(method("POST"))
            .and(path("/introspect"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"active":active,"sub":subject})),
            )
            .mount(&server)
            .await;
        assert_eq!(
            authority
                .verify_active(&token(&key, &claims), "system", 60, "client", "synthetic")
                .await
                .is_ok(),
            allowed
        );
    }
}
