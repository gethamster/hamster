use super::*;
use crate::acceptance::core::{Acceptance, write_private};
use serde_json::json;
use std::{cell::RefCell, collections::VecDeque};

pub(super) type Request = (String, String, Value);
pub(super) fn scripted(driver: &mut Acceptance, requests: Vec<Request>) {
    driver.test_requests = Some(RefCell::new(VecDeque::from(requests)));
}
pub(super) fn request(method: &str, path: &str, value: Value) -> Request {
    (method.into(), path.into(), value)
}
fn signal() -> Request {
    request("POST", "/v1/observations", json!({"id":"observation-1"}))
}
fn driver(project: &str) -> (tempfile::TempDir, Acceptance) {
    let directory = tempfile::tempdir().unwrap();
    write_private(&directory.path().join("credentials.json"), &json!({"scope":"local","human":"private-human-token-123456789","signals":"private-signals-token-123456789"})).unwrap();
    let driver =
        Acceptance::new_with_scenario("local", project, directory.path(), "browser-test", SCENARIO)
            .unwrap();
    (directory, driver)
}
pub(super) fn checkpoint(project: &str, revised: bool) -> Value {
    json!({"session_id":format!("session-{project}"),"run_id":format!("run-{project}"),"thread_id":format!("thread-{project}"),"brief_id":format!("brief-{project}"),"branch_ref":format!("refs/heads/run-{project}"),"commit_sha":if revised{"b".repeat(40)}else{"a".repeat(40)},"tree_sha":if revised{"c".repeat(40)}else{"d".repeat(40)},"validation_id":if revised{"validation-2"}else{"validation-1"},"preview_id":if revised{"preview-2"}else{"preview-1"},"artifact_digest":format!("registry:5000/local/{project}@sha256:{}",if revised{"e".repeat(64)}else{"d".repeat(64)}),"url":"http://127.0.0.1:17430"})
}
pub(super) fn view(project: &str, revised: bool) -> Value {
    let id = checkpoint(project, revised);
    json!({"association":{"session_id":id["session_id"],"tenant_id":"local","project_id":project_id("local",project),"thread_id":id["thread_id"],"brief_id":id["brief_id"],"run_id":id["run_id"]},"run":{"run_id":id["run_id"],"project_id":project_id("local",project),"branch_ref":id["branch_ref"],"head_commit_sha":id["commit_sha"],"validated_sha":id["commit_sha"],"validated_tree_sha":id["tree_sha"],"validation_id":id["validation_id"],"preview":id},"operations":[]})
}
fn pipeline(project: &str, revised: bool) -> Value {
    let id = checkpoint(project, revised);
    json!({"run":{"preview_pipeline":{"enabled":true,"id":"job-1","phase":"succeeded","commit_sha":id["commit_sha"],"tree_sha":id["tree_sha"],"expected_main_head":"f".repeat(40),"recipe_hash":"f".repeat(64),"generation":"f".repeat(64),"review_step_id":"review","review_attempt_id":"attempt-1","receipt":{"built_commit":id["commit_sha"],"tree_sha":id["tree_sha"],"recipe_hash":"f".repeat(64),"image":id["artifact_digest"]},"checkpoint":{"commit_sha":id["commit_sha"],"tree_sha":id["tree_sha"],"artifact_digest":id["artifact_digest"],"validation_id":id["validation_id"],"build_id":"job-1","attestation":{"algorithm":"hmac-sha256","payload_b64":"AA==","signature_hex":"signature"}}}}})
}
pub(super) fn identity_requests(project: &str, revised: bool) -> Vec<Request> {
    let id = checkpoint(project, revised);
    vec![
        request("GET", "/healthz", json!("healthy")),
        request(
            "GET",
            "/identity",
            json!({"project":project,"built_commit":id["commit_sha"],"image_digest":id["artifact_digest"]}),
        ),
    ]
}
pub(super) fn features(project: &str, revised: bool) -> Vec<Request> {
    let mut requests = vec![];
    let mut add = |path: &str, status: u16, body: &str| {
        requests.push(request("GET", path, json!({"status":status,"body":body})))
    };
    match project {
        "hello" => {
            add("/?name=Alex", 200, "<p>Hello Alex</p>");
            add(
                "/?name=%3Cscript%3E",
                200,
                "<p>Hello &lt;script&gt;alert(1)&lt;/script&gt;</p>",
            );
            add("174", 200, "<p>Hello from our reviewed branch</p>");
            if revised {
                add("/?name=%20%20Alex", 200, "<p>Hello Alex</p>");
                for path in [
                    "/?name=",
                    "/?name=%20%20",
                    &format!("/?name={}", "a".repeat(65)),
                    &format!(
                        "/?name={}",
                        url::form_urlencoded::byte_serialize("é".repeat(65).as_bytes())
                            .collect::<String>()
                    ),
                ] {
                    add(path, 400, "Invalid name");
                }
                add(
                    &format!(
                        "/?name={}",
                        url::form_urlencoded::byte_serialize("é".repeat(64).as_bytes())
                            .collect::<String>()
                    ),
                    200,
                    "accepted",
                );
            }
        }
        "calculator" => {
            for (path, result) in [
                ("/calculate?a=2&b=3", "5"),
                ("operation=subtract", "5"),
                ("operation=multiply", "42"),
            ] {
                add(path, 200, result);
            }
            for path in ["a=NaN", "a=inf", "b=NaN", "operation=unknown", "a=1e308"] {
                add(path, 400, "Invalid number");
            }
            if revised {
                add("operation=divide", 200, "7");
                for path in ["b=0", "b=-0", "b=1e-308"] {
                    add(path, 400, "Invalid division");
                }
            }
        }
        "notes" => {
            add("/notes", 200, "<ul><li>existing note</li></ul>");
            add("/notes?q=", 200, "<ul><li>existing note</li></ul>");
            add("/notes?q=browser", 200, "<ul></ul>");
            add("/notes", 200, "<ul><li>existing note</li></ul>");
            requests.push(request(
                "FIXTURE",
                "/disposable-notes",
                json!({"verified":true}),
            ));
        }
        _ => panic!("unknown test project"),
    }
    requests
}

