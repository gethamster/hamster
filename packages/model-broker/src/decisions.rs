//! Decision-model calls for Studio (TypeSafe's Jev). Studio sends the provider-native body
//! with its broker authority; the broker holds the one platform key and adds it, so no
//! tenant ever holds the key. One fixed upstream and pinned models.
// ponytail: no per-tenant metering; a decision call costs a fraction of a cent. Add a
// billing receipt like `/sessions/usage` when decisions are charged.
use crate::proxy::Broker;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Duration};

const ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
/// Models a decision may name. Thresholds in Studio belong to a version, so `-latest` is refused.
const MODELS: &[&str] = &["jev-1.14.0"];
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
/// The operator sets this on the broker; without it the route answers `not_configured`.
const KEY_ENV: &str = "MODEL_BROKER_TYPESAFE_API_KEY";

pub(crate) async fn decide(
    State(broker): State<Broker>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let key = std::env::var(KEY_ENV).ok();
    relay(&broker, &headers, &bytes, ENDPOINT, key.as_deref()).await
}

pub(crate) async fn relay(
    broker: &Broker,
    headers: &HeaderMap,
    bytes: &[u8],
    endpoint: &str,
    key: Option<&str>,
) -> Response {
    let refuse = |status: StatusCode, error: &str| {
        (status, axum::Json(json!({"error": error}))).into_response()
    };
    let Ok(tenant) = crate::sessions::tenant(broker, headers) else {
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let Some(key) =
        key.filter(|k| (16..=512).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_graphic()))
    else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "not_configured");
    };
    if bytes.len() > MAX_INPUT_BYTES || !allowed(bytes) {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let _capacity = match crate::proxy::throttle(&tenant).await {
        Ok(permit) => permit,
        Err(status) => return refuse(status, "rate_limited"),
    };
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    let Some(client) = CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
    else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    };
    let response = match client
        .post(endpoint)
        .bearer_auth(key)
        .header("content-type", "application/json")
        .body(bytes.to_vec())
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return refuse(StatusCode::BAD_GATEWAY, "upstream_unavailable"),
    };
    let status = response.status();
    let body = match response.bytes().await {
        Ok(body) if body.len() <= MAX_OUTPUT_BYTES => body,
        _ => return refuse(StatusCode::BAD_GATEWAY, "upstream_unavailable"),
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return refuse(StatusCode::BAD_GATEWAY, "upstream_unavailable");
    };
    let status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    (status, [("cache-control", "no-store")], axum::Json(body)).into_response()
}

/// A JSON object naming a pinned model, with a state and questions.
fn allowed(bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    value["model"].as_str().is_some_and(|m| MODELS.contains(&m))
        && value["state"].is_string()
        && value["questions"].is_object()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path},
    };

    const KEY: &str = "typesafe-test-key-0123456789";

    fn headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        headers
    }

    fn request(model: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({"model":model,"state":"s","questions":{"q":{"type":"noul"}}}))
            .unwrap()
    }

    async fn call(
        fixture: &crate::tests::Fixture,
        token: &str,
        body: &[u8],
        endpoint: &str,
        key: Option<&str>,
    ) -> (StatusCode, Value) {
        let response = relay(&fixture.broker, &headers(token), body, endpoint, key).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn a_tenant_decision_reaches_typesafe_with_the_platform_key_only() {
        let fixture = crate::tests::Fixture::new().await;
        let upstream = MockServer::start().await;
        let answers = json!({"answers":{"q":{"noul":0.9}}});
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .and(body_json(
                serde_json::from_slice::<Value>(&request("jev-1.14.0")).unwrap(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(answers.clone()))
            .expect(1)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/v1/systemone", upstream.uri());
        let (status, body) = call(
            &fixture,
            "authority-only",
            &request("jev-1.14.0"),
            &endpoint,
            Some(KEY),
        )
        .await;
        assert_eq!((status, body), (StatusCode::OK, answers));
    }

    #[tokio::test]
    async fn unknown_callers_unpinned_models_and_a_missing_key_never_reach_typesafe() {
        let fixture = crate::tests::Fixture::new().await;
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/v1/systemone", upstream.uri());
        let good = request("jev-1.14.0");
        for (token, body, key, want) in [
            (
                "someone-else",
                good.clone(),
                Some(KEY),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "authority-only",
                good.clone(),
                None,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                "authority-only",
                good.clone(),
                Some("short"),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                "authority-only",
                request("jev-latest"),
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
            (
                "authority-only",
                b"not json".to_vec(),
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
            (
                "authority-only",
                vec![b' '; MAX_INPUT_BYTES + 1],
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
        ] {
            let (status, body) = call(&fixture, token, &body, &endpoint, key).await;
            assert_eq!(status, want, "{body}");
            assert!(!body.to_string().contains(KEY));
        }
    }

    #[tokio::test]
    async fn the_broker_serves_the_route_and_without_a_key_answers_not_configured() {
        use tower::ServiceExt;
        assert!(std::env::var(KEY_ENV).is_err());
        let fixture = crate::tests::Fixture::new().await;
        let request = axum::http::Request::post("/sessions/typesafe")
            .header("authorization", "Bearer authority-only")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(request("jev-1.14.0")))
            .unwrap();
        let response = fixture
            .broker
            .clone()
            .router()
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = to_bytes(response.into_body(), 1 << 16).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error":"not_configured"})
        );
    }
}
