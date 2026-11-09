use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("Sign in to continue.")]
    Unauthorized,
    #[error("Your sign-in attempt expired. Start again.")]
    LoginExpired,
    #[error("Sign in again to manage identity security.")]
    ReauthenticationRequired,
    #[error("You do not have access to this action.")]
    Forbidden,
    #[error("The requested item was not found.")]
    NotFound,
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("This conversation has ended. Start a new conversation to continue.")]
    AgentSessionEnded,
    /// The agent has not yet made a new session ready; the message was not delivered.
    #[error("The agent session is starting. Retry with the same operation ID.")]
    AgentSessionStarting,
    #[error("{0}")]
    Unavailable(String),
    /// Something only an operator can install or configure is missing; retrying won't help.
    #[error("{0}")]
    NotConfigured(String),
    /// A per-resource rate limit; retry after an hour at most.
    #[error("{0}")]
    TooMany(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match &self {
            Self::LoginExpired => (StatusCode::CONFLICT, self.to_string()),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, self.to_string()),
            Self::ReauthenticationRequired => (StatusCode::FORBIDDEN, self.to_string()),
            Self::Forbidden => (StatusCode::FORBIDDEN, self.to_string()),
            Self::NotFound => (StatusCode::NOT_FOUND, self.to_string()),
            Self::Invalid(message) => (StatusCode::BAD_REQUEST, message.clone()),
            Self::Conflict(message) => (StatusCode::CONFLICT, message.clone()),
            Self::AgentSessionEnded => (StatusCode::GONE, self.to_string()),
            Self::AgentSessionStarting => (StatusCode::SERVICE_UNAVAILABLE, self.to_string()),
            Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message.clone()),
            Self::NotConfigured(message) => (StatusCode::NOT_IMPLEMENTED, message.clone()),
            Self::TooMany(message) => (StatusCode::TOO_MANY_REQUESTS, message.clone()),
            Self::Database(_) | Self::Internal(_) => {
                tracing::error!(error = %self, "request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The request could not be completed.".into(),
                )
            }
        };
        let mut body = json!({"error":message});
        if matches!(self, Self::ReauthenticationRequired) {
            body["code"] = json!("reauthentication_required");
        }
        if matches!(self, Self::LoginExpired) {
            body["code"] = json!("login_expired");
        }
        if matches!(self, Self::AgentSessionEnded) {
            body["code"] = json!("agent_session_ended");
        }
        (status, Json(body)).into_response()
    }
}
