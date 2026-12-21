//! The existing Adam instrumentation pipeline exports metadata to scoped Signals ingestion.
use adam_tracing::{
    exporters::otlp_http_proto_span_processor,
    otel_declaration::{OtelIntegrationOptions, otel_integration},
    span_export_policy::{SpanExportDecision, SpanExportPolicy},
};
use std::{
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::Arc,
};

/// Called by the compiled instrumentation slot, using the normal Adam lifecycle.
pub fn integration() -> adam::Export {
    let configure = || -> anyhow::Result<adam::Export> {
        if crate::minion::active() {
            return Ok(otel_integration(
                "signals",
                OtelIntegrationOptions {
                    span_processors: vec![Arc::new(callback::CallbackProcessor::new()?)],
                    export_policy: vec![SpanExportPolicy {
                        span: Some(Arc::new(|_| SpanExportDecision::Redact {
                            inputs: true,
                            // This destination has only CallbackProcessor, which projects
                            // fixed metadata and sanitized exception fields before enqueue.
                            // Keep exception descriptions available to that projection.
                            outputs: false,
                        })),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ));
        }
        let endpoint = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")?;
        let parsed = url::Url::parse(&endpoint)?;
        anyhow::ensure!(
            matches!(parsed.scheme(), "http" | "https")
                && parsed.host_str().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none(),
            "invalid telemetry endpoint"
        );
        // A platform producer environment names its private token file, as before; without
        // one, the standard header carries the token.
        let token = match std::env::var_os("SYSTEM_TELEMETRY_TOKEN_FILE") {
            Some(_) => token_file()?,
            None => {
                system_otlp_export::authorization(&std::env::var("OTEL_EXPORTER_OTLP_HEADERS")?)
                    .ok_or_else(|| anyhow::anyhow!("invalid telemetry header"))?
            }
        };
        let token = token.as_str();
        let processor = span_processor(
            format!("{}/v1/traces", endpoint.trim_end_matches('/')),
            format!("Bearer {token}"),
        )?;
        Ok(otel_integration(
            "signals",
            OtelIntegrationOptions {
                span_processors: vec![processor],
                export_policy: vec![SpanExportPolicy {
                    span: Some(Arc::new(|_| SpanExportDecision::Redact {
                        inputs: true,
                        outputs: true,
                    })),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ))
    };
    match configure() {
        Ok(provider) => provider,
        Err(_) => adam::instrumentation::disable_instrumentation(),
    }
}

fn token_file() -> anyhow::Result<String> {
    let path = std::env::var("SYSTEM_TELEMETRY_TOKEN_FILE")?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    anyhow::ensure!(
        file.metadata()?.is_file() && file.metadata()?.permissions().mode() & 0o777 == 0o600,
        "telemetry credential must be private"
    );
    let mut token = String::new();
    file.take(512).read_to_string(&mut token)?;
    let token = token.trim().to_owned();
    anyhow::ensure!(token.len() == 43, "invalid telemetry credential");
    Ok(token)
}

/// The batching span processor for scoped Signals ingestion. Inside the serving runtime it
/// exports with the shared OTLP client, which trusts a private origin's CA when
/// `OTEL_EXPORTER_OTLP_CERTIFICATE` names one; outside a runtime (a compile step that records
/// no spans) it keeps the Adam default.
fn span_processor(
    url: String,
    authorization: String,
) -> anyhow::Result<Arc<dyn opentelemetry_sdk::trace::SpanProcessor>> {
    use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
    if tokio::runtime::Handle::try_current().is_err() {
        return Ok(otlp_http_proto_span_processor(
            url,
            [("Authorization".into(), authorization)],
        )?);
    }
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(system_otlp_export::client_from_env()?)
        .with_endpoint(url)
        .with_protocol(opentelemetry_otlp::Protocol::HttpBinary)
        .with_headers(std::collections::HashMap::from([(
            "Authorization".to_string(),
            authorization,
        )]))
        .with_timeout(adam_tracing::exporters::DEFAULT_OTLP_EXPORT_TIMEOUT)
        .build()?;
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
