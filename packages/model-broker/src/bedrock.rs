//! Bedrock's native Anthropic Messages endpoint, signed by the broker's AWS role.
//! The sandbox never receives AWS credentials or chooses an upstream endpoint.
use anyhow::{Context, ensure};
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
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
            "https://bedrock-runtime.{}.amazonaws.com/anthropic/v1/messages",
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
                request.build()?,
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
            "https://bedrock-runtime.us-west-2.amazonaws.com/anthropic/v1/messages"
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
            .post("https://bedrock-runtime.us-west-2.amazonaws.com/anthropic/v1/messages")
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .body(r#"{"model":"us.anthropic.claude-sonnet-5-5","stream":true}"#)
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
    let mut response = client.execute(request).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "Bedrock HTTP {}",
        response.status()
    );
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
    Ok(())
}
