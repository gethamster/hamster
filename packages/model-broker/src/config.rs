//! What a configuration says, checked, and the tenants the broker runs from it.
//!
//! Validation is pure: it reads only what it is given (the configuration, the authority
//! files it names as already read, and the completion outbox root) and returns the
//! bindings of the valid entries and the entries it leaves out. It creates no directory,
//! starts no task, builds no client and shares nothing with the running broker.
//! [`Tenant::start`] turns a binding into the running tenant, taking its limits and
//! outboxes from the broker's [`Runtime`].
use crate::{
    contract::Route,
    outbox::{Outbox, Settled},
    reload::Runtime,
};
use anyhow::ensure;
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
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
    #[serde(default)]
    google_subject: String,
    #[serde(default)]
    google_email: String,
    tenants: Vec<Value>,
    /// Local installations may reach literal loopback model servers. Hosted configs
    /// leave this off; tenant entries and Studio claims cannot widen it.
    #[serde(default)]
    allow_loopback_endpoints: bool,
    /// Lower one tenant's [`Share`] for every tenant; left out, the built-in numbers hold.
    calls_at_once: Option<usize>,
    calls_per_minute: Option<usize>,
    /// What the rules between entries read from each entry, read once at parse.
    #[serde(skip)]
    keys: Vec<EntryKeys>,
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
    pub bedrock: Option<crate::bedrock::Config>,
    #[serde(default)]
    pub openrouter: bool,
    pub endpoint: Option<crate::endpoints::Config>,
    pub models: Vec<String>,
}

/// The fields of an entry that the rules between entries read, under the names of
/// [`TenantConfig`], [`ConnectionConfig`] and their parts. Every field is read as far as
/// it can be: a missing or malformed field is empty, never an error, so an entry that
/// fails its own rules still shows the collisions it takes part in.
#[derive(Default, Deserialize)]
#[serde(default)]
struct EntryKeys {
    #[serde(deserialize_with = "lenient")]
    tenant_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    ingress_token_sha256: Option<String>,
    #[serde(deserialize_with = "lenient")]
    studio_authority_file: Option<PathBuf>,
    #[serde(deserialize_with = "lenient")]
    billing: Option<BillingKeys>,
    #[serde(deserialize_with = "lenient_list")]
    connections: Vec<ConnectionKeys>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct BillingKeys {
    #[serde(deserialize_with = "lenient")]
    authority_file: Option<PathBuf>,
    #[serde(deserialize_with = "lenient")]
    outbox_dir: Option<PathBuf>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct ConnectionKeys {
    #[serde(deserialize_with = "lenient")]
    openrouter: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    verified: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    federation: Option<FederationKeys>,
    #[serde(deserialize_with = "lenient")]
    endpoint: Option<EndpointKeys>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct EndpointKeys {
    #[serde(deserialize_with = "lenient")]
    api_key_file: Option<PathBuf>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct FederationKeys {
    #[serde(deserialize_with = "lenient")]
    owner: Option<Owner>,
    #[serde(deserialize_with = "lenient")]
    google_subject: Option<String>,
}
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}
fn lenient_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect(),
        _ => Vec::new(),
    })
}
fn inference_directory(tenant: &str, root: &Path) -> PathBuf {
    root.join("inference")
        .join(format!("{:x}", Sha256::digest(tenant.as_bytes())))
}
impl EntryKeys {
    fn of(entry: &Value) -> Self {
        Self::deserialize(entry).unwrap_or_default()
    }
    /// The SHA-256 of the entry's trimmed authority token, when its file was read.
    fn authority_hash(&self, authorities: &Authorities) -> Option<String> {
        let file = self.studio_authority_file.as_ref()?;
        let token = authorities.get(file)?.as_ref().ok()?;
        Some(hex::encode(Sha256::digest(token.trim().as_bytes())))
    }
    /// The customers' own Google identities the entry's connections name.
    fn customer_subjects(&self) -> impl Iterator<Item = &str> {
        self.connections.iter().filter_map(|connection| {
            let federation = connection.federation.as_ref()?;
            customer_identity(connection.verified?, federation.owner.as_ref()?)?;
            federation.google_subject.as_deref()
        })
    }
    /// The outbox directories the entry names, each with its kind of receipt, in their
    /// lexical normal form, so that a path spelled another way still meets its partner.
    fn outboxes(&self, root: Option<&Path>) -> Vec<(PathBuf, Settled)> {
        let billing = self
            .billing
            .as_ref()
            .and_then(|billing| billing.outbox_dir.as_deref());
        let completions = self
            .tenant_id
            .as_deref()
            .and_then(|id| crate::completions::directory(id, billing, root));
        let decisions = self
            .tenant_id
            .as_deref()
            .and_then(|id| crate::decisions::directory(id, billing, root));
        let shared = self
            .tenant_id
            .as_deref()
            .zip(root)
            .filter(|_| {
                billing.is_none() && self.connections.iter().any(|c| c.openrouter == Some(true))
            })
            .map(|(id, root)| inference_directory(id, root));
        billing
            .or(shared.as_deref())
            .map(|dir| (normal_form(dir), Settled::Archive))
            .into_iter()
            .chain(completions.map(|dir| (normal_form(&dir), Settled::Remove)))
            .chain(decisions.map(|dir| (normal_form(&dir), Settled::Remove)))
            .collect()
    }
}

