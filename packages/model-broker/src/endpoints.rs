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
    api_key: crate::contract::ProviderCredential,
}

/// Only the enrolled Studio can list models with a host-owned credential.
pub(crate) async fn models(
    axum::extract::State(broker): axum::extract::State<crate::Broker>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<ModelsRequest>,
) -> Result<axum::Json<serde_json::Value>, axum::http::StatusCode> {
    use axum::http::StatusCode;
    let tenant = crate::sessions::tenant(&broker, &headers)?;
    let _permit = crate::proxy::throttle(&tenant)?;
    if request.api_key.0.is_empty() || request.api_key.0.len() > 8192 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let result = async {
        let base = base(&request.base_url, tenant.binding.allow_loopback_endpoints)?;
        let client = client(base.as_str(), tenant.binding.allow_loopback_endpoints).await?;
        let mut response = client
            .get(format!("{}/models", base.as_str().trim_end_matches('/')))
            .bearer_auth(&request.api_key.0)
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
        let models: Vec<_> = items.iter().take(500).filter_map(listed).collect();
        Ok::<_, anyhow::Error>(serde_json::json!({"models":models}))
    };
    let failed = "an endpoint's models could not be read";
    tokio::time::timeout(Duration::from_secs(8), result)
        .await
        .map_err(|_| {
            tracing::warn!(reason = "timeout", "{failed}");
            StatusCode::GATEWAY_TIMEOUT
        })?
        .map(axum::Json)
        .map_err(|error| {
            let (reason, status) = unread(&error);
            tracing::warn!(reason, status, "{failed}");
            StatusCode::BAD_GATEWAY
        })
}
/// Why an endpoint's models could not be read, for the log: a word and the endpoint's status.
/// The error's own text can hold the address, so it is never logged.
fn unread(error: &anyhow::Error) -> (&'static str, Option<u16>) {
    let Some(error) = error.downcast_ref::<reqwest::Error>() else {
        return ("not_a_model_list_or_not_allowed", None);
    };
    match error.status() {
        Some(status) => ("status", Some(status.as_u16())),
        None if error.is_timeout() => ("timeout", None),
        None => ("no_connection", None),
    }
}
/// A listed model: its id, and the context one request may fill when the server says it.
fn listed(item: &serde_json::Value) -> Option<serde_json::Value> {
    let id = item["id"].as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._/:".contains(&c))
    })?;
    let mut model = serde_json::json!({"id":id,"name":id});
    if let Some(tokens) = context_window(item) {
        model["contextWindowTokens"] = tokens.into();
    }
    Some(model)
}
/// The tokens one request may fill, prompt and answer together. Only two fields say that:
/// llama.cpp's `meta.n_ctx` is the context of one slot (its server divides the whole context
/// among the slots and caps it at the size the model was trained with), and vLLM's
/// `max_model_len` is per request. Studio reads a local server by the same rule
/// (`provider_models/endpoints.rs`).
fn context_window(item: &serde_json::Value) -> Option<u64> {
    item["meta"]["n_ctx"]
        .as_u64()
        .or_else(|| item["max_model_len"].as_u64())
        .filter(|tokens| (4_096..=2_000_000).contains(tokens))
}
impl Transport {
    pub(crate) fn route(self) -> crate::contract::Route {
        match self {
            Self::Chat => crate::contract::Route::OpenAiChat,
            Self::Responses => crate::contract::Route::OpenAiResponses,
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
