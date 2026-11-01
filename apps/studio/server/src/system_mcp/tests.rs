use super::*;
use axum::body::Body;
use serde_json::Value;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:18420";
const MODERN_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"claude-code","version":"2"}}"#;

async fn state() -> anyhow::Result<AppState> {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    Ok(AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool,
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:18420".parse()?,
            database_url: "unused".into(),
            public_origin: ORIGIN.into(),
            web_dir: "/nonexistent".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "system-mcp".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    })
}

async fn app() -> anyhow::Result<Router> {
    let state = state().await?;
    Ok(router(state.clone()).with_state(state))
}

fn post(body: &str, headers: &[(&str, &str)]) -> Request {
    let mut request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost:18420")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Body::from(body.to_owned())).unwrap()
}

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"claude-code","version":"2"}}}"#;

/// The SDK service without authentication, to check protocol handling without a database.
async fn exchange(body: &str, headers: &[(&str, &str)]) -> anyhow::Result<(StatusCode, Value)> {
    let response = Router::new()
        .route_service("/mcp", service(state().await?))
        .oneshot(post(body, headers))
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn www_authenticate(response: &Response) -> &str {
    response.headers()[header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap()
}

#[test]
fn challenge_points_clients_at_the_origin_metadata() {
    assert_eq!(
        challenge("https://acme.tryhamster.dev/", false),
        "Bearer resource_metadata=\"https://acme.tryhamster.dev/.well-known/oauth-protected-resource/mcp\", scope=\"system:access\""
    );
    assert!(challenge("https://acme.tryhamster.dev", true).ends_with("error=\"invalid_token\""));
}

#[tokio::test]
async fn requests_without_a_valid_token_are_challenged() -> anyhow::Result<()> {
    let app = app().await?;
    let missing = app.clone().oneshot(post(INITIALIZE, &[])).await?;
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(www_authenticate(&missing), challenge(ORIGIN, false));
    // A malformed token is refused before any lookup.
    let invalid = app
        .oneshot(post(INITIALIZE, &[("authorization", "Bearer not-a-token")]))
        .await?;
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(www_authenticate(&invalid), challenge(ORIGIN, true));
    Ok(())
}

#[tokio::test]
async fn foreign_browser_origins_and_streams_are_refused() -> anyhow::Result<()> {
    let app = app().await?;
    let foreign = app
        .clone()
        .oneshot(post(INITIALIZE, &[("origin", "http://evil.example")]))
        .await?;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    // Studio's own origin passes to authentication.
    let own = app
        .clone()
        .oneshot(post(INITIALIZE, &[("origin", ORIGIN)]))
        .await?;
    assert_eq!(own.status(), StatusCode::UNAUTHORIZED);
    for method in ["GET", "DELETE"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/mcp")
                    .header("host", "localhost:18420")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn metadata_names_the_resource_and_issuer() -> anyhow::Result<()> {
    for path in [METADATA_PATH, ROOT_METADATA_PATH] {
        let response = app()
            .await?
            .oneshot(Request::builder().uri(path).body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = axum::body::to_bytes(response.into_body(), 4096).await?;
        let metadata: Value = serde_json::from_slice(&body)?;
        assert_eq!(metadata["resource"], format!("{ORIGIN}/mcp"));
        assert_eq!(metadata["authorization_servers"], json!([ORIGIN]));
    }
    Ok(())
}

#[tokio::test]
async fn connection_era_handshake_names_system_and_its_tools() -> anyhow::Result<()> {
    let (status, body) = exchange(INITIALIZE, &[]).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = &body["result"];
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["serverInfo"]["name"], "System");
    assert_eq!(result["instructions"], server::INSTRUCTIONS);
    assert!(result["capabilities"]["tools"].is_object());

    let headers = [("mcp-protocol-version", "2025-06-18")];
    let (status, _) = exchange(
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        &headers,
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (_, list) = exchange(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        &headers,
    )
    .await?;
    let listed = list["result"]["tools"].as_array().unwrap();
    assert_eq!(listed.len(), tools::definitions().len());
    assert_eq!(listed.len(), 19);
    for (listed, expected) in listed.iter().zip(tools::definitions()) {
        assert_eq!(listed["name"], expected["name"]);
        assert_eq!(listed["description"], expected["description"]);
        assert_eq!(listed["inputSchema"], expected["inputSchema"]);
        assert_eq!(listed["annotations"], expected["annotations"]);
    }
    let (_, ping) = exchange(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#, &headers).await?;
    assert_eq!(ping["result"], json!({}));
    let (_, unknown) = exchange(
        r#"{"jsonrpc":"2.0","id":4,"method":"nothing/here"}"#,
        &headers,
    )
    .await?;
    assert_eq!(unknown["error"]["code"], -32601);
    let (_, tool) = exchange(
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"agent_start","arguments":{}}}"#,
        &headers,
    )
    .await?;
    assert_eq!(tool["error"]["code"], -32602);
    Ok(())
}

#[tokio::test]
async fn modern_discovery_is_accepted() -> anyhow::Result<()> {
    let (status, body) = exchange(
        &format!(
            r#"{{"jsonrpc":"2.0","id":"d","method":"server/discover","params":{{{MODERN_META}}}}}"#
        ),
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "server/discover"),
        ],
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = &body["result"];
    assert!(
        result["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28")),
        "{body}"
    );
    assert_eq!(result["instructions"], server::INSTRUCTIONS);
    Ok(())
}
