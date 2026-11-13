//! What a configuration says, checked, and the tenants the broker runs from it.
//!
//! Validation is pure: it reads the configuration and the authority files it names, and
//! returns the bindings of the valid entries and the entries it leaves out. It creates no
//! directory, starts no task, builds no client and shares nothing with the running
//! broker. [`Tenant::start`] turns a binding into the running tenant, taking its limits
//! and outboxes from the broker's [`Runtime`].
use crate::reload::Runtime;
use anyhow::ensure;
use serde::Deserialize;
use serde_json::Value;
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
/// The file's shape and its header are checked as a whole; each tenant entry is read
/// and checked on its own.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) google_subject: String,
    pub(crate) google_email: String,
    pub(crate) tenants: Vec<Value>,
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

/// The authority files a configuration names, as read: each file's content, or why it
/// could not be read.
pub(crate) type Authorities = BTreeMap<PathBuf, Result<Zeroizing<String>, String>>;

/// The content of the authority file at `path`, from what was read.
pub(crate) fn authority<'a>(authorities: &'a Authorities, path: &Path) -> anyhow::Result<&'a str> {
    match authorities.get(path) {
        Some(Ok(token)) => Ok(token.as_str()),
        Some(Err(reason)) => anyhow::bail!("authority file: {reason}"),
        None => anyhow::bail!("authority file not read"),
    }
}

/// What a configuration says about one tenant, checked. Two equal bindings run as one
/// tenant: a reload keeps the running tenant when its binding is unchanged.
#[derive(PartialEq)]
pub(crate) struct Binding {
    pub id: String,
    ingress_hash: String,
    studio: crate::authority::Binding,
    connections: Vec<ConnectionBinding>,
    billing: Option<crate::billing::Binding>,
    completions: Option<PathBuf>,
}
#[derive(PartialEq)]
struct ConnectionBinding {
    platform_funded: bool,
    id: Uuid,
    revision: u64,
    route: &'static str,
    models: Vec<String>,
    endpoint: String,
    source: SourceBinding,
}
#[derive(PartialEq)]
enum SourceBinding {
    /// Exchanges a Google identity; `impersonate` names a customer's own identity.
    Federated {
        config: FederationConfig,
        impersonate: Option<String>,
    },
    Google {
        email: String,
    },
}

/// An entry the loader left out, and the rule it failed. Never a value from the file
/// besides the tenant id.
pub(crate) struct Skipped {
    /// The tenant id, or `#<position>` when the entry has no readable id.
    pub entry: String,
    pub rule: String,
}

/// The tenants a configuration enrolls, and the entries it leaves out.
pub(crate) struct Validated {
    pub bindings: Vec<Binding>,
    pub skipped: Vec<Skipped>,
}

