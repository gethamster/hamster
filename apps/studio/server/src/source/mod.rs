//! Source owns project repositories and source finalization. Repository access
//! does not depend on enabling managed builds, publication, or deployment.
mod config;
pub use config::{Provider, RepositoryBinding};
mod bindings;
mod github;
mod github_observer;
mod our_git;
mod providers;
mod revisions;
mod selection;
mod status;
pub(crate) use bindings::thread_repositories;
pub(crate) use providers::providers_in;

use crate::AppState;
use axum::{
    Router,
    routing::{get, post, put},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source/github/refresh",
            post(github_observer::refresh),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source/merged-revisions",
            get(revisions::recent),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source",
            get(status::get),
        )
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
