//! Native Bedrock Invoke streaming, signed by the broker's AWS role.
//! The sandbox never receives AWS credentials or chooses an upstream endpoint.
mod events;
use anyhow::{Context, ensure};
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
#[cfg(test)]
pub(crate) use events::fixture as fixture_stream;
#[cfg(test)]
pub(crate) use events::fixture_exception;
use serde::Deserialize;
use std::time::{Duration, SystemTime};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub region: String,
}
impl Config {
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(valid_region(&self.region), "invalid Bedrock region");
        Ok(())
    }
    pub fn endpoint(&self) -> anyhow::Result<String> {
        self.validate()?;
        Ok(format!(
            "https://bedrock-runtime.{}.amazonaws.com",
            self.region
        ))
    }
}
fn valid_region(region: &str) -> bool {
    let parts: Vec<_> = region.split('-').collect();
    parts.len() >= 3
        && parts.len() <= 4
        && region.len() <= 32
        && parts[..parts.len() - 1]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase()))
        && parts[parts.len() - 1].bytes().all(|b| b.is_ascii_digit())
        && !parts[parts.len() - 1].is_empty()
}

pub(crate) struct Source {
    config: Config,
    provider: OnceCell<SharedCredentialsProvider>,
}
impl Source {
    pub fn new(config: Config) -> anyhow::Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            provider: OnceCell::new(),
        })
    }
    #[cfg(test)]
    pub fn fixture() -> Self {
        Self {
            config: Config {
                region: "us-west-2".into(),
            },
            provider: OnceCell::new_with(Some(SharedCredentialsProvider::new(
                aws_credential_types::Credentials::new(
                    "test-access",
                    "test-secret",
                    Some("test-session".into()),
                    None,
                    "fixture",
                ),
            ))),
        }
    }
    pub async fn request(
        &self,
        request: reqwest::RequestBuilder,
        cancel: &CancellationToken,
    ) -> anyhow::Result<reqwest::Request> {
        let operation = async {
            let provider = self
                .provider
                .get_or_try_init(|| async {
                    let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
                        .region(aws_config::Region::new(self.config.region.clone()))
                        .load()
                        .await;
                    config
                        .credentials_provider()
                        .context("AWS workload credentials unavailable")
                })
                .await?;
            let credentials = provider
                .provide_credentials()
                .await
                .context("AWS workload credentials unavailable")?;
            sign_request(
                native_request(request.build()?)?,
                &self.config.region,
                credentials,
                SystemTime::now(),
            )
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("Bedrock credential lookup cancelled"),
            result = tokio::time::timeout(Duration::from_secs(10), operation) => result.context("Bedrock credential lookup timed out")?,
        }
    }
}
/// Preserve the client's Messages contract while using Bedrock's native request shape.
fn native_request(mut request: reqwest::Request) -> anyhow::Result<reqwest::Request> {
    let body = request
        .body()
        .and_then(reqwest::Body::as_bytes)
        .context("Bedrock request body must be buffered")?;
    let mut value: serde_json::Value = serde_json::from_slice(body)?;
    let object = value
        .as_object_mut()
        .context("Bedrock request must be an object")?;
    let model = object
        .remove("model")
        .and_then(|v| v.as_str().map(str::to_owned))
        .context("Bedrock model is required")?;
    ensure!(
        !model.is_empty()
            && model.len() <= 256
            && model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b)),
        "invalid Bedrock model identifier"
    );
    ensure!(
        object.remove("stream") == Some(serde_json::Value::Bool(true)),
        "Bedrock requires streaming"
    );
    object.insert("anthropic_version".into(), "bedrock-2023-05-31".into());
    request
        .url_mut()
        .path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid Bedrock endpoint"))?
        .clear()
        .push("model")
        .push(&model)
        .push("invoke-with-response-stream");
    request.headers_mut().remove("anthropic-version");
    request.headers_mut().remove("content-length");
    request.headers_mut().insert(
        "accept",
        reqwest::header::HeaderValue::from_static(events::CONTENT_TYPE),
    );
    request.headers_mut().insert(
        "x-amzn-bedrock-accept",
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    *request.body_mut() = Some(serde_json::to_vec(&value)?.into());
    Ok(request)
}

