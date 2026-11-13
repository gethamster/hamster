//! Process-local HTTP counters scoped to the installed release they are sampled with.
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

#[derive(Clone, Copy, Default)]
struct Totals {
    requests: u64,
    server_errors: u64,
}

impl Totals {
    fn add(&mut self, other: Self) {
        self.requests = self.requests.saturating_add(other.requests);
        self.server_errors = self.server_errors.saturating_add(other.server_errors);
    }
}

/// A release that keeps Studio's artifact refreshes the snapshot without restarting
/// Studio, so counters restart whenever a sample names a different digest. Responses
/// since the previous sample join that digest: an error the old one never reported
/// is never dropped.
#[derive(Default)]
struct Epoch {
    digest: Option<String>,
    reported: Totals,
    unsampled: Totals,
}

pub(crate) struct Counters {
    instance: Uuid,
    epoch: Mutex<Epoch>,
}

impl Counters {
    /// This process's counters, under the instance ID `/version` reports for it.
    pub(crate) fn new() -> Self {
        Self::of(system_service_lifecycle::version::instance())
    }

    fn of(instance: Uuid) -> Self {
        Self {
            instance,
            epoch: Mutex::new(Epoch::default()),
        }
    }

    fn record(&self, status: StatusCode) {
        let mut epoch = self.epoch.lock().expect("release counters lock poisoned");
        epoch.unsampled.add(Totals {
            requests: 1,
            server_errors: status.is_server_error().into(),
        });
    }

    pub(crate) fn headers(&self, snapshot: &Snapshot, response: &mut Response) {
        let (Some(track), Some(digest)) = (snapshot.track, &snapshot.manifest_digest) else {
            return;
        };
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let totals = {
            let mut epoch = self.epoch.lock().expect("release counters lock poisoned");
            if epoch.digest.as_ref() != Some(digest) {
                epoch.digest = Some(digest.clone());
                epoch.reported = Totals::default();
            }
            let unsampled = std::mem::take(&mut epoch.unsampled);
            epoch.reported.add(unsampled);
            epoch.reported
        };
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
    let counted = !matches!(
        request.uri().path(),
        "/health" | "/healthz" | "/readyz" | "/version"
    );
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
        snapshot_for(&"a".repeat(64))
    }

    fn snapshot_for(digest: &str) -> Snapshot {
        let installed: InstalledRelease = serde_json::from_value(serde_json::json!({
            "track": "developer-preview", "release_id": "r1",
            "manifest_digest": digest, "feature_flags": {}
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
        // Two processes: each has its own instance ID.
        let first = Counters::of(Uuid::new_v4());
        assert!(response(&first, &Snapshot::default()).headers().is_empty());
        let second = Counters::of(Uuid::new_v4());
        assert_ne!(
            response(&first, &snapshot()).headers()["x-system-health-instance"],
            response(&second, &snapshot()).headers()["x-system-health-instance"],
        );
    }

    #[test]
    fn scopes_counters_to_each_installed_release() {
        let counters = Counters::new();
        let (old, new) = (snapshot_for(&"a".repeat(64)), snapshot_for(&"b".repeat(64)));
        let sample = |snapshot: &Snapshot| {
            let response = response(&counters, snapshot);
            let header = |name| response.headers()[name].to_str().unwrap().to_owned();
            (
                header("x-system-health-instance"),
                header("x-system-http-requests"),
                header("x-system-http-server-errors"),
            )
        };
        counters.record(StatusCode::INTERNAL_SERVER_ERROR);
        let (instance, requests, errors) = sample(&old);
        assert_eq!((requests.as_str(), errors.as_str()), ("1", "1"));

        // Responses after the last sample under the old release count toward the new one.
        counters.record(StatusCode::OK);
        assert_eq!(sample(&new), (instance.clone(), "1".into(), "0".into()));
        counters.record(StatusCode::BAD_GATEWAY);
        assert_eq!(sample(&new), (instance.clone(), "2".into(), "1".into()));

        counters.record(StatusCode::OK);
        counters.record(StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(sample(&old), (instance, "2".into(), "1".into()));
    }

    #[test]
    fn saturates_counters_without_wrapping_or_changing_epoch() {
        let counters = Counters::new();
        response(&counters, &snapshot());
        counters.epoch.lock().unwrap().reported = Totals {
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