/// `path` without `.` components, repeated or trailing separators, and with each `..`
/// taken against the component before it, as written: no symlink is read.
fn normal_form(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            component => normal.push(component),
        }
    }
    normal
}

/// An absolute path written in its normal form: the only form an outbox directory may
/// take, so that one directory has one spelling in a configuration.
pub(crate) fn is_normal_directory(path: &Path) -> bool {
    path.is_absolute() && normal_form(path).as_os_str() == path.as_os_str()
}

/// The form an ingress digest is compared in between entries: a digest in another case
/// or with surrounding space is the same credential, though only the lower-case form
/// loads.
fn ingress_key(digest: &str) -> String {
    digest.trim().to_ascii_lowercase()
}

/// An id or address as a log line or a reason may show it: escaped, so a line break or a
/// quote in the configuration cannot forge a line, and at most 64 characters of it.
pub(crate) fn label(id: &str) -> String {
    let mut label: String = id.chars().take(64).flat_map(char::escape_debug).collect();
    if id.chars().nth(64).is_some() {
        label.push('…');
    }
    label
}

/// The tenant whose own Google identity a connection uses: set for a verified connection
/// owned by a customer, `None` for a platform connection.
fn customer_identity(verified: bool, owner: &Owner) -> Option<&str> {
    match owner {
        Owner::Tenant(tenant) if verified => Some(tenant),
        _ => None,
    }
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
    pub ingress_hash: String,
    pub studio: crate::authority::Binding,
    pub connections: Vec<ConnectionBinding>,
    pub allow_loopback_endpoints: bool,
    pub share: Share,
    pub billing: Option<crate::billing::Binding>,
    pub shared_billing_dir: Option<PathBuf>,
    pub completions: Option<PathBuf>,
    /// Where decision-call billing receipts wait (`decisions::directory`).
    pub decisions: Option<PathBuf>,
}
#[derive(PartialEq)]
pub(crate) struct ConnectionBinding {
    pub platform_funded: bool,
    pub id: Uuid,
    pub revision: u64,
    pub route: Route,
    pub models: Vec<String>,
    pub endpoint: String,
    pub source: SourceBinding,
}
#[derive(PartialEq)]
pub(crate) enum SourceBinding {
    OpenRouter,
    Endpoint {
        key: Zeroizing<String>,
        allow_loopback: bool,
    },
    /// Exchanges a Google identity; `impersonate` names a customer's own identity.
    Federated {
        config: FederationConfig,
        impersonate: Option<String>,
    },
    Google {
        email: String,
    },
    Bedrock(crate::bedrock::Config),
    #[cfg(test)]
    Fixed,
}

/// An entry the loader left out, and the rule it failed. Never a value from the file
/// besides the tenant id, as a [`label`].
pub(crate) struct Skipped {
    /// The tenant id's label, or `#<position>` when the entry has no readable id.
    pub entry: String,
    pub rule: String,
}

/// The tenants a configuration enrolls, and the entries it leaves out.
pub(crate) struct Validated {
    pub bindings: Vec<Binding>,
    pub skipped: Vec<Skipped>,
}

