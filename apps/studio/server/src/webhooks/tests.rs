use super::*;
use axum::{Router, extract::State, http::HeaderMap, http::StatusCode, routing::post};
use std::sync::{Arc, Mutex};

#[test]
fn signs_the_standard_webhooks_test_vector() {
    let secret = Secret::parse("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
    let signature = secret.sign(
        "msg_p5jXN8AQM9LWM0D4loKWxJek",
        1614265330,
        br#"{"test": 2432232314}"#,
    );
    assert_eq!(signature, "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=");
}

/// hyper-rustls wraps a handshake error in two I/O errors; it is still a TLS failure.
#[test]
fn a_tls_error_nested_in_io_errors_is_tls() {
    use std::io::{Error, ErrorKind};
    let nested = Error::other(Error::other(rustls::Error::InvalidCertificate(
        rustls::CertificateError::UnknownIssuer,
    )));
    assert_eq!(caused(Some(&nested)), Some(Failure::Tls));
    let timed_out = Error::new(ErrorKind::TimedOut, "slow");
    assert_eq!(caused(Some(&timed_out)), Some(Failure::Timeout));
    assert_eq!(caused(Some(&Error::other("reset"))), None);
}

#[test]
fn a_rotated_secret_signs_with_the_new_then_the_previous_key() {
    let new = Secret::parse(&format!("whsec_{}", STANDARD.encode([2u8; 32]))).unwrap();
    let old = Secret::parse(&format!("whsec_{}", STANDARD.encode([1u8; 32]))).unwrap();
    let (id, timestamp, body) = ("msg_1", 1614265330, br#"{"a":1}"#.as_slice());
    let both = new
        .clone()
        .rotated_from(old.clone())
        .sign(id, timestamp, body);
    assert_eq!(
        both,
        format!(
            "{} {}",
            new.sign(id, timestamp, body),
            old.sign(id, timestamp, body)
        )
    );
}

#[test]
fn secrets_need_the_prefix_and_24_to_64_bytes() {
    assert!(Secret::parse("MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").is_err());
    assert!(Secret::parse("whsec_not base64!").is_err());
    assert!(Secret::parse(&format!("whsec_{}", STANDARD.encode([7u8; 23]))).is_err());
    assert!(Secret::parse(&format!("whsec_{}", STANDARD.encode([7u8; 65]))).is_err());
    let shortest = Secret::parse(&format!("whsec_{}", STANDARD.encode([7u8; 24])));
    assert!(shortest.is_ok());
    assert!(Secret::parse(&format!("whsec_{}", STANDARD.encode([7u8; 64]))).is_ok());
    assert_eq!(format!("{:?}", shortest.unwrap()), "Secret(..)");
}

#[test]
fn private_and_special_addresses_are_not_public() {
    for ip in [
        "10.0.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "192.168.1.1",
        "172.16.0.1",
        "0.0.0.0",
        "198.18.0.1",
        "240.0.0.1",
        "::1",
        "::",
        "fd00::1",
        "fe80::1",
        "::ffff:10.0.0.1",
        "64:ff9b::a00:1",
        "2001:db8::1",
    ] {
        assert!(!is_public(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["136.69.86.22", "8.8.8.8", "2606:4700::1111"] {
        assert!(is_public(ip.parse().unwrap()), "{ip}");
    }
}

#[tokio::test]
async fn production_refuses_plain_http_private_addresses_and_credentials() {
    let sender = Sender::default();
    let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([1u8; 32]))).unwrap();
    for (url, expected) in [
        ("http://example.com/hook", "https"),
        ("https://user:pw@example.com/hook", "credentials"),
        ("https://127.0.0.1/hook", "non-public"),
        ("https://10.1.2.3:8443/hook", "non-public"),
        ("https://[::1]/hook", "non-public"),
        ("https://localhost/hook", "non-public"),
    ] {
        let error = sender
            .post(url, "msg_1", &secret, &[], b"{}")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{url}: {error}");
    }
    let oversized = vec![b'x'; MAX_BODY + 1];
    assert_eq!(
        sender
            .deliver(
                "https://example.com/hook",
                "msg_1",
                &secret,
                &[],
                &oversized
            )
            .await,
        Delivery::TooLarge
    );
}

type Seen = Arc<Mutex<Vec<(HeaderMap, Vec<u8>)>>>;

/// A receiver that answers a scripted sequence of statuses and records each request.
#[derive(Clone, Default)]
struct Receiver {
    statuses: Arc<Mutex<Vec<u16>>>,
    seen: Seen,
}

async fn receive(
    State(receiver): State<Receiver>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> StatusCode {
    receiver.seen.lock().unwrap().push((headers, body.to_vec()));
    let mut statuses = receiver.statuses.lock().unwrap();
    let status = if statuses.is_empty() {
        200
    } else {
        statuses.remove(0)
    };
    StatusCode::from_u16(status).unwrap()
}

async fn serve(statuses: Vec<u16>) -> (String, Receiver) {
    let receiver = Receiver {
        statuses: Arc::new(Mutex::new(statuses)),
        ..Default::default()
    };
    let app = Router::new()
        .route("/hook", post(receive))
        .with_state(receiver.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}/hook"), receiver)
}

#[tokio::test]
async fn currency_read_errors_retry_without_sending_until_verified() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for fail_at in [0, 1] {
        let (url, receiver) = serve(vec![]).await;
        let checks = AtomicUsize::new(0);
        let current = || async {
            let check = checks.fetch_add(1, Ordering::SeqCst);
            if check == fail_at {
                assert!(receiver.seen.lock().unwrap().is_empty());
                Err(crate::error::AppError::Unavailable(
                    "currency storage unavailable".into(),
                ))
            } else {
                Ok(true)
            }
        };
        let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([4u8; 32]))).unwrap();
        assert_eq!(
            Sender::loopback()
                .deliver_if(&url, "currency_retry", &secret, &[], b"{}", &current)
                .await,
            Some(Delivery::Delivered),
        );
        assert_eq!(checks.load(Ordering::SeqCst), fail_at + 3);
        assert_eq!(receiver.seen.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn exhausted_currency_read_errors_record_failure_without_sending() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for fail_before_post in [false, true] {
        let (url, receiver) = serve(vec![]).await;
        let checks = AtomicUsize::new(0);
        let current = || async {
            let check = checks.fetch_add(1, Ordering::SeqCst);
            if fail_before_post && check.is_multiple_of(2) {
                Ok(true)
            } else {
                Err(crate::error::AppError::Unavailable(
                    "currency storage unavailable".into(),
                ))
            }
        };
        let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([4u8; 32]))).unwrap();
        assert_eq!(
            Sender::loopback()
                .deliver_if(&url, "currency_exhausted", &secret, &[], b"{}", &current)
                .await,
            Some(Delivery::Failed(Failure::Refused)),
        );
        assert_eq!(
            checks.load(Ordering::SeqCst),
            if fail_before_post { 8 } else { 4 }
        );
        assert!(receiver.seen.lock().unwrap().is_empty());
    }
}

/// A 2xx answer whose body stalls past the request timeout is a timeout, not a bad answer.
#[tokio::test]
async fn a_stalled_2xx_body_is_a_timeout() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 4096];
        let _ = socket.read(&mut request).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{")
            .await
            .unwrap();
        tokio::time::sleep(TIMEOUT * 2).await;
    });
    let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([4u8; 32]))).unwrap();
    let error = Sender::loopback()
        .post(&format!("http://{address}/hook"), "m", &secret, &[], b"{}")
        .await
        .unwrap_err();
    assert_eq!(error.failure, Failure::Timeout, "{error}");
    assert_eq!(
        error.failure.describe(),
        "The webhook did not answer in time."
    );
}

