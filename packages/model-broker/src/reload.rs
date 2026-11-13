//! The configuration lifecycle: the load at start, the watcher that loads a changed
//! configuration file and judges the candidate beside it, the state `/readyz` reports,
//! and the delivery of pending receipts.
//!
//! What a configuration says (its bindings) is validated by a pure function. What runs
//! (limits, outboxes, clients and credential sources) lives in the broker's [`Runtime`]
//! and in the running tenants, which a reload keeps when a tenant's binding is unchanged.
use crate::{
    config::{self, Authorities, Binding, Config, Limits, Table, Tenant},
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

/// How often the broker reads its watched files and delivers pending receipts.
const TICK: Duration = Duration::from_secs(5);
/// The candidate configuration, beside the configuration file.
const CANDIDATE: &str = "candidate.json";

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
    /// The table of `bindings`: a tenant whose binding is unchanged from `current` is
    /// the running tenant itself; any other starts anew.
    fn start(
        &self,
        inputs: Inputs,
        bindings: Vec<Binding>,
        current: &Table,
    ) -> anyhow::Result<Table> {
        let running: HashMap<&str, &Arc<Tenant>> = current
            .tenants
            .iter()
            .map(|tenant| (tenant.id.as_str(), tenant))
            .collect();
        let mut table = Table {
            inputs,
            ..Table::default()
        };
        for binding in bindings {
            let tenant = match (
                current.bindings.get(&binding.id),
                running.get(binding.id.as_str()),
            ) {
                (Some(old), Some(tenant)) if *old == binding => Arc::clone(tenant),
                _ => Arc::new(Tenant::start(&binding, self)?),
            };
            table.tenants.push(tenant);
            table.bindings.insert(binding.id.clone(), binding);
        }
        Ok(table)
    }
}

/// Everything validation reads for one file: the SHA-256 of its bytes and, for each
/// authority file it names, the SHA-256 of that file's bytes or why it could not be read.
/// A file is judged again only when this changes.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Inputs {
    pub sha256: String,
    authorities: Vec<(PathBuf, Result<String, String>)>,
}

/// What the last look at a watched file found.
#[derive(PartialEq)]
enum Seen {
    Absent,
    Unreadable(String),
    Read(Inputs),
}

/// The verdict on a watched file whose inputs changed.
enum Judged {
    Absent,
    /// Not a private regular file within the bound, so it has no digest.
    Unreadable,
    Refused {
        sha256: String,
    },
    Valid {
        inputs: Inputs,
        bindings: Vec<Binding>,
    },
}

#[derive(Clone, Copy)]
enum Watched {
    Configuration,
    Candidate,
}
impl Watched {
    fn refusal(self) -> &'static str {
        match self {
            Self::Configuration => "configuration_rejected",
            Self::Candidate => "candidate_rejected",
        }
    }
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
                        config::private_file(file, 256).map_err(|error| format!("{error:#}"));
                    (file.to_path_buf(), read)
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
    fn validate(self) -> anyhow::Result<Vec<Binding>> {
        self.config?.validate(&self.authorities)
    }
}

/// Looks at `path` and judges it when what validation reads changed since `last`;
/// `None` when nothing changed. A refusal is logged once, when it is first seen.
fn observe(path: &Path, last: &mut Seen, watched: Watched) -> Option<Judged> {
    let files = match Files::read(path) {
        Ok(files) => files,
        Err(error) => {
            let absent = matches!(watched, Watched::Candidate)
                && error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            let seen = if absent {
                Seen::Absent
            } else {
                Seen::Unreadable(format!("{error:#}"))
            };
            if seen == *last {
                return None;
            }
            let judged = match &seen {
                Seen::Unreadable(reason) => {
                    tracing::warn!(%reason, "{}", watched.refusal());
                    Judged::Unreadable
                }
                _ => Judged::Absent,
            };
            *last = seen;
            return Some(judged);
        }
    };
    let seen = Seen::Read(files.inputs.clone());
    if seen == *last {
        return None;
    }
    *last = seen;
    let inputs = files.inputs.clone();
    Some(match files.validate() {
        Ok(bindings) => Judged::Valid { inputs, bindings },
        Err(error) => {
            tracing::warn!(
                sha256 = %inputs.sha256,
                reason = %format!("{error:#}"),
                "{}",
                watched.refusal()
            );
            Judged::Refused {
                sha256: inputs.sha256,
            }
        }
    })
}

