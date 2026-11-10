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
mod flows;
pub(crate) mod repositories;
pub mod tokens;

use crate::AppState;
use axum::{
    Router,
    routing::{delete, get, post},
};

pub use app::GitHubApp;
pub(crate) use flows::begin_install;

/// Validate the optional GitHub App configuration at startup. A shared callback
/// that can never return to `public_origin` does not stop startup: it is logged
/// here, and settings and readiness report GitHub as unusable with the reason.
pub fn require(public_origin: &str) -> anyhow::Result<()> {
    if let Some(problem) =
        GitHubApp::from_env()?.and_then(|app| app.callback_problem(public_origin))
    {
        tracing::error!("{problem}");
    }
    Ok(())
}

/// Stop startup only when whoever holds the App's key answers that it holds
/// another App than this Studio's settings name. Any other failure lets Studio
/// serve: a sandbox access holding no App and an answer outside the contract
/// were already logged at error level, unreachable, 5xx or 429 is a warning, and
/// every GitHub call checks again first, showing GitHub as not configured or
/// unavailable until the check passes.
pub async fn verify() -> anyhow::Result<()> {
    match GitHubApp::get() {
        Some(app) => verified(app).await,
        None => Ok(()),
    }
}

async fn verified(app: &GitHubApp) -> anyhow::Result<()> {
    match app.authority.verify().await {
        Ok(()) => Ok(()),
        Err(error @ access::Unverified::AnotherApp) => {
            Err(anyhow::Error::new(crate::error::AppError::from(error)))
        }
        Err(access::Unverified::Failed(crate::error::AppError::NotConfigured(_))) => Ok(()),
        Err(access::Unverified::Failed(error)) => {
            tracing::warn!(%error, "the GitHub App's holder could not be checked yet");
            Ok(())
        }
    }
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
}
