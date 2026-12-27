use anyhow::{bail, ensure};
use axum::body::Bytes;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

pub(crate) const MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_OUTPUT_TOKENS: u64 = 64_000;
/// The longest a call may run. Its credit is held after the lease is checked against this,
/// and billing frees a hold it heard nothing about after 35 minutes (`OVER_AFTER_MINUTES`
/// in oss-dashboard's `billing/model_holds.rs`). Raise that first.
pub(crate) const MAX_LEASE_MS: u64 = 30 * 60 * 1000;

const SAFE_IMAGE_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

#[derive(Debug)]
pub(crate) struct Request {
    pub model: String,
    pub max_output: u64,
}

/// Parse JSON strictly: reject duplicate object keys at every depth and trailing tokens.
/// This closes parser-differential smuggling when the broker inspects parsed JSON but
/// forwards the original request bytes upstream.
pub(crate) fn parse_strict_json(bytes: &[u8]) -> anyhow::Result<Value> {
    struct StrictValue<'a> {
        duplicate_key: &'a mut bool,
    }

    impl<'de> serde::de::DeserializeSeed<'de> for StrictValue<'_> {
        type Value = Value;

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(StrictVisitor {
                duplicate_key: self.duplicate_key,
            })
        }
    }

    struct StrictVisitor<'a> {
        duplicate_key: &'a mut bool,
    }

    impl<'de> serde::de::Visitor<'de> for StrictVisitor<'_> {
        type Value = Value;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("any valid JSON value")
        }

        fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
            Ok(Value::Bool(v))
        }

        fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
            Ok(Value::Number(v.into()))
        }

        fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
            Ok(Value::Number(v.into()))
        }

        fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
            Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
        }

        fn visit_str<E>(self, v: &str) -> Result<Value, E> {
            Ok(Value::String(v.to_owned()))
        }

        fn visit_string<E>(self, v: String) -> Result<Value, E> {
            Ok(Value::String(v))
        }

        fn visit_none<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_unit<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut vec = Vec::new();
            while let Some(elem) = seq.next_element_seed(StrictValue {
                duplicate_key: self.duplicate_key,
            })? {
                vec.push(elem);
            }
            Ok(Value::Array(vec))
        }

        fn visit_map<A>(self, mut map: A) -> Result<Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut object = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if object.contains_key(&key) {
                    *self.duplicate_key = true;
                    return Err(serde::de::Error::custom("duplicate JSON key"));
                }
                let value = map.next_value_seed(StrictValue {
                    duplicate_key: self.duplicate_key,
                })?;
                object.insert(key, value);
            }
            Ok(Value::Object(object))
        }
    }

    let mut duplicate_key = false;
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = match serde::de::DeserializeSeed::deserialize(
        StrictValue {
            duplicate_key: &mut duplicate_key,
        },
        &mut deserializer,
    ) {
        Ok(value) => value,
        Err(error) => {
            if duplicate_key {
                bail!("duplicate JSON key");
            }
            return Err(error.into());
        }
    };
    deserializer.end()?;
    Ok(value)
}

fn base64_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Validate a standard RFC 4648 base64 payload for an allowed raster image MIME type,
/// checking the entire payload alphabet/padding and verifying the decoded magic bytes
/// match the declared MIME type without heap allocation.
pub(crate) fn validate_base64_image_payload(mime: &str, data: &str) -> anyhow::Result<()> {
    ensure!(
        SAFE_IMAGE_MIME_TYPES.contains(&mime),
        "unsupported inline image media type"
    );
    let bytes = data.as_bytes();
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_INPUT_BYTES && bytes.len().is_multiple_of(4),
        "invalid inline image base64 length"
    );
    let len = bytes.len();
    let pad = if bytes[len - 1] == b'=' {
        if bytes[len - 2] == b'=' { 2 } else { 1 }
    } else {
        0
    };
    let data_len = len - pad;
    for &b in &bytes[..data_len] {
        ensure!(
            base64_sextet(b).is_some(),
            "invalid inline image base64 encoding"
        );
    }
    if pad == 1 {
        let last = base64_sextet(bytes[data_len - 1]).expect("validated above");
        ensure!(
            last & 0x03 == 0,
            "non-canonical inline image base64 padding"
        );
    } else if pad == 2 {
        let last = base64_sextet(bytes[data_len - 1]).expect("validated above");
        ensure!(
            last & 0x0f == 0,
            "non-canonical inline image base64 padding"
        );
    }
    let mut header = [0u8; 12];
    let mut decoded = 0usize;
    let prefix_chunks = (len / 4).min(4);
    for chunk_idx in 0..prefix_chunks {
        let chunk = &bytes[chunk_idx * 4..chunk_idx * 4 + 4];
        let a = base64_sextet(chunk[0]).expect("validated above");
        let b = base64_sextet(chunk[1]).expect("validated above");
        header[decoded] = (a << 2) | (b >> 4);
        decoded += 1;
        if chunk[2] != b'=' {
            let c = base64_sextet(chunk[2]).expect("validated above");
            header[decoded] = (b << 4) | (c >> 2);
            decoded += 1;
            if chunk[3] != b'=' {
                let d = base64_sextet(chunk[3]).expect("validated above");
                header[decoded] = (c << 6) | d;
                decoded += 1;
            }
        }
    }
    let header = &header[..decoded];
    let matches_magic = match mime {
        "image/png" => header.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => header.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a"),
        "image/webp" => header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP",
        _ => false,
    };
    ensure!(
        matches_magic,
        "inline image payload does not match media type"
    );
    Ok(())
}

