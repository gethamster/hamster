//! The existing Adam instrumentation pipeline exports metadata to scoped Signals ingestion.
use adam_tracing::{
    exporters::otlp_http_proto_span_processor,
    otel_declaration::{
        OtelIntegrationOptions, OtelOptions, ResourceAttributeValue, otel, otel_integration,
    },
    span_export_policy::{SpanExportDecision, SpanExportPolicy},
};
use std::{
    ffi::OsString,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::Arc,
};

/// The OTLP endpoint; a blank one counts as not set.
fn endpoint() -> Option<String> {
    std::env::var_os("OTEL_EXPORTER_OTLP_ENDPOINT")
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.trim().is_empty())
}

/// The `otel` instrumentation slot: the service name on exported agent spans, the same one
/// Studio writes for spans it receives from sandboxes, and the release that makes them,
/// when known. Off when nothing is exported.
pub fn resource() -> adam::Export {
    let release = crate::channels::version::version().source_commit.as_deref();
    resource_for(endpoint().as_deref(), release)
}

fn resource_for(endpoint: Option<&str>, release: Option<&str>) -> adam::Export {
    if endpoint.is_none() {
        return adam::instrumentation::disable_instrumentation();
    }
    otel(OtelOptions {
        resource: [
            ("service.name", Some("system-agent")),
            ("source.revision", release),
        ]
        .into_iter()
        .filter_map(|(key, value)| {
            Some((
                key.into(),
                ResourceAttributeValue::String(value?.to_owned()),
            ))
        })
        .collect(),
        ..Default::default()
    })
}

/// The `signals` instrumentation slot: where agent spans go.
pub fn integration() -> adam::Export {
    if crate::minion::active() {
        // The processor needs only the serving runtime, so nothing else can fail here.
        return exported(
            callback::CallbackProcessor::new()
                .map(|processor| {
                    Some(destination(
                        Arc::new(processor),
                        // This destination has only CallbackProcessor, which projects
                        // fixed metadata and sanitized exception fields before enqueue.
                        // Keep exception descriptions available to that projection.
                        false,
                    ))
                })
                .map_err(|_| "no serving runtime".into()),
        );
    }
    exported(configure(
        endpoint(),
        std::env::var_os("SYSTEM_TELEMETRY_TOKEN_FILE"),
    ))
}

/// Logs why telemetry is off, unless it was never configured.
fn exported(configured: Result<Option<adam::Export>, String>) -> adam::Export {
    match configured {
        Ok(Some(destination)) => return destination,
        Ok(None) => {}
        Err(reason) => tracing::warn!("agent telemetry is off: {reason}"),
    }
    adam::instrumentation::disable_instrumentation()
}

