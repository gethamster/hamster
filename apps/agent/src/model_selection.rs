//! Studio selects an authorized provider at each native model boundary.
use crate::execution::{ExecutionConfig, ModelProvider};
mod codex;
use adam::model::{
    ModelError, ModelResult, SharedModel,
    model_auth::transport::ModelAuth,
    providers::{AnthropicModel, OpenAiChatModel, OpenAiResponsesModel},
};
use adam::{
    AgentDefinition, AgentModel, DynamicDefinition, DynamicModelResult, DynamicResolveContext,
    ModelApi, ModelInstance, ModelOptions, ModelSelection, StaticModel, dynamic::DynamicResolver,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    provider: String,
    model_id: String,
    /// The base URL of a provider whose endpoint comes from its connection
    /// (`openai-compatible`), as this sandbox reaches it.
    base_url: Option<String>,
    transport: Option<String>,
    /// What the selected model advertises; absent when nothing advertises one.
    context_window_tokens: Option<u64>,
    /// The reasoning level Settings asks of this model; absent keeps the model's own default.
    reasoning_effort: Option<String>,
    /// The output one call asks for, sized by Studio for the reasoning level in effect.
    max_output_tokens: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Response {
    selection: Option<Selection>,
    #[serde(default)]
    web_search: bool,
    /// What the packaged model advertises when no Settings choice applies.
    #[serde(default)]
    context_window_tokens: Option<u64>,
    /// The reasoning level Studio resolved for the packaged model when no Settings choice applies.
    #[serde(default)]
    reasoning_effort: Option<String>,
    /// The output one call asks for on the packaged model, sized for the reasoning level in effect.
    #[serde(default)]
    max_output_tokens: Option<u64>,
}

/// Resolve a search only when Automatic and the current OpenRouter selection
/// authorize it. Other settings keep Studio's existing search implementation.
pub(crate) struct WebSearchModel {
    pub model: SharedModel,
    pub output: u64,
    pub reasoning: Option<adam::Reasoning>,
}

pub(crate) async fn openrouter_search_model(
    client: &crate::client::StudioClient,
) -> anyhow::Result<Option<WebSearchModel>> {
    let packaged = ExecutionConfig::from_env()?;
    let response: Response = serde_json::from_value(
        client
            .execute(
                "model.selection",
                json!({
                    "role":role(crate::minion::thread_minion()),
                    "model":{"provider":packaged.provider.name(),"modelId":packaged.model_id},
                    "webSearchCapable":true,"endpointCapable":true
                }),
            )
            .await?,
    )?;
    if !response.web_search {
        return Ok(None);
    }
    let (provider, model, output, reasoning) = match response.selection {
        Some(selection) => (
            selection.provider,
            selection.model_id,
            selection_output_tokens(selection.max_output_tokens).unwrap_or(16_384),
            selection_reasoning(selection.reasoning_effort.as_deref()),
        ),
        None => (
            packaged.provider.name().into(),
            packaged.model_id,
            16_384,
            None,
        ),
    };
    if provider != "openrouter" {
        return Ok(None);
    }
    let config = ExecutionConfig::parse("studio", &provider, Some(&model))?;
    let AgentModel::Static(StaticModel::Instance(instance)) = config.definition("Web search").model
    else {
        anyhow::bail!("The selected search model is unavailable.");
    };
    Ok(Some(WebSearchModel {
        model: crate::budgets::wrap(attached_model(&instance)?),
        output,
        reasoning,
    }))
}

pub(crate) fn definition(
    config: ExecutionConfig,
    description: &str,
    model_options: Option<ModelOptions>,
) -> AgentDefinition {
    let packaged = json!({"provider": config.provider.name(), "modelId": config.model_id});
    let mut definition = config.definition(description);
    definition.model_options = model_options;
    let AgentModel::Static(model) = definition.model.clone() else {
        unreachable!()
    };
    let fallback = ModelSelection {
        model,
        model_context_window_tokens: definition.model_context_window_tokens,
        reasoning: definition.reasoning,
        model_options: definition.model_options.clone(),
    };
    // Adam evaluates a dynamic model before each model call, as it did at each step start.
    let resolver: DynamicResolver<DynamicModelResult> = Arc::new(move |ctx| {
        let fallback = fallback.clone();
        let packaged = packaged.clone();
        Box::pin(async move { resolve(ctx, fallback, packaged).await.map_err(Into::into) })
    });
    definition.model = DynamicDefinition::new(resolver)
        .with_key_prefix("system-model-selection")
        .into();
    // Dynamic models carry these values in each selection, not static metadata.
    definition.model_context_window_tokens = None;
    definition.model_options = None;
    definition
}

async fn resolve(
    ctx: DynamicResolveContext,
    fallback: ModelSelection,
    packaged: serde_json::Value,
) -> anyhow::Result<ModelSelection> {
    let Some(auth) = ctx.session.auth.current.as_ref() else {
        return Ok(fallback);
    };
    let client = match crate::guidance::admitted_transport(auth, &ctx.session.id)? {
        Some(client) => client,
        // A resumed step need not replay turn admission. Revalidate the authored
        // root through Studio instead of depending on a process-local cache.
        None => {
            crate::capabilities::admit_root_client(
                auth,
                &ctx.session.id,
                ctx.turn.as_ref().map(|t| t.id.as_str()),
            )
            .await?
        }
    };
    let role = role(crate::minion::thread_minion());
    let response: Response = serde_json::from_value(
        client
            .execute(
                "model.selection",
                json!({
                    "role": role,
                    "model": packaged,
                    "webSearchCapable": true,
                    "packagedReasoningCapable": true,
                    "endpointCapable": true,
                }),
            )
            .await?,
    )?;
    let Some(selection) = response.selection else {
        let mut chosen = with_packaged_selection(fallback, &response);
        crate::model_broker::select_web_search(
            &mut chosen,
            packaged["provider"].as_str().unwrap_or(""),
            response.web_search,
        );
        return Ok(chosen);
    };
    anyhow::ensure!(
        matches!(
            selection.provider.as_str(),
            "openrouter" | "tuara" | "openai" | "anthropic" | "vertex" | "chatgpt"
        ) || selection.provider == OPENAI_COMPATIBLE,
        "Unsupported selected API provider"
    );
    if selection.provider == OPENAI_COMPATIBLE {
        return compatible_selection(&selection, &fallback);
    }
    let mut config =
        ExecutionConfig::parse("studio", &selection.provider, Some(&selection.model_id))?;
    if let Some(tokens) = selection.context_window_tokens {
        anyhow::ensure!(
            valid_window(tokens),
            "Invalid selected model context window"
        );
        config.context_window_tokens = tokens;
    }
    let AgentModel::Static(mut model) = config.definition("Selected model").model else {
        unreachable!()
    };
    if let StaticModel::Instance(instance) = &mut model {
        // Exact API-platform keys prevent subscription or saved-login fallback.
        instance.api_key_env = match config.provider {
            ModelProvider::OpenAi => Some("OPENAI_API_KEY".into()),
            ModelProvider::Anthropic => Some("ANTHROPIC_API_KEY".into()),
            ModelProvider::ChatGpt => {
                instance.api = Some(ModelApi::Responses);
                Some("SYSTEM_CODEX_ACCESS_TOKEN".into())
            }
            _ => instance.api_key_env.clone(),
        };
    }
    let mut chosen = selected(model, config.context_window_tokens, &fallback);
    chosen.reasoning = selection_reasoning(selection.reasoning_effort.as_deref());
    if let Some(tokens) = selection_output_tokens(selection.max_output_tokens) {
        crate::model_broker::ask_for_output(&mut chosen, tokens);
    }
    crate::model_broker::select_web_search(&mut chosen, &selection.provider, response.web_search);
    Ok(chosen)
}

/// Studio's name for a connection to any server that speaks OpenAI's Chat Completions API,
/// such as Ollama, LM Studio or vLLM.
const OPENAI_COMPATIBLE: &str = "openai-compatible";
/// What the packaged default assumes when the server advertises no window.
const COMPATIBLE_CONTEXT_WINDOW_TOKENS: u64 = 32_000;

/// An OpenAI-compatible server is OpenAI's Chat Completions API at the connection's base
/// URL, with the connection's key. Adam builds it with or without the host factory.
fn compatible_selection(
    selection: &Selection,
    fallback: &ModelSelection,
) -> anyhow::Result<ModelSelection> {
    let base_url = selection
        .base_url
        .as_deref()
        .filter(|url| compatible_base_url(url))
        .ok_or_else(|| anyhow::anyhow!("Invalid selected model endpoint"))?;
    anyhow::ensure!(
        !selection.model_id.trim().is_empty()
            && selection.model_id.len() <= 256
            && !selection.model_id.chars().any(char::is_control),
        "Invalid selected model"
    );
    let window = match selection.context_window_tokens {
        Some(tokens) => {
            anyhow::ensure!(
                valid_window(tokens),
                "Invalid selected model context window"
            );
            tokens
        }
        None => COMPATIBLE_CONTEXT_WINDOW_TOKENS,
    };
    let model = StaticModel::Instance(ModelInstance {
        provider: "openai".into(),
        model_id: selection.model_id.clone(),
        base_url: Some(base_url.into()),
        api_key_env: Some("OPENAI_API_KEY".into()),
        api: Some(compatible_api(selection)?),
        provider_options: None,
    });
    let mut chosen = selected(model, window, fallback);
    chosen.reasoning = selection_reasoning(selection.reasoning_effort.as_deref());
    if let Some(tokens) = selection_output_tokens(selection.max_output_tokens) {
        crate::model_broker::ask_for_output(&mut chosen, tokens);
    }
    Ok(chosen)
}

fn compatible_api(selection: &Selection) -> anyhow::Result<ModelApi> {
    match selection.transport.as_deref().unwrap_or("chat") {
        "chat" => Ok(ModelApi::ChatCompletions),
        "responses" => Ok(ModelApi::Responses),
        _ => anyhow::bail!(
            "The selected endpoint uses an unsupported API. Reconnect it in Settings."
        ),
    }
}

/// A host-only descriptor distinguishes customer Responses calls from fixed OpenAI.
/// The broker still reserves the canonical wire provider, with an explicit capability.
struct EndpointResponses(SharedModel);
impl adam::model::LanguageModel for EndpointResponses {
    fn provider(&self) -> &str {
        "openai-compatible.responses"
    }
    fn model_id(&self) -> &str {
        self.0.model_id()
    }
    fn stream(
        &self,
        request: adam::model::ModelRequest,
    ) -> adam::BoxFuture<'_, ModelResult<adam::model::ModelStream>> {
        self.0.stream(request)
    }
    fn verified_terminal_usage(
        &self,
        part: &adam::model::ModelStreamPart,
    ) -> Option<adam::model::ModelUsage> {
        self.0.verified_terminal_usage(part)
    }
}

