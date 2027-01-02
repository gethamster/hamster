use super::*;
use crate::native_profile::launch::Compared;
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[derive(Clone, Deserialize, Serialize)]
struct Process {
    pid: u32,
    signature: String,
    launch_digest: String,
}
fn executable(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
    #[cfg(target_os = "macos")]
    {
        let mut buffer = [0u8; 4096];
        let bytes = unsafe {
            libc::proc_pidpath(
                pid.try_into().ok()?,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
            )
        };
        if bytes <= 0 {
            return None;
        }
        let end = buffer.iter().position(|byte| *byte == 0)?;
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buffer[..end])))
    }
}
#[cfg(any(target_os = "linux", test))]
fn linux_birth(stat: &str, boot: &str) -> Option<String> {
    let boot = boot.trim();
    if boot.len() != 36
        || !boot.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return None;
    }
    // comm is parenthesized and may itself contain spaces or closing parentheses.
    // Fields after its last closing parenthesis begin with field 3 (state).
    let fields = stat.rsplit_once(')')?.1;
    let ticks = fields.split_whitespace().nth(19)?.parse::<u64>().ok()?;
    Some(format!("linux:{boot}:{ticks}"))
}
fn started(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        linux_birth(&stat, &boot)
    }
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
            .output()
            .ok()?;
        let line = String::from_utf8(output.stdout).ok()?;
        (output.status.success() && !line.trim().is_empty()).then(|| line.trim().into())
    }
}
fn signature(pid: u32) -> Option<String> {
    Some(format!("{}|{}", started(pid)?, executable(pid)?.display()))
}
fn launched_as(pid: u32, expected: &Path) -> bool {
    if executable(pid).as_deref() == Some(expected) {
        return true;
    }
    let Ok(output) = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()
    else {
        return false;
    };
    output.status.success()
        && String::from_utf8_lossy(&output.stdout).contains(expected.to_string_lossy().as_ref())
}
fn alive(p: &Process) -> bool {
    if signature(p.pid).is_some_and(|actual| actual == p.signature) {
        return true;
    }
    if let (Some(start), Some(exe)) = (started(p.pid), executable(p.pid))
        && same_process(&p.signature, &start, &exe)
    {
        return true;
    }
    // Early unpublished receipts recorded command titles. Accept only the same birth and
    // exact kernel executable recorded as their first command word; titles may change.
    let Some(start) = started(p.pid) else {
        return false;
    };
    let Some(exe) = executable(p.pid) else {
        return false;
    };
    p.signature
        .strip_prefix(&start)
        .is_some_and(|command| command.split_whitespace().next() == exe.to_str())
}
/// The recorded process, still running an executable that was replaced on disk since it
/// started. An OS package upgrade does that to a system interpreter, such as the
/// `python3` that runs a launcher: Linux then names the running file `<path> (deleted)`.
/// The start time still identifies the process, so the replacement does not stop it.
fn same_process(recorded: &str, start: &str, exe: &Path) -> bool {
    let exe = exe.to_string_lossy();
    exe.strip_suffix(" (deleted)")
        .is_some_and(|path| recorded == format!("{start}|{path}"))
}
fn read(state: &Path) -> Result<BTreeMap<String, Process>> {
    let path = paths::under(state, "processes.json")?;
    if path.exists() {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    } else {
        Ok(BTreeMap::new())
    }
}
fn ready(name: &str, catalog: &Catalog) -> bool {
    let Some(check) = catalog.readiness.get(name) else {
        return true;
    };
    if let Some(port) = &check.tcp_port {
        let port = catalog.profile.services[name].ports[port];
        TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_secs(1),
        )
        .is_ok()
    } else if let Some(url) = &check.http {
        let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
        else {
            return false;
        };
        readiness_urls(url).iter().all(|url| {
            client
                .get(url)
                .send()
                .is_ok_and(|r| r.status().is_success())
        })
    } else {
        false
    }
}
/// The URLs a readiness check must all answer. An S3 store's liveness check (RustFS, as
/// MinIO's) answers before the store serves requests: on a first start its S3 API still
/// refuses with "waiting for storage_quorum". Its cluster check answers only once the
/// store has quorum, so a liveness URL also waits for it.
fn readiness_urls(url: &str) -> Vec<String> {
    match url.strip_suffix(LIVENESS_PATH) {
        Some(base) => vec![url.to_owned(), format!("{base}{CLUSTER_PATH}")],
        None => vec![url.to_owned()],
    }
}
const LIVENESS_PATH: &str = "/minio/health/live";
const CLUSTER_PATH: &str = "/minio/health/cluster";
/// Runs the initializers of the service `name`. They can read its package: `system sandbox
/// prepare` takes the image names from the OpenShell package. So the start compares that package
/// first, and `compared` is the proof.
fn initialize(catalog: &Catalog, state: &Path, name: &str, compared: &Compared) -> Result<()> {
    for init in catalog
        .initialise
        .iter()
        .filter(|init| init.service == name)
    {
        if paths::under(state, &init.unless_exists)?.exists() {
            continue;
        }
        let mut profile = catalog.profile.clone();
        let service = profile
            .services
            .get_mut(&init.service)
            .context("initializer service missing")?;
        service.arguments = init.arguments.clone();
        if let Some(artifact) = &init.artifact {
            service.artifact = artifact.clone();
        }
        service.environment.extend(init.environment.clone());
        if let Some(executable) = &init.executable {
            service.executable = executable.clone();
        }
        profile.validate()?;
        let log_path = state.join(format!("{}-initialize.log", init.service));
        let deadline = Instant::now() + INITIALIZE_PATIENCE;
        loop {
            let mut command =
                native_profile::launch::command_after(&profile, &init.service, state, compared)?;
            let log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&log_path)?;
            let status = command
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .status()?;
            if status.success() {
                break;
            }
            // A dependency can pass its readiness check before it serves requests: RustFS
            // answers its liveness check while its S3 API still refuses with "Service not
            // ready: waiting for storage_quorum" on a first start. Initializers are
            // idempotent (an existing bucket is kept, a marker skips finished work), so a
            // failed one runs again until it succeeds or its patience runs out.
            ensure!(
                Instant::now() + INITIALIZE_RETRY < deadline,
                "native {} initialization failed; inspect private log at {}",
                init.service,
                log_path.display()
            );
            thread::sleep(INITIALIZE_RETRY);
        }
    }
    Ok(())
}
/// How long a failing initializer is retried, and the pause between attempts.
const INITIALIZE_PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 120 });
const INITIALIZE_RETRY: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 2000 });
/// How long a launched service may take to become ready, as long as initializers get.
const READY_PATIENCE: Duration = Duration::from_secs(120);
fn check_listener_ports(catalog: &Catalog, name: &str) -> Result<()> {
    let service = &catalog.profile.services[name];
    let daemon = catalog.readiness.get(name).and_then(|ready| {
        ready
            .tcp_port
            .as_ref()
            .and_then(|key| service.ports.get(key).copied())
            .or_else(|| {
                let url = url::Url::parse(ready.http.as_ref()?).ok()?;
                matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
                    .then(|| url.port_or_known_default())
                    .flatten()
            })
    });
    for (key, port) in &service.ports {
        // Releases guards these application slots when deploying, retaining owned previews
        // across controller restarts. Its daemon and all other shared listeners stay guarded.
        if name == "releases"
            && daemon.is_some_and(|daemon| {
                daemon != *port && service.ports.values().any(|p| *p == daemon)
            })
            && (key.starts_with("app-") || key.starts_with("preview-"))
        {
            continue;
        }
        let listener = std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], *port)))
            .with_context(|| format!("native {name} listening port is already occupied"))?;
        drop(listener);
    }
    Ok(())
}
fn after_owned_stop(catalog: &Catalog, name: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match check_listener_ports(catalog, name) {
            Ok(()) => return Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|cause| cause.kind() == std::io::ErrorKind::AddrInUse)
                    && Instant::now() < deadline =>
            {
                // A terminated Linux thread group can close its sockets after its
                // leader's kernel identity disappears. Never bypass the bind guard.
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error),
        }
    }
}
pub(super) fn start(catalog: &Catalog, state: &Path) -> Result<Value> {
    start_selected(catalog, state, &catalog.order)
}
pub(super) fn start_selected(
    catalog: &Catalog,
    state: &Path,
    selected: &[String],
) -> Result<Value> {
    let mut launched = Vec::new();
    let error = match launch_selected(catalog, state, selected, &mut launched) {
        Ok(status) => return Ok(status),
        Err(error) => error,
    };
    if launched.is_empty() {
        return Err(error);
    }
    // A failed start must not leave a half-started installation for the next start.
    // The CLI prints only the outermost error, so it names the cause itself.
    Err(failed_start(
        &error,
        &launched,
        stop_selected(catalog, state, &launched).err(),
    ))
}
/// The error of a failed start: its cause first, then what the cleanup did.
fn failed_start(
    cause: &anyhow::Error,
    launched: &[String],
    cleanup: Option<anyhow::Error>,
) -> anyhow::Error {
    match cleanup {
        None => anyhow::anyhow!(
            "{cause:#}. Start failed, so it stopped what it launched: {}",
            launched.join(", ")
        ),
        Some(cleanup) => {
            anyhow::anyhow!("{cause:#}. Start failed, and its cleanup was incomplete: {cleanup:#}")
        }
    }
}
/// The policies `system sandbox prepare` writes when the gateway starts, and the services
/// that read them only when they start. Sandbox access refuses a sandbox whose policy is not
/// the one it read, so both must run with the same files.
const SANDBOX_POLICIES: [&str; 2] = [
    "config/sandbox/policies/thread-minion.yaml",
    "config/sandbox/policies/team-workspace.yaml",
];
const SANDBOX_POLICY_READERS: [&str; 2] = ["sandbox-access", "sandbox-owner"];
/// What a service starts with. A recorded process with another digest runs with old inputs.
fn launch_digest(catalog: &Catalog, state: &Path, name: &str) -> Result<String> {
    use sha2::{Digest, Sha256};
    let service = &catalog.profile.services[name];
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(&(
        service,
        &catalog.profile.artifacts[&service.artifact],
    ))?);
    if SANDBOX_POLICY_READERS.contains(&name) {
        for policy in SANDBOX_POLICIES {
            match fs::read(paths::under(state, policy)?) {
                Ok(bytes) => digest.update(Sha256::digest(bytes)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}
fn launch_selected(
    catalog: &Catalog,
    state: &Path,
    selected: &[String],
    launched: &mut Vec<String>,
) -> Result<Value> {
    ensure!(
        selected
            .iter()
            .all(|name| catalog.profile.services.contains_key(name)),
        "selected native service is missing"
    );
    let mut processes = read(state)?;
    let off = super::telemetry::off_services(catalog, state)?;
    for name in catalog.order.iter().filter(|name| !off.contains(name)) {
        // Read here, after the gateway's turn: its initializer may have written new policies.
        let launch_digest = launch_digest(catalog, state, name)?;
        let chosen = selected.contains(name);
        // The other policy reader restarts too, also when this start did not select it. One
        // that did not come up in a failed update keeps its old record, so the rollback must
        // also start a recorded reader that is not running.
        let outdated = SANDBOX_POLICY_READERS.contains(&name.as_str())
            && processes
                .get(name)
                .is_some_and(|process| process.launch_digest != launch_digest || !alive(process));
        if !chosen && !outdated {
            continue;
        }
        // Revalidate immutable bytes even when a service is already running. This is the one
        // comparison of the service's package in a start, before anything reads from it.
        let compared = native_profile::launch::compare(&catalog.profile, name, state)?;
        initialize(catalog, state, name, &compared)?;
        let mut command =
            native_profile::launch::command_after(&catalog.profile, name, state, &compared)?;
        if name == "studio" && !super::telemetry::on(state)? {
            command.env("STUDIO_SIGNALS_TELEMETRY", "off");
        }
        let replaced = if let Some(previous) = processes.get(name)
            && alive(previous)
            && previous.launch_digest != launch_digest
        {
            stop_process(previous, state)?;
            true
        } else {
            false
        };
        let log_path = state.join(format!("{name}.log"));
        if !processes.get(name).is_some_and(alive) {
            // A recorded leader that died can leave its children holding the ports.
            if let Some(previous) = processes.get(name) {
                stop_process(previous, state)?;
            }
            if replaced {
                after_owned_stop(catalog, name)?;
            } else {
                check_listener_ports(catalog, name)?;
            }
            let log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&log_path)?;
            command
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log);
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            let mut child = command
                .spawn()
                .with_context(|| format!("cannot launch native {name}"))?;
            let pid = child.id();
            let identity = match (|| -> Result<String> {
                let service = &catalog.profile.services[name];
                // Studio starts through a Python launcher that loads its identity and then
                // execs the verified binary. The launcher's command line already names that
                // binary, so wait for the exec itself; otherwise the launcher's identity is
                // recorded and Studio looks exited once the exec replaces it.
                let execs = service.runtime_executable.is_some()
                    || service
                        .environment
                        .contains_key("SYSTEM_IDENTITY_CONFIG_FILE");
                let deadline = Instant::now() + Duration::from_secs(if execs { 30 } else { 5 });
                let artifact = &catalog.profile.artifacts[&service.artifact];
                let root = paths::under(state, &format!("artifacts/{}", artifact.sha256))?;
                let expected = paths::under(
                    &root,
                    service
                        .runtime_executable
                        .as_deref()
                        .unwrap_or(&service.executable),
                )?;
                ensure!(expected.is_file(), "native runtime executable missing");
                let mut previous = None;
                let identity = loop {
                    ensure!(
                        child.try_wait()?.is_none(),
                        "native {name} exited during startup; inspect private log at {}",
                        log_path.display()
                    );
                    if (if execs {
                        executable(pid).as_deref() == Some(expected.as_path())
                    } else {
                        launched_as(pid, &expected)
                    }) && let Some(value) = signature(pid)
                    {
                        // OS script launchers may exec their final interpreter immediately.
                        // Bind the settled kernel executable, never a mutable process title.
                        if previous.as_ref() == Some(&value) {
                            break value;
                        }
                        previous = Some(value);
                    }
                    ensure!(
                        Instant::now() < deadline,
                        "cannot record native process identity"
                    );
                    thread::sleep(Duration::from_millis(50));
                };
                Ok(identity)
            })() {
                Ok(identity) => identity,
                Err(error) => {
                    // Not recorded yet, so nothing else could find it to stop it.
                    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
                    let _ = child.wait();
                    return Err(error);
                }
            };
            processes.insert(
                name.clone(),
                Process {
                    pid,
                    signature: identity,
                    launch_digest,
                },
            );
            // A failed start stops what it launched, and the rollback starts only the selected
            // services again. So a reader restarted here stays up.
            if chosen {
                launched.push(name.clone());
            }
            write_json(&state.join("processes.json"), &processes)?;
        }
        let deadline = Instant::now() + READY_PATIENCE;
        if name == "studio" && !ready(name, catalog) {
            eprintln!("Waiting for Studio to be ready...");
        }
        while !ready(name, catalog) {
            ensure!(
                processes.get(name).is_some_and(alive),
                "native {name} exited; inspect private log at {}",
                log_path.display()
            );
            ensure!(
                Instant::now() < deadline,
                "native {name} did not become ready; inspect private log at {}",
                log_path.display()
            );
            thread::sleep(Duration::from_millis(200));
        }
    }
    settled(catalog, state, selected)
}
/// The report after starting `selected`: each of them must be the recorded process and
/// ready. A service this start left alone counts when its own readiness check answers,
/// so an old process record it cannot match (see `same_process`) fails no update.
fn settled(catalog: &Catalog, state: &Path, selected: &[String]) -> Result<Value> {
    let mut report = status(catalog, state)?;
    let mut healthy = true;
    for (name, service) in report["services"]
        .as_object_mut()
        .context("native status services missing")?
    {
        if service["off"] == true || service["ready"] == true {
            continue;
        }
        if !selected.contains(name) && catalog.readiness.contains_key(name) && ready(name, catalog)
        {
            service["ready"] = json!(true);
            service["readyByCheck"] = json!(true);
            continue;
        }
        healthy = false;
    }
    report["ready"] = json!(healthy);
    Ok(report)
}
/// Loopback Studio address with the installation's port offset already applied.
pub(super) fn studio_url(catalog: &Catalog) -> Option<String> {
    let service = catalog.profile.services.get("studio")?;
    let port = service.ports.get("http")?;
    let origin = service
        .environment
        .get("STUDIO_PUBLIC_ORIGIN")
        .and_then(|origin| url::Url::parse(origin).ok());
    match origin {
        Some(origin) if !matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) => {
            Some(origin.as_str().trim_end_matches('/').to_owned())
        }
        Some(origin) => Some(format!("http://{}:{port}", origin.host_str()?)),
        None => Some(format!("http://127.0.0.1:{port}")),
    }
}
/// Whether the running Studio asks updates to wait before replacing it. A Studio
/// that does not answer holds nothing, so it cannot block an update.
pub(super) fn studio_holds_rollout(catalog: &Catalog) -> bool {
    let Some(mut address) = catalog
        .profile
        .services
        .get("studio")
        .and_then(|studio| studio.environment.get("STUDIO_BIND"))
        .and_then(|bind| bind.parse::<SocketAddr>().ok())
    else {
        return false;
    };
    if address.ip().is_unspecified() {
        address.set_ip(match address {
            SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        });
    }
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
        .ok()
        .and_then(|client| client.get(format!("http://{address}/health")).send().ok())
        .is_some_and(|response| response.headers().contains_key("x-system-rollout-hold"))
}
pub(super) fn status(catalog: &Catalog, state: &Path) -> Result<Value> {
    let processes = read(state)?;
    let off = super::telemetry::off_services(catalog, state)?;
    let mut services = BTreeMap::new();
    let mut healthy = true;
    for name in &catalog.order {
        if off.contains(name) {
            services.insert(name, json!({"running":false,"ready":false,"off":true}));
            continue;
        }
        let running = processes.get(name).is_some_and(alive);
        let ready = running && ready(name, catalog);
        healthy &= ready;
        services.insert(name, json!({"running":running,"ready":ready}));
    }
    Ok(
        json!({"profile":"native","completeSystem":catalog.complete_system,"ready":healthy,"services":services,"state":state,"studioUrl":studio_url(catalog)}),
    )
}
pub(super) fn stop(catalog: &Catalog, state: &Path) -> Result<Value> {
    stop_selected(catalog, state, &catalog.order)
}
pub(super) fn stop_selected(catalog: &Catalog, state: &Path, selected: &[String]) -> Result<Value> {
    ensure!(
        selected
            .iter()
            .all(|name| catalog.profile.services.contains_key(name)),
        "selected native service is missing"
    );
    let mut processes = read(state)?;
    // Stop every selected service even when one is slow or refuses, so no service is
    // left running unrecorded; a service that could not be stopped keeps its record
    // for the next stop.
    let mut failed = Vec::new();
    let mut stopped = Vec::new();
    let mut skipped = Vec::new();
    for name in catalog
        .order
        .iter()
        .rev()
        .filter(|name| selected.contains(name))
    {
        let recorded = processes.get(name);
        let was_running = recorded.is_some_and(alive);
        match recorded.map(|process| stop_process(process, state)) {
            Some(Err(error)) => {
                failed.push(format!("{name}: {error:#}"));
                continue;
            }
            _ => {
                processes.remove(name);
            }
        }
        write_json(&state.join("processes.json"), &processes)?;
        // The registry can be empty or stale while the service runs: find it by the
        // verified executable this installation launches it from.
        match stop_unrecorded(catalog, state, name, selected, &processes) {
            Ok(sweep) => {
                if was_running || sweep.found {
                    stopped.push(name.clone());
                }
                skipped.extend(sweep.skipped);
            }
            Err(error) => failed.push(format!("{name}: {error:#}")),
        }
    }
    ensure!(
        failed.is_empty(),
        "these native services did not stop and may still be running: {}",
        failed.join("; ")
    );
    Ok(
        json!({"profile":"native","stopped":!stopped.is_empty(),"services":stopped,"skipped":skipped}),
    )
}