#[test]
fn attachment_reads_actual_model_output_and_remote_baseline_without_seed_push() {
    let (_directory, mut driver) = driver("hello");
    let id = checkpoint("hello", false);
    let stream = format!(
        "{}\n{}\n",
        json!({"type":"action.result","data":{"status":"completed","result":{"toolName":"submit_run","output":id}}}),
        json!({"type":"turn.completed"})
    );
    write_private(
        &driver.state.join("images.json"),
        &json!({"images":{"deliver":format!("image@sha256:{}","f".repeat(64))}}),
    )
    .unwrap();
    scripted(
        &mut driver,
        vec![
            request("GET", "session-hello/stream", json!(stream)),
            request("GET", "/conversations/session-hello", view("hello", false)),
            request(
                "GIT",
                "remote get-url origin",
                json!("http://127.0.0.1:17405/local/hello.git"),
            ),
            request("GIT", "fetch origin main", json!("")),
            request("GIT", "rev-parse FETCH_HEAD", json!("f".repeat(40))),
            request("GIT", "rev-parse FETCH_HEAD^{tree}", json!("c".repeat(40))),
            request(
                "GET",
                "17420/",
                json!("<p>Hello from our reviewed branch</p>"),
            ),
            signal(),
        ],
    );
    driver.attach_browser("session-hello", "run-hello").unwrap();
    assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
    assert_eq!(
        driver.receipt["browser_bindings"]["hello"]["baseline_main_sha"],
        "f".repeat(40)
    );
    assert!(driver.has_stage("browser_attached"));
    assert!(
        driver
            .attach_browser("another-session", "run-hello")
            .is_err()
    );
}

#[test]
fn preview_waits_for_automatic_publication_and_observes_distinct_revisions() {
    for project in ["hello", "calculator", "notes"] {
        let (_directory, mut driver) = driver(project);
        driver.receipt["projects"][project] = checkpoint(project, false);
        driver.receipt["browser_bindings"][project] =
            json!({"baseline_main_sha":"f".repeat(40),"baseline_tree_sha":"f".repeat(40)});
        for revised in [false, true] {
            if revised {
                driver.receipt["stages"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"project_id":driver.project_id,"stage":"browser_feedback"}));
            }
            let mut requests = vec![
                request("GET", "/conversations/", view(project, revised)),
                request("POST", "/operations/summary", pipeline(project, revised)),
            ];
            requests.extend(identity_requests(project, revised));
            requests.extend(features(project, revised));
            requests.push(signal());
            scripted(&mut driver, requests);
            driver.observe_preview(0).unwrap();
            assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
        }
        assert!(
            driver.has_stage("browser_initial_preview")
                && driver.has_stage("browser_revised_preview")
        );
        let mut stale = view(project, true);
        stale["run"]["preview"]["stale"] = json!(true);
        scripted(&mut driver, vec![request("GET", "/conversations/", stale)]);
        assert!(
            driver
                .observe_preview(0)
                .unwrap_err()
                .downcast_ref::<super::super::flow::Pending>()
                .is_some()
        );
    }
}

