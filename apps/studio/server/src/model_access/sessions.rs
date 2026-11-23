//! OpenShell obtains short-lived Vertex credentials here; inference bypasses Studio.
use super::*;
use axum::{
    Extension, Form,
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use std::collections::HashMap;

pub(super) async fn issue(
    Extension(config): Extension<Option<config::Config>>,
    Form(form): Form<HashMap<String, String>>,
) -> AppResult<Response> {
    let config = config.ok_or(AppError::Forbidden)?;
    if form.get("grant_type").map(String::as_str) != Some("client_credentials")
        || form.get("client_id") != Some(&config.tenant)
    {
        return Err(AppError::Forbidden);
    }
    let token = form.get("client_secret").ok_or(AppError::Unauthorized)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}")
            .parse()
            .map_err(|_| AppError::Unauthorized)?,
    );
    config.authenticate(&headers)?;
    let value = forward("/sessions/vertex", None).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], axum::Json(value)).into_response())
}

/// A request to the model broker with Studio's broker authority, over the platform CA.
pub(crate) fn broker(path: &str) -> AppResult<reqwest::RequestBuilder> {
    let authority =
        studio_core::env::var("STUDIO_VERTEX_BROKER_AUTHORITY").map_err(|_| AppError::Forbidden)?;
    let ca = std::fs::read("/etc/platform/ca.crt").map_err(|_| AppError::Forbidden)?;
    let mut client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10));
    for certificate in
        reqwest::Certificate::from_pem_bundle(&ca).map_err(|_| AppError::Forbidden)?
    {
        client = client.add_root_certificate(certificate);
    }
    let client = client.build().map_err(|_| AppError::Forbidden)?;
    Ok(client
        .post(format!(
            "https://model-broker.platform-models.svc.cluster.local{path}"
        ))
        .bearer_auth(authority))
}

async fn forward(path: &str, body: Option<&Value>) -> AppResult<Value> {
    let request = broker(path)?;
    let request = if let Some(body) = body {
        request.json(body)
    } else {
        request
    };
    let response = request.send().await.map_err(|_| {
        AppError::Unavailable("Model credentials are temporarily unavailable.".into())
    })?;
    if response.status() == reqwest::StatusCode::PAYMENT_REQUIRED {
        return Err(AppError::Invalid(
            "Add funds to start another model session.".into(),
        ));
    }
    let response = response.error_for_status().map_err(|_| {
        AppError::Unavailable("Model credentials are temporarily unavailable.".into())
    })?;
    if response.status() == reqwest::StatusCode::NO_CONTENT {
        return Ok(Value::Null);
    }
    response
        .json()
        .await
        .map_err(|_| AppError::Unavailable("Model credentials are temporarily unavailable.".into()))
}

pub(crate) fn usage(span: &Value) {
    if studio_core::env::var("STUDIO_HOSTED_VERTEX_PROVIDER").as_deref() != Ok("1") {
        return;
    }
    let Some(attributes) = span["attributes"].as_array() else {
        return;
    };
    let value = |key: &str| {
        attributes
            .iter()
            .find(|v| v["key"] == key)
            .map(|v| &v["value"])
    };
    if value("gen_ai.provider.name").and_then(|v| v["stringValue"].as_str())
        != Some("google.vertex.chat")
    {
        return;
    }
    let tokens = |key: &str| {
        value(key)
            .and_then(|v| v["intValue"].as_str())
            .and_then(|v| v.parse::<u64>().ok())
    };
    let (Some(input), Some(output)) = (
        tokens("gen_ai.usage.input_tokens"),
        tokens("gen_ai.usage.output_tokens"),
    ) else {
        return;
    };
    let Some(units) = input.checked_add(output) else {
        return;
    };
    let time = |key: &str| {
        span[key]
            .as_str()?
            .parse::<i64>()
            .ok()
            .map(chrono::DateTime::from_timestamp_nanos)
    };
    let (Some(start), Some(end)) = (time("startTimeUnixNano"), time("endTimeUnixNano")) else {
        return;
    };
    let Ok(event) = Uuid::parse_str(span["traceId"].as_str().unwrap_or_default()) else {
        return;
    };
    let body = json!({"eventId":event,"units":units,"periodStart":start,"periodEnd":end,"reservationId":null});
    tokio::spawn(async move {
        if forward("/sessions/usage", Some(&body)).await.is_err() {
            tracing::warn!("Model usage reporting failed");
        }
    });
}
