//! Request and background-operation telemetry for the hosted platform services.
mod export;
mod reports;

use axum::{body::HttpBody, extract::Request, middleware::Next, response::Response};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    future::Future,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tracing::{Event, Subscriber, field::Visit};
use tracing_subscriber::{Layer, layer::Context};
use uuid::Uuid;

static SINK: OnceLock<mpsc::Sender<Observation>> = OnceLock::new();
tokio::task_local! { static ACTIVE: RefCell<Observation>; }

#[derive(Clone)]
pub struct TraceContext {
    trace_id: String,
    span_id: String,
}

impl TraceContext {
    pub fn from_header(header: &str) -> Option<Self> {
        let fields: Vec<_> = header.split('-').collect();
        if fields.len() != 4
            || fields[0] != "00"
            || fields[1].len() != 32
            || fields[2].len() != 16
            || !fields[1..3].iter().all(|value| {
                value.bytes().all(|b| b.is_ascii_hexdigit()) && value.bytes().any(|b| b != b'0')
            })
        {
            return None;
        }
        Some(Self {
            trace_id: fields[1].to_ascii_lowercase(),
            span_id: fields[2].to_ascii_lowercase(),
        })
    }
}

#[derive(Clone)]
pub(crate) struct Observation {
    emit_on_drop: bool,
    name: String,
    operation: String,
    context: TraceContext,
    parent_span: Option<String>,
    started: Instant,
    duration: Duration,
    timestamp: chrono::DateTime<chrono::Utc>,
    outcome: String,
    error_code: String,
    error_type: String,
    message: Option<String>,
    attributes: BTreeMap<String, Value>,
    completed: bool,
}

impl Drop for Observation {
    fn drop(&mut self) {
        if !self.emit_on_drop {
            return;
        }
        if let Some(sink) = SINK.get() {
            let mut observation = Self {
                emit_on_drop: false,
                name: self.name.clone(),
                operation: self.operation.clone(),
                context: self.context.clone(),
                parent_span: self.parent_span.clone(),
                started: self.started,
                duration: self.started.elapsed(),
                timestamp: self.timestamp,
                outcome: self.outcome.clone(),
                error_code: self.error_code.clone(),
                error_type: self.error_type.clone(),
                message: self.message.clone(),
                attributes: self.attributes.clone(),
                completed: true,
            };
            if !self.completed {
                observation.outcome = "cancelled".into();
                observation.error_code = "cancelled".into();
            }
            // Sending is deliberately nonblocking; the exporter never holds a request open.
            if let Err(error) = sink.try_send(observation) {
                // Do not recursively send an observation for exporter saturation.
                drop(error.into_inner());
                eprintln!("platform telemetry queue full or closed; observation dropped");
            }
        }
    }
}

/// Start the configured exporters once per process. Missing configuration leaves serving enabled.
pub fn start(component: &'static str) {
    if SINK.get().is_some() {
        return;
    }
    match export::Config::from_env(component) {
        Ok(Some(config)) => {
            let (sender, receiver) = mpsc::channel(2048);
            if SINK.set(sender).is_ok() {
                tokio::spawn(export::run(config, receiver));
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!("platform telemetry configuration unavailable: {error}"),
    }
}

/// Instrument a logical operation through completion or cancellation.
pub async fn scope<F: Future>(
    name: &str,
    operation: &str,
    parent: Option<TraceContext>,
    future: F,
) -> F::Output {
    let parent = parent.or_else(|| {
        ACTIVE
            .try_with(|active| active.borrow().context.clone())
            .ok()
    });
    let observation = Observation {
        emit_on_drop: true,
        name: name.into(),
        operation: operation.into(),
        context: TraceContext {
            trace_id: parent
                .as_ref()
                .map(|p| p.trace_id.clone())
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string()),
            span_id: Uuid::new_v4().simple().to_string()[..16].into(),
        },
        parent_span: parent.map(|p| p.span_id),
        started: Instant::now(),
        duration: Duration::ZERO,
        timestamp: chrono::Utc::now(),
        outcome: "success".into(),
        error_code: String::new(),
        error_type: String::new(),
        message: None,
        attributes: BTreeMap::new(),
        completed: false,
    };
    ACTIVE
        .scope(RefCell::new(observation), async {
            let value = future.await;
            let _ = ACTIVE.try_with(|active| active.borrow_mut().completed = true);
            value
        })
        .await
}

pub fn attribute(name: &str, value: impl Into<Value>) {
    let _ = ACTIVE.try_with(|active| {
        active
            .borrow_mut()
            .attributes
            .insert(name.into(), value.into());
    });
}

pub fn operation(name: &str) {
    let _ = ACTIVE.try_with(|active| active.borrow_mut().operation = name.into());
}

pub fn failure(outcome: &str, code: &str, error_type: &str, message: &str) {
    let _ = ACTIVE.try_with(|active| {
        let mut observation = active.borrow_mut();
        observation.outcome = outcome.into();
        observation.error_code = code.into();
        observation.error_type = error_type.into();
        observation.message = Some(export::sanitize(message));
    });
}

pub fn traceparent() -> Option<String> {
    ACTIVE
        .try_with(|active| {
            let c = &active.borrow().context;
            format!("00-{}-{}-01", c.trace_id, c.span_id)
        })
        .ok()
}

/// Covers transport/authentication failures as well as successful API calls.
pub async fn observe_http(request: Request, next: Next) -> Response {
    let parent = request
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .and_then(TraceContext::from_header);
    let method = request.method().as_str().to_owned();
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str())
        .unwrap_or("unmatched")
        .to_owned();
    let path = request.uri().path().to_owned();
    let operation = if path == "/mcp" {
        "mcp/transport"
    } else if path.starts_with("/oauth/") || path.starts_with("/.well-known/") {
        "oauth/request"
    } else {
        "http/request"
    };
    scope("http.request", operation, parent, async move {
        attribute("http.request.method", method);
        attribute("http.route", route);
        let response = next.run(request).await;
        let status = response.status();
        attribute("http.response.status_code", status.as_u16());
        let classified = ACTIVE
            .try_with(|active| !active.borrow().error_code.is_empty())
            .unwrap_or(false);
        if !classified && status.is_server_error() {
            failure(
                "platform_error",
                "http_server_error",
                "http",
                "HTTP server error",
            );
        } else if !classified && status.is_client_error() {
            failure(
                "rejected",
                "http_client_error",
                "http",
                "HTTP request rejected",
            );
        }
        if let Some(status) = response
            .headers()
            .get("grpc-status")
            .and_then(|value| value.to_str().ok())
            .filter(|status| *status != "0")
        {
            let (outcome, message) = grpc_outcome(status);
            failure(outcome, &format!("grpc_{status}"), "grpc", message);
        }
        let observation = ACTIVE
            .try_with(|active| {
                let mut active = active.borrow_mut();
                let mut observation = active.clone();
                active.emit_on_drop = false;
                observation.completed = false;
                observation
            })
            .ok();
        let (parts, body) = response.into_parts();
        let completed = body.is_end_stream();
        let mut observed = ObservedBody { body, observation };
        if completed {
            observed.finish();
        }
        Response::from_parts(parts, axum::body::Body::new(observed))
    })
    .await
}

