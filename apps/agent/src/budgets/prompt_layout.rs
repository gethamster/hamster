//! Local-profile prompt layout trace: one JSON line per model call naming each prompt part
//! by a short hash, so two consecutive calls of a session show exactly where their shared
//! prefix ends. Provider prompt caches reuse only a byte-identical prefix; this is how a
//! moved, re-rendered or re-ordered part is found instead of guessed from cache totals.
//!
//! Written only under the `local` execution profile, to a bounded file in the agent's temp
//! directory (`system-prompt-layout.jsonl`). It holds hashes, sizes and a short preview of
//! each part, never a whole prompt.
use adam::model::ModelRequest;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;

const FILE: &str = "system-prompt-layout.jsonl";
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const PREVIEW: usize = 72;

fn short_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))[..10].to_owned()
}

fn preview(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    text.chars()
        .filter(|c| !c.is_control())
        .take(PREVIEW)
        .collect()
}

/// The layout of one request: tools, system blocks and every message, in wire order.
pub(crate) fn layout(request: &ModelRequest, scope: &Value) -> Value {
    let part = |value: Value| {
        let bytes = serde_json::to_vec(&value).unwrap_or_default();
        let role = value.get("role").and_then(Value::as_str).unwrap_or("?");
        let kind = value.get("kind").and_then(Value::as_str);
        let content = value.get("content").unwrap_or(&value);
        json!({
            "role": role,
            "kind": kind,
            "hash": short_hash(&bytes),
            "bytes": bytes.len(),
            "preview": preview(content),
        })
    };
    let tools = serde_json::to_vec(&request.tools).unwrap_or_default();
    let tool_sizes: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            let value = serde_json::to_value(tool).unwrap_or(Value::Null);
            json!([
                value.get("name").cloned().unwrap_or(Value::Null),
                serde_json::to_vec(&value).map_or(0, |bytes| bytes.len())
            ])
        })
        .collect();
    let system: Vec<Value> = request
        .system
        .iter()
        .map(|block| part(serde_json::to_value(block).unwrap_or(Value::Null)))
        .collect();
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(|message| part(serde_json::to_value(message).unwrap_or(Value::Null)))
        .collect();
    json!({
        "sessionId": scope.get("sessionId"),
        "conversationId": scope.get("conversationId"),
        "tools": {"hash": short_hash(&tools), "bytes": tools.len(), "count": request.tools.len(), "sizes": tool_sizes},
        "system": system,
        "messages": messages,
    })
}

/// Hashes of the Gemini wire body's cacheable prefix, as Vertex receives it. The request
/// structs can hash equal while their wire conversion differs.
fn vertex_wire(request: &ModelRequest, model: &str) -> Value {
    let google = adam::model::providers::GoogleModel::new(model, "inspection-only")
        .with_vertex_base_url("https://inspection.invalid");
    let Ok(body) = google.build_body(request) else {
        return Value::Null;
    };
    let hash = |key: &str| {
        body.get(key)
            .map(|value| short_hash(&serde_json::to_vec(value).unwrap_or_default()))
    };
    let first = body
        .get("contents")
        .and_then(Value::as_array)
        .and_then(|contents| contents.first())
        .map(|content| short_hash(&serde_json::to_vec(content).unwrap_or_default()));
    json!({
        "systemInstruction": hash("systemInstruction"),
        "tools": hash("tools"),
        "toolConfig": hash("toolConfig"),
        "generationConfig": hash("generationConfig"),
        "firstContent": first,
        "keys": body.keys().collect::<Vec<_>>(),
    })
}

/// Appends the request's layout when running under the local profile. Failures are ignored:
/// the trace is a diagnostic and must never affect a model call.
pub(crate) fn record(request: &ModelRequest, scope: &Value, provider: &str, model: &str) {
    let local = crate::execution::ExecutionConfig::from_env()
        .is_ok_and(|config| config.profile == crate::execution::ExecutionProfile::Local);
    if !local {
        return;
    }
    let mut line = layout(request, scope);
    if provider == "google.vertex.chat" {
        line["wire"] = vertex_wire(request, model);
    }
    line["provider"] = json!(provider);
    line["model"] = json!(model);
    line["at"] = json!(super::now_ms());
    let path = std::env::temp_dir().join(FILE);
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_BYTES) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(file, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adam_protocol::ModelMessage;

    #[test]
    fn layout_names_each_part_and_tracks_changes_by_position() {
        let mut request = ModelRequest::new(vec![
            ModelMessage::user_text("first"),
            ModelMessage::user_text("second"),
        ]);
        request.system = vec![adam::model::SystemMessage::new("system")];
        let scope = json!({"sessionId": "s", "conversationId": "c"});
        let before = layout(&request, &scope);
        request.messages[1] = ModelMessage::user_text("changed");
        let after = layout(&request, &scope);
        assert_eq!(before["system"], after["system"]);
        assert_eq!(before["messages"][0], after["messages"][0]);
        assert_ne!(before["messages"][1]["hash"], after["messages"][1]["hash"]);
        assert_eq!(after["messages"][1]["role"], "user");
        assert_eq!(after["sessionId"], "s");
    }
}