/// The model a built-in coding session calls on the Delivery route
/// (`native_coding::Route::Delivery`): the thread's Delivery model as Studio's
/// `model.selection` names it (or the packaged model when Settings chose none), with the
/// credential the sandbox holds for that provider ([`coding_key`]), as [`attached_model`]
/// builds the delivery agent's own.
pub(crate) fn coding_model(selection: &serde_json::Value) -> anyhow::Result<SharedModel> {
    let selection: Selection = serde_json::from_value(selection.clone())
        .map_err(|_| anyhow::anyhow!("The Delivery model is not named"))?;
    anyhow::ensure!(
        !selection.model_id.trim().is_empty()
            && selection.model_id.len() <= 256
            && !selection.model_id.chars().any(char::is_control),
        "Invalid Delivery model"
    );
    let key = coding_key(&selection.provider).ok_or_else(|| {
        anyhow::anyhow!(
            "The built-in coding session cannot run on the {} Delivery model",
            selection.provider
        )
    })?;
    let (provider, api, base_url) = match selection.provider.as_str() {
        "openrouter" | "tuara" => (selection.provider.as_str(), ModelApi::ChatCompletions, None),
        "openai" => ("openai", ModelApi::Responses, None),
        "anthropic" => ("anthropic", ModelApi::Messages, None),
        _ => (
            "openai",
            compatible_api(&selection)?,
            Some(
                selection
                    .base_url
                    .clone()
                    .filter(|url| compatible_base_url(url))
                    .ok_or_else(|| anyhow::anyhow!("Invalid selected model endpoint"))?,
            ),
        ),
    };
    attached_model(&ModelInstance {
        provider: provider.into(),
        model_id: selection.model_id,
        base_url,
        api_key_env: Some(key.into()),
        api: Some(api),
        provider_options: None,
    })
    .map_err(|error| anyhow::anyhow!("{error}"))
}