#[tokio::test]
async fn retries_keep_the_message_id_and_stop_on_410_or_413() {
    let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([9u8; 32]))).unwrap();
    let sender = Sender::loopback();
    let extra = [("x-mcp-subscription-id", "sub_1")];

    let (url, receiver) = serve(vec![500, 503, 502]).await;
    let delivered = sender
        .deliver(&url, "evt_1", &secret, &extra, br#"{"a":1}"#)
        .await;
    assert_eq!(delivered, Delivery::Delivered);
    let seen = receiver.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4, "the first attempt and three retries");
    for (headers, body) in &seen {
        assert_eq!(headers["webhook-id"], "evt_1");
        assert_eq!(headers["x-mcp-subscription-id"], "sub_1");
        let timestamp: i64 = headers["webhook-timestamp"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            headers["webhook-signature"].to_str().unwrap(),
            secret.sign("evt_1", timestamp, body)
        );
    }

    let (url, receiver) = serve(vec![500, 500, 500, 500, 200]).await;
    assert_eq!(
        sender.deliver(&url, "evt_2", &secret, &[], b"{}").await,
        Delivery::Failed(Failure::Status(500))
    );
    assert_eq!(receiver.seen.lock().unwrap().len(), 4);

    let (url, receiver) = serve(vec![410]).await;
    assert_eq!(
        sender.deliver(&url, "evt_3", &secret, &[], b"{}").await,
        Delivery::Gone
    );
    assert_eq!(receiver.seen.lock().unwrap().len(), 1);

    let (url, receiver) = serve(vec![413]).await;
    assert_eq!(
        sender.deliver(&url, "evt_4", &secret, &[], b"{}").await,
        Delivery::TooLarge
    );
    assert_eq!(receiver.seen.lock().unwrap().len(), 1);
}

