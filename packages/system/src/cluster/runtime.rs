use super::{command, kube, public_address, secrets, target, text, validate};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};
fn json_command(program: &str, args: &[&str]) -> Result<Value> {
    serde_json::from_str(&command(program, args, None)?)
        .map_err(|_| anyhow::anyhow!("invalid command JSON response"))
}
fn get(stack: &Value, namespace: &str, kind: &str, id: &str) -> Result<Value> {
    let (context, _) = target(stack)?;
    json_command(
        "kubectl",
        &[
            "--context",
            context,
            "-n",
            namespace,
            "get",
            kind,
            id,
            "-o",
            "json",
        ],
    )
}
fn entries<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}
fn binding(policy: &Value, role: &str, member: &str) -> bool {
    entries(policy, "bindings")
        .any(|b| b["role"] == role && entries(b, "members").any(|m| m == member))
}
pub fn cluster(stack: &Value) -> Result<()> {
    let (context, ns) = target(stack)?;
    let c = &stack["cluster"];
    if command("kubectl", &["config", "current-context"], None)? != context {
        bail!("active kubectl context differs from selected cluster");
    }
    let project = format!("--project={}", text(c, "gcp_project")?);
    let zone = format!("--zone={}", text(c, "zone")?);
    let cluster_arg = format!("--cluster={}", text(c, "name")?);
    let info = json_command(
        "gcloud",
        &[
            "container",
            "clusters",
            "describe",
            text(c, "name")?,
            &zone,
            &project,
            "--format=json",
        ],
    )?;
    if info["privateClusterConfig"]["enablePrivateNodes"] != true
        || !(info["networkConfig"]["datapathProvider"] == "ADVANCED_DATAPATH"
            || (info["networkPolicy"]["enabled"] == true
                && info["addonsConfig"]["networkPolicyConfig"]["disabled"] != true))
    {
        bail!("cluster requires private nodes and enforced NetworkPolicy");
    }
    if c["system_node_pool"] == "ax-workers" {
        bail!("control plane cannot share worker pool");
    }
    command(
        "gcloud",
        &[
            "container",
            "node-pools",
            "describe",
            text(c, "system_node_pool")?,
            &cluster_arg,
            &zone,
            &project,
            "--format=value(name)",
        ],
        None,
    )?;
    for service in ["releases", "walgit"] {
        let config = if service == "releases" {
            &stack["components"][service]
        } else {
            &stack["dependencies"][service]
        };
        if service == "walgit" && config["mode"] != "bundled" {
            continue;
        }
        let account = text(config, "gcp_service_account")?;
        command(
            "gcloud",
            &[
                "iam",
                "service-accounts",
                "describe",
                account,
                &project,
                "--format=value(email)",
            ],
            None,
        )?;
        let policy = json_command(
            "gcloud",
            &[
                "iam",
                "service-accounts",
                "get-iam-policy",
                account,
                &project,
                "--format=json",
            ],
        )?;
        let member = format!(
            "serviceAccount:{}.svc.id.goog[{ns}/{service}]",
            text(c, "gcp_project")?
        );
        if !binding(&policy, "roles/iam.workloadIdentityUser", &member) {
            bail!("missing Workload Identity binding");
        }
        if service == "walgit" {
            let bucket = format!("gs://{}", text(config, "bucket")?);
            command(
                "gcloud",
                &[
                    "storage",
                    "buckets",
                    "describe",
                    &bucket,
                    &project,
                    "--format=value(name)",
                ],
                None,
            )?;
            let policy = json_command(
                "gcloud",
                &[
                    "storage",
                    "buckets",
                    "get-iam-policy",
                    &bucket,
                    &project,
                    "--format=json",
                ],
            )?;
            for role in ["roles/storage.objectAdmin", "roles/storage.bucketViewer"] {
                if !binding(&policy, role, &format!("serviceAccount:{account}")) {
                    bail!("WALGIT bucket role missing");
                }
            }
        }
    }
    Ok(())
}
pub fn secret_checks(stack: &Value, images: &Value) -> Result<()> {
    let (_, ns) = target(stack)?;
    let pull = stack["cluster"]["image_pull_secret"].as_str().unwrap_or("");
    if !pull.is_empty()
        && get(stack, ns, "secret", pull)?["type"] != "kubernetes.io/dockerconfigjson"
    {
        bail!("invalid image pull Secret type");
    }
    if super::cloud::enabled(stack) {
        let cfg = &stack["applications"]["studio"];
        let env = secrets::environment(&get(stack, ns, "secret", text(cfg, "existing_secret")?)?)?;
        let database =
            secrets::environment(&get(stack, ns, "secret", text(cfg, "database_secret")?)?)?;
        super::cloud::secrets(stack, &env, &database)?;
    }
    if super::cloud_agent::enabled(stack) {
        let cfg = &stack["applications"]["agent"];
        let native =
            secrets::environment(&get(stack, ns, "secret", text(cfg, "existing_secret")?)?)?;
        let owner = secrets::environment(&get(stack, ns, "secret", text(cfg, "owner_secret")?)?)?;
        let studio = secrets::environment(&get(
            stack,
            ns,
            "secret",
            text(&stack["applications"]["studio"], "existing_secret")?,
        )?)?;
        super::cloud_agent::secrets(stack, images, &native, &studio, &owner)?;
    }
    let mut envs = json!({});
    for component in validate::COMPONENTS {
        let cfg = &stack["components"][component];
        let secret = get(stack, ns, "secret", text(cfg, "existing_secret")?)?;
        let env = secrets::environment(&secret)?;
        for key in entries(cfg, "required_secret_keys") {
            if env.get(key.as_str().unwrap_or("")).is_none() {
                bail!("component Secret is missing declared key");
            }
        }
        if component == "signals"
            && [
                "RELEASES_API_TOKEN",
                "ADAM_RUNS_RELEASES_API_TOKEN",
                "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON",
            ]
            .iter()
            .any(|k| env.get(k).is_some())
        {
            bail!("Signals cannot hold Releases or Delivery credentials");
        }
        envs[component] = env;
        let name = cfg["config_secret"].as_str().unwrap_or("");
        if component == "releases" && name.is_empty() {
            bail!("Releases project configuration Secret required");
        }
        if !name.is_empty() {
            let config = get(stack, ns, "secret", name)?;
            if component == "horde" {
                secrets::network(&config["data"], ns)?;
            }
            if component == "releases" {
                let e = secrets::environment(&config)?;
                let value: Value = serde_json::from_str(text(&e, "config.json")?)
                    .map_err(|_| anyhow::anyhow!("invalid Releases config"))?;
                secrets::github_credentials(&value, &envs["releases"])?;
                for (project, account) in secrets::releases(&value)? {
                    command(
                        "gcloud",
                        &[
                            "iam",
                            "service-accounts",
                            "describe",
                            &account,
                            &format!("--project={project}"),
                            "--format=value(email)",
                        ],
                        None,
                    )?;
                }
            }
        }
    }
    let tls = stack["public_adam"]["tls_secret"].as_str().unwrap_or("");
    if !tls.is_empty() {
        get(stack, ns, "secret", tls)?;
    } else {
        kube(
            stack,
            &[
                "get",
                "crd",
                "managedcertificates.networking.gke.io",
                "-o",
                "name",
            ],
            None,
        )?;
    }
    let bridge = get(
        stack,
        ns,
        "secret",
        text(&stack["bridge"], "config_secret")?,
    )?;
    secrets::contract(stack, &envs, &bridge)?;
    let w = &stack["dependencies"]["walgit"];
    if w["mode"] == "bundled" {
        let config = secrets::environment(&get(stack, ns, "secret", text(w, "config_secret")?)?)?;
        secrets::walgit(text(&config, "walgit.toml")?, w)?;
        let env = secrets::environment(&get(stack, ns, "secret", text(w, "env_secret")?)?)?;
        if text(&env, "WALGIT__SERVER__AUTH__SESSION_SECRET")?.len() < 32 {
            bail!("WALGIT session secret too short");
        }
    }
    Ok(())
}
pub fn ax(stack: &Value, images: &Value) -> Result<()> {
    let c = &stack["cluster"];
    let ns = text(c, "ax_namespace")?;
    for (deploy, pin) in [
        ("ax-controller", "controller_image"),
        ("ax-server", "server_image"),
        (text(c, "ax_worker_pool")?, "worker_image"),
    ] {
        let d = get(stack, ns, "deployment", deploy)?;
        if d["status"]["availableReplicas"].as_u64().unwrap_or(0) < 1
            || !entries(&d["spec"]["template"]["spec"], "containers")
                .any(|c| c["image"] == images["ax"][pin])
        {
            bail!("AX unavailable or image differs from lock");
        }
    }
    for (namespace, service, podkey) in [
        (ns, "ax-server", "api_pod"),
        (text(c, "ate_namespace")?, "atenet-router", "router_pod"),
    ] {
        if get(stack, namespace, "service", service)?["spec"]["type"] != "ClusterIP" {
            bail!("AX endpoints must remain private");
        }
        if stack["ax_management_tunnels"]["enabled"] == true {
            let (context, _) = target(stack)?;
            let label = format!("kubernetes.io/service-name={service}");
            let slices = json_command(
                "kubectl",
                &[
                    "--context",
                    context,
                    "-n",
                    namespace,
                    "get",
                    "endpointslices",
                    "-l",
                    &label,
                    "-o",
                    "json",
                ],
            )?;
            if !entries(&slices, "items").any(|i| {
                entries(i, "ports").any(|p| p["port"] == 8080)
                    && entries(i, "endpoints").any(|e| {
                        e["conditions"]["ready"] == true
                            && e["targetRef"]["kind"] == "Pod"
                            && e["targetRef"]["name"] == stack["ax_management_tunnels"][podkey]
                    })
            }) {
                bail!("AX tunnel target is not a ready service endpoint");
            }
        }
    }
    Ok(())
}
pub fn dependencies(stack: &Value, images: &Value, before: bool) -> Result<()> {
    let (context, _) = target(stack)?;
    for name in ["walgit", "clickhouse"] {
        let dep = &stack["dependencies"][name];
        if before && dep["mode"] == "bundled" {
            continue;
        }
        let ns = text(dep, "namespace")?;
        let service = text(dep, "service")?;
        let s = get(stack, ns, "service", service)?;
        if s["spec"]["type"] != "ClusterIP"
            || !entries(&s["spec"], "ports").any(|p| p["port"] == dep["port"])
        {
            bail!("dependency must expose declared private port");
        }
        let slices = json_command(
            "kubectl",
            &[
                "--context",
                context,
                "-n",
                ns,
                "get",
                "endpointslices",
                "-l",
                &format!("kubernetes.io/service-name={service}"),
                "-o",
                "json",
            ],
        )?;
        let pods: BTreeSet<_> = entries(&slices, "items")
            .flat_map(|s| entries(s, "endpoints"))
            .filter(|e| e["conditions"]["ready"] == true && e["targetRef"]["kind"] == "Pod")
            .filter_map(|e| e["targetRef"]["name"].as_str())
            .collect();
        if pods.is_empty() {
            bail!("dependency lacks ready pod endpoints");
        }
        for pod in pods {
            let p = get(stack, ns, "pod", pod)?;
            if !entries(&p["spec"], "containers")
                .any(|c| c["image"] == images["dependencies"][name]["image"])
            {
                bail!("dependency image differs from lock");
            }
        }
    }
    Ok(())
}
pub fn anonymous(stack: &Value, service: &str, port: u16, path: &str) -> Result<()> {
    super::with_forward(stack, service, port, |origin| {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(1))
            .build()?;
        let response = client.get(format!("{origin}{path}")).send()?;
        if response.status().as_u16() != 401 {
            bail!("protected endpoint did not reject anonymous request");
        }
        Ok(())
    })
}
pub fn status(stack: &Value, images: &Value) -> Result<()> {
    let (_, ns) = target(stack)?;
    for name in ["adam", "horde", "releases", "signals"] {
        kube(
            stack,
            &[
                "rollout",
                "status",
                &format!("statefulset/{name}"),
                "--timeout=120s",
            ],
            None,
        )?;
    }
    if super::cloud::enabled(stack) {
        kube(
            stack,
            &["rollout", "status", "deployment/studio", "--timeout=120s"],
            None,
        )?;
        if get(stack, ns, "service", "studio")?["spec"]["type"] != "ClusterIP" {
            bail!("Studio service must stay private");
        }
    }
    if super::cloud_agent::enabled(stack) {
        kube(
            stack,
            &[
                "rollout",
                "status",
                "statefulset/native-agent",
                "--timeout=120s",
            ],
            None,
        )?;
        if get(stack, ns, "service", "native-agent")?["spec"]["type"] != "ClusterIP" {
            bail!("native service must stay private");
        }
    }
    for name in validate::COMPONENTS.into_iter().chain(["horde-bridge"]) {
        if get(stack, ns, "service", name)?["spec"]["type"] != "ClusterIP" {
            bail!("component service must stay private");
        }
    }
    if stack["dependencies"]["walgit"]["mode"] == "bundled" {
        kube(
            stack,
            &["rollout", "status", "statefulset/walgit", "--timeout=120s"],
            None,
        )?;
    }
    anonymous(stack, "adam", 3000, "/eve/v1/info")?;
    anonymous(
        stack,
        "adam-runs",
        8080,
        "/adam/v1/runs/test?tenant_id=test&project_id=test",
    )?;
    for repo in entries(&stack["components"]["horde"], "registered_repositories") {
        if kube(
            stack,
            &[
                "exec",
                "horde-0",
                "-c",
                "horde",
                "--",
                "git",
                "-C",
                text(repo, "path")?,
                "remote",
                "get-url",
                "origin",
            ],
            None,
        )? != text(repo, "remote")?
        {
            bail!("registered repository origin differs");
        }
    }
    ax(stack, images)?;
    dependencies(stack, images, false)
}
pub fn run(action: &str, stack: &Value, images: &Value) -> Result<Value> {
    let values = validate::validate(stack, images)?;
    if action == "render" {
        return Ok(values);
    }
    cluster(stack)?;
    public_address(stack)?;
    if action == "status" {
        status(stack, images)?;
        return Ok(json!({"ready":true,"end_to_end_verified":false}));
    }
    secret_checks(stack, images)?;
    ax(stack, images)?;
    dependencies(stack, images, true)?;
    if action == "preflight" {
        return Ok(json!({"preflight":true,"changes_made":false}));
    }
    if action != "install" {
        bail!("unknown cluster action");
    }
    let (context, ns) = target(stack)?;
    let chart = crate::resources::chart()?;
    command(
        "helm",
        &[
            "upgrade",
            "--install",
            "hamster-system",
            chart
                .path()
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid chart path"))?,
            "--kube-context",
            context,
            "--namespace",
            ns,
            "--values",
            "-",
            "--wait",
            "--timeout",
            "10m",
        ],
        Some(&serde_json::to_string(&values)?),
    )?;
    status(stack, images)?;
    Ok(
        json!({"installed":true,"end_to_end_verified":false,"production_readiness":"requires documented tenant canaries"}),
    )
}
