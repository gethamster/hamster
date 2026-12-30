//! The session's model calls, by [`super::Route`]: through the sandbox relay, each reserved in
//! Studio's `coding` budget class (`model_broker::coding_stream`); through OpenShell's Vertex
//! provider; or to the provider with the credential the sandbox holds for it. The model is the
//! team's Default, else the installation's own.
use crate::client::StudioClient;
use crate::execution::ModelProvider;
use crate::model_broker::{self, CodingFailure};
use adam::model::{GenerateResult, ModelError, ModelRequest, SharedModel};
use anyhow::{Context, ensure};
use serde_json::Value;
use std::sync::Arc;

/// Why a model call gave no response the session can use.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Failure {
    /// Studio's model budget for this window is used. The call can start when it reopens.
    Budget,
    /// The call did not start or did not finish; a later call can succeed.
    Transient(String),
    /// The call broke off after the model may have received it, so a resend may pay for it
    /// twice.
    Interrupted(String),
    /// The request does not fit in one call.
    TooLarge,
    /// The turn cannot continue; the sentence tells the person why and what to do.
    End(String),
    /// The session was stopped.
    Stopped,
}

pub(crate) const NO_CREDIT: &str = "The organization has no hosted model credit left, so the \
    built-in coding session stopped. Ask an organization admin to add credit, or connect a \
    coding subscription in Settings → Personal → Inference.";
/// Studio takes a coding session's calls only while it is the conversation's current
/// session on the thread's active sandbox.
pub(crate) const REPLACED: &str = "Studio no longer takes this built-in coding session's \
    model calls: a newer session or sandbox replaced it, or the model for built-in \
    coding changed. The session stopped. Start a new round of delivery.";
pub(crate) const TOO_LARGE: &str = "The built-in coding session's conversation is too large for \
    one model call, so it stopped. Start a new round of delivery with a smaller task.";

/// [`TOO_LARGE`] for a model that reads less than [`SMALL_CONTEXT`].
pub(crate) const TOO_LARGE_FOR_SMALL: &str = "This task does not fit in the model's context, so \
    the built-in coding session stopped. Start a new round of delivery with a smaller task, or ask \
    an instance administrator to choose another Default model with a larger context in \
    Settings → Instance → Inference → Models.";

pub(crate) const OUT_OF_CREDIT: &str = "The account that pays for the built-in coding model is \
    out of credit. Ask an admin to add credit with the provider or to choose another Default model in \
    Settings → Instance → Inference → Models, or connect a coding subscription in \
    Settings → Personal → Inference.";
pub(crate) const KEY_REFUSED: &str = "The key for the built-in coding model no longer works. Ask \
    an admin to replace it in Settings → Instance → Inference → Connections, or connect a coding \
    subscription in Settings → Personal → Inference.";
pub(crate) const NOT_OFFERED: &str = "The built-in coding model is no longer offered by its \
    provider, or not with tool calls. Ask an admin to choose another Default model in Settings → Instance → \
    Inference → Models, or connect a coding subscription in Settings → Personal → Inference.";
const BILLING_REFUSED: &str = "This installation's model billing refused the built-in coding \
    call. Ask an admin to check billing, or connect a coding subscription in \
    Settings → Personal → Inference.";
/// The session's model could not be set up, for a cause the log holds.
pub(crate) const UNREACHABLE: &str = "The built-in coding session could not reach its model. Ask an \
    instance administrator to check the Default model in Settings → Instance → Inference → \
    Models, or connect a coding subscription in Settings → Personal → Inference.";

