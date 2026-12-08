//! The configuration lifecycle: the load at start, the watcher that loads a changed
//! configuration, the state `/readyz` reports, and the delivery of pending receipts.
//!
//! What a configuration says (its bindings) is validated by a pure function, entry by
//! entry. What runs (limits, outboxes, clients and credential sources) lives in the
//! broker's [`Runtime`] and in the running tenants, which a reload keeps when a tenant's
//! binding is unchanged.
use crate::{
    config::{self, Authorities, Config, Limits, Skipped, Table, Tenant},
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
use tokio::time::Instant;

/// How often the broker reads its configuration and starts a delivery round.
const TICK: Duration = Duration::from_secs(5);
/// How long one tenant's share of a delivery round, or a call's own settlement, takes
/// new receipts: none is started after it, and the rest goes out on the next round.
pub(crate) const ROUND: Duration = Duration::from_secs(10);

/// What the broker keeps for its whole life, whatever its configuration says: each
/// tenant id's limits, the outbox directories and their owners, and the completion
/// outbox root (`MODEL_BROKER_OUTBOX_DIR`), read once at start.
pub(crate) struct Runtime {
    limits: Mutex<HashMap<String, Arc<Limits>>>,
    pub outboxes: Outboxes,
    outbox_root: Option<PathBuf>,
}
impl Runtime {
    pub(crate) fn new(outbox_root: Option<PathBuf>) -> Self {
        Self {
            limits: Default::default(),
            outboxes: Default::default(),
            outbox_root,
        }
    }
    /// The limits of tenant `id`, the same for every binding the tenant has.
    pub(crate) fn limits(&self, id: &str) -> Arc<Limits> {
        self.limits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.to_owned())
            .or_default()
            .clone()
    }
    /// Loads the configuration `files` against the running `current` tenants: the table,
    /// or the reason the file is refused as a whole. A tenant whose binding is unchanged
    /// is the running tenant itself; any other starts anew, and one that cannot start
    /// (an outbox directory it cannot open or does not own, a client it cannot build) is
    /// left out alone. Start and reload both load through here.
    fn load(&self, files: Files, current: &[Arc<Tenant>]) -> Result<Table, Refused> {
        let inputs = files.inputs.clone();
        let validated = files
            .validate(self.outbox_root.as_deref())
            .map_err(|error| Refused {
                sha256: inputs.sha256.clone(),
                reason: format!("{error:#}"),
            })?;
        let mut table = Table {
            inputs,
            tenants: Vec::new(),
            skipped: validated.skipped,
        };
        for binding in validated.bindings {
            let running = current
                .iter()
                .find(|tenant| tenant.binding.id == binding.id)
                .filter(|tenant| tenant.binding == binding)
                .cloned();
            let tenant = match running {
                Some(tenant) => tenant,
                None => {
                    let id = binding.id.clone();
                    match Tenant::start(binding, self) {
                        Ok(tenant) => Arc::new(tenant),
                        Err(error) => {
                            table.skipped.push(Skipped {
                                entry: config::label(&id),
                                rule: format!("{error:#}"),
                            });
                            continue;
                        }
                    }
                }
            };
            table.tenants.push(tenant);
        }
        Ok(table)
    }
}

/// A file refused as a whole: its digest, and why.
struct Refused {
    sha256: String,
    reason: String,
}

/// Everything validation reads: the SHA-256 of the configuration's bytes and, for each
/// authority file it names, the SHA-256 of that file's bytes or why it could not be read.
/// The configuration is validated again only when this changes.
#[derive(Clone, PartialEq)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct Inputs {
    pub sha256: String,
    authorities: Vec<(PathBuf, Result<String, String>)>,
}

