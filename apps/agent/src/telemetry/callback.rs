//! Metadata-only Adam spans sent through the sandbox's signed Studio callback.
use super::{
    batch::{BatchConfig, TelemetryBatcher},
    failures,
};
use crate::client::StudioClient;
use adam::context::{ContextReaderExt, keys::SESSION_KEY};
use opentelemetry::{
    Context, Value as AttributeValue,
    trace::{Status, TraceId},
};
use opentelemetry_sdk::{
    error::{OTelSdkError, OTelSdkResult},
    trace::{Span, SpanData, SpanProcessor},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, UNIX_EPOCH},
};

const AGENT_QUEUE_CAPACITY: usize = 1024;
const AGENT_MAX_BATCH_SIZE: usize = 32;
const AGENT_FLUSH_INTERVAL: Duration = Duration::from_millis(250);
const AGENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const AGENT_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn client() -> Option<StudioClient> {
    let context = adam::context::load_context().ok()?;
    let guard = context.lock();
    let session = guard.get(&SESSION_KEY)?;
    StudioClient::from_callback_session(&adam::SessionInfo {
        id: session.session_id.clone(),
        auth: session.auth.clone(),
        parent: session.parent.clone(),
        turn: session.turn.clone(),
    })
    .ok()
}

#[derive(Default)]
struct TraceClients {
    values: HashMap<TraceId, StudioClient>,
    order: VecDeque<TraceId>,
}

pub(super) struct CallbackProcessor {
    clients: Mutex<TraceClients>,
    batcher: TelemetryBatcher,
    /// The release this process started as, the one `/version` names.
    revision: Option<String>,
}

impl std::fmt::Debug for CallbackProcessor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallbackProcessor")
            .finish_non_exhaustive()
    }
}

impl CallbackProcessor {
    pub(super) fn new() -> anyhow::Result<Self> {
        let handle = tokio::runtime::Handle::try_current()?;
        let batcher = TelemetryBatcher::spawn(
            &handle,
            BatchConfig {
                capability: "telemetry.agent",
                capacity: AGENT_QUEUE_CAPACITY,
                max_batch_size: AGENT_MAX_BATCH_SIZE,
                flush_interval: AGENT_FLUSH_INTERVAL,
                request_timeout: AGENT_REQUEST_TIMEOUT,
            },
        );
        Ok(Self {
            clients: Mutex::new(TraceClients::default()),
            batcher,
            revision: crate::channels::version::version().source_commit.clone(),
        })
    }
}

impl SpanProcessor for CallbackProcessor {
    fn on_start(&self, span: &mut Span, _: &Context) {
        if let (Some(data), Some(client)) = (span.exported_data(), client()) {
            let id = data.span_context.trace_id();
            let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            if !clients.values.contains_key(&id) {
                if clients.values.len() >= 4096
                    && let Some(oldest) = clients.order.pop_front()
                {
                    clients.values.remove(&oldest);
                }
                clients.order.push_back(id);
            }
            clients.values.insert(id, client);
        }
    }

