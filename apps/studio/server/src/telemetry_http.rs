//! Metadata-only HTTP traces, exported off the request path with a bounded queue.
use axum::{extract::Request, middleware::Next, response::Response};
use serde_json::{Value, json};
use std::{
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use uuid::Uuid;
static EXPORT: OnceLock<Option<mpsc::Sender<Value>>> = OnceLock::new();

fn exporter() -> Option<mpsc::Sender<Value>> {
    EXPORT
        .get_or_init(|| {
            let setup = || -> anyhow::Result<mpsc::Sender<Value>> {
                let origin = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")?;
                let url = url::Url::parse(&origin)?;
                anyhow::ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none(),
                    "invalid telemetry origin"
                );
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(std::env::var("SYSTEM_TELEMETRY_TOKEN_FILE")?)?;
                anyhow::ensure!(
                    file.metadata()?.is_file()
                        && file.metadata()?.permissions().mode() & 0o777 == 0o600,
                    "telemetry credential must be private"
                );
                let mut token = String::new();
                file.take(512).read_to_string(&mut token)?;
                let token = token.trim().to_string();
                anyhow::ensure!(token.len() == 43, "invalid telemetry token");
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(5))
                    .build()?;
                let (send, mut receive) = mpsc::channel::<Value>(1024);
                tokio::spawn(async move {
                    while let Some(body) = receive.recv().await {
                        let result = client
                            .post(format!("{}/v1/traces", origin.trim_end_matches('/')))
                            .bearer_auth(&token)
                            .json(&body)
                            .send()
                            .await;
                        if !result.is_ok_and(|r| r.status().is_success()) {
                            tracing::warn!("Studio telemetry export failed");
                        }
                    }
                });
                Ok(send)
            };
            setup().ok()
        })
        .clone()
}
pub async fn observe(request: Request, next: Next) -> Response {
    // Export requests cannot create further telemetry recursively.
    if request.uri().path().starts_with("/otlp/") {
        return next.run(request).await;
    }
    let exporter = exporter();
    let started = Instant::now();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let method = request.method().as_str().to_string();
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "unmatched".into());
    let response = next.run(request).await;
    if let Some(exporter) = exporter {
        let trace = Uuid::new_v4().simple().to_string();
        let span = Uuid::new_v4().simple().to_string();
        let body = json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"studio"}}]},"scopeSpans":[{"scope":{"name":"system.studio"},"spans":[{"traceId":trace,"spanId":&span[..16],"name":"studio.http.request","kind":2,"startTimeUnixNano":timestamp.to_string(),"endTimeUnixNano":(timestamp+started.elapsed().as_nanos()).to_string(),"attributes":[{"key":"http.request.method","value":{"stringValue":method}},{"key":"http.route","value":{"stringValue":route}},{"key":"http.response.status_code","value":{"intValue":response.status().as_u16().to_string()}}],"status":{"code":if response.status().is_server_error(){2}else{1}}}]}]}]});
        if exporter.try_send(body).is_err() {
            tracing::warn!("Studio telemetry queue full; sample dropped");
        }
    }
    response
}
