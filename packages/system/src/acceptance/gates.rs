use anyhow::{Result, ensure};
use serde_json::Value;

pub fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("missing acceptance identity field {key}"))
}
pub fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
pub fn valid_key(value: &str) -> bool {
    valid_id(value) && value.len() <= 32 && value.as_bytes()[0].is_ascii_alphanumeric()
}
pub fn valid_sha(value: &str) -> bool {
    [40, 64].contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn valid_digest(value: &str) -> bool {
    value.split_once("@sha256:").is_some_and(|(repo, sha)| {
        !repo.is_empty()
            && !repo.contains('@')
            && !repo.chars().any(char::is_whitespace)
            && sha.len() == 64
            && valid_sha(sha)
    })
}
pub fn project_id(scope: &str, project: &str) -> String {
    uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        format!("https://horde.sh/installations/{scope}/projects/{project}").as_bytes(),
    )
    .to_string()
}
pub fn safe_identity(value: &Value) -> Result<Value> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("expected acceptance identity object"))?;
    const FIELDS: &[&str] = &[
        "intent_id",
        "run_id",
        "thread_id",
        "brief_id",
        "branch_ref",
        "state",
        "commit_sha",
        "head_commit_sha",
        "head_sha",
        "tree_sha",
        "validation_id",
        "expected_main_head",
        "merge_commit_sha",
        "validated_tree_sha",
        "artifact_digest",
        "preview_id",
        "url",
        "idempotency_key",
        "session_id",
        "target_commit_sha",
        "revision_step_id",
        "revision_source",
        "worker_commit_sha",
        "run_head_sha",
    ];
    Ok(Value::Object(
        object
            .iter()
            .filter(|(key, _)| FIELDS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    ))
}
pub fn checkpoint_artifact(
    scope: &str,
    project: &str,
    identity: &Value,
    build: &Value,
) -> Result<String> {
    ensure!(
        build["schema_version"] == 1
            && build["scope"] == scope
            && build["project_id"] == project_id(scope, project)
            && build["project_slug"] == project
            && build["run_id"] == identity["run_id"],
        "build receipt belongs to another installation, project, or Run"
    );
    let head = identity["head_sha"]
        .as_str()
        .or(identity["head_commit_sha"].as_str())
        .ok_or_else(|| anyhow::anyhow!("integrated Run head is missing"))?;
    ensure!(
        valid_sha(head)
            && build["built_commit"] == head
            && build["tree_sha"] == identity["tree_sha"]
            && valid_sha(text(identity, "tree_sha")?),
        "build receipt differs from integrated Run checkpoint"
    );
    let image = text(build, "image")?;
    ensure!(
        build["platform"] == "linux/arm64" && valid_digest(image),
        "build receipt requires immutable native artifact"
    );
    let base = if scope == "local" { 17450 } else { 17350 };
    let prefixes = [
        format!("registry:5000/{scope}/{project}@"),
        format!("127.0.0.1:{base}/{scope}/{project}@"),
        format!("localhost:{base}/{scope}/{project}@"),
    ];
    ensure!(
        prefixes.iter().any(|prefix| image.starts_with(prefix)),
        "artifact belongs to another registry or project"
    );
    if scope == "standalone" {
        ensure!(
            build["component"] == "signals" && image.starts_with(&prefixes[0]),
            "Studio receipt must identify internal Signals artifact"
        );
    }
    Ok(format!(
        "registry:5000/{scope}/{project}@{}",
        image.split_once('@').unwrap().1
    ))
}
pub fn matching_preview(run: &Value, identity: &Value) -> bool {
    let preview = &run["preview"];
    run["head_commit_sha"].as_str().is_some_and(valid_sha)
        && preview.is_object()
        && preview["stale"] != true
        && preview["commit_sha"] == run["head_commit_sha"]
        && preview["commit_sha"] == run["validated_sha"]
        && preview["artifact_digest"]
            .as_str()
            .is_some_and(valid_digest)
        && preview["artifact_digest"] == identity["artifact_digest"]
}
pub fn verify_release(identity: &Value, preview: &Value, release: &Value) -> Result<()> {
    ensure!(
        release["state"] == "succeeded",
        "promotion is not verified; inspect release state"
    );
    ensure!(
        release["validated_tree_sha"] == identity["tree_sha"]
            && valid_sha(text(identity, "tree_sha")?),
        "release merge tree differs from verified build tree"
    );
    ensure!(
        release["artifact_digest"] == preview["artifact_digest"]
            && release["commit_sha"] == preview["commit_sha"],
        "release differs from reviewed artifact or commit"
    );
    ensure!(
        release["merge_commit_sha"] != release["commit_sha"]
            && valid_sha(text(release, "merge_commit_sha")?),
        "release requires a distinct valid merge commit"
    );
    Ok(())
}
pub fn submission_from_events(events: &[Value]) -> Result<Option<Value>> {
    let mut completed = false;
    let mut submitted = None;
    for event in events {
        ensure!(
            event["type"] != "turn.failed",
            "Discovery agent turn failed; inspect scoped Signals"
        );
        completed |= event["type"] == "turn.completed";
        let result = &event["data"]["result"];
        if event["type"] != "action.result"
            || event["data"]["status"] != "completed"
            || result["toolName"] != "submit_run"
            || result["isError"] == true
        {
            continue;
        }
        let mut output = result["output"].clone();
        if let Some(encoded) = output.as_str() {
            let Ok(parsed) = serde_json::from_str(encoded) else {
                continue;
            };
            output = parsed;
        }
        while output["run"].is_object() {
            output = output["run"].clone();
        }
        if output["run_id"].as_str().is_some_and(valid_id)
            && output["branch_ref"]
                .as_str()
                .is_some_and(|s| s.starts_with("refs/heads/"))
        {
            submitted = Some(safe_identity(&output)?);
        }
    }
    ensure!(
        !completed || submitted.is_some(),
        "Discovery completed without confirmed submit_run output"
    );
    Ok(if completed { submitted } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn identity() -> Value {
        json!({"run_id":"run-1","head_sha":"a".repeat(40),"tree_sha":"b".repeat(40),"expected_main_head":"c".repeat(40)})
    }
    fn build() -> Value {
        json!({"schema_version":1,"scope":"local","project_id":project_id("local","hello"),"project_slug":"hello","run_id":"run-1","built_commit":"a".repeat(40),"tree_sha":"b".repeat(40),"image":format!("registry:5000/local/hello@sha256:{}","d".repeat(64)),"platform":"linux/arm64"})
    }
    #[test]
    fn artifact_acceptance_checks_every_source_identity_and_registry() {
        let good = build();
        assert!(checkpoint_artifact("local", "hello", &identity(), &good).is_ok());
        for field in [
            "scope",
            "project_id",
            "project_slug",
            "run_id",
            "built_commit",
            "tree_sha",
            "platform",
            "image",
        ] {
            let mut bad = good.clone();
            bad[field] = json!("wrong");
            assert!(
                checkpoint_artifact("local", "hello", &identity(), &bad).is_err(),
                "{field}"
            );
        }
    }
    #[test]
    fn preview_must_match_both_validation_and_saved_artifact() {
        let digest = format!("registry:5000/local/hello@sha256:{}", "d".repeat(64));
        let good = json!({"head_commit_sha":"a".repeat(40),"validated_sha":"a".repeat(40),"preview":{"commit_sha":"a".repeat(40),"artifact_digest":digest,"preview_id":"preview-1","url":"http://127.0.0.1:17430","stale":false}});
        let saved = json!({"artifact_digest":digest});
        assert!(matching_preview(&good, &saved));
        for path in ["head_commit_sha", "validated_sha"] {
            let mut bad = good.clone();
            bad[path] = json!("b".repeat(40));
            assert!(!matching_preview(&bad, &saved));
        }
        let mut bad = good.clone();
        bad["preview"]["stale"] = json!(true);
        assert!(!matching_preview(&bad, &saved));
    }
    #[test]
    fn release_requires_a_distinct_merge_and_exact_reviewed_tree() {
        let saved = identity();
        let preview = json!({"commit_sha":"a".repeat(40),"artifact_digest":build()["image"]});
        let good = json!({"state":"succeeded","commit_sha":"a".repeat(40),"validated_tree_sha":"b".repeat(40),"merge_commit_sha":"c".repeat(40),"artifact_digest":build()["image"]});
        assert!(verify_release(&saved, &preview, &good).is_ok());
        for field in [
            "state",
            "commit_sha",
            "validated_tree_sha",
            "merge_commit_sha",
            "artifact_digest",
        ] {
            let mut bad = good.clone();
            bad[field] = json!("wrong");
            assert!(verify_release(&saved, &preview, &bad).is_err(), "{field}");
        }
        let mut bad = good;
        bad["merge_commit_sha"] = preview["commit_sha"].clone();
        assert!(verify_release(&saved, &preview, &bad).is_err());
    }
    #[test]
    fn streams_require_successful_submission_and_completed_turn() {
        let action = json!({"type":"action.result","data":{"status":"completed","result":{"toolName":"submit_run","isError":false,"output":{"run":{"run_id":"run-1","branch_ref":"refs/heads/run-1"}}}}});
        assert!(
            submission_from_events(std::slice::from_ref(&action))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            submission_from_events(&[action, json!({"type":"turn.completed"})])
                .unwrap()
                .unwrap()["run_id"],
            "run-1"
        );
        assert!(submission_from_events(&[json!({"type":"turn.completed"})]).is_err());
        assert!(submission_from_events(&[json!({"type":"turn.failed"})]).is_err());
    }
    #[test]
    fn identity_receipts_drop_tokens_and_transcripts() {
        assert_eq!(
            safe_identity(&json!({"run_id":"r","token":"secret","output":"private"})).unwrap(),
            json!({"run_id":"r"})
        );
        assert!(safe_identity(&json!([])).is_err());
        assert!(!valid_key("../escape"));
        assert!(!valid_sha("a"));
        assert!(valid_sha(&"a".repeat(40)));
    }
}
