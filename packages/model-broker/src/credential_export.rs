//! Operator-pinned private export service; no destination comes from Studio or a guest.
use crate::contract::ProviderCredential;
use anyhow::ensure;
use serde::Deserialize;

#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    url: String,
}
impl Client {
    pub(crate) fn from_env() -> anyhow::Result<Option<Self>> {
        let Ok(url) = std::env::var("MODEL_BROKER_CREDENTIAL_EXPORT_URL") else {
            return Ok(None);
        };
        let ca = std::env::var("MODEL_BROKER_CREDENTIAL_EXPORT_CA_FILE")
            .ok()
            .map(std::fs::read)
            .transpose()?;
        Self::new(url, ca.as_deref()).map(Some)
    }
    pub(crate) fn new(url: String, ca: Option<&[u8]>) -> anyhow::Result<Self> {
        let parsed = url::Url::parse(&url)?;
        let loopback = parsed
            .host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        ensure!(
            parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
                && parsed.path() == "/"
                && (parsed.scheme() == "https" || (parsed.scheme() == "http" && loopback)),
            "invalid credential authority"
        );
        let mut http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5));
        if let Some(ca) = ca {
            for cert in reqwest::Certificate::from_pem_bundle(ca)? {
                http = http.add_root_certificate(cert);
            }
        }
        Ok(Self {
            http: http.build()?,
            url: url.trim_end_matches('/').into(),
        })
    }
    pub(crate) async fn redeem(&self, grant: &str) -> anyhow::Result<ProviderCredential> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Export {
            api_key: ProviderCredential,
        }
        let response = self
            .http
            .post(format!("{}/v1/model-credentials/redeem", self.url))
            .json(&serde_json::json!({"grant":grant}))
            .send()
            .await?
            .error_for_status()?;
        let exported: Export = response.json().await?;
        ensure!(
            !exported.api_key.0.is_empty() && exported.api_key.0.len() <= 8192,
            "invalid exported credential"
        );
        Ok(exported.api_key)
    }
}
