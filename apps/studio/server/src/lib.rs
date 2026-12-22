// Smoke tests set process environment, which is `unsafe` since edition 2024; each runs alone.
#![cfg_attr(test, allow(unsafe_code))]
pub use studio_core::{error, http};
pub use studio_identity::{
    AppState, agent_access, auth, authz, coding_subscriptions, config, sandbox_access,
};
pub mod agent_kit;
pub mod alerts;
pub mod cards;
pub mod chat;
pub mod cli;
#[cfg(test)]
mod column_encryption_tests;
pub mod db_lock;
pub mod db_watch;
pub mod delivery_settings;
pub mod dependency_preparations;
pub mod evidence_support;
pub(crate) mod failure_records;
pub mod github;
pub(crate) mod http_etag;
pub mod integrations;
pub mod intelligence;
pub mod knowledge_files;
mod log_redact;
pub mod logging;
pub mod managed_releases;
pub mod media;
pub mod model_access;
pub mod onboarding_events;
pub mod our_git_child;
pub mod our_git_listener;
pub mod platform_telemetry;
pub mod project_cutover;
mod project_file_cursor;
pub mod provider_models;
pub mod providers;
pub mod proxy_child;
mod release_health;
pub(crate) mod repeated_warning;
mod settings;
pub mod signal_discovery;
pub mod source;
pub mod system_mcp;
pub mod system_updates;
pub mod telemetry;
mod telemetry_grpc;
mod telemetry_http;
pub mod telemetry_investigation;
pub(crate) mod tenant_activity;
pub mod variables;
#[cfg(test)]
mod verdict_test_postgres;
pub mod vocabulary;
pub mod web_research;
pub mod webhooks;
pub mod workspace;

use axum::{Router, extract::DefaultBodyLimit, routing::get};
use tower_http::{
    compression::{CompressionLayer, Predicate, predicate::SizeAbove},
    services::{ServeDir, ServeFile},
    trace::TraceLayer,
};

