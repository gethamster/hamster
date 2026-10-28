//! Serialize name replacement against active operations in the single-replica broker.
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};
use tokio::sync::{Mutex, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

/// Registry retains only active guards; unique names cannot grow it indefinitely.
#[derive(Clone, Default)]
pub struct Fences(Arc<Mutex<HashMap<String, Weak<RwLock<()>>>>>);
/// An operation holds its fence through stream completion or cancellation.
pub enum Fence {
    Read(OwnedRwLockReadGuard<()>),
    Write(OwnedRwLockWriteGuard<()>),
}
impl Fences {
    /// Prevent create/delete from replacing a name during a live operation.
    pub async fn acquire(&self, tenant: &str, sandbox: &str, method: &str) -> Fence {
        let key = format!("{tenant}/{sandbox}");
        let mut registry = self.0.lock().await;
        registry.retain(|_, lock| lock.strong_count() > 0);
        let lock = registry
            .get(&key)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let lock = Arc::new(RwLock::new(()));
                registry.insert(key, Arc::downgrade(&lock));
                lock
            });
        drop(registry);
        if ["CreateSandbox", "DeleteSandbox"].contains(&method) {
            Fence::Write(lock.write_owned().await)
        } else {
            Fence::Read(lock.read_owned().await)
        }
    }
}
