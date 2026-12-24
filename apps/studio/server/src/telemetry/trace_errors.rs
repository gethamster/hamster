//! The errors an application recorded in one trace, as a project reader sees them. Their
//! text is the application's own and can hold anything it put there: Studio masks it here,
//! before the page or an agent gets it, and never stores or logs it.
use super::trace_snapshot::{redact_email, redact_userinfo};
use crate::error::{AppError, AppResult};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::sync::LazyLock;

/// What follows `?` or `#` in a web address or path. It runs to the last `&` of the word,
/// since a query can hold quotes, and from there to a double quote.
static URL_QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(/(?:[\w.~%@:\[-][^\s"<>?#]*)?[?#])(\S*&[^\s"]*|[^\s"]+)"#)
        .expect("URL query pattern")
});
/// The `:line:column` of a stack frame and the punctuation around the address.
static AFTER_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?::\d{1,9}:\d{1,9})?[)\]}>'`.,;:\\]*$").expect("text after a URL pattern")
});

fn remove_url_queries(text: &str) -> String {
    URL_QUERY
        .replace_all(text, |caps: &Captures| {
            let query = &caps[2];
            let end = AFTER_URL.find(query).map_or(query.len(), |m| m.start());
            if end == 0 {
                return caps[0].to_owned();
            }
            format!("{}[removed]{}", &caps[1], &query[end..])
        })
        .into_owned()
}

/// Masks passwords in web addresses, email addresses, secrets and the query of web
/// addresses, in that order. Unlike the Start work snapshot, it keeps every line.
fn mask(text: &str) -> String {
    let text = redact_email(&redact_userinfo(text));
    remove_url_queries(&crate::log_redact::redact(&text))
}

/// Signals' answer with every text masked and only the fields named here, so a field a
/// later Signals adds never passes unmasked. `available` is false when this installation's
/// Signals is too old to have the read.
pub(super) fn shown(data: &Value) -> AppResult<Value> {
    let items = data["items"].as_array().ok_or_else(|| {
        AppError::Unavailable(
            "Signals couldn't load error details. Try again in a few minutes.".into(),
        )
    })?;
    let items: Vec<Value> = items
        .iter()
        .map(|item| {
            let masked = |key: &str| mask(item[key].as_str().unwrap_or_default());
            json!({
                "scope": item["scope"],
                "environment": item["environment"],
                "span_id": item["span_id"],
                "service": item["service"],
                "at": item["at"],
                "error_type": masked("error_type"),
                "message": masked("message"),
                "stacktrace": masked("stacktrace"),
                "cut": item["cut"] == true,
            })
        })
        .collect();
    Ok(json!({
        "available": data["available"] != false,
        "items": items,
        "truncated": data["truncated"] == true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_every_text_and_keeps_the_stack_readable() {
        let stack = "StorageError: PUT https://files.example.com/a.mp3?sig=url-fixture answered 403\n    at put (https://app.example.com/_next/a.js?dpl=dpl-fixture:88:11)\n    at POST (/app/route.ts:27:20)";
        let shown = shown(&json!({"items":[{
            "scope":"product", "environment":"production", "span_id":"1111111111111111",
            "service":"shop", "at":"2026-12-23T00:00:00Z", "cut":true,
            "error_type":"StorageError token=type-fixture",
            "message":"jane.doe@example.com: postgres://app:pass-fixture@db/x password=\"two words-fixture",
            "stacktrace":stack, "log_body":"body-fixture"
        }], "truncated":true}))
        .unwrap();
        assert_eq!(
            shown,
            json!({"available":true, "truncated":true, "items":[{
                "scope":"product", "environment":"production", "span_id":"1111111111111111",
                "service":"shop", "at":"2026-12-23T00:00:00Z", "cut":true,
                "error_type":"StorageError token=[redacted]",
                "message":"[redacted]: postgres://[redacted]@db/x password=[redacted]",
                "stacktrace":"StorageError: PUT https://files.example.com/a.mp3?[removed] answered 403\n    at put (https://app.example.com/_next/a.js?[removed]:88:11)\n    at POST (/app/route.ts:27:20)"
            }]})
        );
    }

    #[test]
    fn removes_whole_queries_and_leaves_other_text() {
        for (text, expected) in [
            (
                r#"Get "https://x.test/a?b=1": EOF"#,
                r#"Get "https://x.test/a?[removed]": EOF"#,
            ),
            (
                r#"{"url":"https://x.test/a?b=1","code":403}"#,
                r#"{"url":"https://x.test/a?[removed]","code":403}"#,
            ),
            (
                r#"GET /a?filter={"id":"1"}&sig=fixture failed"#,
                "GET /a?[removed] failed",
            ),
            ("GET /a?name=O'Brien&sig=fixture.", "GET /a?[removed]."),
            (
                "open 'https://x.test/#key=fixture'",
                "open 'https://x.test/#[removed]'",
            ),
            ("redirect to /?code=fixture", "redirect to /?[removed]"),
            ("Is it /a? Yes, issue #3", "Is it /a? Yes, issue #3"),
            (
                "at Store.#put (/app/a.js:1:2)",
                "at Store.#put (/app/a.js:1:2)",
            ),
        ] {
            assert_eq!(mask(text), expected);
        }
    }

    #[test]
    fn an_older_signals_is_not_a_trace_without_errors() {
        let older = shown(&json!({"available":false, "items":[]})).unwrap();
        assert_eq!(
            older,
            json!({"available":false, "items":[], "truncated":false})
        );
        assert!(shown(&json!({"error":"x"})).is_err());
    }
}