fn destination(
    processor: Arc<dyn opentelemetry_sdk::trace::SpanProcessor>,
    redact_outputs: bool,
) -> adam::Export {
    otel_integration(
        "signals",
        OtelIntegrationOptions {
            span_processors: vec![processor],
            export_policy: vec![SpanExportPolicy {
                span: Some(Arc::new(move |_| SpanExportDecision::Redact {
                    inputs: true,
                    outputs: redact_outputs,
                })),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
}

/// `Ok(None)` without an endpoint. An error is logged, so it is fixed text: never the endpoint,
/// the token, file content or a library's own message.
fn configure(
    endpoint: Option<String>,
    token_file: Option<OsString>,
) -> Result<Option<adam::Export>, String> {
    let Some(endpoint) = endpoint else {
        return Ok(None);
    };
    if !url::Url::parse(&endpoint).is_ok_and(|parsed| {
        matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none()
    }) {
        return Err("invalid telemetry endpoint".into());
    }
    let path = token_file.ok_or("SYSTEM_TELEMETRY_TOKEN_FILE is not set")?;
    let unreadable =
        |error: std::io::Error| format!("telemetry credential unreadable: {}", error.kind());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
        return Err("telemetry credential must be private".into());
    }
    let mut token = String::new();
    file.take(512)
        .read_to_string(&mut token)
        .map_err(unreadable)?;
    let token = token.trim();
    if token.len() != 43 {
        return Err("invalid telemetry credential".into());
    }
    let processor = span_processor(
        format!("{}/v1/traces", endpoint.trim_end_matches('/')),
        format!("Bearer {token}"),
    )?;
    Ok(Some(destination(processor, true)))
}

/// The batching span processor for scoped Signals ingestion. Inside the serving runtime it
/// exports with the shared OTLP client, which trusts a private origin's CA when
/// `OTEL_EXPORTER_OTLP_CERTIFICATE` names one; outside a runtime (a compile step that records
/// no spans) it keeps the Adam default.
fn span_processor(
    url: String,
    authorization: String,
) -> Result<Arc<dyn opentelemetry_sdk::trace::SpanProcessor>, String> {
    use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
    // The exporter's own error can carry the endpoint.
    const UNBUILT: &str = "telemetry exporter could not be built";
    if tokio::runtime::Handle::try_current().is_err() {
        return otlp_http_proto_span_processor(url, [("Authorization".into(), authorization)])
            .map_err(|_| UNBUILT.into());
    }
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(system_otlp_export::client_from_env().map_err(|e| e.to_string())?)
        .with_endpoint(url)
        .with_protocol(opentelemetry_otlp::Protocol::HttpBinary)
        .with_headers(std::collections::HashMap::from([(
            "Authorization".to_string(),
            authorization,
        )]))
        .with_timeout(adam_tracing::exporters::DEFAULT_OTLP_EXPORT_TIMEOUT)
        .build()
        .map_err(|_| UNBUILT)?;
    Ok(Arc::new(
        opentelemetry_sdk::trace::span_processor_with_async_runtime::BatchSpanProcessor::builder(
            exporter,
            opentelemetry_sdk::runtime::Tokio,
        )
        .build(),
    ))
}

pub(crate) mod inference;

mod batch;
mod callback;
pub(crate) mod failures;

#[cfg(test)]
mod tests {
    use super::*;
    use adam_tracing::otel_declaration::collect_otel_pipeline;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Whether spans are exported, and what was logged.
    fn boot(endpoint: Option<&str>, token_file: Option<&std::path::Path>) -> (bool, String) {
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        let export = tracing::subscriber::with_default(subscriber, || {
            exported(configure(
                endpoint.map(Into::into),
                token_file.map(Into::into),
            ))
        });
        let on = collect_otel_pipeline(&[export]).unwrap().declared;
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        (on, text)
    }

    #[test]
    fn agent_spans_carry_the_name_studio_writes_and_the_release() {
        let text = |release: Option<&str>, key: &str| {
            let exports = [resource_for(Some("http://signals"), release)];
            let collected = collect_otel_pipeline(&exports).unwrap();
            match collected.pipeline.resource.get(key) {
                Some(ResourceAttributeValue::String(value)) => Some(value.clone()),
                _ => None,
            }
        };
        assert_eq!(text(None, "service.name").as_deref(), Some("system-agent"));
        assert_eq!(text(None, "source.revision"), None);
        assert_eq!(
            text(Some("abc123"), "source.revision").as_deref(),
            Some("abc123")
        );
        assert!(
            !collect_otel_pipeline(&[resource_for(None, None)])
                .unwrap()
                .declared
        );
    }

    #[test]
    fn only_a_broken_configuration_warns_and_never_with_its_values() {
        let directory = tempfile::tempdir().unwrap();
        let file = |name: &str, content: &str, mode| {
            let path = directory.path().join(name);
            std::fs::write(&path, content).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
            path
        };
        let good = file("good", &"s".repeat(43), 0o600);
        let public = file("public", &"s".repeat(43), 0o644);
        let short = file("short", "secret", 0o600);
        let missing = directory.path().join("secret-missing");
        let url = "http://secret-host:4318";

        assert_eq!(boot(None, Some(&missing)), (false, String::new()));
        assert_eq!(boot(Some(url), Some(&good)), (true, String::new()));
        for (endpoint, token_file, reason) in [
            ("secret", Some(&good), "invalid telemetry endpoint"),
            (
                "http://user:secret@host",
                Some(&good),
                "invalid telemetry endpoint",
            ),
            (url, None, "SYSTEM_TELEMETRY_TOKEN_FILE is not set"),
            (
                url,
                Some(&missing),
                "telemetry credential unreadable: entity not found",
            ),
            (url, Some(&public), "telemetry credential must be private"),
            (url, Some(&short), "invalid telemetry credential"),
        ] {
            let (on, log) = boot(Some(endpoint), token_file.map(|path| path.as_path()));
            assert!(!on, "{reason}");
            assert_eq!(log.lines().count(), 1, "{log}");
            assert!(
                log.trim_end().ends_with(&format!(
                    "WARN system_agent::telemetry: agent telemetry is off: {reason}"
                )),
                "{log}"
            );
            assert!(!log.contains("secret") && !log.contains("sss"), "{log}");
        }
    }
}
