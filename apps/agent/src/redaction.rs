//! Keep OpenShell credential placeholders and binary output out of model requests.
//!
//! The gateway refuses a model request whose body contains a placeholder, so one
//! leaked by a tool result (an `env` dump, a token file, `/proc/*/environ`) stops
//! the conversation permanently. Binary output (`cat` of an image) can trip a
//! provider's content filter, which fails the turn and every retry that resends it.
//! Redaction applies only to what the model sees; files, receipts and journals keep
//! the original text.
use adam::{JsonValue, ToolDefinition, ToolError, ToolModelOutput};
use std::{borrow::Cow, sync::Arc};

pub const REDACTED: &str = "[redacted-credential]";
/// `openshell:resolve:…` is the gateway reference; `OPENSHELL-RESOLVE-ENV-…` is
/// the same reference framed for subscription clients (see `coding_auth`).
const PREFIXES: [&str; 2] = ["openshell:resolve:", "OPENSHELL-RESOLVE-ENV-"];

fn reference_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'.' | b'-')
}

/// Replace each placeholder (a prefix followed by at least one reference byte).
pub fn text(input: &str) -> Cow<'_, str> {
    if !PREFIXES.iter().any(|prefix| input.contains(prefix)) {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut output = String::with_capacity(input.len());
    let (mut copied, mut index) = (0, 0);
    while index < bytes.len() {
        let matched = PREFIXES.iter().find_map(|prefix| {
            let start = index + prefix.len();
            (bytes[index..].starts_with(prefix.as_bytes())
                && bytes.get(start).copied().is_some_and(reference_byte))
            .then_some(start)
        });
        match matched {
            Some(start) => {
                let end = start
                    + bytes[start..]
                        .iter()
                        .take_while(|byte| reference_byte(**byte))
                        .count();
                output.push_str(&input[copied..index]);
                output.push_str(REDACTED);
                (copied, index) = (end, end);
            }
            None => index += 1,
        }
    }
    output.push_str(&input[copied..]);
    Cow::Owned(output)
}

/// Text decoded from binary bytes: at least two characters, and more than a tenth,
/// are undecodable (U+FFFD from a lossy decode) or control characters (NUL
/// included; line breaks, tabs and the escape that starts a colour code excluded).
fn binary(input: &str) -> bool {
    let (mut chars, mut odd) = (0usize, 0usize);
    for c in input.chars() {
        chars += 1;
        if c == char::REPLACEMENT_CHARACTER
            || (c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x1b'))
        {
            odd += 1;
        }
    }
    odd > 1 && odd * 10 > chars
}

/// Redact every string (and object key) in a tool result; binary text becomes a
/// short placeholder with its length.
pub fn value(input: JsonValue) -> JsonValue {
    match input {
        JsonValue::String(value) if binary(&value) => JsonValue::String(format!(
            "[binary output omitted: {} characters]",
            value.chars().count()
        )),
        JsonValue::String(value) => JsonValue::String(text(&value).into_owned()),
        JsonValue::Array(items) => JsonValue::Array(items.into_iter().map(value).collect()),
        JsonValue::Object(entries) => JsonValue::Object(
            entries
                .into_iter()
                .map(|(key, entry)| (text(&key).into_owned(), value(entry)))
                .collect(),
        ),
        other => other,
    }
}

/// A tool error for the model, redacted; errors reach it without a projection.
pub fn error(error: impl std::fmt::Display) -> ToolError {
    ToolError::message(text(&error.to_string()).into_owned())
}

/// Project a static tool's result to the model with placeholders redacted. The
/// stored result is unchanged; this is the harness's default projection plus redaction.
pub fn model_output(mut definition: ToolDefinition) -> ToolDefinition {
    debug_assert!(definition.to_model_output.is_none());
    definition.to_model_output = Some(Arc::new(|output: JsonValue| {
        Box::pin(async move {
            Ok(match value(output) {
                JsonValue::String(text) => ToolModelOutput::text(text),
                other => ToolModelOutput::json(other),
            })
        })
    }));
    definition
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn placeholders_never_reach_the_model_but_other_text_does() {
        let environment = "PATH=/usr/bin\nOUR_GIT_TOKEN=openshell:resolve:env:v1_OUR_GIT_TOKEN\n\
            CODEX=a.b.OPENSHELL-RESOLVE-ENV-s1_CODEX_ACCESS_TOKEN rest\nnote=openshell:resolve: alone";
        assert_eq!(
            text(environment),
            "PATH=/usr/bin\nOUR_GIT_TOKEN=[redacted-credential]\n\
            CODEX=a.b.[redacted-credential] rest\nnote=openshell:resolve: alone"
        );
        assert!(matches!(text("plain output"), Cow::Borrowed(_)));
        let result =
            json!({"exitCode":0,"stdout":environment,"nested":[{"openshell:resolve:env:k":"x"}]});
        let redacted = value(result).to_string();
        assert!(!redacted.contains("openshell:resolve:env"), "{redacted}");
        assert!(!redacted.contains("OPENSHELL-RESOLVE-ENV-"), "{redacted}");
        assert!(redacted.contains("PATH=/usr/bin"));
        assert_eq!(
            error("failed: openshell:resolve:env:x").to_string(),
            "failed: [redacted-credential]"
        );
    }

    #[tokio::test]
    async fn binary_tool_output_reaches_the_model_as_a_placeholder() {
        // `cat` of a PNG (NULs) and of a compressed file (no NUL, mostly
        // undecodable bytes), lossy-decoded as a minion's bash returns them.
        // bash, grep and read_file share this projection.
        let png = String::from_utf8_lossy(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x01\0").into_owned();
        let mut compressed = vec![0x1f, 0x8b, 0x08];
        compressed.extend([0xff, 0xc3, 0x28, 0xa0, 0xe2, 0x82].repeat(8));
        let compressed = String::from_utf8_lossy(&compressed).into_owned();
        let omitted =
            |s: &str| format!("[binary output omitted: {} characters]", s.chars().count());
        let over = "aaaaaaaaa\u{fffd}\u{fffd}";
        let kept = [
            "line one\n\x1b[32mok\x1b[0m\ttab\r\nnaïve – ✓ 漢字 \u{fffd} one stray byte",
            "\x1b[31mFAIL\x1b[0m\n",
            "src/main.rs\0src/lib.rs\0src/redaction.rs\0",
            "aaaaaaaaa\u{fffd}",
            "caf\u{fffd}.txt",
            "",
        ];
        let project = model_output(adam::tools::grep()).to_model_output.unwrap();
        let projected = project(json!({
            "exitCode": 0,
            "stdout": png,
            "stderr": compressed,
            "over": over,
            "kept": kept,
            "truncated": false,
        }))
        .await
        .unwrap();
        assert_eq!(
            projected,
            ToolModelOutput::json(json!({
                "exitCode": 0,
                "stdout": omitted(&png),
                "stderr": omitted(&compressed),
                "over": omitted(over),
                "kept": kept,
                "truncated": false,
            }))
        );
        assert_eq!(
            project(json!(kept[0])).await.unwrap(),
            ToolModelOutput::text(kept[0])
        );
    }
}
