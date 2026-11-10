use super::*;
use crate::sandbox_access::SandboxAccess;
use axum::{Json, Router, response::IntoResponse, routing::get};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use system_github_authority::wire;

fn offline_access() -> SandboxAccess {
    SandboxAccess::new(
        "http://127.0.0.1:9".into(),
        "tenant".into(),
        None,
        "/nonexistent/identity.json".into(),
    )
}

fn settings(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |name| map.get(name).cloned()
}

const ORIGIN: &str = "https://acme.tryhamster.dev";

const KEY: [(&str, &str); 5] = [
    ("STUDIO_GITHUB_APP_ID", "7"),
    ("STUDIO_GITHUB_APP_SLUG", "hamster"),
    ("STUDIO_GITHUB_CLIENT_ID", "Iv1.hamster"),
    ("STUDIO_GITHUB_CLIENT_SECRET", "secret"),
    ("STUDIO_GITHUB_PRIVATE_KEY", "not a key"),
];

#[test]
fn without_settings_studio_learns_from_sandbox_access_or_has_no_app() {
    assert!(matches!(
        GitHubApp::source_from(settings(&[]), || Some(offline_access()), ORIGIN),
        Ok(Source::Access { .. })
    ));
    assert!(matches!(
        GitHubApp::source_from(settings(&[]), || None, ORIGIN),
        Ok(Source::None)
    ));
}

#[test]
fn key_mode_reads_its_settings_as_before_and_never_asks_sandbox_access() {
    // A partial set stops startup, whether or not sandbox access is configured.
    for count in 1..KEY.len() {
        let half =
            GitHubApp::source_from(settings(&KEY[..count]), || Some(offline_access()), ORIGIN);
        assert!(
            half.err()
                .is_some_and(|error| error.to_string().contains("must be set together")),
            "{count}"
        );
    }
    let bad = GitHubApp::source_from(
        settings(&KEY),
        || panic!("key mode never looks for sandbox access"),
        ORIGIN,
    );
    assert!(
        bad.err()
            .is_some_and(|error| error.to_string().contains("not an RSA PEM key"))
    );
}

/// A sandbox access answering the App lookup with `held` (none: no App), or
/// never when `hang`, counting the lookups it saw.
struct Lookups {
    held: Arc<Mutex<Option<wire::AppIdentity>>>,
    seen: Arc<AtomicUsize>,
    github: GitHub,
    _identity: system_identity::test_util::IdentityFixture,
}

async fn lookups(hang: bool) -> Lookups {
    let held: Arc<Mutex<Option<wire::AppIdentity>>> = Arc::default();
    let seen: Arc<AtomicUsize> = Arc::default();
    let router = Router::new().route(
        wire::route::APP,
        get({
            let (held, seen) = (held.clone(), seen.clone());
            move || async move {
                seen.fetch_add(1, Ordering::SeqCst);
                if hang {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
                match held.lock().expect("held").clone() {
                    Some(held) => Json(held).into_response(),
                    None => {
                        let refusal = wire::Refusal::GitHubNotConfigured;
                        let body = serde_json::json!({"error": {"code": refusal.code()}});
                        (refusal.status(), Json(body)).into_response()
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, router).await });
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let access = SandboxAccess::new(endpoint, "tenant".into(), None, identity.path.clone());
    Lookups {
        held,
        seen,
        github: GitHub::new(
            Source::Access {
                access,
                api: "http://127.0.0.1:9".into(),
                web: "http://127.0.0.1:9".into(),
            },
            ORIGIN,
        ),
        _identity: identity,
    }
}

#[tokio::test]
async fn no_app_is_kept_briefly_then_asked_again() {
    let lookups = lookups(false).await;
    assert!(matches!(
        lookups.github.app().await,
        Err(AppError::NotConfigured(_))
    ));
    // Added in sandbox access since: callers within MISS_KEPT are not asked again.
    *lookups.held.lock().expect("held") = Some(wire::AppIdentity {
        app_id: 1,
        client_id: "Iv1.fixture".into(),
        slug: "fixture".into(),
        callback_url: None,
    });
    assert!(matches!(
        lookups.github.app().await,
        Err(AppError::NotConfigured(_))
    ));
    assert_eq!(lookups.seen.load(Ordering::SeqCst), 1);
    // Once it has expired, the next caller asks, learns the App and keeps it.
    if let Some((at, _)) = lookups.github.miss.lock().await.as_mut() {
        *at -= MISS_KEPT;
    }
    assert_eq!(lookups.github.app().await.expect("learned").slug, "fixture");
    assert_eq!(lookups.github.app().await.expect("kept").slug, "fixture");
    assert_eq!(lookups.seen.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn callers_during_a_hung_lookup_share_it_and_get_unavailable() {
    let lookups = lookups(true).await;
    let started = Instant::now();
    let answers = futures::future::join_all((0..10).map(|_| lookups.github.app())).await;
    assert!(
        answers
            .iter()
            .all(|answer| matches!(answer, Err(AppError::Unavailable(_))))
    );
    assert!(started.elapsed() < LOOKUP_TIMEOUT + Duration::from_secs(2));
    assert_eq!(lookups.seen.load(Ordering::SeqCst), 1);
    // Unavailable is kept too, so the next caller does not wait again.
    let again = Instant::now();
    assert!(matches!(
        lookups.github.app().await,
        Err(AppError::Unavailable(_))
    ));
    assert!(again.elapsed() < Duration::from_secs(1));
}
