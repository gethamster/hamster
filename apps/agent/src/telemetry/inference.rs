//! Metadata-only timing for native model streams, including direct development providers.
use serde_json::{Value, json};
use std::{
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

static EXPORT: OnceLock<Option<mpsc::Sender<Value>>> = OnceLock::new();
fn exporter() -> Option<&'static mpsc::Sender<Value>> {
    EXPORT
        .get_or_init(|| {
            let setup = || -> anyhow::Result<mpsc::Sender<Value>> {
                let origin = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")?;
                let url = url::Url::parse(&origin)?;
                anyhow::ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none(),
                    "invalid telemetry origin"
                );
                let path = std::env::var_os("SYSTEM_INFERENCE_TELEMETRY_TOKEN_FILE")
                    .ok_or_else(|| anyhow::anyhow!("inference telemetry credential is missing"))?;
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(path)?;
                anyhow::ensure!(
                    file.metadata()?.is_file()
                        && file.metadata()?.permissions().mode() & 0o777 == 0o600,
                    "telemetry credential must be private"
                );
                let mut token = String::new();
                file.take(512).read_to_string(&mut token)?;
                let token = token.trim().to_owned();
                anyhow::ensure!(token.len() == 43, "invalid telemetry credential");
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(5))
                    .build()?;
                let (send, mut receive) = mpsc::channel::<Value>(256);
                tokio::spawn(async move {
                    while let Some(body) = receive.recv().await {
                        if !client
                            .post(format!("{}/v1/traces", origin.trim_end_matches('/')))
                            .bearer_auth(&token)
                            .json(&body)
                            .send()
                            .await
                            .is_ok_and(|r| r.status().is_success())
                        {
                            eprintln!("native inference telemetry export failed");
                        }
                    }
                });
                Ok(send)
            };
            setup().ok()
        })
        .as_ref()
}

pub(crate) struct Observation {
    callback: Option<crate::client::StudioClient>,
    trace_id: String,
    span_id: String,
    first_byte: Option<Duration>,
    ended: bool,
    started: Instant,
    timestamp: u128,
    attributes: Vec<Value>,
    first_content: Option<Duration>,
    last_returned: Option<Instant>,
    max_gap: Duration,
    downstream: Duration,
    outcome: &'static str,
    poll_started: Option<Instant>,
    upstream_started: Option<Instant>,
}
impl Observation {
    pub(crate) fn new(provider: &str, model: &str, scope: &Value) -> Self {
        let mut attributes = vec![
            string("gen_ai.provider.name", provider),
            string("gen_ai.request.model", model),
        ];
        for (field, key) in [
            ("conversationId", "conversation.id"),
            ("sessionId", "agent.session.id"),
            ("organizationId", "app.organization_id"),
        ] {
            if let Some(value) = scope[field].as_str() {
                attributes.push(string(key, value));
            }
        }
        if let Ok(role) = std::env::var("SYSTEM_AGENT_ROLE")
            && matches!(role.as_str(), "discovery" | "delivery")
        {
            attributes.push(string("agent.role", &role));
        }
        Self {
            trace_id: uuid::Uuid::new_v4().simple().to_string(),
            span_id: uuid::Uuid::new_v4().simple().to_string()[..16].to_owned(),
            first_byte: None,
            ended: false,
            callback: crate::minion::active()
                .then(super::callback::client)
                .flatten(),
            started: Instant::now(),
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            attributes,
            first_content: None,
            last_returned: None,
            max_gap: Duration::ZERO,
            downstream: Duration::ZERO,
            outcome: "failed",
            poll_started: None,
            upstream_started: None,
        }
    }
    pub(crate) fn current(provider: &str, model: &str) -> Self {
        let scope = crate::budgets::scope()
            .map(|(client, _)| client.broker_scope())
            .unwrap_or_else(|_| json!({}));
        Self::new(provider, model, &scope)
    }
    pub(crate) fn traceparent(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }
    pub(crate) fn usage(&mut self, usage: &adam::model::ModelUsage) {
        for (key, value) in [
            ("gen_ai.usage.input_tokens", usage.input_tokens),
            ("gen_ai.usage.cache_read_tokens", usage.cache_read_tokens),
            ("gen_ai.usage.cache_write_tokens", usage.cache_write_tokens),
            ("gen_ai.usage.output_tokens", usage.output_tokens),
            ("gen_ai.usage.reasoning_tokens", usage.reasoning_tokens),
        ] {
            self.attributes
                .push(json!({"key":key,"value":{"intValue":value.to_string()}}));
        }
    }
    pub(crate) fn admitted(&mut self, call_id: &str) {
        self.upstream_started = Some(Instant::now());
        self.attributes.push(string("model.call_id", call_id));
        self.attributes.push(milliseconds(
            "model.admission.duration_ms",
            self.started.elapsed(),
        ));
    }
    pub(crate) fn static_prefix_hash(&mut self, hash: &str) {
        self.attributes
            .push(string("gen_ai.prompt.static_prefix_hash", hash));
    }
    pub(crate) fn headers(&mut self) {
        self.attributes.push(milliseconds(
            "model.upstream_headers.duration_ms",
            self.upstream_started
                .map_or(Duration::ZERO, |start| start.elapsed()),
        ));
    }
    pub(crate) fn polling(&mut self) {
        self.poll_started = Some(Instant::now());
        if let Some(last) = self.last_returned.take() {
            self.downstream += last.elapsed();
        }
    }
    pub(crate) fn received(&mut self, content: bool) {
        let now = Instant::now();
        self.first_byte
            .get_or_insert_with(|| self.started.elapsed());
        if let Some(start) = self.poll_started.take() {
            self.max_gap = self.max_gap.max(now.duration_since(start));
        }
        if content && self.first_content.is_none() {
            self.first_content = Some(self.started.elapsed());
        }
        self.last_returned = Some(now);
    }
    pub(crate) fn outcome(&mut self, outcome: &'static str) {
        self.outcome = outcome;
    }
    pub(crate) fn stream(mut self, stream: adam::model::ModelStream) -> adam::model::ModelStream {
        use futures::StreamExt;
        self.outcome("cancelled");
        Box::pin(futures::stream::unfold(
            (stream, self),
            |(mut stream, mut observation)| async move {
                observation.polling();
                let part = stream.next().await;
                if part.is_some() {
                    observation.received(matches!(&part, Some(Ok(adam::model::ModelStreamPart::TextDelta { delta, .. })) if !delta.is_empty()));
                }
                observation.ended |= matches!(
                    &part,
                    Some(Err(_)) | Some(Ok(adam::model::ModelStreamPart::Finish { .. }))
                );
                match &part {
                    Some(Err(adam::model::ModelError::Aborted)) => observation.outcome("cancelled"),
                    Some(Err(_)) | Some(Ok(adam::model::ModelStreamPart::Error { .. })) => {
                        observation.outcome("failed")
                    }
                    Some(Ok(adam::model::ModelStreamPart::Finish {
                        finish_reason,
                        usage,
                        ..
                    })) => {
                        observation.usage(usage);
                        observation.outcome(
                            if *finish_reason == adam::model::FinishReason::Error {
                                "failed"
                            } else {
                                "completed"
                            },
                        );
                    }
                    None if !observation.ended => observation.outcome("incomplete"),
                    _ => {}
                }
                part.map(|part| (part, (stream, observation)))
            },
        ))
    }
    fn body(&self) -> Value {
        let mut attributes = self.attributes.clone();
        attributes.push(string("inference.outcome", self.outcome));
        attributes.push(milliseconds("inference.max_chunk_gap_ms", self.max_gap));
        attributes.push(milliseconds(
            "inference.downstream_wait_ms",
            self.downstream,
        ));
        attributes.push(milliseconds(
            if self.first_content.is_some() {
                "inference.first_token_ms"
            } else {
                "inference.waiting_first_token_ms"
            },
            self.first_content.unwrap_or_else(|| self.started.elapsed()),
        ));
        if let Some(elapsed) = self.first_byte {
            attributes.push(milliseconds("inference.first_byte_ms", elapsed));
        }
        let trace = &self.trace_id;
        let span = &self.span_id;
        json!({"resourceSpans":[{"resource":{"attributes":[string("service.name", "system-agent")]},"scopeSpans":[{"scope":{"name":"system.native.inference"},"spans":[{"name":"gen_ai.client.inference","traceId":trace,"spanId":&span[..16],"kind":3,"startTimeUnixNano":self.timestamp.to_string(),"endTimeUnixNano":(self.timestamp+self.started.elapsed().as_nanos()).to_string(),"attributes":attributes,"status":{"code":if self.outcome=="completed"{1}else{2}}}]}]}]})
    }
}
use super::batch::{BatchConfig, TelemetryBatcher};

