//! What a client and Studio get from streams of the shapes the providers send, below and
//! above a call's limits.
use super::*;
use crate::tests::Fixture;
use serde_json::json;

const OPENROUTER: Route = Route::OpenRouter;
/// What Studio reserves for a hosted conversation call with a 1 MiB window.
const RESERVED: u64 = 349_525;
const TOKENS: u64 = 4_096;
/// The same for a 16 MiB window and the most output tokens a call can have.
const LARGE_RESERVED: u64 = 5_592_405;
const LARGE_TOKENS: u64 = 64_000;

struct Relayed {
    body: Result<String, String>,
    receipt: Value,
}

/// Relays `stream`, cut into chunks of `size` bytes, as the broker does for a claimed call.
async fn relayed(route: Route, limits: (u64, u64), stream: &str, size: usize) -> Relayed {
    let f = Fixture::new().await;
    f.completion().await;
    let mut lease = f.lease();
    lease["provider"] = json!(route.as_str());
    lease["max_output_bytes"] = limits.0.into();
    lease["max_output_tokens"] = limits.1.into();
    let tenant = f.broker.state.read().unwrap().table.tenants[0].clone();
    let chunks: Vec<io::Result<Bytes>> = stream
        .as_bytes()
        .chunks(size)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect();
    let response =
        axum::http::Response::new(reqwest::Body::wrap_stream(futures::stream::iter(chunks)));
    let capacity = crate::proxy::throttle(&tenant).unwrap();
    let body = relay(
        response.into(),
        tenant,
        serde_json::from_value(lease).unwrap(),
        route,
        CancellationToken::new(),
        tokio::spawn(std::future::pending()),
        capacity,
        crate::telemetry::Telemetry::default().request(),
        None,
    );
    let mut text = Vec::new();
    let mut failed = None;
    futures::pin_mut!(body);
    while let Some(chunk) = body.next().await {
        match chunk {
            Ok(chunk) => text.extend_from_slice(&chunk),
            Err(error) => failed = Some(error.to_string()),
        }
    }
    Relayed {
        body: match failed {
            None => Ok(String::from_utf8(text).unwrap()),
            Some(error) => Err(error),
        },
        receipt: f.receipt().await,
    }
}

/// One OpenRouter event as it arrives, with `delta` as its content.
fn openrouter(delta: Value) -> String {
    let event = json!({"id":"gen-1766480000-AbCdEfGhIjKlMnOpQrSt","provider":"Particle AI",
        "model":"particle-ai/particle-1","object":"chat.completion.chunk","created":1_766_480_000,
        "choices":[{"index":0,"delta":delta,"finish_reason":null,"native_finish_reason":null,
            "logprobs":null}]});
    format!("data: {event}\n\n")
}

fn reasoning(text: &str) -> String {
    openrouter(json!({"role":"assistant","content":"","reasoning":text,
        "reasoning_details":[{"type":"reasoning.text","text":text,"format":"unknown","index":0}]}))
}

fn answer(text: &str) -> String {
    openrouter(json!({"role":"assistant","content":text}))
}

