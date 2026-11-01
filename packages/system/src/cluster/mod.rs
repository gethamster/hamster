//! Explicit-target Kubernetes bootstrap and inspection. Never uses default GCP targets.
pub mod cloud;
pub mod cloud_agent;
pub mod runtime;
pub mod secrets;
pub mod validate;

pub mod edge;
pub mod pair;
pub mod snapshot;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    io::Write,
    io::{Seek, SeekFrom},
    net::{IpAddr, ToSocketAddrs},
    process::Stdio,
    time::Duration,
};

pub fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("missing string setting: {key}"))
}
pub fn name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
pub fn target(stack: &Value) -> Result<(&str, &str)> {
    let c = &stack["cluster"];
    for key in ["gcp_project", "zone", "name", "namespace"] {
        if !name(text(c, key)?) {
            bail!("invalid explicit cluster target: {key}");
        }
    }
    let expected = format!(
        "gke_{}_{}_{}",
        text(c, "gcp_project")?,
        text(c, "zone")?,
        text(c, "name")?
    );
    if text(c, "kube_context")? != expected {
        bail!("stack context does not match its explicit GCP target");
    }
    Ok((text(c, "kube_context")?, text(c, "namespace")?))
}
pub fn command(program: &str, args: &[&str], input: Option<&str>) -> Result<String> {
    #[cfg(test)]
    if let Some(result) =
        COMMAND_HOOK.with(|hook| hook.borrow().as_ref().map(|run| run(program, args, input)))
    {
        return result;
    }

    let stdin = if let Some(input) = input {
        let mut file = tempfile::tempfile()?;
        file.write_all(input.as_bytes())?;
        file.seek(SeekFrom::Start(0))?;
        Stdio::from(file)
    } else {
        Stdio::null()
    };
    crate::bootstrap::runtime::process_stdin(
        program,
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        Duration::from_secs(660),
        stdin,
        16 * 1024 * 1024,
    )
}

pub fn kube(stack: &Value, args: &[&str], input: Option<&str>) -> Result<String> {
    let (context, namespace) = target(stack)?;
    let mut full = vec!["--context", context, "-n", namespace];
    full.extend_from_slice(args);
    command("kubectl", &full, input)
}
pub fn public_address(stack: &Value) -> Result<()> {
    target(stack)?;
    let public = &stack["public_adam"];
    let address_name = public["static_ip_name"].as_str().unwrap_or("");
    if address_name.is_empty() {
        return Ok(());
    }
    if !name(address_name) {
        bail!("invalid public address name");
    }
    let project = format!("--project={}", text(&stack["cluster"], "gcp_project")?);
    let address: Value = serde_json::from_str(&command(
        "gcloud",
        &[
            "compute",
            "addresses",
            "describe",
            address_name,
            "--global",
            &project,
            "--format=json",
        ],
        None,
    )?)?;
    if address["name"] != address_name
        || !address["region"].is_null()
        || address["addressType"] != "EXTERNAL"
        || address["ipVersion"] != "IPV4"
        || address["networkTier"] != "PREMIUM"
        || !["RESERVED", "IN_USE"].contains(&address["status"].as_str().unwrap_or(""))
    {
        bail!("public Adam requires its named global Premium external IPv4 address");
    }
    let expected: IpAddr = text(&address, "address")?.parse()?;
    if !expected.is_ipv4() {
        bail!("public address must be IPv4");
    }
    let actual = resolve_addresses(text(public, "host")?)?;
    if actual != BTreeSet::from([expected]) {
        bail!("public DNS must resolve only to its reserved address");
    }
    Ok(())
}

