//! Bounded, memory-only, one-use handoffs and independent host-scoped sessions.
use crate::{
    Error, Result,
    backend::Target,
    config::{Config, Tenant},
    policy,
};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// How long a session lives after its last successful access check.
pub(crate) const SESSION_LIFETIME: Duration = Duration::from_secs(3600);
pub(crate) const TICKET_LIFETIME: Duration = Duration::from_secs(60);
/// How old the last access check may get before an active session asks Studio again.
pub(crate) const LEASE: Duration = Duration::from_secs(20);
/// Concurrent streams per preview, HTTP responses and WebSockets together.
pub(crate) const STREAMS: usize = 8;
/// How long a request waits for one of its preview's streams.
pub(crate) const STREAM_WAIT: Duration = Duration::from_secs(30);
const MAX_SESSIONS: usize = 64;

pub(crate) struct Grant {
    pub tenant: Arc<Tenant>,
    pub cookie: String,
    pub target: Target,
    pub sandbox_id: Uuid,
    pub host: String,
    pub issued: Instant,
    pub cancel: CancellationToken,
    pub streams: Arc<tokio::sync::Semaphore>,
    renewed: AtomicU64,
    used: AtomicBool,
    /// Held while a lease check runs, so concurrent requests share one check.
    pub lease: tokio::sync::Mutex<()>,
}

