use super::*;
use axum::{Router, body::Body, http::HeaderMap, response::Response, routing::get};

fn overview() -> Value {
    json!({
        "available":true,"policy":"automatic","observedAt":"2026-11-06T03:04:05Z",
        "tracks":wire::Track::ALL.map(|id| json!({
            "id":id,"digest":"a".repeat(64),"releaseId":"r123","generation":2,
            "components":[{"id":"studio","version":"v2","sourceCommit":"c".repeat(40),
                "artifacts":[{"target":"local-linux-x86_64","sha256":"b".repeat(64),
                "version":"v1","sourceCommit":"d".repeat(40),"credential":"secret"}]}],
            "targets":["local-linux-x86_64"],"featureFlags":{},"internalUri":"private"
        })),
        "candidates":[{"id":"b".repeat(64),"source":"early-release",
            "destination":"general-release","state":"pending","reason":"Waiting for publication"}],
        "history":[],"token":"must not reach the browser"
    })
}

fn token() -> String {
    "track-fixture-credential-".repeat(2)
}

async fn fixture(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, task)
}

#[test]
fn connection_requires_dedicated_complete_configuration() {
    assert!(Client::from_parts(None, None).unwrap().is_none());
    assert!(Client::from_parts(Some("https://example.test"), None).is_err());
    assert!(Client::from_parts(None, Some(&token())).is_err());
    for endpoint in [
        "file:///private/releases",
        "https://secret@example.test",
        "https://example.test?token=secret",
        "https://example.test#private",
    ] {
        assert!(Client::from_parts(Some(endpoint), Some(&token())).is_err());
    }
    assert!(Client::from_parts(Some("https://example.test"), Some("short")).is_err());
    assert!(
        Client::from_parts(
            Some("https://example.test"),
            Some(&format!("{}\n", token()))
        )
        .is_err()
    );
    let client = Client::from_parts(Some("https://example.test/private/"), Some(&token()))
        .unwrap()
        .unwrap();
    assert_eq!(
        client.endpoint.as_str(),
        "https://example.test/private/v1/system/releases"
    );
}

#[tokio::test]
async fn reads_use_system_token_and_project_only_public_fields() {
    let app = Router::new().route(
        "/v1/system/releases",
        get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], format!("Bearer {}", token()));
            Json(overview())
        }),
    );
    let (endpoint, task) = fixture(app).await;
    let client = Client::from_parts(Some(&endpoint), Some(&token()))
        .unwrap()
        .unwrap();
    let value = serde_json::to_value(client.read(None).await.unwrap()).unwrap();
    task.abort();
    assert_eq!(value["policy"], "automatic");
    assert_eq!(
        value["tracks"][0]["components"][0]["artifacts"][0]["version"],
        "v1"
    );
    assert_eq!(
        value["tracks"][0]["components"][0]["artifacts"][0]["sourceCommit"],
        "d".repeat(40)
    );
    assert!(value.get("token").is_none());
    assert!(value["tracks"][0].get("internalUri").is_none());
    assert!(
        value["tracks"][0]["components"][0]["artifacts"][0]
            .get("credential")
            .is_none()
    );
}

#[tokio::test]
async fn rejects_wrong_candidate_and_unbounded_or_invalid_backend_responses() {
    let app = Router::new()
        .route(
            "/v1/system/releases/candidates/{digest}",
            get(|| async { Json(overview()) }),
        )
        .route(
            "/history/v1/system/releases/candidates/{digest}",
            get(|| async {
                let mut value = overview();
                value["history"] = value["candidates"].take();
                value["candidates"] = json!([]);
                Json(value)
            }),
        )
        .route(
            "/large/v1/system/releases",
            get(|| async {
                Response::builder()
                    .body(Body::from(" ".repeat(MAX_RESPONSE + 1)))
                    .unwrap()
            }),
        )
        .route(
            "/invalid/v1/system/releases",
            get(|| async {
                let mut value = overview();
                value["tracks"][1]["id"] = value["tracks"][0]["id"].clone();
                Json(value)
            }),
        )
        .route(
            "/error/v1/system/releases",
            get(|| async {
                (
                    reqwest::StatusCode::INTERNAL_SERVER_ERROR,
                    "private upstream token details",
                )
            }),
        );
    let (endpoint, task) = fixture(app).await;
    let client = Client::from_parts(Some(&endpoint), Some(&token()))
        .unwrap()
        .unwrap();
    assert!(client.read(Some(&"b".repeat(64))).await.is_ok());
    assert!(client.read(Some(&"c".repeat(64))).await.is_err());
    assert!(matches!(
        client.read(Some("../private")).await,
        Err(AppError::NotFound)
    ));
    let history = Client::from_parts(Some(&format!("{endpoint}/history")), Some(&token()))
        .unwrap()
        .unwrap();
    assert!(history.read(Some(&"b".repeat(64))).await.is_ok());
    for suffix in ["large", "invalid", "error"] {
        let client = Client::from_parts(Some(&format!("{endpoint}/{suffix}")), Some(&token()))
            .unwrap()
            .unwrap();
        let error = client.read(None).await.err().unwrap();
        assert!(matches!(error, AppError::Unavailable(_)));
        assert!(!error.to_string().contains("private"));
    }
    task.abort();
}

