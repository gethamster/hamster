//! Bounded, metadata-only OTLP export; telemetry never gates model execution.
use crate::contract::Lease;
use serde_json::{Value, json};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Clone, Default)]
pub(crate) struct Telemetry(Option<system_otlp_export::Exporter>);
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
                .ok_or_else(|| anyhow::anyhow!("inference telemetry credential is missing"))?;
            let token = crate::config::private_text(std::path::Path::new(&path), 512)?;
            let token = zeroize::Zeroizing::new(token.trim().to_string());
            anyhow::ensure!(token.len() == 43, "invalid telemetry credential");
            let client = system_otlp_export::client_from_env()?;
            let destination = format!("{}/v1/traces", endpoint.as_str().trim_end_matches('/'));
            tokio::runtime::Handle::try_current()?;
            let send =
                system_otlp_export::spawn(client, destination, token.to_string(), "model-broker");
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
            relay: None,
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
            error_code: None,
            first_byte: false,
            first_token: false,
            last_chunk: None,
            max_gap: Duration::ZERO,
            downstream: Duration::ZERO,
            call: None,
            response_id: None,
            status: None,
            retry_after: None,
        }
    }
}
pub(crate) struct RequestTrace {
    sink: Telemetry,
    relay: Option<(Arc<crate::config::Tenant>, Value)>,
    started: Instant,
    unix_nanos: u128,
    trace_id: String,
    parent_span_id: String,
    span_id: String,
    attributes: Vec<Value>,
    stages: Vec<Value>,
    outcome: &'static str,
    error_code: Option<&'static str>,
    first_byte: bool,
    first_token: bool,
    last_chunk: Option<Instant>,
    max_gap: Duration,
    downstream: Duration,
    /// The admitted call's id, provider and model, for the log line at the end.
    call: Option<(String, String, String)>,
    /// The provider's id for the call (OpenRouter's generation id), first one seen.
    response_id: Option<String>,
    /// The provider's HTTP status.
    status: Option<u16>,
    /// The wait a rate-limited provider asked for.
    retry_after: Option<Duration>,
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
    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }
    /// Records the provider's id for the call. The first id is kept: OpenRouter repeats
    /// its generation id in the header and in every chunk.
    pub fn response_id(&mut self, id: Option<String>) {
        if self.response_id.is_none() {
            self.response_id = id;
        }
    }
    pub fn status(&mut self, status: u16) {
        self.status = Some(status);
        self.number("http.response.status_code", status as f64);
    }
    pub fn retry_after(&mut self, wait: Duration) {
        self.retry_after = Some(wait);
        self.number("http.response.retry_after_ms", wait.as_millis() as f64);
    }
    pub fn context_header(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }

    pub fn bind(&mut self, tenant: Arc<crate::config::Tenant>, lease: &Lease) {
        self.relay = Some((
            tenant,
            serde_json::to_value(lease.binding()).expect("lease binding serializes"),
        ));
        self.outcome = "unknown";
        self.call = Some((
            lease.call_id.to_string(),
            lease.provider.clone(),
            lease.model_id.clone(),
        ));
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
    pub fn usage_detail(
        &mut self,
        cache_read: Option<u64>,
        cache_write: Option<u64>,
        reasoning: Option<u64>,
        cost: Option<f64>,
    ) {
        for (name, value) in [
            ("gen_ai.usage.cache_read_tokens", cache_read),
            ("gen_ai.usage.cache_write_tokens", cache_write),
            ("gen_ai.usage.reasoning_tokens", reasoning),
        ] {
            if let Some(value) = value {
                self.number(name, value as f64);
            }
        }
        if let Some(cost) = cost.filter(|cost| cost.is_finite() && *cost >= 0.0) {
            self.number("gen_ai.usage.cost_usd", cost);
        }
    }
    pub fn failure(&mut self, outcome: &'static str, code: &'static str) {
        self.outcome = outcome;
        self.error_code = Some(code);
    }
    pub fn error_code(&self) -> Option<&'static str> {
        self.error_code
    }
}
impl Drop for RequestTrace {
    fn drop(&mut self) {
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
        if let Some(id) = self.response_id.clone() {
            self.attribute("gen_ai.response.id", id);
        }
        // One line for each admitted call, success or failure, so a provider's support can
        // be given the exact call: its generation id, our trace id (the `traceparent` sent
        // upstream) and the time of this line. A call refused before admission has no line;
        // the per-tenant rate window bounds these to one per call a caller may make.
        if let Some((call_id, provider, model)) = &self.call {
            tracing::info!(
                call_id = %call_id,
                provider = %provider,
                model = %crate::config::label(model),
                outcome = self.outcome,
                error = self.error_code.unwrap_or(""),
                status = self.status.unwrap_or(0),
                generation_id = self.response_id.as_deref().unwrap_or(""),
                trace_id = %self.trace_id,
                retry_after_ms = self.retry_after.map_or(0, |wait| wait.as_millis() as u64),
                elapsed_ms = self.started.elapsed().as_millis() as u64,
                "model_call"
            );
        }
        if let Some(code) = self.error_code {
            self.attribute("error.type", code.into());
        }
        self.number(
            "inference.max_chunk_gap_ms",
            self.max_gap.as_secs_f64() * 1000.0,
        );
        self.number(
            "inference.downstream_wait_ms",
            self.downstream.as_secs_f64() * 1000.0,
        );
        self.stages.push(json!({"traceId":self.trace_id,"spanId":self.span_id,"parentSpanId":self.parent_span_id,"name":"gen_ai.client.inference","kind":3,"startTimeUnixNano":self.unix_nanos.to_string(),"endTimeUnixNano":(self.unix_nanos+self.started.elapsed().as_nanos()).to_string(),"attributes":self.attributes,"status":{"code":if self.outcome=="completed"{1}else{2}}}));
        let sent = if let Some((tenant, mut body)) = self.relay.take() {
            body["spans"] = json!(self.stages);
            relay_exporter().try_send((tenant, body)).is_ok()
        } else if let Some(send) = &self.sink.0 {
            let body = json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"model-broker"}}]},"scopeSpans":[{"scope":{"name":"system.model-broker"},"spans":self.stages}]}]});
            send.try_send(body).is_ok()
        } else {
            return;
        };
        if !sent {
            tracing::warn!("Model telemetry queue full; sample dropped");
        }
    }
}

