//! Install and operate the two host applications from verified release resources.
use super::PreparedInstall;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, IsTerminal, Write},
    net::{SocketAddr, TcpListener},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

type Environment = BTreeMap<String, String>;
#[derive(Serialize, Deserialize)]
struct Runtime {
    organization_id: String,
    studio_url: String,
    native_url: String,
    postgres_name: String,
    postgres_image: String,
    #[serde(default)]
    native_deployment_id: String,
    studio_env: Environment,
    native_env: Environment,
    #[serde(default)]
    processes: BTreeMap<String, Process>,
}
#[derive(Serialize, Deserialize)]
struct Process {
    pid: u32,
    started: String,
    executable: String,
}

fn directory(p: &PreparedInstall) -> PathBuf {
    p.options.state.join("apps")
}
fn runtime_path(p: &PreparedInstall) -> PathBuf {
    directory(p).join("runtime.json")
}
fn read(p: &PreparedInstall) -> Result<Runtime> {
    let metadata = fs::symlink_metadata(runtime_path(p))?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "application runtime configuration must be a private regular file"
    );
    Ok(serde_json::from_slice(&fs::read(runtime_path(p))?)?)
}
fn write(p: &PreparedInstall, r: &Runtime) -> Result<()> {
    private_json(&runtime_path(p), &serde_json::to_value(r)?)
}
fn private_json(path: &Path, value: &Value) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    Ok(())
}
fn private_directory(path: &Path) -> Result<()> {
    if path.exists() || path.is_symlink() {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "application state must not follow symlinks"
        );
    } else {
        fs::create_dir(path)?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
fn application_environment(command: &mut Command, values: &Environment) {
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|key| {
            key.starts_with("FOUNDRY_")
                || key.starts_with("ADAM_")
                || key.starts_with("SYSTEM_AGENT_")
                || key == "SYSTEM_OBSERVATION_SPOOL"
                || key == "OPENAI_API_KEY"
        }) {
            command.env_remove(key);
        }
    }
    command.envs(values);
}
pub(crate) fn input(p: &PreparedInstall) -> Result<Environment> {
    let mut values: Environment = if let Some(path) = &p.options.config {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
            "installation configuration must be a private regular file (0600)"
        );
        ensure!(
            metadata.len() <= 64 * 1024,
            "installation configuration is too large"
        );
        serde_json::from_slice(&fs::read(path)?).context("installation configuration must be a JSON object of environment setting names and string values")?
    } else {
        Environment::new()
    };
    for key in [
        "FOUNDRY_GOOGLE_CLIENT_ID",
        "FOUNDRY_GOOGLE_CLIENT_SECRET",
        "FOUNDRY_BOOTSTRAP_SUBJECT",
        "SYSTEM_AGENT_CHATGPT_ACCESS_FILE",
        "OPENAI_API_KEY",
    ] {
        if !values.contains_key(key)
            && let Ok(value) = std::env::var(key)
        {
            values.insert(key.into(), value);
        }
    }
    Ok(values)
}
fn required(values: &mut Environment, key: &str, label: &str, secret: bool) -> Result<String> {
    if values.get(key).is_none_or(|v| v.trim().is_empty()) {
        ensure!(
            io::stdin().is_terminal(),
            "configure {key} in a private --config JSON file or environment before installing"
        );
        eprint!("{label}: ");
        io::stderr().flush()?;
        if secret {
            ensure!(
                Command::new("stty").arg("-echo").status()?.success(),
                "cannot hide credential input"
            );
        }
        let mut value = String::new();
        let result = io::stdin().read_line(&mut value);
        if secret {
            let _ = Command::new("stty").arg("echo").status();
            eprintln!();
        }
        result?;
        values.insert(key.into(), value.trim().into());
    }
    let value = values.get(key).cloned().unwrap_or_default();
    ensure!(
        !value.trim().is_empty() && !value.chars().any(char::is_control),
        "{key} must be nonempty and contain no control characters"
    );
    Ok(value)
}
fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
fn base(p: &PreparedInstall) -> Result<u16> {
    (if p.options.scope == "foundry" {
        17300u16
    } else {
        17400u16
    })
    .checked_add(p.options.port_offset)
    .context("installation port offset exceeds available ports")
}
fn port(base: u16, offset: u16) -> Result<u16> {
    base.checked_add(offset)
        .context("installation port offset exceeds available ports")
}
fn origin(base: u16, offset: u16) -> Result<String> {
    Ok(format!("http://127.0.0.1:{}", port(base, offset)?))
}

