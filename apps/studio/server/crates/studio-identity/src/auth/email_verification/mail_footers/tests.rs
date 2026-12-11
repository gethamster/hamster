use super::fill_missing_with;
use crate::auth::identity::{IdentityConfig, ZitadelClient};
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::pending;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const TYPES: [&str; 6] = [
    "passwordreset",
    "invite_user",
    "verifyemail",
    "init",
    "verifyemailotp",
    "passwordless_registration",
];
const SCRIPTED_FAILURE: &str = "verifyemail/de";

#[derive(Default)]
struct Texts {
    current: BTreeMap<String, Value>,
    writes: BTreeMap<String, Value>,
    write_attempts: usize,
}

struct Provider {
    mail: (StatusCode, Value),
    first_mail_status: Option<StatusCode>,
    mail_reads: AtomicUsize,
    first_pair_write: Option<PairFault>,
    stalled: Notify,
    texts: Mutex<Texts>,
    languages: Vec<&'static str>,
    pair_delay: std::time::Duration,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

#[derive(Clone, Copy)]
enum PairFault {
    Refuse,
    Stall,
}

impl PairFault {
    async fn reply(self, stalled: &Notify) -> (StatusCode, Json<Value>) {
        if matches!(self, Self::Stall) {
            stalled.notify_one();
            return pending().await;
        }
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})))
    }
}

async fn fill_missing(client: &ZitadelClient) {
    fill_missing_with(client, async |_| {}, async || pending::<()>().await).await;
}