impl Config {
    /// Parses a configuration from its bytes; bytes that are not UTF-8 are malformed JSON.
    /// The error names the kind and the place of the fault, never a value from the file:
    /// the reason is logged when the broker refuses the file.
    pub(crate) fn parse(raw: &[u8]) -> anyhow::Result<Self> {
        let mut config: Self = serde_json::from_slice(raw).map_err(|error| {
            anyhow::anyhow!(
                "invalid broker configuration: {:?} error at line {} column {}",
                error.classify(),
                error.line(),
                error.column()
            )
        })?;
        config.keys = config.tenants.iter().map(EntryKeys::of).collect();
        Ok(config)
    }
    /// Every authority file the entries name, read from each entry as far as it can be.
    pub(crate) fn authority_files(&self) -> BTreeSet<PathBuf> {
        self.keys
            .iter()
            .flat_map(|keys| {
                [
                    keys.studio_authority_file.clone(),
                    keys.billing
                        .as_ref()
                        .and_then(|billing| billing.authority_file.clone()),
                ]
                .into_iter()
                .chain(keys.connections.iter().map(|connection| {
                    connection
                        .endpoint
                        .as_ref()
                        .and_then(|endpoint| endpoint.api_key_file.clone())
                }))
            })
            .flatten()
            .collect()
    }
    /// Checks the configuration against the authority files already read, with `root`
    /// as the completion outbox root. A fault in the file as a whole (its bound or its
    /// header) refuses it. Otherwise every valid entry is enrolled and every entry
    /// involved in a failure is left out: an entry that fails its own rules alone, and
    /// every entry of a conflict between entries, so the result never depends on order.
    pub(crate) fn validate(
        self,
        authorities: &Authorities,
        root: Option<&Path>,
    ) -> anyhow::Result<Validated> {
        ensure!(self.tenants.len() <= 1000, "invalid tenant capacity");
        ensure!(
            (self.google_subject.is_empty() && self.google_email.is_empty())
                || ((15..=30).contains(&self.google_subject.len())
                    && self.google_subject.bytes().all(|c| c.is_ascii_digit())
                    && self.google_email.ends_with(".iam.gserviceaccount.com")),
            "invalid platform identity"
        );
        self.share()?;
        let conflicts = conflicts(&self.keys, authorities, root);
        let mut validated = Validated {
            bindings: Vec::new(),
            skipped: Vec::new(),
        };
        for (index, ((entry, keys), conflict)) in self
            .tenants
            .iter()
            .zip(&self.keys)
            .zip(conflicts)
            .enumerate()
        {
            let checked = match conflict {
                Some(rule) => Err(anyhow::anyhow!(rule)),
                None => TenantConfig::deserialize(entry)
                    .map_err(|_| anyhow::anyhow!("invalid tenant entry"))
                    .and_then(|tenant| self.tenant(tenant, authorities, root)),
            };
            match checked {
                Ok(binding) => validated.bindings.push(binding),
                Err(error) => validated.skipped.push(Skipped {
                    entry: keys
                        .tenant_id
                        .as_deref()
                        .map_or_else(|| format!("#{index}"), label),
                    rule: format!("{error:#}"),
                }),
            }
        }
        Ok(validated)
    }
    /// The share of each tenant. The file may lower the built-in numbers, not raise them:
    /// they are what a broker was measured to carry.
    fn share(&self) -> anyhow::Result<Share> {
        let share = Share {
            at_once: self.calls_at_once.unwrap_or(CALLS_AT_ONCE),
            per_minute: self.calls_per_minute.unwrap_or(CALLS_PER_MINUTE),
        };
        ensure!(
            (1..=CALLS_AT_ONCE).contains(&share.at_once)
                && (1..=CALLS_PER_MINUTE).contains(&share.per_minute),
            "invalid share of a tenant"
        );
        Ok(share)
    }
    /// The rules of one entry on its own, and against the header.
    fn tenant(
        &self,
        tenant: TenantConfig,
        authorities: &Authorities,
        root: Option<&Path>,
    ) -> anyhow::Result<Binding> {
        ensure!(
            tenant.ingress_token_sha256.len() == 64
                && tenant
                    .ingress_token_sha256
                    .bytes()
                    .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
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
                !connection.id.is_nil() && connection.revision > 0,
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
            if connection.openrouter {
                ensure!(
                    connection.federation.is_none()
                        && connection.google.is_none()
                        && connection.bedrock.is_none()
                        && connection.endpoint.is_none()
                        && connection.models == ["particle-ai/particle-1"],
                    "invalid platform OpenRouter binding"
                );
            }
            // Each source says here who pays for its calls: `true` is the platform.
            let (route, endpoint, platform_funded, source) = match (
                connection.federation,
                connection.google,
                connection.bedrock,
                connection.endpoint,
            ) {
                (None, None, None, None) if connection.openrouter => (
                    Route::OpenRouter,
                    crate::proxy::OPENROUTER.to_owned(),
                    true,
                    SourceBinding::OpenRouter,
                ),
                (None, None, Some(bedrock), None) => {
                    let endpoint = bedrock.endpoint()?;
                    (
                        Route::Anthropic,
                        endpoint,
                        true,
                        SourceBinding::Bedrock(bedrock),
                    )
                }
                (Some(federation), None, None, None) => {
                    ensure!(
                        !self.google_subject.is_empty(),
                        "Google platform identity required for federation"
                    );
                    federation.validate_for(&tenant.tenant_id)?;
                    let same_identity = federation.google_subject == self.google_subject
                        && federation.google_email == self.google_email;
                    match customer_identity(connection.verified, &federation.owner) {
                        None => ensure!(same_identity, "platform connection identity mismatch"),
                        Some(owner) => ensure!(
                            owner == tenant.tenant_id && !same_identity,
                            "customer requires dedicated identity"
                        ),
                    }
                    let (route, endpoint) = match federation.provider {
                        system_model_federation::Provider::OpenAi { .. } => (
                            Route::OpenAiResponses,
                            "https://api.openai.com/v1/responses",
                        ),
                        system_model_federation::Provider::Anthropic { .. } => {
                            (Route::Anthropic, "https://api.anthropic.com/v1/messages")
                        }
                    };
                    let platform_funded = match federation.owner {
                        Owner::Platform => true,
                        Owner::Tenant(_) => false,
                    };
                    let impersonate = (!same_identity).then(|| federation.google_email.clone());
                    (
                        route,
                        endpoint.to_owned(),
                        platform_funded,
                        SourceBinding::Federated {
                            config: federation,
                            impersonate,
                        },
                    )
                }
                (None, Some(google), None, None) => {
                    ensure!(
                        !self.google_email.is_empty(),
                        "Google platform identity required for Vertex"
                    );
                    let endpoint = google.endpoint(&self.google_email)?;
                    for model in &connection.models {
                        crate::google::validate_model(model)?;
                    }
                    (
                        Route::Google,
                        endpoint,
                        true,
                        SourceBinding::Google {
                            email: self.google_email.clone(),
                        },
                    )
                }
                (None, None, None, Some(endpoint)) => {
                    let route = endpoint.transport.route();
                    let target = crate::endpoints::target(
                        &endpoint.base_url,
                        route.as_str(),
                        self.allow_loopback_endpoints,
                    )?;
                    let key = authority(authorities, &endpoint.api_key_file)?.trim();
                    ensure!(
                        !key.is_empty()
                            && key.len() <= 8192
                            && key.bytes().all(|b| b.is_ascii_graphic()),
                        "invalid endpoint credential"
                    );
                    (
                        route,
                        target,
                        false,
                        SourceBinding::Endpoint {
                            key: Zeroizing::new(key.to_owned()),
                            allow_loopback: self.allow_loopback_endpoints,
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
        let shared_billing_dir = if billing.is_none()
            && connections
                .iter()
                .any(|c| matches!(c.source, SourceBinding::OpenRouter))
        {
            let directory = inference_directory(
                &tenant.tenant_id,
                root.ok_or_else(|| anyhow::anyhow!("inference receipts need a durable outbox"))?,
            );
            ensure!(
                is_normal_directory(&directory),
                "invalid inference directory"
            );
            Some(directory)
        } else {
            None
        };
        let completions = crate::completions::directory(
            &tenant.tenant_id,
            billing.as_ref().map(|billing| &*billing.outbox_dir),
            root,
        );
        let decisions = crate::decisions::directory(
            &tenant.tenant_id,
            billing.as_ref().map(|billing| &*billing.outbox_dir),
            root,
        );
        ensure!(
            completions.as_deref().is_none_or(is_normal_directory)
                && decisions.as_deref().is_none_or(is_normal_directory),
            "outbox directory must be an absolute path in normal form"
        );
        Ok(Binding {
            id: tenant.tenant_id,
            ingress_hash: tenant.ingress_token_sha256,
            studio,
            connections,
            allow_loopback_endpoints: self.allow_loopback_endpoints,
            share: self.share()?,
            billing,
            shared_billing_dir,
            completions,
            decisions,
        })
    }
}

/// For each declared entry, the rule between entries it breaks, if any. Every entry of a
/// conflict is marked, so the result never depends on order.
fn conflicts(
    keys: &[EntryKeys],
    authorities: &Authorities,
    root: Option<&Path>,
) -> Vec<Option<&'static str>> {
    let mut marked = vec![None; keys.len()];
    let entries = || keys.iter().enumerate();
    shared(
        &mut marked,
        "duplicate tenant",
        entries().filter_map(|(index, keys)| Some((keys.tenant_id.as_deref()?, index, index))),
    );
    shared(
        &mut marked,
        "shared ingress credential",
        entries().filter_map(|(index, keys)| {
            Some((
                ingress_key(keys.ingress_token_sha256.as_deref()?),
                index,
                index,
            ))
        }),
    );
    let authority: Vec<_> = keys
        .iter()
        .map(|keys| keys.authority_hash(authorities))
        .collect();
    shared(
        &mut marked,
        "authority credential shared across tenants",
        authority
            .iter()
            .enumerate()
            .filter_map(|(index, hash)| Some((hash.as_deref()?, index, index))),
    );
    // An authority whose hash is an entry's ingress digest: that entry's Studio would know
    // the other entry's ingress credential. Both are left out.
    let mut ingress = BTreeMap::<String, Vec<usize>>::new();
    for (index, keys) in entries() {
        if let Some(digest) = keys.ingress_token_sha256.as_deref() {
            ingress.entry(ingress_key(digest)).or_default().push(index);
        }
    }
    for (index, hash) in authority.iter().enumerate() {
        if let Some(holders) = hash.as_deref().and_then(|hash| ingress.get(hash)) {
            for &entry in holders.iter().chain([&index]) {
                marked[entry].get_or_insert("authority credential overlaps ingress credential");
            }
        }
    }
    // A customer's own Google identity belongs to one tenant (an entry without a readable
    // id counts as its own owner).
    shared(
        &mut marked,
        "customer identity shared across tenants",
        entries().flat_map(|(index, keys)| {
            let owner = keys.tenant_id.as_deref().ok_or(index);
            keys.customer_subjects()
                .map(move |subject| (subject, owner, index))
        }),
    );
    // An outbox directory has one owner: one entry, for one kind of receipt.
    shared(
        &mut marked,
        "outbox directory named twice",
        entries().flat_map(|(index, keys)| {
            keys.outboxes(root)
                .into_iter()
                .map(move |(dir, kind)| (dir, (index, kind), index))
        }),
    );
    marked
}

/// Marks every entry of each key that more than one owner names, with `rule`.
fn shared<K: Ord, O: Ord>(
    marked: &mut [Option<&'static str>],
    rule: &'static str,
    items: impl IntoIterator<Item = (K, O, usize)>,
) {
    let mut groups = BTreeMap::<K, (BTreeSet<O>, Vec<usize>)>::new();
    for (key, owner, index) in items {
        let (owners, entries) = groups.entry(key).or_default();
        owners.insert(owner);
        entries.push(index);
    }
    for (owners, entries) in groups.values() {
        if owners.len() > 1 {
            for &index in entries {
                marked[index].get_or_insert(rule);
            }
        }
    }
}

/// One configuration as loaded: what was read, the running tenants and the entries left
/// out. A reload replaces the whole table; a call in progress keeps its own tenant.
pub(crate) struct Table {
    pub inputs: crate::reload::Inputs,
    pub tenants: Vec<Arc<Tenant>>,
    pub skipped: Vec<Skipped>,
}

/// How many calls one tenant may run at once, unless the configuration says less.
pub(crate) const CALLS_AT_ONCE: usize = 50;
/// How many calls one tenant may start in a minute, unless the configuration says less.
pub(crate) const CALLS_PER_MINUTE: usize = 1_000;

/// How much of the broker one tenant may use, across routes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Share {
    pub at_once: usize,
    pub per_minute: usize,
}
impl Default for Share {
    fn default() -> Self {
        Self {
            at_once: CALLS_AT_ONCE,
            per_minute: CALLS_PER_MINUTE,
        }
    }
}

/// What a tenant uses of its [`Share`]. It belongs to the tenant id for the life of the
/// broker, whatever its binding, so a lowered share also counts the calls already running.
#[derive(Debug, Default)]
pub(crate) struct Limits(Mutex<Usage>);
#[derive(Debug, Default)]
struct Usage {
    running: usize,
    /// How many of them hold credit.
    holding: usize,
    started: Vec<tokio::time::Instant>,
}
impl Limits {
    /// Takes a place for one call, or names the part of the share that is used up.
    pub(crate) fn enter(self: &Arc<Self>, share: Share) -> Result<Place, &'static str> {
        let now = tokio::time::Instant::now();
        let mut usage = self.usage();
        if usage.running >= share.at_once {
            return Err("concurrent");
        }
        usage
            .started
            .retain(|at| now.duration_since(*at) < std::time::Duration::from_secs(60));
        if usage.started.len() >= share.per_minute {
            return Err("per_minute");
        }
        usage.started.push(now);
        usage.running += 1;
        Ok(Place {
            limits: self.clone(),
            holds: false,
        })
    }
    /// Whether a running call holds credit.
    pub(crate) fn holding(&self) -> bool {
        self.usage().holding > 0
    }
    fn usage(&self) -> MutexGuard<'_, Usage> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
/// The place of one running call; dropped, it is free again.
#[derive(Debug)]
pub(crate) struct Place {
    limits: Arc<Limits>,
    holds: bool,
}
impl Place {
    /// The call now holds credit until it ends.
    pub(crate) fn hold(&mut self) {
        if !self.holds {
            self.holds = true;
            self.limits.usage().holding += 1;
        }
    }
}
impl Drop for Place {
    fn drop(&mut self) {
        let mut usage = self.limits.usage();
        usage.running -= 1;
        usage.holding -= usize::from(self.holds);
    }
}

/// A running tenant: its binding, and what runs from it.
pub(crate) struct Tenant {
    pub binding: Binding,
    pub authority: crate::authority::Authority,
    /// The started credential source of each of `binding.connections`, in order.
    pub sources: Vec<Arc<CredentialSource>>,
    pub billing: Option<Arc<crate::billing::Billing>>,
    /// Where completion receipts wait for Studio; `None` when the tenant has no directory.
    pub completions: Option<Arc<Outbox>>,
    /// Where decision-call billing receipts wait; `None` when the tenant has no directory.
    pub decisions: Option<Arc<Outbox>>,
    pub limits: Arc<Limits>,
}
impl Tenant {
    /// Sharing the session authority for OpenRouter must not change legacy Bedrock billing.
    pub fn billing_enabled(&self, route: Route) -> bool {
        match route {
            Route::OpenRouter => true,
            Route::Tuara
            | Route::OpenAiChat
            | Route::OpenAiResponses
            | Route::Anthropic
            | Route::Google => self.binding.shared_billing_dir.is_none(),
        }
    }
    /// Runs `binding`: new clients and credential sources, with the limits and outboxes
    /// the broker holds for its id and directories.
    pub(crate) fn start(binding: Binding, runtime: &Runtime) -> anyhow::Result<Self> {
        // On an install's own OpenRouter key the operator pays OpenRouter, so its calls need
        // no billing authority. A tenant with billing of its own never runs on that key.
        let unbilled = binding
            .connections
            .iter()
            .any(|connection| matches!(connection.source, SourceBinding::OpenRouter))
            && !crate::decisions::model_key()?.1;
        ensure!(
            !unbilled || binding.billing.is_none(),
            "a billed tenant cannot use the install's own OpenRouter key"
        );
        Ok(Self {
            billing: if unbilled {
                None
            } else if let Some(dir) = &binding.shared_billing_dir {
                Some(crate::billing::Billing::shared(
                    dir,
                    &binding.id,
                    &runtime.outboxes,
                )?)
            } else {
                binding
                    .billing
                    .as_ref()
                    .map(|billing| {
                        crate::billing::Billing::start(billing, &binding.id, &runtime.outboxes)
                    })
                    .transpose()?
            },
            completions: binding
                .completions
                .as_deref()
                .map(|dir| runtime.outboxes.get(dir, &binding.id, Settled::Remove))
                .transpose()?,
            decisions: binding
                .decisions
                .as_deref()
                .map(|dir| crate::decisions::open(dir, &binding.id, &runtime.outboxes))
                .transpose()?,
            authority: crate::authority::Authority::new(&binding.studio)?,
            sources: binding
                .connections
                .iter()
                .map(|connection| connection.source.start(&binding.id).map(Arc::new))
                .collect::<anyhow::Result<_>>()?,
            limits: runtime.limits(&binding.id),
            binding,
        })
    }
    /// The connection `connection_id` at `revision` that serves `model` on `route`.
    pub(crate) fn connection(
        &self,
        connection_id: Uuid,
        revision: u64,
        route: Route,
        model: &str,
    ) -> Option<Connection> {
        self.binding
            .connections
            .iter()
            .zip(&self.sources)
            .find(|(connection, _)| {
                connection.id == connection_id
                    && connection.revision == revision
                    && connection.route == route
                    && connection.models.iter().any(|m| m == model)
            })
            .map(|(connection, source)| Connection {
                platform_funded: connection.platform_funded,
                endpoint: connection.endpoint.clone(),
                source: source.clone(),
            })
    }
}
#[cfg(test)]
impl Tenant {
    /// A running tenant `id` whose Studio is `studio` (any URL), with the ingress credential
    /// `crate::tests::ingress(id)` and no connection, billing or outbox.
    pub(crate) fn fixture(id: &str, studio: String) -> Self {
        let token = Zeroizing::new("authority-only".to_owned());
        Self {
            binding: Binding {
                id: id.to_owned(),
                ingress_hash: hex::encode(Sha256::digest(crate::tests::ingress(id).as_bytes())),
                studio: crate::authority::Binding {
                    base: studio.clone(),
                    ca_pem: String::new(),
                    token: token.clone(),
                },
                connections: Vec::new(),
                allow_loopback_endpoints: false,
                share: Share::default(),
                billing: None,
                shared_billing_dir: None,
                completions: None,
                decisions: None,
            },
            authority: crate::authority::Authority {
                client: reqwest::Client::new(),
                base: studio,
                token,
            },
            sources: Vec::new(),
            billing: None,
            completions: None,
            decisions: None,
            limits: Default::default(),
        }
    }
}
impl SourceBinding {
    fn start(&self, tenant_id: &str) -> anyhow::Result<CredentialSource> {
        Ok(match self {
            Self::OpenRouter => CredentialSource::OpenRouter(crate::decisions::model_key()?.0),
            Self::Endpoint {
                key,
                allow_loopback,
            } => CredentialSource::Endpoint {
                key: crate::contract::ProviderCredential(key.to_string()),
                allow_loopback: *allow_loopback,
            },
            Self::Federated {
                config,
                impersonate,
            } => CredentialSource::Federated(Arc::new(Federation::new(
                config.clone(),
                tenant_id,
                Arc::new(crate::identity::GoogleIdentity::new(impersonate.clone())?),
            )?)),
            Self::Google { email } => {
                CredentialSource::Google(Arc::new(crate::google::Source::new(email.clone())?))
            }
            Self::Bedrock(config) => {
                CredentialSource::Bedrock(Arc::new(crate::bedrock::Source::new(config.clone())?))
            }
            #[cfg(test)]
            Self::Fixed => CredentialSource::Fixed,
        })
    }
}
/// The connection a call goes out on: from the tenant's binding, or a provider credential
/// the caller selected.
pub(crate) struct Connection {
    pub platform_funded: bool,
    pub endpoint: String,
    pub source: Arc<CredentialSource>,
}
pub(crate) fn client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .build()?)
}
/// The bytes of the private file at `path`: an absolute path to a regular file, not a
/// symlink, readable by this user only, of at most `max` bytes. It is opened without
/// waiting, so a path that would block when opened (a FIFO) is refused, not waited on.
pub(crate) fn private_file(path: &Path, max: u64) -> anyhow::Result<Zeroizing<Vec<u8>>> {
    use std::{
        io::Read,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };
    ensure!(path.is_absolute(), "private file path must be absolute");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0 && meta.len() <= max,
        "unsafe private file"
    );
    let mut value = Zeroizing::new(Vec::new());
    file.take(max + 1).read_to_end(&mut value)?;
    ensure!(value.len() as u64 <= max, "private file too large");
    Ok(value)
}
/// The private file at `path` (see [`private_file`]) as text.
pub(crate) fn private_text(path: &Path, max: u64) -> anyhow::Result<Zeroizing<String>> {
    let mut bytes = private_file(path, max)?;
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(error) => {
            drop(Zeroizing::new(error.into_bytes()));
            anyhow::bail!("private file is not text")
        }
    }
}

