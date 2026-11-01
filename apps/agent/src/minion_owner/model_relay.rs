//! Owner-side model transport; all provider credentials remain in the trusted broker.
use crate::{
    model_broker::Config,
    model_relay::{INPUT_LIMIT, OUTPUT_LIMIT, Request},
};
use anyhow::{Context, Result, ensure};
use std::{sync::Arc, time::Duration};

pub(super) async fn run(
    base: &str,
    broker: Arc<Config>,
    system_url: &str,
    identity: &system_identity::ServiceClient,
    binding: uuid::Uuid,
    generation: i64,
) {
    let Ok(http) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(1)
        .build()
    else {
        return;
    };
    // These connections share the sandbox's bounded OpenShell relay slots
    // with callbacks, transcript streams, and ordinary agent requests.
    let workers = (0..2).map(|_| {
        worker(
            base, &broker, system_url, identity, binding, generation, &http,
        )
    });
    futures::future::join_all(workers).await;
}

async fn worker(
    base: &str,
    broker: &Config,
    system_url: &str,
    identity: &system_identity::ServiceClient,
    binding: uuid::Uuid,
    generation: i64,
    http: &reqwest::Client,
) {
    let mut retry_seconds = 1u64;
    loop {
        let request = async {
            let response = http
                .get(format!("{base}/_model/next"))
                .timeout(Duration::from_secs(25))
                .send()
                .await?;
            if response.status() == reqwest::StatusCode::NO_CONTENT {
                return Ok(None);
            }
            ensure!(response.status().is_success(), "model relay poll rejected");
            let body = crate::system_relay::read_body(response, 2 * INPUT_LIMIT + 4096).await?;
            Ok::<Option<Request>, anyhow::Error>(Some(serde_json::from_slice(&body)?))
        }
        .await;
        let request = match request {
            Ok(Some(request)) => request,
            Ok(None) => {
                retry_seconds = 1;
                continue;
            }
            Err(error) => {
                tracing::warn!(%error, retry_seconds, "model relay poll unavailable");
                tokio::time::sleep(Duration::from_secs(retry_seconds)).await;
                retry_seconds = (retry_seconds * 2).min(30);
                continue;
            }
        };
        retry_seconds = 1;
        let id = request.id;
        let result = async {
            // A revoked/retired binding cannot open another model call. The broker
            // independently consumes its single-use permit and checks live budgets.
            let credential =
                super::relay::credential(http, system_url, identity, binding, generation).await?;
            let authorization = http
                .post(format!(
                    "{}/internal/agent/model/authorize",
                    system_url.trim_end_matches('/')
                ))
                .bearer_auth(&credential.access_token)
                .header("x-system-minion-binding", binding.to_string())
                .json(&serde_json::json!({"permit":request.permit}))
                .timeout(Duration::from_secs(10))
                .send()
                .await?
                .error_for_status()?;
            let body = crate::system_relay::read_body(authorization, 4096).await?;
            ensure!(
                serde_json::from_slice::<serde_json::Value>(&body)?["authorized"] == true,
                "sandbox model authorization denied"
            );
            forward(http, base, broker, request).await
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "model relay request failed");
            // Never replay an uncertain paid request. Return an unavailable response
            // only if the guest still has this exact pending request.
            let _ = http
                .post(format!("{base}/_model/reply/{id}"))
                .header("x-model-status", "503")
                .header("content-type", "application/json")
                .body(r#"{"error":{"message":"Model authorization or transport unavailable"}}"#)
                .timeout(Duration::from_secs(5))
                .send()
                .await;
        }
    }
}

