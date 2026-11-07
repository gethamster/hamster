//! Metadata-only retry journal for committed Adam events. Studio remains the durable consumer.
use anyhow::{Context, ensure};
use serde_json::Value;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
};

const MAX_FILES: usize = 2048;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);
static DELIVERY_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn validate_spool() -> anyhow::Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var("SYSTEM_OBSERVATION_SPOOL")
            .context("SYSTEM_OBSERVATION_SPOOL must name a private persistent directory")?,
    );
    ensure!(
        path.is_absolute(),
        "Observation spool must be an absolute persistent path"
    );
    if !path.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
    }
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.permissions().mode() & 0o077 == 0,
        "Observation spool must be a private directory without symlinks"
    );
    Ok(path)
}

fn pending_files(root: &std::path::Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut total = 0_u64;
    for item in fs::read_dir(root)? {
        let item = item?;
        let metadata = item.metadata()?;
        ensure!(
            item.file_type()?.is_file()
                && !item.file_type()?.is_symlink()
                && metadata.permissions().mode() & 0o077 == 0,
            "Unsafe observation journal entry"
        );
        total = total.saturating_add(metadata.len());
        let name = item.file_name();
        if name.to_str().is_some_and(|name| name.ends_with(".json")) {
            ensure!(
                metadata.len() <= 16 * 1024,
                "Observation record exceeds bound"
            );
            ensure!(
                metadata.modified()?.elapsed().unwrap_or_default() <= MAX_AGE,
                "Observation backlog exceeded seven days; operator reconciliation required"
            );
            files.push(item.path());
        }
        ensure!(
            total <= MAX_BYTES && files.len() <= MAX_FILES,
            "Observation journal saturated; restore broker and reconcile backlog"
        );
    }
    files.sort();
    Ok(files)
}

fn persist_at(root: &std::path::Path, envelope: &Value) -> anyhow::Result<PathBuf> {
    let existing = pending_files(root)?;
    let bytes = serde_json::to_vec(envelope)?;
    ensure!(
        bytes.len() <= 16 * 1024,
        "Observation envelope exceeds bound"
    );
    let id = envelope
        .get("operationId")
        .and_then(Value::as_str)
        .context("Observation event ID missing")?;
    let target = root.join(format!("{}.json", super::backend::digest(id)));
    if target.exists() {
        ensure!(fs::read(&target)? == bytes, "Observation identity conflict");
        return Ok(target);
    }
    let occupied = fs::read_dir(root)?.try_fold(0_u64, |bytes, entry| {
        Ok::<_, std::io::Error>(bytes + entry?.metadata()?.len())
    })?;
    ensure!(
        existing.len() < MAX_FILES && occupied + bytes.len() as u64 <= MAX_BYTES,
        "Observation journal saturated; reconcile backlog before appending"
    );
    let temporary = root.join(format!("{}.pending", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    match fs::hard_link(&temporary, &target) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(fs::read(&target)? == bytes, "Observation identity conflict")
        }
        Err(error) => return Err(error.into()),
    }
    fs::remove_file(temporary)?;
    File::open(root)?.sync_all()?;
    Ok(target)
}

async fn deliver<F, Fut>(path: PathBuf, owner: &F) -> anyhow::Result<()>
where
    F: Fn(Value) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Value>>,
{
    let envelope: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let receipt = owner(envelope).await?;
    ensure!(
        receipt.get("id").and_then(Value::as_str).is_some(),
        "Observation broker did not confirm durable receipt"
    );
    fs::remove_file(&path)?;
    File::open(path.parent().context("Observation directory missing")?)?.sync_all()?;
    Ok(())
}

async fn owner_enqueue(envelope: Value) -> anyhow::Result<Value> {
    crate::client::StudioClient::broker_execute("event.enqueue", envelope).await
}

/// Studio admits committed observations only through the System broker, whose
/// authority stays outside sandboxes. A bound minion (the team workspace or a
/// thread) can never reach it, so it journals nothing: a retry could not deliver.
/// Studio reads a minion's committed inputs from its session instead.
pub(crate) fn deliverable() -> bool {
    !crate::minion::active()
}

/// Persistence errors propagate; an unavailable owner leaves the durable journal for retry.
pub async fn enqueue(envelope: &Value) -> anyhow::Result<anyhow::Result<()>> {
    let root = validate_spool()?;
    enqueue_at(&root, envelope, &owner_enqueue).await
}

