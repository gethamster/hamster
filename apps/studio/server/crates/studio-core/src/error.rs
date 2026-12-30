use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub type AppResult<T> = Result<T, AppError>;

/// What a person reads for an invitation link whose code no longer works.
const INVITATION_LINK_DEAD: &str = "This invitation link no longer works. Sign in if you \
    already joined, or ask an administrator for a new invitation.";

/// What a person hears whose answer to Chief is recorded and could not be sent yet. It is an
/// [`AppError::Unavailable`] whose body also carries the code `answer_saved`, so the web app
/// shows it as a state and not as a failure.
pub const ANSWER_SAVED: &str = "Your answer is saved. Chief gets it as soon as it can be reached.";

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
                "The member who added this repository is no longer in Studio; an authorized member can name the selected repository again to bind it."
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
    #[error("Sign in again to manage your account security.")]
    ReauthenticationRequired,
    #[error("You do not have access to this action.")]
    Forbidden,
    /// A permission refusal whose sentence names what is missing and who can grant it.
    /// The same transport status as `Forbidden`.
    #[error("{0}")]
    ForbiddenBecause(String),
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
    /// Not found here, with the step that finds it: the same transport status as `NotFound`.
    #[error("{message}")]
    NotFoundWithRecovery { message: String, recovery: String },
    #[error("{0}")]
    Invalid(String),
    /// `Invalid` with a fixed code, so a caller can act on or count the refusal without its words.
    #[error("{message}")]
    InvalidCode { code: &'static str, message: String },
    #[error("{0}")]
    PasswordPolicy(String),
    #[error("The sign-in credentials or authenticator code are incorrect.")]
    AuthenticatorCode,
    /// Source cannot select a repository until the member refreshes GitHub reach.
    #[error("{0}")]
    SourceGitHubReach(String),
    #[error("{0}")]
    Conflict(String),
    /// A conflict whose body also names the call that resolves it (`recovery`).
    #[error("{message}")]
    ConflictWithRecovery { message: String, recovery: String },
    /// A new identity was asked for an address that already has an account. The sentence
    /// is the sign-in page's own (`Login.tsx`), so a form can place it on its email field.
    #[error("An account with this email already exists.")]
    ExistingAccount,
    /// A reset link's code the identity service will not take: wrong, expired or spent.
    /// The account site's sentence for the same refusal.
    #[error("This verification code no longer works or has expired. Request a new code.")]
    ResetCodeDead,
    /// An invitation link whose code the identity service will not take: wrong, used or
    /// expired, which it does not tell apart.
    #[error("{}", INVITATION_LINK_DEAD)]
    InvitationLinkDead,
    /// A mailed join link opened by a sign-in as an account other than the invited one.
    #[error(
        "This invitation is for another account. Sign in with the account that uses the invited email address."
    )]
    InvitationOtherAccount,
    /// A model refusal a person can act on: HTTP 409 with its code and sentence.
    #[error("{0}")]
    ModelRefusal(ModelRefusal),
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
    /// A person's answer to a question that ended (its session ended or its work moved on): it
    /// was not sent, and an ordinary message continues the conversation. The same status and
    /// code as [`AppError::AgentSessionEnded`].
    #[error("This question ended, so your answer was not sent. Send it as a message to carry on.")]
    AnswerSessionEnded,
    #[error("The native question's exact human responder is unavailable.")]
    QuestionResponderUnavailable,
    /// The agent has not yet made a new session ready; the message was not delivered.
    #[error("The agent session is starting. Retry with the same operation ID.")]
    AgentSessionStarting,
    #[error(
        "Chief's workspace agent is older than this Studio; reviews resume after the agent updates"
    )]
    KnowledgeReviewUnsupported,
    /// A participant's turn in someone else's Chief conversation, whose running agent is
    /// older than the signed speaker (agent-harness level 8): it would act as the starter,
    /// so it is not sent. Not retryable until the agent updates.
    #[error(
        "Only the person who started this conversation can steer it until Chief updates. Start your own conversation with Chief to ask now."
    )]
    SpeakerUnsupported,
    /// No connection to the agent was made, or the relay in front of it had no agent to
    /// give the message to (a restart or a release); the message was not delivered.
    #[error("The agent did not receive the message. Retry with the same operation ID.")]
    AgentUnreachable,
    /// The identity service gave no answer about the caller, so no handler ran. The
    /// answer carries the code of a call that was not received, and a service caller
    /// sends the same call again.
    #[error("The identity service did not answer. Try again.")]
    IdentityUnanswered,
    #[error("{0}")]
    Unavailable(String),
    /// Slack answered 429 and asked for `seconds` before the same call is tried again.
    #[error("{message}")]
    SlackRateLimited { message: String, seconds: u32 },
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

