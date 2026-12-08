//! Signed Slack ingress replay against PostgreSQL and a local Slack HTTP endpoint.
use super::*;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_slack_mention_receipt_does_not_wait_for_chief() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _guard = super::super::slack::api::SLACK_API_URL_LOCK.lock().await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let app = Router::new().route(
        "/reactions.add",
        post(move |body: String| {
            let recorded = recorded.clone();
            async move {
                let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                recorded.lock().unwrap().push(fields);
                Json(json!({"ok": true}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let dir = std::env::temp_dir().join(format!("slack-receipt-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let cli = dir.join("gcloud");
    std::fs::write(&cli, "#!/bin/sh\nprintf 'slack-receipt-test-secret'\n")?;
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;
    let settings = [
        ("STUDIO_SLACK_API_URL", format!("http://{address}")),
        ("STUDIO_PROJECT_SECRETS_GCLOUD", cli.display().to_string()),
        (
            "STUDIO_PROJECT_SECRETS_PROJECT",
            "slack-receipt-test".into(),
        ),
    ];
    let previous: Vec<_> = settings
        .iter()
        .map(|(key, _)| (*key, std::env::var(key).ok()))
        .collect();
    // SAFETY: the Slack test lock serializes the local API and credential fixture settings.
    unsafe {
        for (key, value) in &settings {
            std::env::set_var(key, value);
        }
    }
    let result = studio_db::test_util::isolated("slack_receipt", move |pool| async move {
        let state = super::super::thread_list::tests::test_state(pool.clone()).await;
        let (org, install) = super::super::worker::tests::install(&pool).await?;
        let reference = format!("system-project-{install}-{}", Uuid::new_v4());
        sqlx::query(
            "UPDATE chat_installs SET token_reference=$2,verification_reference=$2 WHERE id=$1",
        )
        .bind(install)
        .bind(reference)
        .execute(&pool)
        .await?;
        // No chat worker or Chief runs: ingress must acknowledge a mention independently.
        for (id, ts, parent) in [
            ("first", "100.1", None),
            ("followup", "101.1", Some("100.1")),
        ] {
            let body = serde_json::to_vec(&json!({"type":"event_callback", "event_id":id,
                "event":{"type":"app_mention", "user":"UEYAL", "channel":"CPLATFORM",
                    "ts":ts, "thread_ts":parent, "text":"<@UBOT> OpenAI-compatible endpoints?"}}))?;
            let stamp = chrono::Utc::now().timestamp().to_string();
            let mut signed = format!("v0:{stamp}:").into_bytes();
            signed.extend_from_slice(&body);
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"slack-receipt-test-secret");
            let signature = format!(
                "v0={}",
                hex::encode(ring::hmac::sign(&key, &signed).as_ref())
            );
            let headers = HeaderMap::from_iter([
                (
                    axum::http::header::HeaderName::from_static("x-slack-request-timestamp"),
                    stamp.parse()?,
                ),
                (
                    axum::http::header::HeaderName::from_static("x-slack-signature"),
                    signature.parse()?,
                ),
            ]);
            let start = Instant::now();
            assert_eq!(
                handle(&state, Provider::Slack, org, &headers, &body)
                    .await?
                    .status(),
                StatusCode::OK
            );
            let received = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if calls
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|call| call.get("timestamp").map(String::as_str) == Some(ts))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            println!(
                "replay {id}: webhook=200 reaction_received={} elapsed_ms={} Chief=not_started",
                received.is_ok(),
                start.elapsed().as_millis()
            );
            anyhow::ensure!(
                received.is_ok(),
                "Slack mention must receive eyes while Chief is unavailable"
            );
            let call = calls.lock().unwrap().last().unwrap().clone();
            println!("reactions.add: {}", serde_json::to_string(&call)?);
            assert_eq!(call.get("channel").map(String::as_str), Some("CPLATFORM"));
            assert_eq!(call.get("name").map(String::as_str), Some("eyes"));
            // Slack retries the callback, but durable work is queued only once.
            assert_eq!(
                handle(&state, Provider::Slack, org, &headers, &body)
                    .await?
                    .status(),
                StatusCode::OK
            );
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM chat_events WHERE install_id=$1 AND event_id=$2",
            )
            .bind(install)
            .bind(id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 1);
            let queued: String = sqlx::query_scalar(
                "SELECT state FROM chat_events WHERE install_id=$1 AND event_id=$2",
            )
            .bind(install)
            .bind(id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                queued, "queued",
                "the receipt does not start or consume the ask"
            );
        }
        Ok(())
    })
    .await;
    server.abort();
    // SAFETY: all fixture work has finished, and the Slack test lock is still held.
    unsafe {
        for (key, value) in previous {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
    std::fs::remove_dir_all(dir)?;
    result
}
