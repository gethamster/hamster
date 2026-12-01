use super::{Browse, Search, browse, read_incident};
use crate::{AppState, agent_access};
use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

const MAX_SPANS: usize = 24;
const MAX_BYTES: usize = 8_192;
const MAX_EXCEPTION_BYTES: usize = 256;
static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| {
    // The password may hold `/`, `?` or `#`: userinfo runs to the last `@` of the token.
    Regex::new(r#"(?i)\b([a-z][a-z0-9+.-]*://)[^\s"'<>/?#@:]*(?::[^\s"'<>]*)?@"#)
        .expect("URL userinfo pattern")
});
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
        .expect("email pattern")
});

/// Why no snapshot was linked; logged as a code, never with trace content.
#[derive(Clone, Copy, Debug)]
enum Missing {
    AccessRevoked,
    GrantMismatch,
    IncidentUnreadable,
    NoTraceGroup,
    TraceUnreadable,
    TraceMismatch,
    NoSpans,
}

impl Missing {
    fn code(self) -> &'static str {
        match self {
            Self::AccessRevoked => "access_revoked",
            Self::GrantMismatch => "grant_mismatch",
            Self::IncidentUnreadable => "incident_unreadable",
            Self::NoTraceGroup => "no_trace_group",
            Self::TraceUnreadable => "trace_read_error",
            Self::TraceMismatch => "trace_mismatch",
            Self::NoSpans => "no_spans",
        }
    }
}

pub(crate) async fn linked(
    state: &AppState,
    grant: &agent_access::Grant,
    id: Uuid,
) -> Option<Value> {
    match read_linked(state, grant, id).await {
        Ok(snapshot) => Some(snapshot),
        Err(missing) => {
            tracing::info!(incident = %id, reason = missing.code(), "Start work has no linked trace snapshot");
            None
        }
    }
}

async fn read_linked(
    state: &AppState,
    grant: &agent_access::Grant,
    id: Uuid,
) -> Result<Value, Missing> {
    let project = grant.project_id;
    let live = agent_access::active_grant(state, grant.id, project)
        .await
        .map_err(|_| Missing::AccessRevoked)?;
    if live.actor_id != grant.actor_id || live.org_id != grant.org_id {
        return Err(Missing::GrantMismatch);
    }
    let incident = read_incident(state, live.actor_id, live.org_id, project, id)
        .await
        .map_err(|_| Missing::IncidentUnreadable)?;
    let product = &incident["evidence"]["product"];
    let groups = if product.is_object() {
        product
    } else {
        &incident["evidence"]["fleet"]
    };
    let (group, trace) = groups["errors"]
        .as_array()
        .and_then(|errors| {
            errors.iter().find_map(|group| {
                group["trace_id"]
                    .as_str()
                    .filter(|trace| super::browse::check_trace_id(trace).is_ok())
                    .map(|trace| (group, trace.to_ascii_lowercase()))
            })
        })
        .ok_or(Missing::NoTraceGroup)?;
    let now = Utc::now();
    let hour = TimeDelta::hours(1);
    let (start, end) = group["last_seen"]
        .as_str()
        .and_then(|seen| DateTime::parse_from_rfc3339(seen).ok())
        .map(|seen| {
            let seen = seen.with_timezone(&Utc);
            let end = now.min(seen + hour);
            ((seen - hour).min(end - hour), end)
        })
        .unwrap_or((now - TimeDelta::days(30), now));
    let mut filters: Search = ["scope", "environment"]
        .into_iter()
        .filter_map(|key| {
            incident[key]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(|value| (key.to_owned(), value.to_owned()))
        })
        .collect();
    filters.insert("start".into(), start.to_rfc3339());
    filters.insert("end".into(), end.to_rfc3339());
    let data = browse(
        state,
        live.actor_id,
        live.org_id,
        project,
        Browse::Trace(&trace),
        &filters,
    )
    .await
    .map_err(|_| Missing::TraceUnreadable)?;
    let spans = data["spans"].as_array().ok_or(Missing::TraceUnreadable)?;
    if data["trace_id"] != trace || spans.iter().any(|span| span["trace_id"] != trace) {
        return Err(Missing::TraceMismatch);
    }
    let snapshot = sanitize(&data);
    if snapshot["spans"]
        .as_array()
        .is_some_and(|spans| !spans.is_empty())
    {
        Ok(snapshot)
    } else {
        Err(Missing::NoSpans)
    }
}