type RelaySample = (Arc<crate::config::Tenant>, Value);

fn relay_exporter() -> &'static mpsc::Sender<RelaySample> {
    static RELAY: OnceLock<mpsc::Sender<RelaySample>> = OnceLock::new();
    RELAY.get_or_init(|| {
        let (send, mut receive) = mpsc::channel::<RelaySample>(1024);
        tokio::spawn(async move {
            while let Some((tenant, body)) = receive.recv().await {
                let mut accepted = false;
                for attempt in 0..3 {
                    if tenant
                        .authority
                        .post::<_, Value>("/internal/models/telemetry", &body)
                        .await
                        .is_ok_and(|result| result["accepted"] == true)
                    {
                        accepted = true;
                        break;
                    }
                    if attempt < 2 {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
                if !accepted {
                    tracing::warn!("Model telemetry relay unavailable; sample dropped");
                }
            }
        });
        send
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn publishes_distinct_first_byte_and_content_timings_without_payloads() {
        let (send, mut receive) = mpsc::channel(1);
        let mut timing =
            Telemetry(Some(system_otlp_export::Exporter::from_channel(send))).request();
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
    #[tokio::test]
    async fn the_span_carries_the_first_generation_id_status_and_wait() {
        let (send, mut receive) = mpsc::channel(1);
        let mut timing =
            Telemetry(Some(system_otlp_export::Exporter::from_channel(send))).request();
        timing.inherit(Some(
            "00-a5e6dd1dea56470ca9b9c172d084dead-00f067aa0ba902b7-01",
        ));
        timing.status(429);
        timing.retry_after(Duration::from_secs(3));
        timing.response_id(Some("gen-header".into()));
        timing.response_id(Some("gen-chunk".into()));
        timing.failure("failed", "provider_rate_limited");
        drop(timing);
        let exported = receive.recv().await.unwrap();
        let span = exported["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|span| span["name"] == "gen_ai.client.inference")
            .unwrap()
            .clone();
        assert_eq!(span["traceId"], "a5e6dd1dea56470ca9b9c172d084dead");
        let field = |name: &str| {
            span["attributes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["key"] == name)
                .map(|f| f["value"].clone())
        };
        assert_eq!(
            field("gen_ai.response.id"),
            Some(json!({"stringValue":"gen-header"}))
        );
        assert_eq!(
            field("http.response.status_code"),
            Some(json!({"doubleValue":429.0}))
        );
        assert_eq!(
            field("http.response.retry_after_ms"),
            Some(json!({"doubleValue":3000.0}))
        );
        assert_eq!(
            field("error.type"),
            Some(json!({"stringValue":"provider_rate_limited"}))
        );
    }
}
