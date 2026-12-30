//! MCP observations follow the response body through its terminal frame. Only protocol
//! metadata is retained: arguments, results, authorization and event bodies are discarded.
use axum::{
    body::{Body, Bytes, HttpBody},
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use http_body::{Frame, SizeHint};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const INSPECTION_LIMIT: usize = 64 * 1024;
tokio::task_local! { static CURRENT: Trace; }

#[derive(Clone)]
pub(crate) struct Trace(Arc<Mutex<Observation>>);
struct Observation {
    started: Instant,
    timestamp: u128,
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    method: String,
    tool: Option<String>,
    route: Option<String>,
    user_id: Option<String>,
    org_id: Option<String>,
    project_id: Option<String>,
    client_id: Option<String>,
    client_name: Option<String>,
    onboarding_session_id: Option<String>,
    direction: &'static str,
    outcome: &'static str,
    error_code: String,
    error_kind: &'static str,
    message: String,
    attributes: BTreeMap<&'static str, Value>,
    terminal: bool,
    finished: bool,
}

fn identifier(value: &str) -> String {
    if value.len() <= 128
        && !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:-".contains(&b))
    {
        value.into()
    } else {
        "unknown".into()
    }
}

fn allowlisted_wait_mode(query: &str) -> Option<&'static str> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key == "wait" {
            match value {
                "github" => Some("github"),
                "export" => Some("export"),
                _ => None,
            }
        } else {
            None
        }
    })
}

fn format_path_route(tool: &str, path: &str) -> (String, Option<&'static str>) {
    let (base, query) = path.split_once('?').unwrap_or((path, ""));
    let sanitized: String = base.chars().filter(|c| !c.is_control()).take(100).collect();
    let wait_mode = allowlisted_wait_mode(query);
    let route = match wait_mode {
        Some(mode) => format!("{tool} {sanitized}?wait={mode}"),
        None => format!("{tool} {sanitized}"),
    };
    (route, wait_mode)
}

pub(crate) fn current_context() -> Option<(String, String)> {
    let trace = Trace::current()?;
    let state = trace.0.lock().unwrap_or_else(|error| error.into_inner());
    Some((state.trace_id.clone(), state.span_id.clone()))
}

