use super::*;
use crate::sandbox_access::SandboxAccess;
use axum::{Json, Router, response::IntoResponse, routing::get};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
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

/// A sandbox access answering the App lookup with `held` (none: no App) after
/// `wait`, or with no answer it can give while `down`, counting the lookups it
/// saw.
struct Lookups {
    held: Arc<Mutex<Option<wire::AppIdentity>>>,
    down: Arc<AtomicBool>,
    seen: Arc<AtomicUsize>,
    github: GitHub,
    _identity: system_identity::test_util::IdentityFixture,
}

async fn lookups(wait: Duration) -> Lookups {
    let held: Arc<Mutex<Option<wire::AppIdentity>>> = Arc::default();
    let down: Arc<AtomicBool> = Arc::default();
    let seen: Arc<AtomicUsize> = Arc::default();
    let router = Router::new().route(
        wire::route::APP,
        get({
            let (held, down, seen) = (held.clone(), down.clone(), seen.clone());
            move || async move {
                seen.fetch_add(1, Ordering::SeqCst);
                if down.load(Ordering::SeqCst) {
                    return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                tokio::time::sleep(wait).await;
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
        down,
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
    let lookups = lookups(Duration::ZERO).await;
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
        own: Some(false),
    });
    assert!(matches!(
        lookups.github.app().await,
        Err(AppError::NotConfigured(_))
    ));
    assert_eq!(lookups.seen.load(Ordering::SeqCst), 1);
    // Once it has expired, the next caller asks, learns the App and keeps it.
    if let Some((at, _)) = lookups.github.last.lock().await.miss.as_mut() {
        *at -= MISS_KEPT;
    }
    assert_eq!(lookups.github.app().await.expect("learned").slug, "fixture");
    assert_eq!(lookups.github.app().await.expect("kept").slug, "fixture");
    assert_eq!(lookups.seen.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn callers_during_a_hung_lookup_share_it_and_get_unavailable() {
    let lookups = lookups(Duration::from_secs(60)).await;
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

#[tokio::test]
async fn the_app_already_known_answers_while_sandbox_access_cannot() {
    let lookups = lookups(Duration::ZERO).await;
    let holds = |slug: &str| *lookups.held.lock().expect("held") = Some(held(slug));
    // With no App known, a sandbox access that cannot answer is unavailable.
    lookups.down.store(true, Ordering::SeqCst);
    assert!(matches!(
        lookups.github.current().await,
        Err(AppError::Unavailable(_))
    ));
    lookups.github.last.lock().await.miss.take();
    lookups.down.store(false, Ordering::SeqCst);
    holds("first");
    assert_eq!(
        lookups.github.current().await.expect("learned").slug,
        "first"
    );

    // It cannot answer: the App already known is the answer, and for
    // MISS_KEPT nothing asks again, though it answers once more by then.
    lookups.down.store(true, Ordering::SeqCst);
    assert_eq!(lookups.github.current().await.expect("known").slug, "first");
    lookups.down.store(false, Ordering::SeqCst);
    holds("second");
    let seen = lookups.seen.load(Ordering::SeqCst);
    assert_eq!(lookups.github.current().await.expect("known").slug, "first");
    assert_eq!(lookups.seen.load(Ordering::SeqCst), seen);
    // After that it is asked again, and the App it holds now is learned.
    if let Some((at, _)) = lookups.github.last.lock().await.miss.as_mut() {
        *at -= MISS_KEPT;
    }
    assert_eq!(
        lookups.github.current().await.expect("learned").slug,
        "second"
    );
}

/// The App a lookup fixture holds, as sandbox access answers it.
fn held(slug: &str) -> wire::AppIdentity {
    wire::AppIdentity {
        app_id: 1,
        client_id: "Iv1.fixture".into(),
        slug: slug.into(),
        callback_url: None,
        own: Some(false),
    }
}

#[tokio::test]
async fn callers_that_wait_on_one_lookup_share_its_answer() {
    let lookups = lookups(Duration::from_millis(300)).await;
    *lookups.held.lock().expect("held") = Some(held("fixture"));
    let answers = futures::future::join_all((0..10).map(|_| lookups.github.current())).await;
    assert!(
        answers
            .iter()
            .all(|answer| answer.as_ref().is_ok_and(|app| app.slug == "fixture"))
    );
    // The first asks; those that arrived meanwhile share one more lookup.
    assert!(lookups.seen.load(Ordering::SeqCst) <= 2);
    // A caller that arrives later asks again.
    lookups.github.current().await.expect("learned");
    assert!(lookups.seen.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn the_app_already_known_is_kept_while_sandbox_access_answers_the_same_one() {
    let lookups = lookups(Duration::ZERO).await;
    *lookups.held.lock().expect("held") = Some(held("fixture"));
    let first = lookups.github.current().await.expect("learned");
    let again = lookups.github.current().await.expect("asked again");
    assert_eq!(lookups.seen.load(Ordering::SeqCst), 2);
    assert!(Arc::ptr_eq(&first, &again));
    // Another answer is another App.
    *lookups.held.lock().expect("held") = Some(held("renamed"));
    let renamed = lookups.github.ask().await.expect("learned");
    assert!(!Arc::ptr_eq(&first, &renamed));
    assert_eq!(renamed.slug, "renamed");
}

async fn tarball_fixture(
    tarball_route: axum::routing::MethodRouter,
) -> (GitHubApp, Grant, tokio::task::JoinHandle<()>) {
    use super::super::authority::Binding;
    use axum::{
        http::StatusCode,
        routing::{delete, post},
    };
    use serde_json::json;

    async fn get_installation() -> axum::response::Response {
        Json(json!({
            "id": 1,
            "app_id": 1,
            "account": { "login": "acme", "type": "Organization" },
            "permissions": { "contents": "read", "metadata": "read" }
        }))
        .into_response()
    }

    async fn access_token() -> axum::response::Response {
        (
            StatusCode::CREATED,
            Json(json!({
                "token": "ghs_test_token",
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": { "contents": "read", "metadata": "read" },
                "repositories": [{
                    "id": 42,
                    "full_name": "acme/repo",
                    "default_branch": "main",
                    "private": true
                }]
            })),
        )
            .into_response()
    }

    async fn revoke_token() -> StatusCode {
        StatusCode::NO_CONTENT
    }

    async fn installation_repositories() -> axum::response::Response {
        Json(json!({
            "total_count": 1,
            "repositories": [{
                "id": 42,
                "full_name": "acme/repo",
                "default_branch": "main",
                "private": true
            }]
        }))
        .into_response()
    }

    async fn user_by_id() -> axum::response::Response {
        Json(json!({ "id": 7, "login": "writer" })).into_response()
    }

    async fn collaborator_permission() -> axum::response::Response {
        Json(json!({ "permission": "write", "user": { "id": 7, "login": "writer" } }))
            .into_response()
    }

    let router = Router::new()
        .route("/app/installations/{id}", get(get_installation))
        .route("/app/installations/{id}/access_tokens", post(access_token))
        .route("/installation/token", delete(revoke_token))
        .route("/installation/repositories", get(installation_repositories))
        .route("/user/{id}", get(user_by_id))
        .route(
            "/repos/{owner}/{name}/collaborators/{login}/permission",
            get(collaborator_permission),
        )
        .route("/repos/{owner}/{name}/tarball/{commit}", tarball_route);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let api = format!("http://{}", listener.local_addr().expect("address"));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let app = GitHubApp::fixture(&api);
    let grant = Grant {
        installation: 1,
        binders: vec![Binding {
            repository_id: 42,
            member: uuid::Uuid::new_v4(),
            account: GitHubAccount {
                github_user_id: 7,
                login: "writer".into(),
            },
        }],
    };
    (app, grant, server)
}

#[tokio::test]
async fn tarball_rejects_oversized_content_length_without_streaming() {
    use axum::{
        body::{Body, Bytes},
        http::{Response, StatusCode, header},
    };

    let (app, grant, server) = tarball_fixture(get(|| async {
        // Pending stream never yields body bytes; returning TooLarge proves headers alone rejected it.
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_LENGTH, "1048576")
            .body(Body::from_stream(futures::stream::pending::<
                Result<Bytes, std::io::Error>,
            >()))
            .expect("response")
    }))
    .await;

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        app.tarball(&grant, "acme/repo", "abc123", 64),
    )
    .await
    .expect("must not wait for body bytes");
    assert!(matches!(
        result,
        Err(TarballError::TooLarge { max_bytes: 64 })
    ));
    server.abort();
}

#[tokio::test]
async fn tarball_rejects_oversized_chunked_stream() {
    use axum::{
        body::{Body, Bytes},
        http::{Response, StatusCode},
    };

    let (app, grant, server) = tarball_fixture(get(|| async {
        let chunks = vec![
            Ok::<Bytes, std::io::Error>(Bytes::from(vec![b'a'; 40])),
            Ok(Bytes::from(vec![b'b'; 40])),
        ];
        Response::builder()
            .status(StatusCode::OK)
            .body(Body::from_stream(futures::stream::iter(chunks)))
            .expect("response")
    }))
    .await;

    let result = app.tarball(&grant, "acme/repo", "abc123", 64).await;
    assert!(matches!(
        result,
        Err(TarballError::TooLarge { max_bytes: 64 })
    ));
    server.abort();
}

#[tokio::test]
async fn tarball_classifies_404_and_403_and_500() {
    use axum::{extract::Path, http::StatusCode};

    let (app, grant, server) = tarball_fixture(get(
        |Path((_owner, _name, commit)): Path<(String, String, String)>| async move {
            match commit.as_str() {
                "missing" => StatusCode::NOT_FOUND,
                "denied" => StatusCode::FORBIDDEN,
                "boom" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::OK,
            }
        },
    ))
    .await;

    assert!(matches!(
        app.tarball(&grant, "acme/repo", "missing", 64).await,
        Err(TarballError::Other(AppError::NotFound))
    ));
    assert!(matches!(
        app.tarball(&grant, "acme/repo", "denied", 64).await,
        Err(TarballError::Other(AppError::Forbidden))
    ));
    assert!(matches!(
        app.tarball(&grant, "acme/repo", "boom", 64).await,
        Err(TarballError::Other(AppError::Unavailable(_)))
    ));
    server.abort();
}
