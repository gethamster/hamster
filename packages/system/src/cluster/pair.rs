//! Private Discovery pair deployment and guarded certificate-edge attachment.
use super::{command, edge, kube, public_address, secrets, text};
use anyhow::{Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};
const IDENTITY: [&str; 6] = [
    "ADAM_RUNS_OIDC_ISSUER",
    "ADAM_RUNS_OIDC_AUDIENCE",
    "ADAM_RUNS_OIDC_JWKS_URL",
    "ADAM_RUNS_GRANTS_JSON",
    "ADAM_RUNS_AGENT_TOKEN",
    "ADAM_BROWSER_PUBLIC_ORIGIN",
];
const DELIVERY: [&str; 3] = [
    "ADAM_RUNS_HORDE_BRIDGE_URL",
    "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON",
    "ADAM_RUNS_PROJECT_REPOSITORIES_JSON",
];
// Reject duplicate object members instead of allowing last-write-wins credentials.
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                write!(f, "unique string settings")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut a: A,
            ) -> std::result::Result<Unique, A::Error> {
                let mut m = serde_json::Map::new();
                while let Some((k, v)) = a.next_entry::<String, String>()? {
                    if m.insert(k, Value::String(v)).is_some() {
                        return Err(serde::de::Error::custom("duplicate setting"));
                    }
                }
                Ok(Unique(Value::Object(m)))
            }
        }
        d.deserialize_map(V)
    }
}
pub fn read_private(path: &Path) -> Result<Value> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| anyhow::anyhow!("cannot open private environment"))?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.mode() & 0o7777 != 0o600 || meta.len() > 65536 {
        bail!("environment must be a bounded regular 0600 file");
    }
    let mut raw = Vec::new();
    file.take(65537).read_to_end(&mut raw)?;
    if raw.len() > 65536 {
        bail!("private environment exceeded bound");
    }
    serde_json::from_slice::<Unique>(&raw)
        .map(|u| u.0)
        .map_err(|_| anyhow::anyhow!("invalid private environment JSON"))
}
pub fn validate(stack: &Value, images: &Value, envs: &Value) -> Result<()> {
    edge::render(stack)?;
    if stack["cluster"]["system_node_pool"] != "system-workloads"
        || stack["public_adam"]["browser_login_enabled"] != true
    {
        bail!("private pair requires system-workloads pool and browser authentication");
    }
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../distribution/images.lock.example.json"
    ))?;
    let mut names = BTreeSet::new();
    for component in ["adam", "adam-runs"] {
        if images["components"][component] != pins["components"][component] {
            bail!("pair images must match reviewed published pins");
        }
        let secret = text(&stack["components"][component], "existing_secret")?;
        if !super::name(secret) || !names.insert(secret) {
            bail!("pair requires distinct existing Secrets");
        }
        let extra: &[&str] = if component == "adam" {
            &[
                "ADAM_APP_ROOT",
                "ADAM_DB",
                "ADAM_RUNS_API_URL",
                "ANTHROPIC_API_KEY",
            ]
        } else {
            &[
                "ADAM_RUNS_DATABASE",
                "ADAM_RUNS_BIND",
                "ADAM_RUNS_ACCEPTANCE_HMAC_KEY",
                "ADAM_BROWSER_GOOGLE_CLIENT_ID",
                "ADAM_BROWSER_GOOGLE_CLIENT_SECRET",
            ]
        };
        let expected: BTreeSet<_> = IDENTITY.iter().chain(extra).copied().collect();
        let env = envs[component]
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("pair environment missing"))?;
        let actual: BTreeSet<_> = env.keys().map(String::as_str).collect();
        if actual != expected {
            if component == "adam-runs" && DELIVERY.iter().any(|k| actual.contains(k)) {
                bail!(
                    "Delivery submission requires a published verified capable Runs image; no approved source revisions configured"
                );
            }
            bail!("pair environment incomplete or contains unsupported settings");
        }
        if env
            .values()
            .any(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
        {
            bail!("pair environment requires nonempty string values");
        }
    }
    let c = &envs["adam"];
    let r = &envs["adam-runs"];
    for key in IDENTITY {
        if c[key] != r[key] {
            bail!("pair identity settings differ");
        }
    }
    if text(r, "ADAM_RUNS_AGENT_TOKEN")?.len() < 32
        || c["ADAM_APP_ROOT"] != "/app"
        || c["ADAM_DB"] != "/data/adam.db"
        || c["ADAM_RUNS_API_URL"] != "http://127.0.0.1:8080"
        || r["ADAM_RUNS_DATABASE"] != "/runs/runs.db"
        || r["ADAM_RUNS_BIND"] != "0.0.0.0:8080"
    {
        bail!("pair storage or sidecar contract invalid");
    }
    if STANDARD
        .decode(text(r, "ADAM_RUNS_ACCEPTANCE_HMAC_KEY")?)
        .map_err(|_| anyhow::anyhow!("invalid signing key"))?
        .len()
        != 32
    {
        bail!("signing key must decode to 32 bytes");
    }
    let grants: Value = serde_json::from_str(text(r, "ADAM_RUNS_GRANTS_JSON")?)
        .map_err(|_| anyhow::anyhow!("invalid grants"))?;
    let grants = grants
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("grants must be array"))?;
    if grants.is_empty() {
        bail!("explicit pair grants required");
    }
    let mut subjects = BTreeSet::new();
    for g in grants {
        let subject = text(g, "subject")?;
        if !(10..=30).contains(&subject.len()) || !subject.bytes().all(|b| b.is_ascii_digit()) {
            bail!("pair requires Google numeric subject");
        }
        subjects.insert(subject);
        for k in ["tenant_id", "project_id"] {
            let v = text(g, k)?;
            if v.is_empty()
                || v.len() > 128
                || !v
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                bail!("invalid pair project identity");
            }
        }
        let roles = g["roles"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("roles missing"))?;
        if roles.is_empty()
            || roles.iter().any(|r| {
                r.as_str()
                    .is_none_or(|s| !["reader", "contributor", "operator"].contains(&s))
            })
        {
            bail!("pair supports investigation roles only");
        }
    }
    let invited: BTreeSet<_> = stack["public_adam"]["invited_subjects"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invitations missing"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if subjects != invited {
        bail!("grants differ from invitations");
    }
    secrets::browser(stack, envs)
}
pub fn render(stack: &Value, images: &Value, envs: &Value) -> Result<Value> {
    validate(stack, images, envs)?;
    let mut components = json!({});
    for n in ["adam", "adam-runs"] {
        components[n] = json!({"image":images["components"][n]["image"],"port":if n=="adam"{3000}else{8080},"healthPath":if n=="adam"{"/"}else{"/healthz"},"existingSecret":stack["components"][n]["existing_secret"],"storageGi":20,"dataMount":if n=="adam"{"/data"}else{"/runs"}});
    }
    let values = json!({"global":{"namespace":"hamster-system","systemNodePool":"system-workloads","publicAdam":{"enabled":false}},"components":components});
    let chart = crate::resources::chart()?;
    let raw = command(
        "helm",
        &[
            "template",
            "hamster-system",
            chart
                .path()
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid chart path"))?,
            "--namespace",
            "hamster-system",
            "--values",
            "-",
        ],
        Some(&serde_json::to_string(&values)?),
    )?;
    let mut docs = Vec::new();
    for document in serde_yaml::Deserializer::from_str(&raw) {
        let d = Value::deserialize(document)?;
        if (d["kind"] == "StatefulSet" && d["metadata"]["name"] == "adam")
            || (d["kind"] == "NetworkPolicy" && d["metadata"]["name"] == "adam-ingress")
        {
            docs.push(d);
        }
    }
    if docs.len() != 2 {
        bail!("pair chart produced unexpected resources");
    }
    let state = docs
        .iter_mut()
        .find(|d| d["kind"] == "StatefulSet")
        .ok_or_else(|| anyhow::anyhow!("pair StatefulSet missing"))?;
    state["spec"]["template"]["spec"]["automountServiceAccountToken"] = json!(false);
    for c in state["spec"]["template"]["spec"]["containers"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("pair containers missing"))?
    {
        c["securityContext"] =
            json!({"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}});
    }
    let service = json!({"apiVersion":"v1","kind":"Service","metadata":{"name":"adam-private","labels":state["metadata"]["labels"]},"spec":{"type":"ClusterIP","selector":state["spec"]["selector"]["matchLabels"],"ports":[{"name":"http","port":3000,"targetPort":"http","protocol":"TCP"}]}});
    let policy = docs
        .iter_mut()
        .find(|d| d["kind"] == "NetworkPolicy")
        .ok_or_else(|| anyhow::anyhow!("pair NetworkPolicy missing"))?;
    policy["metadata"]["name"] = json!("adam-private-ingress");
    policy["spec"]["ingress"] = json!([{"ports":[{"protocol":"TCP","port":3000}]}]);
    docs.push(service);
    for d in &mut docs {
        d["metadata"]["namespace"] = json!("hamster-system");
        d["metadata"]["annotations"] = json!({"meta.helm.sh/release-name":"hamster-system","meta.helm.sh/release-namespace":"hamster-system"});
    }
    Ok(json!({"apiVersion":"v1","kind":"List","items":docs}))
}
fn get(stack: &Value, kind: &str, name: &str) -> Result<Value> {
    serde_json::from_str(&kube(stack, &["get", kind, name, "-o", "json"], None)?)
        .map_err(|_| anyhow::anyhow!("invalid resource JSON"))
}
fn check_edge(stack: &Value, active: bool) -> Result<Value> {
    let manifest = edge::render(stack)?;
    let mut service = Value::Null;
    for desired in manifest["items"].as_array().expect("constructed manifest") {
        let current = get(
            stack,
            text(desired, "kind")?,
            text(&desired["metadata"], "name")?,
        )?;
        if !edge::identical(&current, desired) {
            bail!("edge must remain exact owned closed bootstrap");
        }
        if active
            && ((desired["kind"] == "ManagedCertificate"
                && current["status"]["certificateStatus"] != "Active")
                || (desired["kind"] == "Ingress"
                    && current["status"]["loadBalancer"]["ingress"]
                        .as_array()
                        .is_none_or(Vec::is_empty)))
        {
            bail!("certificate and ingress must be active");
        }
        if desired["kind"] == "Service" {
            service = current;
        }
    }
    Ok(service)
}
fn check_secrets(stack: &Value, envs: &Value) -> Result<()> {
    for n in ["adam", "adam-runs"] {
        let secret = get(
            stack,
            "secret",
            text(&stack["components"][n], "existing_secret")?,
        )?;
        if secrets::environment(&secret)? != envs[n] {
            bail!("existing Secret differs from private environment");
        }
    }
    Ok(())
}
pub fn deploy(stack: &Value, images: &Value, envs: &Value) -> Result<Value> {
    let manifest = render(stack, images, envs)?;
    check_edge(stack, false)?;
    check_secrets(stack, envs)?;
    for d in manifest["items"].as_array().expect("constructed manifest") {
        let raw = kube(
            stack,
            &[
                "get",
                text(d, "kind")?,
                text(&d["metadata"], "name")?,
                "--ignore-not-found",
                "-o",
                "json",
            ],
            None,
        )?;
        if !raw.is_empty() {
            let v: Value = serde_json::from_str(&raw)?;
            if v["metadata"]["labels"]["app.kubernetes.io/managed-by"] != "Helm"
                || v["metadata"]["annotations"]["meta.helm.sh/release-name"] != "hamster-system"
                || v["metadata"]["annotations"]["meta.helm.sh/release-namespace"]
                    != "hamster-system"
            {
                bail!("private resource not owned by intended Helm release");
            }
        }
    }
    kube(
        stack,
        &["apply", "-f", "-"],
        Some(&serde_json::to_string(&manifest)?),
    )?;
    kube(
        stack,
        &["rollout", "status", "statefulset/adam", "--timeout=120s"],
        None,
    )?;
    Ok(json!({"deployed":true,"public_edge_opened":false}))
}
pub fn check_pod(actual: &Value, expected: &Value) -> Result<()> {
    for k in [
        "nodeSelector",
        "securityContext",
        "automountServiceAccountToken",
    ] {
        if actual[k] != expected[k] {
            bail!("pair pod placement or security differs");
        }
    }
    for k in ["initContainers", "hostNetwork", "hostPID", "hostIPC"] {
        if !actual[k].is_null() && actual[k] != false && actual[k] != json!([]) {
            bail!("unsupported pod execution override");
        }
    }
    if actual["serviceAccountName"].as_str().unwrap_or("default") != "default" {
        bail!("unsupported service account");
    }
    let containers = actual["containers"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("pod containers missing"))?;
    if containers.len() != 2 {
        bail!("pair container count differs");
    }
    for reviewed in expected["containers"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("reviewed containers missing"))?
    {
        let current = containers
            .iter()
            .find(|c| c["name"] == reviewed["name"])
            .ok_or_else(|| anyhow::anyhow!("pair container missing"))?;
        for k in ["env", "command", "args"] {
            if !current[k].is_null() && current[k] != json!([]) {
                bail!("unsupported container override");
            }
        }
        for k in [
            "image",
            "imagePullPolicy",
            "envFrom",
            "volumeMounts",
            "securityContext",
        ] {
            if current[k] != reviewed[k] {
                bail!("container image, credentials, mounts or security differs");
            }
        }
        let mut ports = current["ports"].clone();
        for p in ports
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("container ports missing"))?
        {
            if p["protocol"] == "TCP" {
                p.as_object_mut().expect("port object").remove("protocol");
            }
        }
        if ports != reviewed["ports"] {
            bail!("container ports differ");
        }
    }
    Ok(())
}
fn check_runtime(stack: &Value, images: &Value, envs: &Value) -> Result<()> {
    let manifest = render(stack, images, envs)?;
    let docs = manifest["items"].as_array().expect("manifest array");
    let reviewed = docs
        .iter()
        .find(|d| d["kind"] == "StatefulSet")
        .expect("rendered state");
    let private = docs
        .iter()
        .find(|d| d["kind"] == "Service")
        .expect("rendered service");
    if !edge::identical(&get(stack, "service", "adam-private")?, private) {
        bail!("private Service differs");
    }
    let state = get(stack, "statefulset", "adam")?;
    if state["spec"]["selector"] != reviewed["spec"]["selector"] {
        bail!("StatefulSet selector differs");
    }
    let expected = &reviewed["spec"]["template"]["spec"];
    check_pod(&state["spec"]["template"]["spec"], expected)?;
    let claims = state["spec"]["volumeClaimTemplates"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("claims missing"))?;
    let names: BTreeSet<_> = claims
        .iter()
        .filter_map(|c| c["metadata"]["name"].as_str())
        .collect();
    if claims.len() != 2
        || names != BTreeSet::from(["data", "runs-data"])
        || claims.iter().any(|c| {
            c["spec"]["accessModes"] != json!(["ReadWriteOnce"])
                || c["spec"]["resources"]["requests"]["storage"] != "20Gi"
        })
    {
        bail!("retained claims differ");
    }
    let status = &state["status"];
    let revision = text(status, "updateRevision")?;
    if revision.is_empty()
        || status["readyReplicas"] != 1
        || status["observedGeneration"] != state["metadata"]["generation"]
        || status["currentRevision"] != revision
    {
        bail!("pair not ready at reviewed revision");
    }
    let pod = get(stack, "pod", "adam-0")?;
    let owner = json!([{"apiVersion":"apps/v1","kind":"StatefulSet","name":"adam","uid":state["metadata"]["uid"],"controller":true,"blockOwnerDeletion":true}]);
    if pod["metadata"]["ownerReferences"] != owner
        || pod["metadata"]["labels"]["controller-revision-hash"] != revision
    {
        bail!("pod owner/revision differs");
    }
    check_pod(&pod["spec"], expected)?;
    let vols = pod["spec"]["volumes"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("volumes missing"))?;
    if vols.len() != 2
        || vols.iter().any(|v| {
            !matches!(v["name"].as_str(), Some("data" | "runs-data"))
                || v["persistentVolumeClaim"]
                    != json!({"claimName":format!("{}-adam-0",v["name"].as_str().unwrap_or(""))})
        })
    {
        bail!("pod PVC mounts differ");
    }
    let statuses = pod["status"]["containerStatuses"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("container status missing"))?;
    if pod["status"]["phase"] != "Running"
        || statuses.len() != 2
        || statuses
            .iter()
            .filter_map(|c| c["name"].as_str())
            .collect::<BTreeSet<_>>()
            != BTreeSet::from(["adam", "adam-runs"])
    {
        bail!("pair not running both containers");
    }
    for c in statuses {
        let name = text(c, "name")?;
        if c["ready"] != true
            || text(c, "imageID")?.split('@').next_back()
                != text(&images["components"][name], "image")?
                    .split('@')
                    .next_back()
        {
            bail!("running container digest differs");
        }
    }
    Ok(())
}
fn verify_redirect(stack: &Value, response: &reqwest::blocking::Response) -> Result<()> {
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| anyhow::anyhow!("login redirect missing"))?;
    let url = url::Url::parse(location)?;
    let query = url.query_pairs().into_owned().fold(
        std::collections::BTreeMap::<String, Vec<String>>::new(),
        |mut m, (k, v)| {
            m.entry(k).or_default().push(v);
            m
        },
    );
    if response.status().as_u16() != 303
        || url.scheme() != "https"
        || url.host_str() != Some("accounts.google.com")
        || url.port().is_some()
        || url.path() != "/o/oauth2/v2/auth"
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("login must redirect to exact Google endpoint");
    }
    let callback = format!(
        "https://{}/auth/callback",
        text(&stack["public_adam"], "host")?
    );
    for (k, v) in [
        ("client_id", text(&stack["public_adam"], "oidc_audience")?),
        ("redirect_uri", &callback),
        ("response_type", "code"),
        ("scope", "openid"),
        ("code_challenge_method", "S256"),
    ] {
        if query.get(k) != Some(&vec![v.to_string()]) {
            bail!("login redirect identity or PKCE contract differs");
        }
    }
    for k in ["state", "nonce", "code_challenge"] {
        if query.get(k).is_none_or(|v| v.len() != 1 || v[0].len() < 32) {
            bail!("login state/nonce/PKCE missing");
        }
    }
    Ok(())
}
fn canary(stack: &Value) -> Result<()> {
    super::with_forward(stack, "adam-private", 3000, |origin| {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        for (path, cookie) in [
            ("/auth/session", None),
            ("/eve/v1/info", None),
            ("/auth/session", Some("__Host-adam-session=malformed")),
            ("/auth/callback?code=invalid&state=invalid", None),
        ] {
            let mut request = client.get(format!("{origin}{path}"));
            if let Some(cookie) = cookie {
                request = request.header("cookie", cookie);
            }
            let response = request.send()?;
            if response.status().as_u16() != 401 {
                bail!("private anonymous and malformed requests must be denied");
            }
            let mut bytes = Vec::new();
            response.take(8193).read_to_end(&mut bytes)?;
            if bytes.len() > 8192 {
                bail!("canary response exceeded bound");
            }
        }
        let response = client.get(format!("{origin}/auth/login")).send()?;
        verify_redirect(stack, &response)?;
        let mut bytes = Vec::new();
        response.take(8193).read_to_end(&mut bytes)?;
        if bytes.len() > 8192 {
            bail!("canary response exceeded bound");
        }
        Ok(())
    })
}
pub fn attach(stack: &Value, images: &Value, envs: &Value) -> Result<Value> {
    validate(stack, images, envs)?;
    public_address(stack)?;
    let service = check_edge(stack, true)?;
    check_secrets(stack, envs)?;
    check_runtime(stack, images, envs)?;
    canary(stack)?;
    let patch = json!([{"op":"test","path":"/metadata/resourceVersion","value":service["metadata"]["resourceVersion"]},{"op":"test","path":"/spec/selector","value":{"hamster.system/adam-edge-bootstrap":"closed"}},{"op":"replace","path":"/spec/selector","value":{"app.kubernetes.io/part-of":"hamster-system","app.kubernetes.io/name":"adam"}}]);
    kube(
        stack,
        &[
            "patch",
            "service",
            "adam",
            "--type=json",
            "--patch-file=/dev/stdin",
        ],
        Some(&serde_json::to_string(&patch)?),
    )?;
    Ok(json!({"edge_attached":true,"production_readiness_unchanged":true}))
}