fn health_routes<S: Clone + Send + Sync + 'static>(
    counters: std::sync::Arc<release_health::Counters>,
) -> Router<S> {
    Router::new()
        .route(
            "/health",
            get(move || {
                let counters = counters.clone();
                async move {
                    health_response(system_updates::installed_features().await.ok(), &counters)
                }
            }),
        )
        .route(
            "/healthz",
            get(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .merge(system_service_lifecycle::version::route(
            system_service_lifecycle::version::Version {
                source_commit: platform_telemetry::source_revision(),
                ..system_service_lifecycle::version::Version::of("studio", None)
            },
        ))
        .layer(axum::middleware::map_response(no_store_response))
}

async fn no_store_response(mut response: axum::response::Response) -> axum::response::Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

/// Readiness: this Studio can serve, because its database answers. The schema was
/// verified before the listener opened (`studio_db::prepare`). `/healthz` stays the
/// liveness answer: a database outage must not make the platform restart Studio.
///
/// A pool whose connections are all in use by requests is busy, not away: taking a
/// loaded Studio out of service would turn slow answers into none.
async fn ready(pool: sqlx::PgPool) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let ping = async {
        let mut connection = pool.acquire().await?;
        sqlx::Connection::ping(&mut *connection).await
    };
    let busy = || pool.size() > 0 && pool.num_idle() == 0;
    let status = match tokio::time::timeout(std::time::Duration::from_secs(2), ping).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        Ok(Err(sqlx::Error::PoolTimedOut)) | Err(_) if busy() => StatusCode::NO_CONTENT,
        Ok(Err(error)) => {
            tracing::warn!(%error, "Studio is not ready: the database did not answer");
            StatusCode::SERVICE_UNAVAILABLE
        }
        Err(_) => {
            tracing::warn!("Studio is not ready: the database did not answer in time");
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    no_store_response(status.into_response()).await
}

#[cfg(test)]
mod readiness_tests {
    #[tokio::test]
    async fn a_database_that_refuses_connections_is_not_ready() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy(&format!("postgres://studio@127.0.0.1:{port}/studio"))
            .unwrap();
        let response = super::ready(pool).await;
        assert_eq!(
            response.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(response.headers()["cache-control"], "no-store");
    }

    #[tokio::test]
    async fn readiness_success_and_failure_responses_disable_caching() {
        use axum::{http::StatusCode, response::IntoResponse};
        for status in [StatusCode::NO_CONTENT, StatusCode::SERVICE_UNAVAILABLE] {
            let response = super::no_store_response(status.into_response()).await;
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
    }
}

fn health_response(
    snapshot: Option<system_updates::features::Snapshot>,
    counters: &release_health::Counters,
) -> axum::response::Response {
    use axum::{
        http::{HeaderValue, StatusCode},
        response::IntoResponse,
    };
    let mut response = StatusCode::OK.into_response();
    if let Some(digest) = snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.manifest_digest.as_ref())
        && let Ok(value) = HeaderValue::from_str(digest)
    {
        response
            .headers_mut()
            .insert("x-system-release-digest", value);
    }
    if let Some(snapshot) = snapshot {
        counters.headers(&snapshot, &mut response);
    }
    // Tells tenant-manager and the Mac native updater (`studio_holds_rollout`) to delay
    // replacing Studio while a provider sign-in is pending.
    if let Some(seconds) = providers::rollout_hold_seconds()
        && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
    {
        response
            .headers_mut()
            .insert("x-system-rollout-hold", value);
    }
    response
}

/// The state a member acts in from their agent host: their own unscoped policy, never the
/// connection's grant-scoped one. The grant only fixes who acts, and in which org and project.
pub(crate) async fn member_state(state: &AppState) -> error::AppResult<AppState> {
    Ok(AppState {
        authz: std::sync::Arc::new(authz::Authorization::new(state.pool.clone()).await?),
        ..state.clone()
    })
}

/// Validates a canonical change path segment (`submission:<uuid>`, `<uuid>`, `thread:<uuid>`,
/// `thread:<uuid>:<uuid>`, or `github:<repo>:<number>`, allowing percent-encoded `:`).
fn is_valid_change_segment(raw: &str) -> bool {
    let decoded = raw.replace("%3A", ":").replace("%3a", ":");
    if let Some((kind, rest)) = decoded.split_once(':') {
        match kind {
            "submission" => uuid::Uuid::parse_str(rest).is_ok(),
            "thread" => {
                if let Some((thread, repo)) = rest.split_once(':') {
                    uuid::Uuid::parse_str(thread).is_ok() && uuid::Uuid::parse_str(repo).is_ok()
                } else {
                    uuid::Uuid::parse_str(rest).is_ok()
                }
            }
            "github" => rest.split_once(':').is_some_and(|(repo, number)| {
                repo.parse::<i64>().is_ok_and(|id| id > 0)
                    && number.parse::<u64>().is_ok_and(|n| n > 0)
            }),
            _ => false,
        }
    } else {
        uuid::Uuid::parse_str(&decoded).is_ok()
    }
}

async fn serve_spa_index(
    index: ServeFile,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    use tower::ServiceExt;
    match index.oneshot(request).await {
        Ok(response) => response.into_response(),
        Err(never) => match never {},
    }
}

/// Canonical path-based SPA route for a thread (`/threads/{id}`).
/// Serves `index.html` with HTTP 200 so browser reloads preserve the canonical URL
/// and copy-pasted URLs survive Slack's `#fragment` stripping.
/// Non-UUID ids return 404 rather than a plain-text extractor 400.
async fn serve_thread_spa(
    axum::extract::Path(id): axum::extract::Path<String>,
    index: ServeFile,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if uuid::Uuid::parse_str(&id).is_err() {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    serve_spa_index(index, request).await
}

/// Canonical path-based SPA route for a change (`/projects/{project}/changes/{change}`).
async fn serve_change_spa(
    axum::extract::Path((project, change)): axum::extract::Path<(String, String)>,
    index: ServeFile,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if uuid::Uuid::parse_str(&project).is_err() || !is_valid_change_segment(&change) {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    serve_spa_index(index, request).await
}

/// Canonical path-based SPA route for a knowledge document (`/projects/{project}/knowledge/{doc}`).
async fn serve_knowledge_spa(
    axum::extract::Path((project, doc)): axum::extract::Path<(String, String)>,
    index: ServeFile,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if uuid::Uuid::parse_str(&project).is_err() || uuid::Uuid::parse_str(&doc).is_err() {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    serve_spa_index(index, request).await
}

/// Canonical path-based SPA route for a Signals incident (`/projects/{project}/incidents/{id}`).
async fn serve_incident_spa(
    axum::extract::Path((project, id)): axum::extract::Path<(String, String)>,
    index: ServeFile,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if uuid::Uuid::parse_str(&project).is_err() || uuid::Uuid::parse_str(&id).is_err() {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    serve_spa_index(index, request).await
}

/// Allowlist predicate for HTTP response compression: compresses only known
/// text/script/structured MIME types above 256 bytes, so streaming (`text/event-stream`,
/// `application/x-ndjson`), range-dependent media (`video/*`), Git smart HTTP
/// (`application/x-git-*`), and pre-compressed/binary payloads (`application/gzip`,
/// `application/octet-stream`, `image/*`) pass through untouched.
#[derive(Clone, Copy)]
struct CompressibleContentType;

impl Predicate for CompressibleContentType {
    fn should_compress<B>(&self, response: &axum::http::Response<B>) -> bool
    where
        B: http_body::Body,
    {
        if !SizeAbove::new(256).should_compress(response) {
            return false;
        }
        let Some(content_type) = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
        else {
            return false;
        };
        let mime = content_type.split(';').next().unwrap_or("").trim();
        is_compressible_mime(mime)
    }
}

fn is_compressible_mime(mime: &str) -> bool {
    const ALLOWED: &[&str] = &[
        "text/html",
        "text/plain",
        "text/css",
        "text/xml",
        "text/javascript",
        "application/json",
        "application/javascript",
        "application/xml",
        "application/xml+rss",
        "image/svg+xml",
        "application/wasm",
    ];
    ALLOWED
        .iter()
        .any(|allowed| mime.eq_ignore_ascii_case(allowed))
        || mime
            .len()
            .checked_sub(5)
            .is_some_and(|i| mime.as_bytes()[i..].eq_ignore_ascii_case(b"+json"))
        || mime
            .len()
            .checked_sub(4)
            .is_some_and(|i| mime.as_bytes()[i..].eq_ignore_ascii_case(b"+xml"))
}

/// Compress HTTP responses with gzip/brotli using an explicit MIME allowlist.
fn compression_layer() -> CompressionLayer<CompressibleContentType> {
    CompressionLayer::new().compress_when(CompressibleContentType)
}

/// Cache Vite-hashed `/assets/*` bundles immutably for one year and keep HTML
/// entrypoints (`index.html`, SPA routes) and missing assets on `no-cache` so clients revalidate.
async fn web_cache_control(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let is_hashed_asset = request.uri().path().starts_with("/assets/");
    let mut response = next.run(request).await;
    if response
        .headers()
        .contains_key(axum::http::header::CACHE_CONTROL)
    {
        return response;
    }
    let status = response.status();
    if is_hashed_asset
        && matches!(
            status,
            axum::http::StatusCode::OK | axum::http::StatusCode::NOT_MODIFIED
        )
    {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    } else if is_hashed_asset
        || response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|content_type| content_type.starts_with("text/html"))
    {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        );
    }
    response
}

/// The web app. The identity provider's hosted login sends people to
/// `{origin}/login?authRequest=`, and OAuth consent lands on `/agent-consent`,
/// so those paths answer as the app with 200, as do typed `/settings` addresses; other unknown paths still serve
/// the app shell with 404.
fn web_routes<S: Clone + Send + Sync + 'static>(web_dir: &std::path::Path) -> Router<S> {
    let index = ServeFile::new(web_dir.join("index.html"));
    let thread_index = index.clone();
    let thread_slash_index = index.clone();
    let change_index = index.clone();
    let change_slash_index = index.clone();
    let knowledge_index = index.clone();
    let knowledge_slash_index = index.clone();
    let incident_index = index.clone();
    let incident_slash_index = index.clone();
    Router::new()
        .route(
            "/threads/{id}",
            get(move |path, req| serve_thread_spa(path, thread_index.clone(), req)),
        )
        .route(
            "/threads/{id}/",
            get(move |path, req| serve_thread_spa(path, thread_slash_index.clone(), req)),
        )
        .route(
            "/projects/{project}/changes/{change}",
            get(move |path, req| serve_change_spa(path, change_index.clone(), req)),
        )
        .route(
            "/projects/{project}/changes/{change}/",
            get(move |path, req| serve_change_spa(path, change_slash_index.clone(), req)),
        )
        .route(
            "/projects/{project}/knowledge/{doc}",
            get(move |path, req| serve_knowledge_spa(path, knowledge_index.clone(), req)),
        )
        .route(
            "/projects/{project}/knowledge/{doc}/",
            get(move |path, req| serve_knowledge_spa(path, knowledge_slash_index.clone(), req)),
        )
        .route(
            "/projects/{project}/incidents/{id}",
            get(move |path, req| serve_incident_spa(path, incident_index.clone(), req)),
        )
        .route(
            "/projects/{project}/incidents/{id}/",
            get(move |path, req| serve_incident_spa(path, incident_slash_index.clone(), req)),
        )
        .route_service("/login", index.clone())
        .route_service("/agent-consent", index.clone())
        // Typed Settings addresses: the app moves them to `/#settings/...` and handles unknown pages.
        .route_service("/settings", index.clone())
        .route_service("/settings/", index.clone())
        .route_service("/settings/{page}", index.clone())
        .route_service("/settings/{page}/", index.clone())
        .route_service("/settings/projects/{project}/{page}", index.clone())
        .route_service("/settings/projects/{project}/{page}/", index.clone())
        // A chunk another release built is not here: answer a plain 404, never the app shell,
        // so the browser reports a failed module fetch and the web app can recover.
        .nest_service("/assets", ServeDir::new(web_dir.join("assets")))
        .fallback_service(ServeDir::new(web_dir).not_found_service(index))
        .layer(axum::middleware::from_fn(http::spa_headers))
        .layer(axum::middleware::from_fn(web_cache_control))
}

pub fn router(state: AppState) -> Router {
    // Build the configured transport before accepting requests, so the first
    // Knowledge page does not pay for native TLS certificate discovery.
    if std::env::var_os("SYSTEM_KNOWLEDGE_S3_ENDPOINT").is_some()
        && let Err(error) = knowledge_files::Storage::configured()
    {
        tracing::warn!(%error, "Knowledge storage transport is unavailable");
    }
    let counters = std::sync::Arc::new(release_health::Counters::new());
    let pool = state.pool.clone();
    Router::new()
        .merge(health_routes(counters.clone()))
        .route("/readyz", get(move || ready(pool.clone())))
        .merge(auth::router())
        .merge(settings::router())
        .merge(system_updates::router())
        .merge(agent_access::router())
        .merge(system_mcp::router(state.clone()))
        .merge(agent_kit::router())
        .merge(onboarding_events::router())
        .merge(system_mcp::hosted_feedback::router())
        .merge(chat::router())
        .merge(system_mcp::events::settings::router())
        .merge(system_mcp::events::updates::router())
        .merge(integrations::external_agents::router())
        .merge(authz::router())
        .merge(model_access::router())
        .merge(providers::router())
        .merge(provider_models::router())
        .merge(provider_models::fallback_router())
        .merge(github::router())
        .merge(source::router())
        .merge(dependency_preparations::router())
        .merge(variables::router())
        .merge(delivery_settings::router())
        .merge(web_research::router())
        .merge(managed_releases::router())
        .merge(telemetry::router())
        .merge(alerts::router())
        .merge(knowledge_files::router())
        .merge(media::router())
        .merge(vocabulary::router())
        .merge(team_work::minion::router())
        .merge(team_work::preview::router())
        .merge(team_work::actions::router())
        .merge(team_work::screenshot::router())
        .merge(team_work::usage::router())
        .merge(team_work::oauth_vault::router())
        .merge(integrations::router())
        .merge(intelligence::router())
        .merge(workspace::router())
        .merge(web_routes(&state.config.web_dir))
        .layer(compression_layer())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            failure_records::observe_http,
        ))
        .layer(axum::middleware::from_fn(telemetry_http::observe))
        .layer(axum::middleware::from_fn(http::boundary))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn(
            studio_core::onboarding::middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            counters,
            release_health::observe,
        ))
        .with_state(state)
}

