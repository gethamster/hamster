use super::{CONTEXT, NAMESPACE, Profile, REGISTRY};
use serde_json::{Value, json};
const RUNNER: &str = "us-central1-docker.pkg.dev/horde-fleet/horde-build/runner@sha256:6a0a52e80c0d198b3b1314c68975302048b0830c14e42fc91dffb62b457d5a8c";
const DIND: &str = "docker.io/library/docker@sha256:3ef33f2e220b79ed3ef3b99d81746f06f306cd6340e2cb7331d17ae996e74cb6";
pub(super) const HORDE_IMAGE: &str = "us-central1-docker.pkg.dev/horde-fleet/hamster-system/horde@sha256:348d9e8d5333f2943cb2eba995e5e900b0efdba5d23a9fcbe5470e4e2ca72d3c";
pub(super) fn resources() -> Vec<Value> {
    vec![
        json!({"apiVersion":"v1","kind":"Namespace","metadata":{"name":NAMESPACE,"labels":{"pod-security.kubernetes.io/enforce":"privileged"}}}),
        json!({"apiVersion":"v1","kind":"ServiceAccount","metadata":{"name":"adam-image-builder","namespace":NAMESPACE},"automountServiceAccountToken":false}),
        json!({"apiVersion":"v1","kind":"PersistentVolumeClaim","metadata":{"name":"adam-build-cache","namespace":NAMESPACE},"spec":{"accessModes":["ReadWriteOnce"],"storageClassName":"standard-rwo","resources":{"requests":{"storage":"200Gi"}}}}),
    ]
}
fn script(profile: &Profile, cache_only: bool) -> String {
    let mut preflight = String::new();
    let mut builds = String::new();
    for (target, image) in &profile.images {
        if !cache_only {
            preflight.push_str(&format!(r#"ref="$REGISTRY/{image}"
if docker buildx imagetools inspect "$ref" >/source/tag-check 2>/source/tag-error; then
 echo 'refusing existing immutable tag; reconcile its receipt first' >&2; exit 2
elif ! grep -Eq 'manifest unknown|NAME_UNKNOWN|MANIFEST_UNKNOWN|: not found([[:space:]]|$)' /source/tag-error; then
 echo 'cannot establish immutable tag absence' >&2; exit 2
fi
"#));
        }
        let target_flag = if profile.name == "adam" {
            format!(" --target {target}")
        } else {
            String::new()
        };
        let extra = match profile.name {
            "signals" | "signals-0.1.5" => format!(
                " --build-arg GO_IMAGE=golang@sha256:8ac98ca534ac3f51e1f420a1dd2c15e74c75cfa0f23f3ad27eb5d7236c349a0c --build-arg RUNTIME_IMAGE=gcr.io/distroless/static-debian12@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab --label org.opencontainers.image.version={}",
                profile.version().expect("versioned service profile")
            ),
            "bridge" => format!(
                " --build-arg HORDE_IMAGE={HORDE_IMAGE} --label org.opencontainers.image.base.name={HORDE_IMAGE}"
            ),
            _ => String::new(),
        };
        let output = if cache_only {
            " --output type=cacheonly".into()
        } else {
            format!(
                " --metadata-file /source/{target}.metadata.json --output \"type=image,name=$REGISTRY/{image},push=true\""
            )
        };
        builds.push_str(&format!("docker buildx build --progress=plain --platform linux/amd64 --build-arg SOURCE_DATE_EPOCH=\"$SOURCE_DATE_EPOCH\" --label org.opencontainers.image.revision=\"$SOURCE_REV\" --label org.opencontainers.image.source={} --file {}{target_flag}{extra}{output} .\n",profile.source,profile.dockerfile));
    }
    include_str!("runner.sh")
        .replace("__PREFLIGHT__", &preflight)
        .replace("__BUILDS__", &builds)
}
pub(super) fn job(
    profile: &Profile,
    revision: &str,
    epoch: u64,
    cache_only: bool,
    name: &str,
) -> Value {
    let mounts = json!([{"name":"source","mountPath":"/source"},{"name":"sock","mountPath":"/var/run"},{"name":"cache","mountPath":"/cache"}]);
    json!({"apiVersion":"batch/v1","kind":"Job","metadata":{"name":name,"namespace":NAMESPACE,"annotations":{"system.source-context":CONTEXT}},"spec":{"backoffLimit":0,"activeDeadlineSeconds":3600,"template":{"spec":{
    "restartPolicy":"Never","serviceAccountName":"adam-image-builder","automountServiceAccountToken":false,
    "nodeSelector":{"workload":"horde-build-x64","kubernetes.io/arch":"amd64"},"tolerations":[{"key":"horde-build","operator":"Equal","value":"x64","effect":"NoSchedule"}],
    "volumes":[{"name":"cache","persistentVolumeClaim":{"claimName":"adam-build-cache"}},{"name":"source","emptyDir":{"sizeLimit":"2Gi"}},{"name":"sock","emptyDir":{"sizeLimit":"64Mi"}}],
    "initContainers":[{"name":"docker","image":DIND,"restartPolicy":"Always","command":["dockerd","--host=unix:///var/run/docker.sock","--data-root=/cache/docker","--log-driver=local","--log-opt=max-size=20m","--log-opt=max-file=3"],"securityContext":{"privileged":true},"volumeMounts":mounts,"resources":{"requests":{"cpu":"250m","memory":"4Gi"},"limits":{"memory":"16Gi"}}}],
    "containers":[{"name":"builder","image":RUNNER,"securityContext":{"runAsUser":0},"command":["bash","-c",script(profile,cache_only)],"volumeMounts":mounts,
    "env":[{"name":"DOCKER_HOST","value":"unix:///var/run/docker.sock"},{"name":"SOURCE_REV","value":revision},{"name":"SOURCE_DATE_EPOCH","value":epoch.to_string()},{"name":"REGISTRY","value":REGISTRY},{"name":"CACHE_ONLY","value":cache_only.to_string()},{"name":"PROFILE","value":profile.name}],
    "resources":{"requests":{"cpu":"7","memory":"24Gi","ephemeral-storage":"2Gi"},"limits":{"memory":"24Gi","ephemeral-storage":"4Gi"}}}]
    }}}})
}
