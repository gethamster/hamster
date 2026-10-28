use futures::StreamExt;
use std::{future::Future, pin::Pin, time::Duration};
use system_model_federation::{Error, GoogleMetadata, IdentitySource, Result};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub(crate) struct GoogleIdentity {
    metadata: GoogleMetadata,
    client: reqwest::Client,
    target: Option<String>,
    pub(crate) metadata_url: String,
    pub(crate) iam_base: String,
}
impl GoogleIdentity {
    pub fn new(target: Option<String>) -> anyhow::Result<Self> {
        Ok(Self {
            metadata: GoogleMetadata::new()?,
            client: crate::config::client()?,
            target,
            metadata_url:"http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token".into(),
            iam_base:"https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts".into(),
        })
    }
}
impl IdentitySource for GoogleIdentity {
    fn token<'a>(
        &'a self,
        audience: &'a str,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        Box::pin(async move {
            let Some(target) = &self.target else {
                return self.metadata.token(audience, cancel).await;
            };
            let operation = async {
                let response = self
                    .client
                    .get(&self.metadata_url)
                    .header("Metadata-Flavor", "Google")
                    .send()
                    .await
                    .map_err(|_| Error::Identity)?;
                if !response.status().is_success()
                    || response
                        .headers()
                        .get("metadata-flavor")
                        .and_then(|v| v.to_str().ok())
                        != Some("Google")
                {
                    return Err(Error::Identity);
                }
                let value: serde_json::Value = serde_json::from_slice(&bounded(response).await?)
                    .map_err(|_| Error::Identity)?;
                let access = Zeroizing::new(
                    value["access_token"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or(Error::Identity)?
                        .to_owned(),
                );
                // The target comes exclusively from verified operator enrollment.
                let response = self
                    .client
                    .post(format!("{}/{target}:generateIdToken", self.iam_base))
                    .bearer_auth(access.as_str())
                    .json(&serde_json::json!({"audience":audience,"includeEmail":true}))
                    .send()
                    .await
                    .map_err(|_| Error::Identity)?;
                if !response.status().is_success() {
                    return Err(Error::Identity);
                }
                let value: serde_json::Value = serde_json::from_slice(&bounded(response).await?)
                    .map_err(|_| Error::Identity)?;
                value["token"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or(Error::Identity)
            };
            tokio::select! { biased; _=cancel.cancelled()=>Err(Error::Cancelled), result=tokio::time::timeout(Duration::from_secs(5),operation)=>result.map_err(|_|Error::Timeout)?, }
        })
    }
}
async fn bounded(response: reqwest::Response) -> Result<Zeroizing<Vec<u8>>> {
    let mut result = Zeroizing::new(Vec::new());
    let mut stream = response.bytes_stream();
    while let Some(bytes) = stream.next().await {
        let bytes = bytes.map_err(|_| Error::Identity)?;
        if result.len() + bytes.len() > 16_384 {
            return Err(Error::Identity);
        }
        result.extend_from_slice(&bytes);
    }
    Ok(result)
}
