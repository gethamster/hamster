use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

async fn put(app: &App, tenant: &str, token: Option<&str>, value: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("PUT")
        .uri(format!("/v1/tenants/{tenant}/workspace/studio-trust"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = crate::router(app.clone())
        .oneshot(
            request
                .body(Body::from(
                    serde_json::to_vec(&value).expect("fixture JSON"),
                ))
                .expect("fixture request"),
        )
        .await
        .expect("route response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536)
        .await
        .expect("bounded response");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn replacement(dir: &std::path::Path) -> String {
    let cert = dir.join("replacement.crt");
    let result = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-384",
            "-sha384",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=studio-trust-test",
            "-keyout",
            dir.join("replacement.key").to_str().expect("fixture path"),
            "-out",
            cert.to_str().expect("fixture path"),
        ])
        .output()
        .expect("certificate fixture");
    assert!(result.status.success(), "P384 fixture generation");
    std::fs::read_to_string(cert).expect("public certificate")
}

#[tokio::test]
async fn studio_trust_rotation_is_authenticated_atomic_and_idempotent() {
    let f = crate::test_fixture::fixture().await;
    let token = crate::provision::local_provisioner_tests::google_token(&f).await;
    let before = f
        .app
        .store
        .binding("tenant-a")
        .expect("stored binding")
        .expect("enrolled tenant");
    let registration = f
        .app
        .store
        .registration("tenant-a")
        .expect("stored registration");
    f.app
        .store
        .set_compute_suspended("tenant-a", true)
        .expect("admission gate");
    let old = before.studio_ca_pem.as_deref().expect("old trust");
    let new = replacement(f._dir.path());
    let overlap = format!("{old}\n{new}");
    let body = json!({"expected_sha256":fingerprint(old),"studio_ca_pem":overlap});
    assert_eq!(
        put(&f.app, "tenant-a", None, body.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        put(
            &f.app,
            "tenant-a",
            Some(&token),
            json!({"expected_sha256":"0".repeat(64),"studio_ca_pem":overlap})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.app.store.binding("tenant-a").expect("binding"),
        Some(before.clone())
    );
    let (status, result) = put(&f.app, "tenant-a", Some(&token), body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(
        result,
        json!({"tenant_id":"tenant-a","studio_ca_sha256":fingerprint(&overlap)})
    );
    let after = f
        .app
        .store
        .binding("tenant-a")
        .expect("binding")
        .expect("tenant");
    assert_eq!(
        after,
        crate::store::Binding {
            studio_ca_pem: Some(overlap.clone()),
            ..before.clone()
        }
    );
    assert_eq!(
        f.app.store.registration("tenant-a").expect("registration"),
        registration
    );
    assert!(f.app.store.compute_suspended("tenant-a").expect("gate"));
    let stored =
        std::fs::read(f.app.config.state_dir.join("bindings.json")).expect("durable state");
    assert_eq!(
        put(&f.app, "tenant-a", Some(&token), body).await.0,
        StatusCode::OK
    );
    assert_eq!(
        std::fs::read(f.app.config.state_dir.join("bindings.json")).expect("durable state"),
        stored
    );
    let (status, result) = put(
        &f.app,
        "tenant-a",
        Some(&token),
        json!({"expected_sha256":fingerprint(&overlap),"studio_ca_pem":new}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["studio_ca_sha256"], fingerprint(&new));
    assert_eq!(
        put(
            &f.app,
            "tenant-a",
            Some(&token),
            json!({"expected_sha256":fingerprint(old),"studio_ca_pem":overlap})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    // Ordinary enrollment still cannot replace a stored trust pin.
    assert!(f.app.store.publish(before).is_err());
}

#[tokio::test]
async fn studio_trust_rotation_rejects_invalid_input_without_writes() {
    let f = crate::test_fixture::fixture().await;
    let token = crate::provision::local_provisioner_tests::google_token(&f).await;
    let before =
        std::fs::read(f.app.config.state_dir.join("bindings.json")).expect("durable state");
    let valid = replacement(f._dir.path());
    for pem in [
        String::new(),
        "not a certificate".into(),
        format!("comment\n{valid}"),
        format!("{valid}\n-----BEGIN PRIVATE KEY-----"),
        "x".repeat(65537),
        valid.repeat(17),
    ] {
        let (status, response) = put(
            &f.app,
            "tenant-a",
            Some(&token),
            json!({"expected_sha256":"0".repeat(64),"studio_ca_pem":pem}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    }
    assert_eq!(
        put(
            &f.app,
            "tenant-a",
            Some(&token),
            json!({"expected_sha256":"bad","studio_ca_pem":valid})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put(
            &f.app,
            "tenant-a",
            Some(&token),
            json!({"expected_sha256":"0".repeat(64),"studio_ca_pem":valid,"team_namespace":"other"})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        put(
            &f.app,
            "missing",
            Some(&token),
            json!({"expected_sha256":"0".repeat(64),"studio_ca_pem":valid})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        std::fs::read(f.app.config.state_dir.join("bindings.json")).expect("durable state"),
        before
    );
}
