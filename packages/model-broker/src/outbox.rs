//! Receipts that must reach their authority even when it is down or this broker restarts.
//!
//! An entry is one private file, written and synced before the first delivery attempt.
//! A delivery round and every later receipt deliver whatever is still pending.
use anyhow::ensure;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::time::Instant;

/// What happens to an entry once it is delivered.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Settled {
    /// Kept under another name, so the same entry is never written and sent again.
    Archive,
    /// Deleted: the receiver recognises a repeat by itself.
    Remove,
}

pub(crate) struct Outbox {
    dir: PathBuf,
    settled: Settled,
    /// Held while an entry is written or the outbox is delivered. It holds the names of
    /// the entries the authority refused (a 4xx) in this process, with the status of the
    /// latest refusal, which a flush tries after every other entry. Memory only: after a
    /// restart it is empty.
    delivery: tokio::sync::Mutex<HashMap<OsString, reqwest::StatusCode>>,
}

/// Creates `dir` if needed, private to this user, and returns the directory it resolves
/// to: every symlink on the way followed, so two spellings of one directory are one path.
fn resolve(dir: &Path) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    ensure!(dir.is_absolute(), "outbox directory must be absolute");
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(std::fs::canonicalize(dir)?)
}

impl Outbox {
    fn new(dir: PathBuf, settled: Settled) -> Self {
        Self {
            dir,
            settled,
            delivery: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    /// An outbox at `dir` outside any registry, as a test or a restarted process opens it.
    #[cfg(test)]
    pub fn open(dir: PathBuf, settled: Settled) -> anyhow::Result<Self> {
        Ok(Self::new(resolve(&dir)?, settled))
    }

    #[cfg(test)]
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Stores `value` as entry `id`. An entry that is already stored or settled is left
    /// as it is when `same` accepts it, and refused as a conflict otherwise.
    pub async fn put(
        &self,
        id: &str,
        value: &Value,
        same: impl Fn(&Value) -> bool,
    ) -> anyhow::Result<()> {
        let _delivery = self.delivery.lock().await;
        let path = self.dir.join(format!("{id}.json"));
        for existing in [path.with_extension("settled"), path.clone()] {
            if existing.exists() {
                let existing: Value = serde_json::from_slice(&std::fs::read(existing)?)?;
                ensure!(same(&existing), "conflicting receipt");
                return Ok(());
            }
        }
        let temporary = self.dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(value)?)?;
        file.sync_all()?;
        std::fs::rename(temporary, &path)?;
        std::fs::File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    /// Gives each pending entry that `owns` accepts to `deliver`, and settles the ones it
    /// accepts. An entry `owns` refuses is left pending. An entry the authority refuses
    /// (a 4xx: its word on that receipt) is left pending too, delivery goes on to the
    /// next, and from then on in this process it is tried after every entry not known to
    /// be refused, so entries known to be refused never hold back the others. A refusal is
    /// logged against the entry's call when the entry is first refused or its refusal
    /// status changes, not in every flush that tries it again, and the entry is logged
    /// again when the authority takes it or it leaves the outbox. Any other
    /// failure (no answer, a timeout, a 5xx) stops delivery there: the authority is down.
    /// Delivery takes no further entry once `until` has passed; a delivery in flight is
    /// never cut short. What is left goes out on the next flush. The error is the first
    /// failure, when an entry of this owner stays pending.
    pub async fn flush<F, Fut>(
        &self,
        owns: impl Fn(&Value) -> bool,
        deliver: F,
        until: Instant,
    ) -> anyhow::Result<()>
    where
        F: Fn(Value) -> Fut,
        Fut: Future<Output = anyhow::Result<()>>,
    {
        let mut known_refused = self.delivery.lock().await;
        let mut refused = None;
        // Archived entries must not consume the pending batch.
        let mut pending = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                pending.push(path);
            }
        }
        // A name whose file is gone is no longer refused.
        let present: HashSet<&OsStr> = pending.iter().filter_map(|path| path.file_name()).collect();
        known_refused.retain(|name, _| {
            let kept = present.contains(name.as_os_str());
            if !kept {
                tracing::info!(call_id = %call_id(name), "A receipt the authority refused left the outbox");
            }
            kept
        });
        // Stable: directory order within each group.
        pending.sort_by_key(|path| {
            path.file_name()
                .is_some_and(|name| known_refused.contains_key(name))
        });
        for path in pending.into_iter().take(1000) {
            if Instant::now() >= until {
                break;
            }
            let receipt: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            if !owns(&receipt) {
                continue;
            }
            let name = path.file_name().map(OsStr::to_owned).unwrap_or_default();
            if let Err(error) = deliver(receipt).await {
                let Some(status) = crate::authority::refusal(&error) else {
                    return Err(error);
                };
                // Once per receipt and refusal, not in every flush that tries it again.
                if known_refused.insert(name.clone(), status) != Some(status) {
                    tracing::warn!(
                        call_id = %call_id(&name),
                        %status,
                        "The authority refused a receipt; its call needs reconciliation"
                    );
                }
                refused.get_or_insert(error);
                continue;
            }
            if known_refused.remove(&name).is_some() {
                tracing::info!(call_id = %call_id(&name), "The authority accepted a receipt it had refused");
            }
            match self.settled {
                Settled::Archive => std::fs::rename(&path, path.with_extension("settled"))?,
                Settled::Remove => std::fs::remove_file(&path)?,
            }
            std::fs::File::open(&self.dir)?.sync_all()?;
        }
        refused.map_or(Ok(()), Err)
    }
}

