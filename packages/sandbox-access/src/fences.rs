//! Serialize name replacement against active operations.
//!
//! Inside one process a fence is a read/write lock for each sandbox name. With a
//! directory ([`Fences::across`]) it is also a shared or exclusive lock on one file
//! for each name. A release may start the next instance of this service beside the
//! instance it replaces, on the same state directory; the file makes the fence hold
//! between the two.
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
use tokio::sync::{Mutex, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

/// Registry retains only active guards; unique names cannot grow it indefinitely.
#[derive(Clone, Default)]
pub struct Fences {
    local: Arc<Mutex<HashMap<String, Weak<RwLock<()>>>>>,
    directory: Option<Arc<PathBuf>>,
}

/// An operation holds its fence through stream completion or cancellation.
pub struct Fence {
    // Released first: when the next operation of this process has the name, this
    // operation's file is already closed.
    _file: Option<Held>,
    _local: Local,
}

enum Local {
    // Held for its lifetime only.
    Read(#[allow(dead_code)] OwnedRwLockReadGuard<()>),
    Write(#[allow(dead_code)] OwnedRwLockWriteGuard<()>),
}

impl Fences {
    /// Fences that also hold against another instance of the service that uses
    /// `directory`. Removes the files that ended instances left behind.
    pub fn across(directory: &Path) -> std::io::Result<Self> {
        fs::create_dir_all(directory)?;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            match OpenOptions::new().write(true).open(&path) {
                Ok(file) => drop(Held { file, path }),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            local: Arc::default(),
            directory: Some(Arc::new(directory.to_owned())),
        })
    }

    /// Prevent create/delete from replacing a name during a live operation. An error
    /// means the fence directory is failing; the operation must not go on.
    pub async fn acquire(
        &self,
        tenant: &str,
        sandbox: &str,
        method: &str,
    ) -> std::io::Result<Fence> {
        let key = format!("{tenant}/{sandbox}");
        let mut registry = self.local.lock().await;
        registry.retain(|_, lock| lock.strong_count() > 0);
        let lock = registry
            .get(&key)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let lock = Arc::new(RwLock::new(()));
                registry.insert(key.clone(), Arc::downgrade(&lock));
                lock
            });
        drop(registry);
        let replaces = ["CreateSandbox", "DeleteSandbox"].contains(&method);
        let local = if replaces {
            Local::Write(lock.write_owned().await)
        } else {
            Local::Read(lock.read_owned().await)
        };
        let file = match &self.directory {
            Some(directory) => {
                let path = directory.join(hex::encode(Sha256::digest(key.as_bytes())));
                // The wait is for another instance only: `local` already excludes
                // every conflicting operation of this process.
                Some(hold(path, replaces).await?)
            }
            None => None,
        };
        Ok(Fence {
            _file: file,
            _local: local,
        })
    }
}

/// One operation's lock on the file of a sandbox name.
struct Held {
    file: fs::File,
    path: PathBuf,
}

