//! Source owns project repositories and source finalization. Repository access
//! does not depend on enabling managed builds, publication, or deployment.
mod config;
pub use config::{Provider, RepositoryBinding};
mod bindings;
mod github;
pub(crate) use bindings::thread_repositories;
pub(crate) use github::github_providers_in;

use crate::AppState;
use axum::{Router, routing::put};

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/projects/{project}/repositories",
        put(github::select),
    )
}
