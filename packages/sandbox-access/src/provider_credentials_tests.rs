use super::*;
use crate::proto::openshell::datamodel::v1::Provider;
use crate::test_fixture::{fixture, mint, register};
use serde_json::json;

#[tokio::test]
async fn live_export_is_scoped_to_the_calling_studio() {
    let fixture = fixture().await;
    for tenant in ["tenant-a", "tenant-b"] {
        register(&fixture, tenant);
    }
    let provider = system_provider_library::connection_name("0123456789abcdef0123456789abcdef");
    fixture.state.providers.lock().await.insert(
        format!("docker/tenant-a/{provider}"),
        Provider {
            credentials: [
                "OPENROUTER_API_KEY",
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "TUARA_API_KEY",
            ]
            .into_iter()
            .map(|key| (key.into(), "fixture-private-key".into()))
            .collect(),
            ..Default::default()
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fixture");
    let address = listener.local_addr().expect("fixture address");
    let app = crate::router(fixture.app.clone());
    let server =
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve fixture") });
    let client = reqwest::Client::new();
    for (subject, body, expected) in [
        (
            "studio:tenant-a",
            json!({"provider":provider,"key":"OPENROUTER_API_KEY"}),
            StatusCode::OK,
        ),
        (
            "studio:tenant-a",
            json!({"provider":provider,"key":"OPENAI_API_KEY"}),
            StatusCode::OK,
        ),
        (
            "studio:tenant-a",
            json!({"provider":provider,"key":"ANTHROPIC_API_KEY"}),
            StatusCode::OK,
        ),
        (
            "studio:tenant-a",
            json!({"provider":provider,"key":"TUARA_API_KEY"}),
            StatusCode::OK,
        ),
        (
            "studio:tenant-b",
            json!({"provider":provider,"key":"OPENROUTER_API_KEY"}),
            StatusCode::BAD_GATEWAY,
        ),
        (
            "tenant:tenant-a",
            json!({"provider":provider,"key":"OPENROUTER_API_KEY"}),
            StatusCode::FORBIDDEN,
        ),
        (
            "studio:tenant-a",
            json!({"provider":provider,"key":"GITHUB_TOKEN"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "studio:tenant-b",
            json!({"provider":provider,"key":"OPENROUTER_API_KEY","workspace":"tenant-a"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let response = client
            .post(format!("http://{address}/v1/provider-credentials"))
            .bearer_auth(mint(&fixture.state, subject))
            .json(&body)
            .send()
            .await
            .expect("send request");
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let value = response.text().await.expect("response body");
        if expected == StatusCode::OK {
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&value).expect("provider response")["value"],
                "fixture-private-key"
            );
        } else {
            assert!(!value.contains("fixture-private-key"));
        }
        println!(
            "provider export: caller={subject}, status={expected}, credential={} (value omitted)",
            if expected == StatusCode::OK {
                "returned"
            } else {
                "refused"
            }
        );
    }
    server.abort();
}
