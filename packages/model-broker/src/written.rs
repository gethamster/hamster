//! What the model wrote in a stream, apart from the provider's framing, and how the broker
//! ends a stream that reached a limit.
//!
//! A provider wraps a few characters of text in an event of several hundred bytes, and
//! OpenRouter repeats each piece of reasoning in it. A call's `max_output_bytes` is a limit
//! on the text, reasoning and tool arguments, so only these count against it. The raw
//! stream has its own, much wider ceiling ([`stream_ceiling`]), which stops a provider that
//! sends events without content.
use crate::contract::Route;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Bytes of a stream that are not per token: the request a Responses stream repeats in its
/// first and last events (each event is at most 256 KiB), and keep-alive comments.
const STREAM_BASE: u64 = 1024 * 1024;
/// Raw bytes one output token may take. An OpenRouter event for one reasoning token, which
/// carries the token twice, is 400 to 600 bytes; hosted replies measured 48 at the median
/// and 121 at most.
const STREAM_PER_TOKEN: u64 = 1024;

/// What a tool call that a limit cut off gets in place of the rest of its arguments. It has
/// no JSON punctuation, so the arguments cannot be read as JSON whatever came before, and
/// the call never runs, also when no argument had arrived yet. The model reads it.
const CUT_TOOL_CALL: &str = " This reply reached its length limit before the tool call was complete so the call did not run";

/// The most tool calls and blocks one stream may leave open, so an endpoint cannot fill the
/// broker's memory with their names.
pub(crate) const MAX_OPEN: usize = 1_024;

/// The most raw bytes a call's stream may have: enough for all its output tokens with one
/// event for each.
pub(crate) fn stream_ceiling(max_output_tokens: u64) -> u64 {
    STREAM_BASE.saturating_add(max_output_tokens.saturating_mul(STREAM_PER_TOKEN))
}

/// Whether the route's stream has the Chat Completions form.
pub(crate) fn is_chat(route: Route) -> bool {
    match route {
        Route::OpenRouter | Route::Tuara | Route::OpenAiChat => true,
        Route::OpenAiResponses | Route::Anthropic | Route::Google => false,
    }
}

/// A tool call the stream has started.
#[derive(Default)]
struct ToolCall {
    /// The provider's id for the call, when it named one.
    id: Option<String>,
    name: String,
}

#[derive(Default)]
pub(crate) struct Written {
    bytes: u64,
    /// Tool calls that may still get arguments, by the key their next event names.
    calls: BTreeMap<String, ToolCall>,
    /// Anthropic text and thinking blocks that are open.
    blocks: BTreeSet<u64>,
}

impl Written {
    /// Text, reasoning and tool-call bytes so far.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Tool calls and blocks that are not closed.
    pub fn open(&self) -> usize {
        self.calls.len() + self.blocks.len()
    }

    fn add(&mut self, text: &Value) {
        self.bytes += length(text);
    }

    /// Counts one provider event.
    pub fn read(&mut self, event: &Value, route: Route) {
        match route {
            Route::OpenRouter | Route::Tuara | Route::OpenAiChat => self.read_chat(event),
            Route::Google => self.read_google(event),
            Route::Anthropic => self.read_messages(event),
            Route::OpenAiResponses => self.read_responses(event),
        }
    }

    fn read_chat(&mut self, event: &Value) {
        for choice in list(&event["choices"]) {
            let delta = &choice["delta"];
            self.add(&delta["content"]);
            self.add(&delta["refusal"]);
            // One piece of reasoning under up to three names.
            let details: u64 = list(&delta["reasoning_details"])
                .map(|detail| length(&detail["text"]) + length(&detail["summary"]))
                .sum();
            self.bytes += length(&delta["reasoning"])
                .max(length(&delta["reasoning_content"]))
                .max(details);
            for (position, call) in list(&delta["tool_calls"]).enumerate() {
                let function = &call["function"];
                self.add(&function["name"]);
                self.add(&function["arguments"]);
                let index = call["index"].as_u64().unwrap_or(position as u64);
                let started = self.calls.entry(index.to_string()).or_default();
                if let Some(id) = call["id"].as_str().filter(|id| !id.is_empty()) {
                    started.id = Some(id.to_owned());
                }
            }
        }
    }

    fn read_google(&mut self, event: &Value) {
        for part in list(&event["candidates"]).flat_map(|item| list(&item["content"]["parts"])) {
            self.add(&part["text"]);
            let call = &part["functionCall"];
            if call.is_object() {
                self.add(&call["name"]);
                self.bytes += call["args"].to_string().len() as u64;
            }
        }
    }

