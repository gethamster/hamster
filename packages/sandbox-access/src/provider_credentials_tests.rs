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
            json!({"provider":provider,"key":"SYSTEM_CODEX_ACCESS_TOKEN"}),
            StatusCode::BAD_REQUEST,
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
    for (subject, body, status) in [
        (
            "tenant:tenant-a",
            json!({"provider":provider,"accountId":"a"}),
            StatusCode::FORBIDDEN,
        ),
        (
            "studio:tenant-b",
            json!({"provider":provider,"accountId":"a"}),
            StatusCode::BAD_GATEWAY,
        ),
        (
            "studio:tenant-a",
            json!({"provider":provider,"accountId":"a","workspace":"tenant-b"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "studio:tenant-a",
            json!({"provider":provider,"accountId":""}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = client
            .post(format!("http://{address}/v1/codex/models"))
            .bearer_auth(mint(&fixture.state, subject))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert!(
            !response
                .text()
                .await
                .unwrap()
                .contains("fixture-private-key")
        );
    }
    server.abort();
}

#[tokio::test]
async fn codex_catalog_uses_account_and_does_not_follow_redirects() {
    use axum::{Router, response::Redirect, routing::get};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    async fn catalog(
        headers: HeaderMap,
        axum::extract::Query(query): axum::extract::Query<
            std::collections::HashMap<String, String>,
        >,
    ) -> Json<serde_json::Value> {
        assert_eq!(headers["authorization"], "Bearer synthetic");
        assert_eq!(headers["chatgpt-account-id"], "team");
        assert!(query.contains_key("client_version"));
        Json(json!({"models":[
            {"slug":"new","visibility":"list","instructions":"omit"},
            {"slug":"hidden","visibility":"hide"}
        ]}))
    }
    let router = Router::new()
        .route("/models", get(catalog))
        .route(
            "/redirect",
            get(|| async { Redirect::temporary("/target") }),
        )
        .route(
            "/target",
            get(|| async { Json(json!({"models":[{"slug":"bad","visibility":"list"}]})) }),
        )
        .route(
            "/denied",
            get(|| async { (StatusCode::UNAUTHORIZED, "private response") }),
        )
        .route(
            "/large",
            get(|| async { "x".repeat(codex_models::MAX_BYTES + 1) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let models = fetch_models(&format!("{base}/models"), "synthetic", "team")
        .await
        .unwrap();
    assert_eq!(json!(models), json!([{"id":"new","name":"new"}]));
    for path in ["redirect", "denied", "large"] {
        let err = fetch_models(&format!("{base}/{path}"), "synthetic", "team")
            .await
            .unwrap_err();
        assert_eq!(err.1, UNAVAILABLE.1);
    }
    server.abort();
}
