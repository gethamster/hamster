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
            "stream",
            "stop_sequences",
        ],
        _ => bail!("unsupported route"),
    };
    ensure!(object.keys().all(|key| fields.contains(&key.as_str())));
    ensure!(input["stream"] == true);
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

/// Validate native web search separately; only Studio's lease can authorize forwarding it.
/// Other provider-hosted tools, attachments and remote resources keep the normal refusal.
pub(crate) fn inspect_web(route: &str, bytes: &[u8]) -> anyhow::Result<(Request, bool)> {
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_INPUT_BYTES);
    let mut input: Value = serde_json::from_slice(bytes)?;
    let mut web = false;
    if let Some(tools) = input.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            let native = match route {
                "openai.responses" => matches!(
                    tool["type"].as_str(),
                    Some("web_search" | "web_search_preview")
                ),
                "anthropic.messages" => {
                    tool["type"] == "web_search_20250305" && tool["name"] == "web_search"
                }
                "openrouter.chat" => tool["type"] == "openrouter:web_search",
                _ => false,
            };
            if native {
                let fields = [
                    "type",
                    "name",
                    "max_uses",
                    "allowed_domains",
                    "blocked_domains",
                    "user_location",
                    "search_context_size",
                    "filters",
                    "external_web_access",
                    "parameters",
                ];
                ensure!(
                    tool.as_object()
                        .is_some_and(|o| o.keys().all(|k| fields.contains(&k.as_str())))
                );
                if route == "openrouter.chat" {
                    ensure!(
                        tool["parameters"]
                            == serde_json::json!({"engine":"exa","max_results":10,"max_characters":1000,"max_uses":20})
                    );
                }
                web = true;
                *tool = if route == "anthropic.messages" {
                    serde_json::json!({"name":"web_search","input_schema":{"type":"object"}})
                } else {
                    serde_json::json!({"type":"function","name":"web_search","parameters":{"type":"object"}})
                };
            }
        }
    }
    clean_web_history(&mut input, route, 0)?;
    Ok((inspect(route, &serde_json::to_vec(&input)?)?, web))
}

fn clean_web_history(value: &mut Value, route: &str, depth: usize) -> anyhow::Result<()> {
    ensure!(depth <= 32);
    match value {
        Value::Object(object) => {
            let kind = object.get("type").and_then(Value::as_str).unwrap_or("");
            let native = match route {
                "openai.responses" | "openrouter.chat" => {
                    matches!(kind, "web_search_call" | "url_citation")
                }
                "anthropic.messages" => {
                    matches!(
                        kind,
                        "web_search_tool_result" | "web_search_result_location"
                    ) || (kind == "server_tool_use"
                        && object.get("name").and_then(Value::as_str) == Some("web_search"))
                }
                _ => false,
            };
            if native {
                let fields: &[&str] = match kind {
                    "web_search_call" => &["type", "id", "status", "action"],
                    "url_citation" => &[
                        "type",
                        "url",
                        "title",
                        "start_index",
                        "end_index",
                        "content",
                        "url_citation",
                    ],
                    "server_tool_use" => &["type", "id", "name", "input"],
                    "web_search_tool_result" => &["type", "tool_use_id", "content"],
                    "web_search_result_location" => {
                        &["type", "url", "title", "encrypted_index", "cited_text"]
                    }
                    _ => unreachable!(),
                };
                ensure!(object.keys().all(|key| fields.contains(&key.as_str())));
                // Historical evidence cannot initiate a search. Keep conversations readable
                // after the admin switches search Off; only a current tool needs permission.
                *value = serde_json::json!({"type":"text","text":"Native web search evidence"});
            } else {
                for (key, child) in object {
                    if !["parameters", "input_schema", "schema"].contains(&key.as_str()) {
                        clean_web_history(child, route, depth + 1)?;
                    }
                }
            }
        }
        Value::Array(values) => {
            for child in values {
                clean_web_history(child, route, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn reject_content(value: &Value, depth: usize) -> anyhow::Result<()> {
    ensure!(depth <= 32);
    match value {
        Value::Object(object) => {
            for (key, value) in object {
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
