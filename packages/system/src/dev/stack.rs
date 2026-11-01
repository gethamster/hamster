//! The complete local stack: Studio, Chief's team workspace and thread minions
//! in OpenShell sandboxes (ADR 0005/0006), supervised in one terminal.
use super::{
    build::{self, Artifacts},
    gateway,
    layout::{GATEWAY, Layout, ports},
    leftovers, login, secrets,
    secrets::Secrets,
    services::{self, listening},
    supervise::{self, Supervisor, stopping},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

const MODEL: &str = "claude-sonnet-5";

/// A child environment holding only what the process needs, never the
/// developer's credentials (such as ANTHROPIC_API_KEY or cloud tokens).
fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    for key in [
        "PATH", "HOME", "TMPDIR", "USER", "LANG", "RUST_LOG", "SDKROOT",
    ] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

fn check_ports() -> Result<()> {
    for (what, port) in ports::ALL {
        let ours = match port {
            ports::POSTGRES => services::running(services::POSTGRES),
            ports::RUSTFS => services::running(services::RUSTFS),
            _ => false,
        };
        if !ours && listening(port) {
            bail!(
                "port {port} ({what}) is already in use; is `cargo dev` already running? Check with `lsof -nP -iTCP:{port}`"
            );
        }
    }
    Ok(())
}

fn wait_for(
    supervisor: &mut Supervisor,
    name: &str,
    mut ready: impl FnMut() -> bool,
) -> Result<()> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(180) {
        if stopping() {
            bail!("stopped");
        }
        if !supervisor.alive(name) {
            bail!("{name} exited during startup; see its log above");
        }
        if ready() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(500));
    }
    bail!("{name} did not become ready within three minutes")
}

/// Studio refuses a database migrated before the squashed baseline (ADR 0008); local
/// data from then has no upgrade path, so name the command that starts fresh.
fn explain_studio_exit(layout: &Layout, error: anyhow::Error) -> anyhow::Error {
    let log = fs::read_to_string(layout.path("logs/studio.log")).unwrap_or_default();
    if log.contains("predate the Studio baseline") {
        return anyhow::anyhow!(
            "the local database predates Studio's migration baseline; \
             run `cargo dev reset` (deletes local data) and start again"
        );
    }
    error
}

fn openshell_env(command: &mut Command, layout: &Layout) {
    command.env_remove("OPENSHELL_LOCAL_TLS_DIR");
    command.envs(layout.openshell_env());
    command.env("OPENSHELL_WORKSPACE", GATEWAY);
}

fn chief(layout: &Layout, secrets: &Secrets, artifacts: &Artifacts) -> Result<Command> {
    let mut chief = command(&artifacts.agent);
    for name in ["SYSTEM_SESSION_PRINCIPAL", "SYSTEM_STUDIO_IDENTITY_FILE"] {
        if let Some(value) = env::var_os(name) {
            chief.env(name, value);
        }
    }
    chief.env(
        "SYSTEM_SERVICE_IDENTITY_FILE",
        env::var("SYSTEM_RUNTIME_IDENTITY_FILE").unwrap_or_default(),
    );
    let origin = format!("http://127.0.0.1:{}", ports::CHIEF);
    chief.envs([
        ("ADAM_COMPATIBLE_DEPLOYMENTS_JSON", "[]".into()),
        (
            "SYSTEM_SESSION_VERIFY_KEY",
            system_identity::proof::SigningKey::derive(&secrets.service_secret, "system-to-agent")?
                .public_key(),
        ),
        (
            "SYSTEM_CALLBACK_SIGNING_KEY",
            system_identity::proof::SigningKey::derive(&secrets.service_secret, "agent-to-system")?
                .encoded_seed(),
        ),
        (
            "ADAM_FOUNDRY_TOOLS_URL",
            format!("http://127.0.0.1:{}", ports::STUDIO),
        ),
        ("ADAM_PUBLIC_URL", origin),
        (
            "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
            secrets::execution(secrets, None).to_string(),
        ),
        ("SYSTEM_AGENT_PROFILE", "local".into()),
        ("SYSTEM_AGENT_MODEL_PROVIDER", "anthropic".into()),
        ("SYSTEM_AGENT_MODEL_ID", MODEL.into()),
        // The host bridge holds no model credential; Chief reasons in its workspace sandbox.
        (
            "SYSTEM_AGENT_ANTHROPIC_LOCAL_ENDPOINT",
            "http://127.0.0.1:9/v1".into(),
        ),
        (
            "SYSTEM_ANTHROPIC_TRANSPORT_TOKEN",
            secrets.transport_token.clone(),
        ),
        (
            "SYSTEM_OBSERVATION_SPOOL",
            layout.path("observations").to_string_lossy().into_owned(),
        ),
        (
            "SYSTEM_AGENT_INTERNAL_SECRET",
            secrets.service_secret.clone(),
        ),
    ]);
    Ok(chief)
}

