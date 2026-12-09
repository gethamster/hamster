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
        "openrouter.chat" | "tuara.chat" | "openai.chat" => &[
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
        || (c == b':'
            && matches!(
                route,
                "openrouter.chat" | "tuara.chat" | "openai.chat" | "openai.responses"
            ))));
    let output = if route == "openai.responses" {
        "max_output_tokens"
    } else if matches!(route, "openrouter.chat" | "tuara.chat" | "openai.chat") {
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
            if matches!(
                route,
                "openai.responses" | "openrouter.chat" | "tuara.chat" | "openai.chat"
            ) {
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
                // Admit only the options Hamster emits, not arbitrary provider options.
                let fields: &[&str] = match route {
                    "anthropic.messages" => &["type", "name", "max_uses"],
                    "openrouter.chat" => &["type", "parameters"],
                    _ => &["type"],
                };
                ensure!(
                    tool.as_object()
                        .is_some_and(|o| o.keys().all(|k| fields.contains(&k.as_str())))
                );
                if route == "anthropic.messages" {
                    ensure!(
                        tool["max_uses"]
                            .as_u64()
                            .is_some_and(|n| (1..=20).contains(&n))
                    );
                } else if route == "openrouter.chat" {
                    let uses = tool["parameters"]["max_uses"].as_u64();
                    ensure!(
                        uses.is_some_and(|n| (1..=20).contains(&n)),
                        "OpenRouter web search max_uses must be an integer from 1 to 20"
                    );
                    ensure!(
                        tool["parameters"]
                            == serde_json::json!({"engine":"exa","max_results":10,"max_characters":1000,"max_uses":uses}),
                        "OpenRouter web search parameters must use the fixed engine and result limits"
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
                validate_web_history(object, kind)?;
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

// The original bytes go upstream. Validate every value before replacing an evidence
// wrapper for the ordinary text-only policy, including nested results and actions.
fn text_fields(value: &Value, allowed: &[&str]) -> anyhow::Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid web evidence"))?;
    ensure!(
        object
            .iter()
            .all(|(key, value)| allowed.contains(&key.as_str())
                && (value.is_string() || value.is_null()))
    );
    Ok(())
}

fn citation_fields(value: &Value) -> anyhow::Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid citation"))?;
    for (key, value) in object {
        match key.as_str() {
            "url" | "title" | "content" => ensure!(value.is_string()),
            "start_index" | "end_index" => ensure!(value.as_u64().is_some()),
            _ => bail!("invalid citation field"),
        }
    }
    Ok(())
}

fn validate_web_history(object: &serde_json::Map<String, Value>, kind: &str) -> anyhow::Result<()> {
    for (key, value) in object {
        match (kind, key.as_str()) {
            ("server_tool_use", "input") => {
                text_fields(value, &["query"])?;
                ensure!(value["query"].is_string());
                reject_content(value, 0)?;
            }
            ("web_search_tool_result", "content") => {
                if let Some(results) = value.as_array() {
                    for result in results {
                        ensure!(result["type"] == "web_search_result");
                        text_fields(
                            result,
                            &["type", "url", "title", "encrypted_content", "page_age"],
                        )?;
                    }
                } else {
                    ensure!(value["type"] == "web_search_tool_result_error");
                    text_fields(value, &["type", "error_code"])?;
                }
            }
            ("web_search_call", "action") => {
                let action = value
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("invalid search action"))?;
                let fields: &[&str] = match value["type"].as_str() {
                    Some("search") => &["type", "query", "queries", "sources"],
                    Some("open_page") => &["type", "url"],
                    Some("find_in_page") => &["type", "url", "pattern"],
                    _ => bail!("invalid search action"),
                };
                for (key, value) in action {
                    ensure!(fields.contains(&key.as_str()));
                    match key.as_str() {
                        "queries" => ensure!(
                            value
                                .as_array()
                                .is_some_and(|a| a.iter().all(Value::is_string))
                        ),
                        "sources" => {
                            for source in value
                                .as_array()
                                .ok_or_else(|| anyhow::anyhow!("invalid sources"))?
                            {
                                text_fields(source, &["type", "url", "name"])?;
                                ensure!(matches!(source["type"].as_str(), Some("url" | "api")));
                            }
                        }
                        _ => ensure!(value.is_string() || value.is_null()),
                    }
                }
            }
            ("url_citation", "url_citation") => citation_fields(value)?,
            (_, "start_index" | "end_index") => ensure!(value.as_u64().is_some()),
            _ => ensure!(value.is_string() || value.is_null()),
        }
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
