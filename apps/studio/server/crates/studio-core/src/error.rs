use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub type AppResult<T> = Result<T, AppError>;

/// Why a GitHub repository waits for its binder, the member who chose it.
/// Callers that skip a waiting repository match this, never its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinderWait {
    /// The binder has no GitHub account linked where the App's key is held.
    MustLink,
    /// The binder is no longer in Studio.
    Gone,
}

impl std::fmt::Display for BinderWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::MustLink => {
                "The member who added this repository is not authorized with GitHub where the App's key is held."
            }
            Self::Gone => {
                "The member who added this repository is no longer in Studio; an organization admin who can push to it can name the selected repository again to bind it."
            }
        })
    }
}

impl From<BinderWait> for AppError {
    fn from(wait: BinderWait) -> Self {
        Self::BinderWaiting(wait)
    }
}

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
    /// A thread message permission refusal, for card recovery text.
    /// Its transport status and message remain the same as `Forbidden`.
    #[error("You do not have access to this action.")]
    ThreadMessagePermission {
        /// `None` when a post-commit refusal does not identify the missing permission.
        permission: Option<&'static str>,
        /// Only the command owner sets this after committing the thread message.
        message_committed: bool,
    },
    #[error("The requested item was not found.")]
    NotFound,
    #[error("{0}")]
    Invalid(String),
    /// Source cannot select a repository until the member refreshes GitHub reach.
    #[error("{0}")]
    SourceGitHubReach(String),
    #[error("{0}")]
    Conflict(String),
    /// A conflict whose body also names the call that resolves it (`recovery`).
    #[error("{message}")]
    ConflictWithRecovery { message: String, recovery: String },
    #[error(
        "The hosted model is not enrolled for this instance. Ask your instance operator to enroll it."
    )]
    HostedModelNotEnrolled,
    #[error(
        "This installation's hosted model transport does not support the selected provider yet."
    )]
    ProviderNotSupportedOnHostedTransport,
    #[error(
        "Your provider is connected, but this hosted instance is not configured to use personal API keys. Ask your instance operator to enable provider transport."
    )]
    HostedProviderTransportNotConfigured,
    #[error(
        "This organization has no hosted model turned on. Ask an administrator to turn one on."
    )]
    HostedModelNotTurnedOn,
    #[error(
        "Studio can’t add this organization’s AI model connection. Ask your instance operator."
    )]
    PlatformConnectionNotAdded,
    #[error(
        "This organization’s selected AI model connection doesn’t work on this instance. Ask an administrator to select the platform connection again."
    )]
    PlatformConnectionReselect,
    #[error("This installation used its model budget. Ask an administrator to raise the budget.")]
    InstallationModelBudgetUsed,
    /// The conversation's own window. It ends `duration_seconds` after its first call, and
    /// the next call opens a new one for the same conversation, so a later try works.
    #[error("This conversation has used its model allowance for now. Try again later.")]
    ConversationModelBudgetUsed,
    /// The instance's aggregate window, shared by every conversation. Its length is
    /// configurable, so the sentence names none.
    #[error(
        "This instance has used its model allowance for now. Try again later. If it keeps happening, ask your instance operator to raise it."
    )]
    InstanceModelBudgetUsed,
    /// One model call's input is above the per-call ceiling. Its input is the conversation's
    /// history and the files of the message being sent; earlier files are named, not resent.
    #[error(
        "This message and the conversation before it are too large for one model call. Send it again with fewer or smaller files. If it still fails, the conversation is too long to continue."
    )]
    ModelRequestTooLarge,
    /// A GitHub repository waits for its binder: work that can skip it does.
    #[error("{0}")]
    BinderWaiting(BinderWait),
    /// The member has no GitHub reach recorded where the App's key is held, so
    /// nothing is listed for them until they connect GitHub or reconnect it once.
    // It shares `BinderWait::MustLink`'s words, which clients already show.
    #[error("{}", BinderWait::MustLink)]
    MustLinkGitHub,
    #[error("This conversation has ended. Start a new conversation to continue.")]
    AgentSessionEnded,
    /// The agent has not yet made a new session ready; the message was not delivered.
    #[error("The agent session is starting. Retry with the same operation ID.")]
    AgentSessionStarting,
    /// No connection to the agent was made, or the relay in front of it had no agent to
    /// give the message to (a restart or a release); the message was not delivered.
    #[error("The agent did not receive the message. Retry with the same operation ID.")]
    AgentUnreachable,
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    WorkspaceStartFailed(String),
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

