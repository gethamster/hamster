//! Wire details OpenAI's MCP Events guide asks for: occurrence timestamps, the verification
//! cache, categorized callback errors, `refreshBefore` at the granted expiry and dual signing
//! while a secret rotates.
use super::tests::{listen, member, state_for, sweep_and_settle, work};
use super::*;
use axum::{Json, Router, extract::State, http::HeaderMap, http::StatusCode, routing::post};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use sqlx::PgPool;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

type Events = Arc<Mutex<Vec<(HeaderMap, Value, Vec<u8>)>>>;

fn secret(byte: u8) -> String {
    format!("whsec_{}", STANDARD.encode([byte; 32]))
}

fn params(event: &str, url: &str, secret: &str) -> Value {
    json!({"name": event, "arguments": {}, "delivery": {"mode": "webhook", "url": url, "secret": secret}})
}

/// A callback that echoes challenges, counting them, and records every event.
#[derive(Clone, Default)]
struct Receiver {
    challenges: Arc<AtomicUsize>,
    events: Events,
}

async fn receive(
    State(receiver): State<Receiver>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> Json<Value> {
    let body: Value = serde_json::from_slice(&raw).unwrap_or_default();
    if body["type"] == "verification" {
        receiver.challenges.fetch_add(1, Ordering::SeqCst);
        return Json(json!({"challenge": body["challenge"]}));
    }
    receiver
        .events
        .lock()
        .unwrap()
        .push((headers, body, raw.to_vec()));
    Json(json!({}))
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/hook")
}

async fn receiver() -> (String, Receiver) {
    let receiver = Receiver::default();
    let app = Router::new()
        .route("/hook", post(receive))
        .with_state(receiver.clone());
    (serve(app).await, receiver)
}

/// Wait for the receiver to hold `count` events.
async fn events(receiver: &Receiver, count: usize) -> Vec<(HeaderMap, Value, Vec<u8>)> {
    for _ in 0..100 {
        if receiver.events.lock().unwrap().len() >= count {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    receiver.events.lock().unwrap().clone()
}

/// Standard Webhooks verification: any `v1,` signature in the space-separated header matches.
fn signed_by(secret: &str, headers: &HeaderMap, raw: &[u8]) -> bool {
    let key = STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap())
        .unwrap();
    let id = headers["webhook-id"].to_str().unwrap();
    let timestamp = headers["webhook-timestamp"].to_str().unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&key).unwrap();
    mac.update(format!("{id}.{timestamp}.").as_bytes());
    mac.update(raw);
    let expected = format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()));
    headers["webhook-signature"]
        .to_str()
        .unwrap()
        .split(' ')
        .any(|signature| signature == expected)
}

/// Move the thread's stored team work to `state`, as of `ago` seconds back; returns that time.
async fn step(
    pool: &PgPool,
    thread: Uuid,
    state: &str,
    ago: i32,
) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    Ok(sqlx::query_scalar("UPDATE team_work SET state=$2,updated_at=now()-make_interval(secs=>$3) WHERE thread_id=$1 RETURNING updated_at")
        .bind(thread).bind(state).bind(f64::from(ago)).fetch_one(pool).await?)
}

#[tokio::test]
async fn callback_failures_report_only_documented_reasons() -> anyhow::Result<()> {
    // No database: the verification cache read fails fast and every callback is challenged.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://localhost/unused")?;
    let state = state_for(pool).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: Uuid::new_v4(),
        org_id: Uuid::new_v4(),
        project_id: Uuid::new_v4(),
        client_id: "other".into(),
    };
    let answering = |status: u16| {
        serve(Router::new().route(
            "/hook",
            post(move || async move { StatusCode::from_u16(status).unwrap() }),
        ))
    };
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        format!("http://{}/hook", listener.local_addr()?)
    };
    let (silent, _) = listen(false).await;
    let loopback = Sender::loopback();
    let production = Sender::default();
    let cases = [
        (answering(404).await, &loopback, "http_4xx"),
        (answering(410).await, &loopback, "http_4xx"),
        (answering(503).await, &loopback, "http_5xx"),
        (answering(307).await, &loopback, "challenge_failed"),
        (silent, &loopback, "challenge_failed"),
        (closed, &loopback, "connection_refused"),
        // Studio refuses a non-public address before connecting; reported as refused.
        (
            "https://10.0.0.8/hook".to_owned(),
            &production,
            "connection_refused",
        ),
    ];
    for (url, sender, reason) in cases {
        let error = subscribe(
            &state,
            &grant,
            &params(THREAD_UPDATED, &url, &secret(1)),
            sender,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode(CALLBACK_ENDPOINT_ERROR), "{url}");
        assert_eq!(error.data, Some(json!({"reason": reason})), "{url}");
        // A fixed message: no status, address or transport text from the attempt.
        assert_eq!(error.message, CallbackReason::of_name(reason).describe().1);
        for leaked in [
            "404",
            "410",
            "503",
            "307",
            "127.0.0.1",
            "10.0.0.8",
            "non-public",
        ] {
            assert!(!error.message.contains(leaked), "{url}: {}", error.message);
        }
    }
    assert_eq!(CallbackReason::of(Failure::Timeout).describe().0, "timeout");
    assert_eq!(CallbackReason::of(Failure::Tls).describe().0, "tls_error");
    Ok(())
}

