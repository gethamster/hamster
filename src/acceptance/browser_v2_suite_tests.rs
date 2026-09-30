use super::super::tests::{checkpoint, features, identity_requests, request, scripted, view};
use super::*;

fn receipt() -> Value {
    let mut value = json!({"schema_version":1,"scope":"local","scenario":SCENARIO,"key":"browser-test","projects":{},"stages":[],"end_to_end_verified":false});
    for project in PROJECTS {
        let first = checkpoint(project, false);
        let mut revised = checkpoint(project, true);
        revised["merge_commit_sha"] = json!("f".repeat(40));
        revised["release_id"] = json!(format!("release-{project}"));
        value["projects"][project] = revised.clone();
        value["browser_first_previews"][project] = first;
        value["browser_bindings"][project] = json!({"run_id":revised["run_id"],"session_id":revised["session_id"],"baseline_main_sha":"f".repeat(40),"baseline_tree_sha":"f".repeat(40)});
        if project == "notes" {
            use sha2::{Digest, Sha256};
            value["browser_bindings"][project]["notes_snapshot"] = json!({"items_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(&vec!["existing note"]).unwrap())),"total_count":1});
        }
        value["browser_release"][project] =
            json!({"accept_key":"accept-1","promote_key":"promote-1"});
        for stage in [
            "browser_attached",
            "browser_initial_preview",
            "browser_feedback",
            "browser_revised_preview",
            "browser_released",
        ] {
            value["stages"].as_array_mut().unwrap().push(json!({"project_id":project_id("local",project),"run_id":revised["run_id"],"stage":stage}));
        }
    }
    value
}

#[test]
fn aggregate_requires_all_three_fresh_browser_cycles_in_order() {
    let good = receipt();
    aggregate_browser(&good).unwrap();
    for stage in [
        "browser_attached",
        "browser_initial_preview",
        "browser_feedback",
        "browser_revised_preview",
        "browser_released",
    ] {
        let mut missing = good.clone();
        missing["stages"]
            .as_array_mut()
            .unwrap()
            .retain(|entry| entry["stage"] != stage);
        assert!(aggregate_browser(&missing).is_err(), "{stage}");
    }
    for field in ["commit_sha", "preview_id", "artifact_digest"] {
        let mut same = good.clone();
        same["projects"]["hello"][field] = same["browser_first_previews"]["hello"][field].clone();
        assert!(aggregate_browser(&same).is_err(), "{field}");
    }
    let mut manual = good.clone();
    manual["stages"].as_array_mut().unwrap().push(
        json!({"project_id":project_id("local","hello"),"run_id":"run-hello","stage":"checkpoint"}),
    );
    assert!(aggregate_browser(&manual).is_err());
    let mut duplicated = good.clone();
    duplicated["projects"]["notes"]["session_id"] = json!("session-hello");
    assert!(aggregate_browser(&duplicated).is_err());
    let mut reordered = good;
    reordered["stages"].as_array_mut().unwrap().swap(0, 4);
    assert!(aggregate_browser(&reordered).is_err());
}

#[test]
fn full_browser_suite_requires_live_runtime_git_signal_and_denial_checks() {
    for deny in [true, false] {
        let local = tempfile::tempdir().unwrap();
        let foundry = tempfile::tempdir().unwrap();
        write_private(
            &local.path().join("credentials.json"),
            &json!({"scope":"local"}),
        )
        .unwrap();
        let mut receipt = receipt();
        let mut pins = json!({"schema_version":1,"images":{}});
        for component in [
            "discover",
            "discover-runs",
            "deliver",
            "deliver-bridge",
            "release",
            "signals",
            "walgit",
            "registry",
        ] {
            pins["images"][component] =
                json!(format!("images/{component}@sha256:{}", "a".repeat(64)));
        }
        receipt["runtime_pins"] = pins.clone();
        write_private(&local.path().join("acceptance/browser-test.json"), &receipt).unwrap();
        write_private(&local.path().join("images.json"), &pins).unwrap();
        write_private(&foundry.path().join("acceptance/custom-foundry.json"),&json!({"component_promotion_verified":true,"stages":[{"stage":"local_component_promoted","artifact_digest":pins["images"]["signals"]}]})).unwrap();
        let mut driver =
            Acceptance::new_with_scenario("local", "hello", local.path(), "browser-test", SCENARIO)
                .unwrap();
        let mut requests = vec![];
        for component in [
            "discover",
            "discover-runs",
            "deliver",
            "deliver-bridge",
            "release",
            "signals",
            "walgit",
            "registry",
            "registry-admission",
        ] {
            let image_key = if component == "registry-admission" {
                "deliver"
            } else {
                component
            };
            requests.push(request(
                "DOCKER",
                &format!("/runtime/{component}"),
                json!({"image":pins["images"][image_key],"running":true,"image_id":"id"}),
            ));
        }
        for project in PROJECTS {
            let id = &receipt["projects"][project];
            let mut conversation = view(project, true);
            conversation["run"]["state"] = json!("released");
            conversation["run"]["released_digest"] = id["artifact_digest"].clone();
            conversation["run"]["release_association"] = json!({"release_id":id["release_id"],"built_commit_sha":id["commit_sha"],"validated_tree_sha":id["tree_sha"],"merge_commit_sha":id["merge_commit_sha"],"artifact_digest":id["artifact_digest"]});
            conversation["operations"] = json!([{"kind":"accept","source":"browser","state":"succeeded","idempotency_key":"accept-1","request":id,"result":{}},{"kind":"promote","source":"browser","state":"succeeded","idempotency_key":"promote-1","request":{"acceptance_idempotency_key":"accept-1"},"result":{"state":"succeeded","release_id":id["release_id"],"commit_sha":id["commit_sha"],"validated_tree_sha":id["tree_sha"],"merge_commit_sha":id["merge_commit_sha"],"artifact_digest":id["artifact_digest"]}}]);
            requests.push(request("GET", "/conversations/", conversation));
            requests.extend(identity_requests(project, true));
            requests.extend(features(project, true));
            if project == "notes" {
                requests.push(request(
                    "GET",
                    "/notes",
                    json!({"status":200,"body":"<p>1 note</p><ul><li>existing note</li></ul>"}),
                ));
            }
            requests.extend([
                request(
                    "GIT",
                    "remote get-url origin",
                    json!(format!("http://127.0.0.1:17405/local/{project}.git")),
                ),
                request("GIT", "fetch origin main", json!("")),
                request(
                    "GIT",
                    "rev-parse FETCH_HEAD",
                    id["merge_commit_sha"].clone(),
                ),
                request("GIT", "rev-parse FETCH_HEAD^{tree}", id["tree_sha"].clone()),
                request(
                    "GET",
                    "/v1/observations?",
                    json!({"items":[release_observation(project,id)]}),
                ),
                request(
                    "POST",
                    "/operations/summary",
                    if deny {
                        json!({"__http_status":403})
                    } else {
                        json!({})
                    },
                ),
            ]);
            if !deny {
                break;
            }
        }
        scripted(&mut driver, requests);
        let result = driver.verify_browser_suite(foundry.path(), "custom-foundry");
        assert_eq!(
            result.is_ok(),
            deny,
            "{}",
            result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default()
        );
        assert_eq!(
            read_json(&driver.receipt_path).unwrap()["end_to_end_verified"],
            deny
        );
        if deny {
            assert!(driver.test_requests.as_ref().unwrap().borrow().is_empty());
            assert_eq!(result.unwrap()["projects"].as_object().unwrap().len(), 3);
        }
    }
}

fn release_observation(project: &str, identity: &Value) -> Value {
    use sha2::{Digest, Sha256};
    let project_id = project_id("local", project);
    let release = text(identity, "release_id").unwrap();
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("local\0{project_id}\0{release}"))
    );
    json!({"project_id":project_id,"run_id":identity["run_id"],"thread_id":identity["thread_id"],"brief_id":identity["brief_id"],"kind":"discovery.run.released","source_ref":format!("discovery:run-release:{digest}"),"message":serde_json::to_string(&json!({"schema_version":1,"module":"Discovery","tenant_id":"local","project_id":project_id,"thread_id":identity["thread_id"],"brief_id":identity["brief_id"],"run_id":identity["run_id"],"commit_sha":identity["commit_sha"],"validated_tree_sha":identity["tree_sha"],"artifact_digest":identity["artifact_digest"],"merge_commit_sha":identity["merge_commit_sha"],"release_id":release,"idempotency_key":release})).unwrap()})
}

