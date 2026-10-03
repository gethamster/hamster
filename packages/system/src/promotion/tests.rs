use super::*;
use serde_json::{Value, json};
pub(super) fn inputs() -> (Value, Value, Value) {
    let project = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        b"https://horde.sh/installations/foundry/projects/system",
    )
    .to_string();
    let release = json!({"schema_version":1,"state":"succeeded","tenant_id":"foundry","project_id":project,"idempotency_key":"release-system-1","thread_id":"thread","brief_id":"brief","run_id":"run","branch_ref":"refs/heads/run","validation_id":"valid","preview_id":"preview","actor_id":"operator","commit_sha":"b".repeat(40),"validated_tree_sha":"c".repeat(40),"expected_main_head":"d".repeat(40),"merge_commit_sha":"e".repeat(40),"artifact_digest":format!("registry:5000/foundry/system@sha256:{}","a".repeat(64))});
    let build = json!({"schema_version":1,"component":"signals","built_commit":"b".repeat(40),"tree_sha":"c".repeat(40),"image":format!("127.0.0.1:17350/foundry/system@sha256:{}","a".repeat(64)),"artifact_digest":format!("sha256:{}","a".repeat(64)),"platform":"linux/arm64","recipe_hash":"f".repeat(64)});
    let mut images = serde_json::Map::new();
    for name in [
        "discover",
        "discover-runs",
        "deliver",
        "deliver-bridge",
        "release",
        "signals",
        "walgit",
        "rustfs",
        "aws-cli",
        "postgres",
        "redis",
        "clickhouse",
        "clickstack",
        "mongo",
        "registry",
        "sandbox-docker",
    ] {
        images.insert(
            name.into(),
            json!(format!("127.0.0.1:17450/{name}@sha256:{}", "9".repeat(64))),
        );
    }
    (
        release,
        build,
        json!({"schema_version":1,"platform":"linux/arm64","images":images}),
    )
}
#[test]
fn binds_reviewed_source_component_and_digest() {
    let (release, build, _) = inputs();
    assert!(validate_association("signals", &release, &build).is_ok());
    for key in ["built_commit", "tree_sha", "artifact_digest", "recipe_hash"] {
        let mut changed = build.clone();
        changed[key] = json!("invalid");
        assert!(validate_association("signals", &release, &changed).is_err());
    }
    assert!(validate_association("discover", &release, &build).is_err());
    let mut changed = release.clone();
    changed["state"] = json!("held");
    assert!(validate_association("signals", &changed, &build).is_err());
}
#[test]
fn changes_only_allowlisted_component() {
    let (_, build, lock) = inputs();
    let image = build["image"].as_str().unwrap().replace("17350", "17450");
    let updated = candidate_lock(&lock, "signals", &image).unwrap();
    for (key, value) in lock["images"].as_object().unwrap() {
        if key != "signals" {
            assert_eq!(updated["images"][key], *value);
        }
    }
    assert!(candidate_lock(&lock, "registry", &image).is_err());
}
