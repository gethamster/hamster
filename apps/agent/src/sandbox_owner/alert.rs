//! Alerts for a state an operator must hear about: one error span to the installation's
//! Signals receiver, with the producer credential the owner already has.
//!
//! The owner's `tracing` events reach only standard error and its journal reaches only
//! the host, so a team workspace that gave up an image update stayed on its old image
//! without anyone hearing of it. Both deployment models give the owner the agent's
//! producer settings (`OTEL_EXPORTER_OTLP_ENDPOINT`, `SYSTEM_TELEMETRY_TOKEN_FILE`);
//! without them an alert is only journaled and logged.
//!
//! Signals opens an incident from an ERROR log, at once when it says
//! `health.status=failed` (`oss-signals` operational log detection), but never from a
//! span that is not an HTTP request. So each alert is sent twice: the span, for its
//! trace, and an ERROR log that opens the incident (1 Dec 2026: a held image update's
//! span reached Signals and no incident ever opened).
//!
//! A state nobody has to act on is a notice: one WARN log without `health.status`, which
//! Signals stores and opens nothing from.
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
                (matches!(url.scheme(), "http" | "https") && !token.is_empty())
                    .then(|| (endpoint.trim_end_matches('/').to_owned(), token))
            });
        Self::with_target(target)
    }

    pub(super) fn with_target(target: Option<(String, String)>) -> Self {
        // The shared OTLP client: 5 s timeout, no redirects, and the private Signals CA when
        // OTEL_EXPORTER_OTLP_CERTIFICATE names one.
        let http = system_otlp_export::client_from_env().unwrap_or_else(|error| {
            tracing::warn!(%error, "owner alert client falls back to the public roots");
            reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default()
        });
        Self { target, http }
    }

    /// Sends the alert without waiting for it. A failed send is logged; the caller has
    /// journaled the alert already.
    pub(super) fn send(&self, code: &str, subject: &str, message: &str) {
        self.alert(code, subject, message, None);
    }

    /// An alert about `count` things. Hosted removes the message, which names projects,
    /// and keeps the count.
    pub(super) fn send_count(&self, code: &str, subject: &str, message: &str, count: usize) {
        self.alert(code, subject, message, Some(count));
    }

    fn alert(&self, code: &str, subject: &str, message: &str, count: Option<usize>) {
        let at = std::time::SystemTime::now();
        self.post(vec![
            ("/v1/traces", span(code, subject, message, at)),
            (
                "/v1/logs",
                log(Level::Failed, code, subject, message, count, at),
            ),
        ]);
    }

    /// Records `count` things nobody has to act on. It opens no incident.
    pub(super) fn notice(&self, code: &str, subject: &str, message: &str, count: usize) {
        let at = std::time::SystemTime::now();
        let record = log(Level::Notice, code, subject, message, Some(count), at);
        self.post(vec![("/v1/logs", record)]);
    }

    fn post(&self, sends: Vec<(&'static str, Value)>) {
        let Some((endpoint, token)) = self.target.clone() else {
            return;
        };
        let http = self.http.clone();
        tokio::spawn(async move {
            for (path, payload) in sends {
                let url = format!("{endpoint}{path}");
                let sent = http
                    .post(&url)
                    .bearer_auth(&token)
                    .json(&payload)
                    .send()
                    .await;
                if !sent.is_ok_and(|response| response.status().is_success()) {
                    tracing::warn!(url, "owner alert was not delivered to Signals");
                }
            }
        });
    }
}

fn attribute(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

/// This owner's source commit, read once: a replaced executable must not lend its own.
fn revision() -> Option<&'static str> {
    static REVISION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    REVISION
        .get_or_init(|| system_service_lifecycle::version::source_commit(option_env!("GIT_SHA")))
        .as_deref()
}

fn resource(revision: Option<&str>) -> Value {
    let mut attributes = vec![attribute("service.name", SERVICE)];
    attributes.extend(revision.map(|revision| attribute("source.revision", revision)));
    json!({ "attributes": attributes })
}

fn nanos(at: std::time::SystemTime) -> String {
    at.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
        .to_string()
}

fn bounded(message: &str) -> String {
    message
        .chars()
        .filter(|c| !c.is_control())
        .take(MESSAGE_MAX)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    /// Signals opens an incident at once.
    Failed,
    /// Signals stores it and opens nothing.
    Notice,
}

