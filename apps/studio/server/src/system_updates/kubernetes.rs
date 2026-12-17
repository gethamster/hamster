//! A tenant-scoped inbox; this client cannot select a host or Kubernetes resource.
use super::{
    UpdateReport,
    wire::{Action, Request, Status},
};
use crate::error::{AppError, AppResult};
use reqwest::{Client, StatusCode, Url, redirect::Policy};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

const NAME: &str = "system-update-inbox";
const SECRET_DIRECTORY: &str = "/var/run/secrets/system-updates";
const MAX_RESOURCE_BYTES: usize = 256 * 1024;
pub const SUPPORTED_ACTIONS: [&str; 3] = ["check", "track", "automatic"];

pub struct Inbox {
    client: Client,
    url: Url,
    namespace: String,
    token_file: PathBuf,
}

impl Inbox {
    pub async fn from_env() -> AppResult<Option<Self>> {
        let Some(name) = std::env::var_os("SYSTEM_UPDATE_CONFIGMAP") else {
            return Ok(None);
        };
        if name != NAME {
            return Err(unavailable(
                "The hosted updater ConfigMap is not supported.",
            ));
        }
        let namespace = std::env::var("SYSTEM_UPDATE_NAMESPACE")
            .map_err(|_| unavailable("The hosted updater namespace is missing."))?;
        if !valid_namespace(&namespace) {
            return Err(unavailable("The hosted updater namespace is invalid."));
        }
        let certificate = read_file(format!("{SECRET_DIRECTORY}/ca.crt").into(), 65536)
            .await
            .map_err(|_| unavailable("The hosted updater trust certificate is unavailable."))?;
        let certificate = reqwest::Certificate::from_pem(&certificate)
            .map_err(|_| unavailable("The hosted updater trust certificate is invalid."))?;
        let client = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .add_root_certificate(certificate)
            .build()
            .map_err(anyhow::Error::from)?;
        let url = Url::parse(&format!(
            "https://kubernetes.default.svc/api/v1/namespaces/{namespace}/configmaps/{NAME}"
        ))
        .map_err(anyhow::Error::from)?;
        Ok(Some(Self {
            client,
            url,
            namespace,
            token_file: format!("{SECRET_DIRECTORY}/token").into(),
        }))
    }

