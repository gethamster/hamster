//! Private producer configuration and metadata-only host lifecycle observations.
use anyhow::{Result, ensure};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path, process::Command};

pub(crate) fn environment(state: &Path, service: &str) -> Result<BTreeMap<String, String>> {
    let producer = match service {
        "agent" | "chief" | "owner" => "system-agent",
        "gateway" => "openshell",
        other => other,
    };
    ensure!(
        !producer.is_empty()
            && producer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid telemetry producer"
    );
    let path = state.join("telemetry").join(producer).join("environment");
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let metadata = std::fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_file()
            && metadata.permissions().mode() & 0o777 == 0o600
            && metadata.len() <= 16384,
        "telemetry environment must be a private regular file"
    );
    let mut values = BTreeMap::new();
    for line in std::fs::read_to_string(path)?.lines() {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("invalid telemetry environment"))?;
        ensure!(
            matches!(
                key,
                "OTEL_EXPORTER_OTLP_ENDPOINT"
                    | "OTEL_EXPORTER_OTLP_PROTOCOL"
                    | "OTEL_EXPORTER_OTLP_HEADERS"
                    | "OTEL_SERVICE_NAME"
                    | "SYSTEM_TELEMETRY_TOKEN_FILE"
            ),
            "unsupported telemetry environment variable"
        );
        ensure!(
            values.insert(key.into(), value.into()).is_none(),
            "duplicate telemetry environment variable"
        );
    }
    Ok(values)
}
pub(crate) fn apply(command: &mut Command, state: &Path, service: &str) -> Result<()> {
    command.envs(environment(state, service)?);
    Ok(())
}
pub(crate) fn event(state: &Path, service: &str, kind: &str, healthy: bool) {
    let Ok(config) = environment(state, "system") else {
        return;
    };
    let (Some(endpoint), Some(header)) = (
        config.get("OTEL_EXPORTER_OTLP_ENDPOINT"),
        config.get("OTEL_EXPORTER_OTLP_HEADERS"),
    ) else {
        return;
    };
    let Ok(url) = url::Url::parse(endpoint) else {
        return;
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return;
    }
    let endpoint = format!("{}/v1/logs", endpoint.trim_end_matches('/'));
    let Some((name, value)) = header.split_once('=') else {
        return;
    };
    if !name.eq_ignore_ascii_case("authorization") {
        return;
    }
    let token = percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .into_owned();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string();
    let body = serde_json::json!({"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":service}}]},"scopeLogs":[{"logRecords":[{"timeUnixNano":timestamp,"severityText":if healthy{"INFO"}else{"ERROR"},"attributes":[{"key":"event.name","value":{"stringValue":kind}},{"key":"health.status","value":{"stringValue":if healthy{"healthy"}else{"failed"}}}]}]}]}]});
    let _ = std::thread::Builder::new()
        .name("system-telemetry".into())
        .spawn(move || {
            if let Ok(client) = reqwest::blocking::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(3))
                .build()
            {
                let _ = client
                    .post(endpoint)
                    .header("authorization", token)
                    .json(&body)
                    .send();
            }
        });
}
