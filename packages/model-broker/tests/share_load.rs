//! How many replies one broker process streams at once. A measurement, run by hand:
//!
//! ```sh
//! ulimit -n 4096
//! cargo test --release --test share_load -- --ignored --nocapture
//! ```
//!
//! The published broker runs as its own process. Studio and the provider are stand-ins in
//! this process. The provider streams slowly, so every reply of a step is open at once. One
//! more workspace makes a short call each second: a busy one must not slow it down.
use axum::{
    Json, Router,
    body::{Body, Bytes},
    http::HeaderMap,
    routing::post,
};
use futures::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio_rustls::{TlsAcceptor, rustls};
use uuid::Uuid;

/// The workspace that makes a short call each second.
const QUIET: usize = 0;
/// How long the stand-in provider thinks before its first text.
const THINKS: Duration = Duration::from_millis(300);
/// Between two pieces of text: 20 a second, as a fast model writes.
const PAUSE: Duration = Duration::from_millis(50);

/// Between the starts of two calls. A hundred large requests in one millisecond use up the
/// network memory of a Mac ("No buffer space available") before they reach the broker.
const APART: Duration = Duration::from_millis(20);

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name).map_or(default, |value| value.parse().expect(name))
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Process {
    /// The process's memory in MiB and the processor seconds it used so far.
    fn usage(&self) -> (f64, f64) {
        let output = Command::new("ps")
            .args(["-o", "rss=,time=", "-p", &self.0.id().to_string()])
            .output()
            .expect("ps runs");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut fields = text.split_whitespace();
        let kib: f64 = fields.next().expect("memory").parse().expect("memory");
        let seconds = fields
            .next()
            .expect("processor time")
            .split(':')
            .fold(0.0, |sum, part| {
                sum * 60.0 + part.parse::<f64>().expect("processor time")
            });
        (kib / 1024.0, seconds)
    }
}

/// Serves Studio's three model routes with TLS, as the broker requires.
struct Tls(tokio::net::TcpListener, TlsAcceptor);
impl axum::serve::Listener for Tls {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = std::net::SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((socket, address)) = self.0.accept().await else {
                continue;
            };
            if let Ok(stream) = self.1.accept(socket).await {
                return (stream, address);
            }
        }
    }
    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// Starts the stand-in Studio and returns its address and certificate.