impl Trace {
    pub(crate) fn new(direction: &'static str, method: &str) -> Self {
        let inherited = CURRENT
            .try_with(|trace| {
                let observation = trace.0.lock().unwrap_or_else(|e| e.into_inner());
                (observation.trace_id.clone(), observation.span_id.clone())
            })
            .ok();
        Self(Arc::new(Mutex::new(Observation {
            started: Instant::now(),
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            trace_id: inherited
                .as_ref()
                .map(|p| p.0.clone())
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string()),
            span_id: Uuid::new_v4().simple().to_string()[..16].into(),
            parent_span_id: inherited.map(|p| p.1),
            method: identifier(method),
            tool: None,
            route: None,
            user_id: None,
            org_id: None,
            project_id: None,
            client_id: None,
            client_name: None,
            onboarding_session_id: studio_core::onboarding::current_session_id(),
            direction,
            outcome: "success",
            error_code: String::new(),
            error_kind: "",
            message: String::new(),
            attributes: BTreeMap::new(),
            terminal: false,
            finished: false,
        })))
    }

    pub(crate) fn from_context(
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Option<Self> {
        context
            .extensions
            .get::<axum::http::request::Parts>()?
            .extensions
            .get::<Self>()
            .cloned()
    }

    pub(crate) fn current() -> Option<Self> {
        CURRENT.try_with(Clone::clone).ok()
    }

    pub(crate) async fn scope<T>(&self, future: impl Future<Output = T>) -> T {
        CURRENT.scope(self.clone(), future).await
    }

    pub(crate) fn inherit(&self, headers: &axum::http::HeaderMap) {
        let mut values = headers.get_all("traceparent").iter();
        let Some(header) = values.next().and_then(|value| value.to_str().ok()) else {
            return;
        };
        if values.next().is_some() {
            return;
        }
        let fields = header.split('-').collect::<Vec<_>>();
        if fields.len() == 4
            && fields[0] == "00"
            && fields[1].len() == 32
            && fields[2].len() == 16
            && fields[3].len() == 2
            && fields[3].bytes().all(|b| b.is_ascii_hexdigit())
            && fields[1..3]
                .iter()
                .all(|s| s.bytes().all(|b| b.is_ascii_hexdigit()) && s.bytes().any(|b| b != b'0'))
        {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.trace_id = fields[1].to_ascii_lowercase();
            // A header Studio made itself names no real span, so the span keeps the parent it
            // has: none, or the request's own span for the MCP layer inside it.
            if !studio_core::onboarding::made_traceparent() {
                state.parent_span_id = Some(fields[2].to_ascii_lowercase());
            }
        }
    }

    pub(crate) fn context(&self) -> (String, String, Option<String>) {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        (
            state.trace_id.clone(),
            state.span_id.clone(),
            state.parent_span_id.clone(),
        )
    }

    pub(crate) fn attribute(&self, key: &'static str, value: Value) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attributes
            .insert(key, value);
    }

    pub(crate) fn duration(&self, key: &'static str, elapsed: Duration) {
        self.attribute(key, json!(elapsed.as_secs_f64() * 1000.0));
    }

    pub(crate) fn set_grant_context(
        &self,
        user_id: Uuid,
        org_id: Uuid,
        project_id: Uuid,
        client_id: &str,
        client_name: Option<String>,
        onboarding_session_id: Option<String>,
    ) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.user_id = Some(user_id.to_string());
        state.org_id = Some(org_id.to_string());
        state.project_id = Some(project_id.to_string());
        state.client_id = Some(client_id.to_owned());
        if let Some(name) = client_name.filter(|n| !n.is_empty()) {
            state.client_name = Some(name);
        }
        if let Some(osid) = onboarding_session_id.filter(|s| !s.is_empty()) {
            state.onboarding_session_id = Some(osid);
        }
    }

    pub(crate) fn set_path_route(&self, tool: &str, path: &str) {
        let (route, wait_mode) = format_path_route(tool, path);
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mode) = wait_mode {
            state.attributes.insert("mcp.wait_mode", json!(mode));
        }
        state.route = Some(route.chars().take(128).collect());
    }

    pub(crate) fn failure(
        &self,
        outcome: &'static str,
        kind: &'static str,
        code: &str,
        message: &str,
    ) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.outcome = outcome;
        state.error_kind = kind;
        state.error_code = identifier(code);
        // Error detail is normalized by the shared diagnostic exporter. Never pass a
        // tool's text content or arguments to this method.
        state.message = message.chars().take(1024).collect();
    }

    pub(crate) fn request(&self, bytes: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            self.failure(
                "rejected",
                "jsonrpc",
                "parse_error",
                "MCP request could not be parsed",
            );
            return;
        };
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.method = value["method"]
            .as_str()
            .map(identifier)
            .unwrap_or_else(|| "invalid_request".into());
        state.tool = value["params"]["name"].as_str().map(identifier);
        if let (Some(tool), Some(path)) = (
            state.tool.as_deref(),
            value["params"]["arguments"]["path"].as_str(),
        ) {
            let (route, wait_mode) = format_path_route(tool, path);
            if let Some(mode) = wait_mode {
                state.attributes.insert("mcp.wait_mode", json!(mode));
            }
            state.route = Some(route);
        }
        let version = value["params"]["protocolVersion"].as_str().or_else(|| {
            value["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"].as_str()
        });
        if let Some(version) = version {
            state
                .attributes
                .insert("mcp.protocol.version", json!(identifier(version)));
        }
        let client = value["params"]["clientInfo"]["name"].as_str().or_else(|| {
            value["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"].as_str()
        });
        if let Some(client) = client {
            state
                .attributes
                .insert("mcp.client.name", json!(identifier(client)));
        }
        if value.get("id").is_none() {
            state.attributes.insert("mcp.notification", json!(true));
        }
    }

    pub(crate) fn result(&self, result: &Value) {
        if result["isError"].as_bool() == Some(true) {
            let code = result["structuredContent"]["error"]["code"]
                .as_str()
                .or_else(|| result["structuredContent"]["code"].as_str())
                .unwrap_or("tool_error");
            let outcome = match code {
                "invalid_input" | "invalid_arguments" | "unauthorized" | "forbidden"
                | "not_found" | "conflict" | "method_not_allowed" | "gone" | "rate_limited" => {
                    "rejected"
                }
                "cancelled" => "cancelled",
                _ => "platform_error",
            };
            let message = result["structuredContent"]["error"]["message"]
                .as_str()
                .unwrap_or("MCP tool returned an error result");
            self.failure(outcome, "tool", code, message);
        }
    }

    fn response_message(&self, bytes: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        if let Some(error) = value
            .get("error")
            .filter(|error| error.is_object() && value["jsonrpc"] == "2.0")
        {
            let code = error["code"]
                .as_i64()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "protocol_error".into());
            let outcome = if matches!(
                error["code"].as_i64(),
                Some(-32600 | -32601 | -32602 | -32700)
            ) {
                "rejected"
            } else {
                "platform_error"
            };
            self.failure(
                outcome,
                "jsonrpc",
                &code,
                "MCP request returned a JSON-RPC error",
            );
        }
        if let Some(result) = value.get("result") {
            self.result(result);
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let elapsed = state.started.elapsed().as_secs_f64() * 1000.0;
            state
                .attributes
                .entry("mcp.first_result_ms")
                .or_insert(json!(elapsed));
            if let Some(version) = result["protocolVersion"].as_str() {
                state.attributes.insert(
                    "mcp.protocol.negotiated_version",
                    json!(identifier(version)),
                );
            }
            state.terminal = true;
        }
        if value["jsonrpc"] == "2.0" && value.get("error").is_some() {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).terminal = true;
        }
        if value["method"] == "notifications/progress" {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let elapsed = state.started.elapsed().as_secs_f64() * 1000.0;
            state
                .attributes
                .entry("mcp.first_progress_ms")
                .or_insert(json!(elapsed));
            let count = state
                .attributes
                .get("mcp.progress_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            state
                .attributes
                .insert("mcp.progress_count", json!(count + 1));
        }
    }

    fn status(&self, status: StatusCode) {
        self.attribute("http.response.status_code", json!(status.as_u16()));
        if status.is_client_error() {
            self.failure(
                "rejected",
                "http",
                &status.as_u16().to_string(),
                "MCP request was refused",
            );
        } else if status.is_server_error() {
            self.failure(
                "platform_error",
                "http",
                &status.as_u16().to_string(),
                "MCP HTTP request failed",
            );
        }
    }

    pub(crate) fn finish(&self, completed: bool) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.finished {
            return;
        }
        state.finished = true;
        if !completed && !state.terminal && state.error_code.is_empty() {
            state.outcome = "cancelled";
            state.error_kind = "transport";
            state.error_code = "disconnected".into();
            state.message = "MCP response ended before completion".into();
        }
        let elapsed = state.started.elapsed();
        let latency_ms = elapsed.as_millis() as u64;
        let is_error = !state.error_code.is_empty();
        let log_outcome = match state.outcome {
            "success" => "ok",
            "platform_error" => "error",
            _ => "rejected",
        };
        let client_name = state
            .client_name
            .as_deref()
            .or_else(|| {
                state
                    .attributes
                    .get("mcp.client.name")
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        let onboarding_session_id = state.onboarding_session_id.as_deref().unwrap_or("");
        let user_id = state.user_id.as_deref().unwrap_or("");
        let org_id = state.org_id.as_deref().unwrap_or("");
        let project_id = state.project_id.as_deref().unwrap_or("");
        let client_id = state.client_id.as_deref().unwrap_or("");
        let tool = state.tool.as_deref().unwrap_or("");
        let route = state.route.as_deref().unwrap_or("");
        if state.direction == "inbound" {
            match log_outcome {
                "ok" => tracing::info!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.mcp_call",
                    channel = "agent",
                    onboarding_session_id,
                    user_id,
                    org_id,
                    project_id,
                    client_id,
                    client_name,
                    rpc_method = %state.method,
                    tool,
                    route,
                    outcome = log_outcome,
                    is_error,
                    error_code = %state.error_code,
                    latency_ms,
                    "MCP call completed"
                ),
                "error" => tracing::error!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.mcp_call",
                    channel = "agent",
                    onboarding_session_id,
                    user_id,
                    org_id,
                    project_id,
                    client_id,
                    client_name,
                    rpc_method = %state.method,
                    tool,
                    route,
                    outcome = log_outcome,
                    is_error,
                    error_code = %state.error_code,
                    latency_ms,
                    "MCP call failed"
                ),
                _ => tracing::warn!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.mcp_call",
                    channel = "agent",
                    onboarding_session_id,
                    user_id,
                    org_id,
                    project_id,
                    client_id,
                    client_name,
                    rpc_method = %state.method,
                    tool,
                    route,
                    outcome = log_outcome,
                    is_error,
                    error_code = %state.error_code,
                    latency_ms,
                    "MCP call rejected"
                ),
            }
        }
        let operation = state
            .tool
            .as_ref()
            .map(|tool| format!("{}/{}", state.method, tool))
            .unwrap_or_else(|| state.method.clone());
        crate::platform_telemetry::record_operation(
            "mcp",
            &operation,
            state.outcome,
            &state.error_code,
            elapsed,
        );
        if !state.error_code.is_empty() {
            crate::platform_telemetry::record_error(
                "mcp",
                &operation,
                &state.error_code,
                state.error_kind,
                &state.message,
                Some(&state.trace_id),
            );
        }
        let mut attributes = vec![
            json!({"key":"rpc.system","value":{"stringValue":"jsonrpc"}}),
            json!({"key":"rpc.method","value":{"stringValue":state.method}}),
            json!({"key":"mcp.direction","value":{"stringValue":state.direction}}),
            json!({"key":"mcp.outcome","value":{"stringValue":state.outcome}}),
        ];
        if let Some(tool) = &state.tool {
            attributes.push(json!({"key":"mcp.tool.name","value":{"stringValue":tool}}));
        }
        if !state.error_code.is_empty() {
            attributes.push(json!({"key":"error.type","value":{"stringValue":state.error_kind}}));
            attributes.push(json!({"key":"error.code","value":{"stringValue":state.error_code}}));
        }
        for (key, value) in &state.attributes {
            let value = match value {
                Value::Number(n) => json!({"doubleValue":n}),
                Value::Bool(b) => json!({"boolValue":b}),
                Value::String(s) => json!({"stringValue":s}),
                _ => continue,
            };
            attributes.push(json!({"key":key,"value":value}));
        }
        let mut span = json!({"traceId":state.trace_id,"spanId":state.span_id,
            "name":format!("mcp.{}",state.method),"kind":if state.direction=="inbound"{2}else{3},
            "startTimeUnixNano":state.timestamp.to_string(),"endTimeUnixNano":(state.timestamp+elapsed.as_nanos()).to_string(),
            "attributes":attributes,"status":{"code":if state.error_code.is_empty(){1}else{2}}});
        if let Some(parent) = &state.parent_span_id {
            span["parentSpanId"] = json!(parent);
        }
        let body = json!({"resourceSpans":[{"resource":crate::telemetry_http::own::resource("studio"),
            "scopeSpans":[{"scope":{"name":"system.mcp"},"spans":[span]}]}]});
        crate::telemetry_http::export_system(body);
    }
}

