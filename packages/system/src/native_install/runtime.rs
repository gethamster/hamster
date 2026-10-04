use super::*;
use std::{
    net::{SocketAddr, TcpStream},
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
fn signature(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart=", "-o", "command="])
        .output()
        .ok()?;
    let line = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && line.trim().len() > 24).then(|| line.trim().into())
}
fn alive(p: &Process) -> bool {
    signature(p.pid).is_some_and(|actual| actual == p.signature)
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
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .ok()
            .and_then(|c| c.get(url).send().ok())
            .is_some_and(|r| r.status().is_success())
    } else {
        false
    }
}
fn initialize(catalog: &Catalog, state: &Path, name: &str) -> Result<()> {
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
        let mut command = native_profile::launch::command(&profile, &init.service, state)?;
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(state.join(format!("{}-initialize.log", init.service)))?;
        let status = command
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .status()?;
        ensure!(
            status.success(),
            "native {} initialization failed; inspect private log",
            init.service
        );
    }
    Ok(())
}
pub(super) fn start(catalog: &Catalog, state: &Path) -> Result<Value> {
    let mut processes = read(state)?;
    for name in &catalog.order {
        initialize(catalog, state, name)?;
        // Revalidate immutable bytes even when a service is already running.
        let mut command = native_profile::launch::command(&catalog.profile, name, state)?;
        use sha2::{Digest, Sha256};
        let launch_digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&catalog.profile.services[name])?)
        );
        if let Some(previous) = processes.get(name)
            && alive(previous)
            && previous.launch_digest != launch_digest
        {
            stop_process(previous)?;
        }
        if !processes.get(name).is_some_and(alive) {
            for port in catalog.profile.services[name].ports.values() {
                let listener =
                    std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], *port)))
                        .with_context(|| {
                            format!("native {name} listening port is already occupied")
                        })?;
                drop(listener);
            }
            let log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(state.join(format!("{name}.log")))?;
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
            let deadline = Instant::now() + Duration::from_secs(5);
            let service = &catalog.profile.services[name];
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
            let identity = loop {
                ensure!(
                    child.try_wait()?.is_none(),
                    "native {name} exited during startup; inspect private log"
                );
                if let Some(value) = signature(pid)
                    && value.contains(expected.to_string_lossy().as_ref())
                {
                    break value;
                }
                ensure!(
                    Instant::now() < deadline,
                    "cannot record native process identity"
                );
                thread::sleep(Duration::from_millis(50));
            };
            processes.insert(
                name.clone(),
                Process {
                    pid,
                    signature: identity,
                    launch_digest,
                },
            );
            write_json(&state.join("processes.json"), &processes)?;
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready(name, catalog) {
            ensure!(
                processes.get(name).is_some_and(alive),
                "native {name} exited; inspect private log"
            );
            ensure!(
                Instant::now() < deadline,
                "native {name} did not become ready; inspect private log"
            );
            thread::sleep(Duration::from_millis(200));
        }
    }
    status(catalog, state)
}
pub(super) fn status(catalog: &Catalog, state: &Path) -> Result<Value> {
    let processes = read(state)?;
    let mut services = BTreeMap::new();
    let mut healthy = true;
    for name in &catalog.order {
        let running = processes.get(name).is_some_and(alive);
        let ready = running && ready(name, catalog);
        healthy &= ready;
        services.insert(name, json!({"running":running,"ready":ready}));
    }
    Ok(
        json!({"profile":"native","completeSystem":catalog.complete_system,"ready":healthy,"services":services,"state":state}),
    )
}
pub(super) fn stop(catalog: &Catalog, state: &Path) -> Result<Value> {
    let mut processes = read(state)?;
    for name in catalog.order.iter().rev() {
        if let Some(process) = processes.get(name)
            && alive(process)
        {
            stop_process(process)?;
        }
        processes.remove(name);
        write_json(&state.join("processes.json"), &processes)?;
    }
    Ok(json!({"profile":"native","stopped":true}))
}

fn stop_process(process: &Process) -> Result<()> {
    if !alive(process) {
        return Ok(());
    }
    ensure!(
        unsafe { libc::kill(process.pid as i32, libc::SIGTERM) } == 0,
        "cannot stop owned native service"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(process) {
        ensure!(
            Instant::now() < deadline,
            "native service is still stopping"
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
