use super::{command, kube, target};
use anyhow::{Result, bail};
use serde_json::{Value, json};
pub const CLAIMS: [(&str, &str); 6] = [
    ("adam", "data-adam-0"),
    ("adam-runs", "runs-data-adam-0"),
    ("horde", "data-horde-0"),
    ("releases", "data-releases-0"),
    ("signals", "data-signals-0"),
    ("horde-repos", "repos-horde-0"),
];
pub fn manifest(namespace: &str, stamp: &str) -> Result<Value> {
    if !super::name(namespace) || stamp.len() != 14 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid snapshot namespace or UTC timestamp");
    }
    Ok(
        json!({"apiVersion":"v1","kind":"List","items":CLAIMS.iter().map(|(name,claim)|json!({"apiVersion":"snapshot.storage.k8s.io/v1","kind":"VolumeSnapshot","metadata":{"name":format!("system-{name}-{stamp}"),"namespace":namespace,"labels":{"app.kubernetes.io/part-of":"hamster-system","hamster.system/component":name}},"spec":{"volumeSnapshotClassName":"hamster-retain-pd","source":{"persistentVolumeClaimName":claim}}})).collect::<Vec<_>>()}),
    )
}
pub fn run(stack: &Value, apply: bool, confirmation: &str) -> Result<Value> {
    let (context, namespace) = target(stack)?;
    let stamp = command("date", &["-u", "+%Y%m%d%H%M%S"], None)?;
    let request = manifest(namespace, &stamp)?;
    if !apply {
        return Ok(request);
    }
    if confirmation != context {
        bail!("--confirm-context must match the stack context");
    }
    if command("kubectl", &["config", "current-context"], None)? != context {
        bail!("active kubectl context differs from target");
    }
    let class: Value = serde_json::from_str(&kube(
        stack,
        &[
            "get",
            "volumesnapshotclass",
            "hamster-retain-pd",
            "-o",
            "json",
        ],
        None,
    )?)?;
    if class["driver"] != "pd.csi.storage.gke.io" || class["deletionPolicy"] != "Retain" {
        bail!("snapshot class must retain GKE Persistent Disk snapshots");
    }
    for (_, claim) in CLAIMS {
        kube(stack, &["get", "pvc", claim, "-o", "name"], None)?;
    }
    kube(
        stack,
        &["apply", "-f", "-"],
        Some(&serde_json::to_string(&request)?),
    )?;
    for item in request["items"].as_array().expect("constructed array") {
        let resource = format!("volumesnapshot/{}", super::text(&item["metadata"], "name")?);
        kube(
            stack,
            &[
                "wait",
                "--for=jsonpath={.status.readyToUse}=true",
                &resource,
                "--timeout=10m",
            ],
            None,
        )?;
    }
    Ok(json!({"snapshots_ready":6,"manifest":request,"crash_consistent":true}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn six_retained_claims() {
        let m = manifest("hamster-system", "20260929120000").unwrap();
        assert_eq!(m["items"].as_array().unwrap().len(), 6);
        assert!(manifest("x", "bad").is_err());
    }
    #[test]
    fn target_must_match() {
        assert!(target(&json!({"cluster":{"gcp_project":"prod","name":"cluster","zone":"us-central1-a","namespace":"hamster-system","kube_context":"default"}})).is_err());
    }
}
