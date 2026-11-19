//! Rewrites two kinds of result that rmcp's types cannot express. `initialize` and
//! `server/discover` results gain `capabilities.events`, which MCP Events puts beside `tools`,
//! and the MCP Apps extension under `capabilities.extensions`. `tools/call` results always
//! name `resultType: "complete"`, even for a peer on an earlier revision, where rmcp leaves it
//! out: an MCP Apps host relays a view's tool call result verbatim, and a view on revision
//! 2026-07-28 refuses a result without it. Earlier revisions allow extra result fields. An SSE
//! response is rewritten line by line as it streams, so a held call's progress reaches the
//! client at once; a JSON response is rewritten whole. Every other request and response passes
//! through unchanged.
use super::{BODY_MAX_BYTES, mcp_apps::VIEW_MIME};
use axum::{
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use serde_json::{Value, json};

/// The MCP Apps extension's capability key.
const MCP_APPS: &str = "io.modelcontextprotocol/ui";

/// Rewrites a message's `result` and returns whether it changed it; an unchanged message
/// passes through as sent.
type Rewrite = fn(&mut Value) -> bool;

pub async fn rewrite_results(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, BODY_MAX_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    if let Some(trace) = request_trace(&parts) {
        trace.request(&bytes);
    }
    let rewrite = rewrite_for(&bytes);
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    let Some((rewrite, limit)) = rewrite else {
        return response;
    };
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let streamed = parts
        .headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"text/event-stream"));
    if streamed {
        return Response::from_parts(parts, rewrite_stream(body, rewrite));
    }
    let Ok(bytes) = to_bytes(body, limit).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    Response::from_parts(parts, Body::from(rewrite_body(&bytes, rewrite)))
}

fn request_trace(parts: &axum::http::request::Parts) -> Option<&super::telemetry::Trace> {
    parts.extensions.get()
}

/// How a request's result is rewritten, and the largest JSON response buffered for it: `None`
/// for every request but the three above. A tool result is never refused for its size.
fn rewrite_for(body: &Bytes) -> Option<(Rewrite, usize)> {
    let request: Value = serde_json::from_slice(body).ok()?;
    match request["method"].as_str()? {
        "initialize" | "server/discover" => Some((advertise, BODY_MAX_BYTES)),
        "tools/call" => Some((name_result_type, usize::MAX)),
        _ => None,
    }
}

fn advertise(result: &mut Value) -> bool {
    let Some(capabilities) = result
        .get_mut("capabilities")
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    capabilities.entry("events").or_insert_with(|| json!({}));
    if let Some(extensions) = capabilities
        .entry("extensions")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    {
        extensions
            .entry(MCP_APPS)
            .or_insert_with(|| json!({"mimeTypes": [VIEW_MIME]}));
    }
    true
}

fn name_result_type(result: &mut Value) -> bool {
    let Some(result) = result.as_object_mut() else {
        return false;
    };
    if result.contains_key("resultType") {
        return false;
    }
    result.insert("resultType".into(), Value::String("complete".into()));
    true
}

/// Rewrites a JSON body, or each `data:` line of an SSE body.
fn rewrite_body(body: &[u8], rewrite: Rewrite) -> Vec<u8> {
    let text = String::from_utf8_lossy(body);
    if text.trim_start().starts_with('{') {
        return patch(&text, rewrite)
            .unwrap_or_else(|| text.into_owned())
            .into_bytes();
    }
    rewrite_lines(body, rewrite)
}

/// Rewrites an SSE body as it streams: each chunk's complete lines go out as soon as they
/// arrive, and a partial line waits for the rest of it.
fn rewrite_stream(body: Body, rewrite: Rewrite) -> Body {
    let lines = futures::stream::unfold(
        (body.into_data_stream(), Vec::<u8>::new(), false),
        move |(mut stream, mut pending, done)| async move {
            if done {
                return None;
            }
            match stream.next().await {
                Some(Ok(chunk)) => {
                    pending.extend_from_slice(&chunk);
                    let end = pending
                        .iter()
                        .rposition(|&byte| byte == b'\n')
                        .map_or(0, |at| at + 1);
                    let rest = pending.split_off(end);
                    Some((Ok(rewrite_lines(&pending, rewrite)), (stream, rest, false)))
                }
                Some(Err(error)) => Some((Err(error), (stream, pending, true))),
                None if pending.is_empty() => None,
                None => Some((
                    Ok(rewrite_lines(&pending, rewrite)),
                    (stream, Vec::new(), true),
                )),
            }
        },
    );
    Body::from_stream(lines)
}

