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

/// Replace OpenShell placeholders (`[redacted-credential]`) and real secret
/// patterns (`[redacted]`, via [`system_secret_redact::redact_secrets`]).
pub fn text(input: &str) -> Cow<'_, str> {
    let after_placeholders = redact_placeholders(input);
    match after_placeholders {
        Cow::Borrowed(clean) => system_secret_redact::redact_secrets(clean),
        Cow::Owned(replaced) => match system_secret_redact::redact_secrets(&replaced) {
            Cow::Borrowed(_) => Cow::Owned(replaced),
            Cow::Owned(redacted) => Cow::Owned(redacted),
        },
    }
}

fn redact_placeholders(input: &str) -> Cow<'_, str> {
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

/// Largest tool result the model receives, as serialized JSON bytes (about 16,000 tokens).
/// A result stays in the conversation and is sent again on every later model call, so one
/// oversized result costs its size times the calls that follow it.
pub const MAX_MODEL_RESULT_BYTES: usize = 64 * 1024;
/// How much of an oversized result the model still receives. JSON escaping can double it.
const PARTIAL_RESULT_BYTES: usize = MAX_MODEL_RESULT_BYTES / 2;

/// Replace a result over [`MAX_MODEL_RESULT_BYTES`] with its start and how to ask for less.
/// The stored result is unchanged.
pub fn bounded(input: JsonValue) -> JsonValue {
    let bytes = serde_json::to_vec(&input).map_or(0, |encoded| encoded.len());
    if bytes <= MAX_MODEL_RESULT_BYTES {
        return input;
    }
    let text = match input {
        JsonValue::String(text) => text,
        other => other.to_string(),
    };
    let mut end = PARTIAL_RESULT_BYTES.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    serde_json::json!({
        "truncated": true,
        "bytes": bytes,
        "limitBytes": MAX_MODEL_RESULT_BYTES,
        "partial": &text[..end],
        "next": "This result was too large to return. `partial` is only its start, so it can end in the middle of a value. Call the tool again for less: one item by its ID, a smaller limit, a line range, or a more specific query.",
    })
}

/// A tool result as the model receives it: redacted, then bounded.
pub fn model_value(input: JsonValue) -> JsonValue {
    bounded(value(input))
}

/// A tool error for the model, redacted; errors reach it without a projection.
pub fn error(error: impl std::fmt::Display) -> ToolError {
    ToolError::message(text(&error.to_string()).into_owned())
}

/// Redact only OpenShell credential placeholders (and omit binary blobs) in a JSON value.
/// Used for `read_file` outputs that feed `edit_file` / `write_file` round trips so
/// token-shaped test fixtures or doc examples in repository files are never silently
/// rewritten to `[redacted]`. Outbound streams, transcripts, and Slack replies still
/// apply full secret redaction before anything leaves the agent.
pub fn file_read_value(input: JsonValue) -> JsonValue {
    match input {
        JsonValue::String(value) if binary(&value) => JsonValue::String(format!(
            "[binary output omitted: {} characters]",
            value.chars().count()
        )),
        JsonValue::String(value) => JsonValue::String(redact_placeholders(&value).into_owned()),
        JsonValue::Array(items) => {
            JsonValue::Array(items.into_iter().map(file_read_value).collect())
        }
        JsonValue::Object(entries) => JsonValue::Object(
            entries
                .into_iter()
                .map(|(key, entry)| {
                    (
                        redact_placeholders(&key).into_owned(),
                        file_read_value(entry),
                    )
                })
                .collect(),
        ),
        other => other,
    }
}

/// A `read_file` result as the model receives it: OpenShell placeholders and binary blobs
/// stripped, then bounded, while preserving literal file text for edit/write round trips.
pub fn model_file_read_value(input: JsonValue) -> JsonValue {
    bounded(file_read_value(input))
}

/// Project a file-reading tool's result to the model with OpenShell placeholders and binary
/// blobs stripped and size bounded, without rewriting repository text to `[redacted]`.
pub fn model_output_file_read(mut definition: ToolDefinition) -> ToolDefinition {
    debug_assert!(definition.to_model_output.is_none());
    definition.to_model_output = Some(Arc::new(|output: JsonValue| {
        Box::pin(async move {
            Ok(match model_file_read_value(output) {
                JsonValue::String(text) => ToolModelOutput::text(text),
                other => ToolModelOutput::json(other),
            })
        })
    }));
    definition
}