impl From<ModelRefusal> for AppError {
    fn from(refusal: ModelRefusal) -> Self {
        Self::ModelRefusal(refusal)
    }
}

/// Declares the model refusals from one table, so a refusal cannot have a code and be
/// missing from the list: each row is the variant, its code, whether the same call can
/// succeed later without anyone changing anything (`retryable`), and its sentence.
macro_rules! model_refusals {
    ($($(#[doc = $doc:literal])* $variant:ident: $code:literal, $retryable:literal, $sentence:expr;)+) => {
        /// A model refusal a person can act on. The agent passes exactly these codes on as a
        /// failed turn's `personFacingReason`, and the web app shows each one's sentence
        /// (`apps/studio/web/src/model-refusals.json`, checked against this table).
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ModelRefusal {
            $($(#[doc = $doc])* $variant,)+
        }
        impl ModelRefusal {
            /// Every model refusal, in this table's order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];
            pub fn code(self) -> &'static str {
                match self { $(Self::$variant => $code,)+ }
            }
            /// The body's `retryable`. Nothing retries on it automatically: the agent's
            /// typed refusal is never retried within the call (`budgets::admission_refusal`).
            pub fn retryable(self) -> bool {
                match self { $(Self::$variant => $retryable,)+ }
            }
            pub fn sentence(self) -> &'static str {
                match self { $(Self::$variant => $sentence,)+ }
            }
        }
    };
}

// Who can act is the operator, "the people who run this … installation" as
// `system_mcp/ontology.md` names them, with the product by the name the web app shows.
// An organization administrator is not named: no screen lets them act on these.
model_refusals! {
    HostedModelNotEnrolled: "hosted_model_not_enrolled", false,
        concat!("The hosted model isn’t enrolled on this installation. Ask the people who run this ", crate::product_name!(), " installation to enroll it.");
    ProviderNotSupportedOnHostedTransport: "provider_not_supported_on_hosted_transport", false,
        "This installation's hosted model transport does not support the selected provider yet.";
    HostedProviderTransportNotConfigured: "hosted_provider_transport_not_configured", false,
        concat!("Your provider is connected, but this installation isn’t set up to use personal API keys. Ask the people who run this ", crate::product_name!(), " installation to set that up.");
    HostedModelNotTurnedOn: "hosted_model_not_turned_on", false,
        concat!("This organization has no AI model selected. Ask the people who run this ", crate::product_name!(), " installation.");
    /// Also answers a derived connection that is active beside another selected Vertex
    /// connection: Studio serves only the derived one, and only the operator's replacement
    /// procedure changes which connections exist.
    PlatformConnectionNotAdded: "platform_connection_not_added", false,
        concat!(crate::product_name!(), " can’t use this organization’s AI model connection. Ask the people who run this ", crate::product_name!(), " installation.");
    /// The window of built-in coding on one thread. It ends `duration_seconds` after its
    /// first call, and the next call opens a new one, so a later try works. A conversation's
    /// own calls are counted and never refused; an earlier Studio refused them with this too.
    ConversationModelBudgetUsed: "conversation_model_budget_used", true,
        "This work reached its model limit for the hour. Try again later.";
    /// The instance's count of built-in coding calls, shared by every thread. An earlier
    /// Studio also answered a conversation's call with it.
    InstanceModelBudgetUsed: "instance_model_budget_used", true,
        "This installation reached its model limit for the hour. Try again later.";
    /// A request no call or policy can admit. Its input holds the conversation's history, the
    /// tool results of the turn and any files sent with the message.
    ModelRequestTooLarge: "model_request_too_large", false,
        "This conversation is too large for the model. Start a new one to continue.";
    /// The agent's own reason, never Studio's answer: the model provider still rate limited
    /// the call after the agent waited it out (`model_rate_limit::exhausted`). A later
    /// message can succeed without anyone changing anything.
    ModelProviderRateLimited: "model_provider_rate_limited", true,
        "The model provider is rate limiting the selected model, so the model was not asked. Try again in a few minutes, or choose another model in Settings.";
    /// The agent's own reason: the team's share of the model broker still turned the call
    /// away after the agent waited it out.
    TeamModelCallsFull: "team_model_calls_full", true,
        "I can't run this right now: too many questions are running at once in your team. Try again in a few minutes.";
    /// The agent's own reason: calls that still run held the rest of the credit until the
    /// agent's wait was over. It comes back when they end.
    InstallationCreditHeld: "installation_credit_held", true,
        "I can't run this right now: the questions already running in your team are using the rest of your credit. Try again in a few minutes.";
    TeamModelOutOfCredit: "team_model_out_of_credit", false,
        "I can't run this right now: the team's model account is out of credit.";
    TeamModelKeyInvalid: "team_model_key_invalid", false,
        "I can't run this right now: the team's model key no longer works.";
    TeamModelBusy: "team_model_busy", true,
        "I can't run this right now: the model is busy. Try again in a few minutes.";
    TeamModelProviderProblems: "team_model_provider_problems", true,
        "I can't run this right now: the model provider is having problems. Try again in a few minutes.";
    TeamModelNotOffered: "team_model_not_offered", false,
        "I can't run this right now: the team's chosen model is no longer offered.";
    TeamModelUnreachable: "team_model_unreachable", true,
        "I can't run this right now: I can't reach the model. Try again in a few minutes.";
    /// The organization's credit for hosted models. The next step depends on who reads it
    /// (`provider_models::outage::credit_line`).
    InstallationModelBilling: "installation_model_billing", false,
        "I can't run this right now: your organization has no credit left.";
    /// Billing ended for an instance that still runs. Adding credit changes nothing
    /// (`provider_models::outage::ended_line` names the step that does).
    InstallationBillingEnded: "installation_billing_ended", false,
        "I can't run this right now: billing has ended for this instance.";
    PersonalModelOutOfCredit: "personal_model_out_of_credit", false,
        "I can't run this right now: the personal model provider used for this is out of credit.";
    PersonalModelKeyInvalid: "personal_model_key_invalid", false,
        "I can't run this right now: the key for the personal model provider used for this no longer works.";
    PersonalModelNotOffered: "personal_model_not_offered", false,
        "I can't run this right now: the model chosen in personal settings is no longer offered.";
    /// The agent's own reasons about an outside agent's message: Studio did not admit the
    /// connection, or gave the agent no answer about it. The model was not asked.
    OutsideAgentNotAllowed: "outside_agent_not_allowed", false,
        "This agent is not allowed to work here.";
    OutsideAgentCheckFailed: "outside_agent_check_failed", true,
        "The check whether this agent may work here did not work. Send the message again.";
    /// Studio's answer to a thread's model choice (`provider_models::native`) on an installation
    /// without a model of its own: no chosen model fits a key the thread's sandbox holds, and
    /// neither does the model the agent was packaged with. The agent sends it as its sentence.
    /// It names each page by its Settings path, which every reader draws as a link
    /// (`system_mcp::links`, `web/src/markdown.mjs`), and it fits the 220 characters a thread's
    /// card keeps. Only an administrator can change the Default model.
    ThreadHasNoModel: "thread_has_no_model", false,
        "This thread has no AI model to use. Check your keys in Settings → Personal → Inference → Connections, or ask an admin to change the Default model in Settings → Instance → Inference → Models.";
}

impl std::fmt::Display for ModelRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.sentence())
    }
}