/// Dispatch cluster commands. All mutations retain the same explicit-target checks.
pub fn run(args: &[String]) -> Result<Value> {
    let option = |name: &str| -> Result<&str> {
        let index = args
            .iter()
            .position(|a| a == name)
            .ok_or_else(|| anyhow::anyhow!("missing {name}"))?;
        args.get(index + 1)
            .map(String::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing value for {name}"))
    };
    let stack: Value = serde_json::from_slice(&std::fs::read(option("--stack")?)?)
        .context("invalid stack JSON")?;
    match args.first().map(String::as_str) {
        Some("discovery" | "pair") => {
            let images: Value = serde_json::from_slice(&std::fs::read(option("--images")?)?)?;
            let envs = serde_json::json!({"adam":pair::read_private(std::path::Path::new(option("--conversation-env")?))?,"adam-runs":pair::read_private(std::path::Path::new(option("--runs-env")?))?});
            match args.get(1).map(String::as_str) {
                Some("render") => pair::render(&stack, &images, &envs),
                Some("deploy") => pair::deploy(&stack, &images, &envs),
                Some("attach") => pair::attach(&stack, &images, &envs),
                _ => bail!("unknown Discovery pair action"),
            }
        }

        Some("snapshot") => snapshot::run(
            &stack,
            args.iter().any(|a| a == "--apply"),
            option("--confirm-context").unwrap_or(""),
        ),
        Some("edge") => match args.get(1).map(String::as_str).unwrap_or("render") {
            "render" => edge::render(&stack),
            "prepare" => edge::prepare(&stack),
            _ => bail!("unknown edge action"),
        },
        Some(action @ ("render" | "preflight" | "install" | "status")) => {
            let images: Value = serde_json::from_slice(&std::fs::read(option("--images")?)?)
                .context("invalid image lock JSON")?;
            runtime::run(action, &stack, &images)
        }
        _ => bail!("unknown cluster command"),
    }
}

#[cfg(test)]
mod workflow_tests;
#[cfg(test)]
type CommandHook = Box<dyn Fn(&str, &[&str], Option<&str>) -> Result<String>>;
#[cfg(test)]
thread_local! {
    pub(crate) static COMMAND_HOOK: std::cell::RefCell<Option<CommandHook>> = std::cell::RefCell::new(None);
    static RESOLVED_ADDRESSES: std::cell::RefCell<Option<BTreeSet<IpAddr>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static FORWARD_ORIGIN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
/// Execute a canary through an explicitly scoped private service tunnel.
pub(crate) fn with_forward<T>(
    stack: &Value,
    service: &str,
    port: u16,
    check: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    with_target_forward(stack, &format!("service/{service}"), port, check)
}

pub(crate) fn with_pod_forward<T>(
    stack: &Value,
    pod: &str,
    port: u16,
    check: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    anyhow::ensure!(name(pod), "invalid private canary pod name");
    with_target_forward(stack, &format!("pod/{pod}"), port, check)
}

fn with_target_forward<T>(
    stack: &Value,
    target_resource: &str,
    port: u16,
    check: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    #[cfg(test)]
    if let Some(origin) = FORWARD_ORIGIN.with(|v| v.borrow().clone()) {
        return check(&origin);
    }
    let (context, ns) = target(stack)?;
    let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
    let local = socket.local_addr()?.port();
    drop(socket);
    struct Forward(std::process::Child);
    impl Drop for Forward {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Forward(
        std::process::Command::new("kubectl")
            .args([
                "--context",
                context,
                "-n",
                ns,
                "port-forward",
                "--address=127.0.0.1",
                target_resource,
                &format!("{local}:{port}"),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let start = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", local)).is_err() {
        if start.elapsed() > Duration::from_secs(10) || child.0.try_wait()?.is_some() {
            bail!("private canary port-forward failed");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    check(&format!("http://127.0.0.1:{local}"))
}

fn resolve_addresses(host: &str) -> Result<BTreeSet<IpAddr>> {
    #[cfg(test)]
    if let Some(addresses) = RESOLVED_ADDRESSES.with(|h| h.borrow().clone()) {
        return Ok(addresses);
    }
    Ok((host, 443).to_socket_addrs()?.map(|a| a.ip()).collect())
}
