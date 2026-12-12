//! Google Agent Platform inference. Only the broker's enrolled workload identity is used.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const ROUTE: &str = "google.vertex.chat";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub project_id: String,
    pub location: String,
}
impl Config {
    pub fn endpoint(&self, email: &str) -> Result<String> {
        let identifier = |s: &str| {
            !s.is_empty()
                && s.len() <= 63
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        ensure!(
            identifier(&self.project_id) && identifier(&self.location),
            "invalid Google target"
        );
        ensure!(
            email.ends_with(&format!("@{}.iam.gserviceaccount.com", self.project_id)),
            "Google identity/project mismatch"
        );
        let host = if self.location == "global" {
            "aiplatform.googleapis.com".into()
        } else {
            format!("{}-aiplatform.googleapis.com", self.location)
        };
        Ok(format!(
            "https://{host}/v1/projects/{}/locations/{}/publishers/google",
            self.project_id, self.location
        ))
    }
}

pub struct Source {
    client: reqwest::Client,
    email: String,
    root: String,
}
impl Source {
    #[cfg(test)]
    pub(crate) fn for_test(root: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            email: "models@project.iam.gserviceaccount.com".into(),
            root,
        }
    }
    pub fn new(email: String) -> Result<Self> {
        Ok(Self { client: super::config::client()?, email,
            root: "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default".into() })
    }
    async fn read(&self, path: &str) -> Result<Zeroizing<Vec<u8>>> {
        let mut response = self
            .client
            .get(format!("{}/{path}", self.root))
            .header("Metadata-Flavor", "Google")
            .send()
            .await?;
        ensure!(
            response.status().is_success()
                && response
                    .headers()
                    .get("metadata-flavor")
                    .is_some_and(|v| v == "Google"),
            "Google metadata unavailable"
        );
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= 16_384,
                "Google metadata too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    pub async fn resolve(&self, cancel: &CancellationToken) -> Result<Zeroizing<String>> {
        Ok(self.issue(cancel).await?.0)
    }
    pub async fn issue(&self, cancel: &CancellationToken) -> Result<(Zeroizing<String>, u64)> {
        let operation = async {
            let email = self.read("email").await?;
            ensure!(
                std::str::from_utf8(&email)?.trim() == self.email,
                "Google workload identity mismatch"
            );
            let bytes = self.read("token").await?;
            let value: Value = serde_json::from_slice(&bytes)?;
            ensure!(
                value["token_type"] == "Bearer"
                    && value["expires_in"]
                        .as_u64()
                        .is_some_and(|n| n > 0 && n <= 3600),
                "invalid Google access token"
            );
            let token = value["access_token"]
                .as_str()
                .context("missing Google access token")?;
            ensure!(
                !token.is_empty()
                    && token.len() <= 16_384
                    && token.bytes().all(|b| b.is_ascii_graphic()),
                "invalid Google access token"
            );
            Ok((
                Zeroizing::new(token.to_owned()),
                value["expires_in"].as_u64().unwrap(),
            ))
        };
        tokio::select! { biased; _=cancel.cancelled()=>anyhow::bail!("Google request cancelled"), result=tokio::time::timeout(Duration::from_secs(5),operation)=>result.context("Google metadata timed out")?, }
    }
}

