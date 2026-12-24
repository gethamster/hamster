//! Cloud Logging-compatible structured JSON logging for Studio.
//!
//! Controlled by `STUDIO_LOG_FORMAT=json|text`. When unset, defaults to `json`
//! if stdout is not a terminal (e.g. GKE / container logs) and `text` when
//! stdout is an interactive terminal for readable local development.

use chrono::SecondsFormat;
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fmt,
    io::{self, IsTerminal, Write},
    sync::Arc,
};
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{EnvFilter, Layer, layer::Context, prelude::*, registry::LookupSpan};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogFormat {
    Json,
    Text,
}

/// Resolves the log format from `STUDIO_LOG_FORMAT` and whether stdout is a TTY.
pub fn resolve_format(env_value: Option<&str>, is_terminal: bool) -> LogFormat {
    match env_value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("json") => LogFormat::Json,
        Some(v) if v.eq_ignore_ascii_case("text") => LogFormat::Text,
        _ if is_terminal => LogFormat::Text,
        _ => LogFormat::Json,
    }
}

/// Default `EnvFilter` when `RUST_LOG` is unset.
pub fn default_env_filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        // `system_identity` says why an identity call failed; `studio` does not match it.
        // `studio_core=info` keeps shared middleware spans enabled alongside `studio=info`.
        EnvFilter::new(
            "studio=info,studio_core=info,studio_db=info,tower_http=info,system_identity=warn",
        )
    })
}

/// Initializes the global tracing subscriber with Cloud Logging JSON or plain text,
/// plus `platform_telemetry::ErrorLayer`.
pub fn init() {
    let format = resolve_format(
        std::env::var("STUDIO_LOG_FORMAT").ok().as_deref(),
        io::stdout().is_terminal(),
    );
    let filter = default_env_filter();
    match format {
        LogFormat::Json => {
            tracing_subscriber::registry()
                .with(CloudLoggingJsonLayer::stdout().with_filter(filter))
                .with(
                    crate::platform_telemetry::ErrorLayer
                        .with_filter(tracing_subscriber::filter::LevelFilter::WARN),
                )
                .init();
        }
        LogFormat::Text => {
            tracing_subscriber::registry()
                .with(tracing_subscriber::fmt::layer().with_filter(filter))
                .with(
                    crate::platform_telemetry::ErrorLayer
                        .with_filter(tracing_subscriber::filter::LevelFilter::WARN),
                )
                .init();
        }
    }
}

/// Maps `tracing::Level` to Google Cloud Logging `LogSeverity`.
pub fn cloud_severity(level: &Level) -> &'static str {
    match *level {
        Level::ERROR => "ERROR",
        Level::WARN => "WARNING",
        Level::INFO => "INFO",
        Level::DEBUG | Level::TRACE => "DEBUG",
    }
}

#[derive(Default)]
struct SpanFields(BTreeMap<String, Value>);

struct JsonVisitor(BTreeMap<String, Value>);

impl JsonVisitor {
    fn new() -> Self {
        Self(BTreeMap::new())
    }
}