impl Grant {
    fn since_issued(&self) -> u64 {
        u64::try_from(self.issued.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    fn renewed_at(&self) -> Instant {
        self.issued + Duration::from_millis(self.renewed.load(Ordering::SeqCst))
    }
    pub fn expires(&self) -> Instant {
        self.renewed_at() + SESSION_LIFETIME
    }
    pub fn expired(&self) -> bool {
        Instant::now() >= self.expires() || self.cancel.is_cancelled()
    }
    /// Record a successful access check: the session lives on and the lease restarts.
    pub fn renew(&self) {
        self.renewed.store(self.since_issued(), Ordering::SeqCst);
    }
    /// The last access check is older than one lease, so the next use must check first.
    pub fn lease_due(&self) -> bool {
        self.renewed_at().elapsed() >= LEASE
    }
    pub fn touch(&self) {
        self.used.store(true, Ordering::SeqCst);
    }
    /// Whether the preview was used since the previous lease, or holds an open stream.
    pub fn take_activity(&self) -> bool {
        self.used.swap(false, Ordering::SeqCst) || self.streams.available_permits() < STREAMS
    }
}

#[derive(Clone)]
struct Entry {
    grant: Arc<Grant>,
    operation: Uuid,
    ticket: Option<String>,
    session_hash: Option<String>,
}

#[derive(Default)]
pub(crate) struct Store {
    entries: Mutex<HashMap<String, Entry>>,
}

#[derive(Serialize)]
pub(crate) struct Launch {
    pub url: String,
    pub ticket: String,
}

impl Store {
    pub fn reap(&self) -> Result<()> {
        let mut entries = self.entries.lock().map_err(|_| Error::unavailable())?;
        let retained = entries
            .iter()
            .filter_map(|(host, entry)| {
                let expired = entry.grant.expired()
                    || entry.ticket.is_some() && entry.grant.issued.elapsed() >= TICKET_LIFETIME;
                if expired {
                    entry.grant.cancel.cancel();
                    None
                } else {
                    Some((host.clone(), entry.clone()))
                }
            })
            .collect();
        *entries = retained;
        Ok(())
    }

    pub fn issue(
        &self,
        tenant: Arc<Tenant>,
        cookie: String,
        target: Target,
        sandbox_id: Uuid,
        operation: Uuid,
        config: &Config,
    ) -> Result<Launch> {
        self.reap()?;
        let mut entries = self.entries.lock().map_err(|_| Error::unavailable())?;
        if let Some(entry) = entries.values().find(|e| {
            e.grant.tenant.id == tenant.id
                && e.grant.target.actor == target.actor
                && e.operation == operation
        }) {
            let grant = &entry.grant;
            if policy::digest(&grant.cookie) != policy::digest(&cookie)
                || serde_json::to_value(&grant.target).ok() != serde_json::to_value(&target).ok()
                || grant.sandbox_id != sandbox_id
            {
                return Err(Error::conflict());
            }
            let ticket = entry.ticket.clone().ok_or_else(Error::conflict)?;
            return Ok(Launch {
                url: format!("https://{}/__preview/launch", grant.host),
                ticket,
            });
        }
        let mut next = entries.clone();
        let owned = |entries: &HashMap<String, Entry>| {
            entries
                .iter()
                .filter(|(_, e)| {
                    e.grant.tenant.id == tenant.id && e.grant.target.actor == target.actor
                })
                .min_by_key(|(_, e)| e.grant.issued)
                .map(|(host, _)| host.clone())
        };
        let count = |entries: &HashMap<String, Entry>| {
            entries
                .values()
                .filter(|e| e.grant.tenant.id == tenant.id && e.grant.target.actor == target.actor)
                .count()
        };
        // An open page has no revoke control, so opening a thread's preview again
        // replaces the member's oldest session instead of refusing.
        if target.thread.is_some()
            && count(&next) >= 2
            && let Some(oldest) = owned(&next)
            && let Some(replaced) = next.remove(&oldest)
        {
            replaced.grant.cancel.cancel();
        }
        if next.len() >= MAX_SESSIONS
            || next
                .values()
                .filter(|e| e.grant.tenant.id == tenant.id)
                .count()
                >= 8
            || count(&next) >= 2
        {
            return Err(Error::sessions_full());
        }
        let host = format!(
            "{}-{}.{}",
            config.preview_host_prefix,
            hex::encode(rand::random::<[u8; 16]>()),
            config.preview_domain
        );
        if next.contains_key(&host) {
            return Err(Error::unavailable());
        }
        let ticket = hex::encode(rand::random::<[u8; 32]>());
        let grant = Arc::new(Grant {
            tenant,
            cookie,
            target,
            sandbox_id,
            host: host.clone(),
            issued: Instant::now(),
            cancel: CancellationToken::new(),
            streams: Arc::new(tokio::sync::Semaphore::new(STREAMS)),
            renewed: AtomicU64::new(0),
            used: AtomicBool::new(false),
            lease: tokio::sync::Mutex::new(()),
        });
        next.insert(
            host.clone(),
            Entry {
                grant,
                operation,
                ticket: Some(ticket.clone()),
                session_hash: None,
            },
        );
        *entries = next;
        Ok(Launch {
            url: format!("https://{host}/__preview/launch"),
            ticket,
        })
    }

    pub fn consume(&self, host: &str, origin: &str, ticket: &str) -> Result<(Arc<Grant>, String)> {
        self.reap()?;
        let mut entries = self.entries.lock().map_err(|_| Error::unavailable())?;
        let entry = entries.get(host).ok_or_else(Error::denied)?;
        if origin != entry.grant.tenant.origin
            || ticket.len() != 64
            || entry.ticket.as_ref().is_none_or(|expected| {
                !bool::from(
                    policy::digest(expected)
                        .as_bytes()
                        .ct_eq(policy::digest(ticket).as_bytes()),
                )
            })
        {
            return Err(Error::denied());
        }
        let cookie = hex::encode(rand::random::<[u8; 32]>());
        let grant = entry.grant.clone();
        let updated = Entry {
            ticket: None,
            session_hash: Some(policy::digest(&cookie)),
            ..entry.clone()
        };
        let mut next = entries.clone();
        next.insert(host.into(), updated);
        *entries = next;
        Ok((grant, cookie))
    }

    pub fn pending(&self, host: &str, origin: &str, ticket: &str) -> Result<Arc<Grant>> {
        self.reap()?;
        let entries = self.entries.lock().map_err(|_| Error::unavailable())?;
        let entry = entries.get(host).ok_or_else(Error::denied)?;
        if origin != entry.grant.tenant.origin
            || ticket.len() != 64
            || entry.ticket.as_ref().is_none_or(|expected| {
                !bool::from(
                    policy::digest(expected)
                        .as_bytes()
                        .ct_eq(policy::digest(ticket).as_bytes()),
                )
            })
        {
            return Err(Error::denied());
        }
        Ok(entry.grant.clone())
    }

    pub fn lookup(&self, host: &str, cookie: &str) -> Result<Arc<Grant>> {
        self.reap()?;
        let entries = self.entries.lock().map_err(|_| Error::unavailable())?;
        let entry = entries.get(host).ok_or_else(Error::denied)?;
        if entry.session_hash.as_ref().is_none_or(|expected| {
            !bool::from(expected.as_bytes().ct_eq(policy::digest(cookie).as_bytes()))
        }) {
            return Err(Error::denied());
        }
        Ok(entry.grant.clone())
    }

    /// Whether `host` still has a ticket or session. One that ended was reaped.
    pub fn holds(&self, host: &str) -> Result<bool> {
        self.reap()?;
        let entries = self.entries.lock().map_err(|_| Error::unavailable())?;
        Ok(entries.contains_key(host))
    }

    pub fn revoke(&self, host: &str, tenant: &str, actor: Uuid, cookie: &str) -> Result<()> {
        self.reap()?;
        let mut entries = self.entries.lock().map_err(|_| Error::unavailable())?;
        let entry = entries.get(host).ok_or_else(Error::denied)?;
        if entry.grant.tenant.id != tenant
            || entry.grant.target.actor != actor
            || policy::digest(&entry.grant.cookie) != policy::digest(cookie)
        {
            return Err(Error::denied());
        }
        entry.grant.cancel.cancel();
        let mut next = entries.clone();
        next.remove(host);
        *entries = next;
        Ok(())
    }
}