/// One log record: for an alert an ERROR marked `health.status=failed`, so that Signals
/// opens an incident at once, and for a notice a WARN without it. `exception.type` names
/// the kind, which keeps each apart.
fn log(
    level: Level,
    code: &str,
    subject: &str,
    message: &str,
    count: Option<usize>,
    at: std::time::SystemTime,
) -> Value {
    let nanos = nanos(at);
    let (number, severity, health) = match level {
        Level::Failed => (17, "ERROR", Some(attribute("health.status", "failed"))),
        Level::Notice => (13, "WARN", None),
    };
    // OTLP JSON writes a whole number as a decimal string.
    let count = count
        .map(|count| json!({"key": "affected.count", "value": {"intValue": count.to_string()}}));
    let attributes: Vec<Value> = health
        .into_iter()
        .chain([
            attribute("error.code", code),
            attribute("exception.type", code),
            attribute("owner.subject", subject),
        ])
        .chain(count)
        .collect();
    json!({"resourceLogs": [{
        "resource": resource(revision()),
        "scopeLogs": [{"scope": {"name": "hamster.sandbox.owner"}, "logRecords": [{
            "timeUnixNano": nanos, "observedTimeUnixNano": nanos,
            "severityNumber": number, "severityText": severity,
            "body": {"stringValue": bounded(message)},
            "attributes": attributes,
        }]}],
    }]})
}

/// One failed OTLP span named for the alert.
fn span(code: &str, subject: &str, message: &str, at: std::time::SystemTime) -> Value {
    let nanos = nanos(at);
    let message = bounded(message);
    let trace = uuid::Uuid::new_v4().simple().to_string();
    let span_id = trace[..16].to_owned();
    json!({"resourceSpans": [{
        "resource": resource(revision()),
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

    #[test]
    fn an_alert_is_an_error_log_signals_opens_an_incident_from_at_once() {
        let payload = log(
            Level::Failed,
            "workspace_image_update_held",
            "workspace:p",
            &format!("line\n{}", "x".repeat(4000)),
            None,
            std::time::UNIX_EPOCH,
        );
        let record = &payload["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        // oss-signals operational log detection: SeverityText ERROR opens a
        // service.error incident; health.status=failed opens it immediately.
        assert_eq!(record["severityText"], "ERROR");
        assert_eq!(record["severityNumber"], 17);
        let attributes = record["attributes"].as_array().unwrap();
        let value = |key: &str| {
            attributes
                .iter()
                .find(|a| a["key"] == key)
                .and_then(|a| a["value"]["stringValue"].as_str())
                .unwrap()
                .to_owned()
        };
        assert_eq!(value("health.status"), "failed");
        assert_eq!(value("error.code"), "workspace_image_update_held");
        assert_eq!(value("exception.type"), "workspace_image_update_held");
        let body = record["body"]["stringValue"].as_str().unwrap();
        assert_eq!(body.chars().count(), MESSAGE_MAX);
        assert_eq!(
            payload["resourceLogs"][0]["resource"]["attributes"][0]["value"]["stringValue"],
            SERVICE
        );
    }

    #[test]
    fn an_alert_names_the_owners_release_only_when_it_is_known() {
        let known = resource(Some("abc"));
        assert_eq!(known["attributes"][1], attribute("source.revision", "abc"));
        assert_eq!(resource(None)["attributes"].as_array().unwrap().len(), 1);
    }

    /// The hosted forwarder accepts exactly these shapes (`oss-sre` telemetry-forwarder).
    #[test]
    fn a_notice_opens_no_incident_and_both_kinds_carry_their_count() {
        let record = |level| {
            let at = std::time::UNIX_EPOCH;
            let payload = log(level, "kind", "installation", "401 disks", Some(401), at);
            payload["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].clone()
        };
        let common = [
            attribute("error.code", "kind"),
            attribute("exception.type", "kind"),
            attribute("owner.subject", "installation"),
            json!({"key": "affected.count", "value": {"intValue": "401"}}),
        ];
        let notice = record(Level::Notice);
        assert_eq!(notice["severityText"], "WARN");
        assert_eq!(notice["severityNumber"], 13);
        assert_eq!(notice["attributes"], json!(common));
        let alert = record(Level::Failed);
        assert_eq!(alert["severityText"], "ERROR");
        let mut attributes = vec![attribute("health.status", "failed")];
        attributes.extend(common);
        assert_eq!(alert["attributes"], json!(attributes));
    }

    #[tokio::test]
    async fn an_alert_reaches_both_the_trace_and_the_log_receiver() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers};
        let signals = MockServer::start().await;
        for route in ["/v1/traces", "/v1/logs"] {
            Mock::given(matchers::method("POST"))
                .and(matchers::path(route))
                .and(matchers::header("authorization", "Bearer token"))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&signals)
                .await;
        }
        Alerts::with_target(Some((signals.uri(), "token".into()))).send(
            "workspace_not_ready",
            "workspace:p",
            "no ready sandbox",
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while signals.received_requests().await.unwrap().len() < 2 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        signals.verify().await;
    }

    #[tokio::test]
    async fn without_a_receiver_an_alert_sends_nothing() {
        Alerts::with_target(None).send("code", "subject", "message");
    }
}
