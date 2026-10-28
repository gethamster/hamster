use super::config::{Config, Context, confined_path};

#[test]
fn transport_requires_tls_and_an_origin_without_credentials() {
    let mut config = Config::fixture();
    config.endpoint = "http://sandbox-access.private".into();
    assert!(config.validate().is_err());
    config.endpoint = "https://user:password@sandbox-access.private".into();
    assert!(config.validate().is_err());
    config.endpoint = "https://sandbox-access.private/v1".into();
    assert!(config.validate().is_err());
    config.endpoint = "http://127.0.0.1:8080".into();
    assert!(config.validate().is_ok());
}

#[test]
fn identity_and_policy_cannot_be_omitted_or_widened() {
    let valid = serde_json::json!({"networkPolicy":"deny-all","identity": {
      "actor_id":"00000000-0000-4000-8000-000000000001",
      "organization_id":"00000000-0000-4000-8000-000000000002",
      "conversation_id":"00000000-0000-4000-8000-000000000003",
      "project_id":"chief"
    }});
    assert!(Context::parse(&valid).is_ok());
    let mut widened = valid.clone();
    widened["networkPolicy"] = "allow-all".into();
    assert!(Context::parse(&widened).is_err());
    let mut missing = valid;
    missing["identity"]["actor_id"] = serde_json::Value::Null;
    assert!(Context::parse(&missing).is_err());
}

#[test]
fn workspace_paths_are_confined_without_silent_normalization() {
    assert_eq!(
        confined_path("src/main.rs").unwrap(),
        "/sandbox/src/main.rs"
    );
    assert_eq!(confined_path("/sandbox/a").unwrap(), "/sandbox/a");
    for invalid in [
        "../secret",
        "/etc/passwd",
        "/sandbox/../x",
        "/sandboxish/x",
        "a\\b",
        "a\0b",
    ] {
        assert!(confined_path(invalid).is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn anonymous_session_cannot_start_remote_work() {
    use adam::InternalSandboxSession;
    let remote = super::session::Remote::new(
        std::sync::Arc::new(Config::fixture()),
        "sandbox".into(),
        None,
    );
    let result = remote
        .spawn(adam::SandboxSpawnOptions {
            cmd: "true".into(),
            ..Default::default()
        })
        .await;
    assert!(result.is_err());
    assert!(remote.id().await.is_err());
}

#[tokio::test]
async fn cancellation_precedes_any_reconnect_or_resume() {
    use adam::InternalSandboxSession;
    let remote = super::session::Remote::new(
        std::sync::Arc::new(Config::fixture()),
        "sandbox".into(),
        None,
    );
    let token = adam::CancelToken::new();
    token.cancel();
    let result = remote
        .spawn(adam::SandboxSpawnOptions {
            cmd: "true".into(),
            abort: Some(token),
            ..Default::default()
        })
        .await;
    match result {
        Ok(_) => panic!("cancelled command must not start"),
        Err(error) => assert!(error.to_string().contains("cancelled")),
    }
}

#[path = "live_tests.rs"]
mod live_tests;