/// Project a static tool's result to the model with placeholders redacted and its size
/// bounded. The stored result is unchanged; this is the harness's default projection plus both.
pub fn model_output(mut definition: ToolDefinition) -> ToolDefinition {
    debug_assert!(definition.to_model_output.is_none());
    definition.to_model_output = Some(Arc::new(|output: JsonValue| {
        Box::pin(async move {
            Ok(match model_value(output) {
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

    /// Foundry, 2026-11-10: one 103 kB thread listing took a Chief ask from 25k to 60k input
    /// tokens a call, and its 1M per-session window was spent fourteen calls later.
    #[test]
    fn an_oversized_result_reaches_the_model_as_its_start_and_how_to_narrow() {
        let small = json!({"results": [{"path": "src/main.rs", "excerpt": "fn main() {}"}]});
        assert_eq!(model_value(small.clone()), small);
        let exact = json!("a".repeat(MAX_MODEL_RESULT_BYTES - 2));
        assert_eq!(bounded(exact.clone()), exact);

        let listing = json!([{"id": "thread", "progress": "é\"\\".repeat(40_000)}]);
        let original = listing.to_string().len();
        let bound = model_value(listing);
        assert_eq!(bound["truncated"], true);
        assert_eq!(bound["bytes"], original);
        assert_eq!(bound["limitBytes"], MAX_MODEL_RESULT_BYTES);
        assert!(
            bound["partial"]
                .as_str()
                .unwrap()
                .starts_with(r#"[{"id":"thread""#)
        );
        assert!(
            bound["next"]
                .as_str()
                .unwrap()
                .contains("Call the tool again")
        );
        assert!(bound.to_string().len() <= MAX_MODEL_RESULT_BYTES + 1024);

        let text = bounded(json!("line\n".repeat(40_000)));
        assert!(text["partial"].as_str().unwrap().starts_with("line\nline"));
        // A credential in the part that is kept is still redacted.
        let secret = format!("openshell:resolve:env:v1_TOKEN {}", "x".repeat(100_000));
        assert!(
            !model_value(json!(secret))
                .to_string()
                .contains("openshell:resolve:env")
        );
    }

    #[test]
    fn real_secrets_in_tool_outputs_are_redacted_while_normal_code_and_ids_stay_intact() {
        let gh = format!("ghp_{}", "A".repeat(36));
        let aws = "AKIAIOSFODNN7EXAMPLE";
        let stripe = "sk_live_51NxFixtureSecretKey1234";
        let slack = "xoxb-1234567890-1234567890123-fixtureTokenABC";
        let anthropic = "sk-ant-api03-fixtureAnthropicKey1234567890";
        let whsec = "whsec_fixtureWebhookSigningKey1234";
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let aws_secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\n-----END PRIVATE KEY-----";

        let tool_result = json!({
            "exitCode": 0,
            "stdout": format!(
                "GITHUB_TOKEN={gh}\nAWS_ACCESS_KEY_ID={aws}\nAWS_SECRET_ACCESS_KEY={aws_secret}\nSTRIPE={stripe}\nSLACK={slack}\n\
                 ANTHROPIC={anthropic}\nWEBHOOK={whsec}\nJWT={jwt}\nAuthorization: Bearer tok_9876543210\n{pem}\n\
                 commit 2bd39dd71f738416b9bc8f1ae140841a14aca8ff\n\
                 thread de486aa3-64a9-4015-a79f-2d18839b1993\n\
                 https://foundry.tryhamster.dev/#thread=de486aa3-64a9-4015-a79f-2d18839b1993\n\
                 fn post(token: &str, session_id: Uuid, authorization: Option<String>) {{}}"
            ),
            "stderr": "",
        });
        let projected = model_value(tool_result);
        let stdout = projected["stdout"].as_str().unwrap();

        for secret in [
            gh.as_str(),
            aws,
            aws_secret,
            stripe,
            slack,
            anthropic,
            whsec,
            jwt,
            "tok_9876543210",
            "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw",
        ] {
            assert!(!stdout.contains(secret), "{secret} leaked in {stdout}");
        }
        assert!(stdout.contains("[redacted]"));
        // Normal developer text, SHAs, UUIDs, URLs, and code stay verbatim.
        assert!(stdout.contains("commit 2bd39dd71f738416b9bc8f1ae140841a14aca8ff"));
        assert!(stdout.contains("thread de486aa3-64a9-4015-a79f-2d18839b1993"));
        assert!(stdout.contains(
            "https://foundry.tryhamster.dev/#thread=de486aa3-64a9-4015-a79f-2d18839b1993"
        ));
        assert!(
            stdout.contains(
                "fn post(token: &str, session_id: Uuid, authorization: Option<String>) {}"
            )
        );

        // Tool errors are also scrubbed before reaching the model.
        let err = error(format!(
            "curl failed with Authorization: Bearer tok_9876543210 and {gh}"
        ))
        .to_string();
        assert!(!err.contains("tok_9876543210") && !err.contains(&gh));
        assert!(err.contains("[redacted]"));
    }

    #[tokio::test]
    async fn read_edit_write_round_trip_preserves_jwt_and_test_key_fixtures() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fixtures.rs");
        let full_jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let stripe_test = "sk_test_51NxDocFixture1234";
        let original = format!(
            "// status: draft\nconst TEST_JWT: &str = \"{full_jwt}\";\nconst DOC_KEY: &str = \"{stripe_test}\";\n"
        );
        std::fs::write(&file, &original).unwrap();

        // 1. Agent reads the file through read_file's model projection (`model_output_file_read`).
        let project = model_output_file_read(adam::tools::read_file())
            .to_model_output
            .unwrap();
        let on_disk = std::fs::read_to_string(&file).unwrap();
        let ToolModelOutput::Text { value: model_view } = project(json!(on_disk)).await.unwrap()
        else {
            panic!("expected text output from read_file projection");
        };
        assert!(!model_view.contains("[redacted]"));
        assert!(model_view.contains(full_jwt));
        assert!(model_view.contains(stripe_test));

        // 2. Agent edits an unrelated line based on what it read and writes the file back.
        let edited = model_view.replace("// status: draft", "// status: reviewed");
        std::fs::write(&file, &edited).unwrap();

        // 3. The repository file retains both token-shaped fixtures verbatim without `[redacted]`.
        let final_contents = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            final_contents,
            format!(
                "// status: reviewed\nconst TEST_JWT: &str = \"{full_jwt}\";\nconst DOC_KEY: &str = \"{stripe_test}\";\n"
            )
        );
        assert!(!final_contents.contains("[redacted]"));

        // 4. OpenShell gateway placeholders are still stripped on file reads so model calls never fail.
        let ToolModelOutput::Text {
            value: with_placeholder,
        } = project(json!("TOKEN=openshell:resolve:env:v1_SECRET"))
            .await
            .unwrap()
        else {
            panic!("expected text output");
        };
        assert_eq!(with_placeholder, "TOKEN=[redacted-credential]");
    }
}
