//! Adds `capabilities.events` to `initialize` and `server/discover` results. MCP Events puts
//! it beside `tools`, which rmcp's `ServerCapabilities` cannot express. Only those two
//! requests are rewritten; every other request and response passes through unchanged.
use super::BODY_MAX_BYTES;
use axum::{
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::Value;

pub async fn advertise_events(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, BODY_MAX_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let rewrite = is_capability_request(&bytes);
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    if !rewrite {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, BODY_MAX_BYTES).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(add_events(&bytes)))
}

fn is_capability_request(body: &Bytes) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            v["method"]
                .as_str()
                .map(|m| m == "initialize" || m == "server/discover")
        })
        .unwrap_or(false)
}

/// Rewrites a JSON body, or each `data:` line of an SSE body.
fn add_events(body: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(body);
    if text.trim_start().starts_with('{') {
        return patch(&text)
            .unwrap_or_else(|| text.into_owned())
            .into_bytes();
    }
    text.split('\n')
        .map(|line| match line.strip_prefix("data:") {
            Some(data) => patch(data.trim_start())
                .map(|patched| format!("data: {patched}"))
                .unwrap_or_else(|| line.to_owned()),
            None => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes()
}

fn patch(json: &str) -> Option<String> {
    let mut message: Value = serde_json::from_str(json).ok()?;
    let capabilities = message
        .get_mut("result")?
        .get_mut("capabilities")?
        .as_object_mut()?;
    capabilities
        .entry("events")
        .or_insert_with(|| Value::Object(Default::default()));
    serde_json::to_string(&message).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn adds_events_to_json_and_sse_results() {
        let json = br#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}}}}"#;
        let out: Value = serde_json::from_slice(&add_events(json)).unwrap();
        assert_eq!(out["result"]["capabilities"]["events"], json!({}));
        let sse = b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{\"tools\":{}}}}\n\n";
        let out = String::from_utf8(add_events(sse)).unwrap();
        assert!(out.starts_with("event: message\ndata: {"));
        assert!(out.contains("\"events\":{}") && out.ends_with("\n\n"));
    }

    #[test]
    fn leaves_other_messages_alone() {
        let other = br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#;
        assert_eq!(add_events(other), other.to_vec());
        assert!(!is_capability_request(&Bytes::from_static(
            br#"{"method":"tools/call"}"#
        )));
        assert!(is_capability_request(&Bytes::from_static(
            br#"{"method":"server/discover"}"#
        )));
    }
}