/// Convert only successful native streams. HTTP errors retain their status and retry metadata.
pub(crate) fn response(response: reqwest::Response) -> reqwest::Response {
    if !response.status().is_success()
        || response
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_none_or(|v| v.split(';').next() != Some(events::CONTENT_TYPE))
    {
        return response;
    }
    let mut headers = response.headers().clone();
    headers.remove("content-length");
    headers.insert(
        "content-type",
        reqwest::header::HeaderValue::from_static("text/event-stream"),
    );
    let mut converted = axum::http::Response::new(reqwest::Body::wrap_stream(events::decode(
        response.bytes_stream(),
    )));
    *converted.headers_mut() = headers;
    converted.into()
}
fn sign_request(
    mut request: reqwest::Request,
    region: &str,
    credentials: aws_credential_types::Credentials,
    now: SystemTime,
) -> anyhow::Result<reqwest::Request> {
    let identity = credentials.into();
    let params = aws_sigv4::sign::v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name("bedrock")
        .time(now)
        .settings(SigningSettings::default())
        .build()?
        .into();
    let body = request
        .body()
        .and_then(reqwest::Body::as_bytes)
        .context("Bedrock request body must be buffered")?;
    let headers = request
        .headers()
        .iter()
        .map(|(name, value)| Ok((name.as_str(), value.to_str()?)))
        .collect::<Result<Vec<_>, reqwest::header::ToStrError>>()?;
    let signable = SignableRequest::new(
        request.method().as_str(),
        request.url().as_str(),
        headers.into_iter(),
        SignableBody::Bytes(body),
    )?;
    let (instructions, _) = sign(signable, &params)?.into_parts();
    for (name, value) in instructions.headers() {
        let sensitive = matches!(name, "authorization" | "x-amz-security-token");
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())?;
        let mut value = reqwest::header::HeaderValue::from_str(value)?;
        value.set_sensitive(sensitive);
        request.headers_mut().insert(name, value);
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_is_fixed_by_a_valid_region() {
        assert_eq!(
            Config {
                region: "us-west-2".into()
            }
            .endpoint()
            .unwrap(),
            "https://bedrock-runtime.us-west-2.amazonaws.com"
        );
        for invalid in [
            "us-west-2.evil.test",
            "https://example.com",
            "",
            "us-west-",
            "us-west-2/path",
        ] {
            assert!(
                Config {
                    region: invalid.into()
                }
                .endpoint()
                .is_err()
            );
        }
    }
    #[test]
    fn signing_includes_temporary_token_and_exact_payload() {
        let request = reqwest::Client::new()
            .post("https://bedrock-runtime.us-west-2.amazonaws.com/model/us.anthropic.claude-sonnet-4-6/invoke-with-response-stream")
            .header("content-type", "application/json")
            .body(r#"{"anthropic_version":"bedrock-2023-05-31","max_tokens":64,"messages":[{"role":"user","content":"hello"}]}"#)
            .build()
            .unwrap();
        let credentials = aws_credential_types::Credentials::new(
            "test-access",
            "test-secret",
            Some("test-session".into()),
            None,
            "fixture",
        );
        let signed = sign_request(
            request,
            "us-west-2",
            credentials,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        )
        .unwrap();
        let authorization = signed.headers()["authorization"].to_str().unwrap();
        assert!(authorization.contains("/us-west-2/bedrock/aws4_request"));
        assert!(authorization.contains("x-amz-security-token"));
        assert_eq!(signed.headers()["x-amz-security-token"], "test-session");
        assert!(signed.headers()["authorization"].is_sensitive());
    }
    #[test]
    fn native_request_moves_only_model_and_stream_and_pins_the_api_version() {
        let input = serde_json::json!({"model":"us.anthropic.claude-sonnet-4-6", "stream":true,
            "max_tokens":64,"messages":[{"role":"user","content":"hello"}],
            "tools":[{"name":"lookup","input_schema":{"type":"object"}}]});
        let request = reqwest::Client::new()
            .post("https://bedrock-runtime.us-west-2.amazonaws.com")
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .json(&input)
            .build()
            .unwrap();
        let request = native_request(request).unwrap();
        assert_eq!(
            request.url().path(),
            "/model/us.anthropic.claude-sonnet-4-6/invoke-with-response-stream"
        );
        assert_eq!(request.headers()["accept"], events::CONTENT_TYPE);
        assert_eq!(
            request.headers()["x-amzn-bedrock-accept"],
            "application/json"
        );
        assert!(!request.headers().contains_key("anthropic-version"));
        let body: serde_json::Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["anthropic_version"], "bedrock-2023-05-31");
        assert!(body.get("model").is_none());
        assert!(body.get("stream").is_none());
        assert_eq!(body["tools"], input["tools"]);
        assert_eq!(body["messages"], input["messages"]);
        assert_eq!(body["max_tokens"], 64);
    }
}

