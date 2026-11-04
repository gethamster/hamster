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
                Some(model)
            })
            .collect(),
    )
}
/// The OpenRouter id under which each agent provider's model advertises its limits.
fn advertised_id(provider: &str, model: &str) -> Option<String> {
    match provider {
        "openrouter" | "tuara" => Some(model.to_owned()),
        "vertex" => Some(format!("google/{model}")),
        "anthropic" => Some(format!("anthropic/{model}")),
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
            {"id":"openai/unadvertised"}
        ]}))
        .unwrap();
        let window = |provider, model| window_in(&models, &advertised_id(provider, model)?);
        assert_eq!(window("vertex", "gemini-4-argon"), Some(1_048_576));
        assert_eq!(window("tuara", "google/gemini-4-argon"), Some(1_048_576));
        assert_eq!(window("anthropic", "claude-sonnet-5"), Some(1_000_000));
        assert_eq!(window("openai", "unadvertised"), None);
        assert_eq!(advertised_id("chatgpt", "gpt-6.1-sol"), None);
    }
}