/// What a sweep for unrecorded processes did.
struct Sweep {
    /// Whether any process was found and stopped.
    found: bool,
    /// Processes left running because they could belong to a service that is not stopping.
    skipped: Vec<String>,
}
/// Where a service runs from: its artifact, and how its processes name it.
struct Footprint {
    /// The unpacked artifact the service runs from.
    root: PathBuf,
    /// The executables it runs from inside its artifact.
    executables: Vec<PathBuf>,
    /// The script an interpreter runs as the service, such as identity's `run.py`.
    script: Option<PathBuf>,
}

impl Footprint {
    fn of(catalog: &Catalog, state: &Path, name: &str) -> Option<Self> {
        let service = catalog.profile.services.get(name)?;
        let artifact = catalog.profile.artifacts.get(&service.artifact)?;
        let root = paths::under(state, &format!("artifacts/{}", artifact.sha256)).ok()?;
        let executables = [
            Some(&service.executable),
            service.runtime_executable.as_ref(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|executable| paths::under(&root, executable).ok())
        .collect();
        let script = service
            .interpreter
            .as_ref()
            .and_then(|_| paths::under(&root, &service.executable).ok());
        Some(Self {
            root,
            executables,
            script,
        })
    }

    /// Whether `pid` runs as this service: one of its executables, or an interpreter
    /// running its script. A Python launcher runs as the system interpreter, so its
    /// kernel executable alone never names the service; its command line does.
    fn launches(&self, pid: u32) -> bool {
        let Some(exe) = executable(pid) else {
            return false;
        };
        self.executables.contains(&exe)
            || self
                .script
                .as_ref()
                .is_some_and(|script| runs_script(pid, &exe, script))
    }

    /// Whether `pid` runs from this service's artifact outside any other program's
    /// process group: it leads its own group, as identity's zitadel does beside its
    /// Python launcher, or its group's leader is gone or is this service. A process
    /// whose group another running program leads belongs to that program's service,
    /// as a client one service runs from another's artifact.
    fn runs_from_artifact(&self, pid: u32, group: u32, table: &[(u32, u32)]) -> bool {
        executable(pid).is_some_and(|exe| exe.starts_with(&self.root))
            && (pid == group
                || !table.iter().any(|(other, _)| *other == group)
                || self.launches(group))
    }

    fn matches(&self, pid: u32, group: u32, table: &[(u32, u32)]) -> bool {
        self.launches(pid) || self.runs_from_artifact(pid, group, table)
    }
}

/// Whether `pid` is a Python interpreter running `script`: its first argument that is
/// not an option names the script.
fn runs_script(pid: u32, exe: &Path, script: &Path) -> bool {
    exe.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("python"))
        && arguments(pid).is_some_and(|arguments| {
            arguments
                .iter()
                .skip(1)
                .find(|argument| !argument.starts_with('-'))
                .is_some_and(|argument| Path::new(argument) == script)
        })
}

