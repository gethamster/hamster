use super::*;
use axum::{
    Router,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use serde_json::json;

const CLAUDE_CODE: &str = "https://claude.ai/oauth/claude-code-client-metadata";
/// The live documents, fetched verbatim on 2026-11-11.
const CLAUDE_CODE_DOCUMENT: &str = r#"{"client_id":"https://claude.ai/oauth/claude-code-client-metadata","client_name":"Claude Code","client_uri":"https://claude.ai","redirect_uris":["http://localhost/callback","http://127.0.0.1/callback"],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}"#;
const CLAUDE_DOCUMENT: &str = r#"{"client_id":"https://claude.ai/oauth/mcp-oauth-client-metadata","client_name":"Claude","client_uri":"https://claude.ai","redirect_uris":["https://claude.ai/api/mcp/auth_callback"],"grant_types":["authorization_code","refresh_token","urn:ietf:params:oauth:grant-type:jwt-bearer"],"response_types":["code"],"token_endpoint_auth_method":"none"}"#;

#[test]
fn document_urls_must_be_canonical_public_https() {
    for bad in [
        "http://agent.example.com/client.json",
        "https://user:pw@agent.example.com/client.json",
        "https://agent.example.com/client.json#x",
        "https://agent.example.com/",
        "https://agent.example.com",
        "https://Agent.example.com/client.json",
        "https://agent.example.com/a/../client.json",
        "https://localhost/client.json",
        "https://studio.localhost/client.json",
        "https://10.0.0.1/client.json",
        "https://127.0.0.1/client.json",
        "https://169.254.169.254/latest/meta-data",
        "https://100.64.0.1/client.json",
        "https://[::1]/client.json",
        "https://[fc00::1]/client.json",
        "https://[::ffff:10.0.0.1]/client.json",
        "not a url",
    ] {
        assert!(metadata_url(bad).is_err(), "{bad}");
    }
    let long = format!("https://agent.example.com/{}", "a".repeat(MAX_CLIENT_ID));
    assert_eq!(
        metadata_url(&long).unwrap_err(),
        Refusal("its URL is longer than 512 characters")
    );
    assert!(metadata_url(CLAUDE_CODE).is_ok());
    assert!(metadata_url("https://8.8.8.8/client.json").is_ok());
}

#[test]
fn only_globally_routable_addresses_are_public() {
    for private in [
        "10.0.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.168.1.1",
        "100.64.0.1",
        "0.0.0.0",
        "255.255.255.255",
        "::1",
        "::",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "64:ff9b::a00:1",
        "2002::1",
        "2001:db8::1",
    ] {
        let ip: IpAddr = private.parse().unwrap();
        assert!(!public_address(ip), "{private}");
    }
    for public in ["1.1.1.1", "8.8.8.8", "2606:4700::1111"] {
        let ip: IpAddr = public.parse().unwrap();
        assert!(public_address(ip), "{public}");
    }
}

#[tokio::test]
async fn a_host_that_resolves_to_a_private_address_is_not_fetched() {
    // `metadata_url` refuses this name first; the fetch checks resolved addresses on its own.
    let url = Url::parse("https://localhost/client.json").unwrap();
    assert_eq!(
        fetch(&url).await.unwrap_err(),
        Refusal("its host does not resolve only to public addresses")
    );
}

#[test]
fn live_documents_are_accepted() {
    let document: Value = serde_json::from_str(CLAUDE_CODE_DOCUMENT).unwrap();
    let (name, redirect_uris) = validate(CLAUDE_CODE, &document).unwrap();
    assert_eq!(name, "Claude Code");
    assert_eq!(
        redirect_uris,
        ["http://127.0.0.1/callback", "http://localhost/callback"]
    );
    let id = "https://claude.ai/oauth/mcp-oauth-client-metadata";
    let document: Value = serde_json::from_str(CLAUDE_DOCUMENT).unwrap();
    assert_eq!(validate(id, &document).unwrap().0, "Claude");
}

#[test]
fn documents_are_validated_against_their_url() {
    let id = "https://agent.example.com/client.json";
    let base = json!({"client_id":id,"client_name":"Agent","redirect_uris":["https://agent.example.com/cb"]});
    assert!(validate(id, &base).is_ok());
    let refused = |change: &dyn Fn(&mut Value)| {
        let mut document = base.clone();
        change(&mut document);
        validate(id, &document).unwrap_err().0
    };
    assert_eq!(
        refused(&|d| d["client_id"] = json!("https://agent.example.com/other.json")),
        "its client_id is not its own URL"
    );
    assert_eq!(
        refused(&|d| d["client_secret"] = json!("s")),
        "it contains a client_secret"
    );
    assert_eq!(
        refused(&|d| d["token_endpoint_auth_method"] = json!("private_key_jwt")),
        "it does not allow a public client without a secret"
    );
    assert_eq!(
        refused(&|d| d["grant_types"] = json!(["client_credentials"])),
        "its grant_types do not include authorization_code"
    );
    assert_eq!(
        refused(&|d| d["response_types"] = json!(["token"])),
        "its response_types do not include code"
    );
    for redirects in [
        json!([]),
        json!(["javascript:alert(1)"]),
        json!(["http://agent.example.com/cb"]),
        json!(["cursor://anysphere.cursor-retrieval/oauth"]),
        json!(["https://agent.example.com/cb#x"]),
    ] {
        assert!(
            refused(&|d| d["redirect_uris"] = redirects.clone()).starts_with("its redirect_uris"),
            "{redirects}"
        );
    }
    assert_eq!(
        refused(&|d| d["redirect_uris"] = json!("https://agent.example.com/cb")),
        "it is not valid client metadata"
    );
    // ChatGPT prefers private_key_jwt but also supports none.
    let mut both = base.clone();
    both["token_endpoint_auth_method"] = json!("private_key_jwt");
    both["token_endpoint_auth_methods_supported"] = json!(["none", "private_key_jwt"]);
    assert!(validate(id, &both).is_ok());
    // Without a usable name, the publisher's host names the client.
    let mut unnamed = base.clone();
    unnamed["client_name"] = json!(" \n ");
    assert_eq!(validate(id, &unnamed).unwrap().0, "agent.example.com");
}

#[test]
fn a_document_redirect_must_be_listed_and_only_loopback_ignores_the_port() {
    let document = client(
        CLAUDE_CODE,
        "Claude Code".into(),
        vec![
            "http://localhost/callback".into(),
            "https://agent.example.com/cb".into(),
        ],
    );
    assert!(document.verified);
    assert_eq!(document.publisher.as_deref(), Some("claude.ai"));
    assert!(document.allows_redirect("http://localhost/callback"));
    assert!(document.allows_redirect("http://localhost:53124/callback"));
    assert!(document.allows_redirect("https://agent.example.com/cb"));
    for unlisted in [
        "http://localhost:53124/other",
        "http://localhost:53124/callback?x=1",
        "http://127.0.0.1:53124/callback",
        "https://localhost/callback",
        "https://agent.example.com:8443/cb",
        "https://agent.example.com/cb2",
        "https://attacker.example/cb",
    ] {
        assert!(!document.allows_redirect(unlisted), "{unlisted}");
    }
    // A self-registered client keeps exact matching.
    let registered = registration::Client {
        publisher: None,
        verified: false,
        client_id: "dcr_x".into(),
        ..document
    };
    assert!(registered.allows_redirect("http://localhost/callback"));
    assert!(!registered.allows_redirect("http://localhost:53124/callback"));
}

#[test]
fn a_refusal_tells_the_member_what_to_do() {
    let error: AppError = Refusal("it is not JSON").into();
    assert_eq!(
        error.to_string(),
        "Studio cannot use this agent's client metadata document: it is not JSON. Start again from the agent."
    );
}

async fn serve() -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let document = CLAUDE_CODE_DOCUMENT;
    let app = Router::new()
        .route(
            "/ok",
            get(move || async move {
                (
                    [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
                    document,
                )
            }),
        )
        .route(
            "/html",
            get(move || async move { ([(header::CONTENT_TYPE, "text/html")], document) }),
        )
        .route("/untyped", get(move || async move { document }))
        .route(
            "/large",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    format!(r#"{{"pad":"{}"}}"#, "a".repeat(MAX_DOCUMENT_BYTES)),
                )
            }),
        )
        .route(
            "/streamed",
            get(|| async {
                let chunks = (0..8).map(|_| Ok::<_, std::io::Error>(vec![b' '; 1024]));
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    axum::body::Body::from_stream(futures::stream::iter(chunks)),
                )
            }),
        )
        .route(
            "/moved",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/ok")]).into_response() }),
        )
        .route(
            "/array",
            get(|| async { ([(header::CONTENT_TYPE, "application/json")], "[]") }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(format!("http://{address}"))
}

#[tokio::test]
async fn downloads_are_bounded_typed_json_objects() -> anyhow::Result<()> {
    let base = serve().await?;
    let client = client_builder().build()?;
    let get = |path: &str| download(&client, Url::parse(&format!("{base}{path}")).unwrap());
    assert_eq!(get("/ok").await.unwrap()["client_name"], "Claude Code");
    for (path, reason) in [
        ("/html", "it is not served as application/json"),
        ("/untyped", "it is not served as application/json"),
        ("/large", "it is larger than 5 KiB"),
        ("/streamed", "it is larger than 5 KiB"),
        ("/moved", "its URL did not answer 200 OK"),
        ("/missing", "its URL did not answer 200 OK"),
        ("/array", "it is not a JSON object"),
    ] {
        assert_eq!(get(path).await.unwrap_err(), Refusal(reason), "{path}");
    }
    Ok(())
}
