//! Model limits come from what the provider advertises. OpenRouter's public model list
//! advertises a context window for every model Studio can select, without a credential.
use super::*;
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
const FRESH: Duration = Duration::from_secs(300);
/// A failed fetch is remembered briefly so model steps do not each wait on the network.
const RETRY: Duration = Duration::from_secs(60);
/// ChatGPT's model list does not advertise a window. Every Codex model advertises at least
/// 272k on its backend; this matches the agent compiler's ChatGPT default below that.
const CHATGPT_CONTEXT_WINDOW_TOKENS: u64 = 200_000;
/// Reasoning levels from least to most, as OpenRouter's index and the agent harness name them.
pub(crate) const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// What a model advertises about its reasoning: the levels it accepts, least first, and the
/// one it uses when a call names none. Both are empty for a model that advertises neither.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reasoning {
    pub efforts: Vec<String>,
    pub default: Option<String>,
}
type CachedModels = Option<(Instant, Option<Vec<Value>>)>;
static CACHE: OnceLock<Mutex<CachedModels>> = OnceLock::new();
fn unavailable() -> AppError {
    AppError::Unavailable("Could not load OpenRouter models. Enter a model ID or try again.".into())
}
pub(super) async fn openrouter() -> AppResult<Vec<Value>> {
    let mut cache = CACHE.get_or_init(|| Mutex::new(None)).lock().await;
    if let Some((at, models)) = &*cache {
        match models {
            Some(models) if at.elapsed() < FRESH => return Ok(models.clone()),
            None if at.elapsed() < RETRY => return Err(unavailable()),
            _ => {}
        }
    }
    let fetched = fetch().await;
    *cache = Some((Instant::now(), fetched.as_ref().ok().cloned()));
    fetched
}
async fn fetch() -> AppResult<Vec<Value>> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| unavailable())?;
    let mut response = client
        .get("https://openrouter.ai/api/v1/models")
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk)
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    parse(&value).ok_or_else(unavailable)
}
fn parse(value: &Value) -> Option<Vec<Value>> {
    Some(
        value["data"]
            .as_array()?
            .iter()
            .take(5000)
            .filter_map(|item| {
                let id = item["id"].as_str().filter(|id| valid_model(id))?;
                let name = item["name"]
                    .as_str()
                    .filter(|name| name.len() <= 256)
                    .unwrap_or(id);
                let mut model = json!({"id":id,"name":name});
                if let Some(context) = item["context_length"].as_u64() {
                    model["contextWindowTokens"] = json!(context.clamp(4096, 2_000_000));
                }
                let supported: Vec<&str> = item["reasoning"]["supported_efforts"]
                    .as_array()
                    .map(|efforts| efforts.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let efforts: Vec<&str> = EFFORTS
                    .into_iter()
                    .filter(|effort| supported.contains(effort))
                    .collect();
                if !efforts.is_empty() {
                    model["reasoningEfforts"] = json!(efforts);
                }
                if let Some(default) = item["reasoning"]["default_effort"]
                    .as_str()
                    .filter(|effort| EFFORTS.contains(effort))
                {
                    model["defaultReasoningEffort"] = json!(default);
                }
                Some(model)
            })
            .collect(),
    )
}
/// The models a server on this installation's own computer lists (Ollama, LM Studio), so a
/// person picks one instead of typing its name. Studio shares that computer and such a list
/// needs no key. Any other endpoint, or a server that does not answer, lists nothing, and
/// the person enters a model ID.
pub(super) async fn local_compatible(endpoint: &str) -> AppResult<Vec<Value>> {
    let Some(base) =
        system_provider_library::local_endpoint(endpoint, crate::providers::endpoint_reach()?)
    else {
        return Ok(Vec::new());
    };
    let url = format!("{}/models", base.as_str().trim_end_matches('/'));
    let fetched = async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .ok()?;
        let response = client.get(&url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let bytes = response.bytes().await.ok()?;
        (bytes.len() <= 1024 * 1024).then_some(())?;
        serde_json::from_slice::<Value>(&bytes).ok()
    }
    .await;
    let Some(value) = fetched else {
        tracing::info!("the local model server listed no models; a model ID can be entered");
        return Ok(Vec::new());
    };
    Ok(compatible_models(&value))
}
/// The model ids an OpenAI-compatible `/models` answer lists.
fn compatible_models(value: &Value) -> Vec<Value> {
    value["data"]
        .as_array()
        .into_iter()
        .flatten()
        .take(500)
        .filter_map(|item| item["id"].as_str())
        .filter(|id| super::selection::model_for_library("openai-compatible", id))
        .map(|id| json!({"id":id,"name":id}))
        .collect()
}
/// The OpenRouter id under which each agent provider's model advertises its limits.
fn advertised_id(provider: &str, model: &str) -> Option<String> {
    match provider {
        "openrouter" | "tuara" => Some(model.to_owned()),
        "vertex" => Some(format!("google/{model}")),
        "anthropic" => Some(format!("anthropic/{model}")),
        "bedrock" => {
            // The catalog uses dotted Claude versions. Keep the regional inference
            // profile unchanged everywhere except this lookup.
            let name = model
                .strip_prefix("us.")
                .unwrap_or(model)
                .strip_prefix("anthropic.")?;
            let version = match name.rsplit_once('-') {
                Some((base, minor))
                    if minor.len() == 1
                        && minor.as_bytes()[0].is_ascii_digit()
                        && base.ends_with(|c: char| c.is_ascii_digit()) =>
                {
                    format!("{base}.{minor}")
                }
                _ => name.to_owned(),
            };
            Some(format!("anthropic/{version}"))
        }
        "openai" => Some(format!("openai/{model}")),
        _ => None,
    }
}
fn window_in(models: &[Value], id: &str) -> Option<u64> {
    models
        .iter()
        .find(|model| model["id"] == id)
        .and_then(|model| model["contextWindowTokens"].as_u64())
}
fn reasoning_in(models: &[Value], id: &str) -> Reasoning {
    let Some(model) = models.iter().find(|model| model["id"] == id) else {
        return Reasoning::default();
    };
    Reasoning {
        efforts: model["reasoningEfforts"]
            .as_array()
            .map(|efforts| {
                efforts
                    .iter()
                    .filter_map(|effort| effort.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        default: model["defaultReasoningEffort"].as_str().map(str::to_owned),
    }
}
/// The reasoning the model advertises, for an agent provider name and model id. Empty when
/// the index is unavailable or lists nothing for the model.
pub(crate) async fn advertised_reasoning(provider: &str, model: &str) -> Reasoning {
    let Some(id) = advertised_id(provider, model) else {
        return Reasoning::default();
    };
    match openrouter().await {
        Ok(models) => reasoning_in(&models, &id),
        Err(_) => Reasoning::default(),
    }
}
/// Replaces the index with `models`, as OpenRouter's list would give them, so a test reads no network.
#[cfg(test)]
pub(crate) async fn set_for_test(models: Value) {
    *CACHE.get_or_init(|| Mutex::new(None)).lock().await =
        Some((Instant::now(), parse(&json!({"data":models}))));
}
/// The context window the model advertises, for an agent provider name and model id.
pub(crate) async fn advertised_window(provider: &str, model: &str) -> Option<u64> {
    if provider == "chatgpt" {
        return Some(CHATGPT_CONTEXT_WINDOW_TOKENS);
    }
    let id = advertised_id(provider, model)?;
    window_in(&openrouter().await.ok()?, &id)
}
#[cfg(test)]
mod advertised_tests {
    use super::*;
    #[test]
    fn provider_models_map_to_their_advertised_limits() {
        let models = parse(&json!({"data":[
            {"id":"google/gemini-4-argon","name":"Argon","context_length":1_048_576},
            {"id":"anthropic/claude-sonnet-5","context_length":1_000_000},
            {"id":"anthropic/claude-sonnet-4.6","context_length":200_000},
            {"id":"openai/unadvertised"}
        ]}))
        .unwrap();
        let window = |provider, model| window_in(&models, &advertised_id(provider, model)?);
        assert_eq!(window("vertex", "gemini-4-argon"), Some(1_048_576));
        assert_eq!(window("tuara", "google/gemini-4-argon"), Some(1_048_576));
        assert_eq!(window("anthropic", "claude-sonnet-5"), Some(1_000_000));
        assert_eq!(
            window("bedrock", "us.anthropic.claude-sonnet-4-6"),
            Some(200_000)
        );
        assert_eq!(
            window("bedrock", "anthropic.claude-sonnet-5"),
            Some(1_000_000)
        );
        assert_eq!(window("openai", "unadvertised"), None);
        assert_eq!(advertised_id("chatgpt", "gpt-6.1-sol"), None);
    }
    #[test]
    fn a_model_advertises_its_reasoning_levels_least_first() {
        let models = parse(&json!({"data":[
            {"id":"particle-ai/particle-1","reasoning":{"supported_efforts":["max","xhigh","high","medium","low","minimal","none","turbo"],"default_effort":"high"}},
            {"id":"google/gemini-4-argon","reasoning":{"mandatory":true,"supported_efforts":["high","medium","low"],"default_effort":"medium"}},
            {"id":"openai/plain","reasoning":null}
        ]}))
        .unwrap();
        let particle = reasoning_in(&models, "particle-ai/particle-1");
        assert_eq!(particle.efforts, EFFORTS);
        assert_eq!(particle.default.as_deref(), Some("high"));
        let argon = reasoning_in(&models, &advertised_id("vertex", "gemini-4-argon").unwrap());
        assert_eq!(argon.efforts, ["low", "medium", "high"]);
        assert_eq!(argon.default.as_deref(), Some("medium"));
        assert_eq!(reasoning_in(&models, "openai/plain"), Reasoning::default());
        assert_eq!(
            reasoning_in(&models, "openai/unlisted"),
            Reasoning::default()
        );
    }
}