/// The verdict on the last candidate the broker looked at.
#[derive(Clone)]
pub(crate) enum Candidate {
    Absent,
    /// `sha256` is `None` for a file that broke the read rules.
    Judged {
        sha256: Option<String>,
        accepted: bool,
    },
}
impl From<Judged> for Candidate {
    fn from(judged: Judged) -> Self {
        match judged {
            Judged::Absent => Self::Absent,
            Judged::Unreadable => Self::Judged {
                sha256: None,
                accepted: false,
            },
            Judged::Refused { sha256 } => Self::Judged {
                sha256: Some(sha256),
                accepted: false,
            },
            Judged::Valid { inputs, .. } => Self::Judged {
                sha256: Some(inputs.sha256),
                accepted: true,
            },
        }
    }
}

/// The loaded table and the candidate verdict, always set together, so `/readyz` reports
/// both from one moment.
pub(crate) struct State {
    pub table: Arc<Table>,
    pub candidate: Candidate,
}
impl State {
    pub(crate) fn readiness(&self) -> serde_json::Value {
        let (sha256, accepted) = match &self.candidate {
            Candidate::Absent => (None, None),
            Candidate::Judged { sha256, accepted } => (sha256.as_deref(), Some(*accepted)),
        };
        serde_json::json!({
            "configuration_sha256": self.table.inputs.sha256,
            "candidate_sha256": sha256,
            "candidate_accepted": accepted,
        })
    }
}

impl Broker {
    /// Loads the private configuration file at `path`. A file that fails validation
    /// refuses start.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let files = Files::read(path)?;
        let inputs = files.inputs.clone();
        let bindings = files.validate()?;
        let runtime = Arc::new(Runtime::default());
        let table = runtime.start(inputs, bindings, &Table::default())?;
        Ok(Self {
            state: Arc::new(RwLock::new(Arc::new(State {
                table: Arc::new(table),
                candidate: Candidate::Absent,
            }))),
            runtime,
            client: config::client()?,
            telemetry: crate::telemetry::Telemetry::from_env(),
        })
    }
    /// Every 5 seconds for the life of the process: loads the configuration file at
    /// `path` when what it reads changed, judges the candidate beside it, and delivers
    /// the receipts the loaded tenants hold.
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
            configuration_seen: Seen::Read(self.table().inputs.clone()),
            candidate_seen: Seen::Absent,
            candidate: path.with_file_name(CANDIDATE),
            configuration: path,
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

/// Watches the configuration file and the candidate beside it.
pub(crate) struct Watcher {
    broker: Broker,
    configuration: PathBuf,
    candidate: PathBuf,
    configuration_seen: Seen,
    candidate_seen: Seen,
}
impl Watcher {
    /// Loads the configuration file when what it reads changed and it is valid; judges
    /// the candidate the same way and keeps nothing from it. A call in progress keeps the
    /// tenant it was admitted with.
    pub(crate) fn tick(&mut self) {
        let configuration = observe(
            &self.configuration,
            &mut self.configuration_seen,
            Watched::Configuration,
        );
        let candidate = observe(
            &self.candidate,
            &mut self.candidate_seen,
            Watched::Candidate,
        );
        if configuration.is_none() && candidate.is_none() {
            return;
        }
        let current = self.broker.state();
        let mut table = current.table.clone();
        if let Some(Judged::Valid { inputs, bindings }) = configuration {
            let sha256 = inputs.sha256.clone();
            match self.broker.runtime.start(inputs, bindings, &current.table) {
                Ok(loaded) => {
                    tracing::info!(%sha256, tenants = loaded.tenants.len(), "configuration_loaded");
                    table = Arc::new(loaded);
                }
                Err(error) => tracing::warn!(
                    %sha256,
                    reason = %format!("{error:#}"),
                    "configuration_rejected"
                ),
            }
        }
        let candidate = candidate.map_or_else(|| current.candidate.clone(), Candidate::from);
        *self
            .broker
            .state
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(State { table, candidate });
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