#[test]
fn signals_requires_module_release_identity_not_observer_telemetry() {
    let identity = receipt()["projects"]["hello"].clone();
    let project = project_id("local", "hello");
    let release = text(&identity, "release_id").unwrap();
    let observation = release_observation("hello", &identity);
    let check = |item: Value| {
        verify_release_observation(&json!({"items":[item]}), &project, &identity, release)
    };
    check(observation.clone()).unwrap();
    for field in [
        "project_id",
        "run_id",
        "thread_id",
        "brief_id",
        "kind",
        "source_ref",
    ] {
        let mut bad = observation.clone();
        bad[field] = json!("foreign");
        assert!(check(bad).is_err(), "observation {field}");
    }
    for field in [
        "schema_version",
        "module",
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "commit_sha",
        "validated_tree_sha",
        "artifact_digest",
        "merge_commit_sha",
        "release_id",
        "idempotency_key",
    ] {
        let mut bad = observation.clone();
        let mut message: Value = serde_json::from_str(text(&bad, "message").unwrap()).unwrap();
        message[field] = Value::Null;
        bad["message"] = json!(serde_json::to_string(&message).unwrap());
        assert!(check(bad).is_err(), "message {field}");
    }
    for body in ["not json".to_owned(), "x".repeat(16_385)] {
        let mut bad = observation.clone();
        bad["message"] = json!(body);
        assert!(check(bad).is_err());
    }
    let mut observer = observation.clone();
    observer["kind"] = json!("local.acceptance.browser_released");
    observer["source_ref"] = json!("local-acceptance:browser-test:hello");
    assert!(check(observer).is_err());
    assert!(
        verify_release_observation(
            &json!({"items":[observation.clone(),{"project_id":"foreign"}]}),
            &project,
            &identity,
            release
        )
        .is_err()
    );
    assert!(
        verify_release_observation(&json!({"items":[observation]}), &project, &identity, "")
            .is_err()
    );
}
