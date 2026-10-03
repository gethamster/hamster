pub mod agent_access;
pub mod auth;
pub mod authz;
pub mod config;
pub mod documents;
pub mod error;
mod http;
pub mod integrations;
pub mod intelligence;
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

pub fn router(state: AppState) -> Router {
    let web = ServeDir::new(&state.config.web_dir)
        .not_found_service(ServeFile::new(state.config.web_dir.join("index.html")));
    Router::new()
        .route("/healthz", get(|| async { axum::http::StatusCode::NO_CONTENT }))
        .merge(auth::router())
        .merge(agent_access::router())
        .merge(integrations::external_agents::router())
        .merge(authz::router())
        .merge(documents::router())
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