/// A single opted-in call through the exact production signer and streaming endpoint.
#[cfg(test)]
#[tokio::test]
#[ignore = "requires BEDROCK_LIVE_TEST=1 and an approved AWS account; makes one billed model call"]
async fn live_bedrock_signed_stream() -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::var("BEDROCK_LIVE_TEST").as_deref() == Ok("1"),
        "explicit live opt-in required"
    );
    let config = Config {
        region: std::env::var("AWS_REGION").unwrap_or_else(|_| "us-west-2".into()),
    };
    let endpoint = config.endpoint()?;
    let source = Source::new(config)?;
    let client = crate::config::client()?;
    let request=client.post(endpoint).timeout(Duration::from_secs(60)).header("content-type","application/json")
        .header("accept","text/event-stream").header("anthropic-version","2023-06-01")
        .json(&serde_json::json!({"model":std::env::var("BEDROCK_LIVE_MODEL_ID").unwrap_or_else(|_|"us.anthropic.claude-sonnet-5-5".into()),"max_tokens":64,"stream":true,"messages":[{"role":"user","content":"Reply with AWS."}]}));
    let request = source.request(request, &CancellationToken::new()).await?;
    eprintln!(
        "Bedrock live request: {} {}",
        request.method(),
        request.url()
    );
    let mut response = response(client.execute(request).await?);
    if !response.status().is_success() {
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(body.len() + chunk.len() <= 16384, "oversized Bedrock error");
            body.extend_from_slice(&chunk);
        }
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let detail: String = body["message"]
            .as_str()
            .unwrap_or("unknown")
            .chars()
            .take(1024)
            .collect();
        anyhow::bail!("Bedrock HTTP {status}: {detail}");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            body.len() + chunk.len() <= 65536,
            "Bedrock response exceeded probe limit"
        );
        body.extend_from_slice(&chunk);
    }
    let text = std::str::from_utf8(&body)?;
    anyhow::ensure!(
        text.contains("message_stop"),
        "Bedrock stream did not finish"
    );
    anyhow::ensure!(
        text.contains("input_tokens") && text.contains("output_tokens"),
        "Bedrock stream lacks usage"
    );
    let mut usage = crate::stream::Usage::default();
    usage.push(&body, crate::contract::Route::Anthropic)?;
    let (input, output) = usage
        .receipt()
        .context("Bedrock stream has no billable receipt")?;
    ensure!(
        input > 0 && output > 0 && !usage.failed,
        "Bedrock stream did not complete successfully"
    );
    Ok(())
}
