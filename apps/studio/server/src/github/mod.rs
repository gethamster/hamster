//! GitHub connections through the installation's GitHub App.
//!
//! Organizations connect App installations and choose, per project, the
//! repositories thread environments work on. Members link their own GitHub
//! account so the changes their threads push are authored by them. Studio keeps
//! identities and selections only: installation tokens are minted on demand and
//! written to the gateway, and a member's user token goes straight to their
//! gateway provider, which refreshes it itself.
pub mod app;
mod flows;
mod repositories;
pub mod tokens;

use crate::AppState;
use axum::{
    Router,
    routing::{delete, get, post, put},
};

pub use app::GitHubApp;

/// Validate the optional GitHub App configuration at startup.
pub fn require() -> anyhow::Result<()> {
    GitHubApp::from_env().map(|_| ())
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/github/account",
            get(flows::account).delete(flows::unlink),
        )
        .route("/api/v1/github/account/link", post(flows::link))
        .route("/api/v1/github/callback", get(flows::callback))
        .route(
            "/api/v1/admin/organizations/{org}/github",
            get(repositories::overview),
        )
        .route(
            "/api/v1/admin/organizations/{org}/github/installations",
            post(flows::install),
        )
        .route(
            "/api/v1/admin/organizations/{org}/github/installations/{installation}",
            delete(repositories::disconnect),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/repositories",
            put(repositories::select),
        )
}