fn compile_chief(layout: &Layout, secrets: &Secrets, artifacts: &Artifacts) -> Result<()> {
    let source = layout.system.join("apps/agent");
    eprintln!("==> Compile Chief's definitions");
    let status = chief(layout, secrets, artifacts)?
        .arg("adam-compile")
        .arg(&source)
        .status()?;
    if !status.success() {
        bail!("compiling Chief's definitions failed");
    }
    let work = layout.path("chief");
    secrets::private_dir(&work)?;
    let _ = fs::remove_dir_all(work.join(".adam"));
    let copied = Command::new("cp")
        .arg("-R")
        .arg(source.join(".adam"))
        .arg(work.join(".adam"))
        .status()?;
    if !copied.success() {
        bail!("copying Chief's compiled definitions failed");
    }
    Ok(())
}

fn studio(layout: &Layout, secrets: &Secrets, artifacts: &Artifacts) -> Command {
    let mut studio = command(&artifacts.studio);
    studio.env("SYSTEM_LOCAL_FEDERATION", "1");
    for name in [
        "STUDIO_ZITADEL_API_URL",
        "STUDIO_OIDC_ISSUER",
        "STUDIO_ZITADEL_SERVICE_KEY_FILE",
        "STUDIO_OIDC_CLIENT_ID",
        "STUDIO_ZITADEL_ORG_ID",
        "STUDIO_ZITADEL_PROJECT_ID",
        "STUDIO_IDENTITY_MODE",
        "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
        "SYSTEM_SERVICE_AUDIENCE",
        "SYSTEM_AGENT_SERVICE_SUBJECT",
        "SYSTEM_SESSION_PRINCIPAL",
        "SYSTEM_OWNER_SUBJECT",
        "SYSTEM_TOKEN_EXCHANGE_CLIENT_ID",
        "SYSTEM_TOKEN_EXCHANGE_CLIENT_SECRET_FILE",
    ] {
        if let Some(value) = env::var_os(name) {
            studio.env(name, value);
        }
    }
    studio.env(
        "SYSTEM_SERVICE_IDENTITY_FILE",
        env::var("SYSTEM_STUDIO_IDENTITY_FILE").unwrap_or_default(),
    );
    let knowledge: Value =
        serde_json::from_slice(&fs::read(layout.path("knowledge-env.json")).unwrap_or_default())
            .unwrap_or_default();
    if let Some(values) = knowledge.as_object() {
        for (key, value) in values {
            studio.env(key, value.as_str().unwrap_or_default());
        }
    }
    let agent = format!("http://127.0.0.1:{}", ports::CHIEF);
    studio.envs([
        (
            "SYSTEM_TEAM_FIXTURE_DIR",
            layout.path("fixture").to_string_lossy().into_owned(),
        ),
        (
            "ADAM_FOUNDRY_SERVICE_SECRET",
            secrets.service_secret.clone(),
        ),
        (
            "STUDIO_HARNESS_SERVICE_SECRET",
            secrets.service_secret.clone(),
        ),
        ("STUDIO_HARNESS_URL", agent.clone()),
        ("STUDIO_SYSTEM_AGENT_URL", agent.clone()),
        ("SYSTEM_TEAM_BIND", format!("127.0.0.1:{}", ports::STUDIO)),
        ("SYSTEM_TEAM_PUBLIC_ORIGIN", login::origin()),
        (
            "STUDIO_BOOTSTRAP_ORGANIZATION_ID",
            secrets.organization.clone(),
        ),
        ("STUDIO_SMOKE_TOKEN", secrets.smoke_token.clone()),
        (
            "STUDIO_WEB_DIR",
            layout
                .system
                .join("apps/studio/web/dist")
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            secrets::execution(secrets, Some(agent)).to_string(),
        ),
        ("STUDIO_TEAM_MINION_PROVIDER", "openshell".into()),
        ("SYSTEM_TEAM_RENEW_GRANTS", "1".into()),
        // Settings > Coding subscriptions stores members' own sign-ins here.
        (
            "STUDIO_CODING_OPENSHELL_CLI",
            layout.openshell.to_string_lossy().into_owned(),
        ),
        ("STUDIO_CODING_OPENSHELL_GATEWAY", GATEWAY.into()),
        (
            "STUDIO_CODING_OPENSHELL_HOME",
            layout.state.to_string_lossy().into_owned(),
        ),
        (
            "STUDIO_CODING_CREDENTIALS_DIR",
            layout.path("credentials").to_string_lossy().into_owned(),
        ),
    ]);
    // Optional shorter idle window for exercising workspace sleep and wake.
    if let Some(idle) = env::var_os("STUDIO_WORKSPACE_IDLE_SECONDS")
        .or_else(|| env::var_os("FOUNDRY_WORKSPACE_IDLE_SECONDS"))
    {
        studio.env("STUDIO_WORKSPACE_IDLE_SECONDS", idle);
    }
    studio
}