/// A receiver that is not a Claude routine gets the exact bytes, signed as sent.
#[tokio::test]
async fn a_receiver_gets_the_exact_body_bytes() {
    let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([3u8; 32]))).unwrap();
    let (url, receiver) = serve(vec![]).await;
    let body = b"{ \"eventId\" : \"evt_1\",\n\"data\":{\"text\":\"t\"} }";
    assert_eq!(
        Sender::loopback()
            .deliver(&url, "evt_1", &secret, &[], body)
            .await,
        Delivery::Delivered
    );
    let seen = receiver.seen.lock().unwrap().clone();
    let (headers, received) = &seen[0];
    assert_eq!(received, body);
    let timestamp: i64 = headers["webhook-timestamp"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        headers["webhook-signature"].to_str().unwrap(),
        secret.sign("evt_1", timestamp, body)
    );
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let app = Router::new().route(
        "/hook",
        post(|| async {
            (
                StatusCode::TEMPORARY_REDIRECT,
                [("location", "http://127.0.0.1:9/")],
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([3u8; 32]))).unwrap();
    let error = Sender::loopback()
        .post(&format!("http://{address}/hook"), "m", &secret, &[], b"{}")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("307"), "{error}");
}

#[tokio::test]
async fn local_development_allows_only_explicit_loopback_http() {
    let bind = "127.0.0.1:28800".parse().unwrap();
    let local = Sender::development(true, bind, "http://localhost:28765");
    let (callback, receiver) = serve(vec![200]).await;
    let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([9u8; 32]))).unwrap();
    let delivered = local
        .post(&callback, "local-dev-event", &secret, &[], b"{}")
        .await
        .unwrap();
    assert!(matches!(delivered, Outcome::Delivered(_)));
    assert_eq!(receiver.seen.lock().unwrap().len(), 1);

    for url in [
        "http://localhost:39996/hook",
        "http://127.0.0.1:39996/hook",
        "http://[::1]:39996/hook",
    ] {
        let parsed = local.check_url(url).unwrap();
        assert!(local.pinned(&parsed).await.is_ok(), "{url}");
    }
    for url in [
        "http://example.com/hook",
        "http://10.1.2.3/hook",
        "https://169.254.169.254/hook",
        "https://10.1.2.3/hook",
    ] {
        let accepted = match local.check_url(url) {
            Ok(parsed) => local.pinned(&parsed).await.is_ok(),
            Err(_) => false,
        };
        assert!(!accepted, "{url}");
    }
    assert!(
        local
            .vet(
                "mixed",
                &["127.0.0.1".parse().unwrap(), "10.0.0.1".parse().unwrap()]
            )
            .is_err()
    );
    for sender in [
        Sender::development(false, bind, "http://localhost:28765"),
        Sender::development(
            true,
            "0.0.0.0:28800".parse().unwrap(),
            "http://localhost:28765",
        ),
        Sender::development(true, bind, "https://studio.example.com"),
    ] {
        assert!(sender.check_url("http://127.0.0.1/hook").is_err());
        assert!(
            sender
                .vet("localhost", &["127.0.0.1".parse().unwrap()])
                .is_err()
        );
    }
}