pub fn configure(p: &PreparedInstall) -> Result<()> {
    configure_environment(p, false)
}

/// Reuse application-owned auth, organization and session configuration for native services.
/// This prepares environment files only; PostgreSQL and application lifecycle stay with the caller.
pub fn configure_native(p: &PreparedInstall) -> Result<Value> {
    configure_environment(p, true)?;
    let runtime = read(p)?;
    let postgres: Value =
        serde_json::from_slice(&fs::read(directory(p).join("postgres-env.json"))?)?;
    Ok(
        json!({"studio":runtime.studio_env,"agent":runtime.native_env,"postgres":postgres,
        "organizationId":runtime.organization_id,"studioUrl":runtime.studio_url}),
    )
}

fn configure_environment(p: &PreparedInstall, native: bool) -> Result<()> {
    if runtime_path(p).exists() {
        let mut runtime = read(p)?;
        if super::container::enabled(p) {
            ensure!(
                runtime.processes.values().all(|process| !alive(process)),
                "stop the recorded host applications before changing composition"
            );
        }
        let previous = serde_json::to_value(&runtime)?;
        refresh(p, &mut runtime, native)?;
        if previous != serde_json::to_value(&runtime)? {
            write(p, &runtime)?;
        }
        if super::container::enabled(p) {
            super::container::configure(p, &runtime.studio_env, &runtime.native_env)?;
        }
        return Ok(());
    }
    let mut values = input(p)?;
    let google_id = required(
        &mut values,
        "FOUNDRY_GOOGLE_CLIENT_ID",
        "Google OAuth client ID",
        false,
    )?;
    let google_secret = required(
        &mut values,
        "FOUNDRY_GOOGLE_CLIENT_SECRET",
        "Google OAuth client secret",
        true,
    )?;
    let subject = required(
        &mut values,
        "FOUNDRY_BOOTSTRAP_SUBJECT",
        "Workspace administrator Google subject ID",
        false,
    )?;
    let execution = &p.manifest["applications"]["agent"][&p.options.scope]["execution"];
    let model_key = if execution["modelProvider"] == "chatgpt" {
        "SYSTEM_AGENT_CHATGPT_ACCESS_FILE"
    } else {
        "OPENAI_API_KEY"
    };
    let model = required(
        &mut values,
        model_key,
        if model_key.ends_with("FILE") {
            "ChatGPT access-only credential file (absolute path)"
        } else {
            "OpenAI API key"
        },
        !model_key.ends_with("FILE"),
    )?;
    if model_key.ends_with("FILE") {
        let file = Path::new(&model);
        let metadata = fs::symlink_metadata(file)?;
        ensure!(
            file.is_absolute() && metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
            "ChatGPT owner access must be an explicit private regular file outside the installation"
        );
        ensure!(
            !file.canonicalize()?.starts_with(&p.options.state),
            "ChatGPT credential owner must remain outside installation state"
        );
    }
    let base = base(p)?;
    let studio_url = values
        .get("FOUNDRY_PUBLIC_ORIGIN")
        .cloned()
        .unwrap_or(origin(base, 10)?);
    let native_url = origin(base, 16)?;
    let org = Uuid::new_v4().to_string();
    let revision = p.manifest["applications"]["agent"][&p.options.scope]["sourceRevision"]
        .as_str()
        .context("release is missing native application revision")?;
    let route = json!({org.clone():{"tenantId":org,"projectId":"system","runtimeUrl":format!("{native_url}/"),"applicationId":"system-agent","revision":revision}}).to_string();
    let credentials: Value =
        serde_json::from_slice(&fs::read(p.options.state.join("credentials.json"))?)?;
    let password = secret();
    let service_secret = secret();
    let mut project_credentials = project_credentials(&p.options.scope, &org, &credentials)?;
    repository_paths(p, &mut project_credentials, native);
    let mut studio_env = Environment::from([
        (
            "DATABASE_URL".into(),
            format!(
                "postgres://system:{password}@127.0.0.1:{}/studio",
                port(base, 13)?
            ),
        ),
        (
            "FOUNDRY_BIND".into(),
            format!("127.0.0.1:{}", port(base, 10)?),
        ),
        ("FOUNDRY_PUBLIC_ORIGIN".into(), studio_url.clone()),
        (
            "FOUNDRY_WEB_DIR".into(),
            p.studio_root.join("web").to_string_lossy().into_owned(),
        ),
        ("FOUNDRY_INSTALLATION".into(), p.options.scope.clone()),
        ("FOUNDRY_GOOGLE_CLIENT_ID".into(), google_id),
        ("FOUNDRY_GOOGLE_CLIENT_SECRET".into(), google_secret),
        ("FOUNDRY_BOOTSTRAP_SUBJECT".into(), subject),
        ("FOUNDRY_BOOTSTRAP_ORGANIZATION_ID".into(), org.clone()),
        ("FOUNDRY_ADAM_URL".into(), format!("{}/", origin(base, 0)?)),
        ("FOUNDRY_ADAM_SERVICE_SECRET".into(), service_secret.clone()),
        (
            "FOUNDRY_ADAM_SERVICE_AUDIENCE".into(),
            "adam-foundry".into(),
        ),
        ("FOUNDRY_HORDE_URL".into(), format!("{}/", origin(base, 2)?)),
        (
            "FOUNDRY_RELEASES_URL".into(),
            format!("{}/", origin(base, 3)?),
        ),
        (
            "FOUNDRY_SIGNALS_URL".into(),
            format!("{}/", origin(base, 4)?),
        ),
        (
            "FOUNDRY_BACKEND_CREDENTIALS_JSON".into(),
            project_credentials.to_string(),
        ),
        (
            "FOUNDRY_ACCEPTANCE_KEY".into(),
            credentials["acceptance"]
                .as_str()
                .context("core acceptance key unavailable")?
                .into(),
        ),
        ("FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(), route.clone()),
    ]);
    // Explicit existing Studio smoke mode is limited by Studio itself to loopback.
    // It is useful for isolated qualification and is never generated by installation.
    if let Some(token) = values.get("FOUNDRY_SMOKE_TOKEN") {
        studio_env.insert("FOUNDRY_SMOKE_TOKEN".into(), token.clone());
    }
    let native_state = directory(p).join("native");
    let mut native_env = Environment::from([
        (
            "SYSTEM_AGENT_STATE_DIR".into(),
            native_state.to_string_lossy().into_owned(),
        ),
        ("SYSTEM_AGENT_INTERNAL_SECRET".into(), secret()),
        (
            "SYSTEM_OBSERVATION_SPOOL".into(),
            directory(p)
                .join("observations")
                .to_string_lossy()
                .into_owned(),
        ),
        ("ADAM_OAUTH_SECRET".into(), secret()),
        ("ADAM_LOCAL_MODE".into(), "loopback-compose".into()),
        ("ADAM_PUBLIC_URL".into(), native_url.clone()),
        ("ADAM_FOUNDRY_TOOLS_URL".into(), studio_url.clone()),
        ("ADAM_FOUNDRY_SERVICE_SECRET".into(), service_secret),
        (
            "ADAM_FOUNDRY_SERVICE_AUDIENCE".into(),
            "adam-foundry".into(),
        ),
        ("ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(), route),
        (model_key.into(), model),
    ]);
    if let Some(value) = values.get("SYSTEM_AGENT_NATIVE_BUDGETS") {
        ensure!(
            matches!(value.as_str(), "0" | "1"),
            "SYSTEM_AGENT_NATIVE_BUDGETS must be 0 or 1"
        );
        native_env.insert("SYSTEM_AGENT_NATIVE_BUDGETS".into(), value.clone());
    }
    private_directory(&directory(p))?;
    private_directory(&native_state)?;
    private_directory(&directory(p).join("observations"))?;
    let name = format!(
        "system-{}-{}-studio-postgres",
        p.options.scope, p.options.port_offset
    );
    let image = if native {
        String::new()
    } else {
        postgres_image(p)?
    };
    private_json(
        &directory(p).join("postgres-env.json"),
        &json!({"POSTGRES_USER":"system","POSTGRES_DB":"studio","POSTGRES_PASSWORD":password}),
    )?;
    write(
        p,
        &Runtime {
            organization_id: org,
            studio_url,
            native_url,
            postgres_name: name,
            postgres_image: image,
            native_deployment_id: deployment_id(p)?.to_owned(),
            studio_env,
            native_env,
            processes: BTreeMap::new(),
        },
    )?;
    if super::container::enabled(p) {
        super::container::configure(p, &read(p)?.studio_env, &read(p)?.native_env)?;
    }
    Ok(())
}
fn deployment_id(p: &PreparedInstall) -> Result<&str> {
    p.manifest["applications"]["agent"][&p.options.scope]["nativeDeploymentId"]
        .as_str()
        .context("release is missing native deployment identity")
}
fn postgres_image(p: &PreparedInstall) -> Result<String> {
    let group = if super::container::enabled(p) {
        "core"
    } else {
        "workspace"
    };
    let image = p.manifest["images"][format!("{}/{group}/postgres", p.options.scope)]["imageId"]
        .as_str()
        .context("distribution does not contain a verified Studio PostgreSQL image ID")?;
    ensure!(
        image
            .strip_prefix("sha256:")
            .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid Studio PostgreSQL image ID"
    );
    Ok(image.into())
}
fn refresh(p: &PreparedInstall, r: &mut Runtime, native: bool) -> Result<()> {
    let values = input(p)?;
    let selected = deployment_id(p)?;
    if r.native_deployment_id.is_empty()
        && let Some(process) = r.processes.get("native")
    {
        let manifest = Path::new(&process.executable)
            .parent()
            .and_then(Path::parent)
            .context("invalid installed native path")?
            .join("manifest.json");
        let manifest: Value = serde_json::from_slice(&fs::read(manifest)?)?;
        r.native_deployment_id = manifest["artifacts"]["nativeDeploymentId"]
            .as_str()
            .context("installed native deployment identity unavailable")?
            .into();
    }
    if !r.native_deployment_id.is_empty() && r.native_deployment_id != selected {
        let explicit = values.get("ADAM_COMPATIBLE_DEPLOYMENTS_JSON").or_else(|| r.native_env.get("ADAM_COMPATIBLE_DEPLOYMENTS_JSON")).context("native deployment changed; supply the explicit ADAM_COMPATIBLE_DEPLOYMENTS_JSON compatibility list for retained sessions")?;
        let allowed: Vec<String> = serde_json::from_str(explicit)
            .context("native compatibility must be an array of deployment identities")?;
        ensure!(
            allowed.len() <= 32
                && allowed.contains(&r.native_deployment_id)
                && allowed
                    .iter()
                    .all(|v| v.starts_with("build:") && !v.contains('*')),
            "explicit compatibility must include the previous native deployment identity"
        );
        r.native_env
            .insert("ADAM_COMPATIBLE_DEPLOYMENTS_JSON".into(), explicit.clone());
    }
    let revision = p.manifest["applications"]["agent"][&p.options.scope]["sourceRevision"]
        .as_str()
        .context("native application revision unavailable")?;
    let route: Value =
        serde_json::from_str(&r.native_env["ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON"])?;
    ensure!(
        route[&r.organization_id]["revision"] == revision,
        "native authored application revision changed; migrate retained conversation ownership explicitly before installation"
    );
    if let Some(value) = values.get("SYSTEM_AGENT_NATIVE_BUDGETS") {
        ensure!(
            matches!(value.as_str(), "0" | "1"),
            "SYSTEM_AGENT_NATIVE_BUDGETS must be 0 or 1"
        );
        r.native_env
            .insert("SYSTEM_AGENT_NATIVE_BUDGETS".into(), value.clone());
    }
    let mut credentials: Value =
        serde_json::from_str(&r.studio_env["FOUNDRY_BACKEND_CREDENTIALS_JSON"])?;
    repository_paths(p, &mut credentials, native);
    r.studio_env.insert(
        "FOUNDRY_BACKEND_CREDENTIALS_JSON".into(),
        credentials.to_string(),
    );
    r.native_deployment_id = selected.into();
    if !native {
        r.postgres_image = postgres_image(p)?;
    }
    r.studio_env.insert(
        "FOUNDRY_WEB_DIR".into(),
        p.studio_root.join("web").to_string_lossy().into_owned(),
    );
    Ok(())
}
fn repository_paths(p: &PreparedInstall, credentials: &mut Value, native: bool) {
    for (slug, project) in canonical_projects(&p.options.scope) {
        let legacy = format!("/workspace/{slug}");
        if let Some(grant) = credentials.get_mut(*project).and_then(Value::as_object_mut)
            && grant
                .get("repo")
                .is_none_or(|repo| repo.is_null() || (native && repo.as_str() == Some(&legacy)))
        {
            let path = if native {
                p.options
                    .state
                    .join("workspaces")
                    .join(slug)
                    .to_string_lossy()
                    .into_owned()
            } else {
                legacy
            };
            grant.insert("repo".into(), json!(path));
        }
    }
}
fn canonical_projects(scope: &str) -> &'static [(&'static str, &'static str)] {
    if scope == "foundry" {
        &[("system", "cf138992-6bec-59f7-bbe8-8218a9ed3312")]
    } else {
        &[
            ("hello", "4799c098-902d-5c45-b4b2-c92b1e283c8d"),
            ("calculator", "cab20146-a0c4-5e58-9287-f89a94366a5a"),
            ("notes", "89f7f1f2-e3d8-5800-a328-92ec7cf68673"),
        ]
    }
}
fn project_credentials(scope: &str, org: &str, core: &Value) -> Result<Value> {
    let projects = canonical_projects(scope);
    let mut result = serde_json::Map::new();
    for (slug, uuid) in projects {
        result.insert((*uuid).into(),json!({"organizationId":org,"tenantId":scope,"repo":format!("/workspace/{slug}"),"hordeToken":core["bridge"][slug].as_str().context("core project token unavailable")?,"releasesToken":core["release"],"signalsToken":core["signals"]}));
    }
    Ok(Value::Object(result))
}

fn docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker").args(args).output()?;
    ensure!(
        output.status.success(),
        "application infrastructure operation failed; inspect installation logs"
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}
fn ownership(p: &PreparedInstall) -> String {
    p.options.state.to_string_lossy().into_owned()
}
fn postgres(p: &PreparedInstall, r: &Runtime) -> Result<()> {
    let exists = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{index .Config.Labels \"hamster.system.install-state\"}}",
            &r.postgres_name,
        ])
        .output()?;
    if exists.status.success() {
        ensure!(
            String::from_utf8(exists.stdout)?.trim() == ownership(p),
            "Studio PostgreSQL container belongs to another installation"
        );
        docker(&["start", &r.postgres_name])?;
    } else {
        let env: Environment =
            serde_json::from_slice(&fs::read(directory(p).join("postgres-env.json"))?)?;
        let mut text = String::new();
        for (k, v) in env {
            text.push_str(&format!("{k}={v}\n"));
        }
        let env_path = directory(p).join("postgres.env");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&env_path)?;
        f.write_all(text.as_bytes())?;
        fs::create_dir_all(directory(p).join("postgres"))?;
        let bind = format!("127.0.0.1:{}:5432", port(base(p)?, 13)?);
        let volume = format!(
            "{}:/var/lib/postgresql",
            directory(p).join("postgres").display()
        );
        let label = format!("hamster.system.install-state={}", ownership(p));
        docker(&[
            "run",
            "--pull=never",
            "-d",
            "--name",
            &r.postgres_name,
            "--restart",
            "unless-stopped",
            "--label",
            &label,
            "--env-file",
            env_path.to_str().context("invalid state path")?,
            "-p",
            &bind,
            "-v",
            &volume,
            &r.postgres_image,
        ])?;
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if Command::new("docker")
            .args([
                "exec",
                &r.postgres_name,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "system",
                "-d",
                "studio",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Studio PostgreSQL did not become ready"
        );
        thread::sleep(Duration::from_millis(500));
    }
}
fn process_signature(pid: u32) -> Option<(String, String)> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart=", "-o", "command="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8(output.stdout).ok()?;
    let trimmed = line.trim();
    if trimmed.len() < 25 {
        return None;
    }
    Some((trimmed[..24].into(), trimmed[24..].trim().into()))
}
fn alive(process: &Process) -> bool {
    process_signature(process.pid).is_some_and(|(started, command)| {
        started == process.started
            && (command == process.executable
                || command.starts_with(&format!("{} ", process.executable)))
    })
}
fn stop_owned(process: &Process) -> Result<()> {
    if !alive(process) {
        return Ok(());
    }
    unsafe {
        ensure!(
            libc::kill(process.pid as i32, libc::SIGTERM) == 0,
            "cannot stop owned application process"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(process) {
        ensure!(
            Instant::now() < deadline,
            "owned application is still stopping; retry installation shortly"
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
fn launch(
    p: &PreparedInstall,
    r: &mut Runtime,
    name: &str,
    mut cmd: Command,
    executable: &Path,
) -> Result<()> {
    if let Some(process) = r.processes.get(name)
        && alive(process)
    {
        if Path::new(&process.executable) == executable {
            return Ok(());
        }
        stop_owned(process)?;
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(directory(p).join(format!("{name}.log")))?;
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .current_dir(directory(p));
    // A CLI exit does not terminate the installation's application sessions.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("cannot start {name}"))?;
    let pid = child.id();
    let expected = executable.to_string_lossy().into_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    let started = loop {
        if let Some((started, command)) = process_signature(pid)
            && (command == expected || command.starts_with(&format!("{expected} ")))
        {
            break started;
        }
        ensure!(
            Instant::now() < deadline,
            "{name} failed to start; inspect its installation log"
        );
        thread::sleep(Duration::from_millis(100));
    };
    r.processes.insert(
        name.into(),
        Process {
            pid,
            started,
            executable: expected,
        },
    );
    write(p, r)
}
fn ready(url: &str, path: &str) -> Result<()> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if client
            .get(format!("{url}{path}"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "application did not become ready; inspect installation logs"
        );
        thread::sleep(Duration::from_millis(300));
    }
}
pub fn start(p: &PreparedInstall) -> Result<Value> {
    let mut r = read(p)?;
    if super::container::enabled(p) {
        ready(&r.studio_url, "/healthz")?;
        ready(&r.native_url, "/")?;
        return status(p);
    }
    let base = base(p)?;
    for (name, offset) in [("studio", 10), ("native", 16)] {
        if !r.processes.get(name).is_some_and(alive) {
            ensure!(
                TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port(base, offset)?))).is_ok(),
                "{name} port is occupied by another installation; choose --port-offset or stop its owner explicitly"
            );
        }
    }
    postgres(p, &r)?;
    let executable = p.studio_root.join("bin/foundry");
    let mut cmd = Command::new(&executable);
    application_environment(&mut cmd, &r.studio_env);
    launch(p, &mut r, "studio", cmd, &executable)?;
    ready(&r.studio_url, "/healthz")?;
    let executable = p.agent_root.join("bin/system-agent");
    let mut cmd = Command::new("python3");
    cmd.arg(p.agent_root.join("bin/native_package.py"))
        .args(["launch", "--package"])
        .arg(&p.agent_root)
        .args([
            "--",
            "--host",
            "127.0.0.1",
            "--port",
            &port(base, 16)?.to_string(),
        ]);
    application_environment(&mut cmd, &r.native_env);
    launch(p, &mut r, "native", cmd, &executable)?;
    ready(&r.native_url, "/")?;
    status(p)
}
pub fn status(p: &PreparedInstall) -> Result<Value> {
    let r = read(p)?;
    if super::container::enabled(p) {
        return super::container::status(&r.studio_url, &r.native_url, &r.organization_id);
    }
    let studio = r.processes.get("studio").is_some_and(alive);
    let native = r.processes.get("native").is_some_and(alive);
    Ok(
        json!({"studioUrl":r.studio_url,"organizationId":r.organization_id,"studioRunning":studio,"nativeRunning":native,"ready":studio&&native}),
    )
}
pub fn stop(p: &PreparedInstall) -> Result<Value> {
    if super::container::enabled(p) {
        return Ok(json!({"managedBy":"compose"}));
    }
    let mut r = read(p)?;
    for process in r.processes.values() {
        stop_owned(process)?;
    }
    r.processes.clear();
    write(p, &r)?;
    let exists = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{index .Config.Labels \"hamster.system.install-state\"}}",
            &r.postgres_name,
        ])
        .output()?;
    if exists.status.success() {
        ensure!(
            String::from_utf8(exists.stdout)?.trim() == ownership(p),
            "Studio PostgreSQL container belongs to another installation"
        );
        docker(&["stop", &r.postgres_name])?;
    }
    status(p)
}

#[cfg(test)]
#[path = "apps_tests.rs"]
mod tests;
