//! Receipts that must reach their authority even when it is down or this broker restarts.
//!
//! An entry is one private file, written and synced before the first delivery attempt.
//! A worker and every later receipt deliver whatever is still pending.
use anyhow::ensure;
use serde_json::Value;
use std::{collections::HashMap, future::Future, path::PathBuf, sync::Arc};

/// What happens to an entry once it is delivered.
#[derive(Clone, Copy, PartialEq, Eq)]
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

impl Outbox {
    /// Opens `dir` as an outbox private to this user, creating it if needed.
    pub fn open(dir: PathBuf, settled: Settled) -> anyhow::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        ensure!(dir.is_absolute(), "outbox directory must be absolute");
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self::at(dir, settled))
    }

    /// An outbox in a directory that already exists.
    pub fn at(dir: PathBuf, settled: Settled) -> Self {
        Self {
            dir,
            settled,
            delivery: tokio::sync::Mutex::new(()),
        }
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

    /// Gives each pending entry to `deliver` and settles the ones it accepts. An entry
    /// it fails stays pending and does not hold back the others; the first such error
    /// is returned after every entry was tried.
    pub async fn flush<F, Fut>(&self, deliver: F) -> anyhow::Result<()>
    where
        F: Fn(Value) -> Fut,
        Fut: Future<Output = anyhow::Result<()>>,
    {
        let _delivery = self.delivery.lock().await;
        let mut failed = None;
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
            let path = entry?.path();
            let receipt: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            if let Err(error) = deliver(receipt).await {
                failed.get_or_insert(error);
                continue;
            }
            match self.settled {
                Settled::Archive => std::fs::rename(&path, path.with_extension("settled"))?,
                Settled::Remove => std::fs::remove_file(&path)?,
            }
            std::fs::File::open(&self.dir)?.sync_all()?;
        }
        failed.map_or(Ok(()), Err)
    }
}

/// The broker's outboxes: one instance per directory for the life of the process, so
/// one `delivery` lock serialises every writer and deliverer of a directory, whichever
/// tenant or table reaches it.
#[derive(Default)]
pub(crate) struct Outboxes(std::sync::Mutex<HashMap<PathBuf, Arc<Outbox>>>);

impl Outboxes {
    /// The outbox at `dir`, opened the first time the broker uses that directory.
    pub fn get(&self, dir: &std::path::Path, settled: Settled) -> anyhow::Result<Arc<Outbox>> {
        let mut open = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(outbox) = open.get(dir) {
            ensure!(
                outbox.settled == settled,
                "one outbox directory holds two kinds of receipts"
            );
            return Ok(outbox.clone());
        }
        let outbox = Arc::new(Outbox::open(dir.to_path_buf(), settled)?);
        open.insert(dir.to_path_buf(), outbox.clone());
        Ok(outbox)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

        // One entry the authority cannot take does not hold back the other.
        let delivered = AtomicUsize::new(0);
        let down = outbox
            .flush(|receipt| {
                let delivered = &delivered;
                async move {
                    ensure!(receipt["n"] == 2, "authority unavailable");
                    delivered.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            })
            .await;
        assert!(down.is_err());
        assert_eq!(delivered.load(Ordering::SeqCst), 1);

        // A new process on the same directory delivers what is left, once.
        let restarted = Outbox::at(directory.path().join("outbox"), Settled::Remove);
        for _ in 0..2 {
            restarted
                .flush(|receipt| {
                    let delivered = &delivered;
                    async move {
                        assert_eq!(receipt["n"], 1);
                        delivered.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }
                })
                .await
                .unwrap();
        }
        assert_eq!(delivered.load(Ordering::SeqCst), 2);
    }
}