async fn enqueue_at<F, Fut>(
    root: &std::path::Path,
    envelope: &Value,
    owner: &F,
) -> anyhow::Result<anyhow::Result<()>>
where
    F: Fn(Value) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Value>>,
{
    let _delivery = DELIVERY_MUTEX.lock().await;
    let path = persist_at(root, envelope)?;
    Ok(deliver(path, owner).await)
}

pub async fn flush() -> anyhow::Result<()> {
    let root = validate_spool()?;
    flush_at(&root, &owner_enqueue).await
}

async fn flush_at<F, Fut>(root: &std::path::Path, owner: &F) -> anyhow::Result<()>
where
    F: Fn(Value) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Value>>,
{
    let _delivery = DELIVERY_MUTEX.lock().await;
    for path in pending_files(root)?.into_iter().take(100) {
        deliver(path, owner).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn concurrent_hook_and_flush_confirm_one_owner_receipt_before_removal() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = directory.path().to_path_buf();
        let envelope =
            serde_json::json!({"operationId":"same-committed-event","kind":"turn.completed"});
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hook = tokio::spawn({
            let root = root.clone();
            let calls = calls.clone();
            let entered = entered.clone();
            let release = release.clone();
            async move {
                enqueue_at(&root, &envelope, &|value| {
                    assert_eq!(value["operationId"], "same-committed-event");
                    calls.fetch_add(1, Ordering::SeqCst);
                    let entered = entered.clone();
                    let release = release.clone();
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        Ok(json!({"id":"owning-event"}))
                    }
                })
                .await
                .unwrap()
                .unwrap();
            }
        });
        entered.notified().await;
        assert_eq!(
            pending_files(&root).unwrap().len(),
            1,
            "Journal must remain until the owner confirms"
        );
        let mut flush = tokio::spawn({
            let root = root.clone();
            let calls = calls.clone();
            async move {
                flush_at(&root, &|_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok(json!({"id":"owning-event"})) }
                })
                .await
            }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut flush)
                .await
                .is_err()
        );
        release.notify_one();
        hook.await.unwrap();
        flush.await.unwrap().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(pending_files(&root).unwrap().is_empty());
        let failed = enqueue_at(&root, &json!({"operationId":"retry-event"}), &|_| async {
            Err(anyhow::anyhow!("owner unavailable"))
        })
        .await
        .unwrap();
        assert!(failed.is_err());
        assert_eq!(
            pending_files(&root).unwrap().len(),
            1,
            "No owner receipt must preserve the journal"
        );
    }
    #[test]
    fn observation_restart_keeps_one_immutable_metadata_envelope_and_rejects_conflict() {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let envelope = serde_json::json!({"operationId":"committed-event-1","kind":"turn.completed","scope":{"sessionId":"session-1"},"payload":{"eventId":"committed-event-1"}});
        let first = persist_at(directory.path(), &envelope).unwrap();
        // A new consumer reads exactly the same durable file after an interrupted broker call.
        assert_eq!(
            pending_files(directory.path()).unwrap(),
            vec![first.clone()]
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&first).unwrap()).unwrap(),
            envelope
        );
        assert_eq!(persist_at(directory.path(), &envelope).unwrap(), first);
        assert_eq!(pending_files(directory.path()).unwrap().len(), 1);
        let conflict = serde_json::json!({"operationId":"committed-event-1","kind":"different"});
        assert!(persist_at(directory.path(), &conflict).is_err());
        assert_eq!(fs::metadata(first).unwrap().permissions().mode() & 0o077, 0);
    }

    #[test]
    fn only_unbound_runtimes_deliver_committed_observations() {
        for bound in [true, false] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .env_clear()
                .arg("--ignored")
                .arg("--exact")
                .arg("channels::observations::tests::deliverable_child")
                .env("OBSERVATION_TEST_BOUND", bound.to_string());
            if bound {
                child.env(
                    "SYSTEM_MINION_CONFIG",
                    "/sandbox/.system-minion/current/binding.json",
                );
            }
            assert!(child.status().unwrap().success(), "bound={bound}");
        }
    }

    #[test]
    #[ignore = "isolated child of only_unbound_runtimes_deliver_committed_observations"]
    fn deliverable_child() {
        let bound = std::env::var("OBSERVATION_TEST_BOUND").as_deref() == Ok("true");
        assert_eq!(deliverable(), !bound);
    }
}
