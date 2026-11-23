//! Jev (TypeSafe), the default decision model. With `STUDIO_TYPESAFE_API_KEY` set (`cargo dev`,
//! a self-hosted operator's own key) Studio calls TypeSafe directly. Without it, hosted Studio
//! (`STUDIO_VERTEX_TRANSPORT=broker`) calls through the shared model broker, which holds the one
//! platform key (`/sessions/typesafe`). Decision-model API only: no chat or completion endpoint,
//! no fallback. Any error or timeout is returned with its status and code, and the caller stays
//! silent (fail closed, §12.4).
// ponytail: one adapter, so no provider trait yet; add one with the second provider (§12.2).
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Duration};

pub const PROVIDER: &str = "typesafe";
/// Pinned: `jev-latest` moves, and thresholds belong to a version.
pub const MODEL: &str = "jev-1.14.0";
const ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
const TIMEOUT: Duration = Duration::from_secs(3);

pub async fn decide(state: &str, questions: &Value) -> Result<Value, String> {
    let body = json!({"model": MODEL, "state": state, "questions": questions});
    let key = std::env::var("STUDIO_TYPESAFE_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty());
    let request = match key {
        Some(key) => {
            static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
            CLIENT
                .get_or_init(|| {
                    reqwest::Client::builder()
                        .timeout(TIMEOUT)
                        .build()
                        .expect("static client")
                })
                .post(ENDPOINT)
                .bearer_auth(key.trim())
        }
        None if studio_core::env::var("STUDIO_VERTEX_TRANSPORT").as_deref() == Ok("broker") => {
            crate::model_access::sessions::broker("/sessions/typesafe")
                .map_err(|_| "not_configured: no broker authority")?
                .timeout(TIMEOUT)
        }
        None => return Err("not_configured: STUDIO_TYPESAFE_API_KEY is not set".into()),
    };
    let response = request
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("transport: {}", e.without_url()))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("status {status}: body: {}", e.without_url()))?;
    if !status.is_success() {
        // TypeSafe answers `{error:{message}}`; the broker answers `{error:"<code>"}`.
        let message = body["error"]["message"]
            .as_str()
            .or(body["error"].as_str())
            .or(body["message"].as_str())
            .unwrap_or("no message");
        return Err(format!("status {status}: {message}"));
    }
    if !body["answers"].is_object() {
        return Err("schema: no answers".into());
    }
    Ok(body)
}
