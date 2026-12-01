//! Lightweight, privacy-safe frontend onboarding funnel beacon (`POST /api/v1/onboarding/events`).
//!
//! Accepts both pre-auth and authenticated requests (compatible with `navigator.sendBeacon`
//! and `fetch(..., { keepalive: true })`), enforces a strict event allowlist and small payload
//! cap, strips any PII, and emits structured `studio::onboarding` JSON logs carrying the
//! browser's `hamster_osid` (`onboarding_session_id`) and resolved `user_id` if signed in.

use crate::AppState;
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_PAYLOAD_BYTES: usize = 4096;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_TRACKED_CLIENTS: usize = 4096;
const CLIENT_LIMIT_PER_WINDOW: u32 = 60;
const GLOBAL_LIMIT_PER_WINDOW: u32 = 600;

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
        if now.duration_since(self.started) >= RATE_WINDOW {
            *self = Self::fresh(now);
        }
    }
}

struct BeaconLimits {
    global: Counter,
    clients: HashMap<IpAddr, Counter>,
}

static LIMITS: OnceLock<Mutex<BeaconLimits>> = OnceLock::new();

fn admit(client: Option<IpAddr>) -> bool {
    let now = Instant::now();
    let limits = LIMITS.get_or_init(|| {
        Mutex::new(BeaconLimits {
            global: Counter::fresh(now),
            clients: HashMap::new(),
        })
    });
    let Ok(mut state) = limits.lock() else {
        return false;
    };
    state.global.reset_expired(now);
    if state.global.requests >= GLOBAL_LIMIT_PER_WINDOW {
        return false;
    }
    if let Some(ip) = client {
        state
            .clients
            .retain(|_, counter| now.duration_since(counter.started) < RATE_WINDOW);
        if state.clients.len() >= MAX_TRACKED_CLIENTS && !state.clients.contains_key(&ip) {
            return false;
        }
        let counter = state
            .clients
            .entry(ip)
            .or_insert_with(|| Counter::fresh(now));
        counter.reset_expired(now);
        if counter.requests >= CLIENT_LIMIT_PER_WINDOW {
            return false;
        }
        counter.requests += 1;
    }
    state.global.requests += 1;
    true
}

async fn rate_limit(request: Request, next: Next) -> Response {
    if !admit(studio_core::http::client_address(&request)) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [
                (header::RETRY_AFTER, "60"),
                (header::CACHE_CONTROL, "no-store"),
            ],
        )
            .into_response();
    }
    next.run(request).await
}

/// Strict allowlist of client-side onboarding funnel events.
const ALLOWED_EVENTS: &[&str] = &[
    "login_viewed",
    "first_project_viewed",
    "first_project_non_admin_blocked",
    "agent_consent_viewed",
    "agent_consent_cancelled",
    "agent_connections_opened",
    "agent_kit_command_copied",
    "slack_setup_started",
    "github_setup_started",
    "client_error",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BeaconEvent {
    event: String,
    #[serde(default)]
    route: Option<String>,
    #[serde(default)]
    org_id: Option<Uuid>,
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    error_code: Option<String>,
    #[serde(default)]
    digest: Option<String>,
}

fn sanitize_token(raw: Option<&str>, max_len: usize) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | ':'))
        .take(max_len)
        .collect()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/onboarding/events", post(ingest))
        .route_layer(middleware::from_fn(rate_limit))
        .route_layer(DefaultBodyLimit::max(MAX_PAYLOAD_BYTES))
}

async fn ingest(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if body.is_empty() || body.len() > MAX_PAYLOAD_BYTES {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
        )
            .into_response();
    }
    let Ok(payload) = serde_json::from_slice::<BeaconEvent>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
        )
            .into_response();
    };
    if !ALLOWED_EVENTS.contains(&payload.event.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CACHE_CONTROL, "no-store")],
        )
            .into_response();
    }

    let user_id = crate::auth::identify_session(&state, &headers).await;
    if let Some(org_id) = payload.org_id {
        studio_core::onboarding::record_actor(user_id, Some(org_id));
    }

    let route = sanitize_token(payload.route.as_deref(), 128);
    let error_code = sanitize_token(
        payload.error_code.as_deref().or(payload.digest.as_deref()),
        64,
    );
    let user_id_str = user_id.map(|u| u.to_string()).unwrap_or_default();
    let org_id_str = payload.org_id.map(|u| u.to_string()).unwrap_or_default();
    let project_id_str = payload
        .project_id
        .map(|u| u.to_string())
        .unwrap_or_default();

    let is_warn = matches!(
        payload.event.as_str(),
        "client_error" | "first_project_non_admin_blocked" | "agent_consent_cancelled"
    );
    let outcome = if payload.event == "client_error" {
        "error"
    } else if is_warn {
        "rejected"
    } else {
        "ok"
    };

    if is_warn {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.client_event",
            client_event = %payload.event,
            channel = "browser",
            user_id = %user_id_str,
            org_id = %org_id_str,
            project_id = %project_id_str,
            route = %route,
            outcome,
            error_code = %error_code,
            "client onboarding friction event"
        );
    } else {
        tracing::info!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.client_event",
            client_event = %payload.event,
            channel = "browser",
            user_id = %user_id_str,
            org_id = %org_id_str,
            project_id = %project_id_str,
            route = %route,
            outcome,
            error_code = %error_code,
            "client onboarding event"
        );
    }

    (
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "no-store")],
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn test_app() -> Router {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let state = AppState {
            authz: Arc::new(
                crate::authz::Authorization::new(pool.clone())
                    .await
                    .unwrap(),
            ),
            pool,
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:18420".parse().unwrap(),
                database_url: "unused".into(),
                public_origin: "https://team.tryhamster.dev".into(),
                web_dir: "/nonexistent".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "test".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        router()
            .layer(axum::middleware::from_fn(
                studio_core::onboarding::middleware,
            ))
            .with_state(state)
    }

    #[tokio::test]
    async fn beacon_accepts_allowlisted_events_and_rejects_unknown_or_oversized() {
        let app = test_app().await;

        let ok_resp = app
            .clone()
            .oneshot(
                Request::post("/api/v1/onboarding/events")
                    .header("content-type", "text/plain;charset=UTF-8")
                    .body(Body::from(r#"{"event":"login_viewed","route":"/login"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::NO_CONTENT);
        assert!(ok_resp.headers().contains_key(header::SET_COOKIE));

        let bad_event = app
            .clone()
            .oneshot(
                Request::post("/api/v1/onboarding/events")
                    .body(Body::from(r#"{"event":"arbitrary_pii_event"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_event.status(), StatusCode::BAD_REQUEST);

        let extra_field = app
            .clone()
            .oneshot(
                Request::post("/api/v1/onboarding/events")
                    .body(Body::from(
                        r#"{"event":"login_viewed","email":"secret@example.com"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(extra_field.status(), StatusCode::BAD_REQUEST);

        let too_big = app
            .oneshot(
                Request::post("/api/v1/onboarding/events")
                    .body(Body::from(vec![b'a'; MAX_PAYLOAD_BYTES + 1]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn beacon_rate_limiter_enforces_per_ip_budget() {
        let ip: IpAddr = "203.0.113.42".parse().unwrap();
        for _ in 0..CLIENT_LIMIT_PER_WINDOW {
            assert!(admit(Some(ip)));
        }
        assert!(!admit(Some(ip)));
    }
}
