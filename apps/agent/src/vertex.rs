//! Native Vertex access owned by the VM's attached service account, outside sandbox guests.
use crate::execution::VERTEX_MODELS;
use adam::model::model_auth::{
    protocol::{CredentialKind, DevelopmentModelCredential},
    transport::{ModelAuth, ModelCredentialSource},
};
use adam::model::{ModelError, ModelResult, SharedModel, providers::GoogleModel};
use adam::{BoxFuture, CancelToken, ModelApi, ModelInstance};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};

const METADATA_ROOT: &str =
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/";
const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const METADATA_LIMIT: usize = 32 * 1024;

#[derive(Clone)]
struct Target {
    project: String,
    location: String,
    service_account: String,
}
#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam's public structured model error at this adapter boundary."
)]
impl Target {
    fn parse(project: &str, location: &str, service_account: &str) -> ModelResult<Self> {
        let identifier = |value: &str, minimum, maximum| {
            (minimum..=maximum).contains(&value.len())
                && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && value
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        };
        let account = service_account.strip_suffix(&format!("@{project}.iam.gserviceaccount.com"));
        if !identifier(project, 6, 30)
            || !identifier(location, 1, 63)
            || account.is_none_or(|account| !identifier(account, 6, 30))
        {
            return Err(ModelError::config(
                "Invalid public Vertex project, location or service account.",
            ));
        }
        Ok(Self {
            project: project.into(),
            location: location.into(),
            service_account: service_account.into(),
        })
    }
    fn from_env() -> ModelResult<Self> {
        let read = |name| {
            std::env::var(name).map_err(|_| {
                ModelError::config(
                    "Explicit public Vertex project, location and service account are required.",
                )
            })
        };
        Self::parse(
            &read("SYSTEM_AGENT_VERTEX_PROJECT")?,
            &read("SYSTEM_AGENT_VERTEX_LOCATION")?,
            &read("SYSTEM_AGENT_VERTEX_SERVICE_ACCOUNT")?,
        )
    }
    fn base_url(&self) -> String {
        let host = if self.location == "global" {
            "aiplatform.googleapis.com".to_owned()
        } else {
            format!("{}-aiplatform.googleapis.com", self.location)
        };
        format!(
            "https://{host}/v1/projects/{}/locations/{}/publishers/google",
            self.project, self.location
        )
    }
}