async fn studio(provider: String) -> (String, String) {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![made.cert.der().clone()], key)
    .unwrap();
    let claim = move |headers: HeaderMap| {
        let provider = provider.clone();
        async move {
            let sent = headers["authorization"].to_str().unwrap();
            let workspace = sent.trim_start_matches("Bearer ").trim_end_matches('.');
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            Json(json!({
                "tenant_id": workspace, "call_id": Uuid::new_v4(), "lease_id": Uuid::new_v4(),
                "organization_id": Uuid::new_v4(), "actor_id": Uuid::new_v4(),
                "conversation_id": Uuid::new_v4(), "session_id": "session",
                "invocation_id": null, "provider": "openai.chat", "model_id": "stand-in",
                "connection_id": Uuid::new_v4(), "connection_revision": 1,
                "budget_kind": "bounded_calls",
                "deadline_unix_ms": now.as_millis() as u64 + 1_500_000,
                "max_input_bytes": 2_097_152, "max_output_bytes": 16_777_216,
                "max_output_tokens": 64_000,
                "provider_credential": "stand-in-key", "provider_endpoint": provider,
            }))
        }
    };
    let routes = Router::new()
        .route("/internal/models/claim", post(claim))
        .route(
            "/internal/models/authorize",
            post(|| async { Json(json!({"authorized":true})) }),
        )
        .route(
            "/internal/models/complete",
            post(|| async { Json(json!({"settled":true})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let tls = Tls(listener, TlsAcceptor::from(Arc::new(tls)));
    tokio::spawn(async move { axum::serve(tls, routes).await.unwrap() });
    (format!("https://localhost:{port}/"), made.cert.pem())
}

/// Starts the stand-in provider. The request's `max_completion_tokens` says how many pieces it writes.
async fn provider() -> String {
    async fn reply(body: Bytes) -> ([(&'static str, &'static str); 1], Body) {
        let request: Value = serde_json::from_slice(&body).unwrap();
        let pieces = request["max_completion_tokens"].as_u64().unwrap();
        let stream = async_stream::stream! {
            tokio::time::sleep(THINKS).await;
            for _ in 0..pieces {
                // An OpenRouter event repeats about this much metadata around each piece.
                let event = json!({"id":"gen-stand-in","object":"chat.completion.chunk",
                    "model":"stand-in","provider":"stand-in","created":1_700_000_000,
                    "choices":[{"index":0,"delta":{"role":"assistant","content":"four words of text "},
                        "finish_reason":null,"native_finish_reason":null,"logprobs":null}]});
                yield Ok::<_, std::io::Error>(format!("data: {event}\n\n"));
                tokio::time::sleep(PAUSE).await;
            }
            let end = json!({"id":"gen-stand-in","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":100,"completion_tokens":pieces}});
            yield Ok(format!("data: {end}\n\ndata: [DONE]\n\n"));
        };
        (
            [("content-type", "text/event-stream")],
            Body::from_stream(stream),
        )
    }
    let routes = Router::new()
        .route("/v1/chat/completions", post(reply))
        .layer(axum::extract::DefaultBodyLimit::disable());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    format!("http://{address}/v1")
}

fn private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn ingress(workspace: usize) -> String {
    hex::encode(Sha256::digest(format!("workspace-{workspace}")))
}

async fn broker(directory: &Path, workspaces: usize) -> (Process, String) {
    let (studio, certificate) = studio(provider().await).await;
    let tenants: Vec<_> = (0..workspaces)
        .map(|workspace| {
            let id = format!("workspace-{workspace}");
            let file = directory.join(&id);
            // The stand-in Studio reads the workspace from the authority. It has 32 or more
            // characters; the dots fill it.
            private(&file, &format!("{id:.<40}"));
            json!({"tenant_id":id,"studio_url":studio,"studio_ca_pem":certificate,
                "ingress_token_sha256":hex::encode(Sha256::digest(ingress(workspace))),
                "studio_authority_file":file,"connections":[]})
        })
        .collect();
    let file = directory.join("broker.json");
    let config = json!({"google_subject":"100000000000000000000","allow_loopback_endpoints":true,
        "google_email":"fixture@local.iam.gserviceaccount.com","tenants":tenants});
    private(&file, &config.to_string());
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .unwrap()
        .port();
    let process = Command::new(env!("CARGO_BIN_EXE_system-model-broker"))
        .env_clear()
        .env("MODEL_BROKER_CONFIG_FILE", &file)
        .env("MODEL_BROKER_BIND_PORT", port.to_string())
        .env("RUST_LOG", "error")
        .stdout(Stdio::null())
        .spawn()
        .expect("the broker starts");
    let process = Process(process);
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..600 {
        if reqwest::get(format!("{base}/readyz")).await.is_ok() {
            return (process, base);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the broker never answered");
}

/// One call: how it ended and when its first text came.
async fn call(
    client: reqwest::Client,
    base: String,
    workspace: usize,
    pieces: usize,
    input: usize,
) -> (String, Option<Duration>) {
    let body = json!({"model":"stand-in","stream":true,"stream_options":{"include_usage":true},
        "max_completion_tokens":pieces,"messages":[{"role":"user","content":"a".repeat(input)}]});
    let body = body.to_string();
    let started = Instant::now();
    let sent = client
        .post(format!("{base}/openai/v1/chat/completions"))
        .bearer_auth("stand-in-permit")
        .header(
            "x-model-service-authorization",
            format!("Bearer {}", ingress(workspace)),
        )
        .header("x-model-endpoint-capable", "1")
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await;
    let response = match sent {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => return (response.status().as_u16().to_string(), None),
        Err(error) => {
            let mut cause: &dyn std::error::Error = &error;
            while let Some(deeper) = cause.source() {
                cause = deeper;
            }
            return (format!("no answer: {cause}"), None);
        }
    };
    let mut first = None;
    let mut tail = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(part) = stream.next().await {
        let Ok(part) = part else {
            return ("cut".into(), first);
        };
        first.get_or_insert_with(|| started.elapsed());
        tail.extend_from_slice(&part);
        tail.drain(..tail.len().saturating_sub(64));
    }
    let whole = tail.ends_with(b"data: [DONE]\n\n");
    (if whole { "complete" } else { "cut" }.into(), first)
}

fn milliseconds(times: &mut [Duration], percent: usize) -> u128 {
    times.sort();
    times
        .get((times.len() * percent / 100).min(times.len().saturating_sub(1)))
        .map_or(0, Duration::as_millis)
}

/// Runs `streams` replies at once, spread over the busy workspaces, and prints one line.
async fn step(
    process: &Process,
    base: &str,
    name: &str,
    streams: usize,
    busy: usize,
    input: usize,
) -> BTreeMap<String, usize> {
    let seconds = setting("SHARE_LOAD_SECONDS", 60);
    // The last call starts late; every reply lasts until then, so all are open at once.
    let length = Duration::from_secs(seconds as u64) + APART * streams as u32;
    let pieces = (length.as_millis() / PAUSE.as_millis()) as usize;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (_, before) = process.usage();
    let started = Instant::now();
    let calls: Vec<_> = (0..streams)
        .map(|at| {
            let workspace = QUIET + 1 + at % busy;
            let call = call(client.clone(), base.to_owned(), workspace, pieces, input);
            tokio::spawn(async move {
                tokio::time::sleep(APART * u32::try_from(at).expect("few calls")).await;
                call.await
            })
        })
        .collect();
    let mut quiet = Vec::new();
    let mut memory: f64 = 0.0;
    while calls.iter().any(|call| !call.is_finished()) {
        let short = call(client.clone(), base.to_owned(), QUIET, 2, 1024);
        let (ended, first) = short.await;
        assert_eq!(ended, "complete", "{name}: the quiet workspace");
        quiet.extend(first);
        memory = memory.max(process.usage().0);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let wall = started.elapsed().as_secs_f64();
    let processor = (process.usage().1 - before) / wall * 100.0;
    let mut ended = BTreeMap::new();
    let mut first = Vec::new();
    for call in calls {
        let (how, text) = call.await.unwrap();
        *ended.entry(how).or_insert(0) += 1;
        first.extend(text);
    }
    println!(
        "{}",
        json!({"step":name,"streams":streams,"workspaces":busy,"input_kib":input / 1024,
            "seconds":wall.round(),"memory_mib":memory.round(),"processor_percent":(processor * 10.0).round() / 10.0,
            "first_text_ms":{"median":milliseconds(&mut first, 50),"p95":milliseconds(&mut first, 95),"slowest":milliseconds(&mut first, 100)},
            "quiet_first_text_ms":{"median":milliseconds(&mut quiet, 50),"slowest":milliseconds(&mut quiet, 100)},
            "ended":ended})
    );
    ended
}

/// All replies of the first steps must end whole. Then one workspace asks for more than its
/// share: the calls over it are refused, and the quiet workspace goes on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement that runs for minutes"]
async fn a_broker_streams_many_replies_at_once() {
    let directory = tempfile::tempdir().unwrap();
    let busy = setting("SHARE_LOAD_WORKSPACES", 4);
    let (process, base) = broker(directory.path(), busy + 1).await;
    let (memory, _) = process.usage();
    println!("{}", json!({"step":"idle","memory_mib":memory.round()}));
    let input = setting("SHARE_LOAD_INPUT_KIB", 512) * 1024;
    let steps = std::env::var("SHARE_LOAD_STEPS").unwrap_or_else(|_| "4,50,100,200".into());
    for streams in steps.split(',').map(|step| step.parse().unwrap()) {
        let ended = step(&process, &base, "spread", streams, busy, input).await;
        assert_eq!(ended.get("complete"), Some(&streams), "{ended:?}");
    }
    let ended = step(
        &process,
        &base,
        "one workspace over its share",
        60,
        1,
        input,
    )
    .await;
    assert_eq!(ended.get("complete"), Some(&50), "{ended:?}");
    assert_eq!(ended.get("429"), Some(&10), "{ended:?}");
}
