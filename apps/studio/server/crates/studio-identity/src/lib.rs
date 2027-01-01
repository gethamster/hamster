//! Studio identity and authority: sign-in, sessions and federation, authorization, agent
//! access, coding subscriptions, operator configuration and the shared application state.

pub mod agent_access;
pub mod auth;
pub mod authz;
pub mod chat_links;
pub mod coding_subscriptions;
pub mod config;
pub mod sandbox_access;
pub mod settings;

pub use studio_core::{error, http};

use sqlx::PgPool;
use std::sync::Arc;

/// State every Studio handler receives.
#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<config::Config>,
    pub authz: Arc<authz::Authorization>,
}

impl AppState {
    /// This state with [`authz::Authorization::sharing_revision`], for a transaction it allows.
    #[must_use]
    pub fn sharing_revision(&self) -> Self {
        Self {
            authz: Arc::new(self.authz.sharing_revision()),
            ..self.clone()
        }
    }
}
