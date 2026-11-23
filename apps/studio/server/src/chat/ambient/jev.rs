//! Jev (TypeSafe), the default decision model, called directly with a TypeSafe key
//! (`STUDIO_TYPESAFE_API_KEY`). Decision-model API only: no chat or completion endpoint, no fallback.
//! Any error or timeout is returned, and the caller stays silent (fail closed, §12.4).
// ponytail: one adapter, so no provider trait yet; add one with the second provider (§12.2).
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Duration};

pub const PROVIDER: &str = "typesafe";
/// Pinned: `jev-latest` moves, and thresholds belong to a version.
pub const MODEL: &str = "jev-1.14.0";
const ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
const TIMEOUT: Duration = Duration::from_secs(3);

pub async fn decide(state: &str, questions: &Value) -> Result<Value, String> {
    let key = std::env::var("STUDIO_TYPESAFE_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .ok_or("not_configured: STUDIO_TYPESAFE_API_KEY is not set")?;
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .expect("static client")
    });
    let response = client
        .post(ENDPOINT)
        .bearer_auth(key.trim())
        .json(&json!({"model": MODEL, "state": state, "questions": questions}))
        .send()
        .await
        .map_err(|e| format!("transport: {}", e.without_url()))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("body: {}", e.without_url()))?;
    if !status.is_success() {
        let message = body["error"]["message"]
            .as_str()
            .or(body["message"].as_str())
            .unwrap_or("no message");
        return Err(format!("status {status}: {message}"));
    }
    if !body["answers"].is_object() {
        return Err("schema: no answers".into());
    }
    Ok(body)
}