/// Rewrites each `data:` line; every other line passes through as sent.
fn rewrite_lines(body: &[u8], rewrite: Rewrite) -> Vec<u8> {
    String::from_utf8_lossy(body)
        .split('\n')
        .map(|line| match line.strip_prefix("data:") {
            Some(data) => patch(data.trim_start(), rewrite)
                .map(|patched| format!("data: {patched}"))
                .unwrap_or_else(|| line.to_owned()),
            None => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes()
}

/// The message with its `result` rewritten; `None` when it has none (an error or a
/// notification) or the rewrite changed nothing, so it passes through as sent.
fn patch(json: &str, rewrite: Rewrite) -> Option<String> {
    let mut message: Value = serde_json::from_str(json).ok()?;
    if !rewrite(message.get_mut("result")?) {
        return None;
    }
    serde_json::to_string(&message).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_events_and_mcp_apps_to_json_and_sse_results() {
        let json = br#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}}}}"#;
        let out: Value = serde_json::from_slice(&rewrite_body(json, advertise)).unwrap();
        assert_eq!(out["result"]["capabilities"]["events"], json!({}));
        assert_eq!(
            out["result"]["capabilities"]["extensions"][MCP_APPS],
            json!({"mimeTypes": ["text/html;profile=mcp-app"]})
        );
        let sse = b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{\"tools\":{}}}}\n\n";
        let out = String::from_utf8(rewrite_body(sse, advertise)).unwrap();
        assert!(out.starts_with("event: message\ndata: {"));
        assert!(out.contains("\"events\":{}") && out.ends_with("\n\n"));
        assert!(out.contains(r#""extensions":{"io.modelcontextprotocol/ui":{"mimeTypes":["text/html;profile=mcp-app"]}}"#));
    }

    #[test]
    fn tool_call_results_name_their_result_type() {
        let legacy = br#"{"jsonrpc":"2.0","id":3,"result":{"content":[],"isError":false}}"#;
        let out: Value = serde_json::from_slice(&rewrite_body(legacy, name_result_type)).unwrap();
        assert_eq!(out["result"]["resultType"], "complete");
        // A result that names one keeps it, and an error response passes through as sent.
        let named = br#"{"jsonrpc":"2.0","id":3,"result":{"resultType":"complete","content":[]}}"#;
        let out: Value = serde_json::from_slice(&rewrite_body(named, name_result_type)).unwrap();
        assert_eq!(out["result"]["resultType"], "complete");
        let error = br#"{"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"x"}}"#;
        assert_eq!(rewrite_body(error, name_result_type), error.to_vec());
    }

    #[test]
    fn leaves_other_messages_alone() {
        let request = |body: &'static [u8]| rewrite_for(&Bytes::from_static(body)).is_some();
        assert!(!request(br#"{"method":"tools/list"}"#));
        assert!(!request(br#"{"method":"notifications/initialized"}"#));
        assert!(request(br#"{"method":"server/discover"}"#));
        assert!(request(br#"{"method":"tools/call"}"#));
        let other = br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#;
        assert_eq!(rewrite_body(other, advertise), other.to_vec());
    }

    /// A held call's progress goes out unchanged while the call still runs, and its result,
    /// even split across chunks, gains its result type.
    #[tokio::test]
    async fn streamed_progress_passes_through_at_once() {
        let (frames, received) =
            futures::channel::mpsc::unbounded::<Result<Bytes, std::io::Error>>();
        let mut out =
            rewrite_stream(Body::from_stream(received), name_result_type).into_data_stream();
        let progress = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progressToken\":1,\"progress\":1.0}}\n\n";
        frames
            .unbounded_send(Ok(Bytes::from_static(progress.as_bytes())))
            .unwrap();
        assert_eq!(out.next().await.unwrap().unwrap(), progress.as_bytes());
        frames
            .unbounded_send(Ok(Bytes::from_static(
                b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[]",
            )))
            .unwrap();
        frames
            .unbounded_send(Ok(Bytes::from_static(b"}}\n\n")))
            .unwrap();
        drop(frames);
        let mut rest = Vec::new();
        while let Some(chunk) = out.next().await {
            rest.extend_from_slice(&chunk.unwrap());
        }
        let rest = String::from_utf8(rest).unwrap();
        assert!(
            rest.starts_with("event: message\ndata: {") && rest.ends_with("\n\n"),
            "{rest}"
        );
        let data = rest
            .lines()
            .nth(1)
            .and_then(|line| line.strip_prefix("data: "))
            .unwrap();
        let message: Value = serde_json::from_str(data).unwrap();
        assert_eq!(message["result"]["resultType"], "complete");
    }

    /// A tool result larger than any request passes through whole.
    #[tokio::test]
    async fn a_large_tool_result_passes_through() {
        use tower::ServiceExt;
        let text = "x".repeat(BODY_MAX_BYTES + 1);
        let sent =
            json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":text}]}});
        let app = axum::Router::new()
            .route(
                "/mcp",
                axum::routing::post(move || {
                    let sent = sent.clone();
                    async move { axum::Json(sent) }
                }),
            )
            .layer(axum::middleware::from_fn(rewrite_results));
        let request = axum::http::Request::post("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call"}"#,
            ))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let message: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(message["result"]["resultType"], "complete");
        assert_eq!(message["result"]["content"][0]["text"], text);
    }
}