pub(crate) enum CredentialSource {
    Endpoint {
        key: crate::contract::ProviderCredential,
        allow_loopback: bool,
    },
    Federated(Arc<Federation>),
    Google(Arc<crate::google::Source>),
    Bedrock(Arc<crate::bedrock::Source>),
    OpenRouter(crate::contract::ProviderCredential),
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
            Self::OpenRouter(value) | Self::Selected(value) | Self::Endpoint { key: value, .. } => {
                ensure!(rejected.is_none(), "selected provider rejected credential");
                Ok(Zeroizing::new(value.0.clone()))
            }
            Self::Google(source) => source.resolve(cancel).await,
            Self::Bedrock(_) => anyhow::bail!("Bedrock requests require workload signing"),
            Self::Federated(source) => Ok(Zeroizing::new(
                source.resolve(rejected, cancel).await?.bearer().to_owned(),
            )),
            #[cfg(test)]
            Self::Fixed => Ok(Zeroizing::new("test-provider-token".to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The rules between entries read an entry through `EntryKeys`, the rules of an entry
    /// through `TenantConfig`. One fully populated entry is accepted by the typed structs
    /// (which refuse unknown keys) and gives every key the projection reads, so a field
    /// renamed in one and not the other fails here.
    #[test]
    fn entry_keys_read_the_names_the_typed_entry_uses() {
        let mut config = crate::tests::config_value(Path::new("/run/one.authority"));
        let mut entry = config["tenants"][0].take();
        entry["connections"][0]["federation"] = json!({"tenant":"one","owner":{"kind":"tenant","tenant":"one"},"google_subject":"222222222222222222","google_email":"one@project.iam.gserviceaccount.com","provider":{"kind":"openai","identity_provider_id":"idp_test","service_account_id":"sa_test"}});
        entry["billing"] = json!({"url":"https://billing.test/","ca_pem":"","authority_file":"/run/one.billing","outbox_dir":"/run/billing"});
        assert!(TenantConfig::deserialize(&entry).is_ok());
        let keys = EntryKeys::of(&entry);
        assert_eq!(keys.tenant_id.as_deref(), Some("one"));
        assert_eq!(
            keys.ingress_token_sha256.as_deref(),
            entry["ingress_token_sha256"].as_str()
        );
        assert_eq!(
            keys.studio_authority_file.as_deref(),
            Some(Path::new("/run/one.authority"))
        );
        let billing = keys.billing.as_ref().unwrap();
        assert_eq!(
            billing.authority_file.as_deref(),
            Some(Path::new("/run/one.billing"))
        );
        assert_eq!(
            billing.outbox_dir.as_deref(),
            Some(Path::new("/run/billing"))
        );
        assert_eq!(
            keys.customer_subjects().collect::<Vec<_>>(),
            ["222222222222222222"]
        );
    }

    /// An outbox directory loads only in its normal form, and every other spelling of it
    /// is compared in that form.
    #[test]
    fn an_outbox_directory_has_one_spelling() {
        assert!(is_normal_directory(Path::new("/var/outbox")));
        for other in [
            "/var/outbox/",
            "/var//outbox",
            "/var/./outbox",
            "/var/x/../outbox",
            "var/outbox",
        ] {
            assert!(!is_normal_directory(Path::new(other)), "{other}");
        }
        for other in [
            "/var/outbox/",
            "/var//outbox",
            "/var/./outbox",
            "/var/x/../outbox",
        ] {
            assert_eq!(
                normal_form(Path::new(other)),
                Path::new("/var/outbox"),
                "{other}"
            );
        }
    }
}
