use super::super::core::write_private;
use super::*;
use std::{cell::RefCell, collections::VecDeque};

#[path = "flow_http_tests.rs"]
mod http;

fn setup(scope: &str) -> (tempfile::TempDir, Acceptance) {
    let directory = tempfile::tempdir().unwrap();
    write_private(&directory.path().join("credentials.json"),&json!({"scope":scope,"human":"private-token-never-in-output-123456","signals":"signals-token-private-123456789"})).unwrap();
    let mut driver = Acceptance::new(
        scope,
        if scope == "local" { "hello" } else { "system" },
        directory.path(),
        "test",
    )
    .unwrap();
    let identity = json!({"run_id":"run-1","branch_ref":"refs/heads/run-1","head_sha":"a".repeat(40),"tree_sha":"b".repeat(40),"expected_main_head":"c".repeat(40),"artifact_digest":format!("registry:5000/{scope}/{}@sha256:{}",driver.project,"d".repeat(64))});
    if scope == "local" {
        driver.receipt["projects"]["hello"] = identity;
    } else {
        driver.receipt["identity"] = identity;
    }
    (directory, driver)
}
fn script(driver: &mut Acceptance, requests: Vec<(&str, &str, Value)>) {
    driver.test_requests = Some(RefCell::new(VecDeque::from(
        requests
            .into_iter()
            .map(|(m, p, v)| (m.into(), p.into(), v))
            .collect::<Vec<_>>(),
    )));
}
fn drained(driver: &Acceptance) {
    assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
}
fn run_state(driver: &Acceptance) -> Value {
    json!({"run_id":"run-1","branch_ref":"refs/heads/run-1","head_commit_sha":"a".repeat(40),"validated_sha":"a".repeat(40),"validation_id":"validation-1","preview":{"commit_sha":"a".repeat(40),"artifact_digest":driver.identity()["artifact_digest"],"preview_id":"preview-1","url":"http://127.0.0.1:17430","stale":false}})
}
fn app_identity(driver: &Acceptance) -> Value {
    json!({"project":"hello","built_commit":"a".repeat(40),"image_digest":driver.identity()["artifact_digest"]})
}

