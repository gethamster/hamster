use super::*;
use crate::tests::{fixture, token};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, header, method, path},
};

async fn setup() -> (
    MockServer,
    Authority,
    jsonwebtoken::EncodingKey,
    serde_json::Value,
) {
    let server = MockServer::start().await;
    let authority = Authority::new(&server.uri(), None).unwrap();
    let (key, keys, mut claims) = fixture();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    claims["iss"] = json!(server.uri());
    claims["iat"] = json!(now);
    claims["exp"] = json!(now + 60);
    Mock::given(method("GET")).and(path("/.well-known/openid-configuration"))
        .and(header("user-agent", concat!("hamster-system-identity/", env!("CARGO_PKG_VERSION"))))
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
    for issuer in [
        "https://identity.example",
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://[::1]:8080",
    ] {
        assert!(Authority::new(issuer, None).is_ok());
    }
    for value in [
        "http://127.0.0.1.example:8080",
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

/// Only an identity service that could not answer is `Unavailable`: no connection, no
/// reply within the client timeout, or a 502-504 from its proxy. A 4xx, such as a 401
/// for bad client credentials, is `Rejected`. Any other answer that is not a usable reply
/// (its own 500, an oversized body, a reply cut off after it began, a body that is not
/// the expected JSON) is `Failed`.
#[tokio::test]
async fn only_an_unreachable_identity_service_is_unavailable() {
    enum Issuer {
        Answers(ResponseTemplate),
        CutsOffItsReply,
        RefusesConnection,
        PresentsAnUntrustedCertificate,
    }
    let oversized = "x".repeat(MAX_RESPONSE + 1);
    let mut misread = Vec::new();
    for (issuer, expected, case) in [
        (
            Issuer::Answers(ResponseTemplate::new(401)),
            Error::Rejected,
            "401",
        ),
        (
            Issuer::Answers(ResponseTemplate::new(400)),
            Error::Rejected,
            "400",
        ),
        (
            Issuer::Answers(ResponseTemplate::new(500)),
            Error::Failed,
            "500",
        ),
        (
            Issuer::Answers(ResponseTemplate::new(200).set_body_string(oversized)),
            Error::Failed,
            "an oversized body",
        ),
        (
            Issuer::Answers(ResponseTemplate::new(200).set_body_string("not json")),
            Error::Failed,
            "a body that is not JSON",
        ),
        (
            Issuer::Answers(ResponseTemplate::new(502)),
            Error::Unavailable,
            "502",
        ),
        (
            Issuer::Answers(ResponseTemplate::new(503)),
            Error::Unavailable,
            "503",
        ),
        (
            Issuer::Answers(ResponseTemplate::new(504)),
            Error::Unavailable,
            "504",
        ),
        (Issuer::CutsOffItsReply, Error::Failed, "a reply cut off"),
        // The client gives the issuer a fixed 5 seconds for the whole exchange, so this
        // case waits that out, as the broker's late-claim case does.
        (
            Issuer::Answers(ResponseTemplate::new(200).set_delay(Duration::from_secs(6))),
            Error::Unavailable,
            "no reply in time",
        ),
        (
            Issuer::RefusesConnection,
            Error::Unavailable,
            "connection refused",
        ),
        // A TLS failure is a misconfiguration, not an outage: waiting will not cure it.
        (
            Issuer::PresentsAnUntrustedCertificate,
            Error::InvalidTrust,
            "an untrusted certificate",
        ),
    ] {
        let (server, authority, _, _) = setup().await;
        let authority = match issuer {
            Issuer::Answers(response) => {
                Mock::given(method("POST"))
                    .and(path("/token"))
                    .respond_with(response)
                    .expect(1)
                    .mount(&server)
                    .await;
                authority
            }
            // Discovery's reply promises more body than it sends before the connection
            // closes.
            Issuer::CutsOffItsReply => {
                use std::io::{Read, Write};
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let issuer = format!("http://{}", listener.local_addr().unwrap());
                std::thread::spawn(move || {
                    let (mut socket, _) = listener.accept().unwrap();
                    let _ = socket.read(&mut [0; 4096]);
                    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{");
                });
                Authority::new(&issuer, None).unwrap()
            }
            // Nothing listens on port 1, and no server bound to port 0 is ever given it.
            Issuer::RefusesConnection => Authority::new("http://127.0.0.1:1", None).unwrap(),
            Issuer::PresentsAnUntrustedCertificate => {
                Authority::new(&untrusted_tls_issuer().await, None).unwrap()
            }
        };
        let principal = Principal::new(authority.issuer.clone(), "agent-123").unwrap();
        let error = authority
            .client_credentials(&principal, "system", &["system:call"], "client", "bad", 60)
            .await
            .err()
            .unwrap_or_else(|| panic!("{case}: the grant succeeded"));
        if error != expected {
            misread.push(format!("{case}: {error:?}"));
        }
    }
    assert!(misread.is_empty(), "{misread:#?}");
}

/// A 404 for the discovery document means nothing serves the issuer at its address, as
/// for a hosted tenant whose public route is not published: `NotServed`, which names the
/// route, not `Rejected`, which reads as refused credentials. No credential is sent. Any
/// other 4xx for discovery, and a 404 from the token endpoint, stay `Rejected`.
#[tokio::test]
async fn an_issuer_address_that_serves_no_discovery_document_is_not_served() {
    let grant = |authority: Authority| async move {
        let principal = Principal::new(authority.issuer.clone(), "agent-123").unwrap();
        authority
            .client_credentials(&principal, "system", &["system:call"], "client", "bad", 60)
            .await
            .err()
    };
    for (discovery, expected) in [(404, Error::NotServed), (403, Error::Rejected)] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(discovery))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let authority = Authority::new(&server.uri(), None).unwrap();
        assert_eq!(grant(authority).await, Some(expected), "{discovery}");
    }
    let (server, authority, _, _) = setup().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    assert_eq!(grant(authority).await, Some(Error::Rejected));
}

/// An issuer at `https://localhost` whose certificate no configured root signs.
async fn untrusted_tls_issuer() -> String {
    use tokio_rustls::rustls::{
        self,
        pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    };
    let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![leaf.cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(socket).await;
            });
        }
    });
    format!("https://localhost:{port}")
}

