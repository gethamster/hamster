pub(crate) mod clients;
pub(crate) mod conversations;
pub(crate) mod delivery;
pub(crate) use delivery::dispatch_human;
pub mod external_agents;
pub(crate) mod external_decisions;
pub(crate) mod operations;
mod project_bindings;
mod sandbox_access;
pub(crate) mod runtime_owners;
mod tools;
pub fn router() -> axum::Router<crate::AppState> {
    conversations::router()
        .merge(tools::router())
        .merge(external_decisions::router())
        .merge(sandbox_access::router())
}
pub use delivery::{
    dispatch, dispatch_protected_in_connection, inspect_signals, project_thread,
    source_resource_ids,
};
pub(crate) use project_bindings::{
    repositories as configured_repositories, required as required_project_binding,
    resolve_repository,
};
pub fn validate_project_binding(
    org: uuid::Uuid,
    tenant: &str,
    project: &str,
) -> crate::error::AppResult<()> {
    project_bindings::validate(org, tenant, project)
}
