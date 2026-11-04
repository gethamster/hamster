//! Source owns project repositories and source finalization. Repository access
//! does not depend on enabling managed builds, publication, or deployment.
mod config;
pub use config::{Provider, RepositoryBinding};
mod github;
pub(crate) use github::{github_providers_in, thread_repositories};

use crate::AppState;
use axum::{Router, routing::put};

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/projects/{project}/repositories",
        put(github::select),
    )
}