/// An issuer that stops answering after its metadata was read once keeps verifying
/// tokens with the keys it last published. An issuer that answers with a refusal does not.
#[tokio::test]
async fn cached_metadata_outlives_an_issuer_that_gives_no_answer() {
    let (server, authority, key, claims) = setup().await;
    let presented = token(&key, &claims);
    authority.verify(&presented, "system", 60).await.unwrap();
    let expire = |authority: &Authority| {
        let metadata = authority.metadata.clone();
        async move {
            let mut cached = metadata.lock().await;
            let entry = cached.as_mut().unwrap();
            entry.loaded = Instant::now().checked_sub(CACHE_TTL * 2).unwrap();
            entry.unanswered = None;
        }
    };

    // The issuer answers 503 to every refresh: no decision, so the cached keys stand.
    server.reset().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    expire(&authority).await;
    authority.verify(&presented, "system", 60).await.unwrap();
    // The next call inside the retry pause does not ask the issuer again.
    let asked = server.received_requests().await.unwrap().len();
    authority.verify(&presented, "system", 60).await.unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), asked);

    // Past the limit the cached keys are not used.
    {
        let mut cached = authority.metadata.lock().await;
        let entry = cached.as_mut().unwrap();
        entry.loaded = Instant::now().checked_sub(STALE_LIMIT * 2).unwrap();
        entry.unanswered = None;
    }
    assert!(matches!(
        authority.verify(&presented, "system", 60).await,
        Err(Error::Unavailable)
    ));

    // A refusal is an answer: the cached keys do not cover it.
    authority.metadata.lock().await.as_mut().unwrap().loaded = Instant::now();
    authority.verify(&presented, "system", 60).await.unwrap();
    server.reset().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    expire(&authority).await;
    assert!(matches!(
        authority.verify(&presented, "system", 60).await,
        Err(Error::Rejected)
    ));
}

