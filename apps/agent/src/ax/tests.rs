use super::{
    actor::Actor,
    config::{Config, REVISION},
    rpc::{Ax, hex},
    session::Remote,
};
use adam::{SandboxNetworkPolicy, SandboxRunOptions};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};

fn config(router: String, state: std::path::PathBuf) -> Config {
    Config {
        api: "http://127.0.0.1:9090".into(),
        router,
        atespace: "system-native-test".into(),
        image: format!("registry.invalid/system-ax@sha256:{}", "a".repeat(64)),
        secret: "qualification-only-master-secret-32".into(),
        api_token: None,
        state,
    }
}

#[tokio::test]
async fn real_actor_sdk_commands_files_auth_and_timeout() {
    let metadata = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metadata_address = metadata.local_addr().unwrap();
    let upstream = tokio::spawn(async move {
        axum::serve(metadata, axum::Router::new().route("/readyz", axum::routing::get(
            |query: axum::extract::Query<std::collections::BTreeMap<String, String>>| async move {
                if query.get("check").map(String::as_str) == Some("workspace") {
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                } else { axum::http::StatusCode::OK }
            }))).await.unwrap();
    });
    assert_eq!(
        super::actor::metadata_ready(&format!("http://{metadata_address}/readyz?check=workspace"))
            .await,
        503
    );
    assert_eq!(
        super::actor::metadata_ready(&format!("http://{metadata_address}/readyz")).await,
        200
    );
    upstream.abort();
    assert_eq!(
        super::actor::metadata_ready(&format!("http://{metadata_address}/readyz")).await,
        503
    );
    let root = std::env::temp_dir().join(format!("system-ax-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let ax = Ax::new(
        config(format!("http://{address}"), root.clone()),
        "test-session",
    );
    let router = Actor::new(hex(&Sha256::digest(ax.token.as_bytes())), root.clone())
        .unwrap()
        .router();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .get(format!("http://{address}/healthz"))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        client
            .get(format!("http://{address}/files?path=file"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let remote = Arc::new(Remote::new(ax).unwrap());
    let session = adam_sandbox::build_sandbox_session(remote.clone());
    session
        .set_network_policy(SandboxNetworkPolicy::DENY_ALL)
        .await
        .unwrap();
    assert!(
        session
            .set_network_policy(SandboxNetworkPolicy::ALLOW_ALL)
            .await
            .is_err()
    );
    let file = root.join("document").to_string_lossy().to_string();
    session
        .write_text_file(&file, "persisted content".into())
        .await
        .unwrap();
    assert_eq!(
        session
            .read_text_file(adam::SandboxReadTextFileOptions {
                path: file.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .unwrap(),
        "persisted content"
    );
    let result = session
        .run(SandboxRunOptions {
            cmd: "/bin/sh".into(),
            args: vec!["-c".into(), "cat; printf error >&2".into()],
            stdin: Some(bytes::Bytes::from_static(b"input")),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(result.stdout, "input");
    assert_eq!(result.stderr, "error");
    assert_eq!(result.exit_code, 0);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        session.run(SandboxRunOptions {
            cmd: "/bin/sleep".into(),
            args: vec!["10".into()],
            timeout_ms: Some(50),
            ..Default::default()
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_ne!(result.exit_code, 0);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        session.run(SandboxRunOptions {
            cmd: "/bin/sleep".into(),
            args: vec!["10".into()],
            stdin: Some(bytes::Bytes::from(vec![b'x'; 1024 * 1024])),
            timeout_ms: Some(50),
            ..Default::default()
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_ne!(result.exit_code, 0);
    for _ in 0..140 {
        assert_eq!(
            session
                .run(SandboxRunOptions {
                    cmd: "/usr/bin/true".into(),
                    ..Default::default()
                })
                .await
                .unwrap()
                .exit_code,
            0
        );
    }
    // A lost POST response can be retried with the same operation ID without executing twice.
    let id = uuid::Uuid::new_v4().to_string();
    let command = serde_json::json!({"cmd":"/bin/sh","args":["-c",format!("printf x >> '{}'",root.join("once").display())],"cwd":null,"env":{},"stdin":null,"timeoutMs":null});
    let body = serde_json::json!({"id":id,"command":command});
    for _ in 0..2 {
        remote
            .json(reqwest::Method::POST, "/processes", Some(body.clone()))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(std::fs::read(root.join("once")).unwrap(), b"x");
    remote
        .json(
            reqwest::Method::DELETE,
            &format!("/processes/{id}/release"),
            None,
        )
        .await
        .unwrap();
    assert!(
        remote
            .json(reqwest::Method::POST, "/processes", Some(body.clone()))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(root.join("once")).unwrap(), b"x");
    let mut changed = body;
    changed["command"]["cmd"] = "/bin/false".into();
    assert!(
        remote
            .json(reqwest::Method::POST, "/processes", Some(changed))
            .await
            .is_err()
    );
    server.abort();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn immutable_actor_identity_and_private_endpoints() {
    let mut value = config(
        "http://127.0.0.1:8001".into(),
        std::path::PathBuf::from("/private/state"),
    );
    value.validate().unwrap();
    assert_eq!(REVISION.len(), 40);
    let first = Ax::new(value.clone(), "session-a");
    assert_eq!(first.token, Ax::new(value.clone(), "session-a").token);
    assert_ne!(first.token, Ax::new(value.clone(), "session-b").token);
    assert!(!format!("{:?}", first.task()).contains(&first.token));
    value.router = "http://private-service:80".into();
    assert!(value.validate().is_err());
    value.router = "https://router.internal".into();
    value.image = "image:latest".into();
    assert!(value.validate().is_err());
}