/// The credential a built-in coding session needs for a Delivery `provider` on the Delivery
/// route; `None` for a provider it cannot run on there.
pub(crate) fn coding_key(provider: &str) -> Option<&'static str> {
    match provider {
        "openrouter" => Some("OPENROUTER_API_KEY"),
        "tuara" => Some("TUARA_API_KEY"),
        "openai" | OPENAI_COMPATIBLE => Some("OPENAI_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        _ => None,
    }
}

/// Studio sends a public HTTPS endpoint, or a server on the installation's computer as this
/// sandbox reaches it (OpenShell's host alias). The sandbox proxy enforces the same host.
fn compatible_base_url(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    let host_alias = url.host_str() == Some("host.openshell.internal");
    (url.scheme() == "https" || (host_alias && url.scheme() == "http"))
        && url.host_str().is_some_and(|host| host.contains('.'))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// A level Studio names is one this model advertises. `provider-default` is not a level.
fn selection_reasoning(effort: Option<&str>) -> Option<adam::Reasoning> {
    effort
        .and_then(adam::Reasoning::parse)
        .filter(|level| *level != adam::Reasoning::ProviderDefault)
}

fn selection_output_tokens(tokens: Option<u64>) -> Option<u64> {
    tokens.filter(|tokens| (1..=crate::model_broker::MAX_REQUESTED_OUTPUT_TOKENS).contains(tokens))
}

/// The Settings role this agent's work names. Studio decides the role again and ignores
/// this value: a thread's work is Delivery and Chief's work is Discovery. System has these
/// two agents and no others.
fn role(thread_minion: bool) -> &'static str {
    if thread_minion {
        "delivery"
    } else {
        "discovery"
    }
}

