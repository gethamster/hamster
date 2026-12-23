use super::{export_inference, export_system, unpack_spans};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Agent and tool spans use the same signed identity as native inference.
/// Accepts either a single span object (level 1+) or `{"spans": [...]}` (level 26+).
/// Every span is checked before any is recorded: one refused span refuses the whole batch.
pub(crate) fn native_agent(
    context: &crate::intelligence::TelemetryScope,
    session: &str,
    binding: Option<Uuid>,
    delivery: bool,
    payload: Value,
) -> crate::error::AppResult<()> {
    use crate::error::AppError;
    let spans = agent_spans(context, session, binding, delivery, payload)?;
    let (mut inference_spans, mut system_spans) = (Vec::new(), Vec::new());
    for (safe, inference) in spans {
        record_agent_span(&safe);
        if inference {
            inference_spans.push(safe);
        } else {
            system_spans.push(safe);
        }
    }
    if !inference_spans.is_empty() && !export_inference(envelope(inference_spans)) {
        return Err(AppError::Unavailable(
            "Agent telemetry export is unavailable.".into(),
        ));
    }
    if !system_spans.is_empty() && !export_system(envelope(system_spans)) {
        return Err(AppError::Unavailable(
            "Agent telemetry export is unavailable.".into(),
        ));
    }
    Ok(())
}

/// The agent's spans under its own service. The agent is released apart from Studio, so the
/// resource names the release the spans give, and none when they give no single one.
pub(super) fn envelope(spans: Vec<Value>) -> Value {
    let release = |span: &Value| {
        span["attributes"]
            .as_array()?
            .iter()
            .find(|attribute| attribute["key"] == "source.revision")?["value"]["stringValue"]
            .as_str()
            .map(str::to_owned)
    };
    let first = spans.first().and_then(release);
    let revision = first.filter(|first| spans.iter().all(|s| release(s).as_ref() == Some(first)));
    json!({"resourceSpans":[{
        "resource": super::own::resource_at("system-agent", revision.as_deref()),
        "scopeSpans":[{"scope":{"name":"system.agent"},"spans":spans}],
    }]})
}

/// The batch's spans, each stamped with the caller's own scope, or a refusal for the whole
/// batch. Records nothing.
pub(super) fn agent_spans(
    context: &crate::intelligence::TelemetryScope,
    session: &str,
    binding: Option<Uuid>,
    delivery: bool,
    payload: Value,
) -> crate::error::AppResult<Vec<(Value, bool)>> {
    unpack_spans(payload)?
        .into_iter()
        .map(|span| sanitize_agent_span(context, session, binding, delivery, span))
        .collect()
}

