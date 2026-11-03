//! Studio selects an authorized provider at each native model boundary.
use crate::execution::{ExecutionConfig, ModelProvider};
mod codex;
use adam::model::{
    ModelError, ModelResult, SharedModel,
    model_auth::transport::ModelAuth,
    providers::{AnthropicModel, OpenAiChatModel, OpenAiResponsesModel},
};
use adam::{
    AgentDefinition, AgentModel, DynamicDefinition, DynamicEvent, DynamicModelResult,
    DynamicResolveContext, ModelApi, ModelInstance, ModelSelection, StaticModel,
    dynamic::DynamicResolver,
};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    provider: String,
    model_id: String,
    context_window_tokens: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    selection: Option<Selection>,
}

pub(crate) fn definition(
    config: ExecutionConfig,
    description: &str,
    specialist: bool,
) -> AgentDefinition {
    let mut definition = config.definition(description, specialist);
    let AgentModel::Static(model) = definition.model.clone() else {
        unreachable!()
    };
    let fallback = ModelSelection {
        model,
        model_context_window_tokens: definition.model_context_window_tokens,
        reasoning: definition.reasoning,
        model_options: definition.model_options.clone(),
    };
    let resolver: DynamicResolver<DynamicModelResult> = Arc::new(move |_, ctx| {
        let fallback = fallback.clone();
        Box::pin(async move { resolve(ctx, fallback).await.map_err(Into::into) })
    });
    definition.model =
        DynamicDefinition::new(BTreeMap::from([(DynamicEvent::StepStarted, resolver)]))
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
) -> anyhow::Result<ModelSelection> {
    let Some(auth) = ctx.session.auth.current.as_ref() else {
        return Ok(fallback);
    };
    let (client, _) = crate::guidance::admitted_client(auth, &ctx.session.id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Model selection requires admitted runtime scope"))?;
    // Only the admitted callback's canonical specialist identity can select a role;
    // Studio derives it again from its verified native claims.
    let scope = client.broker_scope();
    let role = match scope["specialist"].as_str() {
        Some("researcher" | "product-author" | "architect" | "planner" | "knowledge-curator") => {
            "discovery"
        }
        Some("delivery-steward") => "delivery",
        _ if crate::minion::thread_minion() => "delivery",
        _ => "system",
    };
    let response: Response = serde_json::from_value(
        client
            .execute("model.selection", json!({"role":role}))
            .await?,
    )?;
    let Some(selection) = response.selection else {
        return Ok(fallback);
    };
    anyhow::ensure!(
        matches!(
            selection.provider.as_str(),
            "openrouter" | "tuara" | "openai" | "anthropic" | "vertex" | "chatgpt"
        ),
        "Unsupported selected API provider"
    );
    let mut config =
        ExecutionConfig::parse("studio", &selection.provider, Some(&selection.model_id))?;
    anyhow::ensure!(
        (4096..=2_000_000).contains(&selection.context_window_tokens),
        "Invalid selected model context window"
    );
    config.context_window_tokens = selection.context_window_tokens;
    let AgentModel::Static(mut model) = config.definition("Selected model", false).model else {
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
    Ok(ModelSelection {
        model,
        model_context_window_tokens: Some(config.context_window_tokens),
        model_options: None,
        reasoning: None,
    })
}

/// Resolve only exact attached provider descriptors, never arbitrary endpoints or saved logins.
pub(crate) fn attached_model(instance: &ModelInstance) -> ModelResult<SharedModel> {
    if crate::model_broker::enabled() {
        return Err(ModelError::config(
            "Selected provider requires its attached OpenShell transport.",
        ));
    }
    if instance.provider == "codex" {
        return codex::attached_model(instance);
    }
    let (key, api) = match instance.provider.as_str() {
        "openrouter" => ("OPENROUTER_API_KEY", ModelApi::ChatCompletions),
        "tuara" => ("TUARA_API_KEY", ModelApi::ChatCompletions),
        "openai" => ("OPENAI_API_KEY", ModelApi::Responses),
        "anthropic" => ("ANTHROPIC_API_KEY", ModelApi::Messages),
        _ => return Err(ModelError::config("Unsupported selected API provider.")),
    };
    if instance.base_url.is_some()
        || instance.provider_options.is_some()
        || instance.api_key_env.as_deref() != Some(key)
        || instance.api.is_some_and(|selected| selected != api)
    {
        return Err(ModelError::config(
            "Selected provider descriptor does not match its attached transport.",
        ));
    }
    let key = crate::provider_environment::var(key)
        .map_err(|_| ModelError::config("Current provider environment is unavailable."))?
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ModelError::config("Selected provider is not attached to this environment.")
        })?;
    let auth = ModelAuth::ApiKey(key);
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
        "openai" => Arc::new(OpenAiResponsesModel::new(&instance.model_id, auth)),
        "anthropic" => Arc::new(AnthropicModel::new(&instance.model_id, auth)),
        _ => unreachable!(),
    })
}

/// Bind a connected Codex descriptor before the existing native budget boundary.
/// A deployment's unselected ChatGPT model keeps its established credential owner.
pub(crate) fn bind_attached_model(inner: SharedModel) -> ModelResult<SharedModel> {
    if inner.provider() != "codex.responses" {
        return Ok(inner);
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
