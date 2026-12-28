//! Studio selects an authorized provider at each native model boundary.
use crate::{
    execution::{ExecutionConfig, ModelProvider},
    model_window::{self, valid as valid_window},
};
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
    /// Studio could not read the list that advertises it.
    #[serde(default)]
    context_window_unavailable: bool,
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
    /// Studio could not read the list that advertises it.
    #[serde(default)]
    context_window_unavailable: bool,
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

const MODEL_SELECTION_CACHE_MAX_ENTRIES: usize = 256;
const MODEL_SELECTION_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ModelSelectionKey {
    turn: crate::client::TurnContextKey,
    role: String,
    packaged_provider: String,
    packaged_model_id: String,
    packaged_reasoning_capable: bool,
}

struct CachedModelSelection {
    cell: Arc<tokio::sync::OnceCell<serde_json::Value>>,
    created: std::time::Instant,
}

fn model_selection_cache()
-> &'static std::sync::Mutex<std::collections::BTreeMap<ModelSelectionKey, CachedModelSelection>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<ModelSelectionKey, CachedModelSelection>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

pub(crate) fn evict_turn_model_selection(session_id: &str, turn_id: &str) {
    if session_id.is_empty() || turn_id.is_empty() {
        return;
    }
    let Ok(mut cache) = model_selection_cache().lock() else {
        return;
    };
    cache.retain(|key, _| !(key.turn.session == session_id && key.turn.turn == turn_id));
}

#[cfg(test)]
pub(crate) fn clear_model_selection_cache() {
    if let Ok(mut cache) = model_selection_cache().lock() {
        cache.clear();
    }
}

fn is_model_selection_eviction_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<crate::client::CapabilityError>()
            .is_some_and(|cap| {
                matches!(
                    cap.status,
                    reqwest::StatusCode::UNAUTHORIZED
                        | reqwest::StatusCode::FORBIDDEN
                        | reqwest::StatusCode::CONFLICT
                )
            })
    })
}

/// Settings that let a model answer without a key in this environment: a workload identity, or
/// the development host's sign-ins and stand-in models.
const KEYLESS: [&str; 3] = [
    "SYSTEM_AGENT_MODEL_FEDERATION_JSON",
    "EVE_DEV",
    "EVE_MOCK_AUTHORED_MODELS",
];

/// Whether it is certain that this agent has no credential for the model it was packaged with.
/// Only the agent can tell: an installation can give a sandbox a key that Studio does not know.
/// Studio refuses a thread on this word, so any doubt answers no.
fn packaged_key_missing(provider: &str, brokered: bool, held: impl Fn(&str) -> bool) -> bool {
    let credentials: &[&str] = match ModelProvider::named(provider) {
        Some(ModelProvider::OpenRouter) => &[crate::execution::OPENROUTER_KEY_ENV],
        Some(ModelProvider::Tuara) => &[crate::execution::TUARA_KEY_ENV],
        Some(ModelProvider::OpenAi) => &["OPENAI_API_KEY"],
        Some(ModelProvider::Anthropic) => {
            &["ANTHROPIC_API_KEY", "SYSTEM_ANTHROPIC_TRANSPORT_TOKEN"]
        }
        // The packaged ChatGPT model never uses the sign-in a sandbox holds for a chosen one.
        Some(ModelProvider::ChatGpt) => &["SYSTEM_AGENT_CHATGPT_ACCESS_FILE"],
        // Vertex can take its access from the host, and Bedrock takes it from the broker.
        Some(ModelProvider::Vertex | ModelProvider::Bedrock) | None => return false,
    };
    !brokered && !KEYLESS.iter().chain(credentials).any(|name| held(name))
}

/// Whether the environment has a value for `name`, as this agent started with it or as the last
/// provider refresh left it. An environment that cannot be read may have one.
fn may_hold(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
        || !matches!(
            crate::provider_environment::var(name)
                .as_ref()
                .map(Option::as_deref),
            Ok(None | Some(""))
        )
}

