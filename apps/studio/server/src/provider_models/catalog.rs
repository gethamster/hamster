use super::*;
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
type CachedModels = Option<(Instant, Vec<Value>)>;
static CACHE: OnceLock<Mutex<CachedModels>> = OnceLock::new();
pub(super) async fn openrouter() -> AppResult<Vec<Value>> {
    let mut cache = CACHE.get_or_init(|| Mutex::new(None)).lock().await;
    if let Some((at, models)) = &*cache
        && at.elapsed() < Duration::from_secs(300)
    {
        return Ok(models.clone());
    }
    let unavailable = || {
        AppError::Unavailable(
            "Could not load OpenRouter models. Enter a model ID or try again.".into(),
        )
    };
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
    let models: Vec<_> = value["data"]
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .take(5000)
        .filter_map(|item| {
            let id = item["id"].as_str().filter(|id| valid_model(id))?;
            let name = item["name"]
                .as_str()
                .filter(|name| name.len() <= 256)
                .unwrap_or(id);
            let context = item["context_length"]
                .as_u64()
                .unwrap_or(32000)
                .clamp(4096, 2_000_000);
            Some(json!({"id":id,"name":name,"contextWindowTokens":context}))
        })
        .collect();
    *cache = Some((Instant::now(), models.clone()));
    Ok(models)
}