const INFERENCE_QUEUE_CAPACITY: usize = 128;
const INFERENCE_MAX_BATCH_SIZE: usize = 16;
const INFERENCE_FLUSH_INTERVAL: Duration = Duration::from_millis(250);
const INFERENCE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

fn callback_exporter() -> Option<&'static TelemetryBatcher> {
    static CALLBACK: OnceLock<Option<TelemetryBatcher>> = OnceLock::new();
    CALLBACK
        .get_or_init(|| {
            let handle = tokio::runtime::Handle::try_current().ok()?;
            Some(TelemetryBatcher::spawn(
                &handle,
                BatchConfig {
                    capability: "telemetry.inference",
                    capacity: INFERENCE_QUEUE_CAPACITY,
                    max_batch_size: INFERENCE_MAX_BATCH_SIZE,
                    flush_interval: INFERENCE_FLUSH_INTERVAL,
                    request_timeout: INFERENCE_REQUEST_TIMEOUT,
                },
            ))
        })
        .as_ref()
}

impl Drop for Observation {
    fn drop(&mut self) {
        let body = self.body();
        let sent = if let Some(client) = self.callback.take() {
            let Some(batcher) = callback_exporter() else {
                return;
            };
            batcher.enqueue(
                client,
                body["resourceSpans"][0]["scopeSpans"][0]["spans"][0].clone(),
            )
        } else if let Some(export) = exporter() {
            export.try_send(body).is_ok()
        } else {
            return;
        };
        if !sent {
            eprintln!("native inference telemetry queue full; sample dropped");
        }
    }
}

fn string(key: &str, value: &str) -> Value {
    json!({"key":key,"value":{"stringValue":value}})
}
fn milliseconds(key: &str, value: Duration) -> Value {
    json!({"key":key,"value":{"doubleValue":value.as_secs_f64()*1000.0}})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn only_visible_content_sets_first_token_and_downstream_is_separate() {
        let mut event = Observation::new(
            "provider",
            "model",
            &json!({"conversationId":"conversation", "prompt":"never export"}),
        );
        event.started = Instant::now() - Duration::from_secs(2);
        event.polling();
        event.received(false);
        assert!(event.first_content.is_none());
        event.last_returned = Some(Instant::now() - Duration::from_secs(1));
        event.polling();
        event.received(true);
        assert!(event.first_content.unwrap() >= Duration::from_secs(2));
        assert!(event.downstream >= Duration::from_secs(1));
        assert!(event.max_gap < Duration::from_secs(1));
        let serialized = event.body().to_string();
        assert!(serialized.contains("conversation.id"));
        assert!(!serialized.contains("never export"));
    }
}