#[test]
fn checkpoint_rejects_foreign_artifact_before_mutating_delivery() {
    let (_dir, mut driver) = setup("local");
    script(&mut driver, vec![]);
    assert!(driver.checkpoint(&json!({"scope":"standalone"})).is_err());
    drained(&driver);
    let identity = driver.identity();
    let build = json!({"schema_version":1,"scope":"local","project_id":driver.project_id,"project_slug":"hello","run_id":"run-1","built_commit":identity["head_sha"],"tree_sha":identity["tree_sha"],"platform":"linux/arm64","image":identity["artifact_digest"]});
    script(
        &mut driver,
        vec![
            ("POST", "run_checkpoint", json!({"validation_id":"v"})),
            ("POST", "run_publish", json!({})),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.checkpoint(&build).unwrap();
    drained(&driver);
    assert_eq!(driver.identity()["validation_id"], "v");
}
#[test]
fn direct_submission_replay_must_keep_exact_run() {
    let (_dir, mut driver) = setup("local");
    script(
        &mut driver,
        vec![
            (
                "POST",
                "run-submissions",
                json!({"run_id":"r1","branch_ref":"refs/heads/r1"}),
            ),
            (
                "POST",
                "run-submissions",
                json!({"run_id":"r2","branch_ref":"refs/heads/r2"}),
            ),
        ],
    );
    assert!(driver.submit().is_err());
    drained(&driver);
    assert!(driver.receipt["stages"].as_array().unwrap().is_empty());
}
#[test]
fn release_verifies_runtime_provenance_and_replay_before_success() {
    let (_dir, mut driver) = setup("local");
    let run = run_state(&driver);
    let app = app_identity(&driver);
    let released = json!({"run_id":"run-1","state":"succeeded","commit_sha":"a".repeat(40),"validated_tree_sha":"b".repeat(40),"merge_commit_sha":"e".repeat(40),"artifact_digest":driver.identity()["artifact_digest"]});
    script(
        &mut driver,
        vec![
            ("GET", "/runs/run-1?", run),
            ("GET", "/healthz", json!({})),
            ("GET", "/identity", app.clone()),
            ("POST", "/accept", json!({})),
            ("POST", "/promote", released.clone()),
            ("GET", "/healthz", json!({})),
            ("GET", "/identity", app),
            ("POST", "/promote", released),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.release(0).unwrap();
    drained(&driver);
    assert!(driver.has_stage("released"));
    assert_eq!(driver.receipt["end_to_end_verified"], false);
}
#[test]
fn mismatched_runtime_prevents_acceptance_and_promotion() {
    let (_dir, mut driver) = setup("local");
    let run = run_state(&driver);
    script(
        &mut driver,
        vec![
            ("GET", "/runs/run-1?", run),
            ("GET", "/healthz", json!({})),
            (
                "GET",
                "/identity",
                json!({"project":"another","built_commit":"a".repeat(40)}),
            ),
        ],
    );
    assert!(driver.release(0).is_err());
    drained(&driver);
    assert!(!driver.has_stage("released"));
}
#[test]
fn pending_worker_does_not_resubmit_or_claim_completion() {
    let (_dir, mut driver) = setup("local");
    script(
        &mut driver,
        vec![("POST", "summary", json!({"status":"running"}))],
    );
    assert!(
        driver
            .wait_worker(0)
            .unwrap_err()
            .downcast_ref::<Pending>()
            .is_some()
    );
    drained(&driver);
    assert!(!driver.has_stage("worker_completed"));
}
#[test]
fn discovery_resumes_saved_session_without_second_submission() {
    let (_dir, mut driver) = setup("local");
    driver.receipt["projects"]["hello"]["session_id"] = json!("saved-session");
    let events = format!(
        "{}\n{}\n",
        json!({"type":"action.result","data":{"status":"completed","result":{"toolName":"submit_run","output":{"run_id":"run-1","branch_ref":"refs/heads/run-1"}}}}),
        json!({"type":"turn.completed"})
    );
    script(
        &mut driver,
        vec![
            ("GET", "saved-session/stream", json!(events)),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.agent(0, false).unwrap();
    drained(&driver);
    assert!(driver.has_stage("discover_agent_submitted"));
}
#[test]
fn legacy_model_agent_sets_authorized_project_headers_and_current_tool_input() {
    let (_dir, mut driver) = setup("local");
    let message = format!(
        "Invoke submit_run exactly once with {}. Use this selected project and its existing source repository. Reuse this same idempotency_key to reconcile an uncertain response; keep the durable Run branch.",
        json!({"objective":OBJECTIVES[0],"idempotency_key":"test-hello"})
    );
    let headers = json!({"X-Adam-Tenant":"local","X-Adam-Project":driver.project_id});
    let events = format!(
        "{}\n{}\n",
        json!({"type":"action.result","data":{"status":"completed","result":{"toolName":"submit_run","output":{"run_id":"run-1","branch_ref":"refs/heads/run-1"}}}}),
        json!({"type":"turn.completed"})
    );
    script(
        &mut driver,
        vec![
            (
                "POST",
                "/eve/v1/session",
                json!({"__expected_headers":headers,"__expected_payload":{"message":message},"response":{"sessionId":"session-1"}}),
            ),
            ("POST", "observations", json!({"id":"requested"})),
            (
                "GET",
                "session-1/stream",
                json!({"__expected_headers":headers,"response":events}),
            ),
            ("POST", "observations", json!({"id":"submitted"})),
        ],
    );
    driver.agent(0, false).unwrap();
    drained(&driver);
}
#[test]
fn initial_studio_agent_requires_explicit_model_permission_and_workspace() {
    let (_dir, mut driver) = setup("standalone");
    script(&mut driver, vec![]);
    assert!(driver.agent(0, false).is_err());
    assert!(driver.agent(0, true).is_err());
    drained(&driver);
}
#[test]
fn malformed_command_options_do_not_trigger_work() {
    assert!(options(&["--unknown".into(), "x".into()]).is_err());
    assert!(options(&["--key".into()]).is_err());
    assert!(options(&["--key".into(), "a".into(), "--key".into(), "b".into()]).is_err());
    assert!(run(&[]).is_err());
}

#[test]
fn studio_wait_keeps_branch_identity_and_records_agent_stage() {
    let (_dir, mut driver) = setup("standalone");
    script(
        &mut driver,
        vec![(
            "POST",
            "summary",
            json!({"status":"succeeded","run":{"branch_ref":"refs/heads/foreign","head_commit_sha":"f".repeat(40)}}),
        )],
    );
    assert!(driver.wait_worker(0).is_err());
    drained(&driver);
    script(
        &mut driver,
        vec![
            (
                "POST",
                "summary",
                json!({"status":"succeeded","run":{"branch_ref":"refs/heads/run-1","head_commit_sha":"f".repeat(40)}}),
            ),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.wait_worker(0).unwrap();
    assert!(driver.has_stage("agent_change_committed"));
    drained(&driver);
}
#[test]
fn integration_uses_live_expected_main_and_exact_branch_head() {
    let (_dir, mut driver) = setup("local");
    script(
        &mut driver,
        vec![
            (
                "POST",
                "run_main_head",
                json!({"expected_main_head":"f".repeat(40)}),
            ),
            (
                "POST",
                "summary",
                json!({"run":{"head_commit_sha":"a".repeat(40)}}),
            ),
            (
                "POST",
                "run_integrate_main",
                json!({"__expected_payload":{"expected_head":"a".repeat(40),"expected_main_head":"f".repeat(40)},"response":{"head_sha":"d".repeat(40),"tree_sha":"b".repeat(40)}}),
            ),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.integrate().unwrap();
    drained(&driver);
    assert_eq!(driver.identity()["head_sha"], "d".repeat(40));
}

fn feedback_run(driver: &mut Acceptance, delivered: bool) -> Value {
    let target = "a".repeat(40);
    let feedback_id = format!("test-{}-feedback", driver.project);
    if driver.scope == "local" {
        driver.receipt["feedback_baselines"]["hello"] =
            json!({"target_commit_sha":target,"agent_steps":["implement","review"]});
    } else {
        driver.receipt["feedback_prior_steps"] = json!(["implement", "review"]);
        driver.receipt["stages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"stage":"feedback","target_commit_sha":target}));
    }
    json!({"run_id":"run-1","branch_ref":"refs/heads/run-1","head_commit_sha":target,"feedback":[{"feedback_id":feedback_id,"target_commit_sha":target,"delivery_state":if delivered{"delivered"}else{"pending"}}]})
}
#[test]
fn native_feedback_wake_prevents_a_duplicate_explicit_step() {
    for scope in ["local", "standalone"] {
        let (_dir, mut driver) = setup(scope);
        let run = feedback_run(&mut driver, true);
        script(
            &mut driver,
            vec![
                ("GET", "/runs/run-1?", run),
                (
                    "POST",
                    "inspect",
                    json!({"steps":[{"name":"implement.followup-aabbccdd"}],"workers":[]}),
                ),
                ("POST", "observations", json!({"id":"obs"})),
            ],
        );
        driver.continue_feedback(0).unwrap();
        drained(&driver);
        assert_eq!(driver.identity()["revision_source"], "horde_wake");
    }
}
#[test]
fn undelivered_and_notified_feedback_cannot_schedule_explicit_work() {
    for scope in ["local", "standalone"] {
        let (_dir, mut driver) = setup(scope);
        let run = feedback_run(&mut driver, false);
        script(&mut driver, vec![("GET", "/runs/run-1?", run)]);
        assert!(driver.continue_feedback(0).is_err());
        drained(&driver);
        let run = feedback_run(&mut driver, true);
        script(
            &mut driver,
            vec![
                ("GET", "/runs/run-1?", run),
                (
                    "POST",
                    "inspect",
                    json!({"steps":[],"workers":[{"status":"notified"}]}),
                ),
            ],
        );
        assert!(
            driver
                .continue_feedback(0)
                .unwrap_err()
                .downcast_ref::<Pending>()
                .is_some()
        );
        drained(&driver);
    }
}
#[test]
fn local_fallback_reconciles_lost_add_steps_response_against_exact_spec() {
    let (_dir, mut driver) = setup("local");
    let run = feedback_run(&mut driver, true);
    let target = "a".repeat(40);
    let id=format!("feedback_{}",uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL,format!("https://horde.sh/installations/local/runs/run-1/feedback/test-hello-feedback/{target}").as_bytes()).simple());
    let source = json!({"kind":"agent","role":"worker","scope":["src/**"],"tools":["command"]});
    let inspection = json!({"steps":[{"name":"implement","spec":source}],"workers":[]});
    let mut spec = source;
    spec.as_object_mut().unwrap().extend(json!({"id":id,"kind":"agent","needs":["review"],"when":null,"attempts":1,"acceptance":["cargo test --locked passes","revision committed on this same Run branch"],"output_types":{},"artifacts":[],"instructions":format!("{} The feedback targets exact commit {target}. Continue this existing Run branch; do not submit another Run or create a PR.",FEEDBACK[0])}).as_object().unwrap().clone());
    let summary = json!({"status":"succeeded","run":{"branch_ref":"refs/heads/run-1","head_commit_sha":target},"steps":[{"name":"review","state":"succeeded"}]});
    script(
        &mut driver,
        vec![
            ("GET", "/runs/run-1?", run),
            ("POST", "inspect", inspection.clone()),
            ("POST", "summary", summary),
            ("POST", "inspect", inspection),
            ("POST", "add_steps", json!({"__transport_error":true})),
            (
                "POST",
                "inspect",
                json!({"steps":[{"name":id,"spec":spec}],"workers":[]}),
            ),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.continue_feedback(0).unwrap();
    drained(&driver);
    assert_eq!(driver.identity()["revision_step_id"], id);
}
#[test]
fn preview_and_feedback_reject_stale_or_changed_review_state() {
    let (_dir, mut driver) = setup("local");
    let mut run = run_state(&driver);
    run["preview"]["stale"] = json!(true);
    script(&mut driver, vec![("GET", "/runs/run-1?", run)]);
    assert!(
        driver
            .feedback(0)
            .unwrap_err()
            .downcast_ref::<Pending>()
            .is_some()
    );
    drained(&driver);
    let run = run_state(&driver);
    let app = app_identity(&driver);
    script(
        &mut driver,
        vec![
            ("GET", "/runs/run-1?", run),
            ("GET", "/healthz", json!({})),
            ("GET", "/identity", app),
            (
                "POST",
                "summary",
                json!({"steps":[{"name":"implement","kind":"agent"}]}),
            ),
            (
                "POST",
                "/feedback",
                json!({"__expected_payload":{"target_commit_sha":"a".repeat(40),"feedback_id":"test-hello-feedback"},"response":{"delivery_state":"delivered"}}),
            ),
            ("POST", "observations", json!({"id":"obs"})),
        ],
    );
    driver.feedback(0).unwrap();
    drained(&driver);
    assert_eq!(
        driver.receipt["feedback_baselines"]["hello"]["target_commit_sha"],
        "a".repeat(40)
    );
}