/// Studio's reason why no session can run on the team's model, written for the thread.
#[derive(Debug)]
pub(crate) struct Refused(pub(crate) String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Studio's refusals that name a used budget window: the session waits for it to reopen.
const BUDGET_REASONS: &[&str] = &[
    "conversation_model_budget_used",
    "instance_model_budget_used",
];

#[async_trait::async_trait]
pub(crate) trait Hosted: Send + Sync {
    /// The model in events and logs.
    fn model(&self) -> &str;
    /// The tokens the model reads at once, when Studio names them.
    fn window(&self) -> Option<u64> {
        None
    }
    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure>;
}

/// What a failed call means for the session.
pub(crate) fn classify(error: ModelError) -> Failure {
    if let ModelError::AdmissionRefused { reason, .. } = &error
        && let Some(sentence) = lasting(reason)
    {
        return Failure::End(sentence.into());
    }
    match error {
        ModelError::AdmissionRefused { reason, .. }
            if BUDGET_REASONS.contains(&reason.as_str()) =>
        {
            Failure::Budget
        }
        // The provider, the team's broker share or credit that running calls hold limits calls:
        // a throttle, which the session waits out like any other.
        ModelError::AdmissionRefused {
            reason, message, ..
        } if matches!(
            reason.as_str(),
            "model_provider_rate_limited"
                | "team_model_calls_full"
                | "installation_credit_held"
                | "team_model_busy"
                | "team_model_provider_problems"
                | "team_model_unreachable"
        ) =>
        {
            Failure::Transient(message)
        }
        ModelError::AdmissionRefused { reason, .. } if reason == "model_request_too_large" => {
            Failure::TooLarge
        }
        // Studio's other typed refusals are sentences for the person (not enrolled, not
        // turned on): no wait makes them pass.
        ModelError::AdmissionRefused { message, .. } => Failure::End(message),
        ModelError::ApiCall {
            provider,
            status: 402,
            ..
        } if provider == "studio" => Failure::End(NO_CREDIT.into()),
        ModelError::ApiCall {
            provider,
            status: 403,
            ..
        } if provider == "studio" => Failure::End(REPLACED.into()),
        // Without the broker the provider's own status arrives here.
        ModelError::ApiCall { status: 402, .. } => Failure::End(OUT_OF_CREDIT.into()),
        ModelError::ApiCall { status: 401, .. } => Failure::End(KEY_REFUSED.into()),
        ModelError::ApiCall { status: 404, .. } => Failure::End(NOT_OFFERED.into()),
        ModelError::ApiCall {
            status: 400 | 413,
            message,
            ..
        } if over_context(&message) => Failure::TooLarge,
        ModelError::Aborted => Failure::Stopped,
        // Throttles, overloads and transport failures (408, 429, 5xx, network).
        // The provider's own words ended in `model_answer`; Hamster's own sentence is kept.
        other if other.is_retryable() => {
            tracing::warn!(error = %other, "a coding model call failed");
            Failure::Transient(match (other.status_code(), other) {
                (_, ModelError::CallFailed { message, .. }) => message,
                (Some(429), _) => "The model is busy.".into(),
                (Some(status), _) => {
                    format!("The model provider is having problems (status {status}).")
                }
                (None, _) => "The connection to the model failed.".into(),
            })
        }
        ModelError::CallFailed {
            effect: adam_protocol::FailureEffect::Unknown,
            ..
        } => Failure::Interrupted("The model call was interrupted before it finished.".into()),
        // Hamster stopped the call before it reached the model: not the model's refusal. The
        // message says why, and whether to try again.
        ModelError::CallFailed {
            effect: adam_protocol::FailureEffect::None,
            message,
            ..
        } => {
            tracing::warn!(%message, "Hamster did not send the coding session's model call");
            Failure::End(message)
        }
        // The same request fails the same way again: a bad history, a missing thought
        // signature, a model setting the provider does not take.
        other => {
            tracing::warn!(error = %other, "the hosted model refused the coding session's request");
            Failure::End(match other.status_code() {
                Some(status) => format!("{REFUSED} (status {status})."),
                None => format!("{REFUSED}."),
            })
        }
    }
}

/// What the person can do about a provider's answer that no retry changes, by the broker's class.
fn lasting(reason: &str) -> Option<&'static str> {
    match reason {
        "team_model_out_of_credit" => Some(OUT_OF_CREDIT),
        "team_model_key_invalid" => Some(KEY_REFUSED),
        "team_model_not_offered" => Some(NOT_OFFERED),
        "installation_model_billing" => Some(BILLING_REFUSED),
        _ => None,
    }
}