async fn forward(
    http: &reqwest::Client,
    base: &str,
    broker: &Config,
    request: Request,
) -> Result<()> {
    ensure!(
        crate::model_relay::allowed_path(&request.path),
        "unsupported model route"
    );
    ensure!(request.body.len() <= INPUT_LIMIT, "model request too large");
    ensure!(
        (32..=256).contains(&request.permit.len())
            && request.permit.bytes().all(|b| b.is_ascii_graphic()),
        "invalid model permit"
    );
    let upstream = broker
        .client
        .post(format!("{}{}", broker.url, request.path))
        .bearer_auth(request.permit)
        .header(
            "x-model-service-authorization",
            format!("Bearer {}", broker.service),
        )
        .header("content-type", "application/json")
        .body(request.body)
        .timeout(Duration::from_secs(30 * 60))
        .send();
    let cancelled = async {
        let mut timer = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_secs(1),
        );
        loop {
            timer.tick().await;
            let active = http
                .get(format!("{base}/_model/pending/{}", request.id))
                .timeout(Duration::from_secs(3))
                .send()
                .await;
            if !active.is_ok_and(|response| response.status() == reqwest::StatusCode::NO_CONTENT) {
                break;
            }
        }
    };
    let response = tokio::select! {
        response = upstream => response?,
        () = cancelled => anyhow::bail!("model consumer disconnected before headers"),
    };
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .context("model response content type")?;
    ensure!(
        matches!(content_type, "text/event-stream" | "application/json"),
        "unsupported model response"
    );
    let content_type = content_type.to_owned();
    use futures::TryStreamExt;
    let mut total = 0usize;
    let stream = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .and_then(move |bytes| {
            let valid = bytes.len() <= OUTPUT_LIMIT.saturating_sub(total);
            total = total.saturating_add(bytes.len());
            futures::future::ready(if valid {
                Ok(bytes)
            } else {
                Err(std::io::Error::other("model response too large"))
            })
        });
    let response = http
        .post(format!("{base}/_model/reply/{}", request.id))
        .header("x-model-status", status.to_string())
        .header("content-type", content_type)
        .body(reqwest::Body::wrap_stream(stream))
        .timeout(Duration::from_secs(30 * 60))
        .send()
        .await?;
    ensure!(
        response.status().is_success(),
        "guest model consumer disconnected"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    #[tokio::test]
    async fn owner_supplies_service_credential_and_preserves_stream_without_replay() {
        let upstream = MockServer::start().await;
        let guest = MockServer::start().await;
        let id = uuid::Uuid::new_v4();
        let service = "a".repeat(64);
        let permit = "p".repeat(64);
        Mock::given(method("POST"))
            .and(path("/openai/v1/responses"))
            .and(header("authorization", format!("Bearer {permit}")))
            .and(header(
                "x-model-service-authorization",
                format!("Bearer {service}"),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "data: first\n\ndata: [DONE]\n\n",
                "text/event-stream; charset=utf-8",
            ))
            .expect(1)
            .mount(&upstream)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/_model/reply/{id}")))
            .and(header("x-model-status", "200"))
            .and(header("content-type", "text/event-stream"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&guest)
            .await;
        let config = Config {
            url: upstream.uri(),
            service,
            client: reqwest::Client::new(),
        };
        let request = Request {
            id,
            path: "/openai/v1/responses".into(),
            permit,
            body: "{}".into(),
        };
        forward(&reqwest::Client::new(), &guest.uri(), &config, request)
            .await
            .unwrap();
        let replies = guest.received_requests().await.unwrap();
        assert_eq!(replies[0].body, b"data: first\n\ndata: [DONE]\n\n");
        assert!(!replies[0].headers.contains_key("authorization"));
        assert!(
            !replies[0]
                .headers
                .contains_key("x-model-service-authorization")
        );
        let hostile = Request {
            id,
            path: "https://elsewhere.example/openai/v1/responses".into(),
            permit: "p".repeat(64),
            body: "{}".into(),
        };
        assert!(
            forward(&reqwest::Client::new(), &guest.uri(), &config, hostile)
                .await
                .is_err()
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    }
    #[tokio::test]
    async fn disconnect_before_headers_cancels_the_upstream_request() {
        let upstream = MockServer::start().await;
        let guest = MockServer::start().await;
        let id = uuid::Uuid::new_v4();
        Mock::given(method("POST"))
            .and(path("/openai/v1/responses"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
            .mount(&upstream)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/_model/pending/{id}")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&guest)
            .await;
        let config = Config {
            url: upstream.uri(),
            service: "a".repeat(64),
            client: reqwest::Client::new(),
        };
        let request = Request {
            id,
            path: "/openai/v1/responses".into(),
            permit: "p".repeat(64),
            body: "{}".into(),
        };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            forward(&reqwest::Client::new(), &guest.uri(), &config, request),
        )
        .await;
        assert!(
            result
                .expect("upstream must not retain a disconnected call")
                .is_err()
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    }
}
