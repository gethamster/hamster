//! Bounded, metadata-only OTLP export; telemetry never gates model execution.
use crate::contract::Lease;
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Clone, Default)]
pub(crate) struct Telemetry(Option<mpsc::Sender<Value>>);
impl Telemetry {
    pub fn from_env() -> Self {
        let setup = || -> anyhow::Result<Self> {
            let endpoint = match std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT") {
                Ok(value) => url::Url::parse(&value)?,
                Err(_) => return Ok(Self::default()),
            };
            anyhow::ensure!(
                matches!(endpoint.scheme(), "http" | "https")
                    && endpoint.host_str().is_some()
                    && endpoint.username().is_empty()
                    && endpoint.password().is_none()
                    && endpoint.query().is_none()
                    && endpoint.fragment().is_none(),
                "invalid telemetry endpoint"
            );
            let path = std::env::var_os("SYSTEM_INFERENCE_TELEMETRY_TOKEN_FILE")
                .or_else(|| std::env::var_os("SYSTEM_TELEMETRY_TOKEN_FILE"))
                .ok_or_else(|| anyhow::anyhow!("inference telemetry credential is missing"))?;
            let token = crate::config::private_file(std::path::Path::new(&path), 512)?;
            let token = zeroize::Zeroizing::new(token.trim().to_string());
            anyhow::ensure!(token.len() == 43, "invalid telemetry credential");
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()?;
            let destination = format!("{}/v1/traces", endpoint.as_str().trim_end_matches('/'));
            let (send, mut receive) = mpsc::channel::<Value>(1024);
            tokio::runtime::Handle::try_current()?.spawn(async move {
                while let Some(batch) = receive.recv().await {
                    match client
                        .post(&destination)
                        .bearer_auth(token.as_str())
                        .json(&batch)
                        .send()
                        .await
                    {
                        Ok(reply) if reply.status().is_success() => {}
                        _ => tracing::warn!("Model telemetry export failed; sample unavailable"),
                    }
                }
            });
            Ok(Self(Some(send)))
        };
        setup().unwrap_or_else(|_| {
            tracing::warn!("Model telemetry configuration unavailable; execution remains enabled");
            Self::default()
        })
    }
    pub fn request(&self) -> RequestTrace {
        RequestTrace {
            sink: self.clone(),
            started: Instant::now(),
            unix_nanos: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            trace_id: Uuid::new_v4().simple().to_string(),
            parent_span_id: String::new(),
            span_id: Uuid::new_v4().simple().to_string()[..16].to_string(),
            attributes: Vec::new(),
            stages: Vec::new(),
            outcome: "rejected",
            first_byte: false,
            first_token: false,
            last_chunk: None,
            max_gap: Duration::ZERO,
            downstream: Duration::ZERO,
        }
    }
}
pub(crate) struct RequestTrace {
    sink: Telemetry,
    started: Instant,
    unix_nanos: u128,
    trace_id: String,
    parent_span_id: String,
    span_id: String,
    attributes: Vec<Value>,
    stages: Vec<Value>,
    outcome: &'static str,
    first_byte: bool,
    first_token: bool,
    last_chunk: Option<Instant>,
    max_gap: Duration,
    downstream: Duration,
}
impl RequestTrace {
    pub fn inherit(&mut self, value: Option<&str>) {
        let Some(value) = value else {
            return;
        };
        let fields = value.split('-').collect::<Vec<_>>();
        if fields.len() == 4
            && fields[0] == "00"
            && fields[1].len() == 32
            && fields[2].len() == 16
            && matches!(fields[3], "00" | "01")
            && fields[1..3].iter().all(|part| {
                part.bytes().all(|b| b.is_ascii_hexdigit()) && part.bytes().any(|b| b != b'0')
            })
        {
            self.trace_id = fields[1].to_ascii_lowercase();
            self.parent_span_id = fields[2].to_ascii_lowercase();
        }
    }
    pub fn context_header(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }

    pub fn bind(&mut self, lease: &Lease) {
        self.outcome = "unknown";
        for (key, value) in [
            ("app.tenant_id", lease.tenant_id.clone()),
            ("app.organization_id", lease.organization_id.to_string()),
            ("conversation.id", lease.conversation_id.to_string()),
            ("gen_ai.request.model", lease.model_id.clone()),
            ("gen_ai.provider.name", lease.provider.clone()),
            ("model.call_id", lease.call_id.to_string()),
            ("model.connection_id", lease.connection_id.to_string()),
            ("agent.session.id", lease.session_id.clone()),
        ] {
            self.attribute(key, value);
        }
        if let Some(id) = lease.invocation_id {
            self.attribute("agent.invocation.id", id.to_string());
        }
    }
    pub fn attribute(&mut self, key: &str, value: String) {
        self.attributes
            .push(json!({"key":key,"value":{"stringValue":value}}));
    }
    pub fn number(&mut self, key: &str, value: f64) {
        self.attributes
            .push(json!({"key":key,"value":{"doubleValue":value}}));
    }
    pub fn stage(&mut self, name: &str, start: Instant) {
        if self.stages.len() >= 32 {
            return;
        }
        let end = self.started.elapsed().as_nanos();
        let duration = start.elapsed().as_nanos();
        self.number(&format!("{name}.duration_ms"), duration as f64 / 1e6);
        self.stages.push(json!({"traceId":self.trace_id,"spanId":&Uuid::new_v4().simple().to_string()[..16],"parentSpanId":self.span_id,"name":name,"kind":3,"startTimeUnixNano":(self.unix_nanos+end.saturating_sub(duration)).to_string(),"endTimeUnixNano":(self.unix_nanos+end).to_string()}));
    }
    pub fn chunk(&mut self, content: bool) {
        let now = Instant::now();
        if !self.first_byte {
            self.first_byte = true;
            self.number(
                "inference.first_byte_ms",
                self.started.elapsed().as_secs_f64() * 1000.0,
            );
        }
        if content && !self.first_token {
            self.first_token = true;
            self.number(
                "inference.first_token_ms",
                self.started.elapsed().as_secs_f64() * 1000.0,
            );
        }
        if let Some(last) = self.last_chunk {
            self.max_gap = self.max_gap.max(now.duration_since(last));
        }
        self.last_chunk = Some(now);
    }
    pub fn downstream(&mut self, duration: Duration) {
        self.downstream += duration;
    }
    pub fn finish(&mut self, outcome: &'static str, bytes: u64, usage: Option<(u64, u64)>) {
        self.outcome = outcome;
        self.number("inference.output_bytes", bytes as f64);
        if let Some((input, output)) = usage {
            self.number("gen_ai.usage.input_tokens", input as f64);
            self.number("gen_ai.usage.output_tokens", output as f64);
        }
    }
}
impl Drop for RequestTrace {
    fn drop(&mut self) {
        let Some(send) = self.sink.0.clone() else {
            return;
        };
        if let Some(last) = self.last_chunk {
            self.max_gap = self.max_gap.max(last.elapsed());
        }
        if !self.first_token {
            self.number(
                "inference.waiting_first_token_ms",
                self.started.elapsed().as_secs_f64() * 1000.0,
            );
        }
        self.attribute("inference.outcome", self.outcome.into());
        self.number(
            "inference.max_chunk_gap_ms",
            self.max_gap.as_secs_f64() * 1000.0,
        );
        self.number(
            "inference.downstream_wait_ms",
            self.downstream.as_secs_f64() * 1000.0,
        );
        self.stages.push(json!({"traceId":self.trace_id,"spanId":self.span_id,"parentSpanId":self.parent_span_id,"name":"gen_ai.client.inference","kind":3,"startTimeUnixNano":self.unix_nanos.to_string(),"endTimeUnixNano":(self.unix_nanos+self.started.elapsed().as_nanos()).to_string(),"attributes":self.attributes,"status":{"code":if self.outcome=="completed"{1}else{2}}}));
        let body = json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"model-broker"}}]},"scopeSpans":[{"scope":{"name":"system.model-broker"},"spans":self.stages}]}]});
        if send.try_send(body).is_err() {
            tracing::warn!("Model telemetry queue full; sample dropped");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn publishes_distinct_first_byte_and_content_timings_without_payloads() {
        let (send, mut receive) = mpsc::channel(1);
        let mut timing = Telemetry(Some(send)).request();
        timing.chunk(false);
        timing.chunk(true);
        timing.finish("completed", 12, Some((10, 2)));
        drop(timing);
        let exported = receive.recv().await.unwrap();
        let spans = exported["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap();
        let fields = spans[0]["attributes"].as_array().unwrap();
        for name in [
            "inference.first_byte_ms",
            "inference.first_token_ms",
            "gen_ai.usage.output_tokens",
        ] {
            assert!(fields.iter().any(|f| f["key"] == name), "missing {name}");
        }
        assert!(!exported.to_string().contains("gen_ai.input.messages"));
    }
}
