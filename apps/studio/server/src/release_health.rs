//! Process-local HTTP counters sampled with the installed release identity.
use crate::system_updates::features::Snapshot;
use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};
use std::{
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Default)]
struct Totals {
    requests: u64,
    server_errors: u64,
}

pub(crate) struct Counters {
    instance: Uuid,
    totals: Mutex<Totals>,
}

impl Counters {
    pub(crate) fn new() -> Self {
        Self {
            instance: Uuid::new_v4(),
            totals: Mutex::new(Totals::default()),
        }
    }

    fn record(&self, status: StatusCode) {
        let mut totals = self.totals.lock().expect("release counters lock poisoned");
        totals.requests = totals.requests.saturating_add(1);
        if status.is_server_error() {
            totals.server_errors = totals.server_errors.saturating_add(1);
        }
    }

    pub(crate) fn headers(&self, snapshot: &Snapshot, response: &mut Response) {
        let (Some(track), Some(_digest)) = (snapshot.track, &snapshot.manifest_digest) else {
            return;
        };
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let totals = self.totals.lock().expect("release counters lock poisoned");
        for (name, value) in [
            ("x-system-release-track", track.as_str().to_owned()),
            ("x-system-health-instance", self.instance.to_string()),
            ("x-system-http-requests", totals.requests.to_string()),
            (
                "x-system-http-server-errors",
                totals.server_errors.to_string(),
            ),
            ("x-system-health-observed-at", now.as_secs().to_string()),
        ] {
            response.headers_mut().insert(
                name,
                HeaderValue::from_str(&value).expect("validated release health header"),
            );
        }
    }
}

pub(crate) async fn observe(
    State(counters): State<Arc<Counters>>,
    request: Request,
    next: Next,
) -> Response {
    // Probes must not manufacture application traffic or hide a quiet release.
    let counted = !matches!(request.uri().path(), "/health" | "/healthz");
    let response = next.run(request).await;
    if counted {
        counters.record(response.status());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system_updates::features::InstalledRelease;
    use axum::{Router, body::Body, middleware, routing::get};
    use tower::ServiceExt;

    fn snapshot() -> Snapshot {
        let installed: InstalledRelease = serde_json::from_value(serde_json::json!({
            "track": "developer-preview", "release_id": "r1",
            "manifest_digest": "a".repeat(64), "feature_flags": {}
        }))
        .unwrap();
        Snapshot::installed(Some(&installed.into_status().unwrap()))
    }

    fn response(counters: &Counters, snapshot: &Snapshot) -> Response {
        use axum::response::IntoResponse;
        let mut response = StatusCode::OK.into_response();
        counters.headers(snapshot, &mut response);
        response
    }

    #[tokio::test]
    async fn counts_completed_http_responses_and_excludes_probes() {
        let counters = Arc::new(Counters::new());
        let router = Router::new()
            .route("/api/ok", get(|| async { StatusCode::OK }))
            .route("/auth/fail", get(|| async { StatusCode::BAD_GATEWAY }))
            .route("/api/denied", get(|| async { StatusCode::FORBIDDEN }))
            .route("/health", get(|| async { StatusCode::OK }))
            .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
            .layer(middleware::from_fn_with_state(counters.clone(), observe));
        for path in [
            "/api/ok",
            "/auth/fail",
            "/api/denied",
            "/health",
            "/healthz",
        ] {
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .header("x-system-http-server-errors", "999")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
        }
        let response = response(&counters, &snapshot());
        assert_eq!(response.headers()["x-system-http-requests"], "3");
        assert_eq!(response.headers()["x-system-http-server-errors"], "1");
        assert_eq!(
            response.headers()["x-system-release-track"],
            "developer-preview"
        );
        assert!(
            Uuid::parse_str(
                response.headers()["x-system-health-instance"]
                    .to_str()
                    .unwrap()
            )
            .is_ok()
        );
    }

    #[test]
    fn omits_unattributed_telemetry_and_changes_identity_on_restart() {
        let first = Counters::new();
        assert!(response(&first, &Snapshot::default()).headers().is_empty());
        let second = Counters::new();
        assert_ne!(
            response(&first, &snapshot()).headers()["x-system-health-instance"],
            response(&second, &snapshot()).headers()["x-system-health-instance"],
        );
    }

    #[test]
    fn saturates_counters_without_wrapping_or_changing_epoch() {
        let counters = Counters::new();
        *counters.totals.lock().unwrap() = Totals {
            requests: u64::MAX,
            server_errors: u64::MAX,
        };
        counters.record(StatusCode::INTERNAL_SERVER_ERROR);
        let response = response(&counters, &snapshot());
        assert_eq!(
            response.headers()["x-system-http-requests"],
            u64::MAX.to_string()
        );
        assert_eq!(
            response.headers()["x-system-http-server-errors"],
            u64::MAX.to_string()
        );
    }
}