#[cfg(test)]
mod agent_access_capacity_smoke;
#[cfg(test)]
mod agent_access_smoke;
#[cfg(test)]
mod identity_fixture;
#[cfg(test)]
mod process_fixture;

#[cfg(test)]
mod web_routes_tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn hosted_login_path_serves_the_app_and_unknown_paths_stay_404() {
        let dir = tempfile::tempdir().expect("web dir");
        std::fs::write(dir.path().join("index.html"), "<!doctype html>app").expect("index");
        for (uri, status) in [
            ("/login?authRequest=V2_1", StatusCode::OK),
            ("/agent-consent?request=abc", StatusCode::OK),
            ("/settings", StatusCode::OK),
            ("/settings/", StatusCode::OK),
            ("/settings/instance-inference?tab=models", StatusCode::OK),
            ("/settings/agents/", StatusCode::OK),
            ("/settings/projects/p-1/source", StatusCode::OK),
            ("/settings/projects/p-1/source/", StatusCode::OK),
            ("/settings/a/b", StatusCode::NOT_FOUND),
            ("/assets/missing.js", StatusCode::NOT_FOUND),
            ("/api/v1/does-not-exist", StatusCode::NOT_FOUND),
            ("/api/unknown", StatusCode::NOT_FOUND),
        ] {
            let response = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), status, "{uri}");
        }
        let id = uuid::Uuid::new_v4();
        for uri in [
            format!("/threads/{id}"),
            format!("/threads/{id}/"),
            format!("/threads/{id}?doc={id}"),
        ] {
            let response = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(&uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert!(
                response
                    .headers()
                    .get(axum::http::header::LOCATION)
                    .is_none(),
                "{uri} must serve SPA index directly instead of redirecting"
            );
            assert_eq!(
                response.headers().get(axum::http::header::CACHE_CONTROL),
                Some(&axum::http::HeaderValue::from_static("no-cache")),
                "{uri}"
            );
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .expect("body");
            assert_eq!(&body[..], b"<!doctype html>app", "{uri}");
        }
        let invalid = super::web_routes::<()>(dir.path())
            .oneshot(
                Request::get("/threads/not-a-uuid")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(invalid.status(), StatusCode::NOT_FOUND);

        let project = uuid::Uuid::new_v4();
        let target = uuid::Uuid::new_v4();
        let repo = uuid::Uuid::new_v4();
        for uri in [
            format!("/projects/{project}/changes/submission:{target}"),
            format!("/projects/{project}/changes/submission%3A{target}"),
            format!("/projects/{project}/changes/{target}/"),
            format!("/projects/{project}/changes/thread:{target}:{repo}"),
            format!("/projects/{project}/changes/github:9:42"),
            format!("/projects/{project}/knowledge/{target}"),
            format!("/projects/{project}/knowledge/{target}/"),
            format!("/projects/{project}/incidents/{target}"),
            format!("/projects/{project}/incidents/{target}/"),
        ] {
            let response = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(&uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert!(
                response
                    .headers()
                    .get(axum::http::header::LOCATION)
                    .is_none(),
                "{uri} must serve SPA index directly instead of redirecting"
            );
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .expect("body");
            assert_eq!(&body[..], b"<!doctype html>app", "{uri}");
        }
        for bad_uri in [
            format!("/projects/{project}/changes/not-a-uuid"),
            format!("/projects/{project}/knowledge/not-a-uuid"),
            format!("/projects/{project}/incidents/not-a-uuid"),
        ] {
            let resp = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(&bad_uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{bad_uri}");
        }
    }

    #[tokio::test]
    async fn web_routes_emit_spa_csp_and_clickjacking_headers() {
        let dir = tempfile::tempdir().expect("web dir");
        std::fs::write(dir.path().join("index.html"), "<!doctype html>app").expect("index");
        for uri in ["/", "/login?authRequest=V2_1"] {
            let response = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert_eq!(
                response
                    .headers()
                    .get(axum::http::header::X_FRAME_OPTIONS)
                    .and_then(|v| v.to_str().ok()),
                Some("DENY"),
                "{uri}"
            );
            let csp = response
                .headers()
                .get(axum::http::header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok())
                .expect("CSP header");
            assert!(csp.contains("frame-ancestors 'none'"), "{uri}: {csp}");
            assert!(csp.contains("object-src 'none'"), "{uri}: {csp}");
            assert!(csp.contains("base-uri 'none'"), "{uri}: {csp}");
            assert!(csp.contains("img-src 'self' data: blob:"), "{uri}: {csp}");
        }
    }

    #[tokio::test]
    async fn static_assets_are_immutable_and_html_is_no_cache() {
        let dir = tempfile::tempdir().expect("web dir");
        std::fs::create_dir_all(dir.path().join("assets")).expect("assets dir");
        std::fs::write(
            dir.path().join("index.html"),
            "<!doctype html><div id=root></div>",
        )
        .expect("index");
        std::fs::write(
            dir.path().join("assets/app-D4x2aB1c.js"),
            "export const boot = () => 'studio';",
        )
        .expect("js");
        std::fs::write(
            dir.path().join("assets/app-D4x2aB1c.css"),
            "body { margin: 0; font-family: sans-serif; }",
        )
        .expect("css");

        let app = super::web_routes::<()>(dir.path());
        for asset in ["/assets/app-D4x2aB1c.js", "/assets/app-D4x2aB1c.css"] {
            let response = app
                .clone()
                .oneshot(Request::get(asset).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{asset}");
            assert_eq!(
                response.headers()[axum::http::header::CACHE_CONTROL],
                "public, max-age=31536000, immutable",
                "{asset}"
            );
            assert_eq!(
                response.headers()[axum::http::header::X_FRAME_OPTIONS],
                "DENY",
                "{asset}"
            );
        }

        for html_path in ["/", "/index.html", "/login", "/agent-consent"] {
            let response = app
                .clone()
                .oneshot(
                    Request::get(html_path)
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{html_path}");
            assert_eq!(
                response.headers()[axum::http::header::CACHE_CONTROL],
                "no-cache",
                "{html_path}"
            );
            assert_eq!(
                response.headers()[axum::http::header::X_FRAME_OPTIONS],
                "DENY",
                "{html_path}"
            );
        }

        let missing = app
            .clone()
            .oneshot(
                Request::get("/assets/missing.js")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            missing.headers()[axum::http::header::CACHE_CONTROL],
            "no-cache",
            "missing asset 404 must never be cached as immutable"
        );
        // A chunk from another release must fail as a plain 404, not as the app shell:
        // a browser then reports a failed module fetch instead of a MIME type error.
        assert!(
            missing
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_none_or(|value| !value.starts_with("text/html")),
            "missing asset must not answer with index.html"
        );
        let body = axum::body::to_bytes(missing.into_body(), usize::MAX)
            .await
            .expect("body");
        assert!(!body.starts_with(b"<!doctype html>"), "missing asset body");
    }

    #[tokio::test]
    async fn compression_layer_compresses_json_js_css_with_gzip_and_brotli() {
        use axum::{Router, http::header, routing::get};
        use std::io::Read;

        let dir = tempfile::tempdir().expect("web dir");
        std::fs::create_dir_all(dir.path().join("assets")).expect("assets dir");
        std::fs::write(dir.path().join("index.html"), "<!doctype html>app").expect("index");
        let js_payload = "export const message = 'studio performance optimization';\n".repeat(40);
        let css_payload = ".studio-panel { display: flex; gap: 8px; padding: 12px; }\n".repeat(40);
        std::fs::write(dir.path().join("assets/bundle-abc123.js"), &js_payload).expect("js");
        std::fs::write(dir.path().join("assets/bundle-abc123.css"), &css_payload).expect("css");

        let json_payload = serde_json::json!({
            "items": (0..40).map(|i| serde_json::json!({
                "id": i,
                "title": "Hot path Studio API payload for compression check",
                "status": "active"
            })).collect::<Vec<_>>()
        })
        .to_string();
        let json_for_route = json_payload.clone();

        let app = Router::new()
            .route(
                "/api/sample",
                get(move || {
                    let body = json_for_route.clone();
                    async move { ([(header::CONTENT_TYPE, "application/json")], body) }
                }),
            )
            .merge(super::web_routes::<()>(dir.path()))
            .layer(super::compression_layer());

        for (uri, raw_len, expected_text) in [
            ("/api/sample", json_payload.len(), json_payload.as_str()),
            (
                "/assets/bundle-abc123.js",
                js_payload.len(),
                js_payload.as_str(),
            ),
            (
                "/assets/bundle-abc123.css",
                css_payload.len(),
                css_payload.as_str(),
            ),
        ] {
            for encoding in ["gzip", "br"] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::get(uri)
                            .header(header::ACCEPT_ENCODING, encoding)
                            .body(Body::empty())
                            .expect("request"),
                    )
                    .await
                    .expect("response");
                assert_eq!(response.status(), StatusCode::OK, "{uri} ({encoding})");
                assert_eq!(
                    response
                        .headers()
                        .get(header::CONTENT_ENCODING)
                        .and_then(|v| v.to_str().ok()),
                    Some(encoding),
                    "{uri} ({encoding})"
                );
                if uri.starts_with("/assets/") {
                    assert_eq!(
                        response.headers()[header::CACHE_CONTROL],
                        "public, max-age=31536000, immutable",
                        "{uri} ({encoding})"
                    );
                    assert_eq!(
                        response.headers()[header::X_FRAME_OPTIONS],
                        "DENY",
                        "{uri} ({encoding})"
                    );
                    assert!(
                        response
                            .headers()
                            .contains_key(header::CONTENT_SECURITY_POLICY),
                        "{uri} ({encoding}) preserves CSP"
                    );
                }
                let cache_control = response.headers().get(header::CACHE_CONTROL).cloned();
                let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .expect("body");
                assert!(
                    bytes.len() < raw_len,
                    "{uri} ({encoding}): compressed {} >= raw {}",
                    bytes.len(),
                    raw_len
                );
                println!(
                    "{uri} [{encoding}]: raw={}B -> compressed={}B ({:.1}% reduction), cache-control={:?}",
                    raw_len,
                    bytes.len(),
                    (1.0 - (bytes.len() as f64 / raw_len as f64)) * 100.0,
                    cache_control
                );
                if encoding == "gzip" {
                    let mut decoded = String::new();
                    flate2::read::GzDecoder::new(&bytes[..])
                        .read_to_string(&mut decoded)
                        .expect("valid gzip");
                    assert_eq!(decoded, expected_text, "{uri} gzip round-trip");
                }
            }
        }
    }

    #[tokio::test]
    async fn compression_layer_skips_sse_and_ndjson_streams_without_buffering() {
        use axum::{Router, http::header, routing::get};
        use futures::StreamExt;

        for (path, content_type, first_chunk, second_chunk) in [
            (
                "/stream/sse",
                "text/event-stream",
                "data: {\"event\":\"first\",\"padding\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}\n\n",
                "data: {\"event\":\"second\"}\n\n",
            ),
            (
                "/stream/ndjson",
                "application/x-ndjson",
                "{\"type\":\"delta\",\"text\":\"streaming chunk without buffering padding 1234567890\"}\n",
                "{\"type\":\"done\"}\n",
            ),
        ] {
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<String, std::io::Error>>(2);
            tx.send(Ok(first_chunk.to_owned())).await.unwrap();

            let rx = std::sync::Arc::new(std::sync::Mutex::new(Some(rx)));
            let ct = content_type;
            let app = Router::new()
                .route(
                    path,
                    get(move || {
                        let rx = rx.clone();
                        async move {
                            let rx = rx.lock().unwrap().take().expect("single stream request");
                            (
                                [(header::CONTENT_TYPE, ct)],
                                Body::from_stream(async_stream_channel(rx)),
                            )
                        }
                    }),
                )
                .layer(super::compression_layer());

            let response = app
                .oneshot(
                    Request::get(path)
                        .header(header::ACCEPT_ENCODING, "br, gzip")
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert!(
                response.headers().get(header::CONTENT_ENCODING).is_none(),
                "{path} must not be compressed"
            );

            let mut stream = response.into_body().into_data_stream();
            // First chunk must arrive immediately while the sender is still open (proves no buffering).
            let data = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
                .await
                .expect("first chunk must not block on stream EOF")
                .expect("some chunk")
                .expect("ok chunk");
            assert_eq!(data.as_ref(), first_chunk.as_bytes(), "{path} first chunk");

            tx.send(Ok(second_chunk.to_owned())).await.unwrap();
            drop(tx);

            let data2 = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
                .await
                .expect("second chunk")
                .expect("some chunk")
                .expect("ok chunk");
            assert_eq!(
                data2.as_ref(),
                second_chunk.as_bytes(),
                "{path} second chunk"
            );
        }
    }

    fn async_stream_channel(
        rx: tokio::sync::mpsc::Receiver<Result<String, std::io::Error>>,
    ) -> impl futures::Stream<Item = Result<String, std::io::Error>> {
        futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
    }

    #[tokio::test]
    async fn compression_layer_skips_video_archives_binary_and_git_streams() {
        use axum::{Router, http::header, routing::get};

        let payload = "a".repeat(2048);
        for (path, content_type, with_accept_ranges) in [
            ("/media/clip.mp4", "video/mp4", true),
            ("/agent-kit.tar.gz", "application/gzip", false),
            ("/artifacts/bin", "application/octet-stream", false),
            (
                "/git/upload-pack",
                "application/x-git-upload-pack-result",
                false,
            ),
        ] {
            let body = payload.clone();
            let app = Router::new()
                .route(
                    path,
                    get(move || {
                        let body = body.clone();
                        async move {
                            let mut response =
                                ([(header::CONTENT_TYPE, content_type)], body).into_response();
                            if with_accept_ranges {
                                response.headers_mut().insert(
                                    header::ACCEPT_RANGES,
                                    axum::http::HeaderValue::from_static("bytes"),
                                );
                            }
                            response
                        }
                    }),
                )
                .layer(super::compression_layer());

            use axum::response::IntoResponse;
            let response = app
                .oneshot(
                    Request::get(path)
                        .header(header::ACCEPT_ENCODING, "br, gzip")
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert!(
                response.headers().get(header::CONTENT_ENCODING).is_none(),
                "{path} ({content_type}) must not be compressed"
            );
            if with_accept_ranges {
                assert_eq!(
                    response
                        .headers()
                        .get(header::ACCEPT_RANGES)
                        .and_then(|v| v.to_str().ok()),
                    Some("bytes"),
                    "{path} must preserve Accept-Ranges: bytes"
                );
            }
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body");
            assert_eq!(bytes.len(), payload.len(), "{path} length preserved");
        }
    }
}

#[cfg(test)]
mod health_tests {
    use super::{health_response, health_routes};
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn release_health_header_requires_the_validated_installed_snapshot() {
        use crate::system_updates::features::{InstalledRelease, Snapshot};
        use serde_json::json;
        let snapshot = |value| {
            serde_json::from_value::<InstalledRelease>(value)
                .ok()
                .and_then(|release| release.into_status().ok())
                .map(|status| Snapshot::installed(Some(&status)))
        };
        for (value, expected) in [
            (None, None),
            (
                Some(
                    json!({"track":"developer-preview","release_id":"r1","manifest_digest":"invalid","feature_flags":{}}),
                ),
                None,
            ),
            (
                Some(
                    json!({"track":"developer-preview","release_id":"r1","manifest_digest":"a".repeat(64),"generation":2,"component_versions":{"studio":"0.1.11"},"target":"docker-linux-arm64","feature_flags":{}}),
                ),
                Some("a".repeat(64)),
            ),
        ] {
            let response = health_response(
                value.and_then(snapshot),
                &crate::release_health::Counters::new(),
            );
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get("x-system-release-digest")
                    .map(|value| value.to_str().unwrap()),
                expected.as_deref()
            );
            assert!(
                axum::body::to_bytes(response.into_body(), 16)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[tokio::test]
    async fn native_load_balancer_health_and_existing_probe_are_compatible() {
        let router =
            health_routes::<()>(std::sync::Arc::new(crate::release_health::Counters::new()));
        for (path, expected) in [
            ("/health", StatusCode::OK),
            ("/healthz", StatusCode::NO_CONTENT),
            ("/version", StatusCode::OK),
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("health response");
            assert_eq!(response.status(), expected, "health route {path}");
            assert_eq!(response.headers()["cache-control"], "no-store", "{path}");
        }
    }
}

pub mod team_messages;
pub mod team_work;
pub mod thread_conversation;