impl ModelRefusal {
    /// Sentences an earlier Studio answered admission refusals with, without a code. An agent
    /// from before `agent-harness` level 2 passes Studio's sentence on as a failed turn's
    /// `message` instead of a code, so a failed turn whose `message` is exactly one of these,
    /// or exactly one of today's sentences, is read as that sentence; any other `message` is
    /// never shown. The first two are the release at `31e9ab7af`'s; the rest are main's
    /// before this table. Kept until every agent speaks level 2 (`contracts/interfaces.json`).
    pub const EARLIER_SENTENCES: &'static [&'static str] = &[
        "The hosted model budget is exhausted.",
        "The model call or byte budget is exhausted.",
        "This organization has no hosted model turned on. Ask your Hamster administrator to turn one on.",
        "This installation used its model budget. Ask an administrator to raise the budget.",
        "Studio can’t add this organization’s AI model connection. Ask your instance operator.",
        "The hosted model isn’t enrolled on this installation. Ask the people who run this Studio installation to enroll it.",
        "Your provider is connected, but this installation isn’t set up to use personal API keys. Ask the people who run this Studio installation to set that up.",
        "This organization has no AI model selected. Ask the people who run this Studio installation.",
        "Studio can’t use this organization’s AI model connection. Ask the people who run this Studio installation.",
        "This installation has used its model allowance for now. Try again later. If it keeps happening, ask the people who run this Studio installation to raise it.",
        "This conversation has used its model allowance for now. Try again later.",
        "This installation has used its model allowance for now. Try again later. If it keeps happening, ask the people who run this Hamster installation to raise it.",
        "This message and the conversation before it are too large for one model call.",
    ];

    /// A model call refused inside the agent's environment because the model credential it
    /// holds expired or could not be resolved. The environment's network supervisor answers
    /// such a call with a 500 whose body's `error` is this code (OpenShell's
    /// `reject_credential_resolution`), and the agent's model client passes that `error` on as
    /// the failed turn's `message`, with no `personFacingReason`. Only the code is matched; the
    /// person reads Studio's sentence, which names the reason only: the next step is the failed
    /// thread's retry line, as for every other reason.
    pub const MODEL_ACCESS_UNAVAILABLE: (&'static str, &'static str) = (
        "credential_unavailable",
        "This installation’s model access was unavailable, so the work stopped.",
    );

    /// The refusal Studio answers with `code`.
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|refusal| refusal.code() == code)
    }

    /// The refusal whose sentence is exactly `sentence`, for a failed turn that carries the
    /// sentence and no code.
    pub fn from_sentence(sentence: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|refusal| refusal.sentence() == sentence)
    }

    /// The sentence for a failed turn's event (`turn.failed`, `session.failed`): a failed model
    /// call whose `details.personFacingReason` is one of these codes, whose `message` is exactly
    /// [`Self::MODEL_ACCESS_UNAVAILABLE`]'s code, or (from an earlier agent) whose `message` is
    /// exactly one of Studio's own sentences. Any other text the agent wrote, a provider's
    /// upstream message included, is never returned.
    pub fn failed_turn_sentence(data: &serde_json::Value) -> Option<&'static str> {
        if !matches!(
            data["code"].as_str(),
            Some("MODEL_CALL_FAILED" | "MODEL_SELECTION_FAILED")
        ) {
            return None;
        }
        if let Some(refusal) = data["details"]["personFacingReason"]
            .as_str()
            .and_then(Self::from_code)
        {
            return Some(refusal.sentence());
        }
        let message = data["message"].as_str()?;
        let (code, sentence) = Self::MODEL_ACCESS_UNAVAILABLE;
        if message == code {
            return Some(sentence);
        }
        Self::own_sentence(message)
    }

    /// Whether a failed turn's `message` is one that Studio reads: its own sentence, exactly, or
    /// [`Self::MODEL_ACCESS_UNAVAILABLE`]'s code. Any other text can be a model server's.
    pub fn is_own_message(message: &str) -> bool {
        message == Self::MODEL_ACCESS_UNAVAILABLE.0 || Self::own_sentence(message).is_some()
    }

    fn own_sentence(message: &str) -> Option<&'static str> {
        Self::ALL
            .iter()
            .map(|refusal| refusal.sentence())
            .chain(Self::EARLIER_SENTENCES.iter().copied())
            .find(|sentence| *sentence == message)
    }
}