fn validate_image_data_uri(uri: &str) -> anyhow::Result<()> {
    let rest = uri
        .strip_prefix("data:")
        .ok_or_else(|| anyhow::anyhow!("inline image must use a data URI"))?;
    let (header, payload) = rest
        .split_once(',')
        .ok_or_else(|| anyhow::anyhow!("inline image data URI is malformed"))?;
    let mime = header
        .strip_suffix(";base64")
        .ok_or_else(|| anyhow::anyhow!("inline image data URI must be base64"))?;
    validate_base64_image_payload(mime, payload)
}

fn validate_optional_detail(object: &serde_json::Map<String, Value>) -> anyhow::Result<()> {
    if let Some(detail) = object.get("detail") {
        ensure!(
            detail
                .as_str()
                .is_some_and(|d| matches!(d, "auto" | "low" | "high")),
            "invalid inline image detail"
        );
    }
    Ok(())
}

fn validate_and_replace_anthropic_image(block: &mut Value) -> anyhow::Result<()> {
    let object = block
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid inline image block"))?;
    ensure!(
        object.len() == 2 && object.contains_key("type") && object.contains_key("source"),
        "unsupported inline image block fields"
    );
    let source = object["source"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid inline image source"))?;
    ensure!(
        source.len() == 3
            && source.get("type").and_then(Value::as_str) == Some("base64")
            && source.contains_key("media_type")
            && source.contains_key("data"),
        "inline image source must be base64"
    );
    let media_type = source["media_type"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("invalid inline image media type"))?;
    let data = source["data"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("invalid inline image data"))?;
    validate_base64_image_payload(media_type, data)?;
    *block = serde_json::json!({"type": "text", "text": ""});
    Ok(())
}

/// Admit strictly validated inline base64 raster images only at route-specific message
/// content positions, replacing each validated part with a benign text placeholder before
/// `reject_content` enforces the global denylist on the rest of the request.
fn clean_inline_images(input: &mut Value, route: &str) -> anyhow::Result<()> {
    match route {
        "openrouter.chat" | "tuara.chat" | "openai.chat" => {
            let Some(messages) = input.get_mut("messages").and_then(Value::as_array_mut) else {
                return Ok(());
            };
            for message in messages {
                if !matches!(
                    message.get("role").and_then(Value::as_str),
                    Some("user" | "tool")
                ) {
                    continue;
                }
                let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) else {
                    continue;
                };
                for part in parts {
                    if part.get("type").and_then(Value::as_str) != Some("image_url") {
                        continue;
                    }
                    let object = part
                        .as_object()
                        .ok_or_else(|| anyhow::anyhow!("invalid inline image part"))?;
                    ensure!(
                        object.len() == 2
                            && object.contains_key("type")
                            && object.contains_key("image_url"),
                        "unsupported inline image part fields"
                    );
                    let image_url = object["image_url"]
                        .as_object()
                        .ok_or_else(|| anyhow::anyhow!("inline image_url must be an object"))?;
                    ensure!(
                        image_url.contains_key("url")
                            && image_url
                                .keys()
                                .all(|key| matches!(key.as_str(), "url" | "detail")),
                        "unsupported inline image_url fields"
                    );
                    let url = image_url["url"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("inline image url must be a string"))?;
                    validate_image_data_uri(url)?;
                    validate_optional_detail(image_url)?;
                    *part = serde_json::json!({"type": "text", "text": ""});
                }
            }
        }
        "openai.responses" => {
            let Some(items) = input.get_mut("input").and_then(Value::as_array_mut) else {
                return Ok(());
            };
            for item in items {
                let parts = if item.get("role").and_then(Value::as_str) == Some("user")
                    && item.get("type").is_none_or(|t| t == "message")
                {
                    item.get_mut("content").and_then(Value::as_array_mut)
                } else if item.get("type").and_then(Value::as_str) == Some("function_call_output") {
                    item.get_mut("output").and_then(Value::as_array_mut)
                } else {
                    None
                };
                let Some(parts) = parts else {
                    continue;
                };
                for part in parts {
                    if part.get("type").and_then(Value::as_str) != Some("input_image") {
                        continue;
                    }
                    let object = part
                        .as_object()
                        .ok_or_else(|| anyhow::anyhow!("invalid inline image part"))?;
                    ensure!(
                        object.contains_key("image_url")
                            && object
                                .keys()
                                .all(|key| matches!(key.as_str(), "type" | "image_url" | "detail")),
                        "unsupported inline image part fields"
                    );
                    let url = object["image_url"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("inline image_url must be a string"))?;
                    validate_image_data_uri(url)?;
                    validate_optional_detail(object)?;
                    *part = serde_json::json!({"type": "input_text", "text": ""});
                }
            }
        }
        "anthropic.messages" => {
            let Some(messages) = input.get_mut("messages").and_then(Value::as_array_mut) else {
                return Ok(());
            };
            for message in messages {
                if message.get("role").and_then(Value::as_str) != Some("user") {
                    continue;
                }
                let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
                    continue;
                };
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("image") => validate_and_replace_anthropic_image(block)?,
                        Some("tool_result") => {
                            if let Some(nested_blocks) =
                                block.get_mut("content").and_then(Value::as_array_mut)
                            {
                                for nested in nested_blocks {
                                    if nested.get("type").and_then(Value::as_str) == Some("image") {
                                        validate_and_replace_anthropic_image(nested)?;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Places the caller's safety identifier as the server takes it, so it never refuses a call.
/// An older agent sends it under its harness's option name. OpenAI gets it as
/// `safety_identifier`; an `endpoint` that only speaks OpenAI's API gets none, as it may
/// refuse a field it does not know. Every other member keeps its exact bytes.
pub(crate) fn place_safety_identifier(
    route: &str,
    endpoint: bool,
    bytes: Bytes,
) -> anyhow::Result<Bytes> {
    const HARNESS: &str = "safetyIdentifier";
    const OPENAI: &str = "safety_identifier";
    if !matches!(route, "openai.chat" | "openai.responses") || bytes.len() > MAX_INPUT_BYTES {
        return Ok(bytes);
    }
    // A repeated key must be refused here: the map below would keep only one of them.
    let present = |input: &Value, name| input.get(name).is_some();
    let input = parse_strict_json(&bytes)?;
    if !present(&input, HARNESS) && !(endpoint && present(&input, OPENAI)) {
        return Ok(bytes);
    }
    let mut members: BTreeMap<String, Box<RawValue>> = serde_json::from_slice(&bytes)?;
    let identifier = members.remove(HARNESS);
    if endpoint {
        members.remove(OPENAI);
    } else if let Some(identifier) = identifier {
        members.entry(OPENAI.into()).or_insert(identifier);
    }
    Ok(serde_json::to_vec(&members)?.into())
}

/// Pilot accepts stateless text, strictly validated inline raster images, and caller-executed
/// function tools only.
#[cfg(test)]
pub(crate) fn inspect(route: &str, bytes: &[u8]) -> anyhow::Result<Request> {
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_INPUT_BYTES);
    let mut input = parse_strict_json(bytes)?;
    inspect_value(route, &mut input)
}

fn inspect_value(route: &str, input: &mut Value) -> anyhow::Result<Request> {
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
            "metadata",
            "stream",
            "stop_sequences",
        ],
        _ => bail!("unsupported route"),
    };
    ensure!(object.keys().all(|key| fields.contains(&key.as_str())));
    ensure!(input["stream"] == true);
    if route == "anthropic.messages"
        && let Some(metadata) = input.get("metadata")
    {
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
    let model = model.to_owned();
    clean_inline_images(input, route)?;
    exempt_tool_inputs(input, route)?;
    reject_content(input, 0)?;
    Ok(Request { model, max_output })
}

/// Validate native web search separately; only Studio's lease can authorize forwarding it.
/// Other provider-hosted tools, attachments and remote resources keep the normal refusal.
pub(crate) fn inspect_web(route: &str, bytes: &[u8]) -> anyhow::Result<(Request, bool)> {
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_INPUT_BYTES);
    let mut input = parse_strict_json(bytes)?;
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
    // Tool arguments are data here too: a `type` or `url` inside them is not web evidence.
    exempt_tool_inputs(&mut input, route)?;
    clean_web_history(&mut input, route, 0)?;
    Ok((inspect_value(route, &mut input)?, web))
}

/// The arguments a model wrote for a client tool are data, not provider instructions, so the
/// remote-content guard does not read their key names. Only the `input` of a `tool_use` block in
/// an assistant message qualifies; every other position keeps the guard. The depth limit still
/// applies, counting from the request root.
fn exempt_tool_inputs(input: &mut Value, route: &str) -> anyhow::Result<()> {
    if route != "anthropic.messages" {
        return Ok(());
    }
    let Some(messages) = input.get_mut("messages").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            // Anthropic requires an arguments object; any other shape keeps the guard.
            if let Some(arguments) = block.get_mut("input").filter(|input| input.is_object()) {
                // messages, message, content, block, input.
                check_depth(arguments, 5)?;
                *arguments = Value::Null;
            }
        }
    }
    Ok(())
}

fn check_depth(value: &Value, depth: usize) -> anyhow::Result<()> {
    ensure!(depth <= 32);
    match value {
        Value::Object(object) => {
            for child in object.values() {
                check_depth(child, depth + 1)?;
            }
        }
        Value::Array(values) => {
            for child in values {
                check_depth(child, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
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
                            "reasoning_text",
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
