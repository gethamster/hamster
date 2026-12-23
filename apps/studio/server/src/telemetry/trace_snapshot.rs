use super::{Browse, Search, browse, read_incident};
use crate::{AppState, agent_access, error::AppError};
use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

const MAX_SPANS: usize = 24;
const MAX_BYTES: usize = 8_192;
const MAX_EXCEPTION_BYTES: usize = 256;
const HTTP_METHODS: [&str; 9] = [
    "GET", "HEAD", "POST", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH",
];
static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| {
    // The password may hold `/`, `?` or `#`: userinfo runs to the last `@` of the token.
    // `host:port/path@x` is no userinfo: `userinfo_end` leaves it alone.
    Regex::new(r#"(?i)\b([a-z][a-z0-9+.-]*://)([^\s"'<>/?#@:]*)(?::([^\s"'<>]*))?@"#)
        .expect("URL userinfo pattern")
});
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    // `@` may be written `%40`.
    Regex::new(r"(?i)[A-Za-z0-9._%+-]+(?:@|%40)([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})")
        .expect("email pattern")
});
/// A retina asset name such as `logo@2x.png`, which is no email.
static ASSET_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\d+x\.(?:png|jpe?g|gif|webp|avif|svg)$").expect("asset suffix pattern")
});

pub(super) fn redact_userinfo(text: &str) -> String {
    URL_USERINFO
        .replace_all(text, |caps: &regex::Captures| {
            // With a port, the path starts at the first `/`: no password crosses it. Keep the
            // text only for a known non-credential shape: no `@` inside the password, and the
            // `@` either ends a retina asset name or follows exactly the port and a slash.
            // Anything else fails closed.
            let password = caps.get(3).map_or("", |password| password.as_str());
            let port_then_path = !password.contains('@')
                && password.split_once('/').is_some_and(|(port, _)| {
                    !port.is_empty()
                        && port.len() <= 5
                        && port.bytes().all(|byte| byte.is_ascii_digit())
                });
            let after = &text[caps.get(0).map_or(0, |whole| whole.end())..];
            let word = after
                .split(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '?' | '#')
                })
                .next()
                .unwrap_or("");
            let bare_port_slash = password.strip_suffix('/').is_some_and(|port| {
                !port.is_empty()
                    && port.len() <= 5
                    && port.bytes().all(|byte| byte.is_ascii_digit())
            });
            let port_then_path = port_then_path && (bare_port_slash || ASSET_SUFFIX.is_match(word));
            if port_then_path {
                caps[0].to_owned()
            } else {
                format!("{}[redacted]@", &caps[1])
            }
        })
        .into_owned()
}

pub(super) fn redact_email(text: &str) -> String {
    EMAIL
        .replace_all(text, |caps: &regex::Captures| {
            if ASSET_SUFFIX.is_match(&caps[1]) {
                caps[0].to_owned()
            } else {
                "[redacted]".to_owned()
            }
        })
        .into_owned()
}

/// Why no snapshot was linked; logged as a code, never with trace content.
#[derive(Clone, Copy, Debug)]
enum Missing {
    AccessRevoked,
    AccessCheckFailed,
    TimedOut,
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
            Self::AccessCheckFailed => "access_check_error",
            Self::TimedOut => "snapshot_timeout",
            Self::GrantMismatch => "grant_mismatch",
            Self::IncidentUnreadable => "incident_unreadable",
            Self::NoTraceGroup => "no_trace_group",
            Self::TraceUnreadable => "trace_read_error",
            Self::TraceMismatch => "trace_mismatch",
            Self::NoSpans => "no_spans",
        }
    }
}

/// The access refusals that mean the grant is gone; any other error is a failed check.
fn access_missing(error: &AppError) -> Missing {
    match error {
        AppError::Unauthorized
        | AppError::Forbidden
        | AppError::ForbiddenBecause(_)
        | AppError::NotFound => Missing::AccessRevoked,
        _ => Missing::AccessCheckFailed,
    }
}

