//! The OTLP client a service sends its own telemetry with.
//!
//! A service exports to its installation's Signals. That origin may be private HTTPS with a
//! certificate from a private CA, so [`client_from_env`] trusts the CA bundle that
//! `OTEL_EXPORTER_OTLP_CERTIFICATE` names, in this client only: the service's other
//! connections keep their own trust.
//!
//! [`spawn`] sends queued OTLP/HTTP JSON requests. A request per span, one at a time, keeps up
//! with a loopback receiver but not with a remote one: on 1 Dec 2026 Studio dropped nearly every
//! request span after its receiver moved to a private origin about a round trip away. The
//! exporter merges up to [`BATCH`] queued requests into one and keeps up to [`PARALLEL`] in
//! flight, so its throughput grows with the backlog instead of being capped by latency. The
//! queue stays bounded at [`QUEUE`]: a caller's `try_send` still drops rather than waits.
use serde_json::{Map, Value};
use std::{fmt, path::Path, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, mpsc};

/// Requests a sender can queue before `try_send` refuses.
pub const QUEUE: usize = 1024;
/// Queued requests merged into one export.
pub const BATCH: usize = 256;
/// Exports in flight at once.
pub const PARALLEL: usize = 4;
/// Names the PEM bundle of CAs the OTLP client trusts in addition to the public roots.
pub const CERTIFICATE_ENV: &str = "OTEL_EXPORTER_OTLP_CERTIFICATE";
const TIMEOUT: Duration = Duration::from_secs(5);

/// Why a client could not be built.
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// An OTLP client: no proxy, no redirects, a 5 s timeout, and the public roots plus every CA
/// in `certificate` when one is given.
pub fn client(certificate: Option<&Path>) -> Result<reqwest::Client, Error> {
    let builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT);
    let builder = match certificate {
        None => builder,
        Some(path) => {
            let pem = std::fs::read(path).map_err(|error| {
                Error(format!(
                    "telemetry certificate unreadable: {}",
                    error.kind()
                ))
            })?;
            let roots = reqwest::Certificate::from_pem_bundle(&pem)
                .map_err(|_| Error("telemetry certificate is not a PEM bundle".into()))?;
            if roots.is_empty() {
                return Err(Error("telemetry certificate holds no certificate".into()));
            }
            roots
                .into_iter()
                .fold(builder, |builder, root| builder.add_root_certificate(root))
        }
    };
    builder
        .build()
        .map_err(|_| Error("telemetry client unavailable".into()))
}

/// [`client`] with the CA bundle `OTEL_EXPORTER_OTLP_CERTIFICATE` names, if any.
pub fn client_from_env() -> Result<reqwest::Client, Error> {
    let path = std::env::var_os(CERTIFICATE_ENV).filter(|value| !value.is_empty());
    client(path.as_deref().map(Path::new))
}

/// One OTLP request holding every resource of `requests`, kind by kind
/// (`resourceSpans`, `resourceLogs`, `resourceMetrics`).
pub fn merge(requests: Vec<Value>) -> Value {
    let mut merged = Map::new();
    for request in requests {
        let Value::Object(fields) = request else {
            continue;
        };
        for (kind, resources) in fields {
            let Value::Array(resources) = resources else {
                continue;
            };
            if let Value::Array(all) = merged
                .entry(kind)
                .or_insert_with(|| Value::Array(Vec::new()))
            {
                all.extend(resources);
            }
        }
    }
    Value::Object(merged)
}

/// Starts an exporter that posts queued OTLP/HTTP JSON requests to `url` with `token`, batched
/// and with bounded concurrency. `name` labels its warnings. Must be called inside a Tokio
/// runtime.
pub fn spawn(
    client: reqwest::Client,
    url: String,
    token: String,
    name: &'static str,
) -> mpsc::Sender<Value> {
    let (send, mut receive) = mpsc::channel::<Value>(QUEUE);
    let target = Arc::new((client, url, token));
    let permits = Arc::new(Semaphore::new(PARALLEL));
    tokio::spawn(async move {
        while let Some(first) = receive.recv().await {
            let Ok(permit) = permits.clone().acquire_owned().await else {
                return;
            };
            let mut batch = vec![first];
            while batch.len() < BATCH {
                match receive.try_recv() {
                    Ok(request) => batch.push(request),
                    Err(_) => break,
                }
            }
            let target = target.clone();
            tokio::spawn(async move {
                let requests = batch.len();
                let (client, url, token) = &*target;
                let sent = client
                    .post(url)
                    .bearer_auth(token)
                    .json(&merge(batch))
                    .send()
                    .await;
                match sent {
                    Ok(response) if !response.status().is_success() => {
                        tracing::warn!(
                            exporter = name,
                            requests,
                            status = response.status().as_u16(),
                            "telemetry export failed"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(
                            exporter = name,
                            requests,
                            timeout = error.is_timeout(),
                            connect = error.is_connect(),
                            "telemetry export failed"
                        );
                    }
                    Ok(_) => {}
                }
                drop(permit);
            });
        }
    });
    send
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merging_keeps_every_resource_of_each_kind() {
        let merged = merge(vec![
            json!({"resourceSpans": [{"a": 1}]}),
            json!({"resourceSpans": [{"b": 2}, {"c": 3}]}),
            json!({"resourceLogs": [{"d": 4}]}),
            json!("not a request"),
        ]);
        assert_eq!(
            merged,
            json!({"resourceSpans": [{"a": 1}, {"b": 2}, {"c": 3}], "resourceLogs": [{"d": 4}]})
        );
    }

    #[test]
    fn a_missing_or_empty_certificate_is_refused() {
        let missing = client(Some(Path::new("/nonexistent/ca.pem"))).unwrap_err();
        assert!(missing.to_string().contains("unreadable"));
        let directory = std::env::temp_dir().join(format!("otlp-export-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let empty = directory.join("empty.pem");
        std::fs::write(&empty, "").unwrap();
        assert!(client(Some(&empty)).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn no_certificate_builds_a_public_client() {
        assert!(client(None).is_ok());
    }
}
