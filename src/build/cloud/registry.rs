use super::{Profile, REGISTRY};
use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};
pub(super) fn select(remote: &Value, reference: &str) -> Result<Value> {
    let expected = reference
        .rsplit_once('@')
        .ok_or_else(|| anyhow!("immutable cloud image reference required"))?
        .1;
    ensure!(
        super::super::registry::digest(expected),
        "invalid cloud image digest"
    );
    ensure!(
        remote["manifest"]["digest"] == expected,
        "registry returned a different immutable manifest digest"
    );
    let images = &remote["image"];
    let image = if let Some(children) = remote["manifest"]["manifests"].as_array() {
        let children: Vec<_> = children
            .iter()
            .filter(|x| x["platform"]["os"] == "linux" && x["platform"]["architecture"] == "amd64")
            .collect();
        ensure!(
            children.len() == 1,
            "index must have exactly one Linux amd64 manifest"
        );
        let candidates: Vec<_> = if images.get("os").is_some() {
            vec![images]
        } else {
            images
                .as_object()
                .ok_or_else(|| anyhow!("invalid image config map"))?
                .values()
                .collect()
        };
        let candidates: Vec<_> = candidates
            .into_iter()
            .filter(|x| x["os"] == "linux" && x["architecture"] == "amd64")
            .collect();
        ensure!(
            candidates.len() == 1,
            "index has ambiguous or missing Linux amd64 config"
        );
        candidates[0]
    } else {
        images
    };
    ensure!(
        image["os"] == "linux" && image["architecture"] == "amd64",
        "unexpected cloud image platform"
    );
    Ok(json!({"RepoDigests":[reference],"Config":image["config"]}))
}
fn remote(reference: &str) -> Result<Value> {
    let output = crate::cluster::command(
        "docker",
        &[
            "buildx",
            "imagetools",
            "inspect",
            reference,
            "--format",
            r#"{"manifest":{{json .Manifest}},"image":{{json .Image}}}"#,
        ],
        None,
    )?;
    serde_json::from_str(&output).map_err(|_| anyhow!("invalid registry inspection response"))
}
pub(super) fn inspect(reference: &str) -> Result<Value> {
    inspect_with(reference, remote)
}
pub(super) fn inspect_with(
    reference: &str,
    lookup: impl Fn(&str) -> Result<Value>,
) -> Result<Value> {
    let remote = lookup(reference)?;
    let selected = select(&remote, reference)?;
    if let Some(children) = remote["manifest"]["manifests"].as_array() {
        let child = children
            .iter()
            .find(|x| x["platform"]["os"] == "linux" && x["platform"]["architecture"] == "amd64")
            .ok_or_else(|| anyhow!("missing runtime child"))?;
        let digest = child["digest"]
            .as_str()
            .filter(|x| super::super::registry::digest(x))
            .ok_or_else(|| anyhow!("invalid runtime child digest"))?;
        let child_ref = format!("{}@{digest}", reference.split('@').next().unwrap());
        let child_image = select(&lookup(&child_ref)?, &child_ref)?;
        ensure!(
            selected["Config"] == child_image["Config"],
            "selected config does not match approved runtime child"
        );
    }
    Ok(selected)
}
pub(super) fn verify_receipt(
    profile: &Profile,
    receipt: &Value,
    revision: &str,
    inspect: impl Fn(&str) -> Result<Value>,
) -> Result<Value> {
    ensure!(
        receipt["sourceRevision"] == revision && receipt["cacheOnly"] == false,
        "receipt is not publication of accepted source"
    );
    if profile.name != "adam" {
        ensure!(
            receipt["profile"] == profile.name,
            "receipt identifies a different service profile"
        );
    }
    let mut verified = serde_json::Map::new();
    for (target, image) in &profile.images {
        let digest = receipt["images"][target]
            .as_str()
            .filter(|x| super::super::registry::digest(x))
            .ok_or_else(|| anyhow!("receipt lacks immutable image digest"))?;
        let reference = format!("{REGISTRY}/{}@{digest}", image.split(':').next().unwrap());
        let actual = inspect(&reference)?;
        let labels = &actual["Config"]["Labels"];
        ensure!(
            actual["RepoDigests"]
                .as_array()
                .is_some_and(|list| list.iter().any(|x| x == &reference))
                && labels["org.opencontainers.image.revision"] == revision
                && labels["org.opencontainers.image.source"] == profile.source,
            "artifact digest or source identity mismatch; promotion held"
        );
        if let Some(version) = profile.version() {
            ensure!(
                labels["org.opencontainers.image.version"] == version,
                "service version label mismatch"
            );
        }
        if profile.name == "bridge" {
            ensure!(
                labels["org.opencontainers.image.base.name"] == super::render::HORDE_IMAGE,
                "service base image label mismatch"
            );
        }
        verified.insert(
            (*target).into(),
            json!({"reference":reference,"labels":labels}),
        );
    }
    let mut result = receipt.clone();
    result["verifiedArtifacts"] = Value::Object(verified);
    result["artifactIdentityVerified"] = json!(true);
    result["runtimeValidation"] = json!("required separately before promotion");
    Ok(result)
}
