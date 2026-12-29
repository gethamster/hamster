//! Tenant-authenticated model key export. Transport and identity are pooled; keys are not.
use super::*;
use std::sync::OnceLock;

impl SandboxAccess {
    async fn provider_request(&self, path: &'static str) -> Result<reqwest::RequestBuilder, Error> {
        type Clients = std::sync::Mutex<Vec<(String, Option<PathBuf>, reqwest::Client)>>;
        static CLIENTS: OnceLock<Clients> = OnceLock::new();
        let client = {
            let mut clients = CLIENTS
                .get_or_init(Default::default)
                .lock()
                .map_err(|_| Error::NotConfigured)?;
            if let Some((_, _, client)) = clients
                .iter()
                .find(|(endpoint, ca, _)| endpoint == &self.endpoint && ca == &self.ca_file)
            {
                client.clone()
            } else {
                let mut builder = reqwest::Client::builder()
                    .timeout(Duration::from_secs(2))
                    .redirect(reqwest::redirect::Policy::none());
                if self.endpoint.starts_with("https://")
                    && let Some(path) = &self.ca_file
                {
                    let pem = std::fs::read(path).map_err(|_| Error::NotConfigured)?;
                    builder = builder.add_root_certificate(
                        reqwest::Certificate::from_pem(&pem).map_err(|_| Error::NotConfigured)?,
                    );
                }
                let client = builder.build().map_err(|_| Error::NotConfigured)?;
                clients.push((self.endpoint.clone(), self.ca_file.clone(), client.clone()));
                client
            }
        };
        let bearer = service_identity(&self.identity_file)?
            .bearer()
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(client
            .post(format!("{}{path}", self.endpoint.trim_end_matches('/')))
            .bearer_auth(bearer))
    }

    pub async fn codex_models(
        &self,
        provider: &str,
        account: &str,
    ) -> Result<Vec<system_provider_library::codex_models::Model>, Error> {
        #[derive(serde::Deserialize)]
        struct Catalog {
            models: Vec<system_provider_library::codex_models::Model>,
        }
        let response = self
            .provider_request("/v1/codex/models")
            .await?
            .timeout(Duration::from_secs(7))
            .json(&serde_json::json!({"provider":provider,"accountId":account}))
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if !response.status().is_success() {
            return Err(Error::Unavailable);
        }
        response
            .json::<Catalog>()
            .await
            .map(|c| c.models)
            .map_err(|_| Error::Decode)
    }

    pub async fn model_credential(&self, provider: &str, key: &str) -> Result<String, Error> {
        let response = self
            .provider_request("/v1/provider-credentials")
            .await?
            .json(&serde_json::json!({"provider":provider,"key":key}))
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if !response.status().is_success() {
            return Err(Error::Unavailable);
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Credential {
            value: String,
        }
        let value = response
            .json::<Credential>()
            .await
            .map_err(|_| Error::Decode)?
            .value;
        if value.is_empty() || value.len() > 8192 {
            return Err(Error::Decode);
        }
        Ok(value)
    }
}
