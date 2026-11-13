use crate::{
    config::Tenant,
    contract::{Completion, Lease, Outcome},
    proxy,
};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::Value;
use std::{io, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

/// How often an admitted call asks Studio whether it may go on.
const CHECK_EVERY: Duration = Duration::from_secs(20);
/// How long a call runs on while Studio gives no answer. A release restarts Studio, and
/// a stream cut then reaches the person as an interrupted turn that nothing sends again.
/// A refusal still stops the call at once, and the lease deadline always does.
const UNANSWERED_GRACE: Duration = Duration::from_secs(90);

pub(crate) fn watch(
    tenant: Arc<Tenant>,
    lease: Lease,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    watch_every(tenant, lease, cancel, CHECK_EVERY, UNANSWERED_GRACE)
}

fn watch_every(
    tenant: Arc<Tenant>,
    lease: Lease,
    cancel: CancellationToken,
    every: Duration,
    grace: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let deadline = tokio::time::sleep(Duration::from_millis(
            lease.deadline_unix_ms.saturating_sub(proxy::now_ms()),
        ));
        tokio::pin!(deadline);
        let mut answered = tokio::time::Instant::now();
        loop {
            tokio::select! { biased; _=cancel.cancelled()=>break, _=&mut deadline=>{cancel.cancel();break;}, _=tokio::time::sleep(every)=>{} }
            let liveness = tokio::select! { biased; _=cancel.cancelled()=>break,_=&mut deadline=>proxy::Liveness::Revoked,liveness=proxy::liveness(&tenant,&lease)=>liveness, };
            match liveness {
                proxy::Liveness::Live => answered = tokio::time::Instant::now(),
                proxy::Liveness::Unanswered if answered.elapsed() < grace => {
                    tracing::warn!(
                        call_id = %lease.call_id,
                        unanswered_ms = answered.elapsed().as_millis() as u64,
                        "Studio did not answer a model call's authorization check; the call goes on"
                    );
                }
                proxy::Liveness::Unanswered | proxy::Liveness::Revoked => {
                    cancel.cancel();
                    break;
                }
            }
        }
    })
}

