//! The session's model calls: the hosted model through the sandbox relay, each reserved in
//! Studio's `coding` budget class (`model_broker::coding_stream`).
use crate::client::StudioClient;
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
    /// The request does not fit in one call.
    TooLarge,
    /// The turn cannot continue; the sentence tells the person why and what to do.
    End(String),
    /// The session was stopped.
    Stopped,
}

pub(crate) const NO_CREDIT: &str = "The organization has no hosted model credit left, so the \
    built-in coding session stopped. Ask an organization admin to add credit, or connect a \
    coding subscription in Studio Settings.";
/// Studio takes a coding session's calls only while it is the conversation's current
/// session on the thread's active sandbox.
pub(crate) const REPLACED: &str = "Studio no longer takes this built-in coding session's \
    model calls: a newer session or sandbox replaced it, or the thread's Delivery model \
    changed. The session stopped. Start a new round of delivery.";
pub(crate) const TOO_LARGE: &str = "The built-in coding session's conversation is too large for \
    one hosted model call, so it stopped. Start a new round of delivery with a smaller task.";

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
        other if other.is_retryable() => Failure::Transient(other.to_string()),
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

const REFUSED: &str = "The hosted model refused the built-in coding session's request, so the \
    session stopped. Start a new round of delivery, or connect a coding subscription in Studio \
    Settings";

/// The production model: Vertex Gemini through the relay, as the supervisor's own calls go.
pub(crate) struct Relay {
    config: &'static model_broker::Config,
    client: StudioClient,
    model: SharedModel,
}

impl Relay {
    /// The relay this sandbox serves, the model the supervisor runs on, and a Studio client
    /// for the turn's `scope`. Fails when this process may not send hosted calls.
    pub(crate) fn from_environment(scope: Option<&Value>) -> anyhow::Result<Self> {
        model_broker::configure().map_err(anyhow::Error::msg)?;
        let config = model_broker::relay_config()
            .context("This sandbox does not send hosted model calls through its relay")?;
        ensure!(
            std::env::var("SYSTEM_AGENT_MODEL_PROVIDER").as_deref() == Ok("vertex"),
            "The built-in coding session runs on the hosted Vertex model only"
        );
        let model_id =
            std::env::var("SYSTEM_AGENT_MODEL_ID").context("No hosted model is named")?;
        let client =
            StudioClient::for_coding_session(scope.context("The coding session has no scope")?)?;
        Ok(Self::new(config, client, &model_id))
    }

    pub(crate) fn new(
        config: &'static model_broker::Config,
        client: StudioClient,
        model: &str,
    ) -> Self {
        // A descriptor only: each call builds its remote with the call's permit.
        let model: SharedModel = Arc::new(
            adam::model::providers::GoogleModel::new(model, model_broker::descriptor_auth())
                .with_vertex_base_url(format!("{}/google/v1", config.url)),
        );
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

/// The session's model in this sandbox: the relay where the sandbox has one, else
/// OpenShell's Vertex provider, as the supervisor's own calls go in each.
pub(crate) fn from_environment(scope: Option<&Value>) -> anyhow::Result<Box<dyn Hosted>> {
    if std::env::var("SYSTEM_AGENT_MODEL_BROKER_RELAY").as_deref() == Ok("1") {
        return Ok(Box::new(Relay::from_environment(scope)?));
    }
    Ok(Box::new(Gateway::from_environment()?))
}

/// One call may think and write for this long before the session sends it again.
const GATEWAY_CALL: std::time::Duration = std::time::Duration::from_secs(600);

/// The hosted model through OpenShell's Vertex provider, which puts the credential on the
/// request outside the sandbox (hosted instances).
// ponytail: no Studio reservation on this route, as the supervisor's own calls have none
// here; reserve `class: "coding"` when this route gets native budgets.
pub(crate) struct Gateway {
    model: SharedModel,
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
        Ok(Self { model })
    }
}

#[async_trait::async_trait]
impl Hosted for Gateway {
    fn model(&self) -> &str {
        self.model.model_id()
    }

    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure> {
        let call = async {
            let stream = self.model.stream(request).await?;
            adam::model::collect_stream(stream).await
        };
        match tokio::time::timeout(GATEWAY_CALL, call).await {
            Ok(result) => result.map_err(classify),
            Err(_) => Err(Failure::Transient(
                "The hosted model did not answer in time.".into(),
            )),
        }
    }
}

#[async_trait::async_trait]
impl Hosted for Relay {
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
                    CodingFailure::Unavailable => Failure::Transient(
                        "Studio or the hosted model broker did not take the call.".into(),
                    ),
                    CodingFailure::Failed(error) => classify(error),
                })?;
        adam::model::collect_stream(stream).await.map_err(classify)
    }
}
