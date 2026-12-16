//! Read access to the installation-pinned standard sandbox image.
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;

mod ecr;

/// How access authenticates to the image registry.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ReadAuth {
    /// A local development registry without authentication.
    None,
    /// The access service's own Google identity (GKE Workload Identity, or a
    /// standalone VM's service account) from the metadata server.
    GoogleMetadata,
    /// A private ECR registry, read using the access service's AWS workload role.
    AwsEcr,
}

/// A registry endpoint for `repository` (`host[:port]/name`).
pub(crate) struct Registry {
    pub(crate) http: reqwest::Client,
    pub(crate) base: String,
    pub(crate) name: String,
    authorization: Option<reqwest::header::HeaderValue>,
}

impl Registry {
    pub(crate) async fn new(auth: ReadAuth, repository: &str) -> Result<Self> {
        let (host, name) = repository.split_once('/').context("repository host")?;
        let local =
            host.starts_with("localhost:") || host == "localhost" || host.starts_with("127.0.0.1");
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()?;
        let authorization = match auth {
            ReadAuth::None => None,
            ReadAuth::GoogleMetadata => Some(format!("Bearer {}", google_token(&http).await?)),
            ReadAuth::AwsEcr => {
                let auth_http = reqwest::Client::builder()
                    .connect_timeout(std::time::Duration::from_secs(10))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?;
                Some(ecr::authorization(&auth_http, host).await?)
            }
        };
        let authorization = authorization
            .map(|value| {
                let mut header = reqwest::header::HeaderValue::from_str(&value)
                    .context("invalid registry authorization")?;
                header.set_sensitive(true);
                Ok::<_, anyhow::Error>(header)
            })
            .transpose()?;
        Ok(Self {
            http,
            base: format!("{}://{host}", if local { "http" } else { "https" }),
            name: name.to_owned(),
            authorization,
        })
    }

    pub(crate) fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, url);
        match &self.authorization {
            Some(value) => request.header(reqwest::header::AUTHORIZATION, value.clone()),
            None => request,
        }
    }
}

/// An access token for access's own Google service account.
async fn google_token(http: &reqwest::Client) -> Result<String> {
    let value: Value = http
        .get("http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token")
        .header("Metadata-Flavor", "Google")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    value["access_token"]
        .as_str()
        .map(str::to_owned)
        .context("metadata server returned no token")
}
