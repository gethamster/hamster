//! Bounded per-identity admission and concurrent streaming limits.
use crate::ApiError;
use axum::http::StatusCode;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

/// The admission budget for one tenant call. ForwardTcp streams (data-plane
/// traffic such as readiness probes and relay polls) have their own budget, so a
/// sandbox that keeps reconnecting cannot starve the tenant's lifecycle calls.
pub fn budget(tenant: &str, method: &str) -> String {
    if method == "ForwardTcp" {
        format!("{tenant}:forward")
    } else {
        tenant.to_owned()
    }
}

/// Fixed-window admission. Keys are only enrolled tenants or the provisioner.
#[derive(Clone)]
pub struct Limits {
    windows: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
    streams: Arc<Semaphore>,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            windows: Arc::new(Mutex::new(HashMap::new())),
            streams: Arc::new(Semaphore::new(128)),
        }
    }
}
impl Limits {
    /// Enforce 120 operations per minute for a validated budget and 128 active calls.
    pub async fn admit(&self, key: &str) -> Result<OwnedSemaphorePermit, ApiError> {
        let mut windows = self.windows.lock().await;
        windows.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(60));
        // Each identity can hold two windows: its own and its forward budget.
        if windows.len() > 2002 && !windows.contains_key(key) {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        let entry = windows.entry(key.to_owned()).or_insert((Instant::now(), 0));
        if entry.1 >= 120 {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        entry.1 += 1;
        self.streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "concurrency_limited"))
    }
}