/// Production (2026-11): the owner's pooled connection to the issuer was reset after the
/// request went out (`SendRequest`, `ConnectionReset`), and the call failed. One retry on a
/// fresh connection must hide a reset of a reused connection.
#[tokio::test]
async fn a_reset_reused_connection_is_retried_once() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::AsRawFd;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let (_, keys, _) = fixture();
    let discovery = json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys"),
        "token_endpoint":format!("{issuer}/token"),"introspection_endpoint":format!("{issuer}/introspect")})
    .to_string();
    let keys = serde_json::to_string(&keys).unwrap();
    std::thread::spawn(move || {
        let read_request = |reader: &mut BufReader<std::net::TcpStream>| {
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
        };
        let reply = |stream: &mut std::net::TcpStream, body: &str| {
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len()).unwrap();
        };
        // First connection: serve discovery, then reset the reused connection on the next request.
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        read_request(&mut reader);
        reply(&mut stream, &discovery);
        read_request(&mut reader);
        let linger = libc::linger {
            l_onoff: 1,
            l_linger: 0,
        };
        // SAFETY: a valid socket and a correctly sized `linger` value.
        unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_LINGER,
                std::ptr::from_ref(&linger).cast(),
                std::mem::size_of::<libc::linger>() as libc::socklen_t,
            );
        }
        drop(reader);
        drop(stream);
        // Second connection: the retry is served.
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        read_request(&mut reader);
        reply(&mut stream, &keys);
    });
    let authority = Authority::new(&issuer, None).unwrap();
    assert!(authority.load().await.is_ok());
}

/// While the identity service gives no answer, a recent active answer for the same token
/// and subject stands in; nothing else does.
#[tokio::test]
async fn a_recent_active_answer_rides_out_an_unanswered_issuer_and_nothing_else() {
    let (server, authority, key, claims) = setup().await;
    let access = token(&key, &claims);
    let verify = |authority: &Authority, access: &str| {
        let (authority, access) = (authority.clone(), access.to_owned());
        async move {
            authority
                .verify_active(&access, "system", 60, "client", "synthetic")
                .await
        }
    };
    // No answer yet for this token: an outage refuses it as unavailable.
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(matches!(
        verify(&authority, &access).await,
        Err(Error::Unavailable)
    ));
    // An active answer, then an outage: the answer stands in.
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"active":true,"sub":"agent-123"})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(verify(&authority, &access).await.is_ok());
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(504))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(verify(&authority, &access).await.is_ok(), "rides out a 504");
    // Another token of the same subject has no answer of its own.
    let mut other = claims.clone();
    other["jti"] = json!("another-token");
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(502))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(matches!(
        verify(&authority, &token(&key, &other)).await,
        Err(Error::Unavailable)
    ));
    // A negative answer refuses at once and is forgotten: a later outage refuses too.
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"active":false})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(matches!(
        verify(&authority, &access).await,
        Err(Error::InvalidToken)
    ));
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    assert!(matches!(
        verify(&authority, &access).await,
        Err(Error::Unavailable)
    ));
}

