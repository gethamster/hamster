//! Source owns project repositories and source finalization. Repository access
//! does not depend on enabling managed builds, publication, or deployment.
pub(crate) mod agent;
mod config;
mod create;
pub(crate) mod export;
pub(crate) mod export_cache;
mod export_errors;
mod export_hosts;
mod export_import;
mod export_pulls;
pub(crate) mod follow;
mod import_remote;
pub use config::{Provider, RepositoryBinding};
pub use create::converge_policies;
mod bindings;
mod bundle;
mod catalog;
mod git;
pub(crate) mod repository_choice;
#[cfg(test)]
pub(crate) use git::tests::conflicting_branches;
mod git_mirror;
mod imports;
pub(crate) mod landing;
mod merge;
mod patch_budget;
pub use merge::run;
pub(crate) mod change_title;
pub(crate) mod changes;
pub(crate) mod github;
mod github_observer;
mod our_git;
pub(crate) use our_git::ensure_our_git_profile;
pub use our_git::listening_on;
pub(crate) mod evidence_check;
mod project_source;
mod providers;
pub(crate) mod raise;
pub(crate) mod readiness;
mod revisions;
mod selection;
mod thread_sign_in;
pub(crate) use changes::{
    CHANGE_STATES, ThreadChange, approve_as_member, change_as_member, change_for_actor,
    changes_as_member, changes_for_actor, github_thread_merge, keep_branch_heads,
    keep_change_counts, known_states, owning_project, raise_as_member, read_listed_checks,
    reject_as_member, submit_as_member, submit_thread_head, thread_changes,
};
pub(crate) use project_source::{ProjectSource, project_sources, project_sources_in};
pub(crate) use thread_sign_in::{
    is_thread_sign_in, may_write as may_write_thread_sign_in, retire as retire_thread_sign_ins,
};
mod first_run;
mod status;
pub(crate) mod submissions;
pub(crate) use bindings::{
    authorize_remote, checkpoint_directories, git_author, project_selection,
    require_our_git_access, require_our_git_access_in, require_repository_access,
    require_repository_access_in, restore_sources, thread_repositories, thread_source,
};
pub(crate) use git::{branch_subjects, hardened};
pub(crate) use providers::providers_in;

use crate::AppState;
use axum::{
    Router,
    routing::{get, post, put},
};

/// A read-only merge of two open changes in one authorized project repository.
pub(crate) async fn trial_merge(
    state: &AppState,
    org: uuid::Uuid,
    project: uuid::Uuid,
    repository: uuid::Uuid,
    heads: [&str; 2],
) -> crate::error::AppResult<Vec<String>> {
    let binding = submissions::project_repository(state, org, project, repository).await?;
    let remote = binding
        .and_then(|b| b.remote)
        .ok_or(crate::error::AppError::NotFound)?;
    git::Checkout::trial_merge(&remote, heads).await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/organizations/{org}/projects/{project}/first-run", get(first_run::get))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes", get(changes::list_http))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes/{id}", get(changes::detail_http))
        .route("/api/v1/admin/organizations/{org}/releases/changes/{id}/project", get(changes::project_of))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes/{id}/review", post(changes::review))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes/{id}/verdict-refresh", post(changes::refresh_verdict))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes/{id}/approve", post(changes::approve))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/changes/{id}/reject", post(changes::reject))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/imports/{commit}", get(imports::review))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/imports", post(imports::approve))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/installation", post(our_git::enroll_installation))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/create", post(create::create))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/available", get(catalog::list))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/submissions/{id}", get(submissions::detail))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/submissions", get(submissions::list).post(submissions::submit))
        .route("/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/submissions/{id}/approve", post(submissions::approve))
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export",
            put(export::save).patch(export::set_mode).delete(export::remove),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export/force-sync",
            post(export::force_sync),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export/import",
            post(export_import::import),
        )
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
            "/api/v1/admin/organizations/{org}/projects/{project}/repositories/{installation}/{repository}/branches",
            get(github::branches),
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