/// A loopback or private callback is refused before anything is sent, in plain words that name
/// the product, and a public one still passes the check.
#[tokio::test]
async fn loopback_and_private_callbacks_are_refused_up_front() {
    let public = Sender::default();
    for url in [
        "https://127.0.0.1:18095/hook",
        "https://localhost/hook",
        "https://app.localhost./hook",
        "https://[::1]/hook",
        "https://10.1.2.3/hook",
        "https://192.168.1.20/hook",
        "https://169.254.169.254/hook",
        "https://[fd00::1]/hook",
    ] {
        let error = public.check_destination(url).unwrap_err();
        assert_eq!(
            format!("Webhook URL: {error}."),
            "Webhook URL: use a public HTTPS address, not a loopback or private network address.",
            "{url}"
        );
        let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([5u8; 32]))).unwrap();
        let sent = public
            .post(url, "m", &secret, &[], b"{}")
            .await
            .unwrap_err();
        // Whether a name under `localhost` resolves at all is up to the machine. One that does
        // not is refused as unresolvable, and nothing is sent either way.
        let unresolved = url == "https://app.localhost./hook" && sent.failure == Failure::Refused;
        assert!(
            sent.failure == Failure::Address || unresolved,
            "{url}: {:?}",
            sent.failure
        );
    }
    assert!(
        public
            .check_destination("https://hooks.example.com/hook")
            .is_ok()
    );
    assert_eq!(
        Failure::Address.describe(),
        "The webhook address is a loopback or private network address, which Hamster does not send to. Use a public HTTPS address."
    );
    assert_eq!(
        Failure::Connect.describe(),
        "Hamster could not connect to the webhook."
    );
    // cargo dev's explicit loopback opt-in keeps loopback, never a private network address.
    let local = Sender::development(
        true,
        "127.0.0.1:28800".parse().unwrap(),
        "http://localhost:28765",
    );
    assert!(
        local
            .check_destination("https://127.0.0.1:18095/hook")
            .is_ok()
    );
    assert!(local.check_destination("https://10.1.2.3/hook").is_err());
    // A name that resolves to a private address is refused with the same category.
    for (host, ip) in [
        ("internal.example", "10.0.0.7"),
        ("app.localhost.", "127.0.0.1"),
    ] {
        let error = public.vet(host, &[ip.parse().unwrap()]).unwrap_err();
        assert_eq!(refused(error).failure, Failure::Address, "{host}");
    }
}

#[tokio::test]
async fn permanent_client_errors_and_private_addresses_are_not_retried() {
    let secret = Secret::parse(&format!("whsec_{}", STANDARD.encode([6u8; 32]))).unwrap();
    let sender = Sender::loopback();

    for status in [400_u16, 401, 403, 404, 422, 307] {
        let (url, receiver) = serve(vec![status, 200]).await;
        assert_eq!(
            sender.deliver(&url, "evt_perm", &secret, &[], b"{}").await,
            Delivery::Failed(Failure::Status(status)),
            "status {status}"
        );
        assert_eq!(
            receiver.seen.lock().unwrap().len(),
            1,
            "status {status} must not be retried"
        );
    }

    for status in [408_u16, 429] {
        let (url, receiver) = serve(vec![status, 200]).await;
        assert_eq!(
            sender.deliver(&url, "evt_retry", &secret, &[], b"{}").await,
            Delivery::Delivered,
            "status {status} should retry and succeed"
        );
        assert_eq!(
            receiver.seen.lock().unwrap().len(),
            2,
            "status {status} should retry"
        );
    }

    let started = std::time::Instant::now();
    assert_eq!(
        Sender::default()
            .deliver("https://127.0.0.1/hook", "evt_addr", &secret, &[], b"{}")
            .await,
        Delivery::Failed(Failure::Address)
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "non-public address should fail immediately without waiting on retry backoff"
    );
}
