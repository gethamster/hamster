//! GitHub connections through the installation's GitHub App.
//!
//! Organizations connect App installations and choose, per project, the
//! repositories thread environments work on. Members link their own GitHub
//! account so the changes their threads push are authored by them. Studio keeps
//! identities and selections only: installation tokens are minted on demand and
//! written to the gateway, and a member's user token goes straight to their
//! gateway provider, which refreshes it itself.
pub(crate) mod access;
pub mod app;
pub(crate) mod authority;
pub(crate) mod cache;
pub(crate) mod device;
/// Finishes GitHub device codes members started; `studio serve` and the local stack run it.
pub use device::run as run_device_codes;
mod device_store;
mod flows;
pub(crate) mod jwks;
pub(crate) mod own_app;
pub(crate) mod repositories;
mod source_hint;
pub mod tokens;
pub(crate) mod webhook;

use crate::AppState;
use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, post},
};

pub use app::GitHubApp;
pub(crate) use flows::{LinkedAccount, also_linked_by, begin_install, begin_link, linked_account};

#[cfg(test)]
pub(crate) fn install_fixture(github: app::GitHub) -> anyhow::Result<()> {
    github.install()
}

/// Set up this process's GitHub App from Studio's settings, once, at start-up.
/// A partial set of Studio's own settings stops start-up; with none of them the
/// App is learned from sandbox access at its first use, so nothing here waits
/// on the network. A shared callback that can never return to `public_origin`
/// does not stop start-up: it is logged when the App is built, and settings and
/// readiness report GitHub as unusable with the reason.
pub fn start(public_origin: &str) -> anyhow::Result<()> {
    app::GitHub::new(GitHubApp::source(public_origin)?, public_origin)
        .with_webhook_secret(app::GitHub::webhook_secret_from_env()?)
        .install()
}

/// `https://github.com/<owner>/<repo>/pull/<n>` as (`owner/repo`, n).
pub(crate) fn pull_request_number(url: &str) -> Option<(String, u64)> {
    let (name, number) = url
        .strip_prefix("https://github.com/")?
        .split_once("/pull/")?;
    Some((name.to_owned(), number.parse().ok()?))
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
            "/api/v1/github/webhook",
            post(webhook::receive).layer(DefaultBodyLimit::max(webhook::BODY_LIMIT)),
        )
        .route(
            "/api/v1/admin/github/app",
            get(own_app::show).put(own_app::put).delete(own_app::delete),
        )
        .route("/api/v1/admin/github/app/manifest", post(own_app::manifest))
        .route("/api/v1/admin/github/app/created", get(own_app::created))
        .route(
            "/api/v1/admin/github/app/disconnect",
            post(own_app::disconnect),
        )
        .route(
            "/api/v1/admin/organizations/{org}/github",
            get(repositories::overview),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/github",
            get(repositories::project_overview),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/chief/source-hint",
            post(source_hint::hint),
        )
        .route(
            "/api/v1/admin/organizations/{org}/github/installations",
            post(flows::install),
        )
        .route(
            "/api/v1/admin/organizations/{org}/github/installations/{installation}",
            delete(repositories::disconnect),
        )
}
