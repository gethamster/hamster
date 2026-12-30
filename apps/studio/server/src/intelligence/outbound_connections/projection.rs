//! Sign-in capabilities are never published through generic shared conversation projections.
use futures::{Stream, StreamExt};
use serde_json::Value;
use std::io;

pub fn redact_event(mut event: Value) -> Value {
    // Here an agent's event enters Studio, live or copied: a model server's own words end here.
    studio_core::failed_event::without_answer(&mut event);
    if matches!(
        event["type"].as_str(),
        Some("authorization.required" | "authorization.completed")
    ) && let Some(data) = event["data"].as_object_mut()
    {
        for key in [
            "authorization",
            "webhookUrl",
            "hookUrl",
            "resume",
            "principal",
        ] {
            data.remove(key);
        }
    }
    // Native child-session events wrap the same event schema. Redact those too,
    // and scrub real credential patterns from every string field before streaming
    // to Studio UI or persisting into conversation transcripts.
    match &mut event {
        Value::String(text) => {
            if let std::borrow::Cow::Owned(redacted) = system_secret_redact::redact_secrets(text) {
                *text = redacted;
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                *value = redact_event(value.take());
            }
        }
        Value::Array(values) => {
            for value in values {
                *value = redact_event(value.take());
            }
        }
        _ => {}
    }
    event
}

/// HTTP chunks are not event boundaries. Buffer one bounded NDJSON frame before redacting.
pub fn redacted_stream<S>(stream: S) -> impl Stream<Item = Result<Vec<u8>, io::Error>> + Send
where
    S: Stream<Item = Result<Vec<u8>, io::Error>> + Send + 'static,
{
    struct State {
        stream: std::pin::Pin<Box<dyn Stream<Item = Result<Vec<u8>, io::Error>> + Send>>,
        buffer: Vec<u8>,
        ended: bool,
    }
    futures::stream::unfold(
        State {
            stream: Box::pin(stream),
            buffer: vec![],
            ended: false,
        },
        |mut state| async move {
            loop {
                if let Some(end) = state.buffer.iter().position(|b| *b == b'\n') {
                    let frame: Vec<_> = state.buffer.drain(..=end).collect();
                    if frame.len() == 1 {
                        return Some((Ok(frame), state));
                    }
                    let value = match serde_json::from_slice::<Value>(&frame) {
                        Ok(v) => v,
                        Err(_) => {
                            return Some((
                                Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    "Malformed agent event",
                                )),
                                State {
                                    ended: true,
                                    buffer: vec![],
                                    ..state
                                },
                            ));
                        }
                    };
                    let mut bytes =
                        serde_json::to_vec(&redact_event(value)).expect("JSON value serializes");
                    bytes.push(b'\n');
                    return Some((Ok(bytes), state));
                }
                if state.ended {
                    if state.buffer.is_empty() {
                        return None;
                    }
                    // A truncated event is never leaked in its unparsed form.
                    state.buffer.clear();
                    return Some((
                        Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Agent event was interrupted",
                        )),
                        state,
                    ));
                }
                match state.stream.next().await {
                    Some(Ok(bytes)) => {
                        if state.buffer.len() + bytes.len() > 2 * 1024 * 1024 {
                            state.ended = true;
                            state.buffer.clear();
                            return Some((
                                Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    "Agent event exceeds its bound",
                                )),
                                state,
                            ));
                        }
                        state.buffer.extend(bytes);
                    }
                    Some(Err(error)) => {
                        state.ended = true;
                        state.buffer.clear();
                        return Some((Err(error), state));
                    }
                    None => state.ended = true,
                }
            }
        },
    )
}
