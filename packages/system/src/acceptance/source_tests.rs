use super::*;
use anyhow::bail;
use std::{cell::RefCell, collections::VecDeque, os::unix::fs::symlink};

fn driver(scope: &str) -> (tempfile::TempDir, Acceptance) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("credentials.json"),
        json!({"scope":scope}).to_string(),
    )
    .unwrap();
    let mut driver = Acceptance::new(
        scope,
        if scope == "local" { "hello" } else { "system" },
        dir.path(),
        "fixture",
    )
    .unwrap();
    let identity = json!({"run_id":"run-1","branch_ref":"refs/heads/horde/run-1"});
    if scope == "local" {
        driver.receipt["projects"]["hello"] = identity;
    } else {
        driver.receipt["identity"] = identity;
    }
    (dir, driver)
}
fn inspection(driver: &Acceptance) -> Value {
    let worker = if driver.scope == "local" {
        "11111111-1111-4111-8111-111111111111"
    } else {
        "worker-1"
    };
    json!({"task":{"status":"failed"},"steps":[{"id":"step-1","name":"implement","kind":"agent","state":"failed"}],
        "attempts":[{"id":"attempt-z","step":"step-1","worker":"old-worker","state":"failed","started":100},
                    {"id":"attempt-1","step":"step-1","worker":worker,"state":"failed","started":100}],
        "workers":[{"id":worker,"step":"step-1","status":"stopped","workspace":format!("/workspace/.horde-workspaces/{}/run-1/{worker}",driver.project_id)}]})
}
fn summary() -> Value {
    json!({"status":"blocked","steps":[{"id":"step-1","name":"implement","kind":"agent","state":"failed"}],"run":{"run_id":"run-1","branch_ref":"refs/heads/horde/run-1","head_sha":"a".repeat(40),"head_commit_sha":"a".repeat(40)}})
}

struct Mock {
    queue: RefCell<VecDeque<(&'static str, Value)>>,
    calls: RefCell<Vec<(String, Value)>>,
    bad_tree: bool,
    fail_mutation: bool,
}
impl SourceIo for Mock {
    fn bridge(&self, driver: &Acceptance, operation: &str, payload: Value) -> Result<Value> {
        self.calls
            .borrow_mut()
            .push((operation.into(), payload.clone()));
        if operation == "run_recover_step" {
            let saved = read_json(&driver.receipt_path)?;
            let pending = if driver.scope == "local" {
                &saved["recovery_requests"]["hello"]["request"]
            } else {
                &saved["recovery_request"]
            };
            assert_eq!(
                pending, &payload,
                "recovery request must be durable before mutation"
            );
            if self.fail_mutation {
                bail!("lost response");
            }
            return Ok(
                json!({"recovered":true,"task":"run-1","step":payload["step"],"branch_ref":"refs/heads/horde/run-1",
                "worker_commit_sha":"b".repeat(40),"run_head_sha":"c".repeat(40),"tree_sha":"d".repeat(40),"validation":payload["validation"],"idempotency_key":payload["idempotency_key"]}),
            );
        }
        let (expected, response) = self.queue.borrow_mut().pop_front().unwrap();
        assert_eq!(operation, expected);
        Ok(response)
    }
    fn run_state(&self, _driver: &Acceptance) -> Result<Value> {
        bail!("unexpected run state")
    }
    fn head(&self, _driver: &Acceptance, workspace: &str) -> Result<String> {
        assert!(!workspace.contains("old-worker"));
        Ok("e".repeat(40))
    }
    fn tree(&self, _driver: &Acceptance, _run: &str, _commit: &str) -> Result<String> {
        Ok(if self.bad_tree { "f" } else { "d" }.repeat(40))
    }
    fn record(
        &self,
        driver: &mut Acceptance,
        stage: &str,
        _started: Instant,
        identity: Value,
    ) -> Result<Value> {
        let current = driver.identity();
        let mut merged = current.as_object().unwrap().clone();
        merged.extend(safe_identity(&identity)?.as_object().unwrap().clone());
        if driver.scope == "local" {
            driver.receipt["projects"]["hello"] = json!(merged);
        } else {
            driver.receipt["identity"] = json!(merged);
        }
        let mut entry = safe_identity(&identity)?;
        entry["stage"] = json!(stage);
        entry["signals_observation_id"] = json!("observed");
        driver.receipt["stages"].as_array_mut().unwrap().push(entry);
        driver.save()?;
        Ok(identity)
    }
}
fn mock(driver: &Acceptance) -> Mock {
    let queue = if driver.scope == "local" {
        vec![("summary", summary()), ("inspect", inspection(driver))]
    } else {
        vec![("inspect", inspection(driver)), ("summary", summary())]
    };
    Mock {
        queue: RefCell::new(queue.into()),
        calls: RefCell::new(Vec::new()),
        bad_tree: false,
        fail_mutation: false,
    }
}

#[test]
fn seed_repository_is_idempotent_but_rejects_dirty_work_and_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("code.rs"), "code").unwrap();
    let recipe = dir.path().join("Dockerfile");
    fs::write(&recipe, "FROM scratch\n").unwrap();
    let destination = dir.path().join("seed");
    let commit = seed_repository(&destination, &source, &recipe).unwrap();
    assert!(valid_sha(&commit));
    assert_eq!(
        seed_repository(&destination, &source, &recipe).unwrap(),
        commit
    );
    fs::write(destination.join("code.rs"), "dirty").unwrap();
    assert!(seed_repository(&destination, &source, &recipe).is_err());
    symlink(&recipe, source.join("linked")).unwrap();
    assert!(seed_repository(&dir.path().join("linked-seed"), &source, &recipe).is_err());
}