/// The host lifecycle owner (`system-agent minion-owner`): it holds the
/// lifecycle bearer and gateway configuration; neither enters a workload.
fn owner(layout: &Layout, _secrets: &Secrets, artifacts: &Artifacts) -> Command {
    let mut owner = command(&artifacts.agent);
    openshell_env(&mut owner, layout);
    owner.env("XDG_CONFIG_HOME", layout.path("config-owner"));
    owner
        .env(
            "SYSTEM_SERVICE_IDENTITY_FILE",
            env::var("SYSTEM_OWNER_IDENTITY_FILE").unwrap_or_default(),
        )
        .arg("minion-owner")
        .arg("--runtime")
        .arg(&layout.state)
        .arg("--openshell-cli")
        .arg(&layout.openshell)
        .args(["--gateway", GATEWAY])
        .args(["--image", &artifacts.minion_image])
        .args(["--workspace-image", &artifacts.workspace_image])
        .arg("--policy")
        .arg(layout.path("policies/thread-minion.yaml"))
        .arg("--workspace-policy")
        .arg(layout.path("policies/team-workspace.yaml"))
        .args([
            "--system-url",
            &format!("http://127.0.0.1:{}", ports::STUDIO),
            "--first-port",
            &ports::SANDBOX_FORWARDS.to_string(),
        ]);
    owner
}

fn web(layout: &Layout) -> Result<Command> {
    let dir = layout.system.join("apps/studio/web");
    if !dir.join("node_modules/.bin/vite").exists() {
        eprintln!("==> Install Studio web dependencies");
        if !command("npm")
            .arg("ci")
            .current_dir(&dir)
            .status()?
            .success()
        {
            bail!("installing Studio web dependencies failed");
        }
    }
    let mut vite = command(dir.join("node_modules/.bin/vite"));
    vite.current_dir(&dir)
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            &ports::WEB.to_string(),
            "--strictPort",
        ])
        .env(
            "STUDIO_DEV_BACKEND",
            format!("http://127.0.0.1:{}", ports::STUDIO),
        );
    Ok(vite)
}