/// Expected gateway answers are rejections; the rest are platform faults.
///
/// Only NOT_FOUND (presence lookups) and ALREADY_EXISTS (idempotent creates)
/// are expected. Callers are already authorized before the gateway is reached,
/// and some calls carry the platform's own token, so INVALID_ARGUMENT,
/// PERMISSION_DENIED and UNAUTHENTICATED from upstream mean a platform fault.
fn grpc_outcome(status: &str) -> (&'static str, &'static str) {
    match status {
        "5" | "6" => ("rejected", "gRPC request rejected"),
        _ => ("platform_error", "gRPC operation failed"),
    }
}

struct ObservedBody {
    body: axum::body::Body,
    observation: Option<Observation>,
}

impl ObservedBody {
    fn finish(&mut self) {
        if let Some(mut observation) = self.observation.take() {
            observation.completed = true;
        }
    }
}

impl HttpBody for ObservedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let frame = std::pin::Pin::new(&mut this.body).poll_frame(context);
        match &frame {
            std::task::Poll::Ready(Some(Ok(frame))) => {
                if let Some(observation) = &mut this.observation {
                    if frame.is_data()
                        && !observation
                            .attributes
                            .contains_key("http.response.first_byte_ms")
                    {
                        observation.attributes.insert(
                            "http.response.first_byte_ms".into(),
                            json!(observation.started.elapsed().as_secs_f64() * 1000.0),
                        );
                    }
                    if let Some(status) = frame
                        .trailers_ref()
                        .and_then(|trailers| trailers.get("grpc-status"))
                        .and_then(|value| value.to_str().ok())
                        .filter(|status| *status != "0")
                    {
                        let (outcome, message) = grpc_outcome(status);
                        observation.outcome = outcome.into();
                        observation.error_code = format!("grpc_{status}");
                        observation.error_type = "grpc".into();
                        observation.message = Some(message.into());
                    }
                }
                // Trailers are the final frame; servers stop polling once they are sent.
                if frame.is_trailers() || this.body.is_end_stream() {
                    this.finish();
                }
            }
            std::task::Poll::Ready(Some(Err(_))) => {
                if let Some(observation) = &mut this.observation {
                    observation.outcome = "platform_error".into();
                    observation.error_code = "stream_failed".into();
                    observation.error_type = "transport".into();
                    observation.message = Some("Response stream failed".into());
                }
                this.finish();
            }
            std::task::Poll::Ready(None) => this.finish(),
            std::task::Poll::Pending => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

/// Export background errors through the same configured service pipeline.
pub struct ErrorLayer;

#[derive(Default)]
struct ErrorFields {
    message: String,
    error: String,
}
impl Visit for ErrorFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        }
        if matches!(field.name(), "error" | "err" | "e") {
            self.error = format!("{value:?}");
        }
    }
}
impl<S: Subscriber> Layer<S> for ErrorLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if *event.metadata().level() != tracing::Level::ERROR {
            return;
        }
        let Some(sink) = SINK.get() else {
            return;
        };
        let mut fields = ErrorFields::default();
        event.record(&mut fields);
        let parent = ACTIVE
            .try_with(|active| active.borrow().context.clone())
            .ok();
        let context = TraceContext {
            trace_id: parent
                .as_ref()
                .map(|p| p.trace_id.clone())
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string()),
            span_id: Uuid::new_v4().simple().to_string()[..16].into(),
        };
        let mut attributes = BTreeMap::new();
        attributes.insert("code.file.path".into(), json!(event.metadata().file()));
        attributes.insert("code.line.number".into(), json!(event.metadata().line()));
        let observation = Observation {
            emit_on_drop: false,
            name: "service.error".into(),
            operation: "background/error".into(),
            context,
            parent_span: parent.map(|p| p.span_id),
            started: Instant::now(),
            duration: Duration::ZERO,
            timestamp: chrono::Utc::now(),
            outcome: "platform_error".into(),
            error_code: "internal".into(),
            error_type: event.metadata().target().into(),
            message: Some(export::sanitize(&format!(
                "{} {}",
                fields.message, fields.error
            ))),
            attributes,
            completed: true,
        };
        if let Err(error) = sink.try_send(observation) {
            drop(error.into_inner());
        }
    }
}
