//! Source owns project repositories and source finalization. Repository access
//! does not depend on enabling managed builds, publication, or deployment.
mod config;
pub use config::{Provider, RepositoryBinding};
mod bindings;
mod github;
mod our_git;
mod providers;
mod selection;
pub(crate) use bindings::thread_repositories;
pub(crate) use providers::providers_in;

use crate::AppState;
use axum::{
    Router,
    routing::{post, put},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/repositories",
            put(github::select),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git",
            post(our_git::enroll),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/selection",
            put(selection::select),
        )
}