fn lifecycle(_secrets: &Secrets, body: &Value) -> Result<Value> {
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()?
        .post(format!(
            "http://127.0.0.1:{}/internal/team/minions/lifecycle",
            ports::STUDIO
        ))
        .bearer_auth(tokio::runtime::Runtime::new()?.block_on(async {
            let path = env::var("SYSTEM_OWNER_IDENTITY_FILE")
                .context("source the installation identity backend.env")?;
            let identity = system_identity::ServiceClient::load(Path::new(&path))?;
            identity.bearer().await.map_err(anyhow::Error::from)
        })?)
        .json(body)
        .send()?;
    if !response.status().is_success() {
        bail!(
            "lifecycle {} returned {}",
            body["action"],
            response.status()
        );
    }
    Ok(response.json()?)
}

pub fn fixture(layout: &Layout) -> Result<Value> {
    let path = layout.path("fixture/clients.json");
    serde_json::from_slice(
        &fs::read(&path)
            .with_context(|| format!("{} is missing; run `cargo dev` first", path.display()))?,
    )
    .context("read fixture clients")
}

fn banner(layout: &Layout, secrets: &Secrets, model: bool) -> Result<String> {
    let founder = login::link(secrets, login::FOUNDER);
    if !model {
        eprintln!(
            "\n\x1b[33mModel access is not configured: Chief and minions cannot reason.\x1b[0m \
             Add ANTHROPIC_API_KEY to {} and restart.",
            layout.dotenv().display()
        );
    }
    eprintln!(
        "\n\x1b[1mSupabuild is running\x1b[0m\n\
         \n  Studio            {}\
         \n  Sign in (founder) {founder}\
         \n  Teammate          run `cargo dev login --teammate` (links last two minutes)\
         \n  System MCP        {}/mcp  (grants: {})\
         \n  Claude coding     CLAUDE_CODE_OAUTH_TOKEN in .env, or Studio Settings > Coding subscriptions\
         \n  Logs and state    {}\
         \n\n  Ctrl-C stops everything; data and sandboxes persist.\n",
        login::origin(),
        login::origin(),
        layout.path("fixture/clients.json").display(),
        layout.state.display(),
    );
    Ok(founder)
}

pub fn up(layout: &Layout, open_browser: bool) -> Result<()> {
    services::require_docker()?;
    leftovers::stop(layout);
    check_ports()?;
    layout.load_dotenv()?;
    for name in [
        "SYSTEM_RUNTIME_IDENTITY_FILE",
        "SYSTEM_STUDIO_IDENTITY_FILE",
        "SYSTEM_OWNER_IDENTITY_FILE",
        "SYSTEM_POLICY_IDENTITY_FILE",
    ] {
        anyhow::ensure!(
            env::var_os(name).is_some(),
            "source the installation identity backend.env before starting; missing {name}"
        );
    }
    let secrets = secrets::ensure(layout)?;
    secrets::write_runtime_files(layout, &secrets)?;
    let artifacts = build::all(layout)?;
    let mut vite = web(layout)?;
    eprintln!("==> Start Postgres and RustFS");
    services::ensure_all(layout, &secrets)?;
    gateway::ensure_pki(layout)?;
    gateway::write_config(layout)?;
    supervise::install_signal_handlers();
    let mut supervisor = Supervisor::new(&layout.path("logs"))?;
    let mut gateway_process = command(&layout.openshell_gateway);
    gateway_process
        .arg("--config")
        .arg(layout.path("gateway.toml"))
        .env(
            "RUST_LOG",
            env::var("RUST_LOG").unwrap_or_else(|_| "info,openshell_server::multiplex=warn".into()),
        );
    openshell_env(&mut gateway_process, layout);
    supervisor.spawn("gateway", &mut gateway_process)?;
    wait_for(&mut supervisor, "gateway", || {
        gateway::cli(layout, &["workspace", "list"]).is_ok()
    })?;
    gateway::ensure_workspace(layout)?;
    gateway::ensure_profiles(layout)?;
    gateway::sync_provider(layout, "anthropic", "anthropic", "ANTHROPIC_API_KEY")?;
    let model = gateway::has_provider(layout, "anthropic")?;
    compile_chief(layout, &secrets, &artifacts)?;
    supervisor.spawn("studio", &mut studio(layout, &secrets, &artifacts))?;
    wait_for(&mut supervisor, "studio", || listening(ports::STUDIO))
        .map_err(|error| explain_studio_exit(layout, error))?;
    // The founder's own subscription for coding sessions; teammates connect
    // theirs in Studio under Settings, Coding subscriptions.
    let founder = fixture(layout)?["clients"][0]["actor"]
        .as_str()
        .context("fixture founder")?
        .to_owned();
    gateway::sync_provider(
        layout,
        &claude_provider(&founder),
        "claude-subscription",
        "CLAUDE_CODE_OAUTH_TOKEN",
    )?;
    let mut chief_process = chief(layout, &secrets, &artifacts)?;
    chief_process
        .env("ADAM_FROZEN_ARTIFACTS", "1")
        .arg("serve")
        .arg("--cwd")
        .arg(layout.path("chief"))
        .args(["--bind", &format!("127.0.0.1:{}", ports::CHIEF)])
        .args([
            "--public-url",
            &format!("http://127.0.0.1:{}", ports::CHIEF),
            "--no-schedules",
        ]);
    supervisor.spawn("chief", &mut chief_process)?;
    wait_for(&mut supervisor, "chief", || listening(ports::CHIEF))?;
    supervisor.spawn("owner", &mut owner(layout, &secrets, &artifacts))?;
    supervisor.spawn("web", &mut vite)?;
    wait_for(&mut supervisor, "web", || listening(ports::WEB))?;
    let project = fixture(layout)?["project"]
        .as_str()
        .context("fixture project")?
        .to_owned();
    lifecycle(
        &secrets,
        &json!({"action":"workspace_ensure","projectId":project}),
    )?;
    let link = banner(layout, &secrets, model)?;
    if open_browser && cfg!(target_os = "macos") {
        let _ = Command::new("open").arg(&link).status();
    }
    let outcome = supervisor.wait()?;
    supervisor.shutdown();
    match outcome {
        Some((name, status)) => bail!(
            "{name} exited ({status}); stopped the stack. Its log is in {}",
            layout.path("logs").display()
        ),
        None => {
            eprintln!("[dev] stopped");
            Ok(())
        }
    }
}

