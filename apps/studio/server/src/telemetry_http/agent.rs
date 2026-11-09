use super::{export_inference, export_system};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Agent and tool spans use the same signed identity as native inference.
pub(crate) fn native_agent(
    context: &crate::intelligence::ExecutionContext,
    session: &str,
    binding: Option<Uuid>,
    span: Value,
) -> crate::error::AppResult<()> {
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
            "gen_ai.conversation.id" | "agent.session.id" | "agent.root_session.id"
        ) {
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
                    | "workflow.name"
                    | "workflow.id"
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
    if let Some(binding) = binding {
        attributes
            .push(json!({"key":"service.instance.id","value":{"stringValue":binding.to_string()}}));
    }
    let code = span["status"]["code"]
        .as_u64()
        .filter(|code| *code <= 2)
        .ok_or(AppError::Forbidden)?;
    let operation = attributes
        .iter()
        .find(|a| a["key"] == "gen_ai.operation.name")
        .and_then(|a| a["value"]["stringValue"].as_str())
        .unwrap_or("agent_span");
    let inference = operation == "chat" || name.starts_with("chat ");
    let component = attributes
        .iter()
        .find(|a| a["key"] == "agent.role")
        .and_then(|a| a["value"]["stringValue"].as_str())
        .filter(|role| matches!(*role, "delivery" | "discovery"))
        .unwrap_or("discovery");
    crate::platform_telemetry::record_operation(
        component,
        operation,
        if code == 2 {
            "platform_error"
        } else if code == 1 {
            "success"
        } else {
            "unknown"
        },
        if code == 2 { "agent_error" } else { "" },
        Duration::from_nanos((end - start).min(u128::from(u64::MAX)) as u64),
    );
    if code == 2 {
        crate::platform_telemetry::record_error(
            component,
            operation,
            "agent_error",
            "agent_error",
            &format!("Agent operation {name} failed"),
            span["traceId"].as_str(),
        );
    }
    let mut safe = json!({"name":name,"traceId":span["traceId"],"spanId":span["spanId"],"kind":1,"startTimeUnixNano":start.to_string(),"endTimeUnixNano":end.to_string(),"attributes":attributes,"status":{"code":code}});
    if hex("parentSpanId", 16) {
        safe["parentSpanId"] = span["parentSpanId"].clone();
    }
    let body = json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"system-agent"}}]},"scopeSpans":[{"scope":{"name":"system.agent"},"spans":[safe]}]}]});
    let accepted = if inference {
        export_inference(body)
    } else {
        export_system(body)
    };
    if !accepted {
        return Err(AppError::Unavailable(
            "Agent telemetry export is unavailable.".into(),
        ));
    }
    Ok(())
}