async fn fetch_model_selection(
    client: &crate::client::StudioClient,
    role: &str,
    packaged: &serde_json::Value,
    packaged_reasoning_capable: bool,
) -> anyhow::Result<serde_json::Value> {
    fetch_model_selection_with_ttl(
        client,
        role,
        packaged,
        packaged_reasoning_capable,
        MODEL_SELECTION_CACHE_TTL,
    )
    .await
}

async fn fetch_model_selection_with_ttl(
    client: &crate::client::StudioClient,
    role: &str,
    packaged: &serde_json::Value,
    packaged_reasoning_capable: bool,
    ttl: std::time::Duration,
) -> anyhow::Result<serde_json::Value> {
    let arguments = if packaged_reasoning_capable {
        json!({
            "role": role,
            "model": packaged,
            "webSearchCapable": true,
            "packagedReasoningCapable": true,
            "contextWindowStateCapable": true,
            "endpointCapable": true,
            "packagedKeyMissing": packaged_key_missing(
                packaged["provider"].as_str().unwrap_or_default(),
                crate::model_broker::enabled(),
                may_hold,
            ),
        })
    } else {
        json!({
            "role": role,
            "model": packaged,
            "webSearchCapable": true,
            "contextWindowStateCapable": true,
            "endpointCapable": true,
        })
    };
    let Some(turn) = client.turn_context_key() else {
        return client.execute("model.selection", arguments).await;
    };
    let key = ModelSelectionKey {
        turn: turn.clone(),
        role: role.to_owned(),
        packaged_provider: packaged["provider"].as_str().unwrap_or_default().to_owned(),
        packaged_model_id: packaged["modelId"].as_str().unwrap_or_default().to_owned(),
        packaged_reasoning_capable,
    };
    let cell = {
        let Ok(mut cache) = model_selection_cache().lock() else {
            return client.execute("model.selection", arguments).await;
        };
        cache.retain(|_, entry| entry.created.elapsed() < ttl);
        if let Some(entry) = cache.get(&key) {
            entry.cell.clone()
        } else {
            if cache.len() >= MODEL_SELECTION_CACHE_MAX_ENTRIES
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, entry)| entry.created)
                    .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
            let cell = Arc::new(tokio::sync::OnceCell::new());
            cache.insert(
                key,
                CachedModelSelection {
                    cell: cell.clone(),
                    created: std::time::Instant::now(),
                },
            );
            cell
        }
    };
    let value = cell
        .get_or_try_init(|| async {
            match client.execute("model.selection", arguments).await {
                Ok(value) => Ok(value),
                Err(error) => {
                    if is_model_selection_eviction_error(&error) {
                        evict_turn_model_selection(&turn.session, &turn.turn);
                        crate::client::evict_turn_context(&turn.session, &turn.turn);
                    }
                    Err(error)
                }
            }
        })
        .await?;
    Ok(value.clone())
}

