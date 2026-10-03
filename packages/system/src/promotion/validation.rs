use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
pub(super) const COMPONENTS: &[&str] = &[
    "discover",
    "discover-runs",
    "deliver",
    "deliver-bridge",
    "release",
    "signals",
];
pub(super) fn hex(value: &str, n: usize) -> bool {
    value.len() == n
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(super) fn key(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub(super) fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .context("required promotion field missing")
}
pub(super) fn digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|v| hex(v, 64))
}
pub(super) fn image_parts(image: &str) -> Result<(&str, &str, &str)> {
    let (name, hash) = image
        .split_once('@')
        .context("image must be pinned by digest")?;
    let (registry, repository) = name.split_once('/').context("image registry required")?;
    ensure!(
        digest(hash)
            && !registry.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./_:-".contains(&b)),
        "invalid image"
    );
    ensure!(
        repository
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".."),
        "invalid repository"
    );
    Ok((registry, repository, hash))
}
pub fn manifest_hash(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}
pub fn candidate_lock(current: &Value, component: &str, image: &str) -> Result<Value> {
    crate::bootstrap::render::validate_lock(current, false)?;
    ensure!(
        COMPONENTS.contains(&component),
        "component is not allowlisted"
    );
    image_parts(image)?;
    let mut next = current.clone();
    next["images"][component] = json!(image);
    crate::bootstrap::render::validate_lock(&next, false)?;
    Ok(next)
}
pub fn validate_association(component: &str, release: &Value, build: &Value) -> Result<Value> {
    ensure!(
        COMPONENTS.contains(&component) && build["component"] == component,
        "artifact belongs to a different component"
    );
    ensure!(
        release["schema_version"] == 1 && release["state"] == "succeeded",
        "Foundry release is not verified"
    );
    let project = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        b"https://horde.sh/installations/foundry/projects/system",
    )
    .to_string();
    ensure!(
        release["tenant_id"] == "foundry" && release["project_id"] == project,
        "release outside Foundry system scope"
    );
    for k in [
        "idempotency_key",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "validation_id",
        "preview_id",
        "actor_id",
    ] {
        text(release, k)?;
    }
    for k in [
        "commit_sha",
        "validated_tree_sha",
        "expected_main_head",
        "merge_commit_sha",
    ] {
        let s = text(release, k)?;
        ensure!(hex(s, 40) || hex(s, 64), "invalid release source identity");
    }
    ensure!(
        release["merge_commit_sha"] != release["commit_sha"],
        "release must record new merge commit"
    );
    ensure!(
        build["schema_version"] == 1 && build["platform"] == "linux/arm64",
        "unsupported build receipt"
    );
    ensure!(
        build["built_commit"] == release["commit_sha"]
            && build["tree_sha"] == release["validated_tree_sha"],
        "build source does not match accepted tree"
    );
    let (source, name, hash) = image_parts(text(build, "image")?)?;
    ensure!(
        ["localhost:17350", "127.0.0.1:17350"].contains(&source),
        "artifact must come from Foundry registry"
    );
    let (_, reviewed_name, reviewed_hash) = image_parts(text(release, "artifact_digest")?)?;
    ensure!(
        name == reviewed_name && hash == reviewed_hash && build["artifact_digest"] == hash,
        "build differs from reviewed digest"
    );
    ensure!(
        hex(text(build, "recipe_hash")?, 64),
        "build recipe provenance missing"
    );
    let mut result = json!({"built_commit":release["commit_sha"],"validated_tree_sha":release["validated_tree_sha"],"expected_main_head":release["expected_main_head"],"merge_commit_sha":release["merge_commit_sha"],"artifact_digest":hash,"build_id":build["build_id"],"recipe_hash":build["recipe_hash"],"component":component,"source_image":build["image"],"reviewed_image":release["artifact_digest"],"release_id":release["idempotency_key"],"run_id":release["run_id"]});
    for k in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "branch_ref",
        "validation_id",
        "preview_id",
        "actor_id",
    ] {
        result[k] = release[k].clone();
    }
    Ok(result)
}
