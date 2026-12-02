//! The exporter against a receiver like a private Signals origin: HTTPS with a private CA and
//! a round trip of added latency on every request.
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

const LATENCY: Duration = Duration::from_millis(250);

struct Receiver {
    url: String,
    ca: PathBuf,
    spans: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    /// While set, the receiver accepts connections but reads no request: a hung Signals.
    held: Arc<std::sync::atomic::AtomicBool>,
}

/// An HTTPS/1.1 receiver whose certificate a private CA issued; it answers every request
/// after `LATENCY` and counts the spans it was sent.
async fn receiver(name: &str) -> Receiver {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf = rcgen::CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    let directory = std::env::temp_dir().join(format!("otlp-export-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let ca_path = directory.join("ca.pem");
    std::fs::write(&ca_path, ca.pem()).unwrap();

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let spans = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (counted_spans, counted_requests, hold) = (spans.clone(), requests.clone(), held.clone());
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let (spans, requests, hold) = (
                counted_spans.clone(),
                counted_requests.clone(),
                hold.clone(),
            );
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut stream = BufReader::new(stream);
                loop {
                    while hold.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    let mut length = 0usize;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if let Some((key, value)) = line.split_once(':')
                            && key.eq_ignore_ascii_case("content-length")
                        {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).await.unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    tokio::time::sleep(LATENCY).await;
                    let count: usize = body["resourceSpans"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .flat_map(|resource| resource["scopeSpans"].as_array().unwrap())
                        .map(|scope| scope["spans"].as_array().unwrap().len())
                        .sum();
                    spans.fetch_add(count, Ordering::SeqCst);
                    requests.fetch_add(1, Ordering::SeqCst);
                    let reply = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
                    if stream.get_mut().write_all(reply).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Receiver {
        url: format!("https://localhost:{port}/v1/traces"),
        ca: ca_path,
        spans,
        requests,
        held,
    }
}

fn span(index: usize) -> Value {
    json!({"resourceSpans": [{"resource": {"attributes": []}, "scopeSpans": [{"scope": {"name": "test"}, "spans": [{
        "traceId": format!("{index:032x}"), "spanId": format!("{index:016x}"), "name": "request",
        "startTimeUnixNano": "1", "endTimeUnixNano": "2"
    }]}]}]})
}

async fn wait_for(count: &AtomicUsize, expected: usize, within: Duration) {
    let deadline = tokio::time::Instant::now() + within;
    while count.load(Ordering::SeqCst) < expected && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn twenty_spans_a_second_over_tls_with_latency_drop_nothing() {
    let receiver = receiver("steady").await;
    let client = system_otlp_export::client(Some(&receiver.ca)).unwrap();
    let send = system_otlp_export::spawn(client, receiver.url.clone(), "t".repeat(43), "test");
    let total = 120;
    let mut dropped = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    for index in 0..total {
        tick.tick().await;
        if send.try_send(span(index)).is_err() {
            dropped += 1;
        }
    }
    wait_for(&receiver.spans, total, Duration::from_secs(5)).await;
    assert_eq!(dropped, 0);
    assert_eq!(receiver.spans.load(Ordering::SeqCst), total);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_queue_at_once_is_delivered_in_batches() {
    let receiver = receiver("burst").await;
    let client = system_otlp_export::client(Some(&receiver.ca)).unwrap();
    let send = system_otlp_export::spawn(client, receiver.url.clone(), "t".repeat(43), "test");
    let total = system_otlp_export::QUEUE;
    let dropped = (0..total)
        .filter(|index| send.try_send(span(*index)).is_err())
        .count();
    wait_for(&receiver.spans, total, Duration::from_secs(5)).await;
    assert_eq!(dropped, 0);
    assert_eq!(receiver.spans.load(Ordering::SeqCst), total);
    // One request per span at 250 ms would take over four minutes.
    assert!(
        receiver.requests.load(Ordering::SeqCst) <= total / 64,
        "{} requests",
        receiver.requests.load(Ordering::SeqCst)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_private_ca_nothing_is_delivered() {
    let receiver = receiver("untrusted").await;
    let client = system_otlp_export::client(None).unwrap();
    let send = system_otlp_export::spawn(client, receiver.url.clone(), "t".repeat(43), "test");
    send.try_send(span(0)).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(receiver.spans.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hung_receiver_loses_no_request_without_counting_it() {
    let receiver = receiver("hung").await;
    let client = system_otlp_export::client(Some(&receiver.ca)).unwrap();
    let exporter = system_otlp_export::spawn(client, receiver.url.clone(), "t".repeat(43), "test");
    receiver.held.store(true, Ordering::SeqCst);
    // A burst past the queue while Signals hangs, then 20 a second through the timeouts.
    let mut sent = 0;
    for index in 0..3000 {
        let _ = exporter.try_send(span(index));
        sent += 1;
    }
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    for index in 3000..3140 {
        tick.tick().await;
        let _ = exporter.try_send(span(index));
        sent += 1;
    }
    receiver.held.store(false, Ordering::SeqCst);
    for index in 3140..3240 {
        tick.tick().await;
        let _ = exporter.try_send(span(index));
        sent += 1;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let totals = exporter.totals();
        if totals.exported + totals.failed + totals.dropped == sent
            || tokio::time::Instant::now() > deadline
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let totals = exporter.totals();
    assert_eq!(
        totals.exported + totals.failed + totals.dropped,
        sent,
        "{totals:?}"
    );
    assert!(totals.dropped > 0 && totals.failed > 0, "{totals:?}");
    // A request that timed out may still reach a receiver that wakes up later; none is lost
    // without being counted.
    let received = receiver.spans.load(Ordering::SeqCst) as u64;
    assert!(
        received >= totals.exported && received <= totals.exported + totals.failed,
        "{received} {totals:?}"
    );
    // Once Signals answers again, new requests are delivered.
    assert!(totals.exported >= 100, "{totals:?}");
}
