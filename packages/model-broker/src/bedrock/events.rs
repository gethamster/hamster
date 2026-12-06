//! Bounded AWS event frames become the existing Anthropic SSE wire format.
use anyhow::{Context, ensure};
use aws_smithy_types::event_stream::Message;
use base64::Engine;
use bytes::{Bytes, BytesMut};
use futures::{Stream, StreamExt};
use std::io;

pub(super) const CONTENT_TYPE: &str = "application/vnd.amazon.eventstream";
// The SSE reader already limits one decoded event to 256 KiB. Allow the base64
// envelope and AWS headers, but never allocate from an unchecked frame length.
const MAX_FRAME: usize = 512 * 1024;
const MAX_EVENT: usize = 256 * 1024;

pub(super) fn decode<S, E>(upstream: S) -> impl Stream<Item = Result<Bytes, io::Error>> + Send
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Send,
{
    async_stream::try_stream! {
        futures::pin_mut!(upstream);
        let mut frame = BytesMut::new();
        let mut expected = 4;
        let mut ended = false;
        while let Some(chunk) = upstream.next().await {
            let chunk = chunk.map_err(|_| invalid())?;
            let mut remaining = chunk.as_ref();
            while !remaining.is_empty() {
                ensure_open(ended)?;
                let take = (expected - frame.len()).min(remaining.len());
                frame.extend_from_slice(&remaining[..take]);
                remaining = &remaining[take..];
                if frame.len() != expected { continue; }
                if expected == 4 {
                    expected = u32::from_be_bytes(frame[..4].try_into().map_err(|_| invalid())?) as usize;
                    if !(16..=MAX_FRAME).contains(&expected) { Err(invalid())?; }
                    continue;
                }
                // The AWS codec validates both CRCs, all header types and frame lengths.
                let message = aws_smithy_eventstream::frame::read_message_from(frame.split().freeze())
                    .map_err(|_| invalid())?;
                let (event, terminal) = sse(message).map_err(|_| invalid())?;
                ended = terminal;
                expected = 4;
                yield event;
            }
        }
        if !frame.is_empty() { Err(invalid())?; }
        // The existing relay treats EOF without message_stop as outcome unknown.
    }
}

fn ensure_open(ended: bool) -> io::Result<()> {
    if ended { Err(invalid()) } else { Ok(()) }
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Bedrock event stream")
}
fn header<'a>(message: &'a Message, name: &str) -> anyhow::Result<&'a str> {
    let mut found = message
        .headers()
        .iter()
        .filter(|header| header.name().as_str() == name);
    let value = found
        .next()
        .context("missing event header")?
        .value()
        .as_string()
        .map_err(|_| anyhow::anyhow!("event header must be a string"))?;
    ensure!(found.next().is_none(), "duplicate event header");
    Ok(value.as_str())
}
fn sse(message: Message) -> anyhow::Result<(Bytes, bool)> {
    match header(&message, ":message-type")? {
        "exception" | "error" => return Ok((Bytes::from_static(
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"The model provider could not complete the stream.\"}}\n\n"
        ), true)),
        "event" => {},
        _ => anyhow::bail!("invalid message type"),
    }
    ensure!(
        header(&message, ":event-type")? == "chunk",
        "unexpected event type"
    );
    let envelope: serde_json::Value = serde_json::from_slice(message.payload())?;
    let encoded = envelope["bytes"].as_str().context("missing event bytes")?;
    let data = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    ensure!(data.len() <= MAX_EVENT, "oversized event");
    let event: serde_json::Value = serde_json::from_slice(&data)?;
    let kind = event["type"]
        .as_str()
        .context("missing Anthropic event type")?;
    ensure!(
        !kind.is_empty()
            && kind.len() <= 64
            && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid event type"
    );
    let terminal = matches!(kind, "message_stop" | "error");
    // Compact JSON cannot inject extra SSE fields or records through literal newlines.
    let bytes = format!(
        "event: {kind}\ndata: {}\n\n",
        serde_json::to_string(&event)?
    );
    ensure!(bytes.len() <= MAX_EVENT, "oversized SSE event");
    Ok((bytes.into(), terminal))
}

#[cfg(test)]
pub(crate) fn fixture(events: &[serde_json::Value]) -> Vec<u8> {
    events.iter().flat_map(|event| {
        let payload = serde_json::json!({"bytes":base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(event).unwrap())});
        frame("event", "chunk", &payload)
    }).collect()
}
#[cfg(test)]
pub(crate) fn fixture_exception() -> Vec<u8> {
    frame(
        "exception",
        "modelStreamErrorException",
        &serde_json::json!({"message":"private provider detail"}),
    )
}
#[cfg(test)]
fn frame(kind: &str, name: &str, payload: &serde_json::Value) -> Vec<u8> {
    use aws_smithy_types::event_stream::{Header, HeaderValue};
    let message = Message::new_from_parts(
        vec![
            Header::new(":message-type", HeaderValue::String(kind.to_owned().into())),
            Header::new(":event-type", HeaderValue::String(name.to_owned().into())),
        ],
        serde_json::to_vec(payload).unwrap(),
    );
    let mut encoded = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut encoded).unwrap();
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn collect(bytes: Vec<u8>, fragment: usize) -> Result<Vec<u8>, io::Error> {
        let chunks: Vec<_> = bytes
            .chunks(fragment)
            .map(|c| Ok::<_, io::Error>(Bytes::copy_from_slice(c)))
            .collect();
        let stream = decode(futures::stream::iter(chunks));
        futures::pin_mut!(stream);
        let mut output = Vec::new();
        while let Some(chunk) = stream.next().await {
            output.extend_from_slice(&chunk?);
        }
        Ok(output)
    }
    #[tokio::test]
    async fn fragmented_native_frames_preserve_tools_usage_and_terminal_event() {
        let events = [
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tool1","name":"lookup","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"line\":\"a\\nb\"}"}}),
            json!({"type":"message_delta","usage":{"output_tokens":9}}),
            json!({"type":"message_stop"}),
        ];
        for size in [1, 3, 11, 257, 65536] {
            let output = collect(fixture(&events), size).await.unwrap();
            let text = String::from_utf8(output).unwrap();
            assert_eq!(text.matches("\n\n").count(), events.len());
            assert!(text.contains("event: message_stop"));
            assert!(text.contains("input_json_delta"));
            assert!(text.contains("\"input_tokens\":7"));
            assert!(text.contains("\"output_tokens\":9"));
        }
    }
    #[tokio::test]
    async fn native_exceptions_are_terminal_sanitized_provider_errors() {
        let output = collect(
            frame(
                "exception",
                "modelStreamErrorException",
                &json!({"message":"private provider detail"}),
            ),
            1,
        )
        .await
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.starts_with("event: error\n"));
        assert!(!text.contains("private"));
    }
    #[tokio::test]
    async fn damaged_truncated_oversized_and_unknown_frames_fail_closed() {
        let valid = fixture(&[json!({"type":"message_stop"})]);
        let mut corrupt = valid.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        let mut extra = valid.clone();
        extra.extend_from_slice(&valid);
        for bytes in [
            corrupt,
            valid[..valid.len() - 1].to_vec(),
            (MAX_FRAME as u32 + 1).to_be_bytes().to_vec(),
            frame("event", "unknown", &json!({})),
            frame("event", "chunk", &json!({"bytes":"not base64"})),
            extra,
        ] {
            assert!(collect(bytes, 3).await.is_err());
        }
    }
}