/// The provider's own end of a stream.
fn finish(reason: &str, tokens: u64) -> String {
    let end = json!({"choices":[{"index":0,"delta":{"content":""},"finish_reason":reason}]});
    let usage = json!({"choices":[],"usage":{"prompt_tokens":900,"completion_tokens":tokens,
        "completion_tokens_details":{"reasoning_tokens":tokens / 2}}});
    format!("data: {end}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

/// The events of `body`, without `[DONE]`.
fn events(body: &str) -> Vec<Value> {
    body.split("\n\n")
        .filter_map(|event| {
            event
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .filter(|data| *data != "[DONE]")
        })
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

/// Hosted replies measured 99 stream bytes per token at the 90th percentile, about four
/// tokens in an event of 400 bytes. At that size a reply of all its tokens is a larger
/// stream than its reservation, and it arrives whole, whether the provider or its token
/// limit ends it.
#[tokio::test]
async fn a_reply_of_all_its_tokens_is_relayed_whole() {
    for (reserved, tokens, reason) in [
        (RESERVED, TOKENS, "stop"),
        (RESERVED, TOKENS, "length"),
        (LARGE_RESERVED, LARGE_TOKENS, "stop"),
        (LARGE_RESERVED, LARGE_TOKENS, "length"),
    ] {
        let case = format!("{tokens} {reason}");
        let events = tokens / 4;
        let half = events as usize / 2;
        let stream = String::from(": OPENROUTER PROCESSING\n\n")
            + &reasoning(" one two three four").repeat(half)
            + &answer(" one two three four").repeat(half)
            + &finish(reason, tokens);
        assert!(stream.len() as u64 > reserved, "{case}: {}", stream.len());

        let relayed = relayed(OPENROUTER, (reserved, tokens), &stream, 1_400).await;
        assert!(relayed.body.as_ref() == Ok(&stream), "{case}");
        assert_eq!(relayed.receipt["outcome"], "completed", "{case}");
        assert_eq!(relayed.receipt["output_tokens"], tokens, "{case}");
        assert_eq!(relayed.receipt["output_bytes"], events * 19, "{case}");
    }
}

/// The largest shape: one token in each event, sent twice, in a script the provider writes
/// as `\u` escapes, with every field a router adds.
#[tokio::test]
async fn the_largest_event_shape_stays_below_the_stream_ceiling() {
    let escaped = r"\u0e2a\u0e27\u0e31\u0e2a";
    let event = reasoning("@@").replace("@@", escaped).replace(
        "\"object\"",
        "\"system_fingerprint\":\"fp_0123456789abcdef0123456789abcdef\",\"service_tier\":\"default\",\"usage\":null,\"object\"",
    );
    assert!(event.len() > 500, "{}", event.len());
    let largest = event.len() as u64 * LARGE_TOKENS;
    assert!(largest < written::stream_ceiling(LARGE_TOKENS), "{largest}");
    let stream = event.repeat(TOKENS as usize) + &finish("stop", TOKENS);
    let relayed = relayed(OPENROUTER, (RESERVED, TOKENS), &stream, 16_384).await;
    assert!(relayed.body.as_ref() == Ok(&stream));
    assert_eq!(relayed.receipt["outcome"], "completed");
    assert_eq!(relayed.receipt["output_bytes"], TOKENS * 12);
}

/// Text above the reservation stops there, and the client reads what arrived as a reply at
/// its length limit. The count and the cut do not depend on where the network splits events.
#[tokio::test]
async fn a_runaway_reply_stops_as_a_length_finish_however_its_events_are_split() {
    let stream = answer("0123456789").repeat(50);
    let kept = answer("0123456789").repeat(11);
    for size in [1, 7, 333, stream.len()] {
        let relayed = relayed(OPENROUTER, (100, 64), &stream, size).await;
        let body = relayed.body.unwrap();
        let ending = body.strip_prefix(&kept).expect("the text before the limit");
        assert_eq!(
            events(ending),
            [json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]})],
            "{size}"
        );
        assert!(ending.ends_with("data: [DONE]\n\n"), "{size}");
        assert_eq!(relayed.receipt["outcome"], "failed", "{size}");
        assert_eq!(relayed.receipt["output_bytes"], 110, "{size}");
        assert!(relayed.receipt["output_tokens"].is_null(), "{size}");
    }
}

/// Events without content cost the reply nothing, so only the ceiling on the raw stream
/// stops a provider that never sends anything else.
#[tokio::test]
async fn an_endless_stream_without_content_stops_at_the_ceiling() {
    let ceiling = written::stream_ceiling(1) as usize;
    let stream = openrouter(json!({"content":""})).repeat(ceiling / 100);
    let relayed = relayed(OPENROUTER, (RESERVED, 1), &stream, 65_536).await;
    let body = relayed.body.unwrap();
    assert!(body.len() > ceiling && body.len() < ceiling + 1_024);
    assert!(body.ends_with("data: [DONE]\n\n"));
    assert_eq!(relayed.receipt["outcome"], "failed");
    // The provider sent something, so this counts as a call.
    assert_eq!(relayed.receipt["output_bytes"], 1);
}

/// The cut falls between two events, so a character of several bytes is never split, also when
/// the network splits it.
#[tokio::test]
async fn a_cut_never_splits_a_character() {
    let piece = "日本語のテキスト🌱é";
    let stream = answer(piece).repeat(20);
    for size in [1, 7, 4_096] {
        let relayed = relayed(OPENROUTER, (100, 64), &stream, size).await;
        let shown: String = events(&relayed.body.unwrap())
            .iter()
            .filter_map(|event| event["choices"][0]["delta"]["content"].as_str())
            .collect();
        let pieces = 100 / piece.len() + 1;
        assert_eq!(shown, piece.repeat(pieces), "{size}");
    }
}