#[tokio::test]
async fn never_follows_upstream_redirects_or_hangs_on_a_slow_body() {
    let app = Router::new()
        .route(
            "/v1/system/releases",
            get(|| async {
                (
                    reqwest::StatusCode::TEMPORARY_REDIRECT,
                    [("location", "/secret")],
                )
            }),
        )
        .route(
            "/slow/v1/system/releases",
            get(|| async {
                Response::builder()
                    .body(Body::from_stream(futures::stream::pending::<
                        Result<Vec<u8>, std::io::Error>,
                    >()))
                    .unwrap()
            }),
        );
    let (endpoint, task) = fixture(app).await;
    let client = Client::from_parts(Some(&endpoint), Some(&token()))
        .unwrap()
        .unwrap();
    assert!(client.read(None).await.is_err());
    let mut slow = Client::from_parts(Some(&format!("{endpoint}/slow")), Some(&token()))
        .unwrap()
        .unwrap();
    slow.http = HttpClient::builder()
        .timeout(Duration::from_millis(50))
        .build()
        .unwrap();
    assert!(matches!(
        slow.read(None).await,
        Err(AppError::Unavailable(_))
    ));
    task.abort();
}

#[test]
fn local_snapshot_reports_installed_not_requested_track() {
    let status = wire::Status {
        track: wire::Track::DeveloperPreview,
        installed_track: Some(wire::Track::GeneralRelease),
        manifest_digest: Some("a".repeat(64)),
        installed: Some(json!({"release_id":"r1","private":"not public"})),
        ..Default::default()
    };
    assert_eq!(
        installed(Some(&status)),
        json!({
            "track":"general-release","releaseId":"r1","manifestDigest":"a".repeat(64)
        })
    );
    assert_eq!(
        installed(Some(&wire::Status {
            installed_track: None,
            ..status
        })),
        Value::Null
    );
    assert_eq!(installed(None), Value::Null);
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_project_admin_cannot_read_system_release_tracks() -> anyhow::Result<()> {
    use std::sync::Arc;
    use uuid::Uuid;
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let scratch = studio_db::test_util::TestSchema::create("system_tracks", 4).await?;
    let pool = scratch.pool();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "track-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
            design_index_organizations: vec![],
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let user = CurrentUser {
        user_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
    };
    let external = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Project owner')")
        .bind(user.user_id)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,'track-user')",
    )
    .bind(external)
    .bind(user.user_id)
    .bind(identity.issuer())
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO browser_sessions(id,user_id,identity_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'track-session','csrf','oidc',now()+interval '1 hour')")
        .bind(user.session_id).bind(user.user_id).bind(external).execute(&pool).await?;
    let mut tx = pool.begin().await?;
    state
        .authz
        .bootstrap_org_in_tx(&mut tx, user.user_id)
        .await?;
    tx.commit().await?;
    assert!(matches!(
        super::overview(State(state.clone()), user).await,
        Err(AppError::Forbidden)
    ));
    let user = CurrentUser {
        user_id: user.user_id,
        session_id: user.session_id,
    };
    assert!(matches!(
        candidate(State(state.clone()), user, Path("a".repeat(64))).await,
        Err(AppError::Forbidden)
    ));
    scratch.drop().await?;
    Ok(())
}
