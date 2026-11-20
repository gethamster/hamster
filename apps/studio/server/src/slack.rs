//! Slack direct path: each instance's own internal Slack app posts Events API calls to a
//! public route, and work started there reports back in the Slack thread it came from
//! (scopes/slack-direct-path-v1.md).
pub mod events;
pub mod install;
pub mod verify;

/// The public events route and the organization admin routes.
pub fn router() -> axum::Router<crate::AppState> {
    events::router().merge(install::router())
}
