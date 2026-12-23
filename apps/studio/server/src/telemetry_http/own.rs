//! Studio's own OTLP export, configured by the standard OpenTelemetry variables:
//! request spans, error logs and a request counter, each on its own bounded queue.
//!
//! Off unless `OTEL_EXPORTER_OTLP_ENDPOINT` is set with a credential. A platform producer
//! environment names `SYSTEM_TELEMETRY_TOKEN_FILE`: Studio sends the request spans it always
//! sent, unchanged. Without it, the bearer token in `OTEL_EXPORTER_OTLP_HEADERS` (the lines
//! Settings > Telemetry gives out) sends all three signals. A full queue drops the request; a slow or failing
//! receiver never holds a caller.
use serde_json::{Value, json};
use std::{
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use system_otlp_export::Exporter;

const METRIC_INTERVAL: Duration = Duration::from_secs(60);

/// What the variables configure. The token is never logged or exported.
#[derive(PartialEq, Eq)]
pub(super) struct Config {
    pub origin: String,
    pub token: String,
    pub service: String,
    /// Configured by the standard header, so error logs and metrics go out as well.
    pub standard: bool,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("origin", &self.origin)
            .field("service", &self.service)
            .field("standard", &self.standard)
            .finish_non_exhaustive()
    }
}

/// The configuration the variables give, `None` when export is off, or why it cannot start.
/// `read_token_file` reads the file `SYSTEM_TELEMETRY_TOKEN_FILE` names.
pub(super) fn config(
    get: impl Fn(&str) -> Option<String>,
    read_token_file: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<Option<Config>> {
    // As on main, a named token file means the platform path even when empty (export then
    // fails to start), so a blank value never turns on the standard path.
    let token_file = get("SYSTEM_TELEMETRY_TOKEN_FILE");
    let get = |name: &str| get(name).filter(|value| !value.trim().is_empty());
    let Some(origin) = get("OTEL_EXPORTER_OTLP_ENDPOINT") else {
        return Ok(None);
    };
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
    let origin = origin.trim_end_matches('/').to_owned();
    // A platform producer environment names its token file (and, written by
    // configure-telemetry.py, repeats the same token in the header): request spans as
    // `studio`, exactly as before.
    if let Some(path) = token_file {
        return Ok(Some(Config {
            origin,
            token: read_token_file(&path)?,
            service: "studio".into(),
            standard: false,
        }));
    }
    let Some(headers) = get("OTEL_EXPORTER_OTLP_HEADERS") else {
        return Ok(None);
    };
    let token = system_otlp_export::authorization(&headers).ok_or_else(|| {
        anyhow::anyhow!("OTEL_EXPORTER_OTLP_HEADERS has no usable Authorization value")
    })?;
    // ponytail: JSON on the wire for both HTTP protocols; OTLP/HTTP receivers (the Studio
    // proxy and the Signals collector) take either encoding by Content-Type.
    if let Some(protocol) = get("OTEL_EXPORTER_OTLP_PROTOCOL") {
        anyhow::ensure!(
            matches!(protocol.trim(), "http/json" | "http/protobuf"),
            "OTEL_EXPORTER_OTLP_PROTOCOL must be http/json or http/protobuf"
        );
    }
    let service = get("OTEL_SERVICE_NAME")
        .map(|name| name.trim().to_owned())
        .filter(|name| name.len() <= 128 && !name.chars().any(char::is_control))
        .unwrap_or_else(|| "studio".into());
    Ok(Some(Config {
        origin,
        token,
        service,
        standard: true,
    }))
}

/// The private token file the platform producers write: a regular 0600 file, 43 characters.
pub(super) fn read_token_file(path: &str) -> anyhow::Result<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o600,
        "telemetry credential must be private"
    );
    let mut token = String::new();
    file.take(512).read_to_string(&mut token)?;
    let token = token.trim().to_string();
    anyhow::ensure!(token.len() == 43, "invalid telemetry token");
    Ok(token)
}

pub(super) struct Own {
    pub traces: Exporter,
    logs: Option<Exporter>,
    metrics: Option<Exporter>,
    pub service: String,
    requests: AtomicU64,
    server_errors: AtomicU64,
}

static OWN: OnceLock<Option<Own>> = OnceLock::new();

/// Starts the exporters once, inside the server's runtime. Later calls return the first result.
pub(crate) fn start() {
    OWN.get_or_init(|| {
        let config = match config(|name| std::env::var(name).ok(), read_token_file) {
            Ok(config) => config?,
            Err(error) => {
                // The message names the variable, never its value.
                tracing::warn!(target: "studio::telemetry", %error, "Studio's own telemetry export is off");
                return None;
            }
        };
        let client = match system_otlp_export::client_from_env() {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(target: "studio::telemetry", %error, "Studio's own telemetry export is off");
                return None;
            }
        };
        let exporter = |signal: &str, name: &'static str| {
            system_otlp_export::spawn(
                client.clone(),
                format!("{}/v1/{signal}", config.origin),
                config.token.clone(),
                name,
            )
        };
        let standard = config.standard;
        let own = Own {
            traces: exporter("traces", "studio"),
            logs: standard.then(|| exporter("logs", "studio-logs")),
            metrics: standard.then(|| exporter("metrics", "studio-metrics")),
            service: config.service,
            requests: AtomicU64::new(0),
            server_errors: AtomicU64::new(0),
        };
        if standard {
            tokio::spawn(report_metrics());
        }
        Some(own)
    });
}

