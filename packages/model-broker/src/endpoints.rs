//! Customer endpoints use a checked, pinned address for each outbound connection.
use anyhow::ensure;
use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf, time::Duration};
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub base_url: String,
    pub api_key_file: PathBuf,
    pub transport: Transport,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Transport {
    Chat,
    Responses,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelsRequest {
    base_url: String,
    api_key: Option<crate::contract::ProviderCredential>,
    credential_grant: Option<crate::contract::ProviderCredential>,
}

/// Only the enrolled Studio can list models with a host-owned credential.
pub(crate) async fn models(
    axum::extract::State(broker): axum::extract::State<crate::Broker>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<ModelsRequest>,
) -> Result<axum::Json<serde_json::Value>, axum::http::StatusCode> {
    use axum::http::StatusCode;
    let tenant = crate::sessions::tenant(&broker, &headers)?;
    let _permit = crate::proxy::throttle(&tenant).await?;
    let key = match (request.api_key, request.credential_grant) {
        (Some(key), None) => key,
        (None, Some(grant)) => broker
            .credential_export
            .as_ref()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
            .redeem(&grant.0)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    if key.0.is_empty() || key.0.len() > 8192 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let result = async {
        let base = base(&request.base_url, tenant.binding.allow_loopback_endpoints)?;
        let client = client(base.as_str(), tenant.binding.allow_loopback_endpoints).await?;
        let mut response = client
            .get(format!("{}/models", base.as_str().trim_end_matches('/')))
            .bearer_auth(&key.0)
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= 1024 * 1024,
                "model list too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let items = value["data"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing models"))?;
        let models: Vec<_> = items
            .iter()
            .take(500)
            .filter_map(|item| item["id"].as_str())
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 256
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-._/:".contains(&c))
            })
            .map(|id| serde_json::json!({"id":id,"name":id}))
            .collect();
        Ok::<_, anyhow::Error>(serde_json::json!({"models":models}))
    };
    tokio::time::timeout(Duration::from_secs(8), result)
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map(axum::Json)
        .map_err(|_| StatusCode::BAD_GATEWAY)
}
impl Transport {
    pub(crate) fn route(self) -> &'static str {
        match self {
            Self::Chat => "openai.chat",
            Self::Responses => "openai.responses",
        }
    }
}

/// A normalized base with no credentials, query or fragment. Loopback is an explicit
/// installation setting, never a tenant or request setting; all other hosts use HTTPS.
pub(crate) fn base(value: &str, allow_loopback: bool) -> anyhow::Result<Url> {
    ensure!(value.len() <= 2048, "invalid model endpoint");
    let url = Url::parse(value).map_err(|_| anyhow::anyhow!("invalid model endpoint"))?;
    let host = url
        .host()
        .ok_or_else(|| anyhow::anyhow!("missing endpoint host"))?;
    let loopback = match host {
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
        url::Host::Domain(_) => false,
    };
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https" || (allow_loopback && loopback && url.scheme() == "http")),
        "invalid model endpoint"
    );
    if let Some(ip) = match host {
        url::Host::Ipv4(ip) => Some(ip.into()),
        url::Host::Ipv6(ip) => Some(ip.into()),
        _ => None,
    } {
        ensure!(
            allowed(ip, allow_loopback),
            "model endpoint address is not public"
        );
    }
    Ok(url)
}

pub(crate) fn target(base_url: &str, route: &str, allow_loopback: bool) -> anyhow::Result<String> {
    let base = base(base_url, allow_loopback)?;
    let suffix = match route {
        "openai.chat" => "chat/completions",
        "openai.responses" => "responses",
        _ => anyhow::bail!("unsupported endpoint transport"),
    };
    Ok(format!("{}/{suffix}", base.as_str().trim_end_matches('/')))
}

fn allowed(address: std::net::IpAddr, allow_loopback: bool) -> bool {
    system_provider_library::is_public_address(address) || (allow_loopback && address.is_loopback())
}

/// Resolve once, refuse a mixed public/private answer, and pin every admitted address
/// into this request's client. No second DNS lookup, redirect or proxy may change it.
pub(crate) async fn client(
    endpoint: &str,
    allow_loopback: bool,
) -> anyhow::Result<reqwest::Client> {
    let url = base(endpoint, allow_loopback)?;
    let host = url
        .host_str()
        .expect("validated endpoint host")
        .trim_matches(['[', ']']);
    let addresses: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((host, url.port_or_known_default().expect("HTTP port"))),
    )
    .await
    .map_err(|_| anyhow::anyhow!("endpoint lookup timed out"))??
    .collect();
    ensure!(
        !addresses.is_empty() && addresses.iter().all(|a| allowed(a.ip(), allow_loopback)),
        "model endpoint address is not public"
    );
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .connect_timeout(Duration::from_secs(3))
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_refuses_private_metadata_and_credential_urls() {
        for value in [
            "http://models.example/v1",
            "https://169.254.169.254/v1",
            "https://10.0.0.1/v1",
            "https://[::1]/v1",
            "https://[::ffff:127.0.0.1]/v1",
            "https://[64:ff9b::a00:1]/v1",
            "https://user:key@models.example/v1",
            "https://models.example/v1?key=secret",
            "https://models.example/v1#fragment",
        ] {
            assert!(base(value, false).is_err(), "{value}");
        }
        assert!(base("http://127.0.0.1:11434/v1", true).is_ok());
        assert!(base("http://10.0.0.1/v1", true).is_err());
        assert_eq!(
            target("https://models.example/v1/", "openai.chat", false).unwrap(),
            "https://models.example/v1/chat/completions"
        );
    }

    #[tokio::test]
    async fn dns_cannot_turn_a_hostname_into_a_private_destination() {
        assert!(client("https://localhost/v1", false).await.is_err());
        assert!(client("http://127.0.0.1:11434/v1", false).await.is_err());
    }
}