    fn on_end(&self, span: SpanData) {
        let client = self
            .clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values
            .get(&span.span_context.trace_id())
            .cloned()
            .or_else(client);
        let Some(client) = client else { return };
        let mut attributes = span
            .attributes
            .iter()
            .filter_map(|attribute| {
                let key = attribute.key.as_str();
                if !metadata(key) {
                    return None;
                }
                let value = match &attribute.value {
                    AttributeValue::String(value) => {
                        let text = if diagnostic_key(key) {
                            diagnostic(value.as_str(), diagnostic_limit(key))
                        } else {
                            value.to_string()
                        };
                        json!({"stringValue":text})
                    }
                    AttributeValue::Bool(value) => json!({"boolValue":value}),
                    AttributeValue::I64(value) => json!({"intValue":value.to_string()}),
                    AttributeValue::F64(value) if value.is_finite() => json!({"doubleValue":value}),
                    _ => return None,
                };
                Some(json!({"key":key,"value":value}))
            })
            .collect::<Vec<_>>();
        if span.name == "agent.action" {
            describe_action(&span, &mut attributes);
        }
        let role = crate::minion::binding()
            .ok()
            .flatten()
            .map(|binding| {
                if binding.kind == "thread" {
                    "delivery"
                } else {
                    "discovery"
                }
            })
            .unwrap_or("discovery");
        attributes.push(json!({"key":"agent.role","value":{"stringValue":role}}));
        let mut messages = Vec::new();
        for event in span.events.iter().filter(|event| event.name == "exception") {
            for attribute in &event.attributes {
                let key = attribute.key.as_str();
                if !diagnostic_key(key) {
                    continue;
                }
                if let AttributeValue::String(value) = &attribute.value {
                    let value = diagnostic(value.as_str(), diagnostic_limit(key));
                    if key == "exception.message" {
                        messages.push(value);
                    } else if !attributes.iter().any(|a| a["key"] == key) {
                        attributes.push(json!({"key":key,"value":{"stringValue":value}}));
                    }
                }
            }
        }
        let code = match &span.status {
            Status::Ok => 1,
            Status::Error { description } => {
                if messages.is_empty() && !description.is_empty() {
                    messages.push(diagnostic(description, 2048));
                }
                2
            }
            _ => 0,
        };
        if !messages.is_empty() {
            attributes.retain(|a| a["key"] != "exception.message");
            let message = diagnostic(&messages.join("; caused by: "), 2048);
            attributes.push(json!({"key":"exception.message","value":{"stringValue":message}}));
        }
        name_release(&mut attributes, self.revision.as_deref());
        let sample = json!({"name":span.name,"traceId":span.span_context.trace_id().to_string(),
            "spanId":span.span_context.span_id().to_string(),"parentSpanId":span.parent_span_id.to_string(),
            "startTimeUnixNano":span.start_time.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string(),
            "endTimeUnixNano":span.end_time.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string(),
            "attributes":attributes,"status":{"code":code}});
        self.batcher.enqueue(client, sample);
    }

    fn force_flush(&self) -> OTelSdkResult {
        if self.batcher.flush_blocking(AGENT_FLUSH_TIMEOUT) {
            Ok(())
        } else {
            Err(OTelSdkError::InternalFailure(
                "Agent telemetry is still draining".into(),
            ))
        }
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        if self.batcher.flush_blocking(timeout) {
            Ok(())
        } else {
            Err(OTelSdkError::InternalFailure(
                "Agent telemetry is still draining".into(),
            ))
        }
    }
}

/// Names the release that made the span, unless the span already names one.
fn name_release(attributes: &mut Vec<Value>, revision: Option<&str>) {
    if let Some(revision) = revision
        && !attributes.iter().any(|a| a["key"] == "source.revision")
    {
        attributes.push(json!({"key":"source.revision","value":{"stringValue":revision}}));
    }
}

/// Adds a tool call's name, and for a failed one the cause the tool recorded, in place of
/// Adam's single code for every failure.
fn describe_action(span: &SpanData, attributes: &mut Vec<Value>) {
    let text = |key: &str| {
        span.attributes
            .iter()
            .find(|attribute| attribute.key.as_str() == key)
            .map(|attribute| attribute.value.as_str().into_owned())
    };
    let set = |attributes: &mut Vec<Value>, key: &str, value: String| {
        attributes.retain(|attribute| attribute["key"] != key);
        attributes.push(json!({"key":key,"value":{"stringValue":value}}));
    };
    if let Some(name) = text("agent.action.name") {
        set(attributes, "gen_ai.tool.name", name);
    }
    let key = failures::CallKey {
        session: text("agent.run.id").unwrap_or_default(),
        turn: text("agent.turn.id").unwrap_or_default(),
        call: text("agent.action.call_id").unwrap_or_default(),
    };
    if let Some(code) = failures::take(&key)
        && matches!(span.status, Status::Error { .. })
    {
        set(attributes, "error.type", code);
    }
}

