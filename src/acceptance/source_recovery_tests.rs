use super::*;

#[test]
fn recovery_rejects_each_changed_result_identity() {
    let request = json!({"step":"implement","expected_worker_head":"a".repeat(40),"expected_run_head":"b".repeat(40),"idempotency_key":"recover-once"});
    let good = json!({"recovered":true,"worker_commit_sha":"c".repeat(40),"run_head_sha":"d".repeat(40),"tree_sha":"e".repeat(40),"branch_ref":"refs/heads/run","idempotency_key":"recover-once"});
    assert!(verify_response(&good, &request, "refs/heads/run").is_ok());
    for key in [
        "recovered",
        "worker_commit_sha",
        "run_head_sha",
        "tree_sha",
        "branch_ref",
        "idempotency_key",
    ] {
        let mut bad = good.clone();
        bad[key] = json!("wrong");
        assert!(
            verify_response(&bad, &request, "refs/heads/run").is_err(),
            "{key}"
        );
    }
    for (key, value) in [
        ("worker_commit_sha", request["expected_worker_head"].clone()),
        ("run_head_sha", request["expected_run_head"].clone()),
        ("worker_commit_sha", good["run_head_sha"].clone()),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        assert!(verify_response(&bad, &request, "refs/heads/run").is_err());
    }
}

fn driver() -> (tempfile::TempDir, Acceptance) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("credentials.json"),
        r#"{"scope":"foundry"}"#,
    )
    .unwrap();
    let mut driver = Acceptance::new("foundry", "system", dir.path(), "fixture").unwrap();
    driver.receipt["identity"] = json!({"run_id":"run-1","branch_ref":"refs/heads/run"});
    (dir, driver)
}

#[test]
fn foundry_allows_implementation_and_exact_saved_revision_only() {
    let (_dir, mut driver) = driver();
    let inspected = json!({"steps":[{"id":"1","name":"implement","state":"failed"},{"id":"2","name":"plan","state":"failed"}]});
    assert_eq!(
        allowed_foundry_step(&driver, &inspected, None).unwrap(),
        "implement"
    );
    for revision in [
        "plan",
        "feedback-wrong",
        "review.followup-ABCDEF12",
        "implement.followup-deadbeef/escape",
    ] {
        driver.receipt["identity"]["revision_step_id"] = json!(revision);
        assert!(allowed_foundry_step(&driver, &inspected, None).is_err());
    }
    driver.receipt["identity"]["revision_step_id"] = json!("review.followup-deadbeef");
    let inspected = json!({"steps":[{"id":"1","name":"implement","state":"succeeded"},{"id":"2","name":"review.followup-deadbeef","state":"failed"}]});
    assert_eq!(
        allowed_foundry_step(&driver, &inspected, None).unwrap(),
        "review.followup-deadbeef"
    );
}

#[test]
fn native_revision_requires_delivered_feedback_on_same_run_and_one_new_failed_implementation() {
    let (_dir, mut driver) = driver();
    driver.receipt["stages"] = json!([{"stage":"feedback","target_commit_sha":"a".repeat(40)}]);
    driver.receipt["feedback_prior_steps"] = json!(["implement", "review"]);
    let run = json!({"run_id":"run-1","branch_ref":"refs/heads/run","feedback":[{"feedback_id":"fixture-system-feedback","target_commit_sha":"a".repeat(40),"delivery_state":"delivered"}]});
    let inspected = json!({"steps":[{"id":"old","name":"implement","state":"succeeded"},{"id":"new","name":"implement.followup-deadbeef","state":"failed"},{"id":"other","name":"plan.followup-deadbeef","state":"failed"}]});
    assert_eq!(
        allowed_foundry_step(&driver, &inspected, Some(&run)).unwrap(),
        "implement.followup-deadbeef"
    );
    for key in ["run_id", "branch_ref"] {
        let mut bad = run.clone();
        bad[key] = json!("other");
        assert!(allowed_foundry_step(&driver, &inspected, Some(&bad)).is_err());
    }
    for key in ["feedback_id", "target_commit_sha", "delivery_state"] {
        let mut bad = run.clone();
        bad["feedback"][0][key] = json!("other");
        assert!(allowed_foundry_step(&driver, &inspected, Some(&bad)).is_err());
    }
    let mut multiple = inspected.clone();
    multiple["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"another","name":"implement.followup-cafebabe","state":"failed"}));
    assert!(allowed_foundry_step(&driver, &multiple, Some(&run)).is_err());
    driver.receipt["feedback_prior_steps"]
        .as_array_mut()
        .unwrap()
        .push(json!("implement.followup-deadbeef"));
    assert!(allowed_foundry_step(&driver, &inspected, Some(&run)).is_err());
}