/// A Settings choice changes the model, never the agent's own options such as its cache TTL.
/// Its reasoning level and output allowance come from Studio with the selection.
fn selected(model: StaticModel, window: u64, fallback: &ModelSelection) -> ModelSelection {
    ModelSelection {
        model,
        model_context_window_tokens: Some(window),
        model_options: fallback.model_options.clone(),
        reasoning: None,
    }
}

fn valid_window(tokens: u64) -> bool {
    (4096..=2_000_000).contains(&tokens)
}

/// Compaction follows the window the model advertises, not the packaged default.
fn with_advertised_window(fallback: ModelSelection, advertised: Option<u64>) -> ModelSelection {
    match advertised.filter(|tokens| valid_window(*tokens)) {
        Some(tokens) => ModelSelection {
            model_context_window_tokens: Some(tokens),
            ..fallback
        },
        None => fallback,
    }
}

/// Applies Studio's advertised window, reasoning level, and output allowance for a packaged
/// model when no Settings model choice applies.
fn with_packaged_selection(fallback: ModelSelection, response: &Response) -> ModelSelection {
    let mut chosen = with_advertised_window(fallback, response.context_window_tokens);
    if let Some(reasoning) = selection_reasoning(response.reasoning_effort.as_deref()) {
        chosen.reasoning = Some(reasoning);
    }
    if let Some(tokens) = selection_output_tokens(response.max_output_tokens) {
        crate::model_broker::ask_for_output(&mut chosen, tokens);
    }
    chosen
}

