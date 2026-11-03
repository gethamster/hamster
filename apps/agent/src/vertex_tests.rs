use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

const ACCOUNT: &str = "test-vertex@system-test.iam.gserviceaccount.com";
fn target() -> Target {
    Target::parse("system-test", "global", ACCOUNT).unwrap()
}
fn source(server: &MockServer) -> Source {
    Source::for_test(target(), format!("{}/", server.uri()))
}
fn descriptor() -> adam::ModelInstance {
    adam::ModelInstance {
        provider: "google.vertex.chat".into(),
        model_id: VERTEX_MODEL.into(),
        base_url: None,
        api_key_env: None,
        api: Some(adam::ModelApi::Gemini),
        provider_options: None,
    }
}
#[test]
fn native_vertex_target_is_operator_bound_and_cannot_be_changed_by_the_model_descriptor() {
    assert!(validate_instance(&descriptor()).is_ok());
    assert_eq!(
        target().base_url(),
        "https://aiplatform.googleapis.com/v1/projects/system-test/locations/global/publishers/google"
    );
    for change in ["model", "endpoint", "provider", "key", "api", "options"] {
        let mut invalid = descriptor();
        match change {
            "model" => invalid.model_id = "gemini-other".into(),
            "endpoint" => invalid.base_url = Some("https://other.invalid".into()),
            "provider" => invalid.provider = "google".into(),
            "key" => invalid.api_key_env = Some("GOOGLE_VERTEX_ACCESS_TOKEN".into()),
            "api" => invalid.api = Some(adam::ModelApi::ChatCompletions),
            _ => invalid.provider_options = Some(Default::default()),
        }
        assert!(validate_instance(&invalid).is_err(), "{change}");
    }
    for (project, location, account) in [
        ("../other", "global", ACCOUNT),
        ("system-test", "global/../x", ACCOUNT),
        ("system-test", "https://evil.invalid", ACCOUNT),
        (
            "system-test",
            "global",
            "other@other-project.iam.gserviceaccount.com",
        ),
    ] {
        assert!(Target::parse(project, location, account).is_err());
    }
}
#[test]
fn runtime_requires_openshell_and_native_budgets_without_borrowing_other_credentials() {
    let valid = std::collections::BTreeMap::from([
        ("SYSTEM_AGENT_SANDBOX_BACKEND", "openshell".to_owned()),
        ("SYSTEM_AGENT_NATIVE_BUDGETS", "1".to_owned()),
        (
            "GOOGLE_APPLICATION_CREDENTIALS",
            "/unrelated/adc.json".to_owned(),
        ),
        ("OPENAI_API_KEY", "synthetic-unrelated-key".to_owned()),
    ]);
    assert!(validate_environment(|name| valid.get(name).cloned()).is_ok());
    for (key, value) in [
        ("SYSTEM_AGENT_SANDBOX_BACKEND", "process"),
        ("SYSTEM_AGENT_NATIVE_BUDGETS", "0"),
    ] {
        let mut invalid = valid.clone();
        invalid.insert(key, value.into());
        assert!(validate_environment(|name| invalid.get(name).cloned()).is_err());
    }
}
async fn metadata_value(server: &MockServer, key: &str, value: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/{ACCOUNT}/{key}")))
        .and(header("Metadata-Flavor", "Google"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Metadata-Flavor", "Google")
                .set_body_string(value),
        )
        .mount(server)
        .await;
}
async fn identity(server: &MockServer, email: &str, scopes: &str) {
    metadata_value(server, "email", email).await;
    metadata_value(server, "scopes", scopes).await;
}
#[tokio::test]
async fn every_send_reads_current_metadata_oauth_access_instead_of_cached_or_static_tokens() {
    let server = MockServer::start().await;
    identity(&server, ACCOUNT, CLOUD_PLATFORM_SCOPE).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    Mock::given(method("GET")).and(path(format!("/{ACCOUNT}/token"))).and(header("Metadata-Flavor", "Google"))
        .respond_with(move |_: &wiremock::Request| {
            let next = count.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(200).insert_header("Metadata-Flavor", "Google")
                .set_body_json(json!({"access_token":format!("fixture-access-{next}"),"expires_in":3599,"token_type":"Bearer"}))
        }).mount(&server).await;
    let source = source(&server);
    let first = source.resolve(None, None).await.unwrap();
    assert_eq!(first.token, "fixture-access-1");
    assert_eq!(first.kind, CredentialKind::Oauth);
    assert!(!format!("{first:?}").contains(&first.token));
    assert_eq!(
        source.resolve(None, None).await.unwrap().token,
        "fixture-access-2"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(!source.retry_unauthorized(&first));
}
#[tokio::test]
async fn wrong_principal_or_scope_fails_before_metadata_token_lookup() {
    for (email, scopes) in [
        (
            "other@system-test.iam.gserviceaccount.com",
            CLOUD_PLATFORM_SCOPE,
        ),
        (ACCOUNT, "https://www.googleapis.com/auth/userinfo.email"),
    ] {
        let server = MockServer::start().await;
        identity(&server, email, scopes).await;
        assert!(source(&server).resolve(None, None).await.is_err());
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|request| !request.url.path().ends_with("/token"))
        );
    }
}
#[tokio::test]
async fn invalid_expiry_and_token_shape_fail_without_disclosing_response_bodies() {
    for value in [
        json!({"access_token":"synthetic-private-token","expires_in":0,"token_type":"Bearer"}),
        json!({"access_token":"synthetic-private-token","expires_in":3601,"token_type":"Bearer"}),
        json!({"access_token":"synthetic-private-token","expires_in":3599,"token_type":"Basic"}),
        json!({"access_token":"synthetic private token","expires_in":3599,"token_type":"Bearer"}),
        json!({"access_token":"","expires_in":3599,"token_type":"Bearer"}),
    ] {
        let server = MockServer::start().await;
        identity(&server, ACCOUNT, CLOUD_PLATFORM_SCOPE).await;
        metadata_value(&server, "token", &value.to_string()).await;
        let error = source(&server)
            .resolve(None, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("metadata"));
        assert!(!error.contains("synthetic"));
    }
}
#[tokio::test]
async fn redirects_missing_metadata_header_and_oversize_bodies_are_rejected() {
    let receiver = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&receiver)
        .await;
    for response in [
        ResponseTemplate::new(302).insert_header("Location", receiver.uri()),
        ResponseTemplate::new(200).set_body_string(ACCOUNT),
        ResponseTemplate::new(200)
            .insert_header("Metadata-Flavor", "Google")
            .set_body_string("x".repeat(32769)),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{ACCOUNT}/email")))
            .respond_with(response)
            .mount(&server)
            .await;
        assert!(source(&server).resolve(None, None).await.is_err());
    }
}
#[tokio::test]
async fn cancellation_stops_metadata_io_without_credential_fallback() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(30)))
        .mount(&server)
        .await;
    let source = source(&server);
    let abort = CancelToken::new();
    abort.cancel();
    assert!(matches!(
        source.resolve(None, Some(&abort)).await,
        Err(ModelError::Aborted)
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
    let abort = CancelToken::new();
    let call = source.resolve(None, Some(&abort));
    tokio::pin!(call);
    tokio::select! { _ = &mut call => panic!("Delayed metadata request completed"), _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {} }
    abort.cancel();
    assert!(matches!(call.await, Err(ModelError::Aborted)));
}

#[test]
fn metadata_and_inference_transport_ignore_proxy_environment_and_redirects() {
    if std::env::var("VERTEX_METADATA_PROXY_TEST").as_deref() == Ok("1") {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let server = MockServer::start().await;
            identity(&server, ACCOUNT, CLOUD_PLATFORM_SCOPE).await;
            metadata_value(
                &server,
                "token",
                &json!({"access_token":"fixture-direct","expires_in":3599,"token_type":"Bearer"})
                    .to_string(),
            )
            .await;
            assert_eq!(
                source(&server).resolve(None, None).await.unwrap().token,
                "fixture-direct"
            );
            let inference = MockServer::start().await;
            Mock::given(method("POST"))
                .and(header("authorization", "Bearer fixture-direct"))
                .and(path("/models/gemini-4-argon:generateContent"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "candidates":[{"content":{"role":"model","parts":[{"text":"fixture"}]},"finishReason":"STOP"}],
                    "usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":1,"totalTokenCount":3}
                })))
                .expect(1)
                .mount(&inference).await;
            let model = native_model(&inference.uri(), Arc::new(source(&server))).unwrap();
            let request = || adam::model::ModelRequest::new(vec![adam_protocol::ModelMessage::user_text("private fixture")]);
            assert!(model.generate_nonstream(request()).await.is_ok());
            let redirect = MockServer::start().await;
            let foreign = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(307).insert_header("location",foreign.uri()))
                .mount(&redirect).await;
            let model = native_model(&redirect.uri(), Arc::new(source(&server))).unwrap();
            assert_eq!(model.generate_nonstream(request()).await.unwrap_err().status_code(), Some(307));
            assert!(foreign.received_requests().await.unwrap().is_empty());
        });
        return;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "vertex::tests::metadata_and_inference_transport_ignore_proxy_environment_and_redirects",
        ])
        .env("VERTEX_METADATA_PROXY_TEST", "1")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("http_proxy", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn local_token_prefers_the_sandbox_placeholder_then_the_host_file() {
    let dir = std::env::temp_dir().join(format!("vertex-token-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("token");
    std::fs::write(&file, "host-token\n").unwrap();
    assert_eq!(
        local_token(Some("injected".into()), Some(file.clone())).unwrap(),
        "injected"
    );
    assert_eq!(
        local_token(Some(String::new()), Some(file.clone())).unwrap(),
        "host-token",
        "renewed tokens are read from the file, trimmed"
    );
    assert!(local_token(None, None).is_err());
    assert!(local_token(None, Some(dir.join("missing"))).is_err());
    std::fs::write(&file, "  ").unwrap();
    assert!(local_token(None, Some(file.clone())).is_err());
    std::fs::write(&file, "x".repeat(9 * 1024)).unwrap();
    assert!(
        local_token(None, Some(file)).is_err(),
        "oversized files are refused"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