/// The call an entry belongs to: its file is `<call id>.json`.
fn call_id(name: &OsStr) -> std::borrow::Cow<'_, str> {
    Path::new(name)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
}

/// The broker's outboxes for the life of the process, by the directory each resolves to.
/// A directory belongs to the tenant and the kind of receipt that first open it, and has
/// one outbox, so one `delivery` lock serialises every writer and deliverer of it,
/// however the configuration spells its path.
#[derive(Default)]
pub(crate) struct Outboxes(std::sync::Mutex<HashMap<PathBuf, (String, Arc<Outbox>)>>);

impl Outboxes {
    /// The outbox at `dir` for `tenant`'s `settled` receipts: opened the first time, the
    /// same one after, for any path that resolves to the same directory. A directory
    /// another tenant or the other kind opened is refused.
    pub fn get(&self, dir: &Path, tenant: &str, settled: Settled) -> anyhow::Result<Arc<Outbox>> {
        let mut open = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = resolve(dir)?;
        if let Some((owner, outbox)) = open.get(&dir) {
            ensure!(
                owner == tenant,
                "outbox directory belongs to another tenant in this process"
            );
            ensure!(
                outbox.settled == settled,
                "outbox directory holds the other kind of receipt in this process"
            );
            return Ok(outbox.clone());
        }
        let outbox = Arc::new(Outbox::new(dir.clone(), settled));
        open.insert(dir, (tenant.to_owned(), outbox.clone()));
        Ok(outbox)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn later() -> Instant {
        Instant::now() + std::time::Duration::from_secs(60)
    }

    #[tokio::test]
    async fn an_entry_survives_failed_delivery_and_is_delivered_once() {
        let directory = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(directory.path().join("outbox"), Settled::Remove).unwrap();
        outbox.put("a", &json!({"n":1}), |_| true).await.unwrap();
        outbox.put("b", &json!({"n":2}), |_| true).await.unwrap();
        // A repeat of a stored entry is accepted only when it is the same receipt.
        outbox
            .put("a", &json!({"n":1}), |existing| existing["n"] == 1)
            .await
            .unwrap();
        assert!(
            outbox
                .put("a", &json!({"n":9}), |existing| existing["n"] == 9)
                .await
                .is_err()
        );

        // A flush stops at the first entry its authority cannot take: both stay pending.
        let tried = AtomicUsize::new(0);
        let down = outbox
            .flush(
                |_| true,
                |_| {
                    let tried = &tried;
                    async move {
                        tried.fetch_add(1, Ordering::SeqCst);
                        Err::<(), _>(anyhow::anyhow!("authority unavailable"))
                    }
                },
                later(),
            )
            .await;
        assert!(down.is_err());
        assert_eq!(tried.load(Ordering::SeqCst), 1);

        // A new process on the same directory delivers each entry once.
        let delivered = AtomicUsize::new(0);
        let restarted = Outbox::open(directory.path().join("outbox"), Settled::Remove).unwrap();
        for _ in 0..2 {
            restarted
                .flush(
                    |_| true,
                    |_| {
                        let delivered = &delivered;
                        async move {
                            delivered.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }
                    },
                    later(),
                )
                .await
                .unwrap();
        }
        assert_eq!(delivered.load(Ordering::SeqCst), 2);
    }

    /// A receipt its authority refuses (a 4xx) stays pending at every flush without holding
    /// back the receipts behind it. An authority that answers with its own failure (a 5xx)
    /// stops the flush at the first receipt it tries.
    #[tokio::test]
    async fn a_refused_entry_stays_and_the_entries_behind_it_go_out() {
        use crate::authority::Refused;
        use reqwest::StatusCode;
        let directory = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(directory.path().join("outbox"), Settled::Remove).unwrap();
        for id in ["a", "b", "c", "d"] {
            outbox.put(id, &json!({"id":id}), |_| true).await.unwrap();
        }
        let delivered = std::sync::Mutex::new(Vec::new());
        for _ in 0..5 {
            let flushed = outbox
                .flush(
                    |_| true,
                    |entry| {
                        let delivered = &delivered;
                        async move {
                            if entry["id"] == "a" {
                                return Err(Refused(StatusCode::UNPROCESSABLE_ENTITY).into());
                            }
                            delivered.lock().unwrap().push(entry["id"].clone());
                            Ok(())
                        }
                    },
                    later(),
                )
                .await;
            assert!(flushed.is_err(), "the refused entry is reported");
        }
        let mut sent = delivered.lock().unwrap().clone();
        sent.sort_by_key(|id| id.to_string());
        assert_eq!(sent, vec![json!("b"), json!("c"), json!("d")]);
        assert!(directory.path().join("outbox/a.json").exists());

        outbox.put("e", &json!({"id":"e"}), |_| true).await.unwrap();
        let tried = AtomicUsize::new(0);
        let down = outbox
            .flush(
                |_| true,
                |_| {
                    let tried = &tried;
                    async move {
                        tried.fetch_add(1, Ordering::SeqCst);
                        Err::<(), _>(Refused(StatusCode::INTERNAL_SERVER_ERROR).into())
                    }
                },
                later(),
            )
            .await;
        assert!(down.is_err());
        assert_eq!(tried.load(Ordering::SeqCst), 1);
        assert!(directory.path().join("outbox/a.json").exists());
        assert!(directory.path().join("outbox/e.json").exists());
    }

    /// Delivers `outbox`'s entries owned by "one", each taking 30 ms, within `budget` ms.
    async fn flush_one(
        outbox: &Outbox,
        delivered: &std::sync::Mutex<Vec<Value>>,
        budget: u64,
    ) -> anyhow::Result<()> {
        outbox
            .flush(
                |entry| entry["owner"] == "one",
                |entry| async move {
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                    delivered.lock().unwrap().push(entry["owner"].clone());
                    Ok(())
                },
                Instant::now() + std::time::Duration::from_millis(budget),
            )
            .await
    }

    /// A flush delivers only the entries its owner accepts, and takes no new entry once
    /// its budget has passed; the rest goes out on the next flush.
    #[tokio::test(start_paused = true)]
    async fn a_flush_takes_only_its_owner_s_entries_and_stops_at_its_budget() {
        let directory = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(directory.path().join("outbox"), Settled::Remove).unwrap();
        for (id, owner) in [("a", "one"), ("b", "one"), ("c", "one"), ("d", "other")] {
            outbox
                .put(id, &json!({"owner":owner}), |_| true)
                .await
                .unwrap();
        }
        let delivered = std::sync::Mutex::new(Vec::new());
        // Two deliveries of 30 ms start before a 40 ms budget passes; the third waits.
        flush_one(&outbox, &delivered, 40).await.unwrap();
        assert_eq!(delivered.lock().unwrap().len(), 2);
        flush_one(&outbox, &delivered, 1000).await.unwrap();
        assert_eq!(*delivered.lock().unwrap(), vec![json!("one"); 3]);
        assert!(directory.path().join("outbox/d.json").exists());
    }

    /// Flushes `outbox` within `budget` ms, each delivery taking 30 ms: the authority
    /// refuses (422) the entries whose `id` is in `refusing` and takes the others. Returns
    /// the ids tried, in order.
    async fn flush_refusing(outbox: &Outbox, refusing: &[&str], budget: u64) -> Vec<String> {
        use crate::authority::Refused;
        let tried = std::sync::Mutex::new(Vec::new());
        let _ = outbox
            .flush(
                |_| true,
                |entry| {
                    let tried = &tried;
                    async move {
                        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                        let id = entry["id"].as_str().unwrap().to_owned();
                        tried.lock().unwrap().push(id.clone());
                        if refusing.contains(&id.as_str()) {
                            return Err(Refused(reqwest::StatusCode::UNPROCESSABLE_ENTITY).into());
                        }
                        Ok(())
                    }
                },
                Instant::now() + std::time::Duration::from_millis(budget),
            )
            .await;
        tried.into_inner().unwrap()
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    /// Receipts the authority refused earlier in this process are tried after every other
    /// receipt, so they never hold back a receipt behind them; they are still tried when
    /// the budget leaves room, and one the authority takes later is delivered and is no
    /// longer known as refused. The knowledge is in memory: a restart starts empty.
    #[tokio::test(start_paused = true)]
    async fn receipts_known_to_be_refused_go_after_the_others() {
        let directory = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(directory.path().join("outbox"), Settled::Archive).unwrap();
        let refusing = ["r1", "r2", "r3", "r4", "r5"];
        for id in refusing {
            outbox.put(id, &json!({"id":id}), |_| true).await.unwrap();
        }
        // Nothing is known yet (as after a restart): with room for two deliveries, the
        // round spends its budget on refused receipts.
        assert_eq!(flush_refusing(&outbox, &refusing, 50).await.len(), 2);
        assert_eq!(flush_refusing(&outbox, &refusing, 1000).await.len(), 5);
        for id in ["g1", "g2"] {
            outbox.put(id, &json!({"id":id}), |_| true).await.unwrap();
        }
        // More refused receipts than the budget, all known: the good ones go first.
        assert_eq!(
            sorted(flush_refusing(&outbox, &refusing, 50).await),
            ["g1", "g2"]
        );
        assert!(directory.path().join("outbox/g1.settled").exists());
        // With room, every refused receipt is tried again, once.
        assert_eq!(
            sorted(flush_refusing(&outbox, &refusing, 1000).await),
            refusing
        );
        // The authority now takes r1: it is delivered and no longer known as refused.
        let still = ["r2", "r3", "r4", "r5"];
        assert!(
            flush_refusing(&outbox, &still, 1000)
                .await
                .contains(&"r1".to_owned())
        );
        assert!(directory.path().join("outbox/r1.settled").exists());
        assert!(
            !outbox
                .delivery
                .lock()
                .await
                .contains_key(OsStr::new("r1.json"))
        );
        // A refused receipt whose file is gone is no longer known.
        std::fs::remove_file(directory.path().join("outbox/r2.json")).unwrap();
        flush_refusing(&outbox, &still, 1000).await;
        let known: HashSet<OsString> = outbox.delivery.lock().await.keys().cloned().collect();
        assert_eq!(
            known,
            HashSet::from(["r3.json", "r4.json", "r5.json"].map(OsString::from))
        );
        // A restarted process knows nothing yet.
        let restarted = Outbox::open(directory.path().join("outbox"), Settled::Archive).unwrap();
        assert!(restarted.delivery.lock().await.is_empty());
    }

    /// Each outbox orders and budgets its own receipts: one full of refused receipts does
    /// not delay another's delivery running at the same time.
    #[tokio::test(start_paused = true)]
    async fn one_outbox_s_refused_receipts_do_not_delay_another_s() {
        let directory = tempfile::tempdir().unwrap();
        let refusing = ["r1", "r2", "r3", "r4", "r5"];
        let full = Outbox::open(directory.path().join("full"), Settled::Archive).unwrap();
        for id in refusing {
            full.put(id, &json!({"id":id}), |_| true).await.unwrap();
        }
        let other = Outbox::open(directory.path().join("other"), Settled::Archive).unwrap();
        other
            .put("g1", &json!({"id":"g1"}), |_| true)
            .await
            .unwrap();
        let (full_tried, other_tried) = tokio::join!(
            flush_refusing(&full, &refusing, 50),
            flush_refusing(&other, &[], 50)
        );
        assert_eq!(full_tried.len(), 2);
        assert_eq!(other_tried, ["g1"]);
    }
}
