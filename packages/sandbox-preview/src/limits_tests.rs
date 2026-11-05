use super::*;
use crate::tests::{activate, fixture, issue};
use axum::{body::Body, http::Request, http::StatusCode};
use std::sync::atomic::Ordering;
use tower::ServiceExt;

#[tokio::test(start_paused = true)]
async fn control_windows_and_stream_limits_stay_finite_and_expire_without_credential_rotation() {
    let limits = Limits::default();
    for _ in 0..120 {
        drop(limits.admit("tenant").await.expect("within rate"));
    }
    assert!(limits.admit("tenant").await.is_err());
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(limits.admit("tenant").await.is_ok());
    let mut permits = Vec::new();
    for key in 0..128 {
        permits.push(
            limits
                .admit(&format!("preview-{key}"))
                .await
                .expect("within concurrency"),
        );
    }
    assert!(limits.admit("next").await.is_err());
    assert!(
        limits.stream().is_err(),
        "guest streams share the process bound"
    );
    drop(permits);
    assert!(limits.admit("next").await.is_ok());
    for key in 128..300 {
        drop(limits.admit(&format!("preview-{key}")).await.ok());
    }
    assert!(limits.admit("new-key").await.is_err());
}

fn guest(host: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .uri("/asset.js")
        .header("host", host)
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("guest request")
}

#[tokio::test]
async fn a_page_load_of_many_files_meets_no_request_window() {
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    for _ in 0..300 {
        let response = crate::public_router(f.app.clone())
            .oneshot(guest(&host, &cookie))
            .await
            .expect("HTTP");
        assert_eq!(response.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn one_preview_holds_at_most_eight_streams() {
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    f.backend.stalled.store(true, Ordering::SeqCst);
    let mut open = Vec::new();
    for _ in 0..crate::state::STREAMS {
        let response = crate::public_router(f.app.clone())
            .oneshot(guest(&host, &cookie))
            .await
            .expect("HTTP");
        assert_eq!(response.status(), StatusCode::OK);
        open.push(response);
    }
    let response = crate::public_router(f.app.clone())
        .oneshot(guest(&host, &cookie))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    open.pop();
    let response = crate::public_router(f.app.clone())
        .oneshot(guest(&host, &cookie))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::OK);
}
