use anyhow::ensure;
use futures::StreamExt;
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;
use zeroize::Zeroizing;

pub(crate) struct Authority {
    pub client: reqwest::Client,
    pub base: String,
    pub token: Zeroizing<String>,
}
impl Authority {
    pub fn new(base: &str, ca: &str, token: Zeroizing<String>) -> anyhow::Result<Self> {
        let url = url::Url::parse(base)?;
        ensure!(
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "invalid Foundry endpoint"
        );
        let token = Zeroizing::new(token.trim().to_owned());
        ensure!(
            (32..=256).contains(&token.len()) && token.bytes().all(|c| c.is_ascii_graphic()),
            "invalid authority credential"
        );
        let roots = reqwest::Certificate::from_pem_bundle(ca.as_bytes())?;
        ensure!(!roots.is_empty(), "empty Foundry trust bundle");
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(3))
            .tls_built_in_root_certs(false);
        for root in roots {
            builder = builder.add_root_certificate(root);
        }
        let client = builder.build()?;
        Ok(Self {
            client,
            base: base.trim_end_matches('/').to_owned(),
            token,
        })
    }
    pub async fn post<T: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &T,
    ) -> anyhow::Result<R> {
        // Entire response read is under the deadline, including a stalled body.
        tokio::time::timeout(Duration::from_secs(5), async {
            let response = self
                .client
                .post(format!("{}{path}", self.base))
                .bearer_auth(self.token.as_str())
                .json(body)
                .send()
                .await?;
            ensure!(
                response.status().is_success(),
                "Foundry denied model access"
            );
            let mut bytes = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                ensure!(
                    bytes.len() + chunk.len() <= 16_384,
                    "oversized authority reply"
                );
                bytes.extend_from_slice(&chunk);
            }
            Ok(serde_json::from_slice(&bytes)?)
        })
        .await
        .map_err(|_| anyhow::anyhow!("Foundry authority timeout"))?
    }
}
