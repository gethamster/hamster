//! Private references to credentials owned and refreshed by one OpenShell gateway.
pub mod proto;
mod store;

use anyhow::{Result, ensure};
use async_trait::async_trait;
use proto::openshell::{credentials::v1::*, extension::v1::*};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use tonic::{Request, Response, Status};

/// Operator-owned transport and storage; no tenant selects any of these paths.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub socket: PathBuf,
    pub state_dir: PathBuf,
    pub primary_endpoint: String,
    pub ca_file: PathBuf,
    pub client_cert_file: PathBuf,
    pub client_key_file: PathBuf,
    #[serde(default = "default_lifetime")]
    pub minimum_remaining_lifetime_seconds: u64,
}
fn default_lifetime() -> u64 {
    300
}
impl Config {
    /// Reject plaintext, ambiguous origins, shared directories, and unbounded lifetimes.
    pub fn validate(&self) -> Result<()> {
        let endpoint = url::Url::parse(&self.primary_endpoint)?;
        ensure!(
            endpoint.scheme() == "https"
                && endpoint.host_str().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none()
                && endpoint.path() == "/",
            "primary gateway must be an exact HTTPS origin"
        );
        ensure!(
            [
                &self.socket,
                &self.state_dir,
                &self.ca_file,
                &self.client_cert_file,
                &self.client_key_file
            ]
            .iter()
            .all(|p| p.is_absolute()),
            "operator paths must be absolute"
        );
        ensure!(
            (30..=3600).contains(&self.minimum_remaining_lifetime_seconds),
            "credential lifetime must be between 30 and 3600 seconds"
        );
        Ok(())
    }
}

/// The only authority that may supply usable values; refresh material is never requested.
#[async_trait]
pub trait Source: Send + Sync {
    async fn resolve(
        &self,
        workspace: &str,
        provider: &str,
        keys: &[String],
        lifetime: u64,
    ) -> Result<HashMap<String, proto::openshell::v1::ProviderCredentialValue>, Status>;
}

/// Operator-authenticated connection to the primary gateway's supported export API.
#[derive(Clone)]
pub struct Primary(Channel);
impl Primary {
    pub async fn connect(config: &Config) -> Result<Self> {
        config.validate()?;
        let tls = ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(std::fs::read(&config.ca_file)?))
            .identity(Identity::from_pem(
                std::fs::read(&config.client_cert_file)?,
                std::fs::read(&config.client_key_file)?,
            ));
        let channel = Endpoint::from_shared(config.primary_endpoint.clone())?
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .tls_config(tls)?
            .connect_lazy();
        Ok(Self(channel))
    }
}
#[async_trait]
impl Source for Primary {
    async fn resolve(
        &self,
        workspace: &str,
        provider: &str,
        keys: &[String],
        lifetime: u64,
    ) -> Result<HashMap<String, proto::openshell::v1::ProviderCredentialValue>, Status> {
        use proto::openshell::{
            datamodel::v1::{WorkspaceSelector, workspace_selector},
            v1::{GetProviderCredentialsRequest, open_shell_client::OpenShellClient},
        };
        let mut client =
            OpenShellClient::new(self.0.clone()).max_decoding_message_size(1024 * 1024);
        let reply = client
            .get_provider_credentials(GetProviderCredentialsRequest {
                workspace_scope: Some(WorkspaceSelector {
                    selection: Some(workspace_selector::Selection::Workspace(workspace.into())),
                }),
                name: provider.into(),
                credential_keys: keys.to_vec(),
                minimum_remaining_lifetime: Some(prost_types::Duration {
                    seconds: lifetime as i64,
                    nanos: 0,
                }),
            })
            .await
            .map_err(|error| {
                Status::new(
                    error.code(),
                    "primary credential authority rejected resolution",
                )
            })?;
        Ok(reply.into_inner().credentials)
    }
}

/// Secondary-only driver. Its durable files contain references and revocations, never values.
#[derive(Clone)]
pub struct Relay {
    source: Arc<dyn Source>,
    store: store::Store,
    lifetime: u64,
}
impl Relay {
    pub fn new(source: Arc<dyn Source>, state_dir: PathBuf, lifetime: u64) -> Result<Self> {
        ensure!(
            (30..=3600).contains(&lifetime),
            "invalid credential lifetime"
        );
        Ok(Self {
            source,
            store: store::Store::open(state_dir)?,
            lifetime,
        })
    }
}

