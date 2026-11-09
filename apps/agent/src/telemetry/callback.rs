//! Metadata-only Adam spans sent through the sandbox's signed Studio callback.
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
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};
use tokio::sync::mpsc;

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
    sender: mpsc::Sender<(StudioClient, Value)>,
    pending: Arc<AtomicUsize>,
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
        let (sender, mut receiver) = mpsc::channel::<(StudioClient, Value)>(1024);
        let pending = Arc::new(AtomicUsize::new(0));
        let outstanding = pending.clone();
        handle.spawn(async move {
            while let Some((client, span)) = receiver.recv().await {
                if !matches!(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        client.execute("telemetry.agent", span)
                    )
                    .await,
                    Ok(Ok(_))
                ) {
                    tracing::warn!("Native agent telemetry callback failed");
                }
                outstanding.fetch_sub(1, Ordering::AcqRel);
            }
        });
        Ok(Self {
            clients: Mutex::new(TraceClients::default()),
            sender,
            pending,
        })
    }
}

impl SpanProcessor for CallbackProcessor {
    fn on_start(&self, span: &mut Span, _: &Context) {
        if let (Some(data), Some(client)) = (span.exported_data(), client()) {
            let id = data.span_context.trace_id();
            let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            if !clients.values.contains_key(&id) {
                if clients.values.len() >= 4096 {
                    if let Some(oldest) = clients.order.pop_front() {
                        clients.values.remove(&oldest);
                    }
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
                    AttributeValue::String(value) => json!({"stringValue":value.as_str()}),
                    AttributeValue::Bool(value) => json!({"boolValue":value}),
                    AttributeValue::I64(value) => json!({"intValue":value.to_string()}),
                    AttributeValue::F64(value) if value.is_finite() => json!({"doubleValue":value}),
                    _ => return None,
                };
                Some(json!({"key":key,"value":value}))
            })
            .collect::<Vec<_>>();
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
        let code = match span.status {
            Status::Ok => 1,
            Status::Error { .. } => 2,
            _ => 0,
        };
        let sample = json!({"name":span.name,"traceId":span.span_context.trace_id().to_string(),
            "spanId":span.span_context.span_id().to_string(),"parentSpanId":span.parent_span_id.to_string(),
            "startTimeUnixNano":span.start_time.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string(),
            "endTimeUnixNano":span.end_time.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string(),
            "attributes":attributes,"status":{"code":code}});
        self.pending.fetch_add(1, Ordering::AcqRel);
        if self.sender.try_send((client, sample)).is_err() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            tracing::warn!("Native agent telemetry queue full; span dropped");
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        if self.pending.load(Ordering::Acquire) == 0 {
            Ok(())
        } else {
            Err(OTelSdkError::InternalFailure(
                "Agent telemetry is still draining".into(),
            ))
        }
    }

    fn shutdown_with_timeout(&self, _: Duration) -> OTelSdkResult {
        self.force_flush()
    }
}

pub(super) fn metadata(key: &str) -> bool {
    key.starts_with("gen_ai.usage.")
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
