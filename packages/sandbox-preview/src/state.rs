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
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(crate) const SESSION_LIFETIME: Duration = Duration::from_secs(600);
pub(crate) const TICKET_LIFETIME: Duration = Duration::from_secs(60);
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
}

impl Grant {
    pub fn expired(&self) -> bool {
        self.issued.elapsed() >= SESSION_LIFETIME || self.cancel.is_cancelled()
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
        if entries.len() >= MAX_SESSIONS
            || entries
                .values()
                .filter(|e| e.grant.tenant.id == tenant.id)
                .count()
                >= 8
            || entries
                .values()
                .filter(|e| e.grant.tenant.id == tenant.id && e.grant.target.actor == target.actor)
                .count()
                >= 2
        {
            return Err(Error::limited());
        }
        let host = format!(
            "{}-{}.{}",
            config.preview_host_prefix,
            hex::encode(rand::random::<[u8; 16]>()),
            config.domain
        );
        if entries.contains_key(&host) {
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
            streams: Arc::new(tokio::sync::Semaphore::new(4)),
        });
        let mut next = entries.clone();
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