pub(crate) fn relay(
    response: reqwest::Response,
    tenant: Arc<Tenant>,
    lease: Lease,
    cancel: CancellationToken,
    watchdog: JoinHandle<()>,
    capacity: OwnedSemaphorePermit,
    mut timing: crate::telemetry::RequestTrace,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static {
    let (send, mut receive) = mpsc::channel(2);
    tokio::spawn(async move {
        let _capacity = capacity;
        let _cancel = cancel.clone().drop_guard();
        let mut upstream = response.bytes_stream();
        let mut bytes = 0_u64;
        let mut usage = Usage::default();
        // Set once the provider's own failure event has reached the client.
        let mut reported = false;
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
            bytes = bytes.saturating_add(chunk.len() as u64);
            if bytes > lease.max_output_bytes {
                failure_code = "output_budget_exceeded";
                ended_by = "the broker stopped it: output byte reservation exceeded";
                break Outcome::Failed;
            }
            if usage.push(&chunk, &lease.provider).is_err() {
                failure_code = "stream_decode";
                ended_by = "the broker stopped it: it could not read a provider event";
                break Outcome::Failed;
            }
            timing.chunk(usage.first_content);
            let downstream_started = std::time::Instant::now();
            let stopped = tokio::select! {biased;_=cancel.cancelled()=>Some(WATCHDOG),result=send.send(Ok(chunk))=>result.is_err().then_some(CLIENT),};
            if let Some(side) = stopped {
                ended_by = side;
                break Outcome::Cancelled;
            }
            timing.downstream(downstream_started.elapsed());
            if usage.failed {
                reported = true;
                failure_code = "provider_error";
                ended_by = "the provider reported an error";
                break Outcome::Failed;
            }
        };
        if !matches!(outcome, Outcome::Completed) {
            // The client only sees a body that broke off, and Studio stores the outcome
            // without the side that caused it.
            tracing::warn!(
                call_id = %lease.call_id,
                provider = %lease.provider,
                ended_by,
                output_bytes = bytes,
                max_output_bytes = lease.max_output_bytes,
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
        // reported it. Any other unfinished body is interrupted, which the client cannot
        // tell from a dropped connection: its outcome is unknown and it is never replayed.
        if !matches!(outcome, Outcome::Completed) && !reported {
            let _ = send.try_send(Err(io::Error::other("Model stream interrupted.")));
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
            bytes,
            usage.receipt(),
        );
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
        complete(&tenant, &lease, outcome, bytes, usage.receipt(), error_code).await;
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
}
impl Usage {
    pub fn receipt(&self) -> Option<(u64, u64)> {
        self.terminal
            .then(|| Some((self.input?, self.output?)))
            .flatten()
    }
    pub fn push(&mut self, bytes: &[u8], provider: &str) -> anyhow::Result<()> {
        for byte in bytes {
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
                if data == "[DONE]" && matches!(provider, "openrouter.chat" | "tuara.chat") {
                    anyhow::ensure!(!self.terminal, "duplicate terminal receipt");
                    self.terminal = true;
                    continue;
                }
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let value: Value = serde_json::from_str(&data)?;
                if matches!(provider, "openrouter.chat" | "tuara.chat") {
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
                        self.cache_read = usage["prompt_tokens_details"]["cached_tokens"].as_u64();
                        self.reasoning =
                            usage["completion_tokens_details"]["reasoning_tokens"].as_u64();
                        self.cost = usage["cost"].as_f64();
                    }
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
                if provider == crate::google::ROUTE
                    && value.get("error").is_some_and(|error| !error.is_null())
                {
                    self.failed = true;
                    return Ok(());
                }
                if provider == crate::google::ROUTE {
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
                    let blocked =
                        value["candidates"]
                            .as_array()
                            .is_none_or(|candidates| candidates.is_empty())
                            && value["promptFeedback"]["blockReason"].as_str().is_some_and(
                                |reason| !matches!(reason, "" | "BLOCK_REASON_UNSPECIFIED"),
                            );
                    self.terminal |= finished || blocked;
                }
                match (provider, value["type"].as_str()) {
                    // An incomplete response (the output-token limit, a content filter) is
                    // still a finished, billed one with its own usage receipt.
                    ("openai.responses", Some("response.completed" | "response.incomplete")) => {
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
                    ("anthropic.messages", Some("message_start")) => {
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
                    ("anthropic.messages", Some("message_delta")) => {
                        self.output = value["usage"]["output_tokens"].as_u64()
                    }
                    ("anthropic.messages", Some("message_stop")) => {
                        anyhow::ensure!(!self.terminal, "duplicate terminal receipt");
                        self.terminal = true;
                    }
                    (_, Some("error" | "response.failed")) => {
                        self.failed = true;
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod content_tests {
    use super::Usage;
    #[test]
    fn reasoning_and_empty_deltas_do_not_start_visible_content() {
        let mut usage = Usage::default();
        for event in [
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"private"}}"#,
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":""}}"#,
        ] {
            usage
                .push(
                    format!("data: {event}\n\n").as_bytes(),
                    "anthropic.messages",
                )
                .unwrap();
            assert!(!usage.first_content);
        }
        usage.push(b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\n\n","anthropic.messages").unwrap();
        assert!(usage.first_content);
    }
}

#[cfg(test)]
mod watch_tests {
    use crate::tests::Fixture;
    use std::time::Duration;
    use wiremock::{Mock, ResponseTemplate, matchers::path};

    const EVERY: Duration = Duration::from_millis(50);

    /// Runs the watchdog of one admitted call while Studio answers its checks with
    /// `answer`, and returns whether it stopped the call within `within`.
    async fn stopped(answer: ResponseTemplate, grace: Duration, within: Duration) -> bool {
        let fixture = Fixture::new().await;
        Mock::given(path("/internal/models/authorize"))
            .respond_with(answer)
            .mount(&fixture.studio)
            .await;
        let tenant = fixture.broker.table().tenants[0].clone();
        let lease = serde_json::from_value(fixture.lease()).unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let watchdog = super::watch_every(tenant, lease, cancel.clone(), EVERY, grace);
        let stopped = tokio::time::timeout(within, cancel.cancelled())
            .await
            .is_ok();
        watchdog.abort();
        stopped
    }

    #[tokio::test]
    async fn a_call_studio_authorizes_goes_on() {
        let live = ResponseTemplate::new(200).set_body_json(serde_json::json!({"authorized":true}));
        assert!(!stopped(live, Duration::ZERO, Duration::from_millis(400)).await);
    }

    #[tokio::test]
    async fn a_call_studio_refuses_stops_at_the_next_check() {
        for refusal in [
            ResponseTemplate::new(403),
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"authorized":false})),
        ] {
            assert!(stopped(refusal, Duration::from_secs(60), Duration::from_millis(400)).await);
        }
    }

    /// A Studio that restarts or answers slowly says nothing about the call, so the
    /// call goes on, but not past the grace.
    #[tokio::test]
    async fn a_call_goes_on_while_studio_does_not_answer_until_the_grace_ends() {
        for unanswered in [
            ResponseTemplate::new(503),
            ResponseTemplate::new(500),
            ResponseTemplate::new(200).set_delay(Duration::from_secs(6)),
        ] {
            assert!(
                !stopped(
                    unanswered.clone(),
                    Duration::from_secs(60),
                    Duration::from_millis(400)
                )
                .await
            );
            assert!(
                stopped(
                    unanswered,
                    Duration::from_millis(300),
                    Duration::from_secs(8)
                )
                .await
            );
        }
    }
}
