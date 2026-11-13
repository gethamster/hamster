use anyhow::ensure;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use system_model_federation::{Config as FederationConfig, Federation, Owner};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Operator-enrolled bindings. Mount the configuration and authority files privately.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) google_subject: String,
    pub(crate) google_email: String,
    pub(crate) tenants: Vec<TenantConfig>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TenantConfig {
    pub tenant_id: String,
    pub ingress_token_sha256: String,
    pub studio_url: String,
    pub studio_ca_pem: String,
    pub studio_authority_file: PathBuf,
    pub connections: Vec<ConnectionConfig>,
    #[serde(default)]
    pub billing: Option<crate::billing::Config>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectionConfig {
    pub id: Uuid,
    pub revision: u64,
    pub verified: bool,
    pub federation: Option<FederationConfig>,
    pub google: Option<crate::google::Config>,
    pub models: Vec<String>,
}
/// One configuration file as loaded: the SHA-256 of its bytes and the tenants built from
/// it. A reload replaces the whole table; a call in progress keeps its own tenant.
pub(crate) struct Table {
    pub sha256: String,
    pub tenants: Vec<Arc<Tenant>>,
}
pub(crate) struct Tenant {
    pub billing: Option<Arc<crate::billing::Billing>>,
    /// Where completion receipts wait for Studio; `None` when the tenant has no directory.
    pub completions: Option<Arc<crate::outbox::Outbox>>,
    pub id: String,
    pub ingress_hash: String,
    pub authority: crate::authority::Authority,
    pub connections: Vec<Connection>,
    /// Runtime state: a reload hands it to the same tenant's next binding.
    pub capacity: Arc<tokio::sync::Semaphore>,
    pub rate: Arc<tokio::sync::Mutex<Vec<tokio::time::Instant>>>,
}
#[derive(Clone)]
pub(crate) struct Connection {
    pub platform_funded: bool,
    pub id: Uuid,
    pub revision: u64,
    pub route: &'static str,
    pub models: Vec<String>,
    pub source: Arc<CredentialSource>,
    pub endpoint: String,
}
/// Reads the non-symlink private configuration file: the SHA-256 of its bytes (lowercase
/// hex) and the bytes. The digest and the content come from the same single read.
pub(crate) fn read(path: &Path) -> anyhow::Result<(String, Zeroizing<String>)> {
    let raw = private_file(path, 1024 * 1024)?;
    Ok((hex::encode(Sha256::digest(raw.as_bytes())), raw))
}
impl Config {
    /// Parses a configuration. The error names the kind and the place of the fault, never
    /// a value from the file: the reason is logged when a reload rejects the file.
    pub(crate) fn parse(raw: &str) -> anyhow::Result<Self> {
        serde_json::from_str(raw).map_err(|error| {
            anyhow::anyhow!(
                "invalid broker configuration: {:?} error at line {} column {}",
                error.classify(),
                error.line(),
                error.column()
            )
        })
    }
    /// Validates the whole file and builds its tenants; one failure refuses the file. A
    /// tenant in `previous` with the same id keeps its runtime state and its outboxes.
    pub(crate) fn build(self, previous: &[Arc<Tenant>]) -> anyhow::Result<Vec<Arc<Tenant>>> {
        let before: BTreeMap<&str, &Tenant> =
            previous.iter().map(|t| (t.id.as_str(), &**t)).collect();
        ensure!(self.tenants.len() <= 1000, "invalid tenant capacity");
        ensure!(
            (15..=30).contains(&self.google_subject.len())
                && self.google_subject.bytes().all(|c| c.is_ascii_digit())
                && self.google_email.ends_with(".iam.gserviceaccount.com"),
            "invalid platform identity"
        );
        let ingress_hashes: BTreeSet<_> = self
            .tenants
            .iter()
            .map(|t| t.ingress_token_sha256.clone())
            .collect();
        let mut authority_hashes = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut ingress = BTreeSet::new();
        let mut identities = BTreeMap::new();
        let mut result = Vec::new();
        for tenant in self.tenants {
            ensure!(ids.insert(tenant.tenant_id.clone()), "duplicate tenant");
            ensure!(
                tenant.ingress_token_sha256.len() == 64
                    && tenant
                        .ingress_token_sha256
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit()),
                "invalid ingress digest"
            );
            ensure!(
                ingress.insert(tenant.ingress_token_sha256.clone()),
                "shared ingress credential"
            );
            ensure!(
                tenant.connections.len() <= 16,
                "invalid connection capacity"
            );
            let mut connections = Vec::new();
            let mut connection_ids = BTreeSet::new();
            for connection in tenant.connections {
                if !connection.verified {
                    continue;
                }
                ensure!(
                    connection.verified && !connection.id.is_nil() && connection.revision > 0,
                    "unverified connection"
                );
                ensure!(connection_ids.insert(connection.id), "duplicate connection");
                ensure!(
                    !connection.models.is_empty()
                        && connection.models.len() <= 128
                        && connection
                            .models
                            .iter()
                            .all(|m| !m.is_empty() && m.len() <= 256),
                    "invalid model allowlist"
                );
                let platform_funded = connection.google.is_some()
                    || connection
                        .federation
                        .as_ref()
                        .is_some_and(|f| matches!(f.owner, Owner::Platform));
                let (route, endpoint, source) = match (connection.federation, connection.google) {
                    (Some(federation), None) => {
                        federation.validate_for(&tenant.tenant_id)?;
                        let same_identity = federation.google_subject == self.google_subject
                            && federation.google_email == self.google_email;
                        match &federation.owner {
                            Owner::Platform => {
                                ensure!(same_identity, "platform connection identity mismatch")
                            }
                            Owner::Tenant(owner) => {
                                ensure!(
                                    owner == &tenant.tenant_id && !same_identity,
                                    "customer requires dedicated identity"
                                );
                                ensure!(
                                    identities
                                        .get(&federation.google_subject)
                                        .is_none_or(|owner| owner == &tenant.tenant_id),
                                    "customer identity shared across tenants"
                                );
                                identities.insert(
                                    federation.google_subject.clone(),
                                    tenant.tenant_id.clone(),
                                );
                            }
                        }
                        let (route, endpoint) = match federation.provider {
                            system_model_federation::Provider::OpenAi { .. } => {
                                ("openai.responses", "https://api.openai.com/v1/responses")
                            }
                            system_model_federation::Provider::Anthropic { .. } => (
                                "anthropic.messages",
                                "https://api.anthropic.com/v1/messages",
                            ),
                        };
                        let identity =
                            Arc::new(crate::identity::GoogleIdentity::new(if same_identity {
                                None
                            } else {
                                Some(federation.google_email.clone())
                            })?);
                        (
                            route,
                            endpoint.to_owned(),
                            CredentialSource::Federated(Arc::new(Federation::new(
                                federation,
                                &tenant.tenant_id,
                                identity,
                            )?)),
                        )
                    }
                    (None, Some(google)) => {
                        let endpoint = google.endpoint(&self.google_email)?;
                        for model in &connection.models {
                            crate::google::validate_model(model)?;
                        }
                        (
                            crate::google::ROUTE,
                            endpoint,
                            CredentialSource::Google(Arc::new(crate::google::Source::new(
                                self.google_email.clone(),
                            )?)),
                        )
                    }
                    _ => anyhow::bail!("exactly one model credential source is required"),
                };
                connections.push(Connection {
                    platform_funded,
                    id: connection.id,
                    revision: connection.revision,
                    route,
                    models: connection.models,
                    source: Arc::new(source),
                    endpoint,
                });
            }
            let authority_token = private_file(&tenant.studio_authority_file, 256)?;
            let authority_hash = hex::encode(Sha256::digest(authority_token.trim().as_bytes()));
            ensure!(
                !ingress_hashes.contains(&authority_hash),
                "authority credential overlaps ingress credential"
            );
            ensure!(
                authority_hashes.insert(authority_hash),
                "authority credential shared across tenants"
            );
            let previous = before.get(tenant.tenant_id.as_str()).copied();
            let completions = crate::completions::open(
                &tenant.tenant_id,
                tenant.billing.as_ref().map(|billing| &*billing.outbox_dir),
                previous.and_then(|p| p.completions.as_ref()),
            )?;
            let billing = match tenant.billing {
                Some(billing) => Some(billing.build(previous.and_then(|p| p.billing.as_deref()))?),
                None => None,
            };
            result.push(Arc::new(Tenant {
                id: tenant.tenant_id,
                ingress_hash: tenant.ingress_token_sha256,
                authority: crate::authority::Authority::new(
                    &tenant.studio_url,
                    &tenant.studio_ca_pem,
                    authority_token,
                )?,
                billing,
                completions,
                connections,
                capacity: previous.map_or_else(
                    || Arc::new(tokio::sync::Semaphore::new(4)),
                    |p| p.capacity.clone(),
                ),
                rate: previous.map(|p| p.rate.clone()).unwrap_or_default(),
            }));
        }
        Ok(result)
    }
}
pub(crate) fn client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .build()?)
}
pub(crate) fn private_file(path: &Path, max: u64) -> anyhow::Result<Zeroizing<String>> {
    use std::{
        io::Read,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };
    ensure!(path.is_absolute(), "private file path must be absolute");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0 && meta.len() <= max,
        "unsafe private file"
    );
    let mut value = Zeroizing::new(String::new());
    file.take(max + 1).read_to_string(&mut value)?;
    ensure!(value.len() as u64 <= max, "private file too large");
    Ok(value)
}

pub(crate) enum CredentialSource {
    Federated(Arc<Federation>),
    Google(Arc<crate::google::Source>),
    Selected(crate::contract::ProviderCredential),
    #[cfg(test)]
    Fixed,
}
impl CredentialSource {
    pub async fn resolve(
        &self,
        rejected: Option<&str>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> anyhow::Result<Zeroizing<String>> {
        match self {
            Self::Selected(value) => {
                ensure!(rejected.is_none(), "selected provider rejected credential");
                Ok(Zeroizing::new(value.0.clone()))
            }
            Self::Google(source) => source.resolve(cancel).await,
            Self::Federated(source) => Ok(Zeroizing::new(
                source.resolve(rejected, cancel).await?.bearer().to_owned(),
            )),
            #[cfg(test)]
            Self::Fixed => Ok(Zeroizing::new("test-provider-token".to_owned())),
        }
    }
}