/// A rejection or an unusable answer is not an outage: no recent answer stands in for it.
#[tokio::test]
async fn a_refusal_from_the_identity_service_is_never_ridden_out() {
    for status in [401, 500] {
        let (server, authority, key, claims) = setup().await;
        let access = token(&key, &claims);
        Mock::given(method("POST"))
            .and(path("/introspect"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"active":true,"sub":"agent-123"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        authority
            .verify_active(&access, "system", 60, "client", "synthetic")
            .await
            .unwrap();
        Mock::given(method("POST"))
            .and(path("/introspect"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        assert!(
            authority
                .verify_active(&access, "system", 60, "client", "synthetic")
                .await
                .is_err(),
            "{status}"
        );
    }
}

#[test]
fn an_answer_stands_in_for_two_minutes_at_most() {
    assert_eq!(RIDE_THROUGH, Duration::from_secs(120));
    let authority = Authority::new("https://identity.example", None).unwrap();
    authority.remember_active([1; 32], "agent".into(), Instant::now());
    assert!(authority.recently_active(&[1; 32], "agent").is_some());
    assert!(
        authority
            .recently_active(&[1; 32], "someone-else")
            .is_none()
    );
    authority.introspected.lock().unwrap().insert(
        [2; 32],
        (
            Instant::now() - RIDE_THROUGH - Duration::from_secs(1),
            Some("agent".into()),
        ),
    );
    assert!(authority.recently_active(&[2; 32], "agent").is_none());
}

/// Jeremiah's conditions (decision 37008aac): with a recent pass remembered for the
/// token, each answer refuses and each outage rides through; a negative answer clears
/// the pass at once, so a later outage refuses too.
#[tokio::test]
async fn with_a_recent_pass_only_an_outage_rides_through() {
    enum After {
        Refuses { clears: bool },
        RidesThrough,
    }
    let cut_off = ResponseTemplate::new(200)
        .insert_header("content-length", "100")
        .set_body_raw("{\"active\":tr", "application/json");
    let cases = [
        (
            "500",
            ResponseTemplate::new(500),
            After::Refuses { clears: true },
        ),
        (
            "401 refusal",
            ResponseTemplate::new(401),
            After::Refuses { clears: true },
        ),
        (
            "inactive",
            ResponseTemplate::new(200).set_body_json(json!({"active":false})),
            After::Refuses { clears: true },
        ),
        (
            "wrong subject",
            ResponseTemplate::new(200).set_body_json(json!({"active":true,"sub":"another-agent"})),
            After::Refuses { clears: true },
        ),
        (
            "no subject",
            ResponseTemplate::new(200).set_body_json(json!({"active":true})),
            After::Refuses { clears: true },
        ),
        ("503", ResponseTemplate::new(503), After::RidesThrough),
        ("502", ResponseTemplate::new(502), After::RidesThrough),
        (
            "not JSON",
            ResponseTemplate::new(200).set_body_string("<html>restarting</html>"),
            After::RidesThrough,
        ),
        ("cut off", cut_off, After::RidesThrough),
    ];
    for (case, reply, after) in cases {
        let (server, authority, key, claims) = setup().await;
        let access = token(&key, &claims);
        let verify = || authority.verify_active(&access, "system", 60, "client", "synthetic");
        Mock::given(method("POST"))
            .and(path("/introspect"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"active":true,"sub":"agent-123"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        verify()
            .await
            .unwrap_or_else(|error| panic!("{case}: first pass {error:?}"));
        Mock::given(method("POST"))
            .and(path("/introspect"))
            .respond_with(reply)
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let result = verify().await;
        match after {
            After::RidesThrough => assert!(
                result.is_ok(),
                "{case} must ride through: {:?}",
                result.err()
            ),
            After::Refuses { clears } => {
                assert!(result.is_err(), "{case} must refuse");
                // Then an outage: a cleared pass refuses, a kept one rides through.
                Mock::given(method("POST"))
                    .and(path("/introspect"))
                    .respond_with(ResponseTemplate::new(503))
                    .mount(&server)
                    .await;
                assert_eq!(
                    verify().await.is_err(),
                    clears,
                    "{case}: after the answer, an outage"
                );
            }
        }
    }
}

/// A ride-through never extends the pass: the 120 seconds run from the last real answer.
/// Re-arming the pass when it stands in makes the second outage call pass.
#[tokio::test]
async fn a_ride_through_never_extends_the_pass() {
    let (server, authority, key, claims) = setup().await;
    let access = token(&key, &claims);
    let digest = {
        let mut digest = [0u8; 32];
        digest.copy_from_slice(
            ring::digest::digest(&ring::digest::SHA256, access.as_bytes()).as_ref(),
        );
        digest
    };
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    authority.introspected.lock().unwrap().insert(
        digest,
        (
            Instant::now() - RIDE_THROUGH + Duration::from_millis(500),
            Some("agent-123".into()),
        ),
    );
    let verify = || authority.verify_active(&access, "system", 60, "client", "synthetic");
    assert!(
        verify().await.is_ok(),
        "rides through on a pass from just under 120 s ago"
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        matches!(verify().await, Err(Error::Unavailable)),
        "the 120 seconds end at the last real answer"
    );
}

/// An active answer to a question asked before a refusal never brings the pass back.
#[test]
fn a_late_active_answer_does_not_outrun_a_refusal() {
    let authority = Authority::new("https://identity.example", None).unwrap();
    let asked = Instant::now();
    authority.forget_active([3; 32]);
    authority.remember_active([3; 32], "agent".into(), asked);
    assert!(authority.recently_active(&[3; 32], "agent").is_none());
    // A question asked after the refusal does count.
    authority.remember_active([3; 32], "agent".into(), Instant::now());
    assert!(authority.recently_active(&[3; 32], "agent").is_some());
}
