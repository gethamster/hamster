use super::*;
use serde_json::{Value, json};

fn build_detail(mode: &str) -> Value {
    json!({
        "build": {
            "id": "a".repeat(64), "state": "succeeded",
            "source": {
                "tenant_id": "tenant", "project_id": "project", "repository_id": "repo",
                "branch_ref": "refs/heads/main", "commit_sha": "b".repeat(40), "tree_sha": "c".repeat(40)
            },
            "configuration": {"mode": mode, "environment": "production", "deployment": {}}
        },
        "result": {"outcome": {"status": "succeeded", "artifacts": [
            {"name": "app.tar", "sha256": "d".repeat(64), "size": 12}
        ]}},
        "actions": [], "publications": []
    })
}

fn release(detail: &Value) -> Option<Value> {
    let detail: BuildDetail = serde_json::from_value(detail.clone()).unwrap();
    detail.release().map(|evidence| json!(evidence))
}

#[test]
fn exact_build_matches_thread_revision_and_incident_environment() {
    let mut detail = build_detail("deploy");
    let revision = SourceRevision {
        repository_id: "repo".into(),
        our_git_repository: None,
        branch_ref: "refs/heads/main".into(),
        commit_sha: "b".repeat(40),
        tree_sha: "c".repeat(40),
    };
    let matches = |detail: &Value| {
        let build: Build = serde_json::from_value(detail["build"].clone()).unwrap();
        build.matches("tenant", "project", &revision, "production")
    };
    assert!(matches(&detail));
    for (field, value) in [
        ("tenant_id", "another-tenant"),
        ("project_id", "another-project"),
        ("repository_id", "another-repo"),
        ("branch_ref", "refs/heads/other"),
        ("commit_sha", "another-commit"),
        ("tree_sha", "another-tree"),
    ] {
        let mut mismatched = detail.clone();
        mismatched["build"]["source"][field] = json!(value);
        assert!(!matches(&mismatched), "{field}");
    }
    detail["build"]["configuration"]["environment"] = json!("staging");
    assert!(!matches(&detail));
}

#[test]
fn stage_receipts_must_cover_the_successful_build_artifacts() {
    let mut deploy = build_detail("deploy");
    assert_eq!(release(&deploy), None, "build alone");
    let deployment = json!({
        "build_id": deploy["build"]["id"], "phase": "deployment", "state": "succeeded",
        "artifacts": deploy["result"]["outcome"]["artifacts"]
    });
    deploy["actions"] = json!([deployment]);
    let deployed = release(&deploy).unwrap();
    assert_eq!(deployed["stage"], "deployed");
    assert_eq!(
        deployed["artifacts"],
        json!([{"name":"app.tar","sha256":"d".repeat(64)}])
    );
    deploy["actions"][0]["phase"] = json!("publication");
    assert_eq!(release(&deploy), None, "publication alone for deploy mode");

    let mut publish = build_detail("publish");
    publish["publications"] = json!([{
        "tenant_id":"tenant", "project_id":"project", "build_id": publish["build"]["id"],
        "destination_id":"target", "state":"succeeded",
        "artifacts":[{"destination_id":"target", "sha256":"d".repeat(64), "size":12}]
    }]);
    assert_eq!(release(&publish).unwrap()["stage"], "published");
    publish["publications"][0]["artifacts"][0]["sha256"] = json!("e".repeat(64));
    assert_eq!(release(&publish), None, "published different bytes");
}
