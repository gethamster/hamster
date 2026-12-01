//! Alerts for a state an operator must hear about: one error span to the installation's
//! Signals receiver, with the producer credential the owner already has.
//!
//! The owner's `tracing` events reach only standard error and its journal reaches only
//! the host, so a team workspace that gave up an image update stayed on its old image
//! without anyone hearing of it. Both deployment models give the owner the agent's
//! producer settings (`OTEL_EXPORTER_OTLP_ENDPOINT`, `SYSTEM_TELEMETRY_TOKEN_FILE`);
//! without them an alert is only journaled and logged.
use serde_json::{Value, json};
use std::time::Duration;

const SERVICE: &str = "system-agent";
const MESSAGE_MAX: usize = 1024;

pub(super) struct Alerts {
    target: Option<(String, String)>,
    http: reqwest::Client,
}

impl Alerts {
    pub(super) fn from_env() -> Self {
        let target = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")
            .ok()
            .zip(std::env::var_os("SYSTEM_TELEMETRY_TOKEN_FILE"))
            .and_then(|(endpoint, path)| {
                let token = std::fs::read_to_string(path).ok()?.trim().to_owned();
                let url = url::Url::parse(&endpoint).ok()?;
                (matches!(url.scheme(), "http" | "https") && !token.is_empty()).then(|| {
                    (
                        format!("{}/v1/traces", endpoint.trim_end_matches('/')),
                        token,
                    )
                })
            });
        Self::with_target(target)
    }

    fn with_target(target: Option<(String, String)>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { target, http }
    }

    /// Sends the alert without waiting for it. A failed send is logged; the caller has
    /// journaled the alert already.
    pub(super) fn send(&self, code: &str, subject: &str, message: &str) {
        let Some((url, token)) = self.target.clone() else {
            return;
        };
        let payload = span(code, subject, message, std::time::SystemTime::now());
        let http = self.http.clone();
        tokio::spawn(async move {
            let sent = http
                .post(&url)
                .bearer_auth(&token)
                .json(&payload)
                .send()
                .await;
            if !sent.is_ok_and(|response| response.status().is_success()) {
                tracing::warn!("owner alert was not delivered to Signals");
            }
        });
    }
}

fn attribute(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

/// One failed OTLP span named for the alert.
fn span(code: &str, subject: &str, message: &str, at: std::time::SystemTime) -> Value {
    let nanos = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
        .to_string();
    let message: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(MESSAGE_MAX)
        .collect();
    let trace = uuid::Uuid::new_v4().simple().to_string();
    let span_id = trace[..16].to_owned();
    json!({"resourceSpans": [{
        "resource": {"attributes": [attribute("service.name", SERVICE)]},
        "scopeSpans": [{"scope": {"name": "hamster.sandbox.owner"}, "spans": [{
            "traceId": trace, "spanId": span_id, "name": "service.error",
            "startTimeUnixNano": nanos, "endTimeUnixNano": nanos,
            "attributes": [
                attribute("operation", "background/sandbox_owner"),
                attribute("outcome", "platform_error"),
                attribute("error.type", "sandbox_owner"),
                attribute("error.code", code),
                attribute("owner.subject", subject),
                attribute("exception.message", &message),
            ],
            "status": {"code": 2},
        }]}],
    }]})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_alert_is_one_failed_span_with_its_code_and_a_bounded_message() {
        let long = format!("line\n{}", "x".repeat(4000));
        let payload = span(
            "workspace_image_update_held",
            "workspace:p",
            &long,
            std::time::UNIX_EPOCH,
        );
        let span = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(span["status"]["code"], 2);
        assert_eq!(span["name"], "service.error");
        let attributes = span["attributes"].as_array().unwrap();
        let value = |key: &str| {
            attributes
                .iter()
                .find(|a| a["key"] == key)
                .and_then(|a| a["value"]["stringValue"].as_str())
                .unwrap()
                .to_owned()
        };
        assert_eq!(value("error.code"), "workspace_image_update_held");
        assert_eq!(value("owner.subject"), "workspace:p");
        let message = value("exception.message");
        assert_eq!(message.chars().count(), MESSAGE_MAX);
        assert!(!message.contains('\n'));
    }

    #[tokio::test]
    async fn without_a_receiver_an_alert_sends_nothing() {
        Alerts::with_target(None).send("code", "subject", "message");
    }
}