/// Resolve only exact attached provider descriptors, never arbitrary endpoints or saved logins.
// Preserve the upstream structured ModelError at the provider boundary.
#[allow(clippy::result_large_err)]
pub(crate) fn attached_model(instance: &ModelInstance) -> ModelResult<SharedModel> {
    if instance.provider == "codex" {
        if crate::model_broker::enabled() {
            return Err(ModelError::config(
                "The hosted transport does not support this selected provider.",
            ));
        }
        return codex::attached_model(instance);
    }
    let compatible = instance.provider == "openai"
        && matches!(
            instance.api,
            Some(ModelApi::ChatCompletions | ModelApi::Responses)
        )
        && instance
            .base_url
            .as_deref()
            .is_some_and(compatible_base_url);
    let (key, api) = match instance.provider.as_str() {
        "openai" if compatible => ("OPENAI_API_KEY", instance.api.expect("compatible API")),
        "openrouter" => ("OPENROUTER_API_KEY", ModelApi::ChatCompletions),
        "tuara" => ("TUARA_API_KEY", ModelApi::ChatCompletions),
        "openai" => ("OPENAI_API_KEY", ModelApi::Responses),
        "anthropic" => ("ANTHROPIC_API_KEY", ModelApi::Messages),
        _ => return Err(ModelError::config("Unsupported selected API provider.")),
    };
    if (instance.base_url.is_some() && !compatible)
        || instance.provider_options.is_some()
        || instance.api_key_env.as_deref() != Some(key)
        || instance.api.is_some_and(|selected| selected != api)
    {
        return Err(ModelError::config(
            "Selected provider descriptor does not match its attached transport.",
        ));
    }
    let auth = if crate::model_broker::enabled() {
        crate::model_broker::descriptor_auth()
    } else {
        let key = crate::provider_environment::var(key)
            .map_err(|_| ModelError::config("Current provider environment is unavailable."))?
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ModelError::config("Selected provider is not attached to this environment.")
            })?;
        ModelAuth::ApiKey(key)
    };
    Ok(match instance.provider.as_str() {
        "openrouter" | "tuara" => {
            let base = if instance.provider == "openrouter" {
                adam::model::resolve::OPENROUTER_BASE_URL
            } else {
                adam::model::resolve::TUARA_BASE_URL
            };
            Arc::new(
                OpenAiChatModel::new(&instance.model_id, auth)
                    .with_base_url(base)
                    .with_provider(format!("{}.chat", instance.provider), &instance.provider),
            )
        }
        "openai" if compatible && api == ModelApi::Responses => {
            let model: SharedModel = Arc::new(
                OpenAiResponsesModel::new(&instance.model_id, auth)
                    .with_base_url(instance.base_url.as_deref().unwrap_or_default()),
            );
            if crate::model_broker::enabled() {
                Arc::new(EndpointResponses(model))
            } else {
                model
            }
        }
        "openai" if compatible => Arc::new(
            OpenAiChatModel::new(&instance.model_id, auth)
                .with_base_url(instance.base_url.as_deref().unwrap_or_default()),
        ),
        "openai" => Arc::new(OpenAiResponsesModel::new(&instance.model_id, auth)),
        "anthropic" => Arc::new(AnthropicModel::new(&instance.model_id, auth)),
        _ => unreachable!(),
    })
}

/// An OpenShell reference resolves only for the provider revision that issued it, and a
/// model built from Adam's default resolver holds the reference the agent booted with
/// (installations whose own provider is not Vertex install no host factory). After a
/// member reconnects or changes the selected provider, every call on that model fails
/// with `credential_unavailable` until the sandbox restarts. Each call therefore takes
/// the selected API provider's current reference ([`attached_model`]). A model the
/// session did not select, or one this cannot rebuild, is left as it is.
fn rebind_attached_api_model(inner: SharedModel) -> SharedModel {
    let Some(family) = inner.provider().split('.').next() else {
        return inner;
    };
    if !matches!(family, "openrouter" | "tuara" | "openai" | "anthropic") {
        return inner;
    }
    let selected = adam::context::load_context().ok().and_then(|context| {
        adam::context::get_effective_model_selection(&*context.lock())
            .ok()
            .flatten()
            .and_then(|selected| selected.model)
    });
    match selected {
        Some(instance) if same_attached_model(&instance, family, inner.model_id()) => {
            attached_model(&instance).unwrap_or(inner)
        }
        _ => inner,
    }
}