pub(crate) async fn observe(mut request: Request, next: Next) -> Response {
    let trace = Trace::new("inbound", "http");
    let mut waiting = PendingResponse(Some(trace.clone()));
    trace.inherit(request.headers());
    if let Some(version) = request
        .headers()
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
    {
        trace.attribute("mcp.protocol.version", json!(identifier(version)));
    }
    request.extensions_mut().insert(trace.clone());
    let response = trace.scope(next.run(request)).await;
    waiting.0.take();
    trace.status(response.status());
    let (parts, body) = response.into_parts();
    let streamed = parts
        .headers
        .get("content-type")
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"));
    Response::from_parts(
        parts,
        Body::new(ObservedBody {
            inner: body,
            trace,
            pending: Vec::new(),
            streamed,
            inspecting: true,
            complete: false,
        }),
    )
}

struct PendingResponse(Option<Trace>);
impl Drop for PendingResponse {
    fn drop(&mut self) {
        if let Some(trace) = self.0.take() {
            trace.finish(false);
        }
    }
}

struct ObservedBody {
    inner: Body,
    trace: Trace,
    pending: Vec<u8>,
    streamed: bool,
    inspecting: bool,
    complete: bool,
}
impl ObservedBody {
    fn inspect(&mut self, data: &[u8]) {
        let elapsed = self
            .trace
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .started
            .elapsed();
        {
            let mut state = self.trace.0.lock().unwrap_or_else(|e| e.into_inner());
            state
                .attributes
                .entry("mcp.first_response_ms")
                .or_insert(json!(elapsed.as_secs_f64() * 1000.0));
        }
        if !self.inspecting {
            return;
        }
        if self.pending.len().saturating_add(data.len()) > INSPECTION_LIMIT {
            self.pending.clear();
            self.inspecting = false;
            return;
        }
        self.pending.extend_from_slice(data);
        if self.streamed {
            while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
                let line = self.pending.drain(..=end).collect::<Vec<_>>();
                if let Some(data) = line.strip_prefix(b"data:") {
                    self.trace.response_message(data);
                }
            }
        }
    }
}
impl HttpBody for ObservedBody {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    self.inspect(data);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                self.trace.failure(
                    "platform_error",
                    "transport",
                    "stream_error",
                    "MCP response stream failed",
                );
                self.trace.finish(false);
                self.complete = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                if self.inspecting && !self.pending.is_empty() {
                    self.trace.response_message(&self.pending);
                }
                self.trace.finish(true);
                self.complete = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
impl Drop for ObservedBody {
    fn drop(&mut self) {
        if !self.complete {
            if self.inspecting && self.inner.is_end_stream() && !self.pending.is_empty() {
                self.trace.response_message(&self.pending);
            }
            self.trace.finish(self.inner.is_end_stream());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_tool_trace(path: &str) -> Trace {
        let trace = Trace::new("inbound", "http");
        let payload = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "read",
                "arguments": { "path": path }
            }
        }))
        .unwrap();
        trace.request(&payload);
        trace
    }

    #[test]
    fn wait_mode_attribution_allowlists_known_modes() {
        let github = call_tool_trace("source?wait=github");
        {
            let state = github.0.lock().unwrap();
            assert_eq!(state.route.as_deref(), Some("read source?wait=github"));
            assert_eq!(
                state.attributes.get("mcp.wait_mode"),
                Some(&json!("github"))
            );
        }

        let export = call_tool_trace("source?wait=export&remote=https://gitlab.com/org/repo.git");
        {
            let state = export.0.lock().unwrap();
            assert_eq!(state.route.as_deref(), Some("read source?wait=export"));
            assert_eq!(
                state.attributes.get("mcp.wait_mode"),
                Some(&json!("export"))
            );
        }

        let secret = call_tool_trace("source?wait=secret");
        {
            let state = secret.0.lock().unwrap();
            assert_eq!(state.route.as_deref(), Some("read source"));
            assert!(!state.attributes.contains_key("mcp.wait_mode"));
        }

        let plain = call_tool_trace("source");
        {
            let state = plain.0.lock().unwrap();
            assert_eq!(state.route.as_deref(), Some("read source"));
            assert!(!state.attributes.contains_key("mcp.wait_mode"));
        }
    }
}
