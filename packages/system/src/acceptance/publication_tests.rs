use super::*;
use std::{cell::RefCell, collections::VecDeque};
fn setup(scope: &str) -> (tempfile::TempDir, Acceptance, Value) {
    let directory = tempfile::tempdir().unwrap();
    write_private(
        &directory.path().join("credentials.json"),
        &json!({"scope":scope}),
    )
    .unwrap();
    let project = if scope == "local" { "hello" } else { "system" };
    let mut driver = Acceptance::new(scope, project, directory.path(), "test").unwrap();
    let identity = json!({"run_id":"run-1","head_sha":"a".repeat(40),"tree_sha":"b".repeat(40)});
    if scope == "local" {
        driver.receipt["projects"][project] = identity;
    } else {
        driver.receipt["identity"] = identity;
        fs::create_dir_all(driver.state.join("repositories/system")).unwrap();
        fs::write(driver.state.join("repositories/system/Dockerfile"),format!("FROM golang@sha256:{} AS build\nFROM gcr.io/distroless/static-debian12@sha256:{}\n","e".repeat(64),"f".repeat(64))).unwrap();
    }
    let build = json!({"schema_version":1,"scope":scope,"project_id":driver.project_id,"project_slug":project,"component":if scope=="foundry"{json!("signals")}else{Value::Null},"run_id":"run-1","built_commit":"a".repeat(40),"tree_sha":"b".repeat(40),"platform":"linux/arm64","image":format!("registry:5000/{scope}/{project}@sha256:{}","d".repeat(64)),"artifact_digest":format!("sha256:{}","d".repeat(64)),"recipe_hash":"f".repeat(64),"wall_seconds":0.5,"reused":true});
    (directory, driver, build)
}
fn script(driver: &mut Acceptance, requests: Vec<(&str, &str, Value)>) {
    driver.test_requests = Some(RefCell::new(VecDeque::from(
        requests
            .into_iter()
            .map(|(m, p, v)| (m.into(), p.into(), v))
            .collect::<Vec<_>>(),
    )));
}
#[test]
fn publication_reuses_pins_without_admission_and_saves_private_measurement() {
    for scope in ["local", "foundry"] {
        let (_dir, mut driver, build) = setup(scope);
        script(
            &mut driver,
            vec![
                ("WORKER", "probe", json!({"reused":true})),
                ("WORKER", "publish", build.clone()),
                ("POST", "observations", json!({"id":"observation"})),
            ],
        );
        let image = format!("rust@sha256:{}", "e".repeat(64));
        let result = driver.publish(Some(&image), Some(&image)).unwrap();
        assert_eq!(
            read_json(Path::new(result["build_receipt"].as_str().unwrap())).unwrap(),
            build
        );
        assert!(driver.has_stage("built"));
        assert_eq!(driver.receipt["end_to_end_verified"], false);
        assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
    }
}
#[test]
fn new_publication_must_obtain_admission_before_worker_build() {
    let (_dir, mut driver, build) = setup("local");
    let image = format!("rust@sha256:{}", "e".repeat(64));
    script(
        &mut driver,
        vec![
            ("WORKER", "probe", json!({"reused":false})),
            ("ADMISSION", "local", json!({"admitted":false})),
        ],
    );
    assert!(driver.publish(Some(&image), Some(&image)).is_err());
    assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
    assert!(!driver.has_stage("built"));
    script(
        &mut driver,
        vec![
            ("WORKER", "probe", json!({"reused":false})),
            ("ADMISSION", "local", json!({"admitted":true})),
            ("WORKER", "publish", build),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.publish(Some(&image), Some(&image)).unwrap();
    assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
}
fn release(driver: &Acceptance, build: &Value) -> Value {
    json!({"schema_version":1,"state":"succeeded","tenant_id":"foundry","project_id":driver.project_id,"idempotency_key":"release-key","thread_id":"thread","brief_id":"brief","run_id":"run-1","branch_ref":"refs/heads/run-1","validation_id":"validation","preview_id":"preview","actor_id":"operator","commit_sha":"a".repeat(40),"validated_tree_sha":"b".repeat(40),"expected_main_head":"c".repeat(40),"merge_commit_sha":"e".repeat(40),"artifact_digest":build["image"]})
}
#[test]
fn component_promotion_requires_matching_release_and_only_certifies_success() {
    for succeeded in [false, true] {
        let (_dir, mut driver, build) = setup("foundry");
        let local = tempfile::tempdir().unwrap();
        write_private(
            &local.path().join("images.json"),
            &json!({"images":{"signals":"existing"}}),
        )
        .unwrap();
        let build_path = driver.state.join("build.json");
        write_private(&build_path, &build).unwrap();
        driver.receipt["release_key"] = json!("release-key");
        driver.receipt["build_receipt"] = json!(build_path);
        let release = release(&driver, &build);
        script(
            &mut driver,
            vec![
                ("GET", "/v1/releases/release-key", release),
                (
                    "PROMOTE",
                    "signals",
                    json!({"state":if succeeded{"succeeded"}else{"retryable_failure"},"image":format!("127.0.0.1:17450/foundry/system@sha256:{}","d".repeat(64))}),
                ),
                ("POST", "observations", json!({"id":"obs"})),
            ],
        );
        let result = driver.promote(local.path());
        assert_eq!(result.is_ok(), succeeded);
        assert_eq!(
            driver.receipt["component_promotion_verified"] == true,
            succeeded
        );
        assert_eq!(driver.receipt["end_to_end_verified"], false);
        assert!(driver.receipt["local_manifest_hash"].is_string());
        assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
    }
}
