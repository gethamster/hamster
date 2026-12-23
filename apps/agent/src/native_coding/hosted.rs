//! The session's model calls, by [`super::Route`]: the hosted model through the sandbox relay,
//! each reserved in Studio's `coding` budget class (`model_broker::coding_stream`); the
//! hosted model through OpenShell's Vertex provider; or the thread's Delivery model with the
//! credential the sandbox holds for it.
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
    model calls: a newer session or sandbox replaced it, or the thread's model \
    changed. The session stopped. Start a new round of delivery.";
pub(crate) const TOO_LARGE: &str = "The built-in coding session's conversation is too large for \
    one model call, so it stopped. Start a new round of delivery with a smaller task.";

/// Studio's refusals that name a used budget window: the session waits for it to reopen.
const BUDGET_REASONS: &[&str] = &[
    "conversation_model_budget_used",
    "instance_model_budget_used",
];

#[async_trait::async_trait]
pub(crate) trait Hosted: Send + Sync {
    /// The model in events and logs.
    fn model(&self) -> &str;
    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure>;
}

/// What a failed call means for the session.
pub(crate) fn classify(error: ModelError) -> Failure {
    match error {
        ModelError::AdmissionRefused { reason, .. }
            if BUDGET_REASONS.contains(&reason.as_str()) =>
        {
            Failure::Budget
        }
        // The provider or the team's broker share limits calls: a throttle, which the session
        // waits out like any other.
        ModelError::AdmissionRefused {
            reason, message, ..
        } if matches!(
            reason.as_str(),
            "model_provider_rate_limited"
                | "team_model_calls_full"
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
        ModelError::Aborted => Failure::Stopped,
        // Throttles, overloads and transport failures (408, 429, 5xx, network).
        // The provider's own words stay in the log; Hamster's own sentence is kept.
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

/// The configured hosted model through the relay, as the supervisor's own calls go.
pub(crate) struct Relay<'a> {
    config: &'a model_broker::Config,
    client: StudioClient,
    model: SharedModel,
}

impl<'a> Relay<'a> {
    /// The relay this sandbox serves, the model the supervisor runs on, and a Studio client
    /// for the turn's `scope`. Fails when this process may not send hosted calls.
    pub(crate) fn from_environment(scope: Option<&Value>) -> anyhow::Result<Self> {
        model_broker::configure().map_err(anyhow::Error::msg)?;
        let config = model_broker::relay_config()
            .context("This sandbox does not send hosted model calls through its relay")?;
        let provider = std::env::var("SYSTEM_AGENT_MODEL_PROVIDER").ok();
        let adapter = named_adapter(provider.as_deref()).map_err(anyhow::Error::msg)?;
        let model_id =
            std::env::var("SYSTEM_AGENT_MODEL_ID").context("No hosted model is named")?;
        let client =
            StudioClient::for_coding_session(scope.context("The coding session has no scope")?)?;
        Ok(Self::new(config, client, &model_id, adapter))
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
        }
    }
}

#[async_trait::async_trait]
impl Hosted for Box<dyn Hosted> {
    fn model(&self) -> &str {
        (**self).model()
    }
    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure> {
        (**self).generate(request).await
    }
}

/// The session's model in this sandbox, by [`super::route`]: the relay where the sandbox has
/// one, OpenShell's Vertex provider on hosted instances, else the thread's Delivery model
/// (`model`, which the supervisor reads from Studio for this route).
pub(crate) fn from_environment(
    scope: Option<&Value>,
    model: Option<&Value>,
) -> anyhow::Result<Box<dyn Hosted>> {
    match super::route(|name| std::env::var(name).ok()) {
        super::Route::Relay => Ok(Box::new(Relay::from_environment(scope)?)),
        super::Route::Gateway => Ok(Box::new(Gateway::from_environment()?)),
        super::Route::Delivery => Ok(Box::new(Gateway::delivery(
            model.context("The supervisor named no Delivery model")?,
        )?)),
    }
}

/// One call may think and write for this long before the session sends it again.
const GATEWAY_CALL: std::time::Duration = std::time::Duration::from_secs(600);

/// A model whose credential the gateway puts on the request outside the sandbox: the hosted
/// model through OpenShell's Vertex provider (hosted instances), or the thread's Delivery
/// model through its OpenShell provider (self-hosted installs).
// ponytail: no Studio reservation on these routes, as the supervisor's own calls have none
// here; reserve `class: "coding"` when they get native budgets.
pub(crate) struct Gateway {
    model: SharedModel,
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
            web_search: None,
        })
    }

    /// The thread's Delivery model, as Studio's `model.selection` names it.
    pub(crate) fn delivery(selection: &Value) -> anyhow::Result<Self> {
        Ok(Self {
            model: crate::model_selection::coding_model(selection)?,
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

    async fn generate(&self, mut request: ModelRequest) -> Result<GenerateResult, Failure> {
        if request.tools.iter().any(|tool| matches!(tool, adam::model::ToolSpec::Function { name, .. } if name == "search_web"))
            && let Some(tool) = &self.web_search
        {
            request.tools.retain(|tool| !matches!(tool, adam::model::ToolSpec::Function { name, .. } if name == "search_web"));
            request.tools.push(tool.clone());
        }
        let call = async {
            let stream = self.model.stream(request).await?;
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

    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure> {
        let bytes = crate::budgets::request_bytes(&request, None).map_err(|error| {
            tracing::warn!(%error, "the coding session's request is not a bounded request");
            Failure::End(
                "The built-in coding session built a request the hosted model does not take. \
                 Start a new round of delivery."
                    .into(),
            )
        })?;
        let stream =
            model_broker::coding_stream(self.config, &self.client, &self.model, &request, &bytes)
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
