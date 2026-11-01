use super::{PreparedInstall, archive, release};
use crate::bootstrap::{render, runtime};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
pub(super) fn compose(p: &PreparedInstall, action: &[&str]) -> Result<String> {
    compose_stdin(p, action, Stdio::null())
}
pub(super) fn compose_stdin(p: &PreparedInstall, action: &[&str], stdin: Stdio) -> Result<String> {
    let mut args = vec![
        "compose".into(),
        "--file".into(),
        p.options
            .state
            .join("compose.install.json")
            .to_string_lossy()
            .into(),
    ];
    if super::container::enabled(p) && action.starts_with(&["exec", "-T", "deliver"]) {
        // The aggregate entrypoint is root, but Delivery owns its private files
        // and workspaces as the daemon user.
        args.extend(["exec", "-T", "--user", "10001:10001", "deliver"].map(String::from));
        args.extend(action[3..].iter().map(|item| (*item).into()));
    } else {
        args.extend(action.iter().map(|item| (*item).into()));
    }
    runtime::process_stdin(
        "docker",
        &super::container::docker_arguments(p, args)?,
        Duration::from_secs(600),
        stdin,
        1024 * 1024,
    )
}
pub fn start(p: &PreparedInstall) -> Result<()> {
    super::container::configure_release(p)?;
    let platform = runtime::process(
        "docker",
        &super::container::docker_arguments(
            p,
            vec![
                "info".into(),
                "--format".into(),
                "{{.OSType}}/{{.Architecture}}".into(),
            ],
        )?,
        Duration::from_secs(30),
    )?;
    ensure!(
        ["linux/aarch64", "linux/arm64"].contains(&platform.as_str()),
        "System requires a native Linux ARM64 Docker engine"
    );
    let lock = release::ensure_images(p)?;
    archive::private_write(
        &p.options.state.join("images.json"),
        &serde_json::to_vec_pretty(&lock)?,
    )?;
    let mut template = render::render_for_install(
        &p.options.scope,
        &p.options.state,
        &lock,
        p.options.port_offset,
    )?;
    super::apps::retained_composition(p, &mut template)?;
    if super::tracks::prepared_snapshot(p).is_some() {
        super::tracks::prepare_snapshot_directory(&p.options.state)?;
        super::tracks::prepare_control(&p.options.state)?;
        let studio = template["services"]["studio"]
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("tracked Docker installation has no Studio service"))?;
        studio.entry("volumes").or_insert_with(||json!([])).as_array_mut()
            .ok_or_else(||anyhow::anyhow!("Studio volumes must be an array"))?
            .push(json!({"type":"bind","source":p.options.state.join("release-track"),"target":"/run/system-release","read_only":true}));
        studio.entry("environment").or_insert_with(|| json!({}))["SYSTEM_RELEASE_SNAPSHOT_FILE"] =
            json!("/run/system-release/snapshot.json");
        studio.get_mut("volumes").and_then(Value::as_array_mut).expect("validated volumes")
            .push(json!({"type":"bind","source":p.options.state.join("data/system-update"),"target":"/run/system-update/data/system-update"}));
        studio.get_mut("environment").expect("environment set")["STUDIO_SYSTEM_UPDATE_STATE"] =
            json!("/run/system-update");
    }
    archive::private_write(
        &p.options.state.join("compose.install.json"),
        &serde_json::to_vec_pretty(&template)?,
    )?;
    compose(p, &["up", "--detach", "--no-build", "--pull", "never"])?;
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let health = endpoints(p)?;
        if health.values().all(|value| value["healthy"] == true) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "System services did not become healthy; inspect system status and container logs"
            );
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
pub fn stop(p: &PreparedInstall) -> Result<()> {
    if p.options.state.join("compose.install.json").is_file() {
        super::apps::validate_retained_stop(p)?;
        compose(p, &["stop"])?;
    }
    Ok(())
}
pub fn status(p: &PreparedInstall) -> Result<Value> {
    if !p.options.state.join("compose.install.json").is_file() {
        return Ok(json!({"configured":false,"healthy":false}));
    }
    let containers = compose(p, &["ps", "--all", "--format", "json"])?;
    let endpoints = endpoints(p)?;
    let healthy = endpoints.values().all(|value| value["healthy"] == true);
    Ok(json!({"healthy":healthy,"endpoints":endpoints,"containers":containers}))
}
fn endpoints(p: &PreparedInstall) -> Result<serde_json::Map<String, Value>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let base = if p.options.scope == "local" {
        17400
    } else {
        17300
    };
    let base = base + u32::from(p.options.port_offset);
    let mut result = serde_json::Map::new();
    for (name, offset, path) in [
        ("discover", 0, "/"),
        ("discover-runs", 1, "/healthz"),
        ("deliver-bridge", 2, "/healthz"),
        ("release", 3, "/healthz"),
        ("signals", 4, "/healthz"),
        ("walgit", 5, "/readyz"),
        ("clickhouse", 6, "/ping"),
        ("registry", 50, "/v2/"),
    ] {
        let code = client
            .get(format!("http://127.0.0.1:{}{path}", base + offset))
            .send()
            .ok()
            .map(|response| response.status().as_u16());
        result.insert(
            name.into(),
            json!({"status":code,"healthy":code.is_some_and(|code|(200..300).contains(&code))}),
        );
    }
    Ok(result)
}