fn sanitize_agent_span(
    context: &crate::intelligence::TelemetryScope,
    session: &str,
    binding: Option<Uuid>,
    delivery: bool,
    span: Value,
) -> crate::error::AppResult<(Value, bool)> {
    use crate::error::AppError;
    let name = span["name"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
        .ok_or(AppError::Forbidden)?;
    let hex = |key: &str, len: usize| {
        span[key]
            .as_str()
            .is_some_and(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    if !hex("traceId", 32) || !hex("spanId", 16) {
        return Err(AppError::Forbidden);
    }
    let time = |key: &str| {
        span[key]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .ok_or(AppError::Forbidden)
    };
    let (start, end) = (time("startTimeUnixNano")?, time("endTimeUnixNano")?);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    if end < start || end > now + 60_000_000_000 {
        return Err(AppError::Forbidden);
    }
    let mut attributes = Vec::new();
    for attr in span["attributes"]
        .as_array()
        .filter(|attrs| attrs.len() <= 64)
        .ok_or(AppError::Forbidden)?
    {
        let key = attr["key"].as_str().ok_or(AppError::Forbidden)?;
        if matches!(
            key,
            "gen_ai.conversation.id"
                | "conversation.id"
                | "agent.session.id"
                | "agent.root_session.id"
                | "agent.role"
        ) {
            continue;
        }
        let diagnostic_limit = match key {
            "exception.message" => Some(2048),
            "error.type" | "error.code" | "exception.type" => Some(128),
            "exception.stacktrace" => Some(8192),
            "code.filepath" | "code.file.path" | "code.function" | "code.function.name"
            | "source.revision" | "service.version" => Some(256),
            _ => None,
        };
        if let Some(limit) = diagnostic_limit {
            let text = attr["value"]["stringValue"]
                .as_str()
                .ok_or(AppError::Forbidden)?;
            let text = crate::platform_telemetry::sanitize_error(text, limit);
            attributes.push(json!({"key":key,"value":{"stringValue":text}}));
            continue;
        }
        if !(key.starts_with("gen_ai.usage.")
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
                    | "agent.turn.id"
                    | "agent.invocation.role"
                    | "agent.role"
                    | "agent.action.id"
                    | "agent.step.index"
                    | "operation.name"
                    | "resource.name"
                    | "error.type"
                    | "error.code"
                    | "exception.type"
                    | "code.lineno"
                    | "code.line.number"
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
            ))
        {
            return Err(AppError::Forbidden);
        }
        let value = &attr["value"];
        if let Some(text) = value["stringValue"].as_str() {
            if text.len() > 256 || text.chars().any(char::is_control) {
                return Err(AppError::Forbidden);
            }
            attributes.push(json!({"key":key,"value":{"stringValue":text}}));
        } else if let Some(number) = value["intValue"]
            .as_str()
            .and_then(|v| v.parse::<i64>().ok())
        {
            attributes.push(json!({"key":key,"value":{"intValue":number.to_string()}}));
        } else if let Some(number) = value["doubleValue"].as_f64().filter(|v| v.is_finite()) {
            attributes.push(json!({"key":key,"value":{"doubleValue":number}}));
        } else if let Some(value) = value["boolValue"].as_bool() {
            attributes.push(json!({"key":key,"value":{"boolValue":value}}));
        } else {
            return Err(AppError::Forbidden);
        }
    }
    for (key, value) in [
        ("app.organization_id", Some(context.organization_id)),
        ("app.project_id", context.project_id),
        ("gen_ai.conversation.id", context.conversation_id),
    ] {
        if let Some(value) = value {
            attributes.push(json!({"key":key,"value":{"stringValue":value.to_string()}}));
        }
    }
    attributes.push(json!({"key":"agent.session.id","value":{"stringValue":session}}));
    attributes.push(json!({"key":"agent.role","value":{"stringValue":if delivery {"delivery"} else {"discovery"}}}));
    if let Some(binding) = binding {
        attributes
            .push(json!({"key":"service.instance.id","value":{"stringValue":binding.to_string()}}));
    }
    let code = span["status"]["code"]
        .as_u64()
        .filter(|code| *code <= 2)
        .ok_or(AppError::Forbidden)?;
    let text_attribute = |key: &str| {
        attributes
            .iter()
            .find(|a| a["key"] == key)
            .and_then(|a| a["value"]["stringValue"].as_str())
    };
    let mcp = name.starts_with("mcp.") || text_attribute("rpc.system") == Some("jsonrpc");
    let operation = if mcp {
        text_attribute("rpc.method").unwrap_or("mcp_operation")
    } else {
        text_attribute("gen_ai.operation.name")
            .or_else(|| text_attribute("operation.name"))
            .unwrap_or("agent_span")
    };
    let inference = operation == "chat" || name.starts_with("chat ");
    let failed = code == 2 || text_attribute("mcp.outcome") == Some("error");
    let status_message = text_attribute("exception.message").unwrap_or("").to_owned();
    let mut safe = json!({"name":name,"traceId":span["traceId"],"spanId":span["spanId"],"kind":1,"startTimeUnixNano":start.to_string(),"endTimeUnixNano":end.to_string(),"attributes":attributes,"status":{"code":if failed { 2 } else { code },"message":status_message}});
    if hex("parentSpanId", 16) {
        safe["parentSpanId"] = span["parentSpanId"].clone();
    }
    Ok((safe, inference))
}

/// Platform metrics and error details for one span that `agent_spans` accepted.
fn record_agent_span(safe: &Value) {
    let name = safe["name"].as_str().unwrap_or_default();
    let attributes = safe["attributes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let code = safe["status"]["code"].as_u64().unwrap_or_default();
    let time = |key: &str| {
        safe[key]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or_default()
    };
    let (start, end) = (time("startTimeUnixNano"), time("endTimeUnixNano"));
    let text_attribute = |key: &str| {
        attributes
            .iter()
            .find(|a| a["key"] == key)
            .and_then(|a| a["value"]["stringValue"].as_str())
    };
    let mcp = name.starts_with("mcp.") || text_attribute("rpc.system") == Some("jsonrpc");
    let operation = if mcp {
        text_attribute("rpc.method").unwrap_or("mcp_operation")
    } else {
        text_attribute("gen_ai.operation.name")
            .or_else(|| text_attribute("operation.name"))
            .unwrap_or("agent_span")
    };
    let component = if mcp {
        "mcp"
    } else {
        text_attribute("agent.role")
            .filter(|role| matches!(*role, "delivery" | "discovery"))
            .unwrap_or("discovery")
    };
    let failed = code == 2 || text_attribute("mcp.outcome") == Some("error");
    let error_code = if failed {
        text_attribute("error.type").unwrap_or(if mcp { "mcp_error" } else { "agent_error" })
    } else {
        ""
    };
    let logical = !mcp
        || !(name.starts_with("mcp.http/")
            || name.starts_with("mcp.sse/")
            || name.starts_with("mcp.authorization/"));
    if logical {
        crate::platform_telemetry::record_operation(
            component,
            operation,
            if failed {
                "platform_error"
            } else if text_attribute("mcp.outcome") == Some("cancelled") {
                "cancelled"
            } else {
                "success"
            },
            error_code,
            Duration::from_nanos((end.saturating_sub(start)).min(u128::from(u64::MAX)) as u64),
        );
        if failed {
            let fallback = format!("Agent operation {name} failed ({error_code})");
            let message = text_attribute("exception.message").unwrap_or(&fallback);
            let location = text_attribute("code.filepath")
                .or_else(|| text_attribute("code.file.path"))
                .map(|file| {
                    let line = attributes
                        .iter()
                        .find(|a| {
                            matches!(a["key"].as_str(), Some("code.lineno" | "code.line.number"))
                        })
                        .and_then(|a| a["value"]["intValue"].as_str())
                        .unwrap_or("?");
                    let function = text_attribute("code.function")
                        .or_else(|| text_attribute("code.function.name"))
                        .unwrap_or("");
                    format!("{file}:{line} {function}")
                });
            let stacktrace = text_attribute("exception.stacktrace").or(location.as_deref());
            let source_revision =
                text_attribute("source.revision").or_else(|| text_attribute("service.version"));
            crate::platform_telemetry::record_error_details(
                component,
                operation,
                error_code,
                text_attribute("exception.type").unwrap_or(error_code),
                message,
                safe["traceId"].as_str(),
                stacktrace,
                source_revision,
            );
        }
    }
}