/// The arguments a process was started with, its program first.
fn arguments(pid: u32) -> Option<Vec<String>> {
    #[cfg(target_os = "linux")]
    {
        let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(
            bytes
                .split(|byte| *byte == 0)
                .filter(|argument| !argument.is_empty())
                .map(|argument| String::from_utf8_lossy(argument).into_owned())
                .collect(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Development hosts only: `ps` joins the arguments with spaces.
        Some(
            command_line(pid)?
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        )
    }
}

/// The command line a process was started with, as `ps` prints it.
fn command_line(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let line = String::from_utf8(output.stdout).ok()?;
    let line = line.trim();
    (output.status.success() && !line.is_empty()).then(|| line.to_owned())
}

/// The command line `launch::command` would start the service with.
fn launch_line(catalog: &Catalog, state: &Path, name: &str) -> Option<String> {
    let command = native_profile::launch::command_unverified(&catalog.profile, name, state).ok()?;
    let mut parts = vec![command.get_program().to_string_lossy().into_owned()];
    parts.extend(
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );
    Some(parts.join(" "))
}

/// Stops processes of a service that the registry does not record.
///
/// A process is the service's when it runs one of the service's executables, when it is
/// an interpreter running the service's script (identity's Python launcher), or when it
/// runs from the service's artifact outside another program's process group (identity's
/// zitadel). Each one is stopped with the processes of its group that run from this
/// installation.
///
/// An artifact names an artifact, not a service, so two services can run from the same
/// one. A process the registry records for another service is never touched, with its
/// process group. A process that no record claims, and that another service staying up
/// could own, is stopped only when its command line is this service's and no other's;
/// otherwise it is left running and named in the result.
fn stop_unrecorded(
    catalog: &Catalog,
    state: &Path,
    name: &str,
    selected: &[String],
    recorded: &BTreeMap<String, Process>,
) -> Result<Sweep> {
    let mut skipped = Vec::new();
    let Some(footprint) = Footprint::of(catalog, state, name) else {
        return Ok(Sweep {
            found: false,
            skipped,
        });
    };
    let others: Vec<u32> = recorded
        .iter()
        .filter(|(other, _)| other.as_str() != name)
        .map(|(_, process)| process.pid)
        .collect();
    let siblings: Vec<&String> = catalog
        .order
        .iter()
        .filter(|other| other.as_str() != name && !selected.contains(other))
        .filter(|other| {
            Footprint::of(catalog, state, other).is_some_and(|other| other.root == footprint.root)
        })
        .collect();
    let own_line = launch_line(catalog, state, name);
    // Another service that is stopping too and runs from the same artifact stops the
    // processes that run exactly as it launches them, so its report names them.
    let stopping_lines: Vec<String> = catalog
        .order
        .iter()
        .filter(|other| other.as_str() != name && selected.contains(other))
        .filter(|other| {
            Footprint::of(catalog, state, other).is_some_and(|other| other.root == footprint.root)
        })
        .filter_map(|other| launch_line(catalog, state, other))
        .filter(|line| Some(line) != own_line.as_ref())
        .collect();
    let sibling_lines: Vec<Option<String>> = siblings
        .iter()
        .map(|other| launch_line(catalog, state, other))
        .collect();
    let own = std::process::id();
    let claimed =
        |pid: u32, group: u32| pid == own || others.contains(&pid) || others.contains(&group);
    let table = process_table();
    let leaders: Vec<(u32, u32)> = table
        .iter()
        .copied()
        .filter(|(pid, group)| !claimed(*pid, *group) && footprint.matches(*pid, *group, &table))
        .filter(|(pid, _)| {
            stopping_lines.is_empty()
                || command_line(*pid).is_none_or(|line| !stopping_lines.contains(&line))
        })
        .filter(|(pid, _)| {
            if siblings.is_empty() {
                return true;
            }
            let line = command_line(*pid);
            let mine = line.is_some() && line == own_line;
            let theirs = sibling_lines
                .iter()
                .any(|other| other.is_none() || *other == line);
            if mine && !theirs {
                return true;
            }
            skipped.push(format!(
                "{name}: left process {pid} running; it could belong to {}, which is not stopping",
                siblings
                    .iter()
                    .map(|other| other.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            false
        })
        .collect();
    if leaders.is_empty() {
        return Ok(Sweep {
            found: false,
            skipped,
        });
    }
    let groups: Vec<u32> = leaders.iter().map(|(_, group)| *group).collect();
    let victims = || -> Vec<u32> {
        let table = process_table();
        table
            .iter()
            .copied()
            .filter(|(pid, group)| {
                !claimed(*pid, *group)
                    && ((leaders.iter().any(|(leader, _)| leader == pid)
                        && footprint.matches(*pid, *group, &table))
                        || (groups.contains(group) && owned(*pid, state)))
            })
            .map(|(pid, _)| pid)
            .collect()
    };
    let signal = |sig: i32| {
        for pid in victims() {
            unsafe { libc::kill(pid as i32, sig) };
        }
    };
    signal(libc::SIGTERM);
    for (limit, sig) in [(STOP_GRACE, libc::SIGKILL), (Duration::from_secs(5), 0)] {
        let deadline = Instant::now() + limit;
        while !victims().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        if victims().is_empty() {
            return Ok(Sweep {
                found: true,
                skipped,
            });
        }
        if sig != 0 {
            signal(sig);
        }
    }
    bail!(
        "process {} is still running after SIGKILL",
        victims()
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// How long a service gets to exit after SIGTERM before its group is killed.
const STOP_GRACE: Duration = Duration::from_secs(20);

/// Stops a service and everything it started.
///
/// Each service leads its own session and process group (`setsid` at launch), so its
/// children (a launcher's server, a web server's workers) share its group id. Signalling
/// only the leader left those children running and holding ports. While the leader is
/// the recorded process, the whole group is signalled. When the leader is gone, only
/// members whose executable lies inside this installation are, since a group id can
/// outlive its leader.
fn stop_process(process: &Process, state: &Path) -> Result<()> {
    let leader = alive(process);
    let members = |leader: bool| -> Vec<u32> {
        group_members(process.pid)
            .into_iter()
            .filter(|pid| leader || owned(*pid, state))
            .collect()
    };
    if !leader && members(false).is_empty() {
        return Ok(());
    }
    let signal = |sig: i32| {
        // Where the group cannot be signalled as a whole, signal its members one by one.
        if leader {
            if unsafe { libc::kill(-(process.pid as i32), sig) } != 0 {
                for pid in group_members(process.pid) {
                    unsafe { libc::kill(pid as i32, sig) };
                }
            }
        } else {
            for pid in members(false) {
                unsafe { libc::kill(pid as i32, sig) };
            }
        }
    };
    let gone = || !alive(process) && members(false).is_empty();
    signal(libc::SIGTERM);
    let deadline = Instant::now() + STOP_GRACE;
    while !gone() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    if !gone() {
        signal(libc::SIGKILL);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !gone() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
    }
    ensure!(gone(), "it is still running after SIGKILL");
    Ok(())
}

/// Processes whose process group is `group`.
fn group_members(group: u32) -> Vec<u32> {
    process_table()
        .into_iter()
        .filter_map(|(pid, pgid)| (pgid == group).then_some(pid))
        .collect()
}

/// Every running process as (pid, process group).
fn process_table() -> Vec<(u32, u32)> {
    let Ok(output) = Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "pgid=", "-o", "stat="])
        .stdin(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let pgid = fields.next()?.parse::<u32>().ok()?;
            // An exited process its parent has not collected holds nothing.
            (!fields.next()?.starts_with('Z')).then_some((pid, pgid))
        })
        .collect()
}

/// A process this installation started: its executable lies inside the installation.
fn owned(pid: u32, state: &Path) -> bool {
    let state = state.canonicalize().unwrap_or_else(|_| state.to_owned());
    executable(pid).is_some_and(|path| path.starts_with(&state))
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn an_object_store_liveness_check_also_waits_for_quorum() {
        assert_eq!(
            readiness_urls("http://127.0.0.1:17409/minio/health/live"),
            [
                "http://127.0.0.1:17409/minio/health/live",
                "http://127.0.0.1:17409/minio/health/cluster"
            ]
        );
        assert_eq!(
            readiness_urls("http://127.0.0.1:17481/debug/ready"),
            ["http://127.0.0.1:17481/debug/ready"]
        );
    }

    #[test]
    fn a_store_alive_without_quorum_is_not_ready() -> Result<()> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let server = thread::spawn(move || {
            // Liveness answers 200 while the cluster check refuses, as on a first start.
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut request = [0u8; 1024];
                let read = stream.read(&mut request).unwrap();
                let line = String::from_utf8_lossy(&request[..read]).to_string();
                let status = if line.contains(CLUSTER_PATH) {
                    "503 Service Unavailable"
                } else {
                    "200 OK"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        let catalog: Catalog = serde_json::from_value(json!({
            "schemaVersion":1,"order":["rustfs"],
            "profile":{"schemaVersion":1,"name":"test","artifacts":{},"services":{
                "rustfs":{"artifact":"rustfs","role":"service","executable":"bin/rustfs",
                "arguments":[],"ports":{"http":port},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}},
            "readiness":{"rustfs":{"http":format!("http://127.0.0.1:{port}{LIVENESS_PATH}")}}
        }))?;
        assert!(!ready("rustfs", &catalog));
        server.join().unwrap();
        Ok(())
    }

    fn release_catalog(http: u16, target: u16) -> Result<Catalog> {
        Ok(serde_json::from_value(json!({
            "schemaVersion":1,"order":["releases"],
            "profile":{"schemaVersion":1,"name":"test","artifacts":{},"services":{
                "releases":{"artifact":"releases","role":"service","executable":"bin/releases",
                "arguments":[],"ports":{"http":http,"preview-hello":target,"app-hello":target},
                "stateDirectories":[],"environment":{},"inheritEnvironment":[]}}},
            "readiness":{"releases":{"http":format!("http://127.0.0.1:{http}/healthz")}}
        }))?)
    }

    fn occupy_daemon(catalog: &mut Catalog) -> Result<std::net::TcpListener> {
        // Keep the kernel-selected listener alive throughout each occupied case.
        // Rebinding a previously released ephemeral port races parallel fixtures.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let http = listener.local_addr()?.port();
        catalog
            .profile
            .services
            .get_mut("releases")
            .unwrap()
            .ports
            .insert("http".into(), http);
        catalog.readiness.get_mut("releases").unwrap().http =
            Some(format!("http://127.0.0.1:{http}/healthz"));
        Ok(listener)
    }

    #[test]
    fn occupied_daemon_fixture_does_not_rebind_a_released_address() -> Result<()> {
        let competitor = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let old_address = competitor.local_addr()?;
        let target = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let mut catalog = release_catalog(old_address.port(), target.local_addr()?.port())?;
        // Deterministically model another parallel fixture taking the address in
        // the old drop/rebind window. Its ownership must not affect our new case.
        let ours = occupy_daemon(&mut catalog)?;
        assert_ne!(ours.local_addr()?, competitor.local_addr()?);
        assert_eq!(
            catalog.profile.services["releases"].ports["http"],
            ours.local_addr()?.port()
        );
        let error = check_listener_ports(&catalog, "releases").unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::AddrInUse
        );
        Ok(())
    }
    #[test]
    fn managed_release_targets_do_not_block_daemon_restart() -> Result<()> {
        let child = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let target = child.local_addr()?.port();
        // Let the bind probe allocate its idle daemon port atomically. Selecting
        // and releasing a port first lets parallel fixtures occupy it.
        let mut catalog = release_catalog(0, target)?;
        // The existing managed application stays listening while its controller restarts.
        check_listener_ports(&catalog, "releases")?;
        let foreign_daemon = occupy_daemon(&mut catalog)?;
        assert!(check_listener_ports(&catalog, "releases").is_err());
        drop(foreign_daemon);
        let closing = occupy_daemon(&mut catalog)?;
        let client = TcpStream::connect(closing.local_addr()?)?;
        let (accepted, _) = closing.accept()?;
        // The test client closes first, so the listener port does not inherit a
        // server-side TIME_WAIT after the delayed accepted connection closes.
        client.shutdown(std::net::Shutdown::Both)?;
        drop(client);
        let shutdown = thread::spawn(move || {
            thread::sleep(Duration::from_millis(75));
            drop(accepted);
            drop(closing);
        });
        // A verified shutdown can clear the process identity before its socket closes.
        after_owned_stop(&catalog, "releases")?;
        shutdown.join().unwrap();
        let foreign = occupy_daemon(&mut catalog)?;
        assert!(after_owned_stop(&catalog, "releases").is_err());
        drop(foreign);
        catalog
            .profile
            .services
            .get_mut("releases")
            .unwrap()
            .ports
            .insert("shared".into(), target);
        assert!(check_listener_ports(&catalog, "releases").is_err());
        catalog
            .profile
            .services
            .get_mut("releases")
            .unwrap()
            .ports
            .remove("shared");
        catalog.readiness.get_mut("releases").unwrap().http =
            Some(format!("http://127.0.0.1:{target}/healthz"));
        assert!(check_listener_ports(&catalog, "releases").is_err());
        let service = catalog.profile.services["releases"].clone();
        catalog.profile.services.insert("other".into(), service);
        assert!(check_listener_ports(&catalog, "other").is_err());
        Ok(())
    }
    #[test]
    fn linux_birth_uses_boot_and_monotonic_ticks() {
        let boot = "9905972d-4d35-4a12-b0c2-f6391b28a12e";
        let stat = "993 (bridge ) child) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 17861898 0";
        assert_eq!(
            linux_birth(stat, boot).as_deref(),
            Some("linux:9905972d-4d35-4a12-b0c2-f6391b28a12e:17861898")
        );
        assert!(linux_birth("993 (incomplete) S", boot).is_none());
        assert!(linux_birth(stat, "invalid-boot").is_none());
        #[cfg(target_os = "linux")]
        {
            let pid = std::process::id();
            let expected = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
            assert_eq!(started(pid), linux_birth(&expected, &boot));
        }
    }
    #[test]
    fn native_ownership_binds_birth_and_kernel_executable() -> Result<()> {
        let pid = std::process::id();
        let identity = signature(pid).context("own kernel identity unavailable")?;
        let process = Process {
            pid,
            signature: identity.clone(),
            launch_digest: "test".into(),
        };
        assert!(alive(&process));
        assert!(!alive(&Process {
            signature: format!("wrong|{}", executable(pid).context("executable")?.display()),
            ..process.clone()
        }));
        assert!(!alive(&Process {
            signature: format!("{}|/unrelated/executable", started(pid).context("birth")?),
            ..process.clone()
        }));
        let old = Process {
            signature: format!(
                "{}     {} original-title",
                started(pid).context("birth")?,
                executable(pid).context("exe")?.display()
            ),
            ..process
        };
        assert!(alive(&old));
        Ok(())
    }

    fn spawn_group(script: &str) -> Result<std::process::Child> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]).stdin(Stdio::null());
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        Ok(command.spawn()?)
    }

    fn record(pid: u32) -> Result<Process> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(signature) = signature(pid) {
                return Ok(Process {
                    pid,
                    signature,
                    launch_digest: String::new(),
                });
            }
            ensure!(Instant::now() < deadline, "no signature");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn stopping_a_service_also_stops_what_it_started() -> Result<()> {
        let state = tempfile::tempdir()?;
        // The leader ignores SIGTERM's default exit long enough to show its child is
        // signalled too: both must be gone, the child included.
        let mut leader = spawn_group("sleep 300 & wait")?;
        let process = record(leader.id())?;
        thread::sleep(Duration::from_millis(200));
        assert!(
            group_members(process.pid).len() >= 2,
            "the child shares the group"
        );
        stop_process(&process, state.path())?;
        let _ = leader.wait();
        assert!(
            group_members(process.pid).is_empty(),
            "no member of the group survives"
        );
        Ok(())
    }

    // macOS refuses to run a copied system binary, so this is Linux-only.
    #[cfg(target_os = "linux")]
    #[test]
    fn stop_finds_a_running_service_the_registry_does_not_record() -> Result<()> {
        let state = tempfile::tempdir()?;
        let state_path = state.path().canonicalize()?;
        fs::create_dir_all(state_path.join("artifacts/abc/bin"))?;
        fs::copy("/bin/sleep", state_path.join("artifacts/abc/bin/sleep"))?;
        let catalog: Catalog = serde_json::from_value(json!({
            "schemaVersion":1,"order":["svc"],
            "profile":{"schemaVersion":1,"name":"test","artifacts":{"svc":{
                "archive":"svc.tar.gz","sha256":"abc","bytes":1,
                "platform":{"os":"linux","architecture":"x86_64"},"sourceCommit":"x"}},
            "services":{"svc":{"artifact":"svc","role":"service","executable":"bin/sleep",
                "arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}},
            "readiness":{}
        }))?;
        let mut child = spawn_sleeper(&state_path.join("artifacts/abc/bin/sleep"))?;
        let pid = child.id();
        // The registry is empty, as after its file was lost.
        let report = stop_selected(&catalog, &state_path, &["svc".into()])?;
        assert_eq!(report["services"], json!(["svc"]));
        assert_eq!(report["stopped"], true);
        // Poll instead of waiting, so a regression fails in seconds, not minutes.
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait()?.is_none() {
            assert!(
                Instant::now() < deadline,
                "service {pid} is still running after stop"
            );
            thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    /// Two services run one artifact's executable, as in the update fixtures.
    #[cfg(target_os = "linux")]
    fn shared_artifact_catalog(state: &Path) -> Result<Catalog> {
        fs::create_dir_all(state.join("artifacts/abc/bin"))?;
        fs::copy("/bin/sleep", state.join("artifacts/abc/bin/sleep"))?;
        let service = json!({"artifact":"svc","role":"service","executable":"bin/sleep",
            "arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
        Ok(serde_json::from_value(json!({
            "schemaVersion":1,"order":["one","two"],
            "profile":{"schemaVersion":1,"name":"test","artifacts":{"svc":{
                "archive":"svc.tar.gz","sha256":"abc","bytes":1,
                "platform":{"os":"linux","architecture":"x86_64"},"sourceCommit":"x"}},
            "services":{"one":service,"two":service}},
            "readiness":{}
        }))?)
    }

    /// Starts a copied binary in its own process group. A parallel test's fork can hold
    /// the copy's write handle for a moment, which makes the exec fail as busy: retry.
    #[cfg(target_os = "linux")]
    fn spawn_sleeper(path: &Path) -> Result<std::process::Child> {
        let mut attempts = 0;
        loop {
            match Command::new(path).arg("300").process_group(0).spawn() {
                Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) && attempts < 50 => {
                    attempts += 1;
                    thread::sleep(Duration::from_millis(20));
                }
                other => return Ok(other?),
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn spawn_shared(state: &Path) -> Result<std::process::Child> {
        spawn_sleeper(&state.join("artifacts/abc/bin/sleep"))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_shared_artifact_process_is_reported_by_the_stopping_service_it_runs_as() -> Result<()> {
        let state = tempfile::tempdir()?;
        let state_path = state.path().canonicalize()?;
        fs::create_dir_all(state_path.join("artifacts/abc/bin"))?;
        fs::copy("/bin/sleep", state_path.join("artifacts/abc/bin/sleep"))?;
        let service = |seconds: &str| {
            json!({"artifact":"svc","role":"service","executable":"bin/sleep",
            "arguments":[seconds],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]})
        };
        let catalog: Catalog = serde_json::from_value(json!({
            "schemaVersion":1,"order":["two","one"],
            "profile":{"schemaVersion":1,"name":"test","artifacts":{"svc":{
                "archive":"svc.tar.gz","sha256":"abc","bytes":1,
                "platform":{"os":"linux","architecture":"x86_64"},"sourceCommit":"x"}},
            "services":{"one":service("301"),"two":service("302")}},
            "readiness":{}
        }))?;
        // Only "two" runs, unrecorded; "one" is swept first and must leave it to "two".
        let path = state_path.join("artifacts/abc/bin/sleep");
        let mut two = loop {
            match Command::new(&path).arg("302").process_group(0).spawn() {
                Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) => {
                    thread::sleep(Duration::from_millis(20))
                }
                other => break other?,
            }
        };
        let report = stop_selected(&catalog, &state_path, &["one".into(), "two".into()]);
        let gone = two.try_wait()?.is_some() || {
            thread::sleep(Duration::from_millis(200));
            two.try_wait()?.is_some()
        };
        let _ = two.kill();
        let _ = two.wait();
        assert!(gone, "the process is still running");
        assert_eq!(report?["services"], json!(["two"]));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_one_service_leaves_another_on_the_same_artifact_running() -> Result<()> {
        let state = tempfile::tempdir()?;
        let state_path = state.path().canonicalize()?;
        let catalog = shared_artifact_catalog(&state_path)?;
        let mut one = spawn_shared(&state_path)?;
        let mut two = spawn_shared(&state_path)?;
        let processes = BTreeMap::from([
            ("one".to_owned(), record(one.id())?),
            ("two".to_owned(), record(two.id())?),
        ]);
        write_json(&state_path.join("processes.json"), &processes)?;
        let report = stop_selected(&catalog, &state_path, &["one".into()]);
        let one_gone = one.try_wait()?.is_some();
        let two_alive = two.try_wait()?.is_none();
        let _ = two.kill();
        let _ = two.wait();
        let _ = one.kill();
        let _ = one.wait();
        let report = report?;
        assert!(one_gone, "the stopped service exited");
        assert!(two_alive, "the other service on the artifact still runs");
        assert_eq!(report["services"], json!(["one"]));
        assert_eq!(read(&state_path)?.keys().collect::<Vec<_>>(), ["two"]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unrecorded_process_that_could_be_another_services_is_left_and_named() -> Result<()> {
        let state = tempfile::tempdir()?;
        let state_path = state.path().canonicalize()?;
        let catalog = shared_artifact_catalog(&state_path)?;
        // Nothing is recorded and both look the same: the sweep cannot tell them apart.
        let mut one = spawn_shared(&state_path)?;
        let mut two = spawn_shared(&state_path)?;
        let report = stop_selected(&catalog, &state_path, &["one".into()]);
        let alive = (one.try_wait()?.is_none(), two.try_wait()?.is_none());
        let _ = one.kill();
        let _ = one.wait();
        let _ = two.kill();
        let _ = two.wait();
        let report = report?;
        assert_eq!(alive, (true, true));
        assert_eq!(report["stopped"], false);
        assert_eq!(report["skipped"].as_array().map(Vec::len), Some(2));
        Ok(())
    }

    #[test]
    fn a_failed_start_names_its_cause_and_what_it_stopped() {
        let cause = anyhow::anyhow!("native openshell-gateway exited; inspect private log");
        let launched = ["postgres".to_owned(), "identity".to_owned()];
        assert_eq!(
            failed_start(&cause, &launched, None).to_string(),
            "native openshell-gateway exited; inspect private log. Start failed, so it stopped \
             what it launched: postgres, identity"
        );
        let cleanup = anyhow::anyhow!("these native services did not stop: identity");
        assert_eq!(
            failed_start(&cause, &launched, Some(cleanup)).to_string(),
            "native openshell-gateway exited; inspect private log. Start failed, and its cleanup \
             was incomplete: these native services did not stop: identity"
        );
    }

    /// A service launched as identity is: the system Python runs the artifact's script,
    /// which starts the artifact's server in its own process group, as zitadel runs.
    #[cfg(target_os = "linux")]
    fn python_launched_catalog(state: &Path) -> Result<Catalog> {
        let bin = state.join("artifacts/abc/bin");
        fs::create_dir_all(&bin)?;
        fs::copy("/bin/sleep", bin.join("server"))?;
        // A parallel test's fork can hold the copy open for a moment: retry a busy exec.
        fs::write(
            bin.join("run.py"),
            "import errno, subprocess, sys, time\n\
             for _ in range(50):\n    \
                 try:\n        subprocess.Popen([sys.argv[1], '300'], start_new_session=True); break\n    \
                 except OSError as error:\n        \
                     if error.errno != errno.ETXTBSY: raise\n        time.sleep(0.02)\n\
             time.sleep(300)\n",
        )?;
        Ok(serde_json::from_value(json!({
            "schemaVersion":1,"order":["identity"],
            "profile":{"schemaVersion":1,"name":"test","artifacts":{"zitadel":{
                "archive":"zitadel.tar.gz","sha256":"abc","bytes":1,
                "platform":{"os":"linux","architecture":"x86_64"},"sourceCommit":"x"}},
            "services":{"identity":{"artifact":"zitadel","role":"service","executable":"bin/run.py",
                "interpreter":"python3","arguments":["{artifact}/bin/server"],"ports":{},
                "stateDirectories":[],"environment":{},"inheritEnvironment":[]}}},
            "readiness":{}
        }))?)
    }

    /// Starts the Python launcher in its own process group and waits for its server.
    #[cfg(target_os = "linux")]
    fn spawn_python_launched(state: &Path) -> Result<(std::process::Child, u32)> {
        let bin = state.join("artifacts/abc/bin");
        let launcher = Command::new("python3")
            .arg(bin.join("run.py"))
            .arg(bin.join("server"))
            .process_group(0)
            .spawn()?;
        let server = bin.join("server");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some((pid, _)) = process_table()
                .into_iter()
                .find(|(pid, _)| executable(*pid).as_deref() == Some(server.as_path()))
            {
                return Ok((launcher, pid));
            }
            ensure!(Instant::now() < deadline, "the launcher started no server");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(target_os = "linux")]
    fn running(pid: u32) -> bool {
        process_table().iter().any(|(other, _)| *other == pid)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_finds_a_python_launched_service_and_its_server_the_registry_does_not_record()
    -> Result<()> {
        let state = tempfile::tempdir()?;
        let state_path = state.path().canonicalize()?;
        let catalog = python_launched_catalog(&state_path)?;
        let (mut launcher, server) = spawn_python_launched(&state_path)?;
        // Another Python program runs too, and is no service's: it must keep running.
        let mut unrelated = Command::new("python3")
            .args(["-c", "import time; time.sleep(300)"])
            .process_group(0)
            .spawn()?;
        let report = stop_selected(&catalog, &state_path, &["identity".into()]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while launcher.try_wait()?.is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        let launcher_gone = launcher.try_wait()?.is_some();
        let server_gone = !running(server);
        let unrelated_alive = unrelated.try_wait()?.is_none();
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        let _ = launcher.kill();
        let _ = launcher.wait();
        unsafe { libc::kill(server as i32, libc::SIGKILL) };
        let report = report?;
        assert!(launcher_gone, "the Python launcher is still running");
        assert!(server_gone, "the launcher's server is still running");
        assert!(unrelated_alive, "an unrelated Python program was stopped");
        assert_eq!(report["services"], json!(["identity"]));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_leaves_an_artifact_process_another_program_leads() -> Result<()> {
        let state = tempfile::tempdir()?;
        let state_path = state.path().canonicalize()?;
        let catalog = python_launched_catalog(&state_path)?;
        // Another program runs the artifact's binary in its own process group, as one
        // service runs a client from another's artifact: it is not this service's.
        let server = state_path.join("artifacts/abc/bin/server");
        let mut leader = Command::new("sh")
            .args(["-c", &format!("{} 300 & wait", server.display())])
            .process_group(0)
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let child = loop {
            if let Some((pid, _)) = process_table()
                .into_iter()
                .find(|(pid, _)| executable(*pid).as_deref() == Some(server.as_path()))
            {
                break pid;
            }
            ensure!(Instant::now() < deadline, "the program started no server");
            thread::sleep(Duration::from_millis(20));
        };
        let report = stop_selected(&catalog, &state_path, &["identity".into()]);
        let alive = running(child);
        unsafe { libc::kill(-(leader.id() as i32), libc::SIGKILL) };
        let _ = leader.wait();
        assert!(alive, "a process another program leads was stopped");
        assert_eq!(report?["stopped"], false);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_finds_a_server_its_launcher_left_behind() -> Result<()> {
        let state = tempfile::tempdir()?;
        let state_path = state.path().canonicalize()?;
        let catalog = python_launched_catalog(&state_path)?;
        let (mut launcher, server) = spawn_python_launched(&state_path)?;
        // The launcher dies alone, so its server runs on without it.
        launcher.kill()?;
        launcher.wait()?;
        ensure!(running(server), "the server should outlive its launcher");
        let report = stop_selected(&catalog, &state_path, &["identity".into()]);
        let server_gone = !running(server);
        unsafe { libc::kill(server as i32, libc::SIGKILL) };
        assert!(server_gone, "the server left behind is still running");
        assert_eq!(report?["services"], json!(["identity"]));
        Ok(())
    }

    // macOS refuses to run a copied system binary, so the owned orphan is Linux-only.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_orphan_inside_the_installation_is_stopped_after_its_leader_died() -> Result<()> {
        let state = tempfile::tempdir()?;
        let sleeper = state.path().join("sleep");
        fs::copy("/bin/sleep", &sleeper)?;
        let mut leader = spawn_group(&format!(
            "{} 300 & sleep 300 & sleep 1; exit 0",
            sleeper.display()
        ))?;
        let process = record(leader.id())?;
        let _ = leader.wait();
        thread::sleep(Duration::from_millis(200));
        let survivors = group_members(process.pid);
        assert_eq!(survivors.len(), 2, "both children outlive the leader");
        stop_process(&process, state.path())?;
        let left = group_members(process.pid);
        // The installation's own process is gone; the system one is not ours to stop.
        assert_eq!(
            left.len(),
            1,
            "only the process outside the installation remains"
        );
        assert!(!owned(left[0], state.path()));
        unsafe { libc::kill(left[0] as i32, libc::SIGKILL) };
        Ok(())
    }

    #[test]
    fn a_process_whose_interpreter_was_upgraded_is_still_the_recorded_one() {
        let start = "linux:4f4d62e0-f187-4285-829a-617447c324b1:669812";
        let recorded = format!("{start}|/usr/bin/python3.12");
        let replaced = Path::new("/usr/bin/python3.12 (deleted)");
        assert!(same_process(&recorded, start, replaced));
        // Another process, or another executable, is not.
        assert!(!same_process(
            &recorded,
            "linux:4f4d62e0-f187-4285-829a-617447c324b1:1",
            replaced
        ));
        assert!(!same_process(
            &recorded,
            start,
            Path::new("/usr/bin/python3.13 (deleted)")
        ));
        assert!(!same_process(
            &recorded,
            start,
            Path::new("/usr/bin/python3.12")
        ));
    }
}

#[cfg(test)]
mod initializer_tests;