/// An endpoint that opens tool calls without end is stopped before their names fill memory.
#[tokio::test]
async fn too_many_open_tool_calls_stop_the_stream() {
    let stream: String = (0..2_000)
        .map(|index| openrouter(json!({"tool_calls":[{"index":index,"function":{}}]})))
        .collect();
    let relayed = relayed(OPENROUTER, (RESERVED, TOKENS), &stream, 65_536).await;
    let last = written::MAX_OPEN;
    let body = relayed.body.unwrap();
    assert!(body.contains(&format!("\"index\":{last}")));
    assert!(!body.contains(&format!("\"index\":{}", last + 1)));
    assert_eq!(relayed.receipt["outcome"], "failed");
}

/// Each provider's stream ends in its own form, with a started tool call closed unreadable.
#[tokio::test]
async fn every_route_ends_at_the_limit_in_its_own_form() {
    let long = "x".repeat(200);
    let sse = |events: &[Value]| -> String {
        events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect()
    };
    for (route, stream, last, cut_call) in [
        (
            OPENROUTER,
            openrouter(
                json!({"tool_calls":[{"index":0,"id":"call-1","type":"function",
                "function":{"name":"write","arguments":""}}]}),
            ) + &answer(&long),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}),
            true,
        ),
        (
            Route::Anthropic,
            sse(&[
                json!({"type":"content_block_start","index":0,
                    "content_block":{"type":"tool_use","id":"t","name":"write","input":{}}}),
                json!({"type":"content_block_delta","index":0,
                    "delta":{"type":"input_json_delta","partial_json":long}}),
            ]),
            json!({"type":"message_stop"}),
            true,
        ),
        (
            Route::OpenAiResponses,
            sse(&[
                json!({"type":"response.output_item.added","item":{"id":"fc",
                    "type":"function_call","call_id":"call-1","name":"write","arguments":""}}),
                json!({"type":"response.function_call_arguments.delta","item_id":"fc","delta":long}),
            ]),
            json!({"type":"response.incomplete","response":{"status":"incomplete",
                "incomplete_details":{"reason":"max_output_tokens"}}}),
            true,
        ),
        (
            Route::Google,
            sse(&[json!({"candidates":[{"content":{"role":"model","parts":[{"text":long}]}}]})]),
            json!({"candidates":[{"index":0,"content":{"role":"model","parts":[]},
                "finishReason":"MAX_TOKENS"}]}),
            false,
        ),
    ] {
        let relayed = relayed(route, (100, 64), &stream, 50).await;
        let body = relayed
            .body
            .unwrap_or_else(|error| panic!("{route:?}: {error}"));
        assert!(body.starts_with(&stream), "{route:?}");
        assert_eq!(events(&body).last(), Some(&last), "{route:?}");
        assert_eq!(body.contains("the call did not run"), cut_call, "{route:?}");
        assert_eq!(relayed.receipt["outcome"], "failed", "{route:?}");
    }
}

/// Google's last event can hold text and the finish reason. The reply is complete, so it is
/// never cut there, and its receipt stays inside what Studio reserved.
#[tokio::test]
async fn a_last_event_that_crosses_the_limit_completes_the_reply() {
    let stream = format!(
        "data: {}\n\n",
        json!({"candidates":[{"content":{"role":"model","parts":[{"text":"x".repeat(200)}]},
            "finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":50}})
    );
    let relayed = relayed(Route::Google, (100, 64), &stream, 50).await;
    assert_eq!(relayed.body.as_deref(), Ok(stream.as_str()));
    assert_eq!(relayed.receipt["outcome"], "completed");
    assert_eq!(relayed.receipt["output_bytes"], 100);
}

/// A stream that breaks off is still interrupted: its outcome is unknown. All of its chunks
/// are there before the client reads one, so the interruption finds a full queue.
#[tokio::test]
async fn a_stream_without_an_end_is_still_interrupted() {
    let relayed = relayed(OPENROUTER, (RESERVED, TOKENS), &answer("Hello"), 50).await;
    assert!(relayed.body.is_err());
    assert_eq!(relayed.receipt["outcome"], "unknown");
    assert_eq!(relayed.receipt["output_bytes"], 5);
}
