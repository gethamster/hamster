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
        let token = token.trim();
        anyhow::ensure!(token.len() == 43, "invalid telemetry credential");
        let processor = otlp_http_proto_span_processor(
            format!("{}/v1/traces", endpoint.trim_end_matches('/')),
            [("Authorization".into(), format!("Bearer {token}"))],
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

pub(crate) mod inference;

mod batch;
mod callback;