impl Config {
    /// Parses a configuration. The error names the kind and the place of the fault, never
    /// a value from the file: the reason is logged when the broker refuses the file.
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
    /// Every authority file the entries name, read from each entry as far as it can be.
    pub(crate) fn authority_files(&self) -> BTreeSet<PathBuf> {
        self.tenants
            .iter()
            .flat_map(|entry| {
                [
                    entry.get("studio_authority_file"),
                    entry
                        .get("billing")
                        .and_then(|billing| billing.get("authority_file")),
                ]
            })
            .filter_map(|file| file.and_then(Value::as_str).map(PathBuf::from))
            .collect()
    }
    /// Checks the configuration against the authority files already read. A fault in the
    /// file as a whole (its bound or its header) refuses it. Otherwise every valid entry is
    /// enrolled and every entry involved in a failure is left out: an entry that fails
    /// its own rules alone, and every entry of a conflict between entries, so the result
    /// never depends on order. Pure: nothing is opened, created or started.
    pub(crate) fn validate(self, authorities: &Authorities) -> anyhow::Result<Validated> {
        ensure!(self.tenants.len() <= 1000, "invalid tenant capacity");
        ensure!(
            (15..=30).contains(&self.google_subject.len())
                && self.google_subject.bytes().all(|c| c.is_ascii_digit())
                && self.google_email.ends_with(".iam.gserviceaccount.com"),
            "invalid platform identity"
        );
        let conflicts = conflicts(&self.tenants, authorities);
        let mut validated = Validated {
            bindings: Vec::new(),
            skipped: Vec::new(),
        };
        for (index, (entry, conflict)) in self.tenants.iter().zip(conflicts).enumerate() {
            let checked = match conflict {
                Some(rule) => Err(anyhow::anyhow!(rule)),
                None => TenantConfig::deserialize(entry)
                    .map_err(|_| anyhow::anyhow!("invalid tenant entry"))
                    .and_then(|tenant| self.tenant(tenant, authorities)),
            };
            match checked {
                Ok(binding) => validated.bindings.push(binding),
                Err(error) => validated.skipped.push(Skipped {
                    entry: text(entry, "tenant_id")
                        .map_or_else(|| format!("#{index}"), str::to_owned),
                    rule: format!("{error:#}"),
                }),
            }
        }
        Ok(validated)
    }
    /// The rules of one entry on its own, and against the header.
    fn tenant(&self, tenant: TenantConfig, authorities: &Authorities) -> anyhow::Result<Binding> {
        ensure!(
            tenant.ingress_token_sha256.len() == 64
                && tenant
                    .ingress_token_sha256
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit()),
            "invalid ingress digest"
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
                        Owner::Tenant(owner) => ensure!(
                            owner == &tenant.tenant_id && !same_identity,
                            "customer requires dedicated identity"
                        ),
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
                    let impersonate = (!same_identity).then(|| federation.google_email.clone());
                    (
                        route,
                        endpoint.to_owned(),
                        SourceBinding::Federated {
                            config: federation,
                            impersonate,
                        },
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
                        SourceBinding::Google {
                            email: self.google_email.clone(),
                        },
                    )
                }
                _ => anyhow::bail!("exactly one model credential source is required"),
            };
            connections.push(ConnectionBinding {
                platform_funded,
                id: connection.id,
                revision: connection.revision,
                route,
                models: connection.models,
                endpoint,
                source,
            });
        }
        let studio = crate::authority::Binding::new(
            &tenant.studio_url,
            &tenant.studio_ca_pem,
            authority(authorities, &tenant.studio_authority_file)?,
        )?;
        let billing = tenant
            .billing
            .map(|billing| billing.validate(authorities))
            .transpose()?;
        let completions = crate::completions::directory(
            &tenant.tenant_id,
            billing.as_ref().map(|billing| &*billing.outbox_dir),
        );
        ensure!(
            completions.as_deref().is_none_or(Path::is_absolute),
            "outbox directory must be absolute"
        );
        Ok(Binding {
            id: tenant.tenant_id,
            ingress_hash: tenant.ingress_token_sha256,
            studio,
            connections,
            billing,
            completions,
        })
    }
}

/// The string at `key` of a raw entry, if it has one.
fn text<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry.get(key).and_then(Value::as_str)
}

/// For each declared entry, the rule between entries it breaks, if any. The keys are read
/// from every entry as far as they can be, including entries that fail their own rules,
/// so a malformed entry cannot hide the collision that makes its partner unsafe. Every
/// entry of a conflict is marked.
fn conflicts(entries: &[Value], authorities: &Authorities) -> Vec<Option<&'static str>> {
    fn groups<K: Ord>(keys: impl Iterator<Item = (K, usize)>) -> BTreeMap<K, Vec<usize>> {
        let mut groups = BTreeMap::<K, Vec<usize>>::new();
        for (key, index) in keys {
            groups.entry(key).or_default().push(index);
        }
        groups
    }
    let mut marked = vec![None; entries.len()];
    let mut mark = |indices: &[usize], rule| {
        for &index in indices {
            marked[index].get_or_insert(rule);
        }
    };
    let keyed = |key: &'static str| {
        groups(
            entries
                .iter()
                .enumerate()
                .filter_map(move |(index, entry)| text(entry, key).map(|value| (value, index))),
        )
    };
    for indices in keyed("tenant_id").values().filter(|i| i.len() > 1) {
        mark(indices, "duplicate tenant");
    }
    let ingress = keyed("ingress_token_sha256");
    for indices in ingress.values().filter(|i| i.len() > 1) {
        mark(indices, "shared ingress credential");
    }
    let authority_hashes = groups(entries.iter().enumerate().filter_map(|(index, entry)| {
        let file = text(entry, "studio_authority_file")?;
        let token = authorities.get(Path::new(file))?.as_ref().ok()?;
        Some((hex::encode(Sha256::digest(token.trim().as_bytes())), index))
    }));
    for (hash, indices) in &authority_hashes {
        if let Some(holders) = ingress.get(hash.as_str()) {
            mark(indices, "authority credential overlaps ingress credential");
            mark(holders, "authority credential overlaps ingress credential");
        }
        if indices.len() > 1 {
            mark(indices, "authority credential shared across tenants");
        }
    }
    // A customer's own Google identity belongs to one tenant: entries of two tenants (or
    // of an entry without a readable id) that name one are all left out.
    let subjects = groups(entries.iter().enumerate().flat_map(|(index, entry)| {
        entry
            .get("connections")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|connection| connection.get("verified") == Some(&Value::Bool(true)))
            .filter_map(|connection| connection.get("federation"))
            .filter(|federation| {
                federation
                    .get("owner")
                    .and_then(|owner| text(owner, "kind"))
                    == Some("tenant")
            })
            .filter_map(move |federation| text(federation, "google_subject").map(|s| (s, index)))
    }));
    for indices in subjects.values() {
        let owners: BTreeSet<_> = indices
            .iter()
            .map(|&index| text(&entries[index], "tenant_id").ok_or(index))
            .collect();
        if owners.len() > 1 {
            mark(indices, "customer identity shared across tenants");
        }
    }
    // One directory holds one kind of receipt: billing receipts are archived, completion
    // receipts removed.
    #[derive(Default)]
    struct Directory {
        archive: bool,
        remove: bool,
        entries: Vec<usize>,
    }
    let mut directories = BTreeMap::<PathBuf, Directory>::new();
    for (index, entry) in entries.iter().enumerate() {
        let billing = entry
            .get("billing")
            .and_then(|billing| text(billing, "outbox_dir"))
            .map(Path::new);
        if let Some(dir) = billing {
            let directory = directories.entry(dir.to_path_buf()).or_default();
            directory.archive = true;
            directory.entries.push(index);
        }
        if let Some(dir) =
            text(entry, "tenant_id").and_then(|id| crate::completions::directory(id, billing))
        {
            let directory = directories.entry(dir).or_default();
            directory.remove = true;
            directory.entries.push(index);
        }
    }
    for directory in directories.values() {
        if directory.archive && directory.remove {
            mark(
                &directory.entries,
                "outbox directory holds two kinds of receipts",
            );
        }
    }
    marked
}

