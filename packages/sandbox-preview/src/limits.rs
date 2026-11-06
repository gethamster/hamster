//! Fixed bounds for validated enrolled identities and concurrent response streams.
use crate::{Error, Result};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

#[derive(Clone)]
pub(crate) struct Limits {
    windows: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
    streams: Arc<Semaphore>,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            windows: Default::default(),
            streams: Arc::new(Semaphore::new(128)),
        }
    }
}
impl Limits {
    /// One of 120 calls a minute for `key`, plus a process-wide stream.
    pub async fn admit(&self, key: &str) -> Result<OwnedSemaphorePermit> {
        let mut windows = self.windows.lock().await;
        let retained = windows
            .iter()
            .filter(|(_, (start, _))| start.elapsed() < Duration::from_secs(60))
            .map(|(key, value)| (key.clone(), *value))
            .collect::<HashMap<_, _>>();
        let (start, count) = retained.get(key).copied().unwrap_or((Instant::now(), 0));
        if count >= 120 || retained.len() >= 256 && !retained.contains_key(key) {
            return Err(Error::limited());
        }
        let mut next = retained;
        next.insert(key.into(), (start, count + 1));
        *windows = next;
        self.stream()
    }

    /// A process-wide stream with no request window. Guest traffic is bounded by
    /// each preview's streams and byte caps instead, because a cap on request
    /// count blocks a normal page load.
    pub fn stream(&self) -> Result<OwnedSemaphorePermit> {
        self.streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::limited())
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
