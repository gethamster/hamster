use super::{name, target, text};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeSet;
fn optional_text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    match value.get(key) {
        None => Ok(""),
        Some(Value::String(s)) => Ok(s),
        _ => bail!("setting must be a string: {key}"),
    }
}
pub const COMPONENTS: [&str; 5] = ["adam", "adam-runs", "horde", "releases", "signals"];
pub fn required(name: &str) -> &'static [&'static str] {
    match name {
        "adam" => &[
            "ADAM_APP_ROOT",
            "ADAM_DB",
            "ADAM_RUNS_API_URL",
            "ADAM_RUNS_AGENT_TOKEN",
            "ADAM_RUNS_OIDC_ISSUER",
            "ADAM_RUNS_OIDC_AUDIENCE",
            "ADAM_RUNS_OIDC_JWKS_URL",
            "ADAM_RUNS_GRANTS_JSON",
            "ANTHROPIC_API_KEY",
        ],
        "adam-runs" => &[
            "ADAM_RUNS_DATABASE",
            "ADAM_RUNS_OIDC_ISSUER",
            "ADAM_RUNS_OIDC_AUDIENCE",
            "ADAM_RUNS_OIDC_JWKS_URL",
            "ADAM_RUNS_GRANTS_JSON",
            "ADAM_RUNS_HORDE_BRIDGE_URL",
            "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON",
            "ADAM_RUNS_ACCEPTANCE_HMAC_KEY",
            "ADAM_RUNS_RELEASES_API_URL",
            "ADAM_RUNS_RELEASES_API_TOKEN",
            "ADAM_RUNS_AGENT_TOKEN",
        ],
        "horde" => &["HORDE_RUN_ATTESTATION_KEY"],
        "releases" => &[
            "RELEASES_API_TOKEN",
            "RELEASES_HORDE_ATTESTATION_KEY",
            "RELEASES_ADAM_ACCEPTANCE_KEY",
            "RELEASES_CONFIG",
            "RELEASES_DB",
            "RELEASES_BIND",
        ],
        "signals" => &["TENANT_TOKENS_JSON", "DATABASE_PATH"],
        _ => &[],
    }
}
pub fn mount(name: &str) -> &'static str {
    match name {
        "adam-runs" => "/runs",
        "releases" => "/var/lib/releases",
        _ => "/data",
    }
}
pub fn image(value: &str) -> bool {
    let Some((base, digest)) = value.split_once("@sha256:") else {
        return false;
    };
    !base.is_empty()
        && base.as_bytes()[0].is_ascii_alphanumeric()
        && base
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"./_:-".contains(&b))
        && hex(digest, 64)
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn service_account(s: &str) -> bool {
    s.split_once('@').is_some_and(|(user, host)| {
        name(user)
            && host
                .strip_suffix(".iam.gserviceaccount.com")
                .is_some_and(name)
    })
}
fn pin(value: &Value) -> Result<()> {
    if !image(text(value, "image")?) || !hex(text(value, "source_revision")?, 40) {
        bail!("images require immutable OCI digest and full source revision");
    }
    Ok(())
}
fn port(v: &Value) -> bool {
    v.as_u64().is_some_and(|n| (1..=65535).contains(&n))
}
fn keys(v: &Value) -> BTreeSet<&str> {
    v.as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default()
}
pub fn validate(stack: &Value, images: &Value) -> Result<Value> {
    if stack["schema_version"] != 1 || images["schema_version"] != 1 {
        bail!("unsupported schema version");
    }
    let (_, namespace) = target(stack)?;
    let c = &stack["cluster"];
    let p = &stack["public_adam"];
    for field in [
        "system_node_pool",
        "ax_namespace",
        "ate_namespace",
        "ax_worker_pool",
    ] {
        if !name(text(c, field)?) {
            bail!("invalid cluster resource name");
        }
    }
    let pull = optional_text(c, "image_pull_secret")?;
    if !pull.is_empty() && !name(pull) {
        bail!("invalid image pull Secret");
    }
    if p["enabled"] != true || p["full_conversation_host_ready"] != true {
        bail!("full conversational Adam must be explicitly ready and enabled");
    }
    let host = text(p, "host")?;
    if !host.contains('.')
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
    {
        bail!("invalid public Adam hostname");
    }
    let tls = optional_text(p, "tls_secret")?;
    let cert = optional_text(p, "managed_certificate_name")?;
    let ip = optional_text(p, "static_ip_name")?;
    if tls.is_empty() == cert.is_empty()
        || [tls, cert, ip].iter().any(|v| !v.is_empty() && !name(v))
    {
        bail!("exactly one valid TLS Secret or managed certificate required");
    }
    if !text(p, "oidc_issuer")?.starts_with("https://") || text(p, "oidc_audience")?.is_empty() {
        bail!("secure OIDC issuer and audience required");
    }
    let browser = p
        .get("browser_login_enabled")
        .map(Value::as_bool)
        .unwrap_or(Some(false))
        .ok_or_else(|| anyhow::anyhow!("browser login must be boolean"))?;
    if browser && p["oidc_issuer"] != "https://accounts.google.com" {
        bail!("browser login requires Google OIDC");
    }
    let invites = p["invited_subjects"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("explicit invitations required"))?;
    let subjects: BTreeSet<_> = invites.iter().filter_map(Value::as_str).collect();
    if subjects.is_empty()
        || subjects.len() != invites.len()
        || subjects.contains("")
        || subjects.contains("*")
    {
        bail!("invitations must be nonempty unique explicit subjects");
    }
    let image_dependencies = if super::cloud_agent::enabled(stack) {
        BTreeSet::from(["walgit", "clickhouse", "native_actor"])
    } else {
        BTreeSet::from(["walgit", "clickhouse"])
    };
    if keys(&stack["dependencies"]) != BTreeSet::from(["walgit", "clickhouse"])
        || keys(&images["dependencies"]) != image_dependencies
    {
        bail!("private WALGIT and ClickHouse dependencies require pins");
    }
    for dep in ["walgit", "clickhouse"] {
        let d = &stack["dependencies"][dep];
        if d["mode"] != "external" && !(dep == "walgit" && d["mode"] == "bundled") {
            bail!("unsupported dependency mode");
        }
        if !name(text(d, "namespace")?) || !name(text(d, "service")?) || !port(&d["port"]) {
            bail!("invalid private dependency endpoint");
        }
        pin(&images["dependencies"][dep])?;
    }
    let w = &stack["dependencies"]["walgit"];
    let mut wvalues = json!({"mode":w["mode"]});
    if w["mode"] == "bundled" {
        if w["namespace"] != namespace
            || w["service"] != "walgit"
            || w["port"] != 8080
            || !name(text(w, "bucket")?)
            || !service_account(text(w, "gcp_service_account")?)
            || !name(text(w, "config_secret")?)
            || !name(text(w, "env_secret")?)
            || w["cache_gib"].as_u64().unwrap_or(0) < 20
        {
            bail!("invalid bundled WALGIT configuration");
        }
        wvalues = json!({"mode":"bundled","image":images["dependencies"]["walgit"]["image"],"port":w["port"],"configSecret":w["config_secret"],"envSecret":w["env_secret"],"cacheGi":w["cache_gib"],"gcpServiceAccount":w["gcp_service_account"]});
    }
    if keys(&stack["components"]) != BTreeSet::from(COMPONENTS)
        || keys(&images["components"]) != BTreeSet::from(COMPONENTS)
    {
        bail!("all five runtime components must be configured and pinned");
    }
    let mut values = json!({"global":{"namespace":namespace,"imagePullSecret":pull,"systemNodePool":c["system_node_pool"],"axNamespace":c["ax_namespace"],"ateNamespace":c["ate_namespace"],"axWorkerPool":c["ax_worker_pool"],"publicAdam":{"enabled":true,"host":host,"tlsSecret":tls,"staticIpName":ip,"managedCertificateName":cert,"oidcIssuer":p["oidc_issuer"],"oidcAudience":p["oidc_audience"],"invitedSubjects":invites}},"components":{},"dependencies":{"walgit":wvalues},"axManagementTunnels":{"enabled":false}});
    if let Some(t) = stack.get("ax_management_tunnels") {
        let enabled = t["enabled"]
            .as_bool()
            .ok_or_else(|| anyhow::anyhow!("tunnels require explicit enabled flag"))?;
        values["axManagementTunnels"]["enabled"] = json!(enabled);
        if enabled {
            for field in ["api_pod", "router_pod"] {
                if !name(text(t, field)?) {
                    bail!("tunnels require exact pod names");
                }
            }
            values["axManagementTunnels"] =
                json!({"enabled":true,"apiPod":t["api_pod"],"routerPod":t["router_pod"]});
        }
    }
    for component in COMPONENTS {
        let cfg = &stack["components"][component];
        let locked = &images["components"][component];
        pin(locked)?;
        let health = optional_text(cfg, "health_path")?;
        if !port(&cfg["port"])
            || (!health.is_empty() && !health.starts_with('/'))
            || cfg["storage_gib"].as_u64().unwrap_or(0) < 1
            || !name(text(cfg, "existing_secret")?)
        {
            bail!("invalid component port, health, storage or Secret");
        }
        let keylist = cfg["required_secret_keys"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("required Secret keys must be array"))?;
        let secretkeys: BTreeSet<_> = keylist.iter().filter_map(Value::as_str).collect();
        if secretkeys.len() != keylist.len()
            || secretkeys.iter().any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    || s.as_bytes()[0].is_ascii_digit()
            })
            || required(component).iter().any(|k| !secretkeys.contains(k))
        {
            bail!("component Secret contract keys missing or invalid");
        }
        let oauth = [
            "ADAM_BROWSER_GOOGLE_CLIENT_ID",
            "ADAM_BROWSER_GOOGLE_CLIENT_SECRET",
        ];
        if component != "adam-runs" && oauth.iter().any(|k| secretkeys.contains(k)) {
            bail!("OAuth credentials belong only in Adam Runs");
        }
        if !browser
            && ["ADAM_BROWSER_PUBLIC_ORIGIN", oauth[0], oauth[1]]
                .iter()
                .any(|k| secretkeys.contains(k))
        {
            bail!("browser keys configured while browser login disabled");
        }
        if browser
            && ["adam", "adam-runs"].contains(&component)
            && (!secretkeys.contains("ADAM_BROWSER_PUBLIC_ORIGIN")
                || (component == "adam-runs" && oauth.iter().any(|k| !secretkeys.contains(k))))
        {
            bail!("browser Secret contract keys missing");
        }
        let cs = optional_text(cfg, "config_secret")?;
        let cm = optional_text(cfg, "config_mount")?;
        if !(cs.is_empty() && cm.is_empty()
            || name(cs) && cm.starts_with('/') && cm != mount(component))
        {
            bail!("config Secret requires distinct absolute mount");
        }
        if component == "horde" && (cfg["port"] != 7443 || !name(cs) || cm != "/etc/horde-network")
        {
            bail!("Horde requires private mTLS network configuration");
        }
        values["components"][component] = json!({"image":locked["image"],"port":cfg["port"],"healthPath":health,"storageGi":cfg["storage_gib"],"existingSecret":cfg["existing_secret"],"configSecret":cs,"configMount":cm,"dataMount":mount(component)});
        if component == "releases" {
            if !service_account(text(cfg, "gcp_service_account")?) {
                bail!("Releases requires Workload Identity account");
            }
            values["components"][component]["gcpServiceAccount"] =
                cfg["gcp_service_account"].clone();
        }
    }
    let all = &stack["components"];
    if all["adam"]["port"] != 3000
        || all["adam"]["health_path"] != "/eve/v1/health"
        || all["adam-runs"]["port"] != 8080
        || all["adam-runs"]["health_path"] != "/healthz"
    {
        bail!("Adam must use verified ports and health paths");
    }
    if all["horde"]["repositories_storage_gib"]
        .as_u64()
        .unwrap_or(0)
        < 100
    {
        bail!("Horde repository PVC must be at least 100GiB");
    }
    let repos = all["horde"]["registered_repositories"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("registered repositories required"))?;
    let mut paths = BTreeSet::new();
    if repos.is_empty() {
        bail!("registered repositories required");
    }
    for r in repos {
        let path = text(r, "path")?;
        let remote = text(r, "remote")?;
        if !path.starts_with("/repos/")
            || path.split('/').any(|p| p == "..")
            || !paths.insert(path)
            || !["https://", "ssh://", "git@"]
                .iter()
                .any(|s| remote.starts_with(s))
            || remote.chars().any(char::is_whitespace)
        {
            bail!("invalid or duplicate registered repository");
        }
    }
    values["components"]["horde"]["repositoriesStorageGi"] =
        all["horde"]["repositories_storage_gib"].clone();
    let ax = &images["ax"];
    for (k, want) in [
        ("revision", "d8ed0fe38bceb7842d3c47817d53d16ccdfcb601"),
        (
            "substrate_revision",
            "672533541dbfcd29084e4de2475267088bda3651",
        ),
        (
            "controller_patch_sha256",
            "e4a120d80c9a9927e37d147528ec4cf95bbc9ae2c34cf1a3b0eda88903aad844",
        ),
    ] {
        if ax[k] != want {
            bail!("unsupported AX revision or patch");
        }
    }
    for k in [
        "runner_image",
        "controller_image",
        "server_image",
        "worker_image",
    ] {
        if !image(text(ax, k)?) {
            bail!("AX images must be digest pinned");
        }
    }
    pin(&images["bridge"])?;
    if images["bridge"]["horde_image"] != images["components"]["horde"]["image"]
        || !port(&stack["bridge"]["port"])
        || !name(text(&stack["bridge"], "config_secret")?)
    {
        bail!("bridge requires matching Horde image, valid port and Secret");
    }
    values["bridge"] = json!({"image":images["bridge"]["image"],"port":stack["bridge"]["port"],"configSecret":stack["bridge"]["config_secret"]});
    values["applications"] = super::cloud::values(stack, images)?;
    Ok(values)
}