impl CallbackReason {
    fn of_name(name: &str) -> Self {
        [
            Self::Timeout,
            Self::ConnectionRefused,
            Self::TlsError,
            Self::Http4xx,
            Self::Http5xx,
            Self::ChallengeFailed,
        ]
        .into_iter()
        .find(|reason| reason.describe().0 == name)
        .unwrap()
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_event_timestamp_is_when_the_change_happened() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_event_timestamp", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let (thread, _) = work(&pool, &owner).await?;
        let (url, receiver) = receiver().await;
        let scoped = scoped(&state, &owner);
        subscribe(
            &scoped,
            &owner,
            &params(THREAD_UPDATED, &url, &secret(1)),
            &Sender::loopback(),
        )
        .await?;
        let changed = step(&pool, thread, "running", 7).await?;
        sweep_and_settle(&state).await?;
        let seen = events(&receiver, 1).await;
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].1["data"]["change"], "started");
        assert_eq!(
            seen[0].1["timestamp"],
            changed.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_verified_callback_is_not_challenged_again() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_event_verified", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let scoped = scoped(&state, &owner);
        let sender = Sender::loopback();
        let (url, receiver) = receiver().await;
        let challenges = || receiver.challenges.load(Ordering::SeqCst);
        subscribe(
            &scoped,
            &owner,
            &params(THREAD_UPDATED, &url, &secret(1)),
            &sender,
        )
        .await?;
        assert_eq!(challenges(), 1);
        // A refresh, and another event to the same URL with the same secret: no challenge.
        subscribe(
            &scoped,
            &owner,
            &params(THREAD_UPDATED, &url, &secret(1)),
            &sender,
        )
        .await?;
        subscribe(
            &scoped,
            &owner,
            &params(DISCOVERY_UPDATED, &url, &secret(1)),
            &sender,
        )
        .await?;
        assert_eq!(challenges(), 1);
        // A new secret is proven again.
        subscribe(
            &scoped,
            &owner,
            &params(THREAD_UPDATED, &url, &secret(2)),
            &sender,
        )
        .await?;
        assert_eq!(challenges(), 2);
        // So is a proof older than the window.
        sqlx::query(
            "UPDATE mcp_event_verifications SET verified_at=now()-make_interval(hours=>25)",
        )
        .execute(&pool)
        .await?;
        subscribe(
            &scoped,
            &owner,
            &params(THREAD_UPDATED, &url, &secret(2)),
            &sender,
        )
        .await?;
        assert_eq!(challenges(), 3);
        // A failed challenge records nothing.
        let (silent, _) = listen(false).await;
        assert!(
            subscribe(
                &scoped,
                &owner,
                &params(THREAD_UPDATED, &silent, &secret(1)),
                &sender
            )
            .await
            .is_err()
        );
        let cached: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM mcp_event_verifications WHERE grant_id=$1 AND url=$2",
        )
        .bind(owner.id)
        .bind(&silent)
        .fetch_one(&pool)
        .await?;
        assert_eq!(cached, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_refresh_before_is_the_granted_expiry() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_event_refresh", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let (url, _) = receiver().await;
        let mut request = params(THREAD_UPDATED, &url, &secret(1));
        request["ttlMs"] = json!(3_600_000);
        let subscribed = subscribe(
            &scoped(&state, &owner),
            &owner,
            &request,
            &Sender::loopback(),
        )
        .await?;
        let expires_at: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT expires_at FROM mcp_event_subscriptions WHERE id=$1")
                .bind(subscribed["id"].as_str().unwrap())
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            subscribed["refreshBefore"],
            expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        let lifetime = expires_at - chrono::Utc::now();
        assert!(lifetime > chrono::Duration::minutes(59), "{lifetime}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_rotated_secret_signs_with_both_keys_for_the_window() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_event_rotation", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let (thread, _) = work(&pool, &owner).await?;
        let scoped = scoped(&state, &owner);
        let sender = Sender::loopback();
        let (url, receiver) = receiver().await;
        let (old, new) = (secret(1), secret(2));
        subscribe(
            &scoped,
            &owner,
            &params(THREAD_UPDATED, &url, &old),
            &sender,
        )
        .await?;
        subscribe(
            &scoped,
            &owner,
            &params(THREAD_UPDATED, &url, &new),
            &sender,
        )
        .await?;

        step(&pool, thread, "running", 1).await?;
        sweep_and_settle(&state).await?;
        let seen = events(&receiver, 1).await;
        let (headers, _, raw) = &seen[0];
        let signatures: Vec<&str> = headers["webhook-signature"].to_str()?.split(' ').collect();
        assert_eq!(signatures.len(), 2, "{signatures:?}");
        assert!(signatures.iter().all(|s| s.starts_with("v1,")));
        assert!(signed_by(&new, headers, raw) && signed_by(&old, headers, raw));
        // The new secret's signature comes first.
        let only_new = Secret::parse(&new)?.sign(
            headers["webhook-id"].to_str()?,
            headers["webhook-timestamp"].to_str()?.parse()?,
            raw,
        );
        assert_eq!(signatures[0], only_new);

        // After the window only the new secret signs.
        sqlx::query("UPDATE mcp_event_subscriptions SET rotated_at=now()-make_interval(hours=>2)")
            .execute(&pool)
            .await?;
        step(&pool, thread, "completed", 1).await?;
        sweep_and_settle(&state).await?;
        let seen = events(&receiver, 2).await;
        let (headers, body, raw) = &seen[1];
        assert_eq!(body["data"]["change"], "completed");
        assert!(!headers["webhook-signature"].to_str()?.contains(' '));
        assert!(signed_by(&new, headers, raw) && !signed_by(&old, headers, raw));
        Ok(())
    })
    .await
}