/// One configuration as loaded: what was read, the binding of each tenant by id, the
/// running tenants and the entries left out. A reload replaces the whole table; a call
/// in progress keeps its own tenant.
#[derive(Default)]
pub(crate) struct Table {
    pub inputs: crate::reload::Inputs,
    pub bindings: BTreeMap<String, Binding>,
    pub tenants: Vec<Arc<Tenant>>,
    pub skipped: Vec<Skipped>,
}

/// A tenant's concurrency and rate window. They belong to the tenant id for the life of
/// the broker, whatever its binding.
pub(crate) struct Limits {
    pub capacity: Arc<tokio::sync::Semaphore>,
    pub rate: tokio::sync::Mutex<Vec<tokio::time::Instant>>,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            capacity: Arc::new(tokio::sync::Semaphore::new(4)),
            rate: Default::default(),
        }
    }
}

pub(crate) struct Tenant {
    pub billing: Option<Arc<crate::billing::Billing>>,
    /// Where completion receipts wait for Studio; `None` when the tenant has no directory.
    pub completions: Option<Arc<crate::outbox::Outbox>>,
    pub id: String,
    pub ingress_hash: String,
    pub authority: crate::authority::Authority,
    pub connections: Vec<Connection>,
    pub limits: Arc<Limits>,
}
impl Tenant {
    /// Runs `binding`: new clients and credential sources, with the limits and outboxes
    /// the broker already holds for its id and directories.
    pub(crate) fn start(binding: &Binding, runtime: &Runtime) -> anyhow::Result<Self> {
        Ok(Self {
            billing: binding
                .billing
                .as_ref()
                .map(|billing| crate::billing::Billing::start(billing, &runtime.outboxes))
                .transpose()?,
            completions: binding
                .completions
                .as_deref()
                .map(|dir| runtime.outboxes.get(dir, crate::outbox::Settled::Remove))
                .transpose()?,
            id: binding.id.clone(),
            ingress_hash: binding.ingress_hash.clone(),
            authority: crate::authority::Authority::new(&binding.studio)?,
            connections: binding
                .connections
                .iter()
                .map(|connection| Connection::start(connection, &binding.id))
                .collect::<anyhow::Result<_>>()?,
            limits: runtime.limits(&binding.id),
        })
    }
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
impl Connection {
    fn start(binding: &ConnectionBinding, tenant_id: &str) -> anyhow::Result<Self> {
        let source = match &binding.source {
            SourceBinding::Federated {
                config,
                impersonate,
            } => CredentialSource::Federated(Arc::new(Federation::new(
                config.clone(),
                tenant_id,
                Arc::new(crate::identity::GoogleIdentity::new(impersonate.clone())?),
            )?)),
            SourceBinding::Google { email } => {
                CredentialSource::Google(Arc::new(crate::google::Source::new(email.clone())?))
            }
        };
        Ok(Self {
            platform_funded: binding.platform_funded,
            id: binding.id,
            revision: binding.revision,
            route: binding.route,
            models: binding.models.clone(),
            source: Arc::new(source),
            endpoint: binding.endpoint.clone(),
        })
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
