//! Validate cross-service trust without including credential material in diagnostics.
use super::{
    text,
    validate::{COMPONENTS, required, service_account},
};
use anyhow::{Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
fn decode(value: &str) -> Result<Vec<u8>> {
    STANDARD
        .decode(value)
        .map_err(|_| anyhow::anyhow!("invalid base64 Secret data"))
}
fn equal(a: &str, b: &str) -> bool {
    let aa = Sha256::digest(a.as_bytes());
    let bb = Sha256::digest(b.as_bytes());
    aa.iter().zip(bb).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
}
fn parse(v: &Value, key: &str) -> Result<Value> {
    serde_json::from_str(text(v, key)?).map_err(|_| anyhow::anyhow!("invalid JSON setting: {key}"))
}
fn key(value: &str) -> Result<Vec<u8>> {
    let raw = decode(value)?;
    if raw.len() != 32 {
        bail!("signing key must decode to 32 bytes");
    }
    Ok(raw)
}
pub fn environment(secret: &Value) -> Result<Value> {
    let mut result = serde_json::Map::new();
    for (k, v) in secret["data"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Secret has no data"))?
    {
        result.insert(
            k.clone(),
            Value::String(
                String::from_utf8(decode(
                    v.as_str()
                        .ok_or_else(|| anyhow::anyhow!("invalid Secret data"))?,
                )?)
                .map_err(|_| anyhow::anyhow!("Secret data is not UTF-8"))?,
            ),
        );
    }
    Ok(Value::Object(result))
}
pub fn browser(stack: &Value, envs: &Value) -> Result<()> {
    let public = &stack["public_adam"];
    let enabled = public["browser_login_enabled"] == true;
    for component in COMPONENTS {
        if component != "adam-runs"
            && [
                "ADAM_BROWSER_GOOGLE_CLIENT_ID",
                "ADAM_BROWSER_GOOGLE_CLIENT_SECRET",
            ]
            .iter()
            .any(|k| envs[component].get(k).is_some())
        {
            bail!("OAuth credentials belong only in Adam Runs");
        }
    }
    for component in ["adam", "adam-runs"] {
        let e = &envs[component];
        if !enabled {
            if [
                "ADAM_BROWSER_PUBLIC_ORIGIN",
                "ADAM_BROWSER_GOOGLE_CLIENT_ID",
                "ADAM_BROWSER_GOOGLE_CLIENT_SECRET",
            ]
            .iter()
            .any(|k| e.get(k).is_some())
            {
                bail!("browser keys present while browser login disabled");
            }
            continue;
        }
        if text(e, "ADAM_BROWSER_PUBLIC_ORIGIN")? != format!("https://{}", text(public, "host")?)
            || e["ADAM_RUNS_OIDC_ISSUER"] != "https://accounts.google.com"
            || e["ADAM_RUNS_OIDC_JWKS_URL"] != "https://www.googleapis.com/oauth2/v3/certs"
            || e["ADAM_RUNS_OIDC_AUDIENCE"] != public["oidc_audience"]
            || e["ADAM_RUNS_OIDC_AUDIENCE"] != envs["adam-runs"]["ADAM_BROWSER_GOOGLE_CLIENT_ID"]
        {
            bail!("browser identity differs from public Google login contract");
        }
    }
    if enabled
        && text(&envs["adam-runs"], "ADAM_BROWSER_GOOGLE_CLIENT_SECRET")?
            .trim()
            .is_empty()
    {
        bail!("Google client secret missing");
    }
    Ok(())
}
pub fn contract(stack: &Value, envs: &Value, bridge: &Value) -> Result<()> {
    for component in COMPONENTS {
        for field in required(component) {
            text(&envs[component], field)?;
        }
    }
    browser(stack, envs)?;
    let a = &envs["adam-runs"];
    let c = &envs["adam"];
    let r = &envs["releases"];
    for (left, right) in [
        (
            text(a, "ADAM_RUNS_ACCEPTANCE_HMAC_KEY")?,
            text(r, "RELEASES_ADAM_ACCEPTANCE_KEY")?,
        ),
        (
            text(&envs["horde"], "HORDE_RUN_ATTESTATION_KEY")?,
            text(r, "RELEASES_HORDE_ATTESTATION_KEY")?,
        ),
    ] {
        if key(left)?
            .iter()
            .zip(key(right)?)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b))
            != 0
        {
            bail!("component signing keys disagree");
        }
    }
    if a["ADAM_RUNS_OIDC_ISSUER"] != stack["public_adam"]["oidc_issuer"]
        || a["ADAM_RUNS_OIDC_AUDIENCE"] != stack["public_adam"]["oidc_audience"]
        || !text(a, "ADAM_RUNS_OIDC_JWKS_URL")?.starts_with("https://")
    {
        bail!("Runs OIDC identity differs from public contract");
    }
    for field in [
        "ADAM_RUNS_OIDC_ISSUER",
        "ADAM_RUNS_OIDC_AUDIENCE",
        "ADAM_RUNS_OIDC_JWKS_URL",
        "ADAM_RUNS_GRANTS_JSON",
        "ADAM_RUNS_AGENT_TOKEN",
    ] {
        if !equal(text(c, field)?, text(a, field)?) {
            bail!("conversation and Runs identity settings disagree");
        }
    }
    let grants = parse(a, "ADAM_RUNS_GRANTS_JSON")?;
    let grants = grants
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("grants require array"))?;
    if grants.is_empty() {
        bail!("explicit grants required");
    }
    let mut subjects = BTreeSet::new();
    for grant in grants {
        for f in ["subject", "tenant_id", "project_id"] {
            let s = text(grant, f)?;
            if s.is_empty() || s == "*" {
                bail!("grant identity must be explicit");
            }
        }
        subjects.insert(text(grant, "subject")?);
        let roles = grant["roles"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("grant roles required"))?;
        if roles.is_empty()
            || roles.iter().any(|r| {
                !r.as_str().is_some_and(|s| {
                    [
                        "reader",
                        "contributor",
                        "operator",
                        "release",
                        "approver",
                        "routine-policy",
                    ]
                    .contains(&s)
                })
            })
        {
            bail!("invalid grant roles");
        }
    }
    let invited: BTreeSet<_> = stack["public_adam"]["invited_subjects"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invitations required"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if subjects != invited {
        bail!("grant subjects differ from invitations");
    }
    if c["ADAM_APP_ROOT"] != "/app"
        || c["ADAM_DB"] != "/data/adam.db"
        || text(c, "ANTHROPIC_API_KEY")?.is_empty()
        || c["ADAM_RUNS_API_URL"] != "http://127.0.0.1:8080"
        || text(c, "ADAM_RUNS_AGENT_TOKEN")?.len() < 32
    {
        bail!("conversation app, storage or sidecar contract invalid");
    }
    if a["ADAM_RUNS_DATABASE"] != "/runs/runs.db"
        || !text(&envs["signals"], "DATABASE_PATH")?.starts_with("/data/")
        || !text(r, "RELEASES_DB")?.starts_with("/var/lib/releases/")
        || r["RELEASES_CONFIG"] != "/etc/releases/config.json"
        || r["RELEASES_BIND"] != "0.0.0.0:8082"
    {
        bail!("component paths or listener differ from retained storage contract");
    }
    if text(r, "RELEASES_API_TOKEN")?.len() < 32
        || !equal(
            text(a, "ADAM_RUNS_RELEASES_API_TOKEN")?,
            text(r, "RELEASES_API_TOKEN")?,
        )
    {
        bail!("Releases API token differs or too short");
    }
    let ns = text(&stack["cluster"], "namespace")?;
    if text(a, "ADAM_RUNS_RELEASES_API_URL")?
        != format!("http://releases.{ns}.svc.cluster.local:8082")
    {
        bail!("Runs must use private Releases endpoint");
    }
    let config: Value = serde_json::from_slice(&decode(text(&bridge["data"], "config.json")?)?)
        .map_err(|_| anyhow::anyhow!("invalid bridge config"))?;
    let projects = config["projects"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("bridge projects missing"))?;
    let mut expected = BTreeMap::new();
    for p in projects {
        let hash = text(p, "token_sha256")?;
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || expected.insert(text(p, "project_id")?, hash).is_some()
        {
            bail!("invalid bridge project hash or duplicate");
        }
    }
    if expected.is_empty() {
        bail!("bridge projects missing");
    }
    let tokens = parse(a, "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON")?;
    let tokens = tokens
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid bridge token map"))?;
    if tokens.is_empty() {
        bail!("bridge tokens missing");
    }
    for (project, token) in tokens {
        let token = token
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("invalid bridge token"))?;
        let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
        if token.len() < 32
            || expected
                .get(project.as_str())
                .is_none_or(|v| !equal(v, &hash))
        {
            bail!("bridge token does not match configured project");
        }
    }
    if text(a, "ADAM_RUNS_HORDE_BRIDGE_URL")?
        != format!(
            "http://horde-bridge.{ns}.svc.cluster.local:{}",
            stack["bridge"]["port"]
        )
    {
        bail!("Runs must use private bridge endpoint");
    }
    signals(stack, envs)
}
fn token_index(value: Value) -> Result<BTreeMap<(String, String), String>> {
    let entries = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("project tokens require array"))?;
    let mut map = BTreeMap::new();
    if entries.is_empty() {
        bail!("project tokens empty");
    }
    for e in entries {
        let tenant = text(e, "tenant_id")?;
        let project = text(e, "project_id")?;
        let token = text(e, "token")?;
        if tenant.is_empty()
            || project.is_empty()
            || token.len() < 32
            || map
                .insert((tenant.into(), project.into()), token.into())
                .is_some()
        {
            bail!("invalid or duplicate project token");
        }
    }
    Ok(map)
}
fn signals(stack: &Value, envs: &Value) -> Result<()> {
    let s = &envs["signals"];
    let a = &envs["adam-runs"];
    let sk = [
        "ADAM_INTENTS_BASE_URL",
        "ADAM_PROJECT_TOKENS_JSON",
        "POLICY_JSON",
    ];
    let ak = [
        "ADAM_RUNS_SIGNALS_PROJECT_TOKENS_JSON",
        "ADAM_RUNS_ACTION_POLICIES_JSON",
    ];
    if sk[..2].iter().all(|k| s.get(k).is_none()) && ak.iter().all(|k| a.get(k).is_none()) {
        return Ok(());
    }
    for k in sk {
        text(s, k)?;
    }
    for k in ak {
        text(a, k)?;
    }
    if text(s, sk[0])?
        != format!(
            "http://adam-runs.{}.svc.cluster.local:8080",
            text(&stack["cluster"], "namespace")?
        )
    {
        bail!("Signals must use private Runs endpoint");
    }
    if token_index(parse(s, sk[1])?)? != token_index(parse(a, ak[0])?)? {
        bail!("Signals and Runs token maps differ");
    }
    let dispatched = parse(s, sk[2])?;
    let policies = parse(a, ak[1])?;
    let d = dispatched["dispatch_rules"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("dispatch rules required"))?;
    let p = policies
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("action policies required"))?;
    if d.is_empty() || p.is_empty() {
        bail!("explicit policies required");
    }
    let fields = ["tenant_id", "project_id", "policy_id", "kind", "repo"];
    let mut allowed = BTreeSet::new();
    let repos: BTreeSet<_> = stack["components"]["horde"]["registered_repositories"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("repositories required"))?
        .iter()
        .filter_map(|r| r["path"].as_str())
        .collect();
    for policy in p {
        let vals = fields
            .iter()
            .map(|f| text(policy, f))
            .collect::<Result<Vec<_>>>()?;
        if !repos.contains(vals[4]) {
            bail!("policy repository not registered");
        }
        allowed.insert(vals);
    }
    for policy in d {
        let vals = fields
            .iter()
            .map(|f| text(policy, f))
            .collect::<Result<Vec<_>>>()?;
        if !allowed.contains(&vals) {
            bail!("dispatch policy not authorized by Runs");
        }
    }
    Ok(())
}
fn github_connection(value: &Value) -> Result<()> {
    let Some(github) = value.get("github") else {
        return Ok(());
    };
    let object = github
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("GitHub connection must be an object"))?;
    if object.keys().any(|key| {
        !["repository", "base_branch", "credential_env", "enabled"].contains(&key.as_str())
    }) {
        bail!("GitHub connection contains unsupported fields");
    }
    let repository = text(github, "repository")?;
    let parts: Vec<_> = repository.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|part| {
            part.is_empty()
                || *part == "."
                || *part == ".."
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        bail!("GitHub repository must be owner/name");
    }
    let branch = text(github, "base_branch")?;
    if branch.is_empty()
        || branch.starts_with("refs/")
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains("@{")
        || branch.ends_with('.')
        || branch
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock"))
        || branch
            .bytes()
            .any(|b| b <= 32 || b == 127 || b"~^:?*[\\".contains(&b))
    {
        bail!("GitHub base branch must be a valid short branch name");
    }
    let credential = text(github, "credential_env")?;
    if credential.is_empty()
        || credential.as_bytes()[0].is_ascii_digit()
        || !credential
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        bail!("GitHub credentials require an environment variable name");
    }
    if github
        .get("enabled")
        .is_some_and(|enabled| !enabled.is_boolean())
    {
        bail!("GitHub synchronization enabled must be boolean");
    }
    Ok(())
}
pub fn github_credentials(config: &Value, environment: &Value) -> Result<()> {
    for project in config["projects"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Releases projects required"))?
    {
        github_connection(project)?;
        if project["github"]["enabled"] == true {
            let key = text(&project["github"], "credential_env")?;
            if environment
                .get(key)
                .and_then(Value::as_str)
                .is_none_or(|token| token.is_empty() || token.contains(['\n', '\r']))
            {
                bail!("enabled GitHub synchronization credential is missing");
            }
        }
    }
    Ok(())
}
pub fn releases(config: &Value) -> Result<BTreeSet<(String, String)>> {
    let entries = config["projects"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Releases projects required"))?;
    let mut seen = BTreeSet::new();
    let mut ids = BTreeSet::new();
    if entries.is_empty() {
        bail!("Releases projects empty");
    }
    for p in entries {
        let t = text(p, "tenant_id")?;
        let id = text(p, "project_id")?;
        if t.is_empty() || id.is_empty() || !seen.insert((t, id)) {
            bail!("duplicate or empty Releases identity");
        }
        for k in ["git_remote", "allowed_image_prefix"] {
            if text(p, k)?.is_empty() {
                bail!("Releases source policy missing");
            }
        }
        github_connection(p)?;
        let checks = p["required_checks"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Releases checks required"))?;
        if checks.is_empty()
            || checks
                .iter()
                .any(|c| c.as_array().is_none_or(Vec::is_empty))
        {
            bail!("Releases checks empty");
        }
        let c = &p["cloud_run"];
        let project = text(c, "project")?;
        if !super::name(project) || !text(c, "health_url")?.starts_with("https://") {
            bail!("invalid Cloud Run target");
        }
        for k in ["region", "service", "preview_service_prefix"] {
            if text(c, k)?.is_empty() {
                bail!("Cloud Run target incomplete");
            }
        }
        for k in [
            "builder_service_account",
            "deployer_service_account",
            "runtime_service_account",
            "preview_runtime_service_account",
        ] {
            let account = text(c, k)?;
            if !service_account(account) {
                bail!("invalid Cloud Run service account");
            }
            ids.insert((project.into(), account.into()));
        }
    }
    Ok(ids)
}
pub fn network(data: &Value, namespace: &str) -> Result<()> {
    let e = environment(&serde_json::json!({"data":data}))?;
    for k in [
        "network.toml",
        "runtimes.toml",
        "ca.pem",
        "runtime.pem",
        "runtime.key",
        "issuer.key",
    ] {
        if text(&e, k)?.is_empty() {
            bail!("empty Horde network Secret");
        }
    }
    let n: toml::Value = toml::from_str(text(&e, "network.toml")?)
        .map_err(|_| anyhow::anyhow!("invalid network TOML"))?;
    let r: toml::Value = toml::from_str(text(&e, "runtimes.toml")?)
        .map_err(|_| anyhow::anyhow!("invalid runtime TOML"))?;
    for (k, v) in [
        ("provider", "direct"),
        ("bind", "@POD_IP@"),
        ("ca_cert", "/run/horde-network/tls/ca.pem"),
        ("identity_cert", "/run/horde-network/tls/runtime.pem"),
        ("identity_key", "/run/horde-network/tls/runtime.key"),
    ] {
        if n.get(k).and_then(toml::Value::as_str) != Some(v) {
            bail!("Horde network differs from private TLS contract");
        }
    }
    if n.get("port").and_then(toml::Value::as_integer) != Some(7443)
        || r.get("controller_address").and_then(toml::Value::as_str) != Some("@SERVICE_IP@:7443")
        || r.get("controller_tls_name").and_then(toml::Value::as_str)
            != Some(&format!("horde.{namespace}.svc.cluster.local"))
        || r.get("issuer_key").and_then(toml::Value::as_str)
            != Some("/run/horde-network/tls/issuer.key")
        || r.get("profiles")
            .and_then(toml::Value::as_table)
            .is_none_or(|p| p.is_empty())
    {
        bail!("Horde runtime differs from private TLS contract");
    }
    Ok(())
}
pub fn walgit(raw: &str, dependency: &Value) -> Result<()> {
    let t: toml::Value = toml::from_str(raw).map_err(|_| anyhow::anyhow!("invalid WALGIT TOML"))?;
    let v = serde_json::to_value(t)?;
    let a = &v["server"]["auth"];
    if v["server"]["listen"] != "0.0.0.0:8080"
        || a["mode"] != "oidc"
        || a["anonymous_read"] != false
        || !text(a, "issuer")?.starts_with("https://")
        || ["allowed_emails", "allowed_domains"]
            .iter()
            .all(|k| a[k].as_array().is_none_or(Vec::is_empty))
        || !matches!(v["store"]["backend"].as_str(), Some("gcs" | "s3"))
        || v["store"]["bucket"] != dependency["bucket"]
        || v["cache"]["dir"] != "/var/lib/walgit"
        || v["cache"]["mode"] != "budget"
    {
        bail!("WALGIT private storage/auth contract differs");
    }
    let budget = text(&v["cache"], "max_bytes")?
        .strip_suffix("GiB")
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| anyhow::anyhow!("invalid WALGIT cache budget"))?;
    if budget == 0
        || budget.saturating_mul(5)
            > dependency["cache_gib"]
                .as_u64()
                .unwrap_or(0)
                .saturating_mul(4)
    {
        bail!("WALGIT cache budget exceeds 80% of PVC");
    }
    Ok(())
}

#[cfg(test)]
mod aws_tests {
    use super::*;

    #[test]
    fn s3_git_storage_retains_bucket_and_identity_validation() {
        let configuration = "[server]\nlisten='0.0.0.0:8080'\n[server.auth]\nmode='oidc'\nanonymous_read=false\nissuer='https://identity.example.test'\nallowed_emails=['owner@example.test']\n[store]\nbackend='s3'\nbucket='tenant-git'\n[cache]\ndir='/var/lib/walgit'\nmode='budget'\nmax_bytes='8GiB'\n";
        let dependency = serde_json::json!({"bucket": "tenant-git", "cache_gib": 10});
        assert!(walgit(configuration, &dependency).is_ok());
        assert!(
            walgit(
                &configuration.replace("tenant-git", "another-tenant"),
                &dependency
            )
            .is_err()
        );
        assert!(
            walgit(
                &configuration.replace("backend='s3'", "backend='file'"),
                &dependency
            )
            .is_err()
        );
    }
}
