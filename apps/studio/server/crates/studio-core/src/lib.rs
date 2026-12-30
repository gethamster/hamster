// The env test sets process environment, which is `unsafe` since edition 2024.
#![cfg_attr(test, allow(unsafe_code))]
//! Foundations shared by every Studio crate: the application error, HTTP middleware,
//! operation ids, backend credentials and project bindings.

pub mod agent_connect;
pub mod column_seal;
pub mod credentials;
pub mod db_pool;
pub mod env;
pub mod error;
pub mod failed_event;
pub mod http;
pub mod message_seal;
pub mod model_access_config;
pub mod model_access_vertex_config;
pub mod notification_levels;
pub mod onboarding;
pub mod operation_ids;
pub mod project_bindings;
pub mod restored;
pub mod turn_failure;
pub mod verdict;

/// The product name people and agents read, as a literal for `concat!`. Rename the product
/// here only: identifiers, paths, wire keys and stored data keep their own names.
#[macro_export]
macro_rules! product_name {
    () => {
        "Hamster"
    };
}

/// The product name people and agents read; see [`product_name!`].
pub const PRODUCT_NAME: &str = product_name!();