/// Whether a provider says that the request is longer than the model reads.
pub(crate) fn over_context(message: &str) -> bool {
    let message = message.to_lowercase();
    [
        "context length",
        "context_length",
        "context window",
        "context size",
        "maximum model length",
        "prompt is too long",
    ]
    .iter()
    .any(|phrase| message.contains(phrase))
}

/// A model that reads fewer tokens than this has the session's history shortened to its size
/// before each call (`turn::Small`). It is a team's own server that states so few: Studio
/// refuses a model of any other provider that is this small.
pub(crate) const SMALL_CONTEXT: u64 = 64_000;

/// Whether a request of `bytes` leaves room for the reply in a model that reads `window`
/// tokens. Code has about three bytes to a token. An unknown window is the provider's to say,
/// and so is a small one: the history is already as short as the estimate asks.
fn fits(window: Option<u64>, bytes: usize) -> bool {
    window.is_none_or(|window| {
        window < SMALL_CONTEXT
            || bytes as u64
                <= window
                    .saturating_sub(super::turn::OUTPUT_TOKENS)
                    .saturating_mul(3)
    })
}

const REFUSED: &str = "The model refused the built-in coding session's request, so the \
    session stopped. Start a new round of delivery, or connect a coding subscription in \
    Settings → Personal → Inference";

/// How the relay sends a coding session's calls to a provider's hosted model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Adapter {
    Gemini,
    AnthropicMessages,
    OpenRouterChat,
}

/// The adapter of the installation's model provider on the relay, or why the built-in coding
/// session cannot run there. The member reads the reason before a session starts. Studio
/// admits `class: "coding"` for these three providers only.
pub(crate) fn adapter(provider: ModelProvider) -> Result<Adapter, &'static str> {
    match provider {
        ModelProvider::Vertex => Ok(Adapter::Gemini),
        ModelProvider::Bedrock => Ok(Adapter::AnthropicMessages),
        ModelProvider::OpenRouter => Ok(Adapter::OpenRouterChat),
        ModelProvider::Anthropic => Err(
            "This installation uses Anthropic for its models. The built-in coding session cannot use Anthropic on this installation.",
        ),
        ModelProvider::OpenAi => Err(
            "This installation uses OpenAI for its models. The built-in coding session cannot use OpenAI on this installation.",
        ),
        ModelProvider::ChatGpt => Err(
            "This installation uses ChatGPT for its models. The built-in coding session cannot use ChatGPT on this installation.",
        ),
        ModelProvider::Tuara => Err(
            "This installation uses Tuara for its models. The built-in coding session cannot use Tuara on this installation.",
        ),
    }
}

/// [`adapter`] of the provider the environment names.
pub(crate) fn named_adapter(provider: Option<&str>) -> Result<Adapter, &'static str> {
    provider
        .and_then(ModelProvider::named)
        .ok_or("This installation names no model provider that the built-in coding session knows.")
        .and_then(adapter)
}

/// The session's model through the relay, as the supervisor's own calls go.
pub(crate) struct Relay<'a> {
    config: &'a model_broker::Config,
    client: StudioClient,
    model: SharedModel,
    /// Studio named this model, so its reservations must match the team's current choice.
    chosen: bool,
    window: Option<u64>,
}

impl<'a> Relay<'a> {
    /// The relay this sandbox serves, the `model` Studio chose or else the installation's, and
    /// a Studio client for the turn's `scope`. Fails when this process may not send hosted calls.
    pub(crate) fn from_environment(
        scope: Option<&Value>,
        model: Option<&Value>,
    ) -> anyhow::Result<Self> {
        model_broker::configure().map_err(anyhow::Error::msg)?;
        let config = model_broker::relay_config()
            .context("This sandbox does not send hosted model calls through its relay")?;
        let client =
            StudioClient::for_coding_session(scope.context("The coding session has no scope")?)?;
        if let Some(model) = model.filter(|model| is_chosen(model)) {
            return Self::chosen(config, client, model);
        }
        let provider = std::env::var("SYSTEM_AGENT_MODEL_PROVIDER").ok();
        let adapter = named_adapter(provider.as_deref())
            .map_err(|why| anyhow::Error::new(Refused(why.into())))?;
        let model_id =
            std::env::var("SYSTEM_AGENT_MODEL_ID").context("No hosted model is named")?;
        Ok(Self::new(config, client, &model_id, adapter))
    }

