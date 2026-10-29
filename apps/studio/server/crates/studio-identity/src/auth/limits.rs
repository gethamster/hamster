//! Small bounded admission guard before provider calls and authentication database work.
use axum::{
    Json,
    extract::{ConnectInfo, Request},
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(60);
const CLIENT_LIMIT: u32 = 120;
const GLOBAL_LIMIT: u32 = 600;
const MAX_CLIENTS: usize = 4096;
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
static LIMITS: OnceLock<Mutex<Limits>> = OnceLock::new();
fn admit(key: String) -> bool {
    let now = Instant::now();
    let limits = LIMITS.get_or_init(|| {
        Mutex::new(Limits {
            global: Counter::fresh(now),
            clients: HashMap::new(),
        })
    });
    let Ok(mut limits) = limits.lock() else {
        return false;
    };
    limits.global.reset_expired(now);
    if limits.global.requests >= GLOBAL_LIMIT {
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
    if client.requests >= CLIENT_LIMIT {
        return false;
    }
    client.requests += 1;
    limits.global.requests += 1;
    true
}
pub(super) async fn middleware(request: Request, next: Next) -> Response {
    let key = if let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>()
    {
        format!("socket:{}", peer.ip())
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
    if admit(key) {
        return next.run(request).await;
    }
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({"error":"Too many authentication requests. Try again shortly."})),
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
