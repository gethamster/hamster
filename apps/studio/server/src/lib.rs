pub mod agent_access;
pub mod auth;
pub mod authz;
pub mod coding_subscriptions;
pub mod config;
pub mod documents;
pub mod error;
mod http;
pub mod integrations;
pub mod intelligence;
pub mod knowledge_files;
pub mod model_access;
pub mod workspace;

use axum::{Router, extract::DefaultBodyLimit, routing::get};
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::{
    services::{ServeDir, ServeFile},
    trace::TraceLayer,
};

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<config::Config>,
    pub authz: Arc<authz::Authorization>,
    pub documents: Arc<documents::DocumentHub>,
}

fn health_routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/health", get(|| async { axum::http::StatusCode::OK }))
        .route(
            "/healthz",
            get(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
}

pub fn router(state: AppState) -> Router {
    let web = ServeDir::new(&state.config.web_dir)
        .not_found_service(ServeFile::new(state.config.web_dir.join("index.html")));
    Router::new()
        .merge(health_routes())
        .merge(auth::router())
        .merge(agent_access::router())
        .merge(integrations::external_agents::router())
        .merge(authz::router())
        .merge(coding_subscriptions::router())
        .merge(model_access::router())
        .merge(documents::router())
        .merge(knowledge_files::router())
        .merge(team_work::minion::router())
        .merge(integrations::router())
        .merge(intelligence::router())
        .merge(workspace::router())
        .fallback_service(web)
        .layer(axum::middleware::from_fn(http::boundary))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::http::Request<axum::body::Body>| {
            tracing::info_span!("http", method = %request.method(), path = request.uri().path())
        }))
        .with_state(state)
}

#[cfg(test)]
mod health_tests {
    use super::health_routes;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn native_load_balancer_health_and_existing_probe_are_compatible() {
        let router = health_routes::<()>();
        for (path, expected) in [
            ("/health", StatusCode::OK),
            ("/healthz", StatusCode::NO_CONTENT),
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
        }
    }
}

pub mod team_work;
