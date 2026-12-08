pub(crate) mod clients;
pub(crate) mod conversations;
pub mod current_owner;
pub use conversations::admission::{
    dispatch_one as dispatch_chief_message, dispatch_wake as chief_dispatch_wake,
};
/// Copies recently active harness sessions into Studio's transcript (ADR 0008).
pub use conversations::transcripts::{
    Backfill as TranscriptBackfill, backfill as backfill_transcripts,
    sync_due as sync_conversation_transcripts,
};
pub(crate) mod delivery;
pub(crate) use delivery::dispatch_human;
pub mod external_agents;
pub(crate) mod external_decisions;
pub(crate) mod operations;
pub(crate) mod runtime_owners;
pub(crate) mod sandbox_access;
mod tools;
pub fn router() -> axum::Router<crate::AppState> {
    conversations::router()
        .merge(tools::router())
        .merge(external_decisions::router())
        .merge(sandbox_access::router())
}
pub use delivery::{
    PreloadedThread, dispatch, dispatch_protected_in_connection, inspect_signals, project_thread,
    project_thread_with_preloaded, source_resource_ids,
};
pub(crate) use studio_core::project_bindings::{
    keep_telemetry_scope, repositories as configured_repositories,
    required as required_project_binding, telemetry_scope,
};
pub fn validate_project_binding(
    org: uuid::Uuid,
    tenant: &str,
    project: &str,
) -> crate::error::AppResult<()> {
    studio_core::project_bindings::validate(org, tenant, project)
}