    async fn token(&self) -> AppResult<String> {
        let token = read_file(self.token_file.clone(), 16 * 1024)
            .await
            .map_err(|_| unavailable("The hosted updater credential is unavailable."))?;
        let token = String::from_utf8(token)
            .map_err(|_| unavailable("The hosted updater credential is invalid."))?;
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(unavailable("The hosted updater credential is invalid."));
        }
        Ok(token.to_owned())
    }

    async fn resource(&self) -> AppResult<Value> {
        let response = self
            .client
            .get(self.url.clone())
            .bearer_auth(self.token().await?)
            .send()
            .await
            .map_err(|_| unavailable("The hosted updater is unavailable."))?;
        if !response.status().is_success() {
            return Err(unavailable("The hosted updater inbox could not be read."));
        }
        let resource = read_resource(response).await?;
        self.validate_resource(&resource)?;
        Ok(resource)
    }

    fn validate_resource(&self, resource: &Value) -> AppResult<()> {
        let version = resource["metadata"]["resourceVersion"].as_str();
        if resource["apiVersion"] != "v1"
            || resource["kind"] != "ConfigMap"
            || resource["metadata"]["name"] != NAME
            || resource["metadata"]["namespace"] != self.namespace
            || version.is_none_or(|value| value.is_empty() || value.len() > 128)
            || resource.get("data").is_some_and(|data| !data.is_object())
        {
            return Err(unavailable("The hosted updater returned an invalid inbox."));
        }
        Ok(())
    }

    pub(super) async fn status(&self) -> AppResult<UpdateReport> {
        let resource = self.resource().await?;
        let status = record::<Status>(&resource, "status.json")?;
        let pending = record::<Request>(&resource, "request.json")?;
        if let Some(request) = &pending {
            request
                .validate()
                .map_err(|_| unavailable("The hosted updater request is invalid."))?;
        }
        Ok(UpdateReport {
            status,
            pending: pending.map(|request| request.id),
            supported_actions: Some(&SUPPORTED_ACTIONS),
        })
    }

    pub async fn submit(&self, request: &Request) -> AppResult<()> {
        request
            .validate()
            .map_err(|error| AppError::Invalid(error.to_string()))?;
        if !matches!(
            request.action,
            Action::Check {} | Action::Automatic {} | Action::Track { .. }
        ) {
            return Err(AppError::Invalid(
                "This hosted updater does not support that update action.".into(),
            ));
        }
        let mut resource = self.resource().await?;
        if let Some(pending) = record::<Request>(&resource, "request.json")? {
            if serde_json::to_value(&pending).map_err(anyhow::Error::from)?
                == serde_json::to_value(request).map_err(anyhow::Error::from)?
            {
                return Ok(());
            }
            return Err(AppError::Conflict(
                "An update request is already pending. Wait for its result.".into(),
            ));
        }
        if resource.get("data").is_none() {
            resource["data"] = json!({});
        }
        resource["data"]["request.json"] =
            Value::String(serde_json::to_string(request).map_err(anyhow::Error::from)?);
        let response = self
            .client
            .put(self.url.clone())
            .bearer_auth(self.token().await?)
            .json(&resource)
            .send()
            .await
            .map_err(|_| {
                unavailable(
                    "The update request outcome is uncertain. Refresh its status before retrying.",
                )
            })?;
        if response.status() == StatusCode::CONFLICT {
            return Err(AppError::Conflict(
                "The updater inbox changed. Refresh its status before retrying.".into(),
            ));
        }
        if !response.status().is_success() {
            return Err(unavailable(
                "The update request was not acknowledged. Refresh its status before retrying.",
            ));
        }
        let accepted = read_resource(response).await?;
        self.validate_resource(&accepted)?;
        let accepted = record::<Request>(&accepted, "request.json")?;
        if accepted
            .as_ref()
            .map(|value| serde_json::to_value(value).ok())
            != Some(serde_json::to_value(request).ok())
        {
            return Err(unavailable(
                "The update request acknowledgement changed. Refresh its status before retrying.",
            ));
        }
        Ok(())
    }
}

fn record<T: serde::de::DeserializeOwned>(resource: &Value, name: &str) -> AppResult<Option<T>> {
    let Some(value) = resource.get("data").and_then(|data| data.get(name)) else {
        return Ok(None);
    };
    let value = value
        .as_str()
        .ok_or_else(|| unavailable("The hosted updater record is invalid."))?;
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > 65536 {
        return Err(unavailable(
            "The hosted updater record exceeds its size limit.",
        ));
    }
    serde_json::from_str(value)
        .map(Some)
        .map_err(|_| unavailable("The hosted updater record is invalid."))
}

async fn read_file(path: PathBuf, maximum: usize) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await?;
    anyhow::ensure!(file.metadata().await?.is_file(), "not a regular file");
    let mut bytes = Vec::new();
    file.take(maximum as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    anyhow::ensure!(bytes.len() <= maximum, "file exceeds limit");
    Ok(bytes)
}

async fn read_resource(mut response: reqwest::Response) -> AppResult<Value> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESOURCE_BYTES as u64)
    {
        return Err(unavailable(
            "The hosted updater inbox exceeds its size limit.",
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| unavailable("The hosted updater response was interrupted."))?
    {
        if bytes.len() + chunk.len() > MAX_RESOURCE_BYTES {
            return Err(unavailable(
                "The hosted updater inbox exceeds its size limit.",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| unavailable("The hosted updater returned an invalid inbox."))
}

fn valid_namespace(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
fn unavailable(message: &str) -> AppError {
    AppError::Unavailable(message.into())
}

#[cfg(test)]
mod tests;