impl AppError {
    /// The code of a model refusal a person can act on. The agent turns exactly these
    /// into a typed refusal, and the web shows each one's sentence (its `#[error]` text).
    pub fn model_refusal_code(&self) -> Option<&'static str> {
        Some(match self {
            Self::HostedModelNotEnrolled => "hosted_model_not_enrolled",
            Self::ProviderNotSupportedOnHostedTransport => {
                "provider_not_supported_on_hosted_transport"
            }
            Self::HostedProviderTransportNotConfigured => {
                "hosted_provider_transport_not_configured"
            }
            Self::HostedModelNotTurnedOn => "hosted_model_not_turned_on",
            Self::PlatformConnectionNotAdded => "platform_connection_not_added",
            Self::PlatformConnectionReselect => "platform_connection_reselect",
            Self::InstallationModelBudgetUsed => "installation_model_budget_used",
            Self::ConversationModelBudgetUsed => "conversation_model_budget_used",
            Self::InstanceModelBudgetUsed => "instance_model_budget_used",
            Self::ModelRequestTooLarge => "model_request_too_large",
            _ => return None,
        })
    }

    /// Every model refusal a person can act on.
    pub fn model_refusals() -> [Self; 10] {
        [
            Self::HostedModelNotEnrolled,
            Self::ProviderNotSupportedOnHostedTransport,
            Self::HostedProviderTransportNotConfigured,
            Self::HostedModelNotTurnedOn,
            Self::PlatformConnectionNotAdded,
            Self::PlatformConnectionReselect,
            Self::InstallationModelBudgetUsed,
            Self::ConversationModelBudgetUsed,
            Self::InstanceModelBudgetUsed,
            Self::ModelRequestTooLarge,
        ]
    }

    /// The model refusal Studio answers with `code`; its text is the sentence a person reads.
    pub fn model_refusal(code: &str) -> Option<Self> {
        Self::model_refusals()
            .into_iter()
            .find(|refusal| refusal.model_refusal_code() == Some(code))
    }

    /// The refusal a failed turn's event (`turn.failed`, `session.failed`) carries for the
    /// person: a failed model call whose `details.personFacingReason` is one of these codes.
    /// The event's `message` is the agent's text and is never shown.
    pub fn failed_turn_refusal(data: &serde_json::Value) -> Option<Self> {
        matches!(
            data["code"].as_str(),
            Some("MODEL_CALL_FAILED" | "MODEL_SELECTION_FAILED")
        )
        .then(|| data["details"]["personFacingReason"].as_str())
        .flatten()
        .and_then(Self::model_refusal)
    }

    /// The status and JSON body this error answers with.
    pub fn answer(&self) -> (StatusCode, serde_json::Value) {
        let (status, message) = match self {
            Self::LoginExpired => (StatusCode::CONFLICT, self.to_string()),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, self.to_string()),
            Self::ReauthenticationRequired => (StatusCode::FORBIDDEN, self.to_string()),
            Self::Forbidden | Self::ThreadMessagePermission { .. } => {
                (StatusCode::FORBIDDEN, self.to_string())
            }
            Self::NotFound => (StatusCode::NOT_FOUND, self.to_string()),
            Self::Invalid(message) | Self::SourceGitHubReach(message) => {
                (StatusCode::BAD_REQUEST, message.clone())
            }
            Self::Conflict(message) | Self::ConflictWithRecovery { message, .. } => {
                (StatusCode::CONFLICT, message.clone())
            }
            Self::HostedModelNotEnrolled
            | Self::ProviderNotSupportedOnHostedTransport
            | Self::HostedProviderTransportNotConfigured
            | Self::HostedModelNotTurnedOn
            | Self::PlatformConnectionNotAdded
            | Self::PlatformConnectionReselect
            | Self::InstallationModelBudgetUsed
            | Self::ConversationModelBudgetUsed
            | Self::InstanceModelBudgetUsed
            | Self::ModelRequestTooLarge => (StatusCode::CONFLICT, self.to_string()),
            Self::BinderWaiting(_) | Self::MustLinkGitHub => {
                (StatusCode::CONFLICT, self.to_string())
            }
            Self::AgentSessionEnded => (StatusCode::GONE, self.to_string()),
            Self::AgentSessionStarting | Self::AgentUnreachable => {
                (StatusCode::SERVICE_UNAVAILABLE, self.to_string())
            }
            Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message.clone()),
            Self::WorkspaceStartFailed(message) => (StatusCode::FAILED_DEPENDENCY, message.clone()),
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
        if let Some(code) = self.model_refusal_code() {
            body["code"] = json!(code);
            body["retryable"] = json!(false);
        }
        if let Self::ConflictWithRecovery { recovery, .. } = self {
            body["recovery"] = json!(recovery);
        }
        if matches!(self, Self::ReauthenticationRequired) {
            body["code"] = json!("reauthentication_required");
        }
        if matches!(self, Self::LoginExpired) {
            body["code"] = json!("login_expired");
        }
        if matches!(self, Self::AgentSessionStarting) {
            body["code"] = json!("agent_session_starting");
            body["retryable"] = json!(true);
        }
        if matches!(self, Self::AgentUnreachable) {
            body["code"] = json!("agent_unreachable");
            body["retryable"] = json!(true);
        }
        if matches!(self, Self::AgentSessionEnded) {
            body["code"] = json!("agent_session_ended");
        }
        if matches!(self, Self::WorkspaceStartFailed(_)) {
            body["code"] = json!("workspace_start_failed");
        }
        (status, body)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, body) = self.answer();
        (status, Json(body)).into_response()
    }
}