impl Visit for JsonVisitor {
    fn record_f64(&mut self, field: &Field, value: f64) {
        if let Some(num) = serde_json::Number::from_f64(value) {
            self.0.insert(field.name().to_owned(), Value::Number(num));
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0
            .insert(field.name().to_owned(), Value::Number(value.into()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0
            .insert(field.name().to_owned(), Value::Number(value.into()));
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.0
            .insert(field.name().to_owned(), Value::String(value.to_string()));
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.0
            .insert(field.name().to_owned(), Value::String(value.to_string()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().to_owned(), Value::Bool(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0
            .insert(field.name().to_owned(), Value::String(value.to_owned()));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.0
            .insert(field.name().to_owned(), Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), Value::String(format!("{value:?}")));
    }
}

/// Tracing layer emitting one flat Cloud Logging-compatible JSON object per line,
/// with top-level `severity`, `timestamp`, `target`, `message`, active span fields
/// (such as `onboarding_session_id`, `request_id`, `trace_id`, `user_id`, `org_id`),
/// and event fields.
pub struct CloudLoggingJsonLayer<W = fn() -> io::Stdout> {
    make_writer: Arc<W>,
}

impl CloudLoggingJsonLayer<fn() -> io::Stdout> {
    pub fn stdout() -> Self {
        Self {
            make_writer: Arc::new(io::stdout as fn() -> io::Stdout),
        }
    }
}

impl<W, Out> CloudLoggingJsonLayer<W>
where
    W: Fn() -> Out + Send + Sync + 'static,
    Out: Write,
{
    #[cfg(test)]
    pub fn with_writer(make_writer: W) -> Self {
        Self {
            make_writer: Arc::new(make_writer),
        }
    }
}

impl<S, W, Out> Layer<S> for CloudLoggingJsonLayer<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: Fn() -> Out + Send + Sync + 'static,
    Out: Write,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            let mut visitor = JsonVisitor::new();
            attrs.record(&mut visitor);
            span.extensions_mut().insert(SpanFields(visitor.0));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            let mut visitor = JsonVisitor::new();
            values.record(&mut visitor);
            let mut extensions = span.extensions_mut();
            if let Some(fields) = extensions.get_mut::<SpanFields>() {
                fields.0.extend(visitor.0);
            } else {
                extensions.insert(SpanFields(visitor.0));
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let metadata = event.metadata();
        let mut record = Map::new();
        record.insert(
            "timestamp".into(),
            Value::String(chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
        );
        record.insert(
            "severity".into(),
            Value::String(cloud_severity(metadata.level()).into()),
        );
        record.insert("target".into(), Value::String(metadata.target().into()));

        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                if let Some(fields) = span.extensions().get::<SpanFields>() {
                    for (k, v) in &fields.0 {
                        record.insert(k.clone(), v.clone());
                    }
                }
            }
        }

        let mut visitor = JsonVisitor::new();
        event.record(&mut visitor);
        for (k, v) in visitor.0 {
            record.insert(k, v);
        }

        if let Ok(mut line) = serde_json::to_string(&Value::Object(record)) {
            line.push('\n');
            let mut writer = (self.make_writer)();
            let _ = writer.write_all(line.as_bytes());
        }
    }
}

/// Call before a test captures its own thread's log.
///
/// While one capture is the only subscriber, `tracing` asks the thread that first reaches a log
/// line whether anybody wants it. A test beside it without a capture answers no, and the line
/// stays off for the capture too. With two more subscribers alive, every line stays on.
#[cfg(test)]
pub(crate) fn keep_log_lines_for_captures() {
    static KEPT: std::sync::LazyLock<[tracing::Dispatch; 2]> = std::sync::LazyLock::new(|| {
        [(); 2].map(|()| tracing::Dispatch::new(tracing_subscriber::registry()))
    });
    std::sync::LazyLock::force(&KEPT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn resolve_format_respects_env_and_tty_default() {
        assert_eq!(resolve_format(Some("json"), true), LogFormat::Json);
        assert_eq!(resolve_format(Some("JSON"), true), LogFormat::Json);
        assert_eq!(resolve_format(Some("text"), false), LogFormat::Text);
        assert_eq!(resolve_format(None, false), LogFormat::Json);
        assert_eq!(resolve_format(None, true), LogFormat::Text);
        assert_eq!(resolve_format(Some(""), false), LogFormat::Json);
    }

    #[test]
    fn json_layer_emits_top_level_severity_and_span_fields() {
        let buf = SharedBuf::default();
        let writer_buf = buf.clone();
        let subscriber =
            tracing_subscriber::registry().with(CloudLoggingJsonLayer::with_writer(move || {
                writer_buf.clone()
            }));

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "http",
                onboarding_session_id = "11111111-2222-4333-8444-555555555555",
                request_id = "req-1",
                trace_id = "0123456789abcdef0123456789abcdef",
                user_id = tracing::field::Empty,
            );
            let _entered = span.enter();
            studio_core::onboarding::record_actor(
                Some(uuid::Uuid::parse_str("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee").unwrap()),
                None,
            );
            tracing::warn!(
                target: "studio::onboarding",
                event = "onboarding.auth_login",
                outcome = "rejected",
                error_code = "invalid_credentials",
                "password login rejected"
            );
            tracing::error!(target: "studio::onboarding", event = "onboarding.test_err", "boom");
            tracing::info!(target: "studio::onboarding", event = "onboarding.test_info", "ok");
        });

        let raw = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid JSON line"))
            .collect();
        assert_eq!(lines.len(), 3);

        assert_eq!(lines[0]["severity"], "WARNING");
        assert_eq!(lines[0]["target"], "studio::onboarding");
        assert_eq!(lines[0]["event"], "onboarding.auth_login");
        assert_eq!(
            lines[0]["onboarding_session_id"],
            "11111111-2222-4333-8444-555555555555"
        );
        assert_eq!(lines[0]["user_id"], "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee");
        assert_eq!(lines[0]["request_id"], "req-1");
        assert_eq!(lines[0]["trace_id"], "0123456789abcdef0123456789abcdef");
        assert_eq!(lines[0]["outcome"], "rejected");
        assert_eq!(lines[0]["error_code"], "invalid_credentials");
        assert_eq!(lines[0]["message"], "password login rejected");
        assert!(lines[0]["timestamp"].as_str().is_some());

        assert_eq!(lines[1]["severity"], "ERROR");
        assert_eq!(lines[2]["severity"], "INFO");
    }

    #[test]
    fn mcp_trace_finish_emits_linked_onboarding_json_log() {
        let buf = SharedBuf::default();
        let writer_buf = buf.clone();
        let subscriber =
            tracing_subscriber::registry().with(CloudLoggingJsonLayer::with_writer(move || {
                writer_buf.clone()
            }));

        let osid = "22222222-3333-4444-8555-666666666666";
        let grant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let org_id = uuid::Uuid::new_v4();
        let project_id = uuid::Uuid::new_v4();
        studio_core::onboarding::link_oauth_grant(grant_id, "Claude Code", osid);

        tracing::subscriber::with_default(subscriber, || {
            let linked = studio_core::onboarding::lookup_oauth_grant(grant_id).unwrap();
            let trace = crate::system_mcp::telemetry::Trace::new("inbound", "tools/call");
            trace.set_grant_context(
                user_id,
                org_id,
                project_id,
                "dcr_demo",
                Some(linked.client_name),
                Some(linked.onboarding_session_id),
            );
            trace.request(
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read","arguments":{"path":"ontology/help"}}}"#,
            );
            trace.result(&serde_json::json!({
                "isError": true,
                "structuredContent": {"error": {"code": "forbidden", "message": "denied"}}
            }));
            trace.finish(true);
        });

        let raw = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let line: Value = serde_json::from_str(raw.lines().next().expect("log line")).unwrap();
        assert_eq!(line["severity"], "WARNING");
        assert_eq!(line["target"], "studio::onboarding");
        assert_eq!(line["event"], "onboarding.mcp_call");
        assert_eq!(line["channel"], "agent");
        assert_eq!(line["onboarding_session_id"], osid);
        assert_eq!(line["user_id"], user_id.to_string());
        assert_eq!(line["org_id"], org_id.to_string());
        assert_eq!(line["project_id"], project_id.to_string());
        assert_eq!(line["client_id"], "dcr_demo");
        assert_eq!(line["client_name"], "Claude Code");
        assert_eq!(line["tool"], "read");
        assert_eq!(line["route"], "read ontology/help");
        assert_eq!(line["is_error"], true);
        assert_eq!(line["error_code"], "forbidden");
    }

    #[tokio::test]
    async fn default_env_filter_preserves_onboarding_middleware_span_fields() {
        use axum::{Router, body::Body, http::Request, routing::get};
        use tower::ServiceExt;
        use tracing::instrument::WithSubscriber;

        let buf = SharedBuf::default();
        let writer_buf = buf.clone();
        let subscriber = tracing_subscriber::registry().with(
            CloudLoggingJsonLayer::with_writer(move || writer_buf.clone())
                .with_filter(default_env_filter()),
        );

        let osid = "33333333-4444-4555-8666-777777777777";
        let user_id = uuid::Uuid::new_v4();
        let org_id = uuid::Uuid::new_v4();
        let app = Router::new()
            .route(
                "/api/test",
                get(move || async move {
                    studio_core::onboarding::record_actor(Some(user_id), Some(org_id));
                    tracing::info!(
                        target: studio_core::onboarding::LOG_TARGET,
                        event = "onboarding.test_filtered",
                        outcome = "ok",
                        "filtered span check"
                    );
                    "ok"
                }),
            )
            .layer(axum::middleware::from_fn(
                studio_core::onboarding::middleware,
            ));

        let resp = app
            .oneshot(
                Request::get("/api/test")
                    .header(studio_core::onboarding::HEADER_NAME, osid)
                    .header("x-request-id", "req-filter-check")
                    .header(
                        "traceparent",
                        "00-abcdef0123456789abcdef0123456789-1234567890abcdef-01",
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .with_subscriber(subscriber)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);

        let raw = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let line: Value = serde_json::from_str(raw.lines().next().expect("emitted JSON line"))
            .expect("valid JSON");
        assert_eq!(line["severity"], "INFO");
        assert_eq!(line["target"], "studio::onboarding");
        assert_eq!(line["event"], "onboarding.test_filtered");
        assert_eq!(line["onboarding_session_id"], osid);
        assert_eq!(line["request_id"], "req-filter-check");
        assert_eq!(line["trace_id"], "abcdef0123456789abcdef0123456789");
        assert_eq!(line["user_id"], user_id.to_string());
        assert_eq!(line["org_id"], org_id.to_string());
    }
}
