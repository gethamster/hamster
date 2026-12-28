use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) use system_model_federation::{
    CLASS_BILLING, CLASS_BILLING_ENDED, CLASS_BUSY, CLASS_CREDIT, CLASS_CREDIT_HELD, CLASS_KEY,
    CLASS_MODEL_NOT_FOUND, CLASS_OTHER, CLASS_PROVIDER, CODE_OVER_CONTEXT, OUTCOME_UNKNOWN,
    PROVIDER_RATE_LIMITED,
};

/// The API a call comes in on and leaves by. It decides whether a call is billed and how its
/// usage is counted, so every match on it names each one: a new route does not build until
/// those decisions are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    OpenRouter,
    Tuara,
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Google,
}
impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter.chat",
            Self::Tuara => "tuara.chat",
            Self::OpenAiChat => "openai.chat",
            Self::OpenAiResponses => "openai.responses",
            Self::Anthropic => "anthropic.messages",
            Self::Google => crate::google::ROUTE,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct ClaimRequest<'a> {
    pub tenant_id: &'a str,
    pub permit: &'a str,
    pub route: &'a str,
    pub model_id: &'a str,
    pub wire_sha256: String,
    pub input_bytes: u64,
    pub max_output_tokens: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub web_search_capable: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub endpoint_capable: bool,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lease {
    pub tenant_id: String,
    pub call_id: Uuid,
    pub lease_id: Uuid,
    pub organization_id: Uuid,
    pub actor_id: Uuid,
    pub conversation_id: Uuid,
    pub session_id: String,
    pub invocation_id: Option<Uuid>,
    pub provider: String,
    pub model_id: String,
    pub connection_id: Uuid,
    pub connection_revision: u64,
    pub budget_kind: String,
    pub deadline_unix_ms: u64,
    pub max_input_bytes: u64,
    pub max_output_bytes: u64,
    pub max_output_tokens: u64,
    #[serde(default)]
    pub provider_credential: Option<ProviderCredential>,
    /// Comes only from the authenticated Studio claim, never the inference request.
    #[serde(default)]
    pub provider_endpoint: Option<String>,
    #[serde(default)]
    pub web_search: bool,
    /// Local marker retained after the usable key is removed from the stream lease.
    #[serde(skip)]
    pub selected_provider: bool,
}

#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub(crate) struct ProviderCredential(pub String);
impl Drop for ProviderCredential {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.0.zeroize();
    }
}

#[derive(Serialize)]
pub(crate) struct LeaseBinding<'a> {
    pub tenant_id: &'a str,
    pub call_id: Uuid,
    pub lease_id: Uuid,
    pub connection_id: Uuid,
    pub connection_revision: u64,
}
impl Lease {
    pub fn binding(&self) -> LeaseBinding<'_> {
        LeaseBinding {
            tenant_id: &self.tenant_id,
            call_id: self.call_id,
            lease_id: self.lease_id,
            connection_id: self.connection_id,
            connection_revision: self.connection_revision,
        }
    }
}
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Completed,
    Cancelled,
    Failed,
    Unknown,
}
#[derive(Serialize)]
pub(crate) struct Completion<'a> {
    #[serde(flatten)]
    pub binding: LeaseBinding<'a>,
    pub outcome: Outcome,
    pub output_bytes: u64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}