/// The started exporters; `None` before [`start`] or when export is off.
pub(super) fn get() -> Option<&'static Own> {
    OWN.get()?.as_ref()
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

fn attribute(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

/// The resource of a record Studio itself makes: its service and, when known, its release.
pub(crate) fn resource(service: &str) -> Value {
    resource_at(
        service,
        crate::platform_telemetry::source_revision().as_deref(),
    )
}

/// A resource with the source revision that made its records; none when it is not known.
pub(super) fn resource_at(service: &str, revision: Option<&str>) -> Value {
    let mut attributes = vec![attribute("service.name", service)];
    if let Some(revision) = revision {
        attributes.push(attribute("source.revision", revision));
    }
    json!({ "attributes": attributes })
}

/// Counts one finished request for the request metric.
pub(super) fn count_request(server_error: bool) {
    if let Some(own) = get().filter(|own| own.metrics.is_some()) {
        own.requests.fetch_add(1, Ordering::Relaxed);
        if server_error {
            own.server_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One error log the error layer has already reduced to sanitized fields.
pub(crate) struct ErrorLog<'a> {
    pub error_type: &'a str,
    pub message: &'a str,
    pub location: Option<&'a str>,
}

/// A dependency's absolute source path without the build machine's directories:
/// `/home/me/.cargo/registry/src/x/tower-http-0.6/src/a.rs:9` → `tower-http-0.6/src/a.rs:9`.
fn relative(location: &str) -> &str {
    if !location.starts_with('/') {
        return location;
    }
    let crate_root = location.rfind("/src/").unwrap_or(location.len());
    let start = location[..crate_root]
        .rfind('/')
        .map_or(0, |slash| slash + 1);
    &location[start..]
}

pub(super) fn error_log_request(service: &str, error: &ErrorLog<'_>, at: u128) -> Value {
    let mut attributes = vec![
        attribute("exception.type", error.error_type),
        attribute("exception.message", error.message),
    ];
    if let Some(location) = error.location {
        attributes.push(attribute("exception.stacktrace", relative(location)));
    }
    json!({"resourceLogs": [{"resource": resource(service), "scopeLogs": [{
        "scope": {"name": "system.studio"},
        "logRecords": [{
            "timeUnixNano": at.to_string(),
            "severityNumber": 17,
            "severityText": "ERROR",
            "body": {"stringValue": error.message},
            "attributes": attributes,
        }]
    }]}]})
}

/// Whether an ERROR event from `target` goes out as an error log. Errors about telemetry
/// itself, and the HTTP layer's per-response failures (the request span already carries
/// them, and the OTLP proxy's own 503s would feed back), stay local.
pub(crate) fn exports_target(target: &str) -> bool {
    !target.contains("telemetry") && !target.contains("otlp") && !target.starts_with("tower_http")
}

/// Whether error logs are exported, so callers sanitize only when they are.
pub(crate) fn exports_errors() -> bool {
    get().is_some_and(|own| own.logs.is_some())
}

/// Queues one sanitized error log; drops it when export is off or the queue is full.
pub(crate) fn error_log(error: ErrorLog<'_>) {
    if let Some((own, logs)) = get().and_then(|own| Some((own, own.logs.as_ref()?))) {
        let _ = logs.try_send(error_log_request(&own.service, &error, now_nanos()));
    }
}

pub(super) fn metrics_request(
    service: &str,
    start: u128,
    at: u128,
    requests: u64,
    server_errors: u64,
) -> Value {
    let point = |outcome: &str, value: u64| {
        json!({
            "startTimeUnixNano": start.to_string(),
            "timeUnixNano": at.to_string(),
            "asInt": value.to_string(),
            "attributes": [attribute("outcome", outcome)],
        })
    };
    json!({"resourceMetrics": [{"resource": resource(service), "scopeMetrics": [{
        "scope": {"name": "system.studio"},
        "metrics": [{
            "name": "studio.http.requests",
            "unit": "{request}",
            "sum": {
                "aggregationTemporality": 2,
                "isMonotonic": true,
                "dataPoints": [
                    point("ok", requests.saturating_sub(server_errors)),
                    point("server_error", server_errors),
                ],
            },
        }]
    }]}]})
}

async fn report_metrics() {
    let start = now_nanos();
    let mut tick = tokio::time::interval(METRIC_INTERVAL);
    tick.tick().await;
    loop {
        tick.tick().await;
        let Some(own) = get() else { return };
        let request = metrics_request(
            &own.service,
            start,
            now_nanos(),
            own.requests.load(Ordering::Relaxed),
            own.server_errors.load(Ordering::Relaxed),
        );
        if let Some(metrics) = &own.metrics {
            let _ = metrics.try_send(request);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const TOKEN: &str = "tok_0123456789abcdefghijklmnopqrstuvwxyzABC";

    fn with(vars: &[(&str, &str)]) -> anyhow::Result<Option<Config>> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        config(|name| vars.get(name).cloned(), |_| Ok("file-token".into()))
    }

    #[test]
    fn export_is_off_when_the_variables_are_unset() {
        assert_eq!(with(&[]).unwrap(), None);
        assert_eq!(with(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "")]).unwrap(), None);
        // An endpoint with no credential stays off, as before.
        assert_eq!(
            with(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:1/otlp")]).unwrap(),
            None
        );
        // A credential without an endpoint stays off.
        assert_eq!(
            with(&[("OTEL_EXPORTER_OTLP_HEADERS", "Authorization=Bearer%20x")]).unwrap(),
            None
        );
    }

    #[test]
    fn the_standard_variables_configure_export() {
        let headers = format!("Authorization=Bearer%20{TOKEN}");
        let config = with(&[
            (
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                "https://foundry.example/otlp/",
            ),
            ("OTEL_EXPORTER_OTLP_HEADERS", &headers),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
            ("OTEL_SERVICE_NAME", "foundry"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            config,
            Config {
                origin: "https://foundry.example/otlp".into(),
                token: TOKEN.into(),
                service: "foundry".into(),
                standard: true,
            }
        );
        assert!(!format!("{config:?}").contains(TOKEN));
    }

    #[test]
    fn a_platform_producer_environment_is_unchanged() {
        // As configure-telemetry.py writes it: the token file plus the same token in the
        // header. Spans only, as `studio`, whatever else is set.
        let headers = format!("Authorization=Bearer%20{TOKEN}");
        let file = with(&[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:1/otlp"),
            ("OTEL_EXPORTER_OTLP_HEADERS", &headers),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
            ("OTEL_SERVICE_NAME", "renamed"),
            ("SYSTEM_TELEMETRY_TOKEN_FILE", "/private/token"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            (file.token.as_str(), file.service.as_str(), file.standard),
            ("file-token", "studio", false)
        );
        // An empty token file value still means the platform path, whose read then fails.
        let empty = config(
            |name| match name {
                "OTEL_EXPORTER_OTLP_ENDPOINT" => Some("http://127.0.0.1:1/otlp".into()),
                "OTEL_EXPORTER_OTLP_HEADERS" => Some(headers.clone()),
                "SYSTEM_TELEMETRY_TOKEN_FILE" => Some(String::new()),
                _ => None,
            },
            read_token_file,
        );
        assert!(empty.is_err());
    }

    #[test]
    fn a_bad_protocol_or_header_turns_export_off_without_naming_the_token() {
        let headers = format!("Authorization=Bearer%20{TOKEN}");
        let grpc = with(&[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:1/otlp"),
            ("OTEL_EXPORTER_OTLP_HEADERS", &headers),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ])
        .unwrap_err();
        let bad_header = with(&[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:1/otlp"),
            ("OTEL_EXPORTER_OTLP_HEADERS", &format!("x-token={TOKEN}")),
        ])
        .unwrap_err();
        for error in [grpc, bad_header] {
            assert!(!format!("{error:#}").contains(TOKEN), "{error:#}");
        }
    }

    #[test]
    fn errors_that_could_feed_back_stay_local() {
        assert!(exports_target("studio_core::error"));
        for target in [
            "tower_http::trace::on_failure",
            "studio::telemetry",
            "system_otlp_export",
        ] {
            assert!(!exports_target(target), "{target}");
        }
    }

    #[test]
    fn exported_requests_carry_no_token_or_secret() {
        let message = crate::platform_telemetry::sanitize_own_error(&format!(
            "upstream refused Authorization: Bearer {TOKEN} for ghp_{} and password=hunter2",
            "a".repeat(36)
        ));
        let log = error_log_request(
            "foundry",
            &ErrorLog {
                error_type: "studio/source",
                message: &message,
                location: Some("src/source.rs:10"),
            },
            1,
        );
        let dependency = error_log_request(
            "foundry",
            &ErrorLog {
                error_type: "tower_http/trace",
                message: "response failed",
                location: Some(
                    "/Users/someone/.cargo/registry/src/index/tower-http-0.6.11/src/trace/on_failure.rs:93",
                ),
            },
            1,
        );
        assert_eq!(
            dependency["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["attributes"][2]["value"]
                ["stringValue"],
            "tower-http-0.6.11/src/trace/on_failure.rs:93"
        );
        let metrics = metrics_request("foundry", 1, 2, 10, 3);
        for request in [&log, &metrics] {
            let text = request.to_string();
            for secret in [TOKEN, "ghp_", "hunter2"] {
                assert!(!text.contains(secret), "{secret} in {text}");
            }
        }
        let record = &log["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(record["severityNumber"], 17);
        assert_eq!(
            record["attributes"][0]["value"]["stringValue"],
            "studio/source"
        );
        let points =
            &metrics["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0]["sum"]["dataPoints"];
        assert_eq!(points[0]["asInt"], "7");
        assert_eq!(points[1]["asInt"], "3");
    }
}