    /// The model Studio named for built-in coding, on any provider the broker carries.
    pub(crate) fn chosen(
        config: &'a model_broker::Config,
        client: StudioClient,
        selection: &Value,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            config,
            client,
            model: crate::model_selection::brokered_coding_model(selection)?,
            chosen: true,
            window: selection["contextWindowTokens"].as_u64(),
        })
    }

    pub(crate) fn new(
        config: &'a model_broker::Config,
        client: StudioClient,
        model: &str,
        adapter: Adapter,
    ) -> Self {
        let auth = model_broker::descriptor_auth();
        // A descriptor only: each call builds its remote with the call's permit.
        let model: SharedModel = match adapter {
            Adapter::OpenRouterChat => Arc::new(
                adam::model::providers::OpenAiChatModel::new(model, auth)
                    .with_base_url(adam::model::resolve::OPENROUTER_BASE_URL)
                    .with_provider("openrouter.chat", "openrouter"),
            ),
            Adapter::AnthropicMessages => {
                Arc::new(adam::model::providers::AnthropicModel::new(model, auth))
            }
            Adapter::Gemini => Arc::new(
                adam::model::providers::GoogleModel::new(model, auth)
                    .with_vertex_base_url(format!("{}/google/v1", config.url)),
            ),
        };
        Self {
            config,
            client,
            model,
            chosen: false,
            window: None,
        }
    }
}

fn is_chosen(model: &Value) -> bool {
    model["chosen"] == true
}

#[async_trait::async_trait]
impl Hosted for Box<dyn Hosted> {
    fn model(&self) -> &str {
        (**self).model()
    }
    fn window(&self) -> Option<u64> {
        (**self).window()
    }
    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure> {
        (**self).generate(request).await
    }
}

/// The session's model in this sandbox, by [`super::route`]. `model` is what the supervisor
/// read from Studio (`coding_model::read`).
pub(crate) fn from_environment(
    scope: Option<&Value>,
    model: Option<&Value>,
) -> anyhow::Result<Box<dyn Hosted>> {
    if let Some(why) = model.and_then(|model| model["refusal"].as_str()) {
        return Err(anyhow::Error::new(Refused(why.into())));
    }
    match super::route(|name| std::env::var(name).ok()) {
        super::Route::Relay => Ok(Box::new(Relay::from_environment(scope, model)?)),
        super::Route::Gateway if !model.is_some_and(is_chosen) => {
            Ok(Box::new(Gateway::from_environment()?))
        }
        super::Route::Gateway | super::Route::Direct => Ok(Box::new(Gateway::direct(
            model.context("The supervisor named no model")?,
        )?)),
    }
}

/// One call may think and write for this long before the session sends it again.
const GATEWAY_CALL: std::time::Duration = std::time::Duration::from_secs(600);

/// A model whose credential the gateway puts on the request outside the sandbox: the hosted
/// model through OpenShell's Vertex provider (hosted instances), or a connected provider's
/// through its OpenShell provider (self-hosted installs).
// ponytail: no Studio reservation on these routes, as the supervisor's own calls have none
// here; reserve `class: "coding"` when they get native budgets.
pub(crate) struct Gateway {
    model: SharedModel,
    window: Option<u64>,
    web_search: Option<adam::model::ToolSpec>,
}

impl Gateway {
    pub(crate) fn from_environment() -> anyhow::Result<Self> {
        ensure!(
            crate::vertex::gateway()
                && std::env::var("SYSTEM_AGENT_MODEL_PROVIDER").as_deref() == Ok("vertex"),
            "This sandbox has no hosted Vertex model"
        );
        let model_id =
            std::env::var("SYSTEM_AGENT_MODEL_ID").context("No hosted model is named")?;
        let model =
            crate::vertex::gateway_model(&model_id).map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(Self {
            model,
            window: None,
            web_search: None,
        })
    }