impl AppError {
    /// The status and JSON body this error answers with.
    pub fn answer(&self) -> (StatusCode, serde_json::Value) {
        let mut internal_error_id: Option<String> = None;
        let (status, message) = match self {
            Self::LoginExpired => (StatusCode::CONFLICT, self.to_string()),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, self.to_string()),
            Self::ReauthenticationRequired => (StatusCode::FORBIDDEN, self.to_string()),
            Self::Forbidden | Self::ThreadMessagePermission { .. } => {
                (StatusCode::FORBIDDEN, self.to_string())
            }
            Self::ForbiddenBecause(message) => (StatusCode::FORBIDDEN, message.clone()),
            Self::NotFound => (StatusCode::NOT_FOUND, self.to_string()),
            Self::NotFoundWithRecovery { message, .. } => (StatusCode::NOT_FOUND, message.clone()),
            Self::AuthenticatorCode => (StatusCode::BAD_REQUEST, self.to_string()),
            Self::Invalid(message)
            | Self::PasswordPolicy(message)
            | Self::InvalidCode { message, .. }
            | Self::SourceGitHubReach(message) => (StatusCode::BAD_REQUEST, message.clone()),
            Self::ResetCodeDead | Self::InvitationLinkDead => {
                (StatusCode::BAD_REQUEST, self.to_string())
            }
            Self::ExistingAccount => (StatusCode::CONFLICT, self.to_string()),
            Self::InvitationOtherAccount => (StatusCode::FORBIDDEN, self.to_string()),
            Self::Conflict(message) | Self::ConflictWithRecovery { message, .. } => {
                (StatusCode::CONFLICT, message.clone())
            }
            Self::ModelRefusal(_) | Self::SpeakerUnsupported => {
                (StatusCode::CONFLICT, self.to_string())
            }
            Self::BinderWaiting(_) | Self::MustLinkGitHub => {
                (StatusCode::CONFLICT, self.to_string())
            }
            Self::AgentSessionEnded | Self::AnswerSessionEnded => {
                (StatusCode::GONE, self.to_string())
            }
            Self::KnowledgeReviewUnsupported
            | Self::AgentSessionStarting
            | Self::AgentUnreachable
            | Self::IdentityUnanswered => (StatusCode::SERVICE_UNAVAILABLE, self.to_string()),
            Self::QuestionResponderUnavailable => {
                (StatusCode::SERVICE_UNAVAILABLE, self.to_string())
            }
            Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message.clone()),
            Self::SlackRateLimited { .. } => (StatusCode::SERVICE_UNAVAILABLE, self.to_string()),
            Self::WorkspaceStartFailed(message) => (StatusCode::FAILED_DEPENDENCY, message.clone()),
            Self::NotConfigured(message) => (StatusCode::NOT_IMPLEMENTED, message.clone()),
            Self::TooMany(message) => (StatusCode::TOO_MANY_REQUESTS, message.clone()),
            Self::Database(_) | Self::Internal(_) => {
                if self.pool_timed_out() {
                    crate::db_pool::log_timed_out();
                }
                let error_id = uuid::Uuid::new_v4().to_string();
                tracing::error!(error_id = %error_id, error = %self, "request failed");
                let message = format!(
                    "Something went wrong on our end. Refresh the page or try again in a moment. (Error {error_id})"
                );
                internal_error_id = Some(error_id);
                (StatusCode::INTERNAL_SERVER_ERROR, message)
            }
        };
        let mut body = json!({"error":message});
        if let Some(error_id) = internal_error_id {
            body["errorId"] = json!(error_id);
        }
        if let Self::ModelRefusal(refusal) = self {
            body["code"] = json!(refusal.code());
            body["retryable"] = json!(refusal.retryable());
        }
        if let Self::ConflictWithRecovery { recovery, .. }
        | Self::NotFoundWithRecovery { recovery, .. } = self
        {
            body["recovery"] = json!(recovery);
        }
        if let Self::InvalidCode { code, .. } = self {
            body["code"] = json!(code);
        }
        if matches!(self, Self::PasswordPolicy(_)) {
            body["code"] = json!("password_policy");
        }
        if matches!(self, Self::AuthenticatorCode) {
            body["code"] = json!("authenticator_code");
        }
        if matches!(self, Self::ReauthenticationRequired) {
            body["code"] = json!("reauthentication_required");
        }
        if matches!(self, Self::LoginExpired) {
            body["code"] = json!("login_expired");
        }
        if matches!(self, Self::SpeakerUnsupported) {
            body["code"] = json!("starter_only_until_chief_updates");
        }
        if matches!(self, Self::AgentSessionStarting) {
            body["code"] = json!("agent_session_starting");
            body["retryable"] = json!(true);
        }
        if matches!(self, Self::Unavailable(message) if message == ANSWER_SAVED) {
            body["code"] = json!("answer_saved");
        }
        if matches!(self, Self::AgentUnreachable) {
            body["code"] = json!("agent_unreachable");
            body["retryable"] = json!(true);
        }
        if matches!(self, Self::IdentityUnanswered) {
            body["code"] = json!(system_service_lifecycle::wait::UNREACHED_CODE);
        }
        if matches!(self, Self::AgentSessionEnded | Self::AnswerSessionEnded) {
            body["code"] = json!("agent_session_ended");
        }
        if matches!(self, Self::WorkspaceStartFailed(_)) {
            body["code"] = json!("workspace_start_failed");
        }
        if matches!(self, Self::ExistingAccount) {
            body["code"] = json!("existingAccount");
        }
        if matches!(self, Self::ResetCodeDead) {
            body["code"] = json!("code_invalid_or_expired");
        }
        if matches!(self, Self::InvitationLinkDead) {
            body["code"] = json!("invitation_link_dead");
        }
        if matches!(self, Self::InvitationOtherAccount) {
            body["code"] = json!("invitation_other_account");
        }
        (status, body)
    }
}

