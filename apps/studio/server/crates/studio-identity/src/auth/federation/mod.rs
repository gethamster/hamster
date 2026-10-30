//! Shared browser identity and a short-lived, tenant-bound session exchange.
pub mod config;
mod handoff;
mod identity;
mod oidc;
pub(super) mod routes;
pub use config::FederationConfig;
pub(super) use handoff::{tenant_session_active, valid_request};
pub(super) use identity::identity_session_active;
pub use routes::router;
pub(super) use routes::{callback, login};
