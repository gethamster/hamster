use axum::http::StatusCode;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

#[tokio::test]
async fn read_route_requires_provisioner_and_does_not_prepare() {
    let f = crate::test_fixture::fixture().await;
    let before =
        std::fs::read(f.app.config.state_dir.join("bindings.json")).expect("isolated test fixture");
    let response = crate::router(f.app.clone())
        .oneshot(
            Request::builder()
                .uri("/v1/tenants/tenant-new/workspace")
                .body(Body::empty())
                .expect("isolated test fixture"),
        )
        .await
        .expect("isolated test fixture");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        before,
        std::fs::read(f.app.config.state_dir.join("bindings.json")).expect("isolated test fixture")
    );
    let body = to_bytes(response.into_body(), 4096)
        .await
        .expect("isolated test fixture");
    assert!(!String::from_utf8_lossy(&body).contains("service_token"));
}