/// Metadata attached to a 500 HTTP response so Studio middleware can persist a compact,
/// redacted failure record keyed by `error_id` without exposing raw internals to callers.
#[derive(Clone, Debug)]
pub struct FailedResponse {
    pub error_id: String,
    pub error_code: &'static str,
    pub raw_reason: String,
}

impl AppError {
    /// Classification and raw reason for internal/database 500 errors, used for server-side
    /// redacted failure persistence. Returns `None` for non-500 errors.
    pub fn internal_failure_details(&self) -> Option<(&'static str, String)> {
        match self {
            Self::Database(_) if self.pool_timed_out() => {
                Some(("database_pool_timeout", self.to_string()))
            }
            Self::Database(_) => Some(("database_error", self.to_string())),
            Self::Internal(_) if self.pool_timed_out() => {
                Some(("database_pool_timeout", self.to_string()))
            }
            Self::Internal(_) => Some(("internal_error", self.to_string())),
            _ => None,
        }
    }

    /// No pool connection was free in time, directly or under an `anyhow` context.
    fn pool_timed_out(&self) -> bool {
        let timed_out = |error: &sqlx::Error| matches!(error, sqlx::Error::PoolTimedOut);
        match self {
            Self::Database(error) => timed_out(error),
            Self::Internal(error) => error
                .chain()
                .any(|cause| cause.downcast_ref::<sqlx::Error>().is_some_and(timed_out)),
            _ => false,
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let details = self.internal_failure_details();
        let (status, mut body) = self.answer();
        let mut response = if let Some((error_code, raw_reason)) = details {
            let error_id = body["errorId"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let mut resp = (status, Json(body)).into_response();
            resp.extensions_mut().insert(FailedResponse {
                error_id,
                error_code,
                raw_reason,
            });
            resp
        } else {
            let _ = &mut body;
            (status, Json(body)).into_response()
        };
        let _ = &mut response;
        response
    }
}