impl Held {
    /// Whether the file at the path is still the file this operation has open.
    fn current(&self) -> std::io::Result<bool> {
        let held = self.file.metadata()?;
        match fs::metadata(&self.path) {
            Ok(current) => Ok(current.ino() == held.ino() && current.dev() == held.dev()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

impl Drop for Held {
    /// The last holder removes the file, so names do not collect here. The exclusive
    /// lock is refused while any other operation, of any instance, has the file
    /// locked. An operation that has the file open and waits for the lock sees
    /// afterwards that the file is gone, and takes a new one ([`hold`]). The file is
    /// removed only while it is still the one at the path: after another holder
    /// removed it, the path may name the file of a live operation.
    fn drop(&mut self) {
        let _ = self.file.unlock();
        if self.file.try_lock().is_ok() && self.current().unwrap_or(false) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// How often an operation looks again for a lock that another instance holds. The
/// wait is a timer, not a blocked thread: a caller that goes away stops waiting, and
/// a stop of this process does not wait for the other instance.
const POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// Wait for the lock on the file at `path`: exclusive to replace the name, shared for
/// every other operation.
async fn hold(path: PathBuf, exclusive: bool) -> std::io::Result<Held> {
    loop {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        loop {
            let attempt = if exclusive {
                file.try_lock()
            } else {
                file.try_lock_shared()
            };
            match attempt {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => tokio::time::sleep(POLL).await,
                Err(fs::TryLockError::Error(error)) => return Err(error),
            }
        }
        // The last holder may have removed the file between the open and the lock.
        // A lock on a removed file excludes nobody: take the file that is there now.
        // Dropping this one removes nothing, because it is not the file at the path.
        let held = Held {
            file,
            path: path.clone(),
        };
        if held.current()? {
            return Ok(held);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const BRIEF: Duration = Duration::from_millis(300);
    const SOON: Duration = Duration::from_secs(5);

    /// Two instances of the service on one state directory, as during a release that
    /// starts the new instance beside the one it replaces.
    fn two_instances(directory: &Path) -> (Fences, Fences) {
        (
            Fences::across(directory).expect("first instance"),
            Fences::across(directory).expect("second instance"),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_name_is_not_replaced_while_the_other_instance_has_a_live_operation() {
        let directory = tempfile::tempdir().expect("state");
        let (old, new) = two_instances(directory.path());
        let stream = old
            .acquire("tenant", "sandbox", "ForwardTcp")
            .await
            .expect("stream");
        // Operations that replace nothing go on beside it, on either instance.
        let _exec = new
            .acquire("tenant", "sandbox", "ExecSandbox")
            .await
            .expect("exec");
        let _other = new
            .acquire("tenant", "other", "DeleteSandbox")
            .await
            .expect("another name");
        drop(_exec);
        let delete =
            tokio::spawn(async move { new.acquire("tenant", "sandbox", "DeleteSandbox").await });
        tokio::time::sleep(BRIEF).await;
        assert!(
            !delete.is_finished(),
            "the delete waits for the other instance's stream"
        );
        drop(stream);
        tokio::time::timeout(SOON, delete)
            .await
            .expect("the delete goes on when the stream ended")
            .expect("task")
            .expect("fence");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_operation_waits_while_the_other_instance_replaces_the_name() {
        let directory = tempfile::tempdir().expect("state");
        let (old, new) = two_instances(directory.path());
        let create = old
            .acquire("tenant", "sandbox", "CreateSandbox")
            .await
            .expect("create");
        let exec =
            tokio::spawn(async move { new.acquire("tenant", "sandbox", "ExecSandbox").await });
        tokio::time::sleep(BRIEF).await;
        assert!(
            !exec.is_finished(),
            "the operation waits for the other instance's create"
        );
        // The create was the last holder and removed the file that the operation
        // waited on. The operation must hold the file that is at the path now.
        drop(create);
        let exec = tokio::time::timeout(SOON, exec)
            .await
            .expect("the operation goes on after the create")
            .expect("task")
            .expect("fence");
        assert_eq!(
            fs::read_dir(directory.path()).expect("directory").count(),
            1
        );
        let delete =
            tokio::spawn(async move { old.acquire("tenant", "sandbox", "DeleteSandbox").await });
        tokio::time::sleep(BRIEF).await;
        assert!(
            !delete.is_finished(),
            "the operation's fence holds against the other instance"
        );
        drop(exec);
        tokio::time::timeout(SOON, delete)
            .await
            .expect("the delete goes on after the operation")
            .expect("task")
            .expect("fence");
    }

    /// A starting instance opens each file to remove the ones that ended instances
    /// left. Between its open and its removal, the last holder may remove that file
    /// and a new operation may take a new file at the same path.
    #[tokio::test]
    async fn a_file_is_not_removed_after_another_operation_took_its_place() {
        let directory = tempfile::tempdir().expect("state");
        let path = directory.path().join("name");
        fs::write(&path, b"").expect("file");
        let stale = Held {
            file: OpenOptions::new().write(true).open(&path).expect("open"),
            path: path.clone(),
        };
        fs::remove_file(&path).expect("the last holder removed it");
        let live = hold(path.clone(), false).await.expect("a new operation");
        drop(stale);
        assert!(path.exists(), "the file of the live operation stays");
        let replace = tokio::spawn(hold(path.clone(), true));
        tokio::time::sleep(BRIEF).await;
        assert!(
            !replace.is_finished(),
            "the live operation still holds the name"
        );
        drop(live);
        tokio::time::timeout(SOON, replace)
            .await
            .expect("goes on")
            .expect("task")
            .expect("fence");
    }

    /// A caller that goes away while it waits for the other instance stops waiting.
    #[tokio::test]
    async fn a_wait_for_the_other_instance_ends_with_its_caller() {
        let directory = tempfile::tempdir().expect("state");
        let (old, new) = two_instances(directory.path());
        let stream = old
            .acquire("tenant", "sandbox", "ForwardTcp")
            .await
            .expect("stream");
        let waiting = new.acquire("tenant", "sandbox", "DeleteSandbox");
        assert!(tokio::time::timeout(BRIEF, waiting).await.is_err());
        drop(stream);
        assert_eq!(
            fs::read_dir(directory.path()).expect("directory").count(),
            0,
            "the caller that went away left nothing open"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_last_holder_removes_the_file_and_the_name_can_be_fenced_again() {
        let directory = tempfile::tempdir().expect("state");
        let (old, new) = two_instances(directory.path());
        let files = || fs::read_dir(directory.path()).expect("directory").count();
        let first = old
            .acquire("tenant", "sandbox", "ExecSandbox")
            .await
            .expect("first");
        let second = new
            .acquire("tenant", "sandbox", "ExecSandbox")
            .await
            .expect("second");
        assert_eq!(files(), 1);
        drop(first);
        assert_eq!(files(), 1, "another operation still holds the name");
        drop(second);
        assert_eq!(files(), 0);
        for _ in 0..3 {
            let _held = old
                .acquire("tenant", "sandbox", "CreateSandbox")
                .await
                .expect("again");
        }
        assert_eq!(files(), 0);
    }

    /// Many operations take and leave one name at the same time on both instances.
    /// A replacement must be alone on the name each time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_replacement_is_alone_on_its_name_under_contention() {
        use std::sync::atomic::{AtomicI64, Ordering};
        let directory = tempfile::tempdir().expect("state");
        let (old, new) = two_instances(directory.path());
        // Operations on the name now; a replacement counts as a large negative.
        let live = Arc::new(AtomicI64::new(0));
        let mut tasks = Vec::new();
        for task in 0..8 {
            let fences = if task % 2 == 0 {
                old.clone()
            } else {
                new.clone()
            };
            let live = live.clone();
            tasks.push(tokio::spawn(async move {
                for round in 0..40 {
                    let replaces = (task + round) % 4 == 0;
                    let method = if replaces {
                        "DeleteSandbox"
                    } else {
                        "ExecSandbox"
                    };
                    let _fence = fences
                        .acquire("tenant", "sandbox", method)
                        .await
                        .expect("fence");
                    if replaces {
                        assert_eq!(
                            live.swap(-1_000, Ordering::SeqCst),
                            0,
                            "replaced beside a live operation"
                        );
                        tokio::task::yield_now().await;
                        assert_eq!(live.swap(0, Ordering::SeqCst), -1_000);
                    } else {
                        assert!(
                            live.fetch_add(1, Ordering::SeqCst) >= 0,
                            "ran beside a replacement"
                        );
                        tokio::task::yield_now().await;
                        live.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            }));
        }
        for task in tasks {
            tokio::time::timeout(Duration::from_secs(60), task)
                .await
                .expect("no operation waits forever")
                .expect("task");
        }
        assert_eq!(
            fs::read_dir(directory.path()).expect("directory").count(),
            0
        );
    }

    #[tokio::test]
    async fn a_starting_instance_removes_the_files_an_ended_instance_left() {
        let directory = tempfile::tempdir().expect("state");
        fs::write(directory.path().join("left-behind"), b"").expect("file");
        let live = Fences::across(directory.path()).expect("live instance");
        let _held = live
            .acquire("tenant", "sandbox", "ExecSandbox")
            .await
            .expect("held");
        let _next = Fences::across(directory.path()).expect("next instance");
        assert_eq!(
            fs::read_dir(directory.path()).expect("directory").count(),
            1,
            "the file of a live operation stays"
        );
    }

    #[tokio::test]
    async fn fences_of_one_process_need_no_directory() {
        let fences = Fences::default();
        let _first = fences
            .acquire("tenant", "sandbox", "ExecSandbox")
            .await
            .expect("first");
        let _second = fences
            .acquire("tenant", "sandbox", "ExecSandbox")
            .await
            .expect("second");
    }
}
