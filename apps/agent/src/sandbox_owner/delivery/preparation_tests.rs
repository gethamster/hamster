//! When a start goes on without its prepared packages (`delivery/preparation.rs`).
use super::*;
use sha2::{Digest, Sha256};

const LISTING: &str = "/internal/dependency-preparations/threads/thread-1";
const IMAGE: &str = "registry.example/thread@sha256:one";
const BUILD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PACKAGES: &[u8] = b"prepared packages";

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// A build whose archive Studio lists with this size.
fn build(id: &str, size: u64) -> Value {
    json!({"build_id": id, "preparation": {"base_image": IMAGE},
        "artifacts": [{"name": "dependencies.tar.gz", "sha256": sha256(PACKAGES), "size": size}]})
}

/// A thread whose Studio lists `builds` and serves `PACKAGES` for each.
async fn thread_with(builds: Vec<Value>) -> Harness {
    let h = Harness::thread(Some(Phase::Ready), vec![]).await;
    std::fs::write(h.owner.config.root.join("execution.json"), b"{}").unwrap();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action": "thread_knowledge"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
        .mount(&h.system)
        .await;
    for id in builds.iter().filter_map(|build| build["build_id"].as_str()) {
        Mock::given(method("GET"))
            .and(path(format!(
                "{LISTING}/artifacts/{id}/{}",
                sha256(PACKAGES)
            )))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(PACKAGES))
            .mount(&h.system)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(LISTING))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"base_image": IMAGE, "preparations": builds})),
        )
        .mount(&h.system)
        .await;
    h
}

/// The paths below the listing the owner asked for: "" is the listing itself.
async fn fetched(h: &Harness) -> Vec<String> {
    let requests = h.system.received_requests().await.unwrap_or_default();
    requests
        .iter()
        .filter_map(|request| request.url.path().strip_prefix(LISTING))
        .map(str::to_owned)
        .collect()
}

/// Boots the thread's sandbox once and says whether that boot brought packages.
async fn boot_brings_packages(h: &mut Harness, sandbox: &str, generation: i64) -> bool {
    h.placement.uploads.lock().unwrap().clear();
    let activation = json!({"bindingId": BINDING_4, "threadId": THREAD, "workspaceId": THREAD,
        "key": "test-root-material-of-a-thread-boot",
        "systemPrincipal": {"issuer": "https://issuer.example", "subject": "system"},
        "agentPrincipal": {"issuer": "https://issuer.example", "subject": "agent"}});
    let binding = boot::Binding::thread(&activation, sandbox, NAME, generation).unwrap();
    h.owner.boot(THREAD, &binding, &activation).await.unwrap();
    let uploads = h.placement.uploads.lock().unwrap();
    assert!(
        uploads.iter().any(|(path, _)| path.ends_with("/ready")),
        "the boot is complete"
    );
    uploads
        .iter()
        .any(|(path, _)| path.ends_with("/dependencies/index.json"))
}

/// Foundry, December 2026: the packages of one repository weighed 2.34 GiB together. Wakes
/// downloaded up to 2 GiB of them and then used none.
#[tokio::test]
async fn packages_over_the_allowance_are_not_downloaded_at_all() {
    let each = 1_200 * 1024 * 1024;
    let mut h = thread_with(vec![build(BUILD, each), build(&"b".repeat(64), each)]).await;
    assert!(!boot_brings_packages(&mut h, SANDBOX, 4).await);
    assert_eq!(fetched(&h).await, [""], "only the listing");
}
