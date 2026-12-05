//! Exchange the service's current AWS role credentials for private ECR read access.
use anyhow::{Context, Result, ensure};
use aws_credential_types::{Credentials, provider::ProvideCredentials};
use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::time::{Duration, SystemTime};

const TARGET: &str = "AmazonEC2ContainerRegistry_V20150921.GetAuthorizationToken";
const MAX_RESPONSE: usize = 1024 * 1024;

struct Identity<'a> {
    host: &'a str,
    account: &'a str,
    region: &'a str,
    domain: &'a str,
}
impl<'a> Identity<'a> {
    fn parse(host: &'a str) -> Result<Self> {
        let (account, rest) = host
            .split_once(".dkr.ecr.")
            .context("ECR image must use a private regional registry")?;
        let (region, domain) = rest
            .split_once('.')
            .context("ECR image must use a private regional registry")?;
        let parts: Vec<_> = region.split('-').collect();
        ensure!(
            account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit()),
            "invalid ECR account"
        );
        ensure!(
            (3..=4).contains(&parts.len())
                && region.len() <= 32
                && parts[..parts.len() - 1]
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
                && !parts[parts.len() - 1].is_empty()
                && parts[parts.len() - 1].bytes().all(|b| b.is_ascii_digit()),
            "invalid ECR region"
        );
        ensure!(
            matches!(domain, "amazonaws.com" | "amazonaws.com.cn")
                && (region.starts_with("cn-") == (domain == "amazonaws.com.cn")),
            "invalid ECR registry domain"
        );
        Ok(Self {
            host,
            account,
            region,
            domain,
        })
    }
    fn endpoint(&self) -> String {
        format!("https://api.ecr.{}.{}/", self.region, self.domain)
    }
}

/// A new export gets a fresh ECR token; no registry password is persisted in config
/// or given to a sandbox. ECR obtains its authority from the service's AWS role.
pub(super) async fn authorization(http: &reqwest::Client, host: &str) -> Result<String> {
    let identity = Identity::parse(host)?;
    tokio::time::timeout(Duration::from_secs(30), async {
        let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(identity.region.to_owned()))
            .load()
            .await;
        let credentials = config
            .credentials_provider()
            .context("AWS image-read credentials unavailable")?
            .provide_credentials()
            .await
            .map_err(|_| anyhow::anyhow!("AWS image-read credentials unavailable"))?;
        exchange(http, &identity, credentials, &identity.endpoint()).await
    })
    .await
    .context("ECR image authorization timed out")?
}

fn signed_request(
    http: &reqwest::Client,
    identity: &Identity<'_>,
    credentials: Credentials,
    endpoint: &str,
    now: SystemTime,
) -> Result<reqwest::Request> {
    let body = serde_json::to_vec(&serde_json::json!({"registryIds": [identity.account]}))?;
    let mut request = http
        .post(endpoint)
        .header("content-type", "application/x-amz-json-1.1")
        .header("x-amz-target", TARGET)
        .body(body)
        .build()?;
    let credential_identity = credentials.into();
    let params = aws_sigv4::sign::v4::SigningParams::builder()
        .identity(&credential_identity)
        .region(identity.region)
        .name("ecr")
        .time(now)
        .settings(SigningSettings::default())
        .build()?
        .into();
    let headers = request
        .headers()
        .iter()
        .map(|(key, value)| Ok((key.as_str(), value.to_str()?)))
        .collect::<Result<Vec<_>, reqwest::header::ToStrError>>()?;
    let body = request
        .body()
        .and_then(reqwest::Body::as_bytes)
        .context("ECR request body unavailable")?;
    let signable = SignableRequest::new(
        request.method().as_str(),
        request.url().as_str(),
        headers.into_iter(),
        SignableBody::Bytes(body),
    )?;
    let (instructions, _) = sign(signable, &params)?.into_parts();
    for (name, value) in instructions.headers() {
        let mut value = reqwest::header::HeaderValue::from_str(value)?;
        value.set_sensitive(matches!(name, "authorization" | "x-amz-security-token"));
        request.headers_mut().insert(
            reqwest::header::HeaderName::from_bytes(name.as_bytes())?,
            value,
        );
    }
    Ok(request)
}

async fn exchange(
    http: &reqwest::Client,
    identity: &Identity<'_>,
    credentials: Credentials,
    endpoint: &str,
) -> Result<String> {
    let request = signed_request(http, identity, credentials, endpoint, SystemTime::now())?;
    let mut response = http
        .execute(request)
        .await
        .map_err(|_| anyhow::anyhow!("ECR authorization unavailable"))?;
    ensure!(
        response.status().is_success(),
        "ECR authorization rejected ({})",
        response.status().as_u16()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|n| n <= MAX_RESPONSE as u64),
        "ECR authorization response too large"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("ECR authorization response unavailable"))?
    {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= MAX_RESPONSE,
            "ECR authorization response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    token(identity, &bytes, SystemTime::now())
}

fn token(identity: &Identity<'_>, bytes: &[u8], now: SystemTime) -> Result<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Response {
        authorization_data: Vec<Authorization>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Authorization {
        authorization_token: String,
        expires_at: f64,
        proxy_endpoint: String,
    }
    let response: Response = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("invalid ECR authorization response"))?;
    let origin = format!("https://{}", identity.host);
    let mut tokens = response
        .authorization_data
        .into_iter()
        .filter(|entry| entry.proxy_endpoint.trim_end_matches('/') == origin);
    let selected = tokens
        .next()
        .context("ECR returned no authorization for the pinned registry")?;
    ensure!(
        tokens.next().is_none(),
        "ECR returned ambiguous registry authorization"
    );
    let epoch = now.duration_since(SystemTime::UNIX_EPOCH)?.as_secs_f64();
    ensure!(
        selected.expires_at.is_finite() && selected.expires_at > epoch + 300.0,
        "ECR authorization expires too soon"
    );
    let decoded = STANDARD
        .decode(&selected.authorization_token)
        .map_err(|_| anyhow::anyhow!("invalid ECR authorization token"))?;
    ensure!(
        decoded.starts_with(b"AWS:") && decoded.len() > 4,
        "invalid ECR authorization token"
    );
    Ok(format!("Basic {}", selected.authorization_token))
}

#[cfg(test)]
mod tests;