async fn reply(
    State(provider): State<Arc<Provider>>,
    request: Request<Body>,
) -> (StatusCode, Json<Value>) {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    if path == "/admin/v1/email" {
        if provider.mail_reads.fetch_add(1, Ordering::Relaxed) == 0
            && let Some(status) = provider.first_mail_status
        {
            return (status, Json(json!({})));
        }
        return (provider.mail.0, Json(provider.mail.1.clone()));
    }
    if path == "/admin/v1/languages" {
        return (
            StatusCode::OK,
            Json(json!({"languages": provider.languages})),
        );
    }
    if path.starts_with("/admin/v1/text/default/message/") {
        return (
            StatusCode::OK,
            Json(json!({"customText":{"subject":"Stock", "title":"Stock title"}})),
        );
    }
    let Some(pair) = path.strip_prefix("/admin/v1/text/message/") else {
        return (StatusCode::NOT_FOUND, Json(json!({})));
    };
    if parts.method == Method::PUT {
        let bytes = to_bytes(body, 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        let first_write = {
            let mut texts = provider.texts.lock().unwrap();
            texts.write_attempts += 1;
            texts
                .writes
                .insert(pair.to_owned(), value.clone())
                .is_none()
        };
        if first_write
            && pair == SCRIPTED_FAILURE
            && let Some(fault) = provider.first_pair_write
        {
            return fault.reply(&provider.stalled).await;
        }
        let mut texts = provider.texts.lock().unwrap();
        texts.current.insert(pair.to_owned(), value);
        return (StatusCode::OK, Json(json!({})));
    }
    if !provider.pair_delay.is_zero() {
        let current = provider.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        provider.max_in_flight.fetch_max(current, Ordering::SeqCst);
        tokio::time::sleep(provider.pair_delay).await;
        provider.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
    let texts = provider.texts.lock().unwrap();
    let current = texts.current.get(pair).cloned().unwrap_or_else(
        || json!({"subject":"Stock", "title":"Stock title", "details":{"sequence":"1"}}),
    );
    (StatusCode::OK, Json(json!({"customText":current})))
}

async fn fixture(
    provider: Arc<Provider>,
    test: impl AsyncFnOnce(&ZitadelClient),
) -> anyhow::Result<()> {
    let app = Router::new().fallback(reply).with_state(provider);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut credential = tempfile::NamedTempFile::new()?;
    writeln!(credential, "disposable-provider-fixture-service-token")?;
    let client = ZitadelClient::new(IdentityConfig {
        api_url: origin.clone(),
        issuer: origin,
        service_token_file: credential.path().into(),
        service_key_file: None,
        client_id: "fixture-client".into(),
        client_secret_file: None,
        org_id: "fixture-org".into(),
        project_id: String::new(),
        hosted: false,
        bootstrap_subject: None,
        setup_token_file: None,
    })?;
    test(&client).await;
    server.abort();
    Ok(())
}

fn provider(kind: &str, status: StatusCode) -> Arc<Provider> {
    Arc::new(Provider {
        mail: (
            status,
            json!({"config":{"state":"EMAIL_PROVIDER_ACTIVE", kind:{}}}),
        ),
        first_mail_status: None,
        mail_reads: AtomicUsize::new(0),
        first_pair_write: None,
        stalled: Notify::new(),
        texts: Mutex::default(),
        languages: vec!["en", "de"],
        pair_delay: std::time::Duration::ZERO,
        in_flight: AtomicUsize::new(0),
        max_in_flight: AtomicUsize::new(0),
    })
}

fn assert_writes(writes: &BTreeMap<String, Value>) {
    for pair in TYPES
        .map(|kind| [format!("{kind}/en"), format!("{kind}/de")])
        .into_iter()
        .flatten()
    {
        let expected = match pair.as_str() {
            "init/en" | "init/de" => None,
            "passwordreset/en" => Some(json!({"subject":"Custom","footerText":" "})),
            _ => Some(json!({"footerText":" "})),
        };
        assert_eq!(writes.get(&pair), expected.as_ref(), "{pair}");
    }
}

#[tokio::test]
async fn footer_writes_preserve_overrides() -> anyhow::Result<()> {
    let provider = provider("http", StatusCode::OK);
    {
        let mut texts = provider.texts.lock().unwrap();
        texts.current.insert(
            "passwordreset/en".into(),
            json!({"subject":"Custom", "title":"Stock title"}),
        );
        texts
            .current
            .insert("init/en".into(), json!({"footerText":"Custom footer"}));
        texts
            .current
            .insert("init/de".into(), json!({"footerText":" "}));
    }
    fixture(provider.clone(), async |client| {
        fill_missing(client).await;
        {
            let mut texts = provider.texts.lock().unwrap();
            assert_writes(&texts.writes);
            texts.writes.clear();
        }
        fill_missing(client).await;
        assert!(provider.texts.lock().unwrap().writes.is_empty());
    })
    .await
}

#[tokio::test]
async fn footer_writes_require_http_mail() -> anyhow::Result<()> {
    for (kind, status) in [
        ("smtp", StatusCode::OK),
        ("http", StatusCode::NOT_FOUND),
        ("http", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let provider = provider(kind, status);
        fixture(provider.clone(), async |client| {
            fill_missing(client).await;
            let texts = provider.texts.lock().unwrap();
            assert!(texts.writes.is_empty());
            if kind == "smtp" {
                assert_eq!(provider.mail_reads.load(Ordering::Relaxed), 1);
            }
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn footer_retries_provider_discovery() -> anyhow::Result<()> {
    for status in [StatusCode::SERVICE_UNAVAILABLE, StatusCode::NOT_FOUND] {
        let mut provider = provider("http", StatusCode::OK);
        Arc::get_mut(&mut provider).unwrap().first_mail_status = Some(status);
        fixture(provider.clone(), async |client| {
            fill_missing_with(
                client,
                async |delay| assert_eq!(delay.as_secs(), 5),
                async || pending::<()>().await,
            )
            .await;
        })
        .await?;
        let reads = provider.mail_reads.load(Ordering::Relaxed);
        let set = provider.texts.lock().unwrap().current.len();
        assert_eq!((reads, set), (2, 12));
    }
    Ok(())
}

#[tokio::test]
async fn footer_retries_a_failed_pair() -> anyhow::Result<()> {
    let mut provider = provider("http", StatusCode::OK);
    Arc::get_mut(&mut provider).unwrap().first_pair_write = Some(PairFault::Refuse);
    fixture(provider.clone(), fill_missing).await?;
    assert_all_pairs_recovered(&provider);
    Ok(())
}

#[tokio::test]
async fn footer_resumes_after_a_pass_deadline() -> anyhow::Result<()> {
    let mut provider = provider("http", StatusCode::OK);
    Arc::get_mut(&mut provider).unwrap().first_pair_write = Some(PairFault::Stall);
    fixture(provider.clone(), async |client| {
        fill_missing_with(
            client,
            async |delay| assert_eq!(delay.as_secs(), 5),
            async || provider.stalled.notified().await,
        )
        .await;
        assert_all_pairs_recovered(&provider);
    })
    .await
}

fn assert_all_pairs_recovered(provider: &Provider) {
    assert_eq!(provider.mail_reads.load(Ordering::Relaxed), 2);
    let texts = provider.texts.lock().unwrap();
    assert_eq!(texts.current.len(), 12);
    assert_eq!(texts.write_attempts, 13);
}

#[tokio::test]
async fn stock_text_gets_only_a_footer() -> anyhow::Result<()> {
    let provider = provider("http", StatusCode::OK);
    fixture(provider.clone(), async |client| {
        fill_missing(client).await;
        let texts = provider.texts.lock().unwrap();
        let footer_only = json!({"footerText":" "});
        assert_eq!(texts.writes.len(), 12);
        assert!(texts.writes.values().all(|body| *body == footer_only));
    })
    .await
}

#[tokio::test]
async fn reconciliation_bounds_concurrency_to_eight() -> anyhow::Result<()> {
    let mut provider = provider("http", StatusCode::OK);
    {
        let p = Arc::get_mut(&mut provider).unwrap();
        p.languages = vec!["en", "de", "fr", "es"];
        p.pair_delay = std::time::Duration::from_millis(30);
    }
    fixture(provider.clone(), async |client| {
        fill_missing(client).await;
        let max_in_flight = provider.max_in_flight.load(Ordering::SeqCst);
        assert!(
            max_in_flight > 1 && max_in_flight <= 8,
            "expected bounded concurrency in 2..=8, got {max_in_flight}"
        );
        assert_eq!(provider.texts.lock().unwrap().writes.len(), 24);
    })
    .await
}