    /// The model Studio's `model.selection` names, with the sandbox's credential for it.
    pub(crate) fn direct(selection: &Value) -> anyhow::Result<Self> {
        Ok(Self {
            model: crate::model_selection::coding_model(selection)?,
            window: selection["contextWindowTokens"].as_u64(),
            web_search: crate::web_research::native_tool(
                selection["provider"].as_str().unwrap_or(""),
                selection["webSearch"] == true,
            ),
        })
    }
}

#[async_trait::async_trait]
impl Hosted for Gateway {
    fn model(&self) -> &str {
        self.model.model_id()
    }

    fn window(&self) -> Option<u64> {
        self.window
    }

    async fn generate(&self, mut request: ModelRequest) -> Result<GenerateResult, Failure> {
        if request.tools.iter().any(|tool| matches!(tool, adam::model::ToolSpec::Function { name, .. } if name == "search_web"))
            && let Some(tool) = &self.web_search
        {
            request.tools.retain(|tool| !matches!(tool, adam::model::ToolSpec::Function { name, .. } if name == "search_web"));
            request.tools.push(tool.clone());
        }
        if self.window.is_some()
            && let Ok(bytes) = crate::budgets::request_bytes(&request, None)
            && !fits(self.window, bytes.len())
        {
            return Err(Failure::TooLarge);
        }
        let call = async {
            let stream = crate::model_answer::kept(self.model.stream(request).await)?;
            adam::model::collect_stream(stream).await
        };
        match tokio::time::timeout(GATEWAY_CALL, call).await {
            Ok(result) => result.map_err(classify),
            Err(_) => Err(Failure::Transient(
                "The model did not answer in time.".into(),
            )),
        }
    }
}

#[async_trait::async_trait]
impl Hosted for Relay<'_> {
    fn model(&self) -> &str {
        self.model.model_id()
    }

    fn window(&self) -> Option<u64> {
        self.window
    }

    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure> {
        let bytes = crate::budgets::request_bytes(&request, None).map_err(|error| {
            tracing::warn!(%error, "the coding session's request is not a bounded request");
            Failure::End(
                "The built-in coding session built a request the hosted model does not take. \
                 Start a new round of delivery."
                    .into(),
            )
        })?;
        // Refused here, because the broker does not say why a provider refused a request.
        if !fits(self.window, bytes.len()) {
            return Err(Failure::TooLarge);
        }
        let stream = model_broker::coding_stream(
            self.config,
            &self.client,
            &self.model,
            &request,
            &bytes,
            self.chosen,
        )
        .await
        .map_err(|failure| match failure {
            CodingFailure::Unavailable(why) => Failure::Transient(why),
            CodingFailure::Failed(error) => classify(error),
        })?;
        adam::model::collect_stream(stream)
            .await
            .map_err(|error| match error {
                // Inside a stream, `Other` is only the provider's own error event.
                ModelError::Other(message) => {
                    tracing::warn!(%message, "the provider broke off a coding model call");
                    Failure::Interrupted("The model provider broke off its answer.".into())
                }
                error => classify(error),
            })
    }
}

#[cfg(test)]
mod web_search_tests {
    use super::*;
    use adam::model::{ToolSpec, providers::OpenAiChatModel};
    use serde_json::json;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    #[tokio::test]
    async fn gateway_only_swaps_search_when_requested() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "data: {\"id\":\"test\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Done\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n",
                "text/event-stream",
            ))
            .expect(2)
            .mount(&server).await;
        let gateway = Gateway {
            model: Arc::new(OpenAiChatModel::new("test", "unused").with_base_url(server.uri())),
            window: None,
            web_search: crate::web_research::native_tool("openrouter", true),
        };
        gateway.generate(ModelRequest::default()).await.unwrap();
        let mut request = ModelRequest::default();
        request.tools.push(ToolSpec::Function {
            name: "search_web".into(),
            description: None,
            strict: None,
            input_schema: json!({"type":"object"}).as_object().unwrap().clone(),
            provider_options: None,
        });
        gateway.generate(request).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let utility: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(
            utility
                .get("tools")
                .is_none_or(|tools| tools.as_array().is_some_and(Vec::is_empty))
        );
        let search: Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(search["tools"][0]["type"], "openrouter:web_search");
        assert_eq!(search["tools"].as_array().unwrap().len(), 1);
    }
}