pub fn status(layout: &Layout) -> Result<()> {
    eprintln!("State: {}", layout.state.display());
    for (what, port) in ports::ALL {
        eprintln!(
            "  {:<18} {:>5}  {}",
            what,
            port,
            if listening(port) { "up" } else { "down" }
        );
    }
    if listening(ports::GATEWAY) {
        eprintln!(
            "\nSandboxes:\n{}",
            gateway::cli(layout, &["sandbox", "list"])?
        );
    }
    Ok(())
}

/// The gateway provider name the thread-minion owner attaches for a member.
fn claude_provider(member: &str) -> String {
    let compact: String = member.chars().filter(|c| *c != '-').take(12).collect();
    format!("claude-sub-{compact}")
}

/// Removes all local data: containers, volumes, sandboxes and private state.
pub fn reset(layout: &Layout) -> Result<()> {
    if [ports::STUDIO, ports::GATEWAY].into_iter().any(listening) {
        bail!("stop `cargo dev` before resetting");
    }
    let label = format!("label={GATEWAY}");
    for filter in ["label=supabuild.dev=1", label.as_str()] {
        let ids = services::docker(&["ps", "-aq", "--filter", filter])?;
        for id in ids.lines().filter(|id| !id.is_empty()) {
            services::docker(&["rm", "-f", id])?;
        }
    }
    for volume in [services::POSTGRES, services::RUSTFS] {
        let _ = services::docker(&["volume", "rm", volume]);
    }
    remove_state(&layout.state)?;
    eprintln!("Local Supabuild data removed. `cargo dev` starts fresh.");
    Ok(())
}

fn remove_state(state: &Path) -> Result<()> {
    if !state.join("dev.json").exists() {
        return Ok(());
    }
    // Keep a developer-provided bin/ (OpenShell tools) across resets.
    for entry in fs::read_dir(state)? {
        let path = entry?.path();
        if path.file_name() != Some(&OsString::from("bin")) {
            if path.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
    }
    Ok(())
}