/// A configuration file and every authority file it names, each read once.
struct Files {
    inputs: Inputs,
    config: anyhow::Result<Config>,
    authorities: Authorities,
}
impl Files {
    /// Reads the configuration at `path` with the private, bounded read. A file that
    /// breaks the read rules has no digest: the error is why. A file read whole has its
    /// digest, whatever its bytes are; bytes that are not JSON (or not UTF-8) refuse it.
    fn read(path: &Path) -> anyhow::Result<Self> {
        let raw = config::private_file(path, 1024 * 1024)?;
        let config = Config::parse(&raw);
        let authorities: Authorities = match &config {
            Ok(config) => config
                .authority_files()
                .into_iter()
                .map(|file| {
                    let read =
                        config::private_text(&file, 256).map_err(|error| format!("{error:#}"));
                    (file, read)
                })
                .collect(),
            Err(_) => Authorities::new(),
        };
        let inputs = Inputs {
            sha256: hex::encode(Sha256::digest(&*raw)),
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
    fn validate(self, root: Option<&Path>) -> anyhow::Result<config::Validated> {
        self.config?.validate(&self.authorities, root)
    }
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
            tenant = %skipped.entry,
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
    /// A file refused as a whole refuses start. `MODEL_BROKER_OUTBOX_DIR` is read here,
    /// once, for the life of the process.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let runtime = Arc::new(Runtime::new(
            std::env::var_os("MODEL_BROKER_OUTBOX_DIR").map(PathBuf::from),
        ));
        let table = runtime
            .load(Files::read(path)?, &[])
            .map_err(|refused| anyhow::anyhow!(refused.reason))?;
        loaded(&table);
        Ok(Self {
            state: Arc::new(RwLock::new(Arc::new(State {
                table: Arc::new(table),
                rejected_sha256: None,
            }))),
            runtime,
            client: config::client()?,
            telemetry: crate::telemetry::Telemetry::from_env(),
            credential_export: crate::credential_export::Client::from_env()?,
        })
    }
    /// Every 5 seconds for the life of the process: loads the configuration file at
    /// `path` when what it reads changed, and runs a delivery round.
    pub fn watch(&self, path: PathBuf) -> std::io::Result<()> {
        self.watch_every(path, TICK)
    }
    /// As [`Self::watch`], reading the configuration every `every`. The reads, the
    /// directories and the clients of a load run on a thread of their own, never on the
    /// runtime that serves calls: a read that hangs (a dead mount) delays only the next
    /// load. It holds no call, no delivery round and no stop request, and the process
    /// ends without waiting for it.
    pub(crate) fn watch_every(&self, path: PathBuf, every: Duration) -> std::io::Result<()> {
        let mut watcher = self.watcher(path);
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("configuration-watcher".to_owned())
            .spawn(move || {
                let _runtime = runtime.enter();
                loop {
                    std::thread::sleep(every);
                    watcher.tick();
                }
            })?;
        let broker = self.clone();
        tokio::spawn(async move {
            loop {
                deliver_pending(&broker.table()).await;
                tokio::time::sleep(TICK).await;
            }
        });
        Ok(())
    }
    pub(crate) fn watcher(&self, path: PathBuf) -> Watcher {
        Watcher {
            seen: Ok(self.table().inputs.clone()),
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
    /// What the last read found: the inputs read, or why the file could not be read.
    seen: Result<Inputs, String>,
}
impl Watcher {
    /// Loads the configuration when what it reads changed. A file refused as a whole
    /// keeps the running table; each refusal is logged once. A call in progress keeps the
    /// tenant it was admitted with.
    pub(crate) fn tick(&mut self) {
        let read = Files::read(&self.path).map_err(|error| format!("{error:#}"));
        let now = read
            .as_ref()
            .map(|files| files.inputs.clone())
            .map_err(Clone::clone);
        if now == self.seen {
            return;
        }
        self.seen = now;
        let files = match read {
            Ok(files) => files,
            Err(reason) => {
                tracing::warn!(%reason, "configuration_rejected");
                return;
            }
        };
        let current = self.broker.state();
        let state = match self.broker.runtime.load(files, &current.table.tenants) {
            Ok(table) => {
                loaded(&table);
                State {
                    table: Arc::new(table),
                    rejected_sha256: current.rejected_sha256.clone(),
                }
            }
            Err(Refused { sha256, reason }) => {
                tracing::warn!(%sha256, %reason, "configuration_rejected");
                State {
                    table: current.table.clone(),
                    rejected_sha256: Some(sha256),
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

/// One delivery round: each tenant of `table` sends what its outboxes hold, all at once.
/// A tenant's share stops at the first delivery its authority does not answer, passes
/// over a receipt the authority refuses, and takes no new receipt after `ROUND`, so one
/// stalled authority cannot hold the round for long. A tenant a reload removed is not in
/// it; its receipts stay in its directories.
pub(crate) async fn deliver_pending(table: &Table) {
    let until = Instant::now() + ROUND;
    futures::future::join_all(table.tenants.iter().map(|tenant| async move {
        let billing = async {
            if let Some(billing) = &tenant.billing {
                billing.deliver_pending(until).await;
            }
        };
        futures::join!(
            crate::completions::deliver_pending(tenant, until),
            billing,
            crate::decisions::deliver_pending(tenant, until),
        );
    }))
    .await;
}

#[cfg(test)]
mod tests;