fn same_attached_model(instance: &ModelInstance, family: &str, model_id: &str) -> bool {
    instance.provider == family && instance.model_id == model_id && instance.api_key_env.is_some()
}

/// Bind a connected Codex descriptor before the existing native budget boundary.
/// A deployment's unselected ChatGPT model keeps its established credential owner.
// Preserve the upstream structured ModelError at the provider boundary.
#[allow(clippy::result_large_err)]
pub(crate) fn bind_attached_model(inner: SharedModel) -> ModelResult<SharedModel> {
    if inner.provider() != "codex.responses" {
        return Ok(rebind_attached_api_model(inner));
    }
    let context =
        adam::context::load_context().map_err(|error| ModelError::config(error.to_string()))?;
    let selected = adam::context::get_effective_model_selection(&*context.lock())
        .map_err(|error| ModelError::config(error.to_string()))?;
    if let Some(instance) = selected.and_then(|selected| selected.model)
        && instance.provider == "codex"
        && instance.api_key_env.as_deref() == Some("SYSTEM_CODEX_ACCESS_TOKEN")
    {
        return codex::attached_model(&instance);
    }
    Ok(inner)
}

#[cfg(test)]
mod advertised_window_tests {
    use super::*;

    fn packaged() -> ModelSelection {
        ModelSelection {
            model: StaticModel::Id("google/gemini-4-argon".into()),
            model_context_window_tokens: Some(32_768),
            reasoning: None,
            model_options: None,
        }
    }

    #[test]
    fn a_selection_carries_the_level_and_output_studio_sized_for_it() {
        let studio: Response = serde_json::from_value(json!({"selection":{
            "provider":"openrouter","modelId":"particle-ai/particle-1","contextWindowTokens":1_048_576,
            "reasoningEffort":"low","maxOutputTokens":12_288,"connectionId":"c","connectionRevision":1}}))
        .unwrap();
        let selection = studio.selection.unwrap();
        assert_eq!(
            selection_reasoning(selection.reasoning_effort.as_deref()),
            Some(adam::Reasoning::Low)
        );
        assert_eq!(
            selection_output_tokens(selection.max_output_tokens),
            Some(12_288)
        );
        // An older Studio sends neither: the model keeps its default and the agent its own ask.
        assert_eq!(selection_reasoning(None), None);
        assert_eq!(selection_reasoning(Some("provider-default")), None);
        assert_eq!(selection_reasoning(Some("turbo")), None);
        assert_eq!(selection_output_tokens(None), None);
        assert_eq!(selection_output_tokens(Some(0)), None);
        assert_eq!(selection_output_tokens(Some(1_000_000)), None);
    }

    #[test]
    fn an_openai_compatible_selection_is_openai_chat_at_the_connection_base_url() {
        let studio: Response = serde_json::from_value(json!({"selection":{
            "provider":"openai-compatible","modelId":"qwen2.5:1.5b",
            "baseUrl":"http://host.openshell.internal:11434/v1",
            "connectionId":"c","connectionRevision":1}}))
        .unwrap();
        let chosen = compatible_selection(&studio.selection.unwrap(), &packaged()).unwrap();
        let StaticModel::Instance(instance) = &chosen.model else {
            panic!("an explicit descriptor")
        };
        assert_eq!(instance.provider, "openai");
        assert_eq!(instance.api, Some(ModelApi::ChatCompletions));
        assert_eq!(
            instance.base_url.as_deref(),
            Some("http://host.openshell.internal:11434/v1")
        );
        assert_eq!(chosen.model_context_window_tokens, Some(32_000));
        for refused in [
            "http://127.0.0.1:11434/v1",
            "http://models.example.com/v1",
            "https://user:secret@models.example.com/v1",
            "https://models.example.com/v1?x=1",
        ] {
            assert!(!compatible_base_url(refused), "{refused}");
        }
        assert!(compatible_base_url("https://models.example.com/v1"));
    }