#[test]
fn feedback_and_release_are_read_only_browser_evidence_not_operator_mutations() {
    let (_directory, mut driver) = driver("hello");
    let first = checkpoint("hello", false);
    let revised = checkpoint("hello", true);
    driver.receipt["projects"]["hello"] = revised.clone();
    driver.receipt["browser_first_previews"]["hello"] = first.clone();
    driver.receipt["stages"] = json!([{"project_id":driver.project_id,"stage":"browser_initial_preview"},{"project_id":driver.project_id,"stage":"browser_revised_preview"}]);
    let mut feedback = view("hello", true);
    feedback["operations"] = json!([{"kind":"feedback","state":"succeeded","source":"browser","idempotency_key":"feedback-1","request":{"target_commit_sha":first["commit_sha"],"feedback_id":"feedback-1"},"result":{}}]);
    feedback["run"]["feedback"] = json!([{"feedback_id":"feedback-1","target_commit_sha":first["commit_sha"],"delivery_state":"delivered"}]);
    scripted(
        &mut driver,
        vec![request("GET", "/conversations/", feedback), signal()],
    );
    driver.observe_feedback().unwrap();
    let mut released = view("hello", true);
    let response = json!({"run_id":"run-hello","state":"succeeded","commit_sha":revised["commit_sha"],"validated_tree_sha":revised["tree_sha"],"merge_commit_sha":"f".repeat(40),"artifact_digest":revised["artifact_digest"]});
    released["run"]["state"] = json!("released");
    released["run"]["released_digest"] = revised["artifact_digest"].clone();
    released["run"]["release_association"] = json!({"built_commit_sha":revised["commit_sha"]});
    released["operations"] = json!([{"kind":"accept","source":"browser","state":"succeeded","idempotency_key":"accept-1","request":revised,"result":{}},{"kind":"promote","source":"browser","state":"succeeded","idempotency_key":"promote-1","request":{"acceptance_idempotency_key":"accept-1"},"result":response}]);
    let mut requests = vec![request("GET", "/conversations/", released)];
    requests.extend(identity_requests("hello", true));
    requests.extend(features("hello", true));
    requests.push(signal());
    scripted(&mut driver, requests);
    driver.observe_release().unwrap();
    assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
    assert!(driver.has_stage("browser_released"));
    assert_eq!(driver.receipt["end_to_end_verified"], false);
}

#[test]
fn browser_scenario_cannot_reclassify_legacy_receipts_or_drive_mutations() {
    let directory = tempfile::tempdir().unwrap();
    write_private(
        &directory.path().join("credentials.json"),
        &json!({"scope":"local"}),
    )
    .unwrap();
    let mut driver = Acceptance::new("local", "hello", directory.path(), "test").unwrap();
    driver.receipt["stages"] = json!([{"stage":"submitted"}]);
    driver.save().unwrap();
    assert!(
        Acceptance::new_with_scenario("local", "hello", directory.path(), "test", SCENARIO)
            .is_err()
    );
    for stage in [
        "submit",
        "agent",
        "seed",
        "workspace",
        "checkpoint",
        "integrate",
        "publish",
        "promote",
        "recover",
        "continue-feedback",
    ] {
        assert!(allowed_stage(stage).is_err(), "{stage}");
    }
    for stage in [
        "attach",
        "preview",
        "feedback",
        "release",
        "status",
        "verify-suite",
    ] {
        assert!(allowed_stage(stage).is_ok(), "{stage}");
    }
}

#[test]
fn attachment_requires_matching_browser_association_and_model_submission() {
    let submit = json!({"run_id":"run-1","branch_ref":"refs/heads/run-1","thread_id":"thread-1","brief_id":"brief-1"});
    let view = json!({"association":{"session_id":"session-1","tenant_id":"local","project_id":"project-1","run_id":"run-1","thread_id":"thread-1","brief_id":"brief-1"},"run":{"run_id":"run-1","project_id":"project-1","branch_ref":"refs/heads/run-1"}});
    assert!(validate_attachment(&view, &submit, "project-1", "session-1", "run-1").is_ok());
    for field in [
        "run_id",
        "session_id",
        "project_id",
        "tenant_id",
        "thread_id",
        "brief_id",
    ] {
        let mut changed = view.clone();
        changed["association"][field] = json!("foreign");
        assert!(
            validate_attachment(&changed, &submit, "project-1", "session-1", "run-1").is_err(),
            "{field}"
        );
    }
}

#[test]
fn browser_operations_require_checkpoint_bound_durable_success() {
    let checkpoint = json!({"commit_sha":"a".repeat(40),"preview_id":"preview-1","artifact_digest":format!("registry:5000/local/hello@sha256:{}","b".repeat(64)),"validation_id":"validation-1"});
    let good = json!({"operations":[{"idempotency_key":"key-1","kind":"accept","state":"succeeded","source":"browser","request":checkpoint,"result":{}}]});
    assert!(browser_operation(&good, "accept", &checkpoint).is_ok());
    for field in ["source", "state", "kind"] {
        let mut bad = good.clone();
        bad["operations"][0][field] = json!("wrong");
        assert!(browser_operation(&bad, "accept", &checkpoint).is_err());
    }
    let mut bad = good;
    bad["operations"][0]["request"]["artifact_digest"] = json!("wrong");
    assert!(browser_operation(&bad, "accept", &checkpoint).is_err());
}
