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
pub(crate) fn process(program: &str, args: &[String], timeout: Duration) -> Result<String> {
    process_stdin(program, args, timeout, Stdio::null(), LIMIT)
}
pub(crate) fn process_stdin(
    program: &str,
    args: &[String],
    timeout: Duration,
    stdin: Stdio,
    limit: u64,
) -> Result<String> {
    let mut command = Command::new(program);
    command.args(args).stdin(stdin);
    run_command(&mut command, timeout, limit)
}
pub(crate) fn run_command(command: &mut Command, timeout: Duration, limit: u64) -> Result<String> {
    let mut child = command
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow!("cannot start local runtime command"))?;
    let stdout = child.stdout.take().expect("piped command stdout");
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    let deadline = Instant::now() + timeout;
    let mut output = None;
    loop {
        if let Ok(result) = receiver.try_recv() {
            match result {
                Ok(bytes) if bytes.len() as u64 <= limit => output = Some(bytes),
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
/// Transfer a verified Docker image directly between engines without unbounded capture.
pub(crate) fn transfer_image(image: &str, host: &str) -> Result<()> {
    let mut save = Command::new("docker")
        .args(["image", "save", image])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow!("cannot start image export"))?;
    let pipe = save.stdout.take().expect("piped image output");
    let mut load = match Command::new("docker")
        .args(["--host", host, "image", "load"])
        .process_group(0)
        .stdin(Stdio::from(pipe))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            stop_process(&mut save);
            bail!("cannot start image import");
        }
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let statuses = (save.try_wait(), load.try_wait());
        match statuses {
            (Ok(Some(a)), Ok(Some(b))) if a.success() && b.success() => return Ok(()),
            (Ok(a), Ok(b))
                if a.is_none_or(|s| s.success())
                    && b.is_none_or(|s| s.success())
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10))
            }
            _ => {
                stop_process(&mut save);
                stop_process(&mut load);
                bail!("image transfer failed or timed out; inspect engines before retrying");
            }
        }
    }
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
    let source = Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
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
struct Lease(File);
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}
fn lease(state: &Path, timeout: Duration) -> Result<Lease> {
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
            Ok(()) => return Ok(Lease(file)),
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
    let mut command = Vec::new();
    if state.join("images.json").is_file() {
        let lock = read_json(&state.join("images.json"))?;
        if super::render::host_profile(&lock)? {
            let socket = lock["docker"]["socket"]
                .as_str()
                .ok_or_else(|| anyhow!("host Docker socket is missing"))?;
            command.extend(args(&["--host", &format!("unix://{socket}")]));
        }
    }
    command.extend(args(&[
        "compose",
        "--project-name",
        &format!("hamster-{scope}"),
        "--file",
        file.to_str()
            .ok_or_else(|| anyhow!("invalid state path encoding"))?,
    ]));
    Ok(command)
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
fn docker_disk(runner: &impl Runner, scope: &str, minimum: u64, lock: &Value) -> Result<()> {
    if super::render::host_profile(lock)? {
        let socket = lock["docker"]["socket"]
            .as_str()
            .ok_or_else(|| anyhow!("host Docker socket is missing"))?;
        let host = format!("unix://{socket}");
        let root = runner.run(&args(&[
            "--host",
            &host,
            "info",
            "--format",
            "{{.DockerRootDir}}",
        ]))?;
        ensure!(
            root.starts_with('/')
                && root
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b)),
            "invalid Docker root directory"
        );
        let image = lock["images"]["deliver"]
            .as_str()
            .ok_or_else(|| anyhow!("missing Delivery probe image"))?;
        let mount = format!("type=bind,source={root},target=/probe,readonly");
        let free = filesystem_free(&runner.run(&args(&[
            "--host",
            &host,
            "run",
            "--rm",
            "--pull=never",
            "--network",
            "none",
            "--read-only",
            "--cap-drop=ALL",
            "--user",
            "0:0",
            "--entrypoint",
            "sh",
            "--mount",
            &mount,
            image,
            "-c",
            "df -Pk /probe",
        ]))?)?;
        ensure!(
            free >= minimum,
            "Docker disk admission held; no resources deleted"
        );
        return Ok(());
    }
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
fn image_preflight(runner: &impl Runner, lock: &Value, command: &[String]) -> Result<String> {
    let mut arguments = Vec::new();
    if super::render::host_profile(lock)? {
        let socket = lock["docker"]["socket"]
            .as_str()
            .ok_or_else(|| anyhow!("host Docker socket is missing"))?;
        arguments.extend(args(&["--host", &format!("unix://{socket}")]));
    }
    arguments.extend_from_slice(command);
    runner.run(&arguments)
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
            docker_disk(runner, scope, minimum, &lock)?;
            let image = lock["images"]["deliver"]
                .as_str()
                .ok_or_else(|| anyhow!("missing Delivery image"))?;
            image_preflight(
                runner,
                &lock,
                &args(&[
                    "run",
                    "--rm",
                    "--pull=never",
                    "--network=none",
                    "--entrypoint",
                    "/usr/local/bin/horde",
                    image,
                    "setup-serve",
                    "--help",
                ]),
            )
            .map_err(|_| anyhow!("Delivery image lacks native setup support or cannot start"))?;
            image_preflight(
                runner,
                &lock,
                &args(&[
                    "run",
                    "--rm",
                    "--pull=never",
                    "--network=none",
                    "--entrypoint",
                    "/usr/local/bin/system-admission",
                    image,
                    "--version",
                ]),
            )
            .map_err(|_| {
                anyhow!("Delivery overlay lacks registry admission support or cannot start")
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

/// Execute a transaction while retaining the same installer lease used by lifecycle commands.
pub(crate) fn with_state_lease<T>(
    scope: &str,
    state: &Path,
    operation: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let state = state_dir(scope, state)?;
    let lock = lease(&state, Duration::from_secs(30))?;
    let result = operation(&state);
    FileExt::unlock(&lock.0)?;
    result
}
pub(crate) fn docker(arguments: &[String]) -> Result<String> {
    Docker.run(arguments)
}
pub(crate) fn scoped_container(scope: &str, service: &str) -> Result<String> {
    container(&Docker, scope, service)
}
pub(crate) fn status_locked(scope: &str, state: &Path) -> Result<Value> {
    status(scope, state, &Docker)
}
pub(crate) fn check_host_disk(state: &Path) -> Result<()> {
    ensure!(
        fs2::available_space(state)? >= 4 * 1024 * 1024 * 1024,
        "disk admission held; no resources deleted"
    );
    Ok(())
}
pub(crate) fn deploy_component_locked(state: &Path, component: &str, image: &str) -> Result<()> {
    deploy_component_with(state, component, image, &Docker)
}
fn deploy_component_with(
    state: &Path,
    component: &str,
    image: &str,
    runner: &impl Runner,
) -> Result<()> {
    ensure!(
        [
            "discover",
            "discover-runs",
            "deliver",
            "deliver-bridge",
            "release",
            "signals"
        ]
        .contains(&component),
        "component is not allowlisted"
    );
    let lock = read_json(&state.join("images.json"))?;
    ensure!(
        lock["images"][component] == image,
        "image lock differs from promoted component"
    );
    let manifest = super::render::render("local", state, &lock, false)?;
    ensure!(
        manifest["services"][component]["image"] == image,
        "rendered component differs from promoted image"
    );
    check_host_disk(state)?;
    docker_disk(runner, "local", 4 * 1024 * 1024 * 1024, &lock)?;
    write_manifest(state, &manifest)?;
    let mut command = compose("local", state)?;
    command.extend(args(&[
        "up",
        "-d",
        "--no-deps",
        "--no-build",
        "--pull",
        "never",
        component,
    ]));
    runner.run(&command)?;
    Ok(())
}

#[cfg(test)]
mod tests;