pub(super) fn metadata(key: &str) -> bool {
    diagnostic_key(key)
        || key.starts_with("gen_ai.usage.")
        || key.starts_with("agent.usage.")
        || matches!(
            key,
            "gen_ai.operation.name"
                | "gen_ai.agent.name"
                | "gen_ai.request.model"
                | "gen_ai.provider.name"
                | "gen_ai.tool.name"
                | "gen_ai.tool.type"
                | "gen_ai.tool.call.id"
                | "gen_ai.conversation.id"
                | "agent.session.id"
                | "agent.root_session.id"
                | "agent.turn.id"
                | "agent.invocation.role"
                | "agent.action.id"
                | "agent.step.index"
                | "operation.name"
                | "resource.name"
                | "error.type"
                | "error.code"
                | "exception.type"
                | "workflow.name"
                | "workflow.id"
                | "rpc.system"
                | "rpc.method"
                | "conversation.id"
                | "mcp.tool.name"
                | "mcp.outcome"
                | "mcp.duration_ms"
                | "mcp.first_response_ms"
                | "mcp.first_result_ms"
                | "mcp.first_progress_ms"
                | "mcp.connection.name"
                | "mcp.queue.duration_ms"
                | "mcp.cache_hit"
                | "mcp.attempt"
                | "mcp.protocol.negotiated_version"
                | "mcp.method"
                | "mcp.tool"
                | "mcp.transport"
                | "mcp.protocol.version"
                | "mcp.direction"
                | "mcp.error.code"
                | "server.address"
                | "http.response.status_code"
        )
}

fn diagnostic_key(key: &str) -> bool {
    matches!(
        key,
        "exception.message"
            | "exception.stacktrace"
            | "exception.type"
            | "error.type"
            | "error.code"
            | "code.filepath"
            | "code.file.path"
            | "code.function"
            | "code.function.name"
            | "code.lineno"
            | "code.line.number"
            | "source.revision"
            | "service.version"
    )
}

fn diagnostic_limit(key: &str) -> usize {
    match key {
        "exception.stacktrace" => 8192,
        "exception.message" => 2048,
        _ => 256,
    }
}