struct Source {
    client: reqwest::Client,
    target: Target,
    origin: String,
}
#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam's public structured model error at this adapter boundary."
)]
impl Source {
    fn new(target: Target) -> ModelResult<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| metadata_error())?;
        Ok(Self {
            client,
            target,
            origin: METADATA_ROOT.into(),
        })
    }
    #[cfg(test)]
    fn for_test(target: Target, origin: String) -> Self {
        Self {
            origin,
            ..Self::new(target).unwrap()
        }
    }
    async fn read(&self, key: &str) -> ModelResult<Vec<u8>> {
        let mut response = self
            .client
            .get(format!("{}{key}", self.origin))
            .header("Metadata-Flavor", "Google")
            .send()
            .await
            .map_err(|_| metadata_error())?;
        if !response.status().is_success()
            || response
                .headers()
                .get("Metadata-Flavor")
                .is_none_or(|value| value != "Google")
            || response
                .content_length()
                .is_some_and(|bytes| bytes > METADATA_LIMIT as u64)
        {
            return Err(metadata_error());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| metadata_error())? {
            if bytes.len().saturating_add(chunk.len()) > METADATA_LIMIT {
                return Err(metadata_error());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    async fn credential(&self) -> ModelResult<DevelopmentModelCredential> {
        let account = &self.target.service_account;
        let email = self.read(&format!("{account}/email")).await?;
        if std::str::from_utf8(&email)
            .map_err(|_| metadata_error())?
            .trim()
            != self.target.service_account
        {
            return Err(metadata_error());
        }
        let scopes = self.read(&format!("{account}/scopes")).await?;
        if !std::str::from_utf8(&scopes)
            .map_err(|_| metadata_error())?
            .lines()
            .any(|scope| scope == CLOUD_PLATFORM_SCOPE)
        {
            return Err(metadata_error());
        }
        let token: MetadataToken =
            serde_json::from_slice(&self.read(&format!("{account}/token")).await?)
                .map_err(|_| metadata_error())?;
        if token.token_type != "Bearer"
            || !(1..=3600).contains(&token.expires_in)
            || token.access_token.is_empty()
            || token.access_token.len() > 16 * 1024
            || !token
                .access_token
                .bytes()
                .all(|byte| byte.is_ascii_graphic())
        {
            return Err(metadata_error());
        }
        Ok(DevelopmentModelCredential::new(
            CredentialKind::Oauth,
            token.access_token,
        ))
    }
}
#[derive(Deserialize)]
struct MetadataToken {
    access_token: String,
    expires_in: u64,
    token_type: String,
}
fn metadata_error() -> ModelError {
    ModelError::config("Attached Vertex metadata access is unavailable or invalid.")
}
impl ModelCredentialSource for Source {
    fn resolve<'a>(
        &'a self,
        _: Option<&'a str>,
        abort: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, ModelResult<DevelopmentModelCredential>> {
        Box::pin(async move {
            if abort.is_some_and(CancelToken::is_cancelled) {
                return Err(ModelError::Aborted);
            }
            match abort {
                Some(abort) => tokio::select! {
                    biased;
                    _ = abort.cancelled() => Err(ModelError::Aborted),
                    credential = self.credential() => credential,
                },
                None => self.credential().await,
            }
        })
    }
    fn retry_unauthorized(&self, _: &DevelopmentModelCredential) -> bool {
        false
    }
}
#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam's public structured model error at this adapter boundary."
)]
fn validate_instance(instance: &ModelInstance) -> ModelResult<()> {
    if instance.provider != "google.vertex.chat"
        || !VERTEX_MODELS.contains(&instance.model_id.as_str())
        || instance.base_url.is_some()
        || instance.api != Some(ModelApi::Gemini)
        || instance.api_key_env.is_some()
        || instance.provider_options.is_some()
    {
        return Err(ModelError::config("Native Vertex model selection denied."));
    }
    Ok(())
}
#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam's public structured model error at this adapter boundary."
)]
fn validate_environment(read: impl Fn(&str) -> Option<String>) -> ModelResult<()> {
    if read("SYSTEM_AGENT_SANDBOX_BACKEND").as_deref() != Some("openshell")
        || read("SYSTEM_AGENT_NATIVE_BUDGETS").as_deref() != Some("1")
    {
        return Err(ModelError::config(
            "Vertex requires OpenShell sandboxes and native model budgets.",
        ));
    }
    Ok(())
}
#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam's public structured model error at this adapter boundary."
)]
fn native_model(
    model_id: &str,
    base_url: &str,
    source: Arc<dyn ModelCredentialSource>,
) -> ModelResult<GoogleModel> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| {
            ModelError::config("Native Vertex HTTP transport could not be initialized.")
        })?;
    Ok(GoogleModel::new(model_id, ModelAuth::Source(source))
        .with_vertex_base_url(base_url)
        .with_http_client(client))
}
/// OpenShell replaces this endpoint-bound placeholder with its refreshed ADC token.
struct GatewaySource;
impl ModelCredentialSource for GatewaySource {
    fn resolve<'a>(
        &'a self,
        _: Option<&'a str>,
        _: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, ModelResult<DevelopmentModelCredential>> {
        Box::pin(async {
            let token = std::env::var("GOOGLE_VERTEX_AI_TOKEN")
                .map_err(|_| ModelError::config("The OpenShell Vertex provider is unavailable."))?;
            if token.is_empty() {
                return Err(ModelError::config("OpenShell Vertex token is missing."));
            }
            Ok(DevelopmentModelCredential::new(CredentialKind::Oidc, token))
        })
    }
    fn retry_unauthorized(&self, _: &DevelopmentModelCredential) -> bool {
        false
    }
}

