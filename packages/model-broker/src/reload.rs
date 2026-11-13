//! The configuration lifecycle: the load at start, the watcher that loads a changed
//! configuration, the state `/readyz` reports, and the delivery of pending receipts.
//!
//! What a configuration says (its bindings) is validated by a pure function, entry by
//! entry. What runs (limits, outboxes, clients and credential sources) lives in the
//! broker's [`Runtime`] and in the running tenants, which a reload keeps when a tenant's
//! binding is unchanged.
use crate::{
    config::{self, Authorities, Config, Limits, Skipped, Table, Tenant, Validated},
    outbox::Outboxes,
    proxy::Broker,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::Duration,
};

/// How often the broker reads its configuration and delivers pending receipts.
const TICK: Duration = Duration::from_secs(5);

/// What the broker keeps for its whole life, whatever its configuration says: each
/// tenant id's limits, and one outbox per directory.
#[derive(Default)]
pub(crate) struct Runtime {
    limits: Mutex<HashMap<String, Arc<Limits>>>,
    pub outboxes: Outboxes,
}
impl Runtime {
    /// The limits of tenant `id`, the same for every binding the tenant has.
    pub(crate) fn limits(&self, id: &str) -> Arc<Limits> {
        self.limits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.to_owned())
            .or_default()
            .clone()
    }
    /// The table of `validated`: a tenant whose binding is unchanged from `current` is the
    /// running tenant itself; any other starts anew. A tenant that cannot start (its
    /// outbox directory cannot be opened, a client cannot be built) is left out alone.
    fn start(&self, inputs: Inputs, validated: Validated, current: &Table) -> Table {
        let running: HashMap<&str, &Arc<Tenant>> = current
            .tenants
            .iter()
            .map(|tenant| (tenant.id.as_str(), tenant))
            .collect();
        let mut table = Table {
            inputs,
            skipped: validated.skipped,
            ..Table::default()
        };
        for binding in validated.bindings {
            let tenant = match (
                current.bindings.get(&binding.id),
                running.get(binding.id.as_str()),
            ) {
                (Some(old), Some(tenant)) if *old == binding => Arc::clone(tenant),
                _ => match Tenant::start(&binding, self) {
                    Ok(tenant) => Arc::new(tenant),
                    Err(error) => {
                        table.skipped.push(Skipped {
                            entry: binding.id,
                            rule: format!("{error:#}"),
                        });
                        continue;
                    }
                },
            };
            table.tenants.push(tenant);
            table.bindings.insert(binding.id.clone(), binding);
        }
        table
    }
}

/// Everything validation reads: the SHA-256 of the configuration's bytes and, for each
/// authority file it names, the SHA-256 of that file's bytes or why it could not be read.
/// The configuration is validated again only when this changes.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Inputs {
    pub sha256: String,
    authorities: Vec<(PathBuf, Result<String, String>)>,
}

/// What the last look at the configuration found.
#[derive(PartialEq)]
enum Seen {
    Unreadable(String),
    Read(Inputs),
}

/// The verdict on a configuration whose inputs changed.
enum Judged {
    /// Not a private regular file within the bound, so it has no digest.
    Unreadable,
    /// Refused as a whole: its shape or its header.
    Refused { sha256: String },
    Valid {
        inputs: Inputs,
        validated: Validated,
    },
}

/// A configuration file and every authority file it names, each read once.
struct Files {
    inputs: Inputs,
    config: anyhow::Result<Config>,
    authorities: Authorities,
}
impl Files {
    /// Reads the configuration at `path` with the private, bounded read.
    fn read(path: &Path) -> anyhow::Result<Self> {
        let raw = config::private_file(path, 1024 * 1024)?;
        let config = Config::parse(&raw);
        let authorities: Authorities = match &config {
            Ok(config) => config
                .authority_files()
                .into_iter()
                .map(|file| {
                    let read =
                        config::private_file(&file, 256).map_err(|error| format!("{error:#}"));
                    (file, read)
                })
                .collect(),
            Err(_) => Authorities::new(),
        };
        let inputs = Inputs {
            sha256: hex::encode(Sha256::digest(raw.as_bytes())),
            authorities: authorities
                .iter()
                .map(|(file, read)| {
                    let read = match read {
                        Ok(token) => Ok(hex::encode(Sha256::digest(token.as_bytes()))),
                        Err(reason) => Err(reason.clone()),
                    };
                    (file.clone(), read)
                })
                .collect(),
        };
        Ok(Self {
            inputs,
            config,
            authorities,
        })
    }
    fn validate(self) -> anyhow::Result<Validated> {
        self.config?.validate(&self.authorities)
    }
}