    fn read_messages(&mut self, event: &Value) {
        let index = event["index"].as_u64().unwrap_or(0);
        match event["type"].as_str() {
            Some("content_block_start") => {
                let block = &event["content_block"];
                self.add(&block["name"]);
                self.add(&block["text"]);
                self.add(&block["thinking"]);
                match block["type"].as_str() {
                    Some("tool_use") => {
                        self.calls.insert(index.to_string(), ToolCall::default());
                    }
                    Some("text" | "thinking" | "redacted_thinking") => {
                        self.blocks.insert(index);
                    }
                    _ => {}
                }
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                for key in ["text", "thinking", "partial_json"] {
                    self.add(&delta[key]);
                }
            }
            Some("content_block_stop") => {
                self.calls.remove(&index.to_string());
                self.blocks.remove(&index);
            }
            _ => {}
        }
    }

    fn read_responses(&mut self, event: &Value) {
        let kind = event["type"].as_str().unwrap_or_default();
        let item = &event["item"];
        let id = item["id"].as_str().unwrap_or_default();
        match kind {
            "response.output_item.added" => {
                self.add(&item["name"]);
                if item["type"] == "function_call" {
                    self.calls.insert(
                        id.to_owned(),
                        ToolCall {
                            id: item["call_id"].as_str().map(str::to_owned),
                            name: item["name"].as_str().unwrap_or_default().to_owned(),
                        },
                    );
                }
            }
            "response.output_item.done" => {
                self.calls.remove(id);
            }
            // Text, refusals, reasoning and arguments all arrive as string deltas; the
            // `done` events that repeat them whole do not count.
            _ if kind.ends_with(".delta") => self.add(&event["delta"]),
            _ => {}
        }
    }

    /// The events that end this stream as the provider ends one that reached its output
    /// limit, so any client keeps the text it has and reads a length finish. A tool call
    /// that may be incomplete is closed with arguments that are not JSON, so it never runs.
    pub fn ending(&self, route: Route) -> String {
        match route {
            Route::OpenRouter | Route::Tuara | Route::OpenAiChat => self.end_chat(),
            // Google sends a function call whole, so none is open.
            Route::Google => event(
                &json!({"candidates":[{"index":0,"content":{"role":"model","parts":[]},
                "finishReason":"MAX_TOKENS"}]}),
            ),
            Route::Anthropic => self.end_messages(),
            Route::OpenAiResponses => self.end_responses(),
        }
    }

    fn end_chat(&self) -> String {
        // A chat stream does not say when a call's arguments are complete.
        let calls: Vec<Value> = self
            .calls
            .iter()
            .filter_map(|(index, call)| {
                let index: u64 = index.parse().ok()?;
                let mut cut = json!({"index":index,"function":{"arguments":CUT_TOOL_CALL}});
                if let Some(id) = &call.id {
                    cut["id"] = json!(id);
                }
                Some(cut)
            })
            .collect();
        let mut ending = String::new();
        if !calls.is_empty() {
            ending += &event(&json!({"choices":[{"index":0,"delta":{"tool_calls":calls},
                "finish_reason":null}]}));
        }
        ending += &event(&json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}));
        ending + "data: [DONE]\n\n"
    }

    fn end_messages(&self) -> String {
        let stop = |index: u64| event(&json!({"type":"content_block_stop","index":index}));
        let mut ending = String::new();
        for index in &self.blocks {
            ending += &stop(*index);
        }
        for index in self.calls.keys().filter_map(|index| index.parse().ok()) {
            ending += &event(&json!({"type":"content_block_delta","index":index,
                "delta":{"type":"input_json_delta","partial_json":CUT_TOOL_CALL}}));
            ending += &stop(index);
        }
        ending += &event(&json!({"type":"message_delta",
            "delta":{"stop_reason":"max_tokens","stop_sequence":null},"usage":{}}));
        ending + &event(&json!({"type":"message_stop"}))
    }

    fn end_responses(&self) -> String {
        let mut ending = String::new();
        for (id, call) in &self.calls {
            ending += &event(&json!({"type":"response.output_item.done",
                "item":{"id":id,"type":"function_call","status":"incomplete",
                    "call_id":call.id,"name":call.name,"arguments":CUT_TOOL_CALL}}));
        }
        ending
            + &event(
                &json!({"type":"response.incomplete","response":{"status":"incomplete",
                "incomplete_details":{"reason":"max_output_tokens"}}}),
            )
    }
}

fn length(text: &Value) -> u64 {
    text.as_str().map_or(0, |text| text.len() as u64)
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// One server-sent event. A typed event also names its type on its own line, as OpenAI and
/// Anthropic do.
fn event(data: &Value) -> String {
    match data["type"].as_str() {
        Some(kind) => format!("event: {kind}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    }
}

#[cfg(test)]
#[path = "written_tests.rs"]
mod tests;
