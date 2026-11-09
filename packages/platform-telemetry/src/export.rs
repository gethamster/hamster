use crate::{Observation, reports::Reports};
use chrono::Utc;
use regex::Regex;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::OnceLock, time::Duration};
use tokio::sync::mpsc;

pub(crate) struct Config {
    pub component: String,
    pub origin: Option<String>,
    pub key: Option<String>,
    pub state: Option<PathBuf>,
    pub release: String,
    pub track: String,
    endpoint: Option<String>,
    token: Option<String>,
    pub client: reqwest::Client,
}

impl Config {
    pub fn from_env(component: &str) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let origin = std::env::var("PLATFORM_TELEMETRY_ORIGIN").ok();
        let endpoint = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok();
        if origin.is_none() && endpoint.is_none() {
            return Ok(None);
        }
        for address in origin.iter().chain(endpoint.iter()) {
            let parsed = reqwest::Url::parse(address).map_err(|_| "invalid telemetry endpoint")?;
            if !matches!(parsed.scheme(), "https" | "http")
                || parsed.host_str().is_none()
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err("invalid telemetry endpoint".into());
            }
        }
        let read = |name| -> Result<Option<String>, Box<dyn std::error::Error>> {
            std::env::var_os(name)
                .map(|path| {
                    std::fs::read_to_string(path)
                        .map(|value| value.trim().to_owned())
                        .map_err(|_| "telemetry credential file unavailable".into())
                })
                .transpose()
        };
        let key = read("PLATFORM_TELEMETRY_WRITE_KEY_FILE")?;
        let token = read("SYSTEM_TELEMETRY_TOKEN_FILE")?;
        if origin.is_some() && key.is_none() {
            return Err("platform telemetry write key missing".into());
        }
        if endpoint.is_some() && token.is_none() {
            return Err("OTLP telemetry token missing".into());
        }
        let state = std::env::var_os("PLATFORM_TELEMETRY_STATE_DIR").map(PathBuf::from);
        if origin.is_some() && state.is_none() {
            return Err("platform telemetry state directory missing".into());
        }
        let mut client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(path) = std::env::var_os("PLATFORM_TELEMETRY_CA_FILE") {
            let pem = std::fs::read(path).map_err(|_| "telemetry CA file unavailable")?;
            for certificate in reqwest::Certificate::from_pem_bundle(&pem)
                .map_err(|_| "invalid telemetry CA file")?
            {
                client = client.add_root_certificate(certificate);
            }
        }
        Ok(Some(Self {
            component: component.into(),
            origin,
            key,
            state,
            release: std::env::var("PLATFORM_TELEMETRY_RELEASE")
                .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into()),
            track: std::env::var("PLATFORM_TELEMETRY_TRACK").unwrap_or_else(|_| "unknown".into()),
            endpoint,
            token,
            client: client.build()?,
        }))
    }
}

pub(crate) fn sanitize(message: &str) -> String {
    static SECRETS: OnceLock<Vec<Regex>> = OnceLock::new();
    let expressions =
        SECRETS.get_or_init(|| {
            [
        r"(?i)(bearer\s+)[^\s,;]+",
        r#"(?i)((?:password|passwd|secret|token|api[_-]?key|authorization)\s*[=:]\s*)[^\s,;]+"#,
        r"https?://[^\s]+",
        r"[A-Za-z0-9_./+=-]{40,}",
        r"[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}",
    ].iter().filter_map(|pattern| Regex::new(pattern).ok()).collect()
        });
    let mut result: String = message
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(4096)
        .collect();
    for expression in expressions {
        result = expression.replace_all(&result, "[redacted]").into_owned();
    }
    result.chars().take(2048).collect()
}

pub(crate) async fn run(config: Config, mut receiver: mpsc::Receiver<Observation>) {
    let (trace_sender, trace_receiver) = mpsc::channel(2048);
    if let (Some(endpoint), Some(token)) = (&config.endpoint, &config.token) {
        tokio::spawn(export_traces(
            config.client.clone(),
            endpoint.clone(),
            token.clone(),
            trace_receiver,
        ));
    }
    let mut reports = Reports::load(&config).await;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            Some(observation) = receiver.recv() => {
                let payload = trace(&config, &observation);
                if trace_sender.try_send(payload).is_err() && config.endpoint.is_some() {
                    eprintln!("platform OTLP queue full; trace dropped");
                }
                if let Some(reports) = &mut reports { reports.record(&config, &observation); }
            }
            _ = tick.tick() => if let Some(reports) = &mut reports { reports.flush(&config).await },
            else => break,
        }
    }
}

fn attribute(key: &str, value: Value) -> Value {
    let value = match value {
        Value::Bool(value) => json!({"boolValue":value}),
        Value::Number(value) if value.is_u64() || value.is_i64() => {
            json!({"intValue":value.to_string()})
        }
        Value::Number(value) => json!({"doubleValue":value}),
        Value::String(value) => json!({"stringValue":sanitize(&value)}),
        _ => json!({"stringValue":sanitize(&value.to_string())}),
    };
    json!({"key":key,"value":value})
}

fn trace(config: &Config, observation: &Observation) -> Value {
    let mut attributes: Vec<_> = observation
        .attributes
        .iter()
        .map(|(key, value)| attribute(key, value.clone()))
        .collect();
    attributes.extend([
        attribute("operation", json!(observation.operation)),
        attribute("outcome", json!(observation.outcome)),
        attribute("error.type", json!(observation.error_type)),
        attribute("error.code", json!(observation.error_code)),
    ]);
    if let Some(message) = &observation.message {
        attributes.push(attribute("exception.message", json!(message)));
    }
    let start = observation
        .timestamp
        .timestamp_nanos_opt()
        .unwrap_or_default();
    let end = start.saturating_add(observation.duration.as_nanos().min(i64::MAX as u128) as i64);
    json!({"resourceSpans":[{"resource":{"attributes":[attribute("service.name",json!(config.component)),attribute("service.version",json!(config.release))]},"scopeSpans":[{"scope":{"name":"hamster.platform.service"},"spans":[{
        "traceId":observation.context.trace_id,"spanId":observation.context.span_id,"parentSpanId":observation.parent_span.clone().unwrap_or_default(),
        "name":observation.name,"startTimeUnixNano":start.to_string(),"endTimeUnixNano":end.to_string(),"attributes":attributes,
        "status":{"code":if observation.outcome=="success" {1} else {2}}
    }]}]}]})
}

async fn export_traces(
    client: reqwest::Client,
    endpoint: String,
    token: String,
    mut receiver: mpsc::Receiver<Value>,
) {
    let url = format!("{}/v1/traces", endpoint.trim_end_matches('/'));
    while let Some(payload) = receiver.recv().await {
        if !client
            .post(&url)
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            eprintln!("platform OTLP export failed at {}", Utc::now());
        }
    }
}