/// Redact diagnostic text before it crosses the sandbox boundary. Studio applies
/// its canonical error sanitizer again before either storage destination.
fn diagnostic(value: &str, limit: usize) -> String {
    let value = crate::redaction::text(value);
    let mut quoted = None;
    let mut unquoted = String::new();
    for character in value.chars() {
        if let Some(quote) = quoted {
            if character == quote {
                quoted = None;
            }
        } else if matches!(character, '\'' | '"') {
            quoted = Some(character);
            unquoted.push_str("[redacted]");
        } else {
            unquoted.push(character);
        }
    }
    let mut hide_next = false;
    let words = unquoted
        .split_whitespace()
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            let sensitive = [
                "token",
                "password",
                "secret",
                "authorization",
                "credential",
                "api_key",
                "apikey",
                "access_key",
                "private_key",
            ]
            .iter()
            .any(|key| lower.contains(key));
            let assigned = sensitive && (word.contains('=') || word.contains(':'));
            let opaque = word.len() >= 48
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_+/=-".contains(&byte));
            let uuid = word.len() >= 36
                && word.bytes().filter(|byte| *byte == b'-').count() == 4
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
            let hide = hide_next
                || assigned
                || opaque
                || uuid
                || word.contains("://")
                || word.contains('@');
            hide_next = lower == "bearer"
                || sensitive && (!assigned || word.ends_with('=') || word.ends_with(':'))
                || hide_next && matches!(word, "=" | ":");
            if hide { "[redacted]" } else { word }
        })
        .collect::<Vec<_>>()
        .join(" ");
    words.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry::{
        KeyValue,
        trace::{SpanContext, SpanId, SpanKind},
    };

    fn action(turn: &str, status: Status) -> SpanData {
        SpanData {
            span_context: SpanContext::empty_context(),
            parent_span_id: SpanId::INVALID,
            parent_span_is_remote: false,
            span_kind: SpanKind::Internal,
            name: "agent.action".into(),
            start_time: UNIX_EPOCH,
            end_time: UNIX_EPOCH,
            attributes: vec![
                KeyValue::new("agent.run.id", "callback-test"),
                KeyValue::new("agent.turn.id", turn.to_owned()),
                KeyValue::new("agent.action.call_id", "search:0"),
                KeyValue::new("agent.action.name", "search"),
                KeyValue::new("error.type", "ACTION_RESULT_FAILED"),
            ],
            dropped_attributes_count: 0,
            events: Default::default(),
            links: Default::default(),
            status,
            instrumentation_scope: Default::default(),
        }
    }

    fn described(span: &SpanData) -> HashMap<String, String> {
        let mut attributes =
            vec![json!({"key":"error.type","value":{"stringValue":"ACTION_RESULT_FAILED"}})];
        describe_action(span, &mut attributes);
        attributes
            .iter()
            .map(|attribute| {
                (
                    attribute["key"].as_str().unwrap().to_owned(),
                    attribute["value"]["stringValue"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn a_span_names_the_release_once_and_only_when_it_is_known() {
        let releases = |own: Option<&str>, revision: Option<&str>| {
            let mut attributes = own
                .map(|own| json!({"key":"source.revision","value":{"stringValue":own}}))
                .into_iter()
                .collect::<Vec<_>>();
            name_release(&mut attributes, revision);
            attributes
                .iter()
                .map(|attribute| {
                    attribute["value"]["stringValue"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(releases(None, Some("abc123")), ["abc123"]);
        assert_eq!(releases(Some("own"), Some("abc123")), ["own"]);
        assert!(releases(None, None).is_empty());
    }

    #[tokio::test]
    async fn a_span_reaches_studio_with_the_release_the_version_route_names() {
        use crate::telemetry::batch::tests::{ENV_LOCK, OPS_PATH};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let _guard = ENV_LOCK.lock().await;
        let studio = MockServer::start().await;
        Mock::given(path(OPS_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"accepted": true})))
            .mount(&studio)
            .await;
        let _env = crate::budgets::smoke::StudioEnvironment::start(&studio.uri()).await;
        let started = CallbackProcessor::new().unwrap();
        assert_eq!(
            started.revision,
            crate::channels::version::version().source_commit
        );
        // A test executable has no release of its own, so name one.
        let processor = CallbackProcessor {
            revision: Some("abc123".into()),
            ..started
        };
        let span = action("release", Status::Ok);
        processor.clients.lock().unwrap().values.insert(
            span.span_context.trace_id(),
            StudioClient::for_tests_at(&format!("{}/", studio.uri())),
        );
        processor.on_end(span);
        assert!(processor.batcher.flush_async(Duration::from_secs(5)).await);
        let requests = studio.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        let sent = body["arguments"].to_string();
        assert!(
            sent.contains(r#"{"key":"source.revision","value":{"stringValue":"abc123"}}"#),
            "{sent}"
        );
    }

    #[test]
    fn a_failed_tool_call_names_its_tool_and_its_cause() {
        failures::record(
            failures::CallKey {
                session: "callback-test".into(),
                turn: "one".into(),
                call: "search:0".into(),
            },
            "search_query_missing".into(),
        );
        let failed = described(&action("one", Status::error("")));
        assert_eq!(failed["gen_ai.tool.name"], "search");
        assert_eq!(failed["error.type"], "search_query_missing");
        assert_eq!(failed.len(), 2, "one value for each key");
        // The same call ID in a later turn is another call: Adam's own code stays.
        let other = described(&action("two", Status::error("")));
        assert_eq!(other["error.type"], "ACTION_RESULT_FAILED");
    }
}
