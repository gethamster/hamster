// The env test sets process environment, which is `unsafe` since edition 2024.
#![cfg_attr(test, allow(unsafe_code))]
//! Foundations shared by every Studio crate: the application error, HTTP middleware,
//! operation ids, backend credentials and project bindings.

pub mod credentials;
pub mod db_pool;
pub mod env;
pub mod error;
pub mod http;
pub mod model_access_config;
pub mod model_access_vertex_config;
pub mod operation_ids;
pub mod project_bindings;
pub mod turn_failure;