pub(crate) fn sanitize(trace: &Value) -> Value {
    let mut snapshot = json!({"spans": [], "sample_truncated": true});
    let mut bytes = snapshot.to_string().len() + 1;
    let Some(source) = trace["spans"].as_array() else {
        return json!({"spans": [], "sample_truncated": false});
    };
    let mut spans = Vec::new();
    let mut truncated = trace["sample_truncated"] == true
        || trace["next_cursor"]
            .as_str()
            .is_some_and(|cursor| !cursor.is_empty());
    for raw in source {
        if spans.len() == MAX_SPANS {
            truncated = true;
            break;
        }
        let mut span = Map::new();
        for (key, value, limit) in [
            ("operation", &raw["operation"], 120),
            ("service", &raw["service"], 100),
            (
                "route",
                raw.get("route").unwrap_or(&raw["attributes"]["http.route"]),
                200,
            ),
            (
                "error_type",
                raw.get("error_type")
                    .or_else(|| raw["attributes"].get("error.type"))
                    .unwrap_or(&raw["attributes"]["exception.type"]),
                128,
            ),
            (
                "exception_message",
                raw.get("exception_message")
                    .unwrap_or(&raw["attributes"]["exception.message"]),
                MAX_EXCEPTION_BYTES,
            ),
        ] {
            let Some(value) = value.as_str() else {
                continue;
            };
            let without_userinfo = URL_USERINFO.replace_all(value, "${1}[redacted]@");
            let without_email = EMAIL.replace_all(&without_userinfo, "[redacted]");
            let masked = crate::log_redact::redact(&without_email);
            let text = masked
                .split(['?', '#', '\r', '\n', '\0'])
                .next()
                .unwrap_or_default();
            let cut = text.floor_char_boundary(limit);
            truncated |= cut < text.len();
            if cut > 0 {
                span.insert(key.into(), json!(&text[..cut]));
            }
        }
        for key in ["span_id", "parent_span_id"] {
            if let Some(id) = raw[key].as_str()
                && id.len() == 16
                && id.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                span.insert(key.into(), json!(id));
            }
        }
        if let Some(status @ ("ok" | "error" | "unset")) = raw["status"].as_str() {
            span.insert("status".into(), json!(status));
        }
        if raw["duration_ms"].is_number() {
            span.insert("duration_ms".into(), raw["duration_ms"].clone());
        }
        if let Some(timestamp) = raw["timestamp"].as_str()
            && chrono::DateTime::parse_from_rfc3339(timestamp).is_ok()
        {
            span.insert("timestamp".into(), json!(timestamp));
        }
        if span.is_empty() {
            continue;
        }
        let span = Value::Object(span);
        bytes += span.to_string().len() + usize::from(!spans.is_empty());
        if bytes > MAX_BYTES {
            truncated = true;
            break;
        }
        spans.push(span);
    }
    snapshot["spans"] = json!(spans);
    snapshot["sample_truncated"] = json!(truncated);
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_allowed_fields_and_redacts_exceptions() {
        let token = "fixture".repeat(6);
        let message = format!("Connection failed. Bearer {token} {}", "é".repeat(200));
        let trace = json!({"spans":[{
            "operation":"GET /orders/{id}?operation-secret",
            "service":"checkout", "status":"error", "duration_ms":512.5,
            "timestamp":"2026-12-01T13:00:00Z",
            "span_id":"1111111111111111", "parent_span_id":"2222222222222222",
            "attributes":{"http.route":"/orders/{id}?route-secret", "error.type":"Timeout",
                "exception.message":message, "payload":"attribute-secret"},
            "headers":{"Authorization":"header-secret"}, "cookies":"cookie-secret",
            "url":"https://example.test/orders?url-secret", "body":"body-secret",
            "logs":[{"body":"log-secret"}]
        }]});
        let snapshot = sanitize(&trace);
        let mut span = snapshot["spans"][0].as_object().unwrap().clone();
        let exception = span.remove("exception_message").unwrap();
        let message = exception.as_str().unwrap();
        assert!(message.starts_with("Connection failed. Bearer [redacted]"));
        assert!(!message.contains(&token));
        assert!((MAX_EXCEPTION_BYTES - 1..=MAX_EXCEPTION_BYTES).contains(&message.len()));
        assert_eq!(snapshot["sample_truncated"], true);
        assert_eq!(
            Value::Object(span),
            json!({
                "operation":"GET /orders/{id}", "service":"checkout", "route":"/orders/{id}",
                "status":"error", "duration_ms":512.5, "timestamp":"2026-12-01T13:00:00Z",
                "span_id":"1111111111111111", "parent_span_id":"2222222222222222", "error_type":"Timeout"
            })
        );
    }

    #[test]
    fn masks_credentials_in_urls_and_assignments() {
        let trace = json!({"spans":[{
            "operation":"connect postgres://fixture-user:fixture-pass@db.example.test/orders",
            "attributes":{"exception.message": r#"Checkout timed out API-KEY="two fixture words" password='quoted \' value' access_token=sample-token. Retry the payment."#}
        }]});
        let snapshot = sanitize(&trace);
        assert_eq!(
            snapshot["spans"][0],
            json!({
                "operation":"connect postgres://[redacted]@db.example.test/orders",
                "exception_message":"Checkout timed out API-KEY=[redacted] password=[redacted] access_token=[redacted] Retry the payment."
            })
        );
    }

    /// Runs `message` through both fields the snapshot keeps as text and returns the snapshot.
    fn sanitized(message: &str) -> String {
        let snapshot = sanitize(&json!({"spans":[{
            "operation":"op", "route":message,
            "attributes":{"exception.message":message}
        }]}));
        snapshot["spans"][0].to_string()
    }

    macro_rules! hides {
        ($name:ident, $message:expr, $secret:expr) => {
            #[test]
            fn $name() {
                let out = sanitized($message);
                assert!(!out.contains($secret), "{} leaked in {out}", $secret);
            }
        };
    }

    hides!(
        hides_email,
        "Order failed for jane.doe+x@example.com today",
        "jane.doe"
    );
    hides!(
        hides_json_password,
        r#"bad body {"password":"hunter2-fixture","user":"a"}"#,
        "hunter2-fixture"
    );
    hides!(
        hides_token_assignment,
        "refused token=tok-fixture-123 for call",
        "tok-fixture-123"
    );
    hides!(
        hides_password_colon,
        "login failed password: pw-fixture-456 retry",
        "pw-fixture-456"
    );
    hides!(
        hides_bare_jwt,
        "bad session eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJmaXh0dXJlIn0.c2lnbmF0dXJlZml4dHVyZQ ok",
        "eyJhbGciOiJIUzI1NiJ9"
    );
    hides!(
        hides_aws_key,
        "denied AKIAIOSFODNN7EXAMPLE for role",
        "AKIAIOSFODNN7EXAMPLE"
    );
    hides!(
        hides_secret_assignment,
        "config secret=sec-fixture-789 loaded",
        "sec-fixture-789"
    );
    hides!(
        hides_cookie_session,
        "Cookie: session=sess-fixture-abc; theme=dark",
        "sess-fixture-abc"
    );
    hides!(
        hides_api_key_colon,
        "call failed api_key: key-fixture-def now",
        "key-fixture-def"
    );
    hides!(
        hides_stripe_key,
        "charge failed sk_live_fixture1234567890 now",
        "sk_live_fixture1234567890"
    );
    hides!(
        hides_slack_token,
        "post failed xoxb-1234-fixture-5678 now",
        "xoxb-1234-fixture-5678"
    );
    hides!(
        hides_url_password_with_slash,
        "connect postgres://fixture-user:pa/ss-fixture@db.example.test/orders",
        "ss-fixture"
    );

    #[test]
    fn keeps_plain_text_around_redactions() {
        let out = sanitized("Checkout timed out for order 42. Retry later.");
        assert!(out.contains("Checkout timed out for order 42. Retry later."));
    }

    #[test]
    fn marks_partial_snapshots() {
        let source = json!({"spans": vec![json!({"operation":"request"}); 25]});
        let capped = sanitize(&source);
        assert_eq!(capped["spans"].as_array().unwrap().len(), 24);
        assert_eq!(capped["sample_truncated"], true);
        let large = json!({"spans": vec![json!({"operation":"x".repeat(120),
            "service":"s".repeat(100), "route":"r".repeat(200),
            "error_type":"e".repeat(128), "exception_message":"m".repeat(256)}); 24]});
        let bounded = sanitize(&large);
        assert!((1..24).contains(&bounded["spans"].as_array().unwrap().len()));
        assert!(bounded.to_string().len() <= 8_192);
        assert_eq!(bounded["sample_truncated"], true);
        let page = sanitize(&json!({"spans":[{"operation":"request"}], "next_cursor":"page-two"}));
        assert_eq!(page["sample_truncated"], true);
        assert!(!page.to_string().contains("page-two"));
    }
}
