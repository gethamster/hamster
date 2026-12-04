// Smoke tests set process environment, which is `unsafe` since edition 2024; each runs alone.
#![cfg_attr(test, allow(unsafe_code))]
pub use studio_core::{error, http};
pub use studio_identity::{
    AppState, agent_access, auth, authz, coding_subscriptions, config, sandbox_access,
};
pub mod agent_kit;
pub mod alerts;
pub mod chat;
pub mod cli;
pub mod db_lock;
pub mod db_watch;
pub mod delivery_settings;
pub mod dependency_preparations;
pub mod evidence_support;
pub mod github;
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
pub mod provider_models;
pub mod providers;
pub mod proxy_child;
mod release_health;
pub(crate) mod repeated_warning;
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
pub mod vocabulary;
pub mod webhooks;
pub mod workspace;

use axum::{Router, extract::DefaultBodyLimit, routing::get};
use tower_http::{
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

/// Canonical path-based share URL for a thread (`/threads/{id}` → `/#thread={id}`).
/// Uses a temporary redirect so OIDC login flows and SPA hash routing work unchanged.
/// Non-UUID ids return 404 rather than a plain-text extractor 400.
async fn redirect_thread_share(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Ok(uuid) = uuid::Uuid::parse_str(&id) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    axum::response::Redirect::temporary(&format!("/#thread={uuid}")).into_response()
}

/// Canonical path-based share URL for a change (`/projects/{project}/changes/{change}`).
async fn redirect_change_share(
    axum::extract::Path((project, change)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Ok(project) = uuid::Uuid::parse_str(&project) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    let raw_id = change.strip_prefix("submission:").unwrap_or(&change);
    let Ok(submission) = uuid::Uuid::parse_str(raw_id) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    axum::response::Redirect::temporary(&format!(
        "/#releases?project={project}&change=submission%3A{submission}"
    ))
    .into_response()
}

/// Canonical path-based share URL for a knowledge document (`/projects/{project}/knowledge/{doc}`).
async fn redirect_knowledge_share(
    axum::extract::Path((project, doc)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let (Ok(project), Ok(doc)) = (
        uuid::Uuid::parse_str(&project),
        uuid::Uuid::parse_str(&doc),
    ) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    axum::response::Redirect::temporary(&format!("/#knowledge&project={project}&doc={doc}"))
        .into_response()
}

/// Canonical path-based share URL for a Signals incident (`/projects/{project}/incidents/{id}`).
async fn redirect_incident_share(
    axum::extract::Path((project, id)): axum::extract::Path<(String, String)>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let (Ok(project), Ok(id)) = (uuid::Uuid::parse_str(&project), uuid::Uuid::parse_str(&id))
    else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    axum::response::Redirect::temporary(&format!(
        "/#signals&view=incidents&signal={id}&project={project}"
    ))
    .into_response()
}

/// The web app. The identity provider's hosted login sends people to
/// `{origin}/login?authRequest=`, and OAuth consent lands on `/agent-consent`,
/// so those paths answer as the app with 200; other unknown paths still serve
/// the app shell with 404.
fn web_routes<S: Clone + Send + Sync + 'static>(web_dir: &std::path::Path) -> Router<S> {
    let index = ServeFile::new(web_dir.join("index.html"));
    Router::new()
        .route("/threads/{id}", get(redirect_thread_share))
        .route("/threads/{id}/", get(redirect_thread_share))
        .route(
            "/projects/{project}/changes/{change}",
            get(redirect_change_share),
        )
        .route(
            "/projects/{project}/changes/{change}/",
            get(redirect_change_share),
        )
        .route(
            "/projects/{project}/knowledge/{doc}",
            get(redirect_knowledge_share),
        )
        .route(
            "/projects/{project}/knowledge/{doc}/",
            get(redirect_knowledge_share),
        )
        .route(
            "/projects/{project}/incidents/{id}",
            get(redirect_incident_share),
        )
        .route(
            "/projects/{project}/incidents/{id}/",
            get(redirect_incident_share),
        )
        .route_service("/login", index.clone())
        .route_service("/agent-consent", index.clone())
        .fallback_service(ServeDir::new(web_dir).not_found_service(index))
        .layer(axum::middleware::from_fn(http::spa_headers))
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
        .merge(github::router())
        .merge(source::router())
        .merge(dependency_preparations::router())
        .merge(variables::router())
        .merge(delivery_settings::router())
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
            ("/assets/missing.js", StatusCode::NOT_FOUND),
        ] {
            let response = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), status, "{uri}");
        }
        let id = uuid::Uuid::new_v4();
        for uri in [format!("/threads/{id}"), format!("/threads/{id}/")] {
            let redirect = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(&uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT, "{uri}");
            assert_eq!(
                redirect.headers().get(axum::http::header::LOCATION).unwrap(),
                &format!("/#thread={id}")
            );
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
        for (uri, expected) in [
            (
                format!("/projects/{project}/changes/submission:{target}"),
                format!("/#releases?project={project}&change=submission%3A{target}"),
            ),
            (
                format!("/projects/{project}/changes/submission%3A{target}"),
                format!("/#releases?project={project}&change=submission%3A{target}"),
            ),
            (
                format!("/projects/{project}/changes/{target}/"),
                format!("/#releases?project={project}&change=submission%3A{target}"),
            ),
            (
                format!("/projects/{project}/knowledge/{target}"),
                format!("/#knowledge&project={project}&doc={target}"),
            ),
            (
                format!("/projects/{project}/knowledge/{target}/"),
                format!("/#knowledge&project={project}&doc={target}"),
            ),
            (
                format!("/projects/{project}/incidents/{target}"),
                format!("/#signals&view=incidents&signal={target}&project={project}"),
            ),
            (
                format!("/projects/{project}/incidents/{target}/"),
                format!("/#signals&view=incidents&signal={target}&project={project}"),
            ),
        ] {
            let redirect = super::web_routes::<()>(dir.path())
                .oneshot(Request::get(&uri).body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT, "{uri}");
            assert_eq!(
                redirect.headers().get(axum::http::header::LOCATION).unwrap(),
                &expected,
                "{uri}"
            );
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
