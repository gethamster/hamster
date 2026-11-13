//! Receipts that must reach their authority even when it is down or this broker restarts.
//!
//! An entry is one private file, written and synced before the first delivery attempt.
//! A delivery round and every later receipt deliver whatever is still pending.
use anyhow::ensure;
use serde_json::Value;
use std::{
    collections::HashMap,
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
    delivery: tokio::sync::Mutex<()>,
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
            delivery: tokio::sync::Mutex::new(()),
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
    /// (a 4xx: its word on that receipt) is left pending too, and delivery goes on to the
    /// next. Any other failure (no answer, a timeout, a 5xx) stops delivery there: the
    /// authority is down. Delivery takes no further entry once `until` has passed; a
    /// delivery in flight is never cut short. What is left goes out on the next flush.
    /// The error is the first failure, when an entry of this owner stays pending.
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
        let _delivery = self.delivery.lock().await;
        let mut refused = None;
        // Archived entries must not consume the pending batch.
        for entry in std::fs::read_dir(&self.dir)?
            .filter(|entry| {
                entry.is_err()
                    || entry.as_ref().is_ok_and(|entry| {
                        entry.path().extension().is_some_and(|ext| ext == "json")
                    })
            })
            .take(1000)
        {
            if Instant::now() >= until {
                break;
            }
            let path = entry?.path();
            let receipt: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            if !owns(&receipt) {
                continue;
            }
            if let Err(error) = deliver(receipt).await {
                if !crate::authority::is_refusal(&error) {
                    return Err(error);
                }
                refused.get_or_insert(error);
                continue;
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
}