#[tonic::async_trait]
impl credential_driver_server::CredentialDriver for Relay {
    async fn get_capabilities(
        &self,
        request: Request<GetCredentialDriverCapabilitiesRequest>,
    ) -> Result<Response<GetCredentialDriverCapabilitiesResponse>, Status> {
        let peer = request
            .into_inner()
            .gateway
            .ok_or_else(|| Status::failed_precondition("gateway metadata required"))?;
        if peer.protocol_version.as_ref().is_none_or(|v| v.major != 1)
            || peer
                .required_capabilities
                .iter()
                .any(|c| c != "openshell.credentials.contract")
        {
            return Err(Status::failed_precondition(
                "unsupported credential protocol",
            ));
        }
        Ok(Response::new(GetCredentialDriverCapabilitiesResponse {
            driver_name: store::DRIVER.into(),
            driver_version: env!("CARGO_PKG_VERSION").into(),
            backend_kind: "primary-gateway-reference".into(),
            supports_list: false,
            supports_expires_at: true,
            extension: Some(PeerMetadata {
                protocol_version: Some(ProtocolVersion { major: 1, minor: 0 }),
                implementation_name: store::DRIVER.into(),
                implementation_version: env!("CARGO_PKG_VERSION").into(),
                supported_capabilities: vec!["openshell.credentials.contract".into()],
                required_capabilities: vec![],
            }),
        }))
    }
    async fn store_credential(
        &self,
        request: Request<StoreCredentialRequest>,
    ) -> Result<Response<StoreCredentialResponse>, Status> {
        let request = request.into_inner();
        // Deliberately ignore request.value. Only the primary gateway owns credentials.
        let handle = self.store.put(&request)?;
        Ok(Response::new(StoreCredentialResponse {
            handle: Some(handle),
        }))
    }
    async fn delete_credential(
        &self,
        request: Request<DeleteCredentialRequest>,
    ) -> Result<Response<DeleteCredentialResponse>, Status> {
        self.store.delete(&request.into_inner())?;
        Ok(Response::new(DeleteCredentialResponse {}))
    }
    async fn resolve_credentials(
        &self,
        request: Request<ResolveCredentialsRequest>,
    ) -> Result<Response<ResolveCredentialsResponse>, Status> {
        let requests = request.into_inner().credentials;
        if requests.is_empty() || requests.len() > 32 {
            return Err(Status::invalid_argument(
                "select between 1 and 32 references",
            ));
        }
        let mut ids = HashSet::new();
        let mut records = Vec::new();
        let mut groups: std::collections::BTreeMap<(String, String), Vec<String>> =
            Default::default();
        for request in &requests {
            if request.request_id.is_empty()
                || request.request_id.len() > 128
                || !ids.insert(&request.request_id)
            {
                return Err(Status::invalid_argument(
                    "unique bounded request IDs required",
                ));
            }
            let record = self.store.resolve(request)?;
            let keys = groups
                .entry((record.workspace.clone(), record.provider.clone()))
                .or_default();
            if !keys.contains(&record.key) {
                keys.push(record.key.clone());
            }
            records.push(record);
        }
        let mut values = HashMap::new();
        let mut total_bytes = 0;
        for ((workspace, provider), keys) in groups {
            let returned = self
                .source
                .resolve(&workspace, &provider, &keys, self.lifetime)
                .await?;
            if returned.len() != keys.len() || keys.iter().any(|key| !returned.contains_key(key)) {
                return Err(Status::data_loss("primary returned a different key set"));
            }
            for (key, value) in returned {
                total_bytes += value.value.len();
                if value.value.is_empty() || total_bytes > 1024 * 1024 {
                    return Err(Status::resource_exhausted(
                        "credential response exceeds its bound",
                    ));
                }
                validate_lifetime(&value, self.lifetime)?;
                values.insert((workspace.clone(), provider.clone(), key), value);
            }
        }
        let mut credentials = Vec::with_capacity(requests.len());
        for (request, record) in requests.iter().zip(records) {
            // Recheck revocation after all network reads; deliver the batch atomically.
            self.store.resolve(request)?;
            let value = values
                .get(&(record.workspace, record.provider, record.key))
                .ok_or_else(|| Status::data_loss("missing resolved reference"))?;
            validate_lifetime(value, self.lifetime)?;
            credentials.push(ResolvedCredential {
                request_id: request.request_id.clone(),
                value: value.value.clone(),
                expiration_time: value.expiration_time,
            });
        }
        Ok(Response::new(ResolveCredentialsResponse { credentials }))
    }
    async fn list_credentials(
        &self,
        _: Request<ListCredentialsRequest>,
    ) -> Result<Response<ListCredentialsResponse>, Status> {
        Err(Status::unimplemented(
            "credential references cannot be enumerated",
        ))
    }
}

fn validate_lifetime(
    value: &proto::openshell::v1::ProviderCredentialValue,
    lifetime: u64,
) -> Result<(), Status> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Status::internal("clock unavailable"))?
        .as_secs();
    if let Some(expiry) = &value.expiration_time
        && (expiry.nanos < 0
            || expiry.nanos >= 1_000_000_000
            || expiry.seconds < 0
            || (expiry.seconds as u64) < now.saturating_add(lifetime))
    {
        return Err(Status::failed_precondition(
            "primary credential has insufficient lifetime",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