#[test]
fn native_seed_preserves_source_without_requiring_or_injecting_dockerfile() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    fs::create_dir(&source)?;
    fs::write(source.join("Cargo.toml"), "[workspace]\nmembers = []\n")?;
    let script = source.join("check.sh");
    fs::write(&script, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    fs::create_dir(source.join(".git"))?;
    fs::write(source.join(".git/owner-private"), "do not copy")?;
    fs::create_dir(source.join("target"))?;
    fs::write(source.join("target/build-output"), "do not copy")?;
    let destination = dir.path().join("seed");

    let commit = seed_native_repository(&destination, &source)?;

    assert!(valid_sha(&commit));
    assert_eq!(
        fs::read(destination.join("Cargo.toml"))?,
        fs::read(source.join("Cargo.toml"))?
    );
    assert_eq!(
        fs::metadata(destination.join("check.sh"))?
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert!(!destination.join("Dockerfile").exists());
    assert!(!destination.join(".git/owner-private").exists());
    assert!(!destination.join("target").exists());
    assert_eq!(git(&destination, &["status", "--porcelain"], None)?, "");
    assert_eq!(
        git(&destination, &["branch", "--show-current"], None)?,
        "main"
    );
    Ok(())
}

#[test]
fn native_seed_preserves_existing_repository_and_refuses_dirty_or_non_git_destinations()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    fs::create_dir(&source)?;
    fs::write(source.join("code.rs"), "original source")?;
    let destination = dir.path().join("seed");
    let commit = seed_native_repository(&destination, &source)?;
    fs::write(source.join("code.rs"), "changed upstream")?;

    assert_eq!(seed_native_repository(&destination, &source)?, commit);
    assert_eq!(
        fs::read_to_string(destination.join("code.rs"))?,
        "original source"
    );
    fs::write(destination.join("code.rs"), "operator work")?;
    assert!(seed_native_repository(&destination, &source).is_err());
    assert_eq!(
        fs::read_to_string(destination.join("code.rs"))?,
        "operator work"
    );
    let unrelated = dir.path().join("unrelated");
    fs::create_dir(&unrelated)?;
    fs::write(unrelated.join("data"), "preserve")?;
    assert!(seed_native_repository(&unrelated, &source).is_err());
    assert_eq!(fs::read_to_string(unrelated.join("data"))?, "preserve");
    Ok(())
}

#[test]
fn native_seed_rejects_linked_sources_members_and_destinations() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    fs::create_dir(&source)?;
    fs::write(source.join("code.rs"), "source")?;
    let linked_source = dir.path().join("linked-source");
    symlink(&source, &linked_source)?;
    assert!(seed_native_repository(&dir.path().join("seed"), &linked_source).is_err());
    assert!(!dir.path().join("seed").exists());

    let destination = dir.path().join("original");
    let commit = seed_native_repository(&destination, &source)?;
    let linked_destination = dir.path().join("linked-destination");
    symlink(&destination, &linked_destination)?;
    assert!(seed_native_repository(&linked_destination, &source).is_err());
    assert_eq!(git(&destination, &["rev-parse", "HEAD"], None)?, commit);

    symlink(source.join("code.rs"), source.join("linked-member"))?;
    assert!(seed_native_repository(&dir.path().join("unsafe-seed"), &source).is_err());
    Ok(())
}

#[test]
fn studio_recipe_requires_two_pinned_images() {
    let good = format!(
        "FROM golang@sha256:{} AS checks\nFROM gcr.io/distroless/static-debian12@sha256:{}\n",
        "a".repeat(64),
        "b".repeat(64)
    );
    assert!(pinned_images(&good).is_ok());
    assert!(pinned_images(&good.replace("golang@sha256:", "golang:")).is_err());
    assert!(pinned_images("FROM scratch").is_err());
}

