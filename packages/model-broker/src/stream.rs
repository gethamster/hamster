use crate::{
    config::Tenant,
    contract::{Completion, Lease, Outcome, Route},
    proxy,
    written::{self, Written},
};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::Value;
use std::{io, sync::Arc, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

pub(crate) fn watch(
    tenant: Arc<Tenant>,
    lease: Lease,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let deadline = tokio::time::sleep(Duration::from_millis(
            lease.deadline_unix_ms.saturating_sub(proxy::now_ms()),
        ));
        tokio::pin!(deadline);
        loop {
            tokio::select! { biased; _=cancel.cancelled()=>break, _=&mut deadline=>{cancel.cancel();break;}, _=tokio::time::sleep(Duration::from_secs(20))=>{} }
            let live = tokio::select! { biased; _=cancel.cancelled()=>break,_=&mut deadline=>false,live=proxy::authorized(&tenant,&lease)=>live, };
            if !live {
                cancel.cancel();
                break;
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn relay(
    response: reqwest::Response,
    tenant: Arc<Tenant>,
    lease: Lease,
    route: Route,
    cancel: CancellationToken,
    watchdog: JoinHandle<()>,
    capacity: crate::config::Place,
    mut timing: crate::telemetry::RequestTrace,
    hold: Option<crate::billing::Hold>,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static {
    let (send, mut receive) = mpsc::channel(3);
    // One place is kept for the error that interrupts a body. Without it a client slower
    // than the provider had a full queue, the error was dropped, and the body ended cleanly.
    let interrupt = send.clone().try_reserve_owned();
    let stream_ceiling = written::stream_ceiling(lease.max_output_tokens);
    tokio::spawn(async move {
        let _capacity = capacity;
        let _cancel = cancel.clone().drop_guard();
        let mut upstream = response.bytes_stream();
        let mut stream_bytes = 0_u64;
        let mut usage = Usage::default();
        // Set once the client has the end of the body: the provider's own failure event, or
        // the length finish the broker writes when it stops a stream at a limit.
        let mut ended = false;
        let mut failure_code = "incomplete_stream";
        let started = std::time::Instant::now();
        // Which side ended the stream, for the log line below. The stored outcome
        // `cancelled` covers both a client that went away and the broker's own watchdog.
        const CLIENT: &str = "the client closed the response";
        const WATCHDOG: &str = "the broker stopped it: deadline or authorization";
        let mut ended_by = "the provider";
        let outcome = loop {
            let chunk = tokio::select! { biased; _=send.closed()=>{ended_by=CLIENT;break Outcome::Cancelled}, _=cancel.cancelled()=>{ended_by=WATCHDOG;break Outcome::Cancelled},chunk=upstream.next()=>chunk, };
            let Some(chunk) = chunk else {
                break if usage.receipt().is_some() {
                    Outcome::Completed
                } else {
                    ended_by = "the provider ended the body with no usage receipt";
                    Outcome::Unknown
                };
            };
            let Ok(chunk) = chunk else {
                ended_by = "the connection to the provider failed";
                break Outcome::Unknown;
            };
            let read = usage.push_within(&chunk, route, |usage, read| {
                if usage.written.bytes() > lease.max_output_bytes {
                    Some("the broker stopped it: output byte reservation exceeded")
                } else if stream_bytes.saturating_add(read as u64) > stream_ceiling {
                    Some("the broker stopped it: too many stream bytes for the call's tokens")
                } else if usage.written.open() > written::MAX_OPEN {
                    Some("the broker stopped it: too many open tool calls")
                } else {
                    None
                }
            });
            stream_bytes = stream_bytes.saturating_add(chunk.len() as u64);
            let Ok(limit) = read else {
                failure_code = "stream_decode";
                ended_by = "the broker stopped it: it could not read a provider event";
                break Outcome::Failed;
            };
            timing.chunk(usage.first_content);
            let downstream_started = std::time::Instant::now();
            // At a limit the client gets the stream up to the event that crossed it, then
            // the end the provider itself gives a reply at its length limit. It keeps the
            // text it has and sends nothing again.
            let chunk = match &limit {
                Some(limit) => {
                    let mut last = chunk[..limit.read].to_vec();
                    last.extend_from_slice(usage.written.ending(route).as_bytes());
                    Bytes::from(last)
                }
                None => chunk,
            };
            let stopped = tokio::select! {biased;_=cancel.cancelled()=>Some(WATCHDOG),result=send.send(Ok(chunk))=>result.is_err().then_some(CLIENT),};
            if let Some(side) = stopped {
                ended_by = side;
                break Outcome::Cancelled;
            }
            timing.downstream(downstream_started.elapsed());
            if let Some(limit) = limit {
                ended = true;
                failure_code = "output_budget_exceeded";
                ended_by = limit.why;
                break Outcome::Failed;
            }
            if usage.failed {
                ended = true;
                failure_code = "provider_error";
                ended_by = "the provider reported an error";
                break Outcome::Failed;
            }
        };
        // What the call is charged. A stream that sent bytes but no content still counts as a
        // call that ran, and only `0` says the provider sent nothing. The event that finishes
        // a reply may cross its reservation; Studio takes no completed receipt above it.
        let output_bytes = match (stream_bytes, outcome) {
            (0, _) => 0,
            (_, Outcome::Completed) => usage.written.bytes().clamp(1, lease.max_output_bytes),
            _ => usage.written.bytes().max(1),
        };
        if !matches!(outcome, Outcome::Completed) {
            // The client only sees a body that broke off, and Studio stores the outcome
            // without the side that caused it.
            tracing::warn!(
                call_id = %lease.call_id,
                provider = %lease.provider,
                ended_by,
                output_bytes,
                max_output_bytes = lease.max_output_bytes,
                stream_bytes,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "hosted model stream ended early"
            );
        }
        cancel.cancel();
        watchdog.abort();
        // Close upstream before settlement: an accounting outage cannot extend execution.
        drop(upstream);
        // A body the provider ended with its own failure event finishes as the provider
        // finished it, so the client reads that failure and classifies it as the provider
        // reported it, and one the broker stopped at a limit finishes as a length finish.
        // Any other unfinished body is interrupted, which the client cannot
        // tell from a dropped connection: its outcome is unknown and it is never replayed.
        if !matches!(outcome, Outcome::Completed)
            && !ended
            && let Ok(interrupt) = interrupt
        {
            interrupt.send(Err(io::Error::other("Model stream interrupted.")));
        }
        let timed_out =
            matches!(outcome, Outcome::Cancelled) && proxy::now_ms() >= lease.deadline_unix_ms;
        timing.finish(
            match outcome {
                Outcome::Completed => "completed",
                Outcome::Cancelled if timed_out => "timed_out",
                Outcome::Cancelled => "cancelled",
                Outcome::Failed => "failed",
                Outcome::Unknown => "unknown",
            },
            output_bytes,
            usage.receipt(),
        );
        timing.response_id(usage.id.take());
        timing.usage_detail(
            usage.cache_read,
            usage.cache_write,
            usage.reasoning,
            usage.cost,
        );
        match outcome {
            Outcome::Failed => timing.failure("failed", failure_code),
            Outcome::Unknown => timing.failure("unknown", "incomplete_stream"),
            Outcome::Cancelled if timed_out => timing.failure("timed_out", "timeout"),
            _ => {}
        }
        let error_code = timing.error_code();
        drop(timing);
        // Without usage nothing is charged: dropping the hold gives the credit back.
        if let Some(hold) = hold
            && usage.receipt().is_some()
        {
            hold.charged();
        }
        complete(
            &tenant,
            &lease,
            outcome,
            output_bytes,
            usage.receipt(),
            error_code,
        )
        .await;
    });
    async_stream::stream! {while let Some(chunk)=receive.recv().await {yield chunk;}}
}
pub(crate) async fn complete(
    tenant: &Tenant,
    lease: &Lease,
    outcome: Outcome,
    bytes: u64,
    usage: Option<(u64, u64)>,
    error_code: Option<&'static str>,
) {
    if let Some(usage) = usage
        && platform_funded(tenant, lease)
        && let Some(billing) = &tenant.billing
        && billing.receipt(lease, usage).await.is_err()
    {
        tracing::warn!(call_id=%lease.call_id,"Hosted inference accounting requires reconciliation");
    }
    let receipt = Completion {
        binding: lease.binding(),
        outcome,
        output_bytes: bytes,
        input_tokens: usage.map(|u| u.0),
        output_tokens: usage.map(|u| u.1),
    };
    crate::completions::settle(tenant, &receipt, error_code).await;
}

pub(crate) fn platform_funded(tenant: &Tenant, lease: &Lease) -> bool {
    !lease.selected_provider
        && tenant.binding.connections.iter().any(|c| {
            c.id == lease.connection_id
                && c.revision == lease.connection_revision
                && c.platform_funded
                && tenant.billing_enabled(c.route)
        })
}

#[derive(Default)]
pub(crate) struct Usage {
    pending: Vec<u8>,
    pub terminal: bool,
    /// The provider reported its own failure in an event (`error` or `response.failed`,
    /// or a non-null Google `error`). The chunk carrying it is still relayed.
    pub failed: bool,
    pub first_content: bool,
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    reasoning: Option<u64>,
    cost: Option<f64>,
    /// The provider's id for the response, from the first event that names one:
    /// OpenRouter's generation id (each chunk's `id`), OpenAI's `response.id`, Anthropic's
    /// `message.id`, Google's `responseId`.
    pub id: Option<String>,
    /// The text, reasoning and tool calls in the events read so far.
    pub written: Written,
}
/// A limit the stream crossed.
struct Limit {
    /// Bytes of the chunk up to the end of the event that crossed it.
    read: usize,
    why: &'static str,
}
impl Usage {
    pub fn receipt(&self) -> Option<(u64, u64)> {
        self.terminal
            .then(|| Some((self.input?, self.output?)))
            .flatten()
    }
    #[cfg(test)]
    pub fn push(&mut self, bytes: &[u8], route: Route) -> anyhow::Result<()> {
        self.push_within(bytes, route, |_, _| None).map(|_| ())
    }
    /// Reads a chunk event by event, also when an event is split across chunks. After each
    /// whole event `limit` gets the bytes of this chunk read so far and says why the stream
    /// must stop there. A stream whose end has arrived is never stopped.
    fn push_within(
        &mut self,
        bytes: &[u8],
        route: Route,
        limit: impl Fn(&Self, usize) -> Option<&'static str>,
    ) -> anyhow::Result<Option<Limit>> {
        let mut start = 0;
        while let Some(length) = self.event(&bytes[start..], route)? {
            start += length;
            // Nothing after a provider's own failure is read, except in a chat stream,
            // whose usage may follow it.
            if self.failed && !written::is_chat(route) {
                break;
            }
            if !self.failed
                && !self.terminal
                && let Some(why) = limit(self, start)
            {
                return Ok(Some(Limit { read: start, why }));
            }
        }
        Ok(None)
    }
    /// Reads up to the end of the next event and returns its length in `bytes`, or `None`
    /// when `bytes` ends inside an event.
    fn event(&mut self, bytes: &[u8], route: Route) -> anyhow::Result<Option<usize>> {
        for (at, byte) in bytes.iter().enumerate() {
            self.pending.push(*byte);
            anyhow::ensure!(self.pending.len() <= 256 * 1024, "oversized event");
            if self.pending.ends_with(b"\n\n") || self.pending.ends_with(b"\r\n\r\n") {
                let event = std::mem::take(&mut self.pending);
                let text = std::str::from_utf8(&event)?;
                let data = text
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
                    .collect::<Vec<_>>()
                    .join("\n");
                match route {
                    Route::OpenRouter | Route::Tuara | Route::OpenAiChat => {
                        if data == "[DONE]" {
                            anyhow::ensure!(!self.terminal, "duplicate terminal receipt");
                            self.terminal = true;
                            return Ok(Some(at + 1));
                        }
                    }
                    Route::OpenAiResponses | Route::Anthropic | Route::Google => {}
                }
                if data.is_empty() || data == "[DONE]" {
                    return Ok(Some(at + 1));
                }
                let value: Value = serde_json::from_str(&data)?;
                self.written.read(&value, route);
                if self.id.is_none() {
                    self.id = [
                        &value["id"],
                        &value["response"]["id"],
                        &value["message"]["id"],
                        &value["responseId"],
                    ]
                    .into_iter()
                    .find_map(|id| id.as_str().and_then(crate::upstream::valid_id));
                }
                match route {
                    Route::OpenRouter | Route::Tuara | Route::OpenAiChat => {
                        self.failed |= value.get("error").is_some_and(|error| !error.is_null());
                        self.first_content |= value["choices"].as_array().is_some_and(|items| {
                            items.iter().any(|item| {
                                item["delta"]["content"]
                                    .as_str()
                                    .is_some_and(|s| !s.is_empty())
                                    || item["delta"]["tool_calls"].is_array()
                            })
                        });
                        if let Some(usage) = value.get("usage") {
                            self.input = usage["prompt_tokens"].as_u64();
                            self.output = usage["completion_tokens"].as_u64();
                            self.cache_read =
                                usage["prompt_tokens_details"]["cached_tokens"].as_u64();
                            self.reasoning =
                                usage["completion_tokens_details"]["reasoning_tokens"].as_u64();
                            self.cost = usage["cost"].as_f64();
                        }
                    }
                    Route::OpenAiResponses | Route::Anthropic | Route::Google => {}
                }
                self.first_content |= match value["type"].as_str() {
                    Some(
                        "response.output_text.delta" | "response.function_call_arguments.delta",
                    ) => value["delta"].as_str().is_some_and(|v| !v.is_empty()),
                    Some("content_block_delta") => match value["delta"]["type"].as_str() {
                        Some("text_delta") => value["delta"]["text"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty()),
                        Some("input_json_delta") => value["delta"]["partial_json"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty()),
                        _ => false,
                    },
                    _ => value["candidates"].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item["content"]["parts"].as_array().is_some_and(|parts| {
                                parts.iter().any(|part| {
                                    part["thought"] != true
                                        && (part["text"]
                                            .as_str()
                                            .is_some_and(|text| !text.is_empty())
                                            || part["functionCall"].is_object())
                                })
                            })
                        })
                    }),
                };
                // A null `error` is no failure, as in the native client: relayed as one, the
                // body would end cleanly with nothing the client reads as an error.
                match route {
                    Route::Google if value.get("error").is_some_and(|error| !error.is_null()) => {
                        self.failed = true;
                        return Ok(Some(at + 1));
                    }
                    Route::Google => {
                        if let Some(usage) = value.get("usageMetadata") {
                            let count = |key: &str| usage[key].as_u64();
                            self.input = count("promptTokenCount").and_then(|n| {
                                n.checked_add(count("toolUsePromptTokenCount").unwrap_or(0))
                            });
                            let thoughts = count("thoughtsTokenCount").unwrap_or(0);
                            self.cache_read = count("cachedContentTokenCount");
                            self.reasoning = count("thoughtsTokenCount");
                            // Google leaves out `candidatesTokenCount` when it generated nothing
                            // (a blocked prompt). Its own total then proves the count is zero;
                            // without that proof there is no receipt.
                            let candidates = count("candidatesTokenCount").or_else(|| {
                                let counted = self.input?.checked_add(thoughts)?;
                                (count("totalTokenCount")? == counted).then_some(0)
                            });
                            self.output = candidates.and_then(|n| n.checked_add(thoughts));
                        }
                        // Any non-empty finish reason ends this response, and so does a prompt
                        // blocked before any candidate: the provider answered and billed it, so
                        // it is a terminal receipt. That includes `CONTINUATION` (long decode):
                        // Adam's client then asks for the rest with a second request on the same,
                        // already spent permit; `google::inspect` admits no `continuationToken`, so
                        // it refuses that with 400 before any claim, and the native client fails
                        // the call as final. Only a non-null `error` (above) is a provider failure.
                        let finished = value["candidates"].as_array().is_some_and(|candidates| {
                            candidates.iter().any(|candidate| {
                                candidate["finishReason"]
                                    .as_str()
                                    .is_some_and(|reason| !reason.is_empty())
                            })
                        });
                        let blocked = value["candidates"]
                            .as_array()
                            .is_none_or(|candidates| candidates.is_empty())
                            && value["promptFeedback"]["blockReason"].as_str().is_some_and(
                                |reason| !matches!(reason, "" | "BLOCK_REASON_UNSPECIFIED"),
                            );
                        self.terminal |= finished || blocked;
                    }
                    Route::OpenRouter
                    | Route::Tuara
                    | Route::OpenAiChat
                    | Route::OpenAiResponses
                    | Route::Anthropic => {}
                }
                match (route, value["type"].as_str()) {
                    // An incomplete response (the output-token limit, a content filter) is
                    // still a finished, billed one with its own usage receipt.
                    (
                        Route::OpenAiResponses,
                        Some("response.completed" | "response.incomplete"),
                    ) => {
                        anyhow::ensure!(!self.terminal, "duplicate terminal receipt");
                        self.input = value["response"]["usage"]["input_tokens"].as_u64();
                        self.output = value["response"]["usage"]["output_tokens"].as_u64();
                        self.cache_read =
                            value["response"]["usage"]["input_tokens_details"]["cached_tokens"]
                                .as_u64();
                        self.reasoning =
                            value["response"]["usage"]["output_tokens_details"]["reasoning_tokens"]
                                .as_u64();
                        self.terminal = true;
                    }
                    (Route::Anthropic, Some("message_start")) => {
                        let usage = &value["message"]["usage"];
                        self.cache_read = usage["cache_read_input_tokens"].as_u64();
                        self.cache_write = usage["cache_creation_input_tokens"].as_u64();
                        self.input = usage["input_tokens"]
                            .as_u64()
                            .and_then(|n| {
                                n.checked_add(
                                    usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                                )
                            })
                            .and_then(|n| {
                                n.checked_add(
                                    usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
                                )
                            });
                    }
                    (Route::Anthropic, Some("message_delta")) => {
                        self.output = value["usage"]["output_tokens"].as_u64()
                    }
                    (Route::Anthropic, Some("message_stop")) => {
                        anyhow::ensure!(!self.terminal, "duplicate terminal receipt");
                        self.terminal = true;
                    }
                    (
                        Route::OpenRouter
                        | Route::Tuara
                        | Route::OpenAiChat
                        | Route::OpenAiResponses
                        | Route::Anthropic
                        | Route::Google,
                        Some("error" | "response.failed"),
                    ) => {
                        self.failed = true;
                        return Ok(Some(at + 1));
                    }
                    (
                        Route::OpenRouter
                        | Route::Tuara
                        | Route::OpenAiChat
                        | Route::OpenAiResponses
                        | Route::Anthropic
                        | Route::Google,
                        _,
                    ) => {}
                }
                return Ok(Some(at + 1));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "stream_limit_tests.rs"]
mod limit_tests;

#[cfg(test)]
mod content_tests {
    use super::{Route, Usage};
    #[test]
    fn reasoning_and_empty_deltas_do_not_start_visible_content() {
        let mut usage = Usage::default();
        for event in [
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"private"}}"#,
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":""}}"#,
        ] {
            usage
                .push(format!("data: {event}\n\n").as_bytes(), Route::Anthropic)
                .unwrap();
            assert!(!usage.first_content);
        }
        usage.push(b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\n\n",Route::Anthropic).unwrap();
        assert!(usage.first_content);
    }
    #[test]
    fn keeps_the_first_provider_id_of_a_stream() {
        let mut usage = Usage::default();
        for event in [
            r#"{"id":"gen-1764710887-AbC","choices":[{"delta":{"content":"a"}}]}"#,
            r#"{"id":"gen-other","choices":[{"delta":{"content":"b"}}]}"#,
        ] {
            usage
                .push(format!("data: {event}\n\n").as_bytes(), Route::OpenRouter)
                .unwrap();
        }
        assert_eq!(usage.id.as_deref(), Some("gen-1764710887-AbC"));
        let mut usage = Usage::default();
        usage
            .push(
                br#"data: {"type":"message_start","message":{"id":"msg_01X","usage":{"input_tokens":1}}}

"#,
                Route::Anthropic,
            )
            .unwrap();
        assert_eq!(usage.id.as_deref(), Some("msg_01X"));
    }
}