    #[test]
    fn chief_names_discovery_and_a_thread_names_delivery() {
        assert_eq!(role(false), "discovery");
        assert_eq!(role(true), "delivery");
    }

    #[test]
    fn compatible_responses_keeps_the_selected_transport_and_endpoint() {
        let mut selection: Selection = serde_json::from_value(json!({
            "provider":"openai-compatible", "modelId":"customer-model", "transport":"responses",
            "baseUrl":"https://models.example/v1"
        }))
        .unwrap();
        let chosen = compatible_selection(&selection, &packaged()).unwrap();
        let StaticModel::Instance(instance) = chosen.model else {
            panic!("explicit descriptor")
        };
        assert_eq!(instance.api, Some(ModelApi::Responses));
        assert_eq!(
            instance.base_url.as_deref(),
            Some("https://models.example/v1")
        );
        selection.transport = Some("unknown".into());
        assert!(compatible_selection(&selection, &packaged()).is_err());
    }

    #[test]
    fn packaged_model_uses_its_advertised_window() {
        let selection = with_advertised_window(packaged(), Some(1_048_576));
        assert_eq!(selection.model_context_window_tokens, Some(1_048_576));
    }

    #[test]
    fn packaged_window_stays_when_nothing_valid_is_advertised() {
        assert_eq!(
            with_advertised_window(packaged(), None).model_context_window_tokens,
            Some(32_768)
        );
        assert_eq!(
            with_advertised_window(packaged(), Some(10)).model_context_window_tokens,
            Some(32_768)
        );
    }

    #[test]
    fn a_settings_choice_keeps_the_agents_cache_lifetime() {
        let chief = ModelSelection {
            model_options: Some(crate::execution::chief_model_options()),
            ..packaged()
        };
        let choice = selected(StaticModel::Id("claude-x".into()), 200_000, &chief);
        assert_eq!(
            choice.model_options.and_then(|o| o.prompt_cache_ttl),
            Some(adam::PromptCacheTtl::OneHour)
        );
        assert_eq!(choice.model_context_window_tokens, Some(200_000));
        assert!(
            selected(choice.model, 1, &packaged())
                .model_options
                .is_none()
        );
    }

    #[test]
    fn studio_responses_parse_with_and_without_windows() {
        let old: Response = serde_json::from_value(json!({"selection":null})).unwrap();
        assert!(old.selection.is_none() && old.context_window_tokens.is_none());
        let packaged: Response =
            serde_json::from_value(json!({"selection":null,"contextWindowTokens":1_048_576}))
                .unwrap();
        assert_eq!(packaged.context_window_tokens, Some(1_048_576));
        let selected: Response = serde_json::from_value(json!({"selection":{
            "provider":"openrouter","modelId":"x/y","connectionId":"c","connectionRevision":1
        }}))
        .unwrap();
        assert!(selected.selection.unwrap().context_window_tokens.is_none());
    }

    #[test]
    fn packaged_selection_applies_reasoning_and_output_tokens_when_present() {
        let with_reasoning: Response = serde_json::from_value(json!({
            "selection": null,
            "contextWindowTokens": 1_048_576,
            "reasoningEffort": "low",
            "maxOutputTokens": 12_288
        }))
        .unwrap();
        let chosen = with_packaged_selection(packaged(), &with_reasoning);
        assert_eq!(chosen.model_context_window_tokens, Some(1_048_576));
        assert_eq!(chosen.reasoning, Some(adam::Reasoning::Low));
        assert!(chosen.model_options.is_some());

        // Older Studio omitting reasoning fields keeps the packaged fallback intact.
        let legacy: Response = serde_json::from_value(json!({
            "selection": null,
            "contextWindowTokens": 1_048_576
        }))
        .unwrap();
        let fallback_chosen = with_packaged_selection(packaged(), &legacy);
        assert_eq!(fallback_chosen.model_context_window_tokens, Some(1_048_576));
        assert_eq!(fallback_chosen.reasoning, None);
        assert!(fallback_chosen.model_options.is_none());
    }
}