#[test]
fn worker_lookup_uses_last_attempt_and_enforces_run_workspace() {
    for scope in ["local", "standalone"] {
        let (_dir, driver) = driver(scope);
        let inspected = inspection(&driver);
        assert!(
            worker_directory(scope, &driver.project_id, "run-1", "implement", &inspected)
                .unwrap()
                .ends_with(if scope == "local" {
                    "11111111-1111-4111-8111-111111111111"
                } else {
                    "worker-1"
                })
        );
        let mut bad = inspected.clone();
        bad["workers"][0]["workspace"] = json!("/workspace/other");
        assert!(worker_directory(scope, &driver.project_id, "run-1", "implement", &bad).is_err());
        let mut bad = inspected;
        bad["attempts"][1]["state"] = json!("running");
        assert!(worker_directory(scope, &driver.project_id, "run-1", "implement", &bad).is_err());
    }
}

#[test]
fn recovery_pins_request_and_verifies_tree_before_recording() {
    for scope in ["local", "standalone"] {
        let (_dir, mut driver) = driver(scope);
        let io = mock(&driver);
        driver.recover_with(&io).unwrap();
        let calls = io.calls.borrow();
        let recovered = calls
            .iter()
            .filter(|(operation, _)| operation == "run_recover_step")
            .collect::<Vec<_>>();
        assert_eq!(recovered.len(), if scope == "local" { 1 } else { 2 });
        if scope == "standalone" {
            assert_eq!(recovered[0].1, recovered[1].1);
        }
        assert!(driver.receipt["recovery_request"].is_null());
        assert!(driver.receipt["recovery_requests"]["hello"].is_null());
        assert_eq!(driver.receipt["stages"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn lost_response_replays_durable_request_without_reselecting_worker() {
    for scope in ["local", "standalone"] {
        let (_dir, mut driver) = driver(scope);
        let mut io = mock(&driver);
        io.fail_mutation = true;
        assert!(driver.recover_with(&io).is_err());
        let original = driver.receipt.clone();
        let replay = Mock {
            queue: RefCell::new(VecDeque::new()),
            calls: RefCell::new(Vec::new()),
            bad_tree: false,
            fail_mutation: false,
        };
        driver.recover_with(&replay).unwrap();
        assert!(
            replay
                .calls
                .borrow()
                .iter()
                .all(|(operation, _)| operation == "run_recover_step")
        );
        assert!(
            !original[if scope == "local" {
                "recovery_requests"
            } else {
                "recovery_request"
            }]
            .is_null()
        );
    }
}

#[test]
fn mismatched_tree_retains_pending_request_and_never_records_success() {
    for scope in ["local", "standalone"] {
        let (_dir, mut driver) = driver(scope);
        let mut io = mock(&driver);
        io.bad_tree = true;
        assert!(driver.recover_with(&io).is_err());
        assert!(driver.receipt["stages"].as_array().unwrap().is_empty());
        assert!(
            !driver.receipt[if scope == "local" {
                "recovery_requests"
            } else {
                "recovery_request"
            }]
            .is_null()
        );
    }
}

#[test]
fn studio_recovery_rejects_active_or_uncertain_attempts_before_mutation() {
    for state in ["running", "uncertain"] {
        let (_dir, mut driver) = driver("standalone");
        let io = mock(&driver);
        io.queue.borrow_mut()[0].1["attempts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"state":state}));
        assert!(
            driver
                .recover_with(&io)
                .unwrap_err()
                .to_string()
                .contains("active or uncertain")
        );
        assert!(driver.receipt["recovery_request"].is_null());
        assert_eq!(io.calls.borrow().len(), 2);
    }
}

#[test]
fn local_recovery_rejects_wrong_run_and_branch_before_mutation() {
    for key in ["run_id", "branch_ref"] {
        let (_dir, mut driver) = driver("local");
        let io = mock(&driver);
        io.queue.borrow_mut()[0].1["run"][key] = json!("other");
        assert!(driver.recover_with(&io).is_err());
        assert!(driver.receipt["recovery_requests"]["hello"].is_null());
        assert_eq!(io.calls.borrow().len(), 1);
    }
}

#[test]
fn completed_local_recovery_clears_pending_request_after_crash() {
    let (_dir, mut driver) = driver("local");
    driver.receipt["recovery_requests"]["hello"] = json!({"run_id":"run-1","branch_ref":"refs/heads/horde/run-1","request":{"idempotency_key":"already-recorded"}});
    driver.receipt["stages"] = json!([{"stage":"agent_work_recovered","idempotency_key":"already-recorded","signals_observation_id":"observed","run_head_sha":"a".repeat(40)}]);
    let io = Mock {
        queue: RefCell::new(vec![("summary", json!({"status":"succeeded"}))].into()),
        calls: RefCell::new(Vec::new()),
        bad_tree: false,
        fail_mutation: false,
    };
    assert_eq!(
        driver.recover_with(&io).unwrap()["run_head_sha"],
        "a".repeat(40)
    );
    assert!(driver.receipt["recovery_requests"]["hello"].is_null());
    assert_eq!(io.calls.borrow().len(), 1);
}