/// `read_linked` within `limit`; a miss is logged with its reason code.
pub(crate) async fn linked(
    state: &AppState,
    grant: &agent_access::Grant,
    id: Uuid,
    limit: std::time::Duration,
) -> Option<Value> {
    let read = tokio::time::timeout(limit, read_linked(state, grant, id))
        .await
        .unwrap_or(Err(Missing::TimedOut));
    match read {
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
        .map_err(|error| access_missing(&error))?;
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
            let without_userinfo = redact_userinfo(value);
            let without_email = redact_email(&without_userinfo);
            let masked = crate::log_redact::redact(&without_email);
            let text = masked
                .split(['?', '#', '\r', '\n', '\0'])
                .next()
                .unwrap_or_default();
            // The cut separator is one byte; anything after it is dropped text.
            truncated |= masked.len() > text.len() + 1;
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
        let attributes = &raw["attributes"];
        let code = &attributes["http.response.status_code"];
        let code = code.as_u64().or_else(|| {
            let text = code.as_str()?;
            if text.len() != 3 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            text.parse().ok()
        });
        if let Some(code) = code.filter(|code| (100..=599).contains(code)) {
            span.insert("http_status_code".into(), json!(code));
        }
        if let Some(method) = attributes["http.request.method"]
            .as_str()
            .and_then(|value| HTTP_METHODS.into_iter().find(|&method| method == value))
        {
            span.insert("http_method".into(), json!(method));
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
    fn keeps_only_valid_typed_http_fields() {
        let snapshot = sanitize(&json!({"spans":[
            {"operation":"request", "status":"error", "attributes":{
                "http.response.status_code":"502", "http.request.method":"POST",
                "unrelated":"attribute-secret"
            }},
            {"operation":"fetch", "status":"unset", "attributes":{
                "http.response.status_code":204, "http.request.method":"POST"
            }}
        ]}));
        assert_eq!(
            snapshot,
            json!({"spans":[
            {"operation":"request", "status":"error", "http_status_code":502, "http_method":"POST"},
            {"operation":"fetch", "status":"unset", "http_status_code":204, "http_method":"POST"}
        ], "sample_truncated":false})
        );
    }

    #[test]
    fn drops_invalid_and_legacy_http_fields() {
        let mut spans: Vec<_> = [
            json!(99),
            json!(600),
            json!(0),
            json!(-1),
            json!(502.5),
            json!(502.0),
            json!("502abc"),
            json!(" 502"),
            json!("+502"),
            json!("0502"),
            json!("５０２"),
            json!(true),
            Value::Null,
            json!([502]),
        ]
        .into_iter()
        .map(|code| json!({"operation":"request", "attributes":{"http.response.status_code":code}}))
        .collect();
        spans.extend(["BREW", "post", "GET /x?token=fixture", "_OTHER"].map(
            |method| json!({"operation":"request", "attributes":{"http.request.method":method}}),
        ));
        spans.push(json!({"operation":"request", "attributes":{"http.status_code":502, "http.method":"POST"}}));
        let count = spans.len();
        let snapshot = sanitize(&json!({"spans":spans}));
        assert_eq!(
            snapshot,
            json!({"spans":vec![json!({"operation":"request"}); count], "sample_truncated":false})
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
                assert!(out.contains("[redacted]"), "no mask in {out}");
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
        concat!("refused token=tok-", "fixture-123 for call"),
        "tok-fixture-123"
    );
    hides!(
        hides_password_colon,
        concat!("login failed password: pw-", "fixture-456 retry"),
        "pw-fixture-456"
    );
    hides!(
        hides_bare_jwt,
        concat!(
            "bad session eyJhbGciOiJIUzI1NiJ9.",
            "eyJzdWIiOiJmaXh0dXJlIn0.c2lnbmF0dXJlZml4dHVyZQ ok"
        ),
        "eyJhbGciOiJIUzI1NiJ9"
    );
    hides!(
        hides_aws_key,
        concat!("denied AKIA", "IOSFODNN7EXAMPLE for role"),
        concat!("AKIA", "IOSFODNN7EXAMPLE")
    );
    hides!(
        hides_secret_assignment,
        concat!("config secret=sec-", "fixture-789 loaded"),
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
        concat!("charge failed sk_live_", "fixture1234567890 now"),
        concat!("sk_live_", "fixture1234567890")
    );
    hides!(
        hides_slack_token,
        concat!("post failed xoxb-", "1234-fixture-5678 now"),
        concat!("xoxb-", "1234-fixture-5678")
    );
    hides!(
        hides_url_password_with_slash,
        "connect postgres://fixture-user:pa/ss-fixture@db.example.test/orders",
        "ss-fixture"
    );

    // Item 1: a backslash before the key's closing quote.
    hides!(
        hides_escaped_json_password,
        r#"bad body {\"password\":\"esc-fixture-1\",\"user\":\"a\"}"#,
        "esc-fixture-1"
    );
    // Item 2: wider key names.
    hides!(
        hides_secret_key,
        concat!("cfg secret_key=sk2-", "fixture-1 x"),
        "sk2-fixture-1"
    );
    hides!(
        hides_access_key,
        "cfg access_key: ak-fixture-1 x",
        "ak-fixture-1"
    );
    hides!(
        hides_private_key,
        "cfg private_key=pk-fixture-1 x",
        "pk-fixture-1"
    );
    hides!(
        hides_passphrase,
        "cfg passphrase=pp-fixture-1 x",
        "pp-fixture-1"
    );
    hides!(hides_pwd, "cfg pwd=pwd-fixture-1 x", "pwd-fixture-1");
    hides!(
        hides_session_id,
        "cfg session_id=sid-fixture-1 x",
        "sid-fixture-1"
    );
    hides!(hides_sid, "cfg sid=sid-fixture-2 x", "sid-fixture-2");
    hides!(
        hides_session,
        "cfg session=ses-fixture-1 x",
        "ses-fixture-1"
    );
    hides!(hides_auth, "cfg auth=auth-fixture-1 x", "auth-fixture-1");
    hides!(
        hides_credential,
        "cfg credential=cred-fixture-1 x",
        "cred-fixture-1"
    );
    hides!(
        hides_cookies,
        "cookies: ck-fixture-1; theme=dark",
        "ck-fixture-1"
    );
    // Item 3: bare token shapes.
    hides!(
        hides_sk_dash,
        concat!("key sk-", "fixturefixture1 end"),
        concat!("sk-", "fixturefixture1")
    );
    hides!(
        hides_whsec,
        concat!("sig whsec_", "fixturefixture1 end"),
        concat!("whsec_", "fixturefixture1")
    );
    hides!(
        hides_glpat,
        concat!("pat glpat-", "fixturefixture1 end"),
        concat!("glpat-", "fixturefixture1")
    );
    hides!(
        hides_npm,
        concat!("pkg npm_", "fixturefixture1 end"),
        concat!("npm_", "fixturefixture1")
    );
    hides!(
        hides_aiza,
        concat!("g AIza", "fixturefixture1 end"),
        concat!("AIza", "fixturefixture1")
    );
    hides!(
        hides_xapp,
        concat!("app xapp-", "1-fixture-2 end"),
        concat!("xapp-", "1-fixture-2")
    );
    hides!(
        hides_pk_live,
        concat!("pub pk_live_", "fixture1234 end"),
        concat!("pk_live_", "fixture1234")
    );
    hides!(
        hides_pem_block,
        concat!(
            "key -----BEGIN PRIVATE",
            " KEY----- pem-fixture-body -----END PRIVATE KEY----- after"
        ),
        "pem-fixture-body"
    );
    hides!(
        hides_unterminated_pem,
        concat!("key -----BEGIN RSA PRIVATE", " KEY----- pem-fixture-tail"),
        "pem-fixture-tail"
    );
    // Item 4: values end only at real delimiters.
    hides!(
        hides_value_with_semicolon,
        "password=part1;part2-fixture x",
        "part2-fixture"
    );
    hides!(
        hides_value_with_comma,
        "token=a1,b2-fixture x",
        "b2-fixture"
    );
    hides!(
        hides_value_with_paren,
        "(secret=a1)b2-fixture x",
        "b2-fixture"
    );
    hides!(
        hides_value_with_bracket,
        "[password=a1]b2-fixture x",
        "b2-fixture"
    );
    hides!(
        hides_bearer_after_key,
        concat!("token: Bearer ", "word2-fixture x"),
        "word2-fixture"
    );
    // Item 5: percent-encoded email.
    hides!(
        hides_percent_encoded_email,
        "user jane.doe%40example.com failed",
        "jane.doe"
    );

    // Item 6.
    #[test]
    fn keeps_path_of_url_with_port_and_at_sign() {
        let out = sanitized("GET http://localhost:3000/img/logo@2x.png failed");
        assert!(
            out.contains("http://localhost:3000/img/logo@2x.png"),
            "{out}"
        );
    }

    hides!(
        hides_password_of_a_url_that_starts_with_a_port_like_number,
        "connect https://admin:2024/Secret1@db:5432/x",
        "Secret1"
    );
    hides!(
        hides_slash_password_before_a_later_handle_at,
        "postgres://app:123/pwfx40/@db:5432/app",
        "pwfx40"
    );
    hides!(
        hides_redis_slash_password_before_a_later_at,
        "redis://default:6379/k3yfx45/@cache:6379",
        "k3yfx45"
    );
    hides!(
        hides_slash_password_before_a_handle_path,
        "http://svc:8/Pwfx42@10.0.0.5:3000/users/@handle",
        "Pwfx42"
    );
    hides!(
        hides_slash_password_before_an_asset_at,
        "http://svc:8/Pwfx43@10.0.0.5:3000/img/logo@2x.png",
        "Pwfx43"
    );
    hides!(
        hides_digit_slash_password_before_a_later_at,
        "https://admin:2024/Secretfx44@db:5432/x/@me",
        "Secretfx44"
    );
    #[test]
    fn keeps_asset_and_handle_urls_with_a_port() {
        for url in [
            "http://localhost:3000/img/logo@2x.png",
            "http://localhost:3000/@handle",
            "https://cdn.example.com:443/img/a@2x.png",
        ] {
            let out = sanitized(&format!("GET {url} failed"));
            assert!(out.contains(url), "{out}");
        }
    }
    hides!(
        hides_password_with_digits_and_a_slash,
        "postgres://app:123/pw2@localhost/db",
        "pw2"
    );

    #[test]
    fn keeps_a_handle_path_segment_after_a_port() {
        let out = sanitized("GET http://localhost:3000/@fixture-handle failed");
        assert!(out.contains("localhost:3000/@fixture-handle"), "{out}");
    }

    // Item 7.
    #[test]
    fn marks_truncated_when_text_after_query_or_fragment_is_dropped() {
        for text in ["GET /a?b=1", "GET /a#frag", "line one\nline two"] {
            let snapshot = sanitize(&json!({"spans":[{"operation":text}]}));
            assert_eq!(snapshot["sample_truncated"], true, "{text}");
        }
        let whole = sanitize(&json!({"spans":[{"operation":"GET /a"}]}));
        assert_eq!(whole["sample_truncated"], false);
    }

    // Item 8.
    #[test]
    fn missing_reasons_keep_the_error_kind() {
        assert_eq!(Missing::TimedOut.code(), "snapshot_timeout");
        assert_eq!(
            access_missing(&AppError::Forbidden).code(),
            "access_revoked"
        );
        assert_eq!(access_missing(&AppError::NotFound).code(), "access_revoked");
        assert_eq!(
            access_missing(&AppError::Internal(anyhow::anyhow!("db down"))).code(),
            "access_check_error"
        );
    }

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
