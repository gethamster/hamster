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
use std::{
    fmt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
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

/// The bearer token in an `OTEL_EXPORTER_OTLP_HEADERS` value
/// (`Authorization=Bearer%20<token>`, comma-separated `key=value` pairs, values
/// percent-encoded), without its `Bearer ` prefix. `None` when no usable `Authorization`
/// pair is present, or the token is not visible ASCII. Other pairs are dropped: Signals
/// needs only the bearer token.
pub fn authorization(headers: &str) -> Option<String> {
    let value = headers.split(',').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("authorization")
            .then(|| percent_decode(value.trim()))?
    })?;
    let value = value.trim();
    let token = match value.split_once(' ') {
        Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => token.trim(),
        _ if value.eq_ignore_ascii_case("bearer") => "",
        _ => value,
    };
    (!token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| token.to_owned())
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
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

/// Requests an exporter has handled since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Delivered: the receiver answered with success.
    pub exported: u64,
    /// Sent but refused, unanswered within the timeout, or unreachable.
    pub failed: u64,
    /// Refused by a full queue before they were sent.
    pub dropped: u64,
}

#[derive(Default)]
struct Counts {
    exported: AtomicU64,
    failed: AtomicU64,
    dropped: AtomicU64,
}

impl Counts {
    fn totals(&self) -> Totals {
        Totals {
            exported: self.exported.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
        }
    }
}

/// A started exporter. Cloning shares it.
#[derive(Clone)]
pub struct Exporter {
    sender: mpsc::Sender<Value>,
    counts: Arc<Counts>,
}

impl Exporter {
    /// Queues one OTLP request without waiting. A full queue refuses it, and counts it dropped.
    pub fn try_send(&self, request: Value) -> Result<(), mpsc::error::TrySendError<Value>> {
        self.sender.try_send(request).inspect_err(|_| {
            self.counts.dropped.fetch_add(1, Ordering::Relaxed);
        })
    }

    /// An exporter whose requests go to `sender`, such as a test's own channel; nothing is
    /// posted, and only drops are counted.
    pub fn from_channel(sender: mpsc::Sender<Value>) -> Self {
        Self {
            sender,
            counts: Arc::default(),
        }
    }

    /// What the exporter has handled so far.
    pub fn totals(&self) -> Totals {
        self.counts.totals()
    }
}

/// Starts an exporter that posts queued OTLP/HTTP JSON requests to `url` with `token`, batched
/// and with bounded concurrency. It logs one summary per [`SUMMARY`] in which a request failed
/// or was dropped, with the counts, labelled `name`. Must be called inside a Tokio runtime.
pub fn spawn(client: reqwest::Client, url: String, token: String, name: &'static str) -> Exporter {
    let (send, mut receive) = mpsc::channel::<Value>(QUEUE);
    let counts = Arc::new(Counts::default());
    let target = Arc::new((client, url, token));
    let permits = Arc::new(Semaphore::new(PARALLEL));
    let dispatch_counts = counts.clone();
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
            let (target, counts) = (target.clone(), dispatch_counts.clone());
            tokio::spawn(async move {
                let requests = batch.len() as u64;
                let (client, url, token) = &*target;
                let sent = client
                    .post(url)
                    .bearer_auth(token)
                    .json(&merge(batch))
                    .send()
                    .await;
                let outcome = match sent {
                    Ok(response) if response.status().is_success() => &counts.exported,
                    _ => &counts.failed,
                };
                outcome.fetch_add(requests, Ordering::Relaxed);
                drop(permit);
            });
        }
    });
    tokio::spawn(summarize(Arc::downgrade(&counts), name));
    Exporter {
        sender: send,
        counts,
    }
}

/// How often an exporter that failed or dropped requests says so.
pub const SUMMARY: Duration = Duration::from_secs(10);

async fn summarize(counts: std::sync::Weak<Counts>, name: &'static str) {
    let mut last = Totals::default();
    let mut tick = tokio::time::interval(SUMMARY);
    tick.tick().await;
    loop {
        tick.tick().await;
        let Some(counts) = counts.upgrade() else {
            return;
        };
        let now = counts.totals();
        let (failed, dropped) = (now.failed - last.failed, now.dropped - last.dropped);
        if failed > 0 || dropped > 0 {
            tracing::warn!(
                exporter = name,
                exported = now.exported - last.exported,
                failed,
                dropped,
                "telemetry requests failed or were dropped"
            );
        }
        last = now;
    }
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
    fn the_authorization_header_yields_the_bare_token() {
        for headers in [
            "Authorization=Bearer%20abc_DEF-123",
            "x-other=1, authorization = bearer abc_DEF-123 ",
            "AUTHORIZATION=abc_DEF-123",
        ] {
            assert_eq!(authorization(headers).as_deref(), Some("abc_DEF-123"));
        }
        for headers in [
            "",
            "x-other=1",
            "Authorization=",
            "Authorization=Bearer%20",
            "Authorization=%zz",
            "Authorization=Bearer%20t%C3%A9st",
        ] {
            assert_eq!(authorization(headers), None, "{headers}");
        }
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
