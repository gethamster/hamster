use crate::cluster;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub(super) fn stop(stack: &Value, images: &Value) -> Result<Value> {
    cluster::target(stack)?;
    let mut resources = Vec::new();
    for name in ["adam", "horde", "releases", "signals"] {
        resources.push((
            format!("statefulset/{name}"),
            images["components"][name]["image"].clone(),
        ));
    }
    if stack["dependencies"]["walgit"]["mode"] == "bundled" {
        resources.push((
            "statefulset/walgit".into(),
            images["dependencies"]["walgit"]["image"].clone(),
        ));
    }
    resources.push((
        "deployment/studio".into(),
        images["applications"]["studio"]["image"].clone(),
    ));
    if cluster::cloud_agent::enabled(stack) {
        resources.push((
            "statefulset/native-agent".into(),
            images["applications"]["agent"]["image"].clone(),
        ));
    }
    // Inspect every target before any effect; never scale a foreign workload.
    for (resource, image) in &resources {
        let raw = cluster::kube(stack, &["get", resource, "-o", "json"], None)?;
        let spec: Value = serde_json::from_str(&raw)
            .map_err(|_| anyhow::anyhow!("invalid cloud workload response"))?;
        ensure!(
            spec["metadata"]["annotations"]["meta.helm.sh/release-name"] == "hamster-system"
                && spec["metadata"]["namespace"] == stack["cluster"]["namespace"]
                && spec["spec"]["template"]["spec"]["containers"]
                    .as_array()
                    .is_some_and(|containers| containers
                        .iter()
                        .any(|container| container["image"] == *image)),
            "cloud workload ownership or installed image differs from its receipt"
        );
    }
    let targets: Vec<_> = resources
        .iter()
        .map(|(resource, _)| resource.as_str())
        .collect();
    let mut args = vec!["scale", "--replicas=0"];
    args.extend(targets);
    cluster::kube(stack, &args, None)?;
    Ok(
        json!({"profile":"cloud","stopped":true,"infrastructurePreserved":true,"statePreserved":true}),
    )
}
