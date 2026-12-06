use anyhow::{bail, ensure};
use serde_json::Value;

pub(crate) const MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_OUTPUT_TOKENS: u64 = 64_000;
pub(crate) const MAX_LEASE_MS: u64 = 30 * 60 * 1000;

pub(crate) struct Request {
    pub model: String,
    pub max_output: u64,
}

/// Pilot accepts stateless text and caller-executed function tools only.
pub(crate) fn inspect(route: &str, bytes: &[u8]) -> anyhow::Result<Request> {
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_INPUT_BYTES);
    let input: Value = serde_json::from_slice(bytes)?;
    let object = input
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid request"))?;
    let fields: &[&str] = match route {
        "openai.responses" => &[
            "model",
            "input",
            "instructions",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "max_output_tokens",
            "temperature",
            "top_p",
            "reasoning",
            "text",
            "stream",
            "store",
            "include",
            "safety_identifier",
            "truncation",
        ],
        "openrouter.chat" | "tuara.chat" => &[
            "model",
            "messages",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "max_completion_tokens",
            "temperature",
            "top_p",
            "reasoning_effort",
            "response_format",
            "stream",
            "stream_options",
        ],
        "anthropic.messages" => &[
            "model",
            "messages",
            "system",
            "tools",
            "tool_choice",
            "max_tokens",
            "temperature",
            "top_p",
            "top_k",
            "thinking",
            "output_config",
            "metadata",
            "stream",
            "stop_sequences",
        ],
        _ => bail!("unsupported route"),
    };
    ensure!(object.keys().all(|key| fields.contains(&key.as_str())));
    ensure!(input["stream"] == true);
    if route == "anthropic.messages" {
        if let Some(metadata) = input.get("metadata") {
            // The agent binds this digest to authenticated ownership before it
            // reserves the exact wire request. Do not admit arbitrary metadata.
            let metadata = metadata
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("invalid metadata"))?;
            ensure!(metadata.len() == 1);
            let user = metadata
                .get("user_id")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("missing safety identifier"))?;
            ensure!(user.len() == 64 && user.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }
    if route == "openai.responses" {
        ensure!(input["store"] == false);
    }
    let model = input["model"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| anyhow::anyhow!("missing model"))?;
    ensure!(model.bytes().all(|c| c.is_ascii_alphanumeric()
        || b"-._/".contains(&c)
        || (c == b':' && matches!(route, "openrouter.chat" | "tuara.chat"))));
    let output = if route == "openai.responses" {
        "max_output_tokens"
    } else if matches!(route, "openrouter.chat" | "tuara.chat") {
        ensure!(input["stream_options"] == serde_json::json!({"include_usage":true}));
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    let max_output = input[output]
        .as_u64()
        .filter(|n| *n > 0 && *n <= MAX_OUTPUT_TOKENS)
        .ok_or_else(|| anyhow::anyhow!("finite output ceiling required"))?;
    if let Some(tools) = input.get("tools") {
        let tools = tools
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("invalid tools"))?;
        ensure!(tools.len() <= 128);
        for tool in tools {
            if matches!(route, "openai.responses" | "openrouter.chat" | "tuara.chat") {
                ensure!(tool["type"] == "function");
            } else {
                ensure!(tool.get("type").is_none_or(|t| t == "custom"));
            }
        }
    }
    reject_content(&input, 0)?;
    Ok(Request {
        model: model.to_owned(),
        max_output,
    })
}
fn reject_content(value: &Value, depth: usize) -> anyhow::Result<()> {
    ensure!(depth <= 32);
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if key == "cache_control" {
                    let cache = value
                        .as_object()
                        .ok_or_else(|| anyhow::anyhow!("invalid cache control"))?;
                    ensure!(
                        cache
                            .keys()
                            .all(|key| matches!(key.as_str(), "type" | "ttl"))
                    );
                    ensure!(cache.get("type").and_then(Value::as_str) == Some("ephemeral"));
                    ensure!(
                        cache
                            .get("ttl")
                            .is_none_or(|ttl| matches!(ttl.as_str(), Some("5m" | "1h")))
                    );
                    continue;
                }
                ensure!(
                    ![
                        "file_id",
                        "image_url",
                        "file_url",
                        "container",
                        "previous_response_id",
                        "conversation",
                        "mcp_servers",
                        "web_search",
                        "url",
                        "source"
                    ]
                    .contains(&key.as_str())
                );
                if key == "type"
                    && let Some(kind) = value.as_str()
                {
                    ensure!(
                        [
                            "message",
                            "input_text",
                            "output_text",
                            "text",
                            "reasoning",
                            "summary_text",
                            "function_call",
                            "function_call_output",
                            "refusal",
                            "function",
                            "custom",
                            "tool_use",
                            "tool_result",
                            "thinking",
                            "redacted_thinking",
                            "enabled",
                            "disabled",
                            "adaptive",
                            "auto",
                            "any",
                            "none",
                            "tool",
                            "json_schema",
                            "json_object"
                        ]
                        .contains(&kind)
                    );
                }
                if !["parameters", "input_schema", "schema"].contains(&key.as_str()) {
                    reject_content(value, depth + 1)?;
                }
            }
        }
        Value::Array(values) => {
            for v in values {
                reject_content(v, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}
