//! Bounded per-identity admission and concurrent streaming limits.
use crate::ApiError;
use axum::http::StatusCode;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

/// Operations admitted per identity and budget in each one-minute window.
const PER_MINUTE: u32 = 120;
/// Admission windows held at once: about 1,000 identities, each in both budgets.
const MAX_WINDOWS: usize = 2002;

/// The per-minute budget an operation counts against. Port forwards have their own
/// budget: one forward opens per client connection, so a sandbox that does not
/// answer can make many, and they must not starve the tenant's lifecycle calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Budget {
    /// Every operation other than a port forward.
    Lifecycle,
    /// `ForwardTcp` streams.
    Forward,
}

impl Budget {
    pub fn for_method(method: &str) -> Self {
        if method == "ForwardTcp" {
            Self::Forward
        } else {
            Self::Lifecycle
        }
    }
}

/// Each identity's budget windows: when the window opened and what it admitted.
type Windows = HashMap<(String, Budget), (Instant, u32)>;

/// Fixed-window admission. Keys are only enrolled tenants or the provisioner.
#[derive(Clone)]
pub struct Limits {
    windows: Arc<Mutex<Windows>>,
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
    /// Enforce 120 lifecycle operations per minute for a validated identity and
    /// 128 active calls.
    pub async fn admit(&self, key: &str) -> Result<OwnedSemaphorePermit, ApiError> {
        self.admit_in(key, Budget::Lifecycle).await
    }

    /// Enforce 120 operations per minute in one budget of a validated identity,
    /// and 128 active calls in total.
    pub async fn admit_in(
        &self,
        key: &str,
        budget: Budget,
    ) -> Result<OwnedSemaphorePermit, ApiError> {
        let mut windows = self.windows.lock().await;
        windows.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(60));
        let key = (key.to_owned(), budget);
        if windows.len() >= MAX_WINDOWS && !windows.contains_key(&key) {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        let entry = windows.entry(key).or_insert((Instant::now(), 0));
        if entry.1 >= PER_MINUTE {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        entry.1 += 1;
        self.streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "concurrency_limited"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn forwards_at_their_limit_leave_lifecycle_calls_admitted() {
        let limits = Limits::default();
        for _ in 0..PER_MINUTE {
            drop(
                limits
                    .admit_in("tenant", Budget::Forward)
                    .await
                    .expect("forward within its budget"),
            );
        }
        let refused = limits
            .admit_in("tenant", Budget::Forward)
            .await
            .expect_err("forward budget spent");
        assert_eq!(refused.0, StatusCode::TOO_MANY_REQUESTS);
        for _ in 0..PER_MINUTE {
            drop(
                limits
                    .admit("tenant")
                    .await
                    .expect("lifecycle has its own budget"),
            );
        }
        let refused = limits
            .admit("tenant")
            .await
            .expect_err("lifecycle budget spent");
        assert_eq!(refused.0, StatusCode::TOO_MANY_REQUESTS);
        assert!(limits.admit_in("other", Budget::Forward).await.is_ok());
    }

    #[test]
    fn only_forward_tcp_uses_the_forward_budget() {
        assert_eq!(Budget::for_method("ForwardTcp"), Budget::Forward);
        for method in [
            "CreateSandbox",
            "DeleteSandbox",
            "ExecSandbox",
            "GetSandbox",
        ] {
            assert_eq!(Budget::for_method(method), Budget::Lifecycle);
        }
    }
}
