//! Earlier turns of a conversation, as a server that only speaks OpenAI's Responses API
//! can read them.
//!
//! The agent sends the whole conversation with each call. OpenAI fills in what an item leaves
//! out; other servers do not all do so, and llama.cpp refuses the call for one item it cannot
//! name. OpenAI itself never comes through here, so its requests keep their exact bytes.

use crate::policy::{MAX_INPUT_BYTES, parse_strict_json};
use axum::body::Bytes;
use serde_json::{Value, json, value::RawValue};
use std::collections::BTreeMap;

/// Names each earlier item in full. Every other item and member keeps its exact bytes.
pub(crate) fn complete(bytes: Bytes) -> anyhow::Result<Bytes> {
    // A repeated key must be refused by the check that follows: the maps below would keep
    // only one of them.
    let read = parse_strict_json(&bytes)?;
    let Some(items) = read["input"].as_array() else {
        return Ok(bytes);
    };
    if !items.iter().any(incomplete) {
        return Ok(bytes);
    }
    let mut members: BTreeMap<String, Box<RawValue>> = serde_json::from_slice(&bytes)?;
    let written: Vec<Box<RawValue>> = serde_json::from_str(members["input"].get())?;
    let mut input = Vec::with_capacity(written.len());
    for (item, raw) in items.iter().zip(written) {
        if !incomplete(item) {
            input.push(raw);
        } else if let Some(item) = completed(item.clone()) {
            input.push(serde_json::value::to_raw_value(&item)?);
        }
    }
    members.insert("input".into(), serde_json::value::to_raw_value(&input)?);
    let completed = serde_json::to_vec(&members)?;
    // A conversation at the size limit goes as it is rather than not at all.
    Ok(if completed.len() > MAX_INPUT_BYTES {
        bytes
    } else {
        completed.into()
    })
}

fn incomplete(item: &Value) -> bool {
    untyped_answer(item) || summary_only(item)
}

/// The model's own earlier text, without the type that tells it from a person's message.
fn untyped_answer(item: &Value) -> bool {
    item["role"] == "assistant" && item.get("type").is_none()
}

/// Reasoning from a server that encrypts none. The agent keeps its text as a summary, but
/// these servers read `content`, and llama.cpp requires it.
fn summary_only(item: &Value) -> bool {
    item["type"] == "reasoning" && item["encrypted_content"] == "" && item.get("content").is_none()
}

/// `None` leaves the item out: reasoning without text says nothing.
fn completed(mut item: Value) -> Option<Value> {
    if untyped_answer(&item) {
        item["type"] = json!("message");
        return Some(item);
    }
    let text = item["summary"]
        .as_array()?
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // The summary is emptied because Ollama reads both, and would read the text twice.
    (!text.is_empty()).then(|| {
        json!({"type": "reasoning", "summary": [], "content": [{"type": "reasoning_text", "text": text}]})
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed_input(input: Value) -> Value {
        let body = serde_json::to_vec(&json!({"model": "m", "input": input})).unwrap();
        let sent = complete(body.into()).unwrap();
        serde_json::from_slice::<Value>(&sent).unwrap()["input"].clone()
    }

    #[test]
    fn a_body_with_nothing_to_complete_keeps_its_exact_bytes() {
        for body in [
            r#"{ "input":"hello",  "model":"m"}"#,
            r#"{ "model":"m"}"#,
            r#"{ "input":[{"role":"user","content":"hi"}, {"type":"message","role":"assistant","content":"yes"}] }"#,
        ] {
            assert_eq!(complete(body.into()).unwrap(), body);
        }
    }

    #[test]
    fn reasoning_a_server_encrypted_goes_back_as_it_came() {
        let item = json!([{"type": "reasoning", "summary": [], "encrypted_content": "sealed"}]);
        assert_eq!(completed_input(item.clone()), item);
    }

    #[test]
    fn reasoning_without_text_is_left_out() {
        let user = json!({"role": "user", "content": "hi"});
        let empty = json!({"type": "reasoning", "summary": [], "encrypted_content": ""});
        assert_eq!(completed_input(json!([empty, user])), json!([user]));
    }

    #[test]
    fn a_repeated_key_is_left_for_the_check_to_refuse() {
        let twice = r#"{"input":[{"role":"assistant","role":"user","content":"hi"}]}"#;
        assert!(complete(twice.into()).is_err());
    }

    #[test]
    fn a_conversation_at_the_size_limit_goes_as_it_is() {
        let frame = r#"{"input":[{"role":"assistant","content":""}]}"#.len();
        let text = "a".repeat(MAX_INPUT_BYTES - frame);
        let body = format!(r#"{{"input":[{{"role":"assistant","content":"{text}"}}]}}"#);
        assert_eq!(body.len(), MAX_INPUT_BYTES);
        assert!(complete(body.clone().into()).unwrap() == body);
    }
}
