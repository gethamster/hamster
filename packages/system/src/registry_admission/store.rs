use anyhow::{Result, anyhow, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    net::SocketAddr,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    pub listen: SocketAddr,
    pub scope: String,
    pub token_file: PathBuf,
    pub registry_root: PathBuf,
    pub ledger_dir: PathBuf,
    pub max_registry_bytes: Option<u64>,
    #[serde(default = "minimum")]
    pub min_free_bytes: u64,
    #[serde(default = "lease")]
    pub lease_seconds: u64,
}
fn minimum() -> u64 {
    4 * 1024 * 1024 * 1024
}
fn lease() -> u64 {
    900
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub schema_version: u32,
    pub idempotency_key: String,
    pub scope: String,
    pub project_id: String,
    pub run_id: String,
    pub built_commit: String,
    pub recipe_hash: String,
    pub estimated_publish_bytes: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Metering {
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub reserved_bytes: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Reservation {
    pub schema_version: u32,
    pub id: String,
    pub state: String,
    pub identity: Identity,
    pub lease_expiry: u64,
    pub expires_at: u64,
    pub metering: Metering,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    entries: BTreeMap<String, Reservation>,
}
pub struct Store {
    pub config: Config,
}
fn directory(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "invalid admission storage");
    for component in path.ancestors() {
        let m = fs::symlink_metadata(component)
            .map_err(|_| anyhow!("admission storage unavailable"))?;
        ensure!(!m.file_type().is_symlink(), "invalid admission storage");
    }
    ensure!(path.is_dir(), "invalid admission storage");
    Ok(())
}
impl Store {
    pub fn new(config: Config) -> Result<Self> {
        ensure!(
            config.schema_version == 1
                && matches!(config.scope.as_str(), "local" | "foundry")
                && (60..=3600).contains(&config.lease_seconds),
            "invalid admission configuration"
        );
        ensure!(
            config.listen.ip().is_loopback()
                || config.listen.ip().is_unspecified()
                || matches!(config.listen.ip(),std::net::IpAddr::V4(ip) if ip.is_private()),
            "admission listener must be private"
        );
        directory(&config.registry_root)?;
        directory(&config.ledger_dir)?;
        ensure!(
            !config.registry_root.starts_with(&config.ledger_dir)
                && !config.ledger_dir.starts_with(&config.registry_root),
            "registry and reservation storage must differ"
        );
        fs::set_permissions(&config.ledger_dir, fs::Permissions::from_mode(0o700))
            .map_err(|_| anyhow!("admission storage unavailable"))?;
        Ok(Self { config })
    }
    fn cap(&self) -> u64 {
        self.config
            .max_registry_bytes
            .unwrap_or(if self.config.scope == "local" { 6 } else { 12 } * 1024 * 1024 * 1024)
    }
    fn validate(&self, i: &Identity) -> Result<()> {
        let identifier = |s: &str| {
            !s.is_empty()
                && s.len() <= 200
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && !matches!(s, "." | "..")
        };
        let hash = |s: &str, n| {
            s.len() == n
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        };
        ensure!(
            i.schema_version == 1
                && i.scope == self.config.scope
                && identifier(&i.idempotency_key)
                && identifier(&i.project_id)
                && identifier(&i.run_id)
                && hash(&i.built_commit, 40)
                && hash(&i.recipe_hash, 64)
                && i.estimated_publish_bytes > 0
                && i.estimated_publish_bytes <= self.cap(),
            "invalid reservation identity"
        );
        Ok(())
    }
    fn transact<T>(&self, now: u64, f: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.config.ledger_dir.join("lease.lock"))
            .map_err(|_| anyhow!("admission ledger unavailable"))?;
        ensure!(lock.metadata()?.is_file(), "invalid admission ledger");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match lock.try_lock_exclusive() {
                Ok(()) => break,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(_) => return Err(anyhow!("admission ledger busy")),
            }
        }
        let path = self.config.ledger_dir.join("reservations.json");
        let mut ledger = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => {
                ensure!(
                    file.metadata()?.is_file() && file.metadata()?.len() <= 16 * 1024 * 1024,
                    "admission ledger exceeds limit"
                );
                serde_json::from_reader(file).map_err(|_| anyhow!("invalid admission ledger"))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
            Err(_) => return Err(anyhow!("admission ledger unavailable")),
        };
        for entry in ledger.entries.values_mut() {
            if entry.state == "admitted" && entry.lease_expiry <= now {
                entry.state = "expired".into();
            }
        }
        let result = f(&mut ledger)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.config.ledger_dir)
            .map_err(|_| anyhow!("admission ledger unavailable"))?;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(&mut temporary, &ledger)?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(path)
            .map_err(|_| anyhow!("admission ledger unavailable"))?;
        fs::File::open(&self.config.ledger_dir)?.sync_all()?;
        Ok(result)
    }
    pub fn reserve(&self, identity: Identity, now: u64) -> Result<Reservation> {
        self.validate(&identity)?;
        let id = format!(
            "{:x}",
            Sha256::digest(format!("{}:{}", identity.scope, identity.idempotency_key))
        );
        self.transact(now, |ledger| {
            if let Some(existing) = ledger.entries.get(&id) {
                ensure!(
                    existing.identity == identity,
                    "reservation identity conflict"
                );
                if existing.state != "held" {
                    return Ok(existing.clone());
                }
            }
            ensure!(
                ledger.entries.len() < 10000 || ledger.entries.contains_key(&id),
                "admission ledger full"
            );
            let (used, free) = super::meter::measure(&self.config.registry_root)?;
            let reserved = ledger
                .entries
                .values()
                .filter(|r| r.state == "admitted")
                .try_fold(0u64, |total, r| {
                    total
                        .checked_add(r.identity.estimated_publish_bytes)
                        .ok_or_else(|| anyhow!("registry metering overflow"))
                })?;
            let wanted = reserved
                .checked_add(identity.estimated_publish_bytes)
                .ok_or_else(|| anyhow!("registry metering overflow"))?;
            let admitted = used.checked_add(wanted).is_some_and(|v| v <= self.cap())
                && self
                    .config
                    .min_free_bytes
                    .checked_add(wanted)
                    .is_some_and(|v| v <= free);
            let expiry = now
                .checked_add(self.config.lease_seconds)
                .ok_or_else(|| anyhow!("invalid lease clock"))?;
            let value = Reservation {
                schema_version: 1,
                id: id.clone(),
                state: if admitted { "admitted" } else { "held" }.into(),
                identity,
                lease_expiry: expiry,
                expires_at: expiry,
                metering: Metering {
                    used_bytes: used,
                    free_bytes: free,
                    reserved_bytes: reserved,
                },
            };
            ledger.entries.insert(id, value.clone());
            Ok(value)
        })
    }
    pub fn get(&self, id: &str, now: u64) -> Result<Reservation> {
        self.transact(now, |l| {
            l.entries
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow!("reservation not found"))
        })
    }
    pub fn reconcile(&self, now: u64) -> Result<()> {
        self.transact(now, |_| Ok(()))
    }
    pub fn transition(&self, id: &str, operation: &str, now: u64) -> Result<Reservation> {
        self.transact(now, |l| {
            let value = l
                .entries
                .get_mut(id)
                .ok_or_else(|| anyhow!("reservation not found"))?;
            match operation {
                "release" => value.state = "released".into(),
                "renew" => {
                    ensure!(value.state == "admitted", "reservation is not active");
                    value.lease_expiry = now
                        .checked_add(self.config.lease_seconds)
                        .ok_or_else(|| anyhow!("invalid lease clock"))?;
                    value.expires_at = value.lease_expiry;
                }
                _ => return Err(anyhow!("unsupported reservation operation")),
            };
            Ok(value.clone())
        })
    }
}
