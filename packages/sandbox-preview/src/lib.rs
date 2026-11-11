//! Browser previews confined to one current Studio user and sandbox generation.
mod backend;
pub mod config;
mod limits;
mod policy;
mod proto;
mod routes;
mod state;
mod transport;

use axum::{http::StatusCode, response::IntoResponse};
use std::{path::PathBuf, sync::Arc};

/// A terse boundary error that never exposes an upstream URL, header, body or credential.
/// The optional stable code marks an error that a client branches on.
#[derive(Debug)]
pub struct Error(StatusCode, &'static str, Option<&'static str>);
type Result<T> = std::result::Result<T, Error>;
impl Error {
    fn denied() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "Preview access is unavailable.",
            None,
        )
    }
    fn not_found() -> Self {
        Self(
            StatusCode::NOT_FOUND,
            "Preview access is unavailable.",
            None,
        )
    }
    fn unavailable() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "Preview access is unavailable.",
            None,
        )
    }
    fn bad_request() -> Self {
        Self(StatusCode::BAD_REQUEST, "Invalid preview request.", None)
    }
    fn conflict() -> Self {
        Self(StatusCode::CONFLICT, "Create a new preview request.", None)
    }
    fn limited() -> Self {
        Self(
            StatusCode::TOO_MANY_REQUESTS,
            "Preview limit reached. Try again later.",
            None,
        )
    }
    /// The cap on open preview sessions, which waiting out a sandbox's wake does not lift.
    /// The open page stops waiting on its `sessions_full` code.
    fn sessions_full() -> Self {
        Self(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many previews are open. Try again later.",
            Some("sessions_full"),
        )
    }
    fn threads_unavailable() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "Thread previews are not set up for this team.",
            None,
        )
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> axum::response::Response {
        platform_telemetry::failure(
            if self.0.is_server_error() {
                "platform_error"
            } else {
                "rejected"
            },
            self.2.unwrap_or(if self.0.is_server_error() {
                "unavailable"
            } else {
                "request_rejected"
            }),
            "sandbox-preview",
            self.1,
        );
        let mut body = serde_json::json!({"error":self.1});
        if let Some(code) = self.2 {
            body["code"] = code.into();
        }
        let mut response = (self.0, axum::Json(body)).into_response();
        response
            .headers_mut()
            .insert("cache-control", "no-store".parse().expect("fixed header"));
        response
    }
}

/// Immutable startup configuration plus bounded, process-local admission state.
#[derive(Clone)]
pub struct App {
    config: Arc<config::Config>,
    backend: backend::SharedBackend,
    store: Arc<state::Store>,
    limits: limits::Limits,
    web: PathBuf,
}
impl App {
    /// Construct the trusted HTTP transport and empty session state.
    pub fn new(config: config::Config, web: PathBuf) -> Self {
        let backend = Arc::new(backend::LiveBackend::new(&config));
        Self {
            config: Arc::new(config),
            backend,
            store: Default::default(),
            limits: Default::default(),
            web,
        }
    }
    /// Expire abandoned tickets and credentials, including when no HTTP client is active.
    pub fn reap(&self) {
        if self.store.reap().is_err() {
            tracing::error!("preview state maintenance failed");
        }
    }
}
pub use routes::{control as control_router, public as public_router};

#[cfg(test)]
mod browser_tests;
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wire_tests;
