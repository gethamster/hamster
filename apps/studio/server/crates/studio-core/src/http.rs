use axum::{
    extract::{ConnectInfo, Request},
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

struct Window {
    started: Instant,
    count: u32,
}
static WINDOWS: OnceLock<Mutex<HashMap<std::net::IpAddr, Window>>> = OnceLock::new();

pub async fn boundary(request: Request, next: Next) -> Response {
    let consent = request.uri().path() == "/agent-consent";
    let api =
        request.uri().path().starts_with("/api/") || request.uri().path().starts_with("/internal/");
    if let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
        let now = Instant::now();
        let admitted = match WINDOWS.get_or_init(|| Mutex::new(HashMap::new())).lock() {
            Ok(mut windows) => {
                windows.retain(|_, window| {
                    now.duration_since(window.started) < Duration::from_secs(60)
                });
                if windows.len() >= 4096 && !windows.contains_key(&peer.ip()) {
                    false
                } else {
                    let window = windows.entry(peer.ip()).or_insert(Window {
                        started: now,
                        count: 0,
                    });
                    window.count += 1;
                    window.count <= 3000
                }
            }
            Err(_) => false,
        };
        if !admitted {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [
                    (header::RETRY_AFTER, "60"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                axum::Json(serde_json::json!({"error":"Too many requests. Try again shortly."})),
            )
                .into_response();
        }
    }
    let mut response = next.run(request).await;
    if consent {
        for (name, value) in [
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'",
            ),
        ] {
            response
                .headers_mut()
                .insert(name, header::HeaderValue::from_static(value));
        }
    }
    if api {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    response
}