#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam model errors at the adapter boundary."
)]
fn install_provider() -> ModelResult<()> {
    let endpoint = endpoint()?;
    adam::model::resolve::install_host_model_factory(Some(Arc::new(move |instance| {
        if instance.provider != "google.vertex.chat" {
            return crate::model_selection::attached_model(instance);
        }
        validate_instance(instance)?;
        Ok(Arc::new(native_model(
            &instance.model_id,
            &endpoint,
            Arc::new(GatewaySource),
        )?) as SharedModel)
    })));
    Ok(())
}

/// Whether OpenShell's Vertex provider puts the credential on this sandbox's model calls.
pub(crate) fn gateway() -> bool {
    std::env::var("GOOGLE_VERTEX_AI_TOKEN").is_ok_and(|token| !token.is_empty())
}

/// The hosted model as this sandbox's turns call it through OpenShell's Vertex provider.
#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam model errors at the adapter boundary."
)]
pub(crate) fn gateway_model(model_id: &str) -> ModelResult<SharedModel> {
    Ok(Arc::new(native_model(
        model_id,
        &endpoint()?,
        Arc::new(GatewaySource),
    )?) as SharedModel)
}

#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam model errors at the adapter boundary."
)]
fn endpoint() -> ModelResult<String> {
    // OpenShell's Vertex provider names the project as VERTEX_AI_PROJECT_ID.
    let project = ["GOOGLE_CLOUD_PROJECT", "VERTEX_AI_PROJECT_ID"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .ok_or_else(|| {
            ModelError::config(
                "No Google Cloud project for Vertex: set GOOGLE_CLOUD_PROJECT or VERTEX_AI_PROJECT_ID.",
            )
        })?;
    let location = std::env::var("VERTEX_AI_REGION").unwrap_or_else(|_| "global".into());
    if project.len() < 6
        || project.len() > 30
        || location.is_empty()
        || location.len() > 63
        || ![project.as_str(), location.as_str()].iter().all(|value| {
            value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    {
        return Err(ModelError::config("Invalid Google project/location."));
    }
    let host = if location == "global" {
        "aiplatform.googleapis.com".into()
    } else {
        format!("{location}-aiplatform.googleapis.com")
    };
    Ok(format!(
        "https://{host}/v1/projects/{project}/locations/{location}/publishers/google"
    ))
}

/// Install a descriptor-bound provider without credential files or a metadata request at startup.
#[expect(
    clippy::result_large_err,
    reason = "Preserve Adam's public structured model error at this adapter boundary."
)]
pub(crate) fn install() -> ModelResult<()> {
    if std::env::var_os("GOOGLE_VERTEX_AI_TOKEN").is_some() {
        return install_provider();
    }
    if crate::execution::ExecutionConfig::from_env()
        .map_err(|_| ModelError::config("Invalid model configuration."))?
        .profile
        == crate::execution::ExecutionProfile::Local
    {
        return install_provider();
    }
    if crate::model_broker::enabled() {
        adam::model::resolve::install_host_model_factory(Some(Arc::new(|instance| {
            if instance.provider != "google.vertex.chat" {
                return crate::model_selection::attached_model(instance);
            }
            validate_instance(instance)?;
            crate::model_broker::google_model(&instance.model_id)
        })));
        return Ok(());
    }
    validate_environment(|name| std::env::var(name).ok())?;
    let target = Target::from_env()?;
    let base_url = target.base_url();
    let source: Arc<dyn ModelCredentialSource> = Arc::new(Source::new(target)?);
    adam::model::resolve::install_host_model_factory(Some(Arc::new(move |instance| {
        if instance.provider != "google.vertex.chat" {
            return crate::model_selection::attached_model(instance);
        }
        validate_instance(instance)?;
        Ok(Arc::new(native_model(&instance.model_id, &base_url, source.clone())?) as SharedModel)
    })));
    Ok(())
}
#[cfg(test)]
#[path = "vertex_tests.rs"]
mod tests;
