use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{Layer, layer::Context};

/// Capture structural service failures through the service's existing logging path.
pub struct ErrorLayer;

#[derive(Default)]
struct Failure {
    message: String,
    error: String,
}
impl Visit for Failure {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            "error" | "error_type" => self.error = format!("{value:?}"),
            _ => {}
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message = value.to_owned(),
            "error" | "error_type" => self.error = value.to_owned(),
            _ => {}
        }
    }
}
impl<S: Subscriber> Layer<S> for ErrorLayer {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let metadata = event.metadata();
        if metadata.target().contains("platform_telemetry") {
            return;
        }
        if !matches!(
            *metadata.level(),
            tracing::Level::ERROR | tracing::Level::WARN
        ) {
            return;
        }
        let mut failure = Failure::default();
        event.record(&mut failure);
        if *metadata.level() != tracing::Level::ERROR && failure.error.is_empty() {
            return;
        }
        let operation = metadata.target().replace("::", "/");
        let message = if failure.error.is_empty() {
            failure.message
        } else {
            format!("{}: {}", failure.message, failure.error)
        };
        let mut error = super::capture::error_record(
            "studio",
            &operation,
            "internal",
            "service.error",
            &message,
            None,
        );
        if let Some(file) = metadata.file() {
            error.stacktrace = Some(format!("{}:{}", file, metadata.line().unwrap_or_default()));
        }
        // Errors about telemetry itself stay local, so a failing receiver cannot feed itself.
        if *metadata.level() == tracing::Level::ERROR
            && !metadata.target().contains("telemetry")
            && !metadata.target().contains("otlp")
            && crate::telemetry_http::own::exports_errors()
        {
            crate::telemetry_http::own::error_log(crate::telemetry_http::own::ErrorLog {
                error_type: &error.operation,
                message: &super::sanitize_own_error(&message),
                location: error.stacktrace.as_deref(),
            });
        }
        if let Some(window) = super::CAPTURE
            .lock()
            .expect("platform telemetry capture lock")
            .window(super::minute_at(error.first_seen))
        {
            window.error(error);
        }
    }
}