/// Reads the configuration at `path` and judges it when what validation reads changed
/// since `last`; `None` when nothing changed. A refusal is logged once, when first seen.
fn observe(path: &Path, last: &mut Seen) -> Option<Judged> {
    let files = match Files::read(path) {
        Ok(files) => files,
        Err(error) => {
            let reason = format!("{error:#}");
            if matches!(last, Seen::Unreadable(seen) if *seen == reason) {
                return None;
            }
            tracing::warn!(%reason, "configuration_rejected");
            *last = Seen::Unreadable(reason);
            return Some(Judged::Unreadable);
        }
    };
    let seen = Seen::Read(files.inputs.clone());
    if seen == *last {
        return None;
    }
    *last = seen;
    let inputs = files.inputs.clone();
    Some(match files.validate() {
        Ok(validated) => Judged::Valid { inputs, validated },
        Err(error) => {
            tracing::warn!(
                sha256 = %inputs.sha256,
                reason = %format!("{error:#}"),
                "configuration_rejected"
            );
            Judged::Refused {
                sha256: inputs.sha256,
            }
        }
    })
}

/// Logs a loaded table: one line for the file, one per entry it left out.
fn loaded(table: &Table) {
    tracing::info!(
        sha256 = %table.inputs.sha256,
        tenants = table.tenants.len(),
        skipped = table.skipped.len(),
        "configuration_loaded"
    );
    for skipped in &table.skipped {
        tracing::warn!(
            sha256 = %table.inputs.sha256,
            tenant = ?skipped.entry,
            rule = %skipped.rule,
            "tenant_skipped"
        );
    }
}

/// The loaded table and the digest of the last file refused as a whole, always set
/// together, so `/readyz` reports both from one moment.
pub(crate) struct State {
    pub table: Arc<Table>,
    pub rejected_sha256: Option<String>,
}
impl State {
    pub(crate) fn readiness(&self) -> serde_json::Value {
        serde_json::json!({
            "configuration_sha256": self.table.inputs.sha256,
            "tenants_skipped": self.table.skipped.len(),
            "rejected_sha256": self.rejected_sha256,
        })
    }
}

impl Broker {
    /// Loads the private configuration file at `path`, leaving out the entries that fail.
    /// A file refused as a whole refuses start.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let files = Files::read(path)?;
        let inputs = files.inputs.clone();
        let validated = files.validate()?;
        let runtime = Arc::new(Runtime::default());
        let table = runtime.start(inputs, validated, &Table::default());
        loaded(&table);
        Ok(Self {
            state: Arc::new(RwLock::new(Arc::new(State {
                table: Arc::new(table),
                rejected_sha256: None,
            }))),
            runtime,
            client: config::client()?,
            telemetry: crate::telemetry::Telemetry::from_env(),
        })
    }
    /// Every 5 seconds for the life of the process: loads the configuration file at
    /// `path` when what it reads changed, and delivers the receipts the loaded tenants
    /// hold.
    pub fn watch(&self, path: PathBuf) {
        let mut watcher = self.watcher(path);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(TICK).await;
                watcher.tick();
            }
        });
        let broker = self.clone();
        tokio::spawn(async move {
            loop {
                deliver_pending(&broker.table()).await;
                tokio::time::sleep(TICK).await;
            }
        });
    }
    pub(crate) fn watcher(&self, path: PathBuf) -> Watcher {
        Watcher {
            seen: Seen::Read(self.table().inputs.clone()),
            path,
            broker: self.clone(),
        }
    }
    pub(crate) fn state(&self) -> Arc<State> {
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    pub(crate) fn table(&self) -> Arc<Table> {
        self.state().table.clone()
    }
}

/// Watches the configuration file.
pub(crate) struct Watcher {
    broker: Broker,
    path: PathBuf,
    seen: Seen,
}
impl Watcher {
    /// Loads the configuration when what it reads changed. A file refused as a whole
    /// keeps the running table. A call in progress keeps the tenant it was admitted with.
    pub(crate) fn tick(&mut self) {
        let Some(judged) = observe(&self.path, &mut self.seen) else {
            return;
        };
        let current = self.broker.state();
        let state = match judged {
            Judged::Unreadable => return,
            Judged::Refused { sha256 } => State {
                table: current.table.clone(),
                rejected_sha256: Some(sha256),
            },
            Judged::Valid { inputs, validated } => {
                let table = self.broker.runtime.start(inputs, validated, &current.table);
                loaded(&table);
                State {
                    table: Arc::new(table),
                    rejected_sha256: current.rejected_sha256.clone(),
                }
            }
        };
        *self
            .broker
            .state
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(state);
    }
}

/// One delivery round: each tenant of `table` sends what its outboxes hold. A tenant a
/// reload removed is not in it; its receipts stay in its directories.
pub(crate) async fn deliver_pending(table: &Table) {
    futures::future::join_all(table.tenants.iter().map(|tenant| async move {
        let billing = async {
            if let Some(billing) = &tenant.billing {
                billing.deliver_pending().await;
            }
        };
        futures::join!(crate::completions::deliver_pending(tenant), billing);
    }))
    .await;
}

#[cfg(test)]
mod tests;
