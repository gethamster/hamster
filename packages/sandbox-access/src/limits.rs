//! Bounded per-identity admission and concurrent streaming limits.
use crate::{ApiError, store::Caller};
use axum::http::StatusCode;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

/// Operations per minute for every call except ForwardTcp: lifecycle calls, the
/// provisioner, snapshot uploads, thread-image downloads, and in their own
/// window a tenant Studio's GitHub calls ([`github_budget`]).
pub const LIFECYCLE_LIMIT: u32 = 120;
/// Operations per minute for one caller role's ForwardTcp streams. The preview
/// opens a stream per proxied HTTP request and authenticates as the tenant
/// runtime, whose window it alone uses: the lifecycle owner's probes and tunnels
/// count in the owner window, and the native agent opens no ForwardTcp. This
/// limit is therefore above the lifecycle limit.
pub const FORWARD_LIMIT: u32 = 600;

/// The admission window and per-minute limit for one tenant call. ForwardTcp
/// streams (data-plane traffic such as readiness probes, relay polls and preview
/// requests) have a window per registered caller role, so neither a sandbox that
/// keeps reconnecting nor one role can starve the tenant's lifecycle calls or
/// another role's forwards. The 128-stream semaphore in [`Limits`] stays global.
pub fn budget(tenant: &str, method: &str, caller: Caller) -> (String, u32) {
    if method == "ForwardTcp" {
        let role = match caller {
            Caller::Runtime => "runtime",
            Caller::Owner => "owner",
            Caller::Studio => "studio",
        };
        (format!("{tenant}:forward:{role}"), FORWARD_LIMIT)
    } else {
        (tenant.to_owned(), LIFECYCLE_LIMIT)
    }
}

/// The admission window for one tenant Studio's `/v1/github/*` calls, kept apart
/// from its lifecycle calls. It counts calls, not the GitHub requests each makes,
/// all against the rate limit of the App the tenant uses: its own, else the
/// platform App. The App lookup makes no GitHub request and is not counted. The
/// README lists what each call makes.
pub fn github_budget(tenant: &str) -> (String, u32) {
    (format!("{tenant}:github"), LIFECYCLE_LIMIT)
}

/// The name one call spends a window under: its caller role and RPC method, as in
/// `owner:GetSandbox`. Admission runs before policy, so the method is whatever the
/// caller sent: it is cut to its first 48 ASCII letters and digits.
pub fn spender(caller: Caller, method: &str) -> String {
    let role = match caller {
        Caller::Runtime => "runtime",
        Caller::Owner => "owner",
        Caller::Studio => "studio",
    };
    let method: String = method
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(48)
        .collect();
    format!("{role}:{method}")
}

/// One open admission window: when it opened, the calls it admitted and who made them.
struct Window {
    opened: Instant,
    admitted: u32,
    /// Admitted calls by [`spender`]. At most one entry per admitted call.
    spent: HashMap<String, u32>,
    /// Whether this window's exhaustion is already logged.
    reported: bool,
}
impl Window {
    /// The window's spenders, largest first, as `owner:GetSandbox=80 studio:CreateProvider=40`.
    fn tally(&self) -> String {
        let mut spent: Vec<_> = self.spent.iter().collect();
        spent.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        spent
            .iter()
            .take(12)
            .map(|(name, calls)| format!("{name}={calls}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Fixed-window admission. Keys are only enrolled tenants or the provisioner.
#[derive(Clone)]
pub struct Limits {
    windows: Arc<Mutex<HashMap<String, Window>>>,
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
    /// Enforce `limit` operations per minute for a validated budget and 128 active calls.
    pub async fn admit(&self, key: &str, limit: u32) -> Result<OwnedSemaphorePermit, ApiError> {
        self.admit_as(key, limit, "other").await
    }

    /// [`Limits::admit`], counting the call under `spender` in its window. The first
    /// refusal of a window logs who spent it, so an exhausted tenant names its
    /// callers; a closed window logs the same tally at debug level.
    pub async fn admit_as(
        &self,
        key: &str,
        limit: u32,
        spender: &str,
    ) -> Result<OwnedSemaphorePermit, ApiError> {
        let mut windows = self.windows.lock().await;
        windows.retain(|window, state| {
            let open = state.opened.elapsed() < Duration::from_secs(60);
            if !open {
                tracing::debug!(%window, admitted = state.admitted, spent = %state.tally(), "admission window closed");
            }
            open
        });
        // Each identity can hold five windows: its own, one forward budget per
        // caller role (runtime, owner, studio), and its Studio's GitHub calls.
        // Policy rejects ForwardTcp from Studio, but admission runs before policy,
        // so a Studio key still counts.
        if windows.len() > 5002 && !windows.contains_key(key) {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        let entry = windows.entry(key.to_owned()).or_insert_with(|| Window {
            opened: Instant::now(),
            admitted: 0,
            spent: HashMap::new(),
            reported: false,
        });
        if entry.admitted >= limit {
            if !entry.reported {
                entry.reported = true;
                tracing::warn!(window = %key, limit, refused = %spender, spent = %entry.tally(), "admission window exhausted");
            }
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        entry.admitted += 1;
        *entry.spent.entry(spender.to_owned()).or_default() += 1;
        self.streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "concurrency_limited"))
    }
}