pub(crate) async fn openrouter_search_model(
    client: &crate::client::StudioClient,
) -> anyhow::Result<Option<WebSearchModel>> {
    let packaged = ExecutionConfig::from_env()?;
    let packaged_model = json!({
        "provider": packaged.provider.name(),
        "modelId": packaged.model_id,
    });
    let response: Response = serde_json::from_value(
        fetch_model_selection(
            client,
            role(crate::minion::thread_minion()),
            &packaged_model,
            false,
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

/// Studio has no model this thread can use. The text is Studio's sentence and nothing else: the
/// failed turn carries it as its message, and a thread shows only a sentence it knows exactly.
#[derive(Debug)]
struct NoModel(String);

impl std::fmt::Display for NoModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoModel {}

/// Studio's refusal of this thread's model choice as [`NoModel`]; any other error as it is.
fn no_model(error: anyhow::Error) -> anyhow::Error {
    match error
        .downcast_ref::<crate::client::CapabilityError>()
        .and_then(crate::client::CapabilityError::no_model_sentence)
    {
        Some(sentence) => NoModel(sentence.to_owned()).into(),
        None => error,
    }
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
        Some(client) => client.with_turn(ctx.turn.as_ref().map(|t| t.id.clone())),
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
        fetch_model_selection(&client, role, &packaged, true)
            .await
            .map_err(no_model)?,
    )?;
    let Some(selection) = response.selection else {
        let mut chosen = with_packaged_selection(fallback, &packaged, &response);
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
            "openrouter" | "tuara" | "openai" | "anthropic" | "vertex" | "chatgpt" | "bedrock"
        ) || selection.provider == OPENAI_COMPATIBLE,
        "Unsupported selected API provider"
    );
    if selection.provider == OPENAI_COMPATIBLE {
        return compatible_selection(&selection, &fallback);
    }
    let mut config =
        ExecutionConfig::parse("studio", &selection.provider, Some(&selection.model_id))?;
    if let Some(tokens) = selected_window(&selection)? {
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

/// The window of a model chosen in Settings, or `None` when its provider lists none for it.
fn selected_window(selection: &Selection) -> anyhow::Result<Option<u64>> {
    anyhow::ensure!(
        selection.context_window_tokens.is_none_or(valid_window),
        "Invalid selected model context window"
    );
    Ok(model_window::assumed(model_window::Advertised {
        provider: &selection.provider,
        model_id: &selection.model_id,
        tokens: selection.context_window_tokens,
        unavailable: selection.context_window_unavailable,
    }))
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

/// The model a built-in coding session calls itself (`native_coding::Route::Direct`), with the
/// credential the sandbox holds for its provider ([`coding_key`]), as [`attached_model`]
/// builds the delivery agent's own.
pub(crate) fn coding_model(selection: &serde_json::Value) -> anyhow::Result<SharedModel> {
    attached_model(&coding_instance(selection)?).map_err(|error| anyhow::anyhow!("{error}"))
}

/// The same model as a descriptor for the broker, which holds the credential.
pub(crate) fn brokered_coding_model(selection: &serde_json::Value) -> anyhow::Result<SharedModel> {
    let instance = coding_instance(selection)?;
    let transport = attached_transport(&instance).map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(build_attached(
        &instance,
        &transport,
        crate::model_broker::descriptor_auth(),
        true,
    ))
}

/// A `selection` of Studio's `model.selection` as a fixed provider descriptor.
fn coding_instance(selection: &serde_json::Value) -> anyhow::Result<ModelInstance> {
    let selection: Selection = serde_json::from_value(selection.clone())
        .map_err(|_| anyhow::anyhow!("The coding model is not named"))?;
    anyhow::ensure!(
        !selection.model_id.trim().is_empty()
            && selection.model_id.len() <= 256
            && !selection.model_id.chars().any(char::is_control),
        "Invalid coding model"
    );
    let key = coding_key(&selection.provider).ok_or_else(|| {
        anyhow::anyhow!(
            "The built-in coding session cannot run on the {} provider",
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
    Ok(ModelInstance {
        provider: provider.into(),
        model_id: selection.model_id,
        base_url,
        api_key_env: Some(key.into()),
        api: Some(api),
        provider_options: None,
    })
}

/// The credential a built-in coding session needs for `provider`; `None` for a provider it
/// cannot run on.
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

/// Applies Studio's advertised window, reasoning level, and output allowance for a packaged
/// model when no Settings model choice applies.
fn with_packaged_selection(
    fallback: ModelSelection,
    packaged: &serde_json::Value,
    response: &Response,
) -> ModelSelection {
    // Compaction follows the window the model advertises, not the packaged default.
    let window = model_window::assumed(model_window::Advertised {
        provider: packaged["provider"].as_str().unwrap_or_default(),
        model_id: packaged["modelId"].as_str().unwrap_or_default(),
        tokens: response.context_window_tokens,
        unavailable: response.context_window_unavailable,
    });
    let mut chosen = ModelSelection {
        model_context_window_tokens: window.or(fallback.model_context_window_tokens),
        ..fallback
    };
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
    let transport = attached_transport(instance)?;
    let brokered = crate::model_broker::enabled();
    let auth = if brokered {
        crate::model_broker::descriptor_auth()
    } else {
        let key = crate::provider_environment::var(transport.key)
            .map_err(|_| ModelError::config("Current provider environment is unavailable."))?
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ModelError::config("Selected provider is not attached to this environment.")
            })?;
        ModelAuth::ApiKey(key)
    };
    Ok(build_attached(instance, &transport, auth, brokered))
}

/// How an attached provider descriptor is called.
struct AttachedTransport {
    key: &'static str,
    api: ModelApi,
    /// The base URL comes from the connection (`openai-compatible`).
    compatible: bool,
}

/// Checks that a descriptor is exactly one this agent attaches, before any credential is read.
#[allow(clippy::result_large_err)]
fn attached_transport(instance: &ModelInstance) -> ModelResult<AttachedTransport> {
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
    Ok(AttachedTransport {
        key,
        api,
        compatible,
    })
}

fn build_attached(
    instance: &ModelInstance,
    transport: &AttachedTransport,
    auth: ModelAuth,
    brokered: bool,
) -> SharedModel {
    let AttachedTransport {
        api, compatible, ..
    } = *transport;
    match instance.provider.as_str() {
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
            if brokered {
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
    }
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
    match selected_instance() {
        Some(instance) if same_attached_model(&instance, family, inner.model_id()) => {
            attached_model(&instance).unwrap_or(inner)
        }
        _ => inner,
    }
}

/// The connection the session's effective model selection names.
fn selected_instance() -> Option<ModelInstance> {
    let context = adam::context::load_context().ok()?;
    let selected = adam::context::get_effective_model_selection(&*context.lock()).ok()?;
    selected?.model
}

/// Whether the session's model runs on a server that only speaks OpenAI's API. Only such a
/// connection names a base URL. A direct Responses call has the same provider name as OpenAI.
pub(crate) fn on_compatible_endpoint(model_id: &str) -> bool {
    selected_instance().is_some_and(|instance| {
        instance.provider == "openai"
            && instance.model_id == model_id
            && instance.base_url.is_some()
    })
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

    /// A direct Responses call names its provider the same for OpenAI and for a team's own
    /// server, so only the chosen connection tells them apart.
    #[tokio::test]
    async fn only_a_connection_with_a_base_url_is_a_compatible_endpoint() {
        use adam::context::keys::{
            LIVE_STEP_DYNAMIC_MODEL_SELECTION_KEY, LiveDynamicModelSelection,
        };
        let on_endpoint = |provider: &str, base_url: Option<&str>| {
            let context: adam::context::SharedContext = Default::default();
            context.lock().set(
                &LIVE_STEP_DYNAMIC_MODEL_SELECTION_KEY,
                Some(LiveDynamicModelSelection {
                    model: Some(ModelInstance {
                        provider: provider.into(),
                        model_id: "chosen".into(),
                        base_url: base_url.map(Into::into),
                        api_key_env: Some("OPENAI_API_KEY".into()),
                        api: Some(ModelApi::Responses),
                        provider_options: None,
                    }),
                    reference: adam::model::reference_for_id("openai/chosen"),
                }),
            );
            adam::context::scoped(context, async {
                (
                    on_compatible_endpoint("chosen"),
                    on_compatible_endpoint("another"),
                )
            })
        };
        let server = Some("https://models.example/v1");
        assert_eq!(on_endpoint("openai", server).await, (true, false));
        assert_eq!(on_endpoint("openai", None).await, (false, false));
        assert!(
            !on_compatible_endpoint("chosen"),
            "no session is no endpoint"
        );
    }

    /// The harness puts the error's text in the failed turn's message, and a thread shows it only
    /// when it is exactly Studio's sentence.
    #[test]
    fn a_thread_without_a_model_fails_with_exactly_studios_sentence() {
        use crate::client::{CapabilityError, THREAD_HAS_NO_MODEL};
        let web: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../studio/web/src/model-refusals.json"
            ))
            .unwrap(),
        )
        .unwrap();
        let sentence = web["sentences"][THREAD_HAS_NO_MODEL].as_str().unwrap();
        let refused = |capability: &str, code: Option<&str>| {
            no_model(
                CapabilityError {
                    capability: capability.into(),
                    status: reqwest::StatusCode::CONFLICT,
                    message: sentence.into(),
                    code: code.map(Into::into),
                    retryable: None,
                }
                .into(),
            )
        };
        let error = refused("model.selection", Some(THREAD_HAS_NO_MODEL));
        assert_eq!(error.to_string(), sentence);
        let harness = adam_harness::HarnessError::from_box(error.into());
        assert_eq!(harness.error_message(), sentence);
        // Any other refusal keeps the agent's own words, which name the call.
        for other in [
            refused("model.selection", None),
            refused("team.get", Some(THREAD_HAS_NO_MODEL)),
        ] {
            assert!(other.downcast_ref::<CapabilityError>().is_some());
            assert_ne!(other.to_string(), sentence);
        }
    }

    /// Studio refuses a thread on this word, so the agent says it only when it is certain.
    #[test]
    fn a_missing_key_for_the_packaged_model_is_named_only_when_certain() {
        let keys = [
            ("openrouter", "OPENROUTER_API_KEY"),
            ("tuara", "TUARA_API_KEY"),
            ("openai", "OPENAI_API_KEY"),
            ("anthropic", "ANTHROPIC_API_KEY"),
            ("anthropic", "SYSTEM_ANTHROPIC_TRANSPORT_TOKEN"),
            ("chatgpt", "SYSTEM_AGENT_CHATGPT_ACCESS_FILE"),
        ];
        for (provider, key) in keys {
            assert!(
                packaged_key_missing(provider, false, |_| false),
                "{provider}"
            );
            assert!(!packaged_key_missing(provider, false, |name| name == key));
            // A key for another provider does not serve this one.
            assert!(packaged_key_missing(provider, false, |name| {
                name == "SYSTEM_CODEX_ACCESS_TOKEN"
            }));
            // The broker, a workload identity and a development host need no key here.
            assert!(!packaged_key_missing(provider, true, |_| false));
            for keyless in KEYLESS {
                assert!(!packaged_key_missing(provider, false, |name| {
                    name == keyless
                }));
            }
        }
        for unsure in ["vertex", "bedrock", "another", ""] {
            assert!(!packaged_key_missing(unsure, false, |_| false), "{unsure}");
        }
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

    /// The packaged model's window after Studio's reply `studio`, for a model of this name.
    fn packaged_window(model_id: &str, studio: serde_json::Value) -> Option<u64> {
        let response = serde_json::from_value(studio).unwrap();
        let named = json!({"provider": "vertex", "modelId": model_id});
        with_packaged_selection(packaged(), &named, &response).model_context_window_tokens
    }

    #[test]
    fn packaged_model_uses_its_advertised_window() {
        let studio = json!({"selection":null,"contextWindowTokens":1_048_576});
        assert_eq!(packaged_window("advertised", studio), Some(1_048_576));
    }

    #[test]
    fn packaged_window_stays_when_nothing_valid_is_advertised() {
        for studio in [
            json!({"selection":null}),
            json!({"selection":null,"contextWindowTokens":null}),
            json!({"selection":null,"contextWindowTokens":10}),
        ] {
            assert_eq!(packaged_window("unlisted", studio), Some(32_768));
        }
    }

    #[test]
    fn an_unreadable_model_list_never_shrinks_the_packaged_window() {
        let unreadable =
            || json!({"selection":null,"contextWindowTokens":null,"contextWindowUnavailable":true});
        assert_eq!(packaged_window("outage", unreadable()), Some(2_000_000));
        let studio = json!({"selection":null,"contextWindowTokens":1_048_576});
        assert_eq!(packaged_window("outage", studio), Some(1_048_576));
        assert_eq!(packaged_window("outage", unreadable()), Some(1_048_576));
    }

    #[test]
    fn an_unreadable_model_list_never_shrinks_a_chosen_models_window() {
        let window = |tokens: Option<u64>, unavailable: bool| {
            let selection: Selection = serde_json::from_value(json!({
                "provider":"anthropic","modelId":"chosen-in-an-outage",
                "contextWindowTokens":tokens,"contextWindowUnavailable":unavailable
            }))
            .unwrap();
            selected_window(&selection)
        };
        assert_eq!(window(None, false).unwrap(), None);
        assert_eq!(window(None, true).unwrap(), Some(2_000_000));
        assert_eq!(window(Some(200_000), false).unwrap(), Some(200_000));
        assert_eq!(window(None, true).unwrap(), Some(200_000));
        assert!(window(Some(10), false).is_err());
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
        let chosen = with_packaged_selection(packaged(), &json!({}), &with_reasoning);
        assert_eq!(chosen.model_context_window_tokens, Some(1_048_576));
        assert_eq!(chosen.reasoning, Some(adam::Reasoning::Low));
        assert!(chosen.model_options.is_some());

        // Older Studio omitting reasoning fields keeps the packaged fallback intact.
        let legacy: Response = serde_json::from_value(json!({
            "selection": null,
            "contextWindowTokens": 1_048_576
        }))
        .unwrap();
        let fallback_chosen = with_packaged_selection(packaged(), &json!({}), &legacy);
        assert_eq!(fallback_chosen.model_context_window_tokens, Some(1_048_576));
        assert_eq!(fallback_chosen.reasoning, None);
        assert!(fallback_chosen.model_options.is_none());
    }
}

#[cfg(test)]
mod model_selection_cache_tests {
    use super::{
        MODEL_SELECTION_CACHE_TTL, clear_model_selection_cache, evict_turn_model_selection,
        fetch_model_selection, fetch_model_selection_with_ttl,
    };
    use crate::client::{StudioClient, clear_turn_context_cache, evict_turn_context};
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const OPS_PATH: &str = "/internal/agent/conversations/conversation/operations";

    fn selection_body(model_id: &str) -> Value {
        json!({
            "selection": {
                "provider": "openrouter",
                "modelId": model_id,
                "contextWindowTokens": 200_000,
                "connectionId": "conn-1",
                "connectionRevision": 1
            },
            "webSearch": false
        })
    }

    fn context_body(revision: i64) -> Value {
        json!({
            "organizationId": "org",
            "actorId": "actor",
            "initiatingActorId": "actor",
            "conversationId": "conversation",
            "audience": [],
            "policyRevision": revision,
            "capabilities": ["memory.recall", "projects.search", "team.progress"]
        })
    }

    fn packaged() -> Value {
        json!({"provider": "openrouter", "modelId": "particle-ai/particle-1"})
    }

    #[tokio::test]
    async fn model_selection_coalesces_within_turn_and_isolates_tenant_and_key_fields() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_model_selection_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        struct Counter(Arc<AtomicUsize>);
        impl Respond for Counter {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(body["capability"], "model.selection");
                let n = self.0.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(20))
                    .set_body_json(selection_body(&format!("model-{n}")))
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Counter(hits.clone()))
            .mount(&studio)
            .await;
        Mock::given(method("POST"))
            .and(path(
                "/internal/agent/conversations/conversation-2/operations",
            ))
            .respond_with(Counter(hits.clone()))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let pkg = packaged();
        let client_t1 = StudioClient::for_tests_at(&base).with_turn(Some("turn-1".into()));

        // Concurrent + sequential calls within the same turn coalesce to 1 HTTP hit.
        let (r1, r2, r3) = tokio::join!(
            fetch_model_selection(&client_t1, "discovery", &pkg, true),
            fetch_model_selection(&client_t1, "discovery", &pkg, true),
            fetch_model_selection(&client_t1, "discovery", &pkg, true),
        );
        assert_eq!(r1.unwrap()["selection"]["modelId"], "model-1");
        assert_eq!(r2.unwrap()["selection"]["modelId"], "model-1");
        assert_eq!(r3.unwrap()["selection"]["modelId"], "model-1");
        let r4 = fetch_model_selection(&client_t1, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(r4["selection"]["modelId"], "model-1");
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // Different role never shares cache entry.
        let delivery = fetch_model_selection(&client_t1, "delivery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(delivery["selection"]["modelId"], "model-2");
        assert_eq!(hits.load(Ordering::Acquire), 2);

        // Different packaged_reasoning_capable never shares cache entry.
        let search_sel = fetch_model_selection(&client_t1, "discovery", &pkg, false)
            .await
            .unwrap();
        assert_eq!(search_sel["selection"]["modelId"], "model-3");
        assert_eq!(hits.load(Ordering::Acquire), 3);

        // Different turn never shares cache entry.
        let client_t2 = StudioClient::for_tests_at(&base).with_turn(Some("turn-2".into()));
        let t2 = fetch_model_selection(&client_t2, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(t2["selection"]["modelId"], "model-4");
        assert_eq!(hits.load(Ordering::Acquire), 4);

        // Different actor never shares cache entry.
        let other_actor = client_t1
            .clone()
            .with_test_scope("conversation", "actor-2", None);
        let a2 = fetch_model_selection(&other_actor, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(a2["selection"]["modelId"], "model-5");
        assert_eq!(hits.load(Ordering::Acquire), 5);

        // Different conversation never shares cache entry.
        let other_conv = client_t1
            .clone()
            .with_test_scope("conversation-2", "actor", None);
        let c2 = fetch_model_selection(&other_conv, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(c2["selection"]["modelId"], "model-6");
        assert_eq!(hits.load(Ordering::Acquire), 6);

        // Different external_grant never shares cache entry.
        let other_grant =
            client_t1
                .clone()
                .with_test_scope("conversation", "actor", Some("grant-1"));
        let g1 = fetch_model_selection(&other_grant, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(g1["selection"]["modelId"], "model-7");
        assert_eq!(hits.load(Ordering::Acquire), 7);

        // None/empty turn bypasses cache on every call.
        let client_no_turn = StudioClient::for_tests_at(&base).with_turn(None);
        fetch_model_selection(&client_no_turn, "discovery", &pkg, true)
            .await
            .unwrap();
        fetch_model_selection(&client_no_turn, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 9);
    }

    #[tokio::test]
    async fn model_selection_errors_are_never_cached_and_auth_or_conflict_evicts() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_model_selection_cache();
        clear_turn_context_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        struct Scripted(Arc<AtomicUsize>);
        impl Respond for Scripted {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let n = self.0.fetch_add(1, Ordering::AcqRel);
                if body["capability"] == "context" {
                    return ResponseTemplate::new(200).set_body_json(context_body(n as i64 + 1));
                }
                match n {
                    // 0 = context initial, 1 = 401, 2 = 403, 3 = 409, 4+ = 200
                    1 => ResponseTemplate::new(401).set_body_json(json!({"error": "unauthorized"})),
                    2 => ResponseTemplate::new(403).set_body_json(json!({"error": "forbidden"})),
                    3 => ResponseTemplate::new(409).set_body_json(json!({"error": "conflict"})),
                    _ => ResponseTemplate::new(200)
                        .set_body_json(selection_body(&format!("recovered-{n}"))),
                }
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Scripted(hits.clone()))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let pkg = packaged();
        let client = StudioClient::for_tests_at(&base).with_turn(Some("turn-err".into()));

        // Seed turn context first (hit 0).
        let ctx1 = client.context_for_turn().await.unwrap();
        assert_eq!(ctx1.policy_revision, 1);

        // 401, 403, 409 are never cached and evict turn context.
        assert!(
            fetch_model_selection(&client, "discovery", &pkg, true)
                .await
                .is_err()
        );
        assert!(
            fetch_model_selection(&client, "discovery", &pkg, true)
                .await
                .is_err()
        );
        assert!(
            fetch_model_selection(&client, "discovery", &pkg, true)
                .await
                .is_err()
        );

        // Next call succeeds and is cached.
        let ok = fetch_model_selection(&client, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(ok["selection"]["modelId"], "recovered-4");
        let cached = fetch_model_selection(&client, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(cached["selection"]["modelId"], "recovered-4");
        assert_eq!(hits.load(Ordering::Acquire), 5);

        // Context was evicted by the 401/403/409 so it refetches.
        let ctx2 = client.context_for_turn().await.unwrap();
        assert_eq!(ctx2.policy_revision, 6);
        assert_eq!(hits.load(Ordering::Acquire), 6);
    }

    #[tokio::test]
    async fn model_selection_ttl_is_30s_and_eviction_is_turn_scoped() {
        assert_eq!(MODEL_SELECTION_CACHE_TTL, Duration::from_secs(30));

        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_model_selection_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        struct Counter(Arc<AtomicUsize>);
        impl Respond for Counter {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200).set_body_json(selection_body(&format!("m-{n}")))
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Counter(hits.clone()))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let pkg = packaged();
        let t1 = StudioClient::for_tests_at(&base).with_turn(Some("turn-1".into()));
        let t2 = StudioClient::for_tests_at(&base).with_turn(Some("turn-2".into()));

        let v1 =
            fetch_model_selection_with_ttl(&t1, "discovery", &pkg, true, Duration::from_millis(25))
                .await
                .unwrap();
        let v2 = fetch_model_selection(&t2, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(v1["selection"]["modelId"], "m-1");
        assert_eq!(v2["selection"]["modelId"], "m-2");
        assert_eq!(hits.load(Ordering::Acquire), 2);

        // Evicting turn-1 leaves turn-2 cached.
        evict_turn_model_selection("session", "turn-1");
        let v2_again = fetch_model_selection(&t2, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(v2_again["selection"]["modelId"], "m-2");
        assert_eq!(hits.load(Ordering::Acquire), 2);

        // turn-1 refetches after eviction.
        let v1_refetched =
            fetch_model_selection_with_ttl(&t1, "discovery", &pkg, true, Duration::from_millis(25))
                .await
                .unwrap();
        assert_eq!(v1_refetched["selection"]["modelId"], "m-3");
        assert_eq!(hits.load(Ordering::Acquire), 3);

        // TTL expiry refetches.
        tokio::time::sleep(Duration::from_millis(40)).await;
        let v1_expired =
            fetch_model_selection_with_ttl(&t1, "discovery", &pkg, true, Duration::from_millis(25))
                .await
                .unwrap();
        assert_eq!(v1_expired["selection"]["modelId"], "m-4");
        assert_eq!(hits.load(Ordering::Acquire), 4);
    }

    #[tokio::test]
    async fn multi_step_turn_coalesces_five_tool_and_five_model_calls_then_evicts() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_model_selection_cache();
        clear_turn_context_cache();

        let context_hits = Arc::new(AtomicUsize::new(0));
        let selection_hits = Arc::new(AtomicUsize::new(0));
        struct Counter {
            context: Arc<AtomicUsize>,
            selection: Arc<AtomicUsize>,
        }
        impl Respond for Counter {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                match body["capability"].as_str() {
                    Some("context") => {
                        let n = self.context.fetch_add(1, Ordering::AcqRel) + 1;
                        ResponseTemplate::new(200).set_body_json(context_body(n as i64))
                    }
                    Some("model.selection") => {
                        let n = self.selection.fetch_add(1, Ordering::AcqRel) + 1;
                        ResponseTemplate::new(200).set_body_json(selection_body(&format!("m-{n}")))
                    }
                    other => panic!("unexpected capability: {other:?}"),
                }
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Counter {
                context: context_hits.clone(),
                selection: selection_hits.clone(),
            })
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let pkg = packaged();
        let client = StudioClient::for_tests_at(&base).with_turn(Some("turn-multi".into()));

        // 5 tool calls (context_for_turn) + 5 model steps (fetch_model_selection) -> 1 + 1 HTTP hits.
        for _ in 0..5 {
            let ctx = client.context_for_turn().await.unwrap();
            assert_eq!(ctx.policy_revision, 1);
            let sel = fetch_model_selection(&client, "discovery", &pkg, true)
                .await
                .unwrap();
            assert_eq!(sel["selection"]["modelId"], "m-1");
        }
        assert_eq!(context_hits.load(Ordering::Acquire), 1);
        assert_eq!(selection_hits.load(Ordering::Acquire), 1);

        // Simulated mutating tool / turn-end eviction forces both to refetch on next call.
        evict_turn_context("session", "turn-multi");
        evict_turn_model_selection("session", "turn-multi");

        let ctx_after = client.context_for_turn().await.unwrap();
        assert_eq!(ctx_after.policy_revision, 2);
        let sel_after = fetch_model_selection(&client, "discovery", &pkg, true)
            .await
            .unwrap();
        assert_eq!(sel_after["selection"]["modelId"], "m-2");
        assert_eq!(context_hits.load(Ordering::Acquire), 2);
        assert_eq!(selection_hits.load(Ordering::Acquire), 2);
    }
}