/// Accept text, strictly validated inline raster images, and client-executed functions,
/// never provider-side retrieval or remote media.
pub fn inspect(model: &str, bytes: &[u8]) -> Result<super::policy::Request> {
    ensure!(!bytes.is_empty() && bytes.len() <= super::policy::MAX_INPUT_BYTES);
    validate_model(model)?;
    let input = super::policy::parse_strict_json(bytes)?;
    keys(
        &input,
        &[
            "contents",
            "systemInstruction",
            "tools",
            "toolConfig",
            "generationConfig",
            "safetySettings",
        ],
    )?;
    let contents = input["contents"].as_array().context("missing contents")?;
    ensure!(!contents.is_empty());
    for content in contents {
        keys(content, &["role", "parts"])?;
        let user_role = content
            .get("role")
            .is_none_or(|role| role.as_str() == Some("user"));
        for part in content["parts"].as_array().context("missing parts")? {
            if user_role && let Some(inline_data) = part.get("inlineData") {
                keys(part, &["inlineData"])?;
                keys(inline_data, &["mimeType", "data"])?;
                let mime_type = inline_data
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .context("invalid inline image media type")?;
                let data = inline_data
                    .get("data")
                    .and_then(Value::as_str)
                    .context("invalid inline image data")?;
                super::policy::validate_base64_image_payload(mime_type, data)?;
                continue;
            }
            keys(
                part,
                &[
                    "text",
                    "functionCall",
                    "functionResponse",
                    "thought",
                    "thoughtSignature",
                ],
            )?;
            ensure!(
                part.get("text").is_some()
                    || part.get("functionCall").is_some()
                    || part.get("functionResponse").is_some()
            );
        }
    }
    if let Some(system_instruction) = input.get("systemInstruction") {
        keys(system_instruction, &["role", "parts"])?;
        for part in system_instruction["parts"]
            .as_array()
            .context("missing parts")?
        {
            keys(
                part,
                &[
                    "text",
                    "functionCall",
                    "functionResponse",
                    "thought",
                    "thoughtSignature",
                ],
            )?;
            ensure!(
                part.get("text").is_some()
                    || part.get("functionCall").is_some()
                    || part.get("functionResponse").is_some()
            );
        }
    }
    if let Some(tools) = input.get("tools") {
        for tool in tools.as_array().context("invalid tools")? {
            keys(tool, &["functionDeclarations"])?;
            ensure!(tool["functionDeclarations"].is_array());
        }
    }
    let generation = &input["generationConfig"];
    keys(
        generation,
        &[
            "maxOutputTokens",
            "temperature",
            "topP",
            "topK",
            "candidateCount",
            "stopSequences",
            "thinkingConfig",
            "responseMimeType",
            "responseSchema",
            "responseJsonSchema",
            "seed",
            "presencePenalty",
            "frequencyPenalty",
        ],
    )?;
    ensure!(generation.get("candidateCount").is_none_or(|n| n == 1));
    let max_output = generation["maxOutputTokens"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= super::policy::MAX_OUTPUT_TOKENS)
        .context("finite output ceiling required")?;
    Ok(super::policy::Request {
        model: model.into(),
        max_output,
    })
}
pub fn validate_model(model: &str) -> Result<()> {
    ensure!(
        !model.is_empty()
            && model.len() <= 128
            && model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            && model != "."
            && model != ".."
    );
    Ok(())
}
fn keys(value: &Value, allowed: &[&str]) -> Result<()> {
    ensure!(
        value
            .as_object()
            .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str()))),
        "unsupported Google request field"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, path},
    };

    #[test]
    fn accepts_only_bounded_text_and_local_functions() {
        let valid = json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"maxOutputTokens":12}});
        assert!(inspect("gemini-4-argon", &serde_json::to_vec(&valid).unwrap()).is_ok());
        let inline_png = json!({
            "contents": [{"role": "user", "parts": [{"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}}]}],
            "generationConfig": {"maxOutputTokens": 12}
        });
        assert!(inspect("gemini-4-argon", &serde_json::to_vec(&inline_png).unwrap()).is_ok());
        for patch in [
            json!({"cachedContent":"other-tenant"}),
            json!({"tools":[{"googleSearch":{}}]}),
            json!({"generationConfig":{"maxOutputTokens":0}}),
            json!({"generationConfig":{"maxOutputTokens":12,"candidateCount":2}}),
            json!({"contents":[{"parts":[{"fileData":{"fileUri":"gs://private"}}]}]}),
            json!({"contents":[{"role":"model","parts":[{"inlineData":{"mimeType":"image/png","data":"iVBORw0KGgo="}}]}]}),
            json!({"systemInstruction":{"parts":[{"inlineData":{"mimeType":"image/png","data":"iVBORw0KGgo="}}]}}),
            json!({"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"image/svg+xml","data":"PHN2Zy8+"}}]}]}),
            json!({"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"image/png","data":"PHN2Zy8+"}}]}]}),
        ] {
            let mut request = valid.clone();
            request
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            assert!(inspect("gemini-4-argon", &serde_json::to_vec(&request).unwrap()).is_err());
        }
        assert!(inspect("../model", &serde_json::to_vec(&valid).unwrap()).is_err());
        let cfg = Config {
            project_id: "tenant-project".into(),
            location: "global".into(),
        };
        assert!(
            cfg.endpoint("models@other-project.iam.gserviceaccount.com")
                .is_err()
        );
    }

    #[tokio::test]
    async fn metadata_token_requires_the_enrolled_identity() {
        let server = MockServer::start().await;
        let mut source = Source::new("models@project.iam.gserviceaccount.com".into()).unwrap();
        source.root = server.uri();
        Mock::given(path("/email"))
            .and(header("metadata-flavor", "Google"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("metadata-flavor", "Google")
                    .set_body_string("models@project.iam.gserviceaccount.com"),
            )
            .mount(&server)
            .await;
        Mock::given(path("/token"))
            .respond_with(ResponseTemplate::new(200).insert_header("metadata-flavor", "Google").set_body_json(json!({"access_token":"synthetic-token","token_type":"Bearer","expires_in":300})))
            .mount(&server).await;
        assert_eq!(
            source
                .resolve(&CancellationToken::new())
                .await
                .unwrap()
                .as_str(),
            "synthetic-token"
        );
        source.email = "wrong@project.iam.gserviceaccount.com".into();
        assert!(source.resolve(&CancellationToken::new()).await.is_err());
    }
}
