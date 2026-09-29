//! Local lifecycle operations use declarative Compose, never component databases.
use anyhow::{Result, anyhow, bail, ensure};
use fs2::FileExt;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::ToSocketAddrs,
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const LIMIT: u64 = 1024 * 1024;
trait Runner {
    fn run(&self, args: &[String]) -> Result<String>;
}
struct Docker;
impl Runner for Docker {
    fn run(&self, args: &[String]) -> Result<String> {
        process("docker", args, Duration::from_secs(120))
    }
}
fn stop_process(child: &mut Child) {
    // The command starts a new process group. Stop descendants that may retain stdout.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
fn process(program: &str, args: &[String], timeout: Duration) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow!("cannot start local runtime command"))?;
    let stdout = child.stdout.take().expect("piped command stdout");
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    let deadline = Instant::now() + timeout;
    let mut output = None;
    loop {
        if let Ok(result) = receiver.try_recv() {
            match result {
                Ok(bytes) if bytes.len() as u64 <= LIMIT => output = Some(bytes),
                result => {
                    stop_process(&mut child);
                    if result.is_ok() {
                        bail!("runtime response exceeds limit");
                    }
                    bail!("cannot read runtime response");
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => {
                stop_process(&mut child);
                bail!("local runtime command failed");
            }
            Ok(Some(_)) if output.is_some() => break,
            Ok(_) => {}
            Err(_) => {
                stop_process(&mut child);
                bail!("cannot inspect local runtime command");
            }
        }
        if Instant::now() >= deadline {
            stop_process(&mut child);
            bail!("local runtime command timed out; inspect state before retrying");
        }
        thread::sleep(Duration::from_millis(10));
    }
    String::from_utf8(output.expect("completed output"))
        .map(|value| value.trim().to_owned())
        .map_err(|_| anyhow!("invalid runtime response"))
}
fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).into()).collect()
}
fn read_json(path: &Path) -> Result<Value> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| anyhow!("installation input is unavailable"))?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("cannot read installation input"))?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "installation input exceeds limit"
    );
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid installation input"))
}
fn state_dir(scope: &str, state: &Path) -> Result<PathBuf> {
    ensure!(
        ["local", "foundry"].contains(&scope),
        "scope must be foundry or local"
    );
    let state = state
        .canonicalize()
        .map_err(|_| anyhow!("installation state is unavailable"))?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    ensure!(
        !state.starts_with(source),
        "installation state must be outside the checkout"
    );
    ensure!(
        read_json(&state.join("credentials.json"))?["scope"] == scope,
        "state directory belongs to another scope"
    );
    Ok(state)
}
fn lease(state: &Path, timeout: Duration) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(state.join(".stack.lock"))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(file),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                ensure!(
                    Instant::now() < deadline,
                    "installation lease is held by another operation"
                );
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => bail!("installation lease is unavailable"),
        }
    }
}
fn write_manifest(state: &Path, value: &Value) -> Result<()> {
    let mut stage = tempfile::NamedTempFile::new_in(state)?;
    stage
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut stage, value)?;
    stage.write_all(b"\n")?;
    stage.as_file().sync_all()?;
    stage
        .persist(state.join("compose.json"))
        .map_err(|_| anyhow!("cannot replace Compose manifest"))?;
    File::open(state)?.sync_all()?;
    Ok(())
}
fn compose(scope: &str, state: &Path) -> Result<Vec<String>> {
    let file = state.join("compose.json");
    Ok(args(&[
        "compose",
        "--project-name",
        &format!("hamster-{scope}"),
        "--file",
        file.to_str()
            .ok_or_else(|| anyhow!("invalid state path encoding"))?,
    ]))
}
fn container(runner: &impl Runner, scope: &str, service: &str) -> Result<String> {
    let output = runner.run(&args(&[
        "ps",
        "--filter",
        &format!("label=com.docker.compose.project=hamster-{scope}"),
        "--filter",
        &format!("label=com.docker.compose.service={service}"),
        "--format",
        "{{.ID}}",
    ]))?;
    ensure!(
        (12..=64).contains(&output.len()) && output.bytes().all(|b| b.is_ascii_hexdigit()),
        "scoped Docker service is not uniquely running; start foundations first"
    );
    Ok(output)
}
fn filesystem_free(output: &str) -> Result<u64> {
    let lines: Vec<_> = output.lines().collect();
    ensure!(lines.len() >= 2, "incomplete filesystem capacity response");
    let fields: Vec<_> = lines.last().unwrap().split_whitespace().collect();
    ensure!(fields.len() >= 6, "invalid filesystem capacity response");
    fields[fields.len() - 3]
        .parse::<u64>()
        .ok()
        .and_then(|v| v.checked_mul(1024))
        .ok_or_else(|| anyhow!("invalid filesystem capacity response"))
}
fn docker_disk(runner: &impl Runner, scope: &str, minimum: u64) -> Result<()> {
    for service in ["sandbox-docker", "deploy-docker"] {
        let id = container(runner, scope, service)?;
        let free =
            filesystem_free(&runner.run(&args(&["exec", &id, "df", "-Pk", "/var/lib/docker"]))?)?;
        ensure!(
            free >= minimum,
            "Docker disk admission held; no resources deleted"
        );
    }
    Ok(())
}
pub fn run(action: &str, scope: &str, state: &Path, minimum_gib: u64) -> Result<Value> {
    let state = state_dir(scope, state)?;
    let free = fs2::available_space(&state)?;
    if action == "status" {
        return status(scope, &state, &Docker);
    }
    run_with(action, scope, &state, minimum_gib, free, &Docker)
}
fn run_with(
    action: &str,
    scope: &str,
    state: &Path,
    minimum_gib: u64,
    free: u64,
    runner: &impl Runner,
) -> Result<Value> {
    ensure!(
        ["render", "up", "foundations", "down"].contains(&action),
        "unknown local operation"
    );
    let minimum = minimum_gib
        .checked_mul(1024 * 1024 * 1024)
        .filter(|v| *v > 0)
        .ok_or_else(|| anyhow!("minimum free space must be positive and bounded"))?;
    let _lease = lease(state, Duration::from_secs(30))?;
    let mut command = compose(scope, state)?;
    if action == "down" {
        command.push("down".into());
        runner.run(&command)?;
        return Ok(json!({"scope":scope,"stopped":true}));
    }
    let foundations = action == "foundations";
    let lock = read_json(&state.join(if foundations {
        "foundation-images.json"
    } else {
        "images.json"
    }))?;
    let manifest = super::render::render(scope, state, &lock, foundations)?;
    if action != "render" {
        ensure!(free >= minimum, "disk admission held; no resources deleted");
        if !foundations {
            docker_disk(runner, scope, minimum)?;
            let image = lock["images"]["deliver"]
                .as_str()
                .ok_or_else(|| anyhow!("missing Delivery image"))?;
            runner
                .run(&args(&[
                    "run",
                    "--rm",
                    "--pull=never",
                    "--network=none",
                    "--entrypoint",
                    "/usr/local/bin/horde",
                    image,
                    "setup-serve",
                    "--help",
                ]))
                .map_err(|_| {
                    anyhow!("Delivery image lacks native setup support or cannot start")
                })?;
        }
    }
    write_manifest(state, &manifest)?;
    if action == "render" {
        return Ok(json!({"manifest":state.join("compose.json")}));
    }
    command.extend(args(&["up", "-d", "--no-build", "--pull", "never"]));
    runner.run(&command)?;
    Ok(json!({"scope":scope,"started":true,"end_to_end_verified":false}))
}
fn status(scope: &str, state: &Path, runner: &impl Runner) -> Result<Value> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    status_with(scope, state, runner, |url| {
        client
            .get(url)
            .send()
            .ok()
            .map(|response| response.status().as_u16())
    })
}
fn status_with(
    scope: &str,
    state: &Path,
    runner: &impl Runner,
    probe: impl Fn(&str) -> Option<u16>,
) -> Result<Value> {
    let mut command = compose(scope, state)?;
    command.extend(args(&["ps", "--all", "--format", "json"]));
    let containers = runner.run(&command)?;
    let base = if scope == "local" { 17400 } else { 17300 };
    let mut endpoints = serde_json::Map::new();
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
        let value = match probe(&format!("http://127.0.0.1:{}{path}", base + offset)) {
            Some(code) => json!({"status":code,"healthy":(200..300).contains(&code)}),
            None => json!({"healthy":false}),
        };
        endpoints.insert(name.into(), value);
    }
    let healthy = endpoints.values().all(|v| v["healthy"] == true);
    let addresses = (format!("{scope}.localhost"), base)
        .to_socket_addrs()
        .ok()
        .map(|values| values.collect::<Vec<_>>())
        .unwrap_or_default();
    let browser = !addresses.is_empty() && addresses.iter().all(|a| a.ip().is_loopback());
    Ok(
        json!({"scope":scope,"endpoints":endpoints,"containers":containers,
        "browser_origin_resolves_loopback":browser,"all_endpoints_healthy":healthy,"end_to_end_verified":false}),
    )
}

#[cfg(test)]
mod tests;
