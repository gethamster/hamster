//! Small bounded admission guard before provider calls and authentication database work.
use axum::{
    Json,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(60);
const MAX_CLIENTS: usize = 4096;
/// Requests per window for one caller and for everyone.
struct Budget {
    client: u32,
    global: u32,
}
const AUTHENTICATION: Budget = Budget {
    client: 120,
    global: 600,
};
/// Anonymous OAuth client registration has its own, smaller budget, so a burst of
/// registrations cannot turn away people signing in.
const REGISTRATION: Budget = Budget {
    client: 10,
    global: 60,
};
/// Fetching an agent's client metadata document is an outbound request anyone can cause by
/// opening an authorization URL, so it is bounded for each document host and for everyone.
const DOCUMENT_FETCH: Budget = Budget {
    client: 10,
    global: 60,
};
// Repository traffic is independent of interactive sign-in. Clients behind one
// address (an office, or every client behind a proxy Studio does not run) share
// it, so the presented credential is the per-client key; without one, the client
// address is.
const GIT: Budget = Budget {
    client: 1200,
    global: 12000,
};
/// The device sign-in: new codes from one client address, and codes one member tries on the
/// approval page. A user code has 20^8 values and lives 10 minutes, so ten tries a minute
/// cannot find another person's code.
const DEVICE: Budget = Budget {
    client: 10,
    global: 120,
};
const DEVICE_LOOKUP: Budget = Budget {
    client: 10,
    global: 600,
};
struct Counter {
    started: Instant,
    requests: u32,
}
impl Counter {
    fn fresh(now: Instant) -> Self {
        Self {
            started: now,
            requests: 0,
        }
    }
    fn reset_expired(&mut self, now: Instant) {
        if now.duration_since(self.started) >= WINDOW {
            *self = Self::fresh(now);
        }
    }
}
struct Limits {
    global: Counter,
    clients: HashMap<String, Counter>,
}
static AUTHENTICATION_LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
static REGISTRATION_LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
static GIT_LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
static DOCUMENT_FETCH_LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
static DEVICE_LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
static DEVICE_LOOKUP_LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
fn admit(limits: &OnceLock<Mutex<Limits>>, budget: &Budget, key: String) -> bool {
    let now = Instant::now();
    let limits = limits.get_or_init(|| {
        Mutex::new(Limits {
            global: Counter::fresh(now),
            clients: HashMap::new(),
        })
    });
    let Ok(mut limits) = limits.lock() else {
        return false;
    };
    limits.global.reset_expired(now);
    if limits.global.requests >= budget.global {
        return false;
    }
    limits
        .clients
        .retain(|_, value| now.duration_since(value.started) < WINDOW);
    if !limits.clients.contains_key(&key) && limits.clients.len() >= MAX_CLIENTS {
        return false;
    }
    let client = limits
        .clients
        .entry(key)
        .or_insert_with(|| Counter::fresh(now));
    if client.requests >= budget.client {
        return false;
    }
    client.requests += 1;
    limits.global.requests += 1;
    true
}
pub(super) async fn middleware(request: Request, next: Next) -> Response {
    limit(
        request,
        next,
        &AUTHENTICATION_LIMITS,
        &AUTHENTICATION,
        false,
        "Too many authentication requests. Try again shortly.",
    )
    .await
}
pub(crate) async fn registration(request: Request, next: Next) -> Response {
    limit(
        request,
        next,
        &REGISTRATION_LIMITS,
        &REGISTRATION,
        false,
        "Too many client registrations. Try again shortly.",
    )
    .await
}
pub(crate) async fn device(request: Request, next: Next) -> Response {
    limit(
        request,
        next,
        &DEVICE_LIMITS,
        &DEVICE,
        false,
        "Too many Git sign-in codes were asked for. Try again in a minute.",
    )
    .await
}
/// Whether the member may try one more user code on the device approval page now.
pub(crate) fn admit_device_lookup(user: uuid::Uuid) -> bool {
    admit(
        &DEVICE_LOOKUP_LIMITS,
        &DEVICE_LOOKUP,
        format!("user:{user}"),
    )
}
/// Whether Studio may fetch one more client metadata document from `host` now.
pub(crate) fn admit_document_fetch(host: &str) -> bool {
    admit(
        &DOCUMENT_FETCH_LIMITS,
        &DOCUMENT_FETCH,
        format!("host:{host}"),
    )
}
pub(super) async fn git(request: Request, next: Next) -> Response {
    limit(
        request,
        next,
        &GIT_LIMITS,
        &GIT,
        true,
        "Too many Git requests. Try again shortly.",
    )
    .await
}
/// Failed Git token checks from one client address: after this many in a minute, every Git
/// token from that address is refused until the minute ends.
const GIT_FAILURES: Budget = Budget {
    client: 20,
    global: 600,
};
static GIT_FAILURE_LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
/// Whether `client` used up its failed Git token checks for this minute.
pub(crate) fn git_failures_exceeded(client: &str) -> bool {
    let now = Instant::now();
    let Some(limits) = GIT_FAILURE_LIMITS.get() else {
        return false;
    };
    let Ok(limits) = limits.lock() else {
        return true;
    };
    let global = now.duration_since(limits.global.started) < WINDOW
        && limits.global.requests >= GIT_FAILURES.global;
    global
        || limits.clients.get(client).is_some_and(|counter| {
            now.duration_since(counter.started) < WINDOW && counter.requests >= GIT_FAILURES.client
        })
}
/// Counts one failed Git token check from `client`.
pub(crate) fn record_git_failure(client: &str) {
    admit(&GIT_FAILURE_LIMITS, &GIT_FAILURES, client.to_owned());
}
async fn limit(
    request: Request,
    next: Next,
    limits: &OnceLock<Mutex<Limits>>,
    budget: &Budget,
    credential_key: bool,
    message: &str,
) -> Response {
    let credential = credential_key
        .then(|| {
            request
                .headers()
                .get(header::AUTHORIZATION)
                .or_else(|| request.headers().get(header::COOKIE))
        })
        .flatten()
        .filter(|value| value.as_bytes().len() <= 8192);
    let key = if let Some(value) = credential {
        format!(
            "credential:{}",
            hex::encode(Sha256::digest(value.as_bytes()))
        )
    } else if let Some(client) = studio_core::http::client_address(&request) {
        format!("client:{client}")
    } else if let Some(cookie) = request.headers().get(header::COOKIE) {
        // A fallback for in-process routers; the global cap prevents arbitrary-cookie churn.
        if cookie.as_bytes().len() > 8192 {
            "anonymous".to_owned()
        } else {
            format!("cookie:{}", hex::encode(Sha256::digest(cookie.as_bytes())))
        }
    } else {
        "anonymous".to_owned()
    };
    if admit(limits, budget, key) {
        return next.run(request).await;
    }
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "error": message })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, "60".parse().unwrap());
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
