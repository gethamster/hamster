//! The complete local stack: Studio, Chief's team workspace and thread minions
//! in OpenShell sandboxes (ADR 0005/0006), supervised in one terminal.
use super::{
    access,
    build::{self, Artifacts},
    gateway, identity,
    layout::{Layout, Slot, ports, slot},
    leftovers, login,
    model_broker::{self, ModelPath, Prepared as PreparedBroker},
    model_choice, secrets,
    secrets::Secrets,
    services::{self, listening},
    supervise::{self, Supervisor, stopping},
    tls_proxy,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// How a machine reaches the internet, which a child needs to download anything. A
/// Docker-capable delivery sandbox has no DNS: its programs reach allowed hosts only
/// through HTTP(S)_PROXY, so without these `npm ci` fails with EAI_AGAIN. The CA
/// files are the ones a TLS-terminating proxy names.
const NETWORK_ENVIRONMENT: [&str; 8] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
];

/// A child environment holding only what the process needs, never the
/// developer's credentials (such as ANTHROPIC_API_KEY or cloud tokens).
pub(super) fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    // RUST_MIN_STACK: a debug Studio overflows the default stack on some MCP calls (a thread
    // comment); a developer raises it for the stack's processes.
    for key in [
        "PATH",
        "HOME",
        "TMPDIR",
        "USER",
        "LANG",
        "RUST_LOG",
        "SDKROOT",
        "RUST_MIN_STACK",
    ]
    .into_iter()
    .chain(NETWORK_ENVIRONMENT)
    {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

fn check_ports() -> Result<()> {
    let ports = ports();
    // A killed stack's own containers can still hold their ports.
    let containers = [
        (ports.postgres, services::postgres()),
        (ports.rustfs, services::rustfs()),
        (ports.identity, identity::container()),
    ];
    for (what, port) in ports.all() {
        let ours = containers
            .iter()
            .any(|(owned, name)| *owned == port && services::running(name));
        if !ours && listening(port) {
            bail!(
                "port {port} ({what}) is already in use; is `cargo dev` already running? \
                 Check with `lsof -nP -iTCP:{port}`, or run another stack beside it with \
                 SUPABUILD_DEV_SLOT=1 (see apps/cli/README.md)"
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
            eprintln!("    {name} ready: {:.1}s", started.elapsed().as_secs_f64());
            return Ok(());
        }
        thread::sleep(Duration::from_millis(500));
    }
    bail!("{name} did not become ready within three minutes")
}

/// Runs one startup step and prints how long it took, so slow steps show in the log.
fn timed<T>(what: &str, step: impl FnOnce() -> Result<T>) -> Result<T> {
    let started = Instant::now();
    let value = step()?;
    eprintln!("    {what}: {:.1}s", started.elapsed().as_secs_f64());
    Ok(value)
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
    // Hamster OSS turns OpenShell's upstream telemetry off.
    let (name, value) = gateway::OPENSHELL_TELEMETRY;
    command.env(name, value);
    command.envs(layout.openshell_env());
    command.env("OPENSHELL_WORKSPACE", slot().gateway());
}

fn chief(
    layout: &Layout,
    secrets: &Secrets,
    artifacts: &Artifacts,
    model: Option<(&ModelPath, &PreparedBroker)>,
) -> Result<Command> {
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
    let origin = format!("http://127.0.0.1:{}", ports().chief);
    chief.envs([
        ("ADAM_COMPATIBLE_DEPLOYMENTS_JSON", "[]".into()),
        (
            "SYSTEM_SESSION_VERIFY_KEY",
            system_identity::proof::SigningKey::derive_p384(
                &secrets.service_secret,
                "system-to-agent",
            )?
            .public_key(),
        ),
        (
            "SYSTEM_CALLBACK_SIGNING_KEY",
            system_identity::proof::SigningKey::derive_p384(
                &secrets.service_secret,
                "agent-to-system",
            )?
            .encoded_seed(),
        ),
        (
            "ADAM_STUDIO_TOOLS_URL",
            format!("http://127.0.0.1:{}", ports().studio),
        ),
        ("ADAM_PUBLIC_URL", origin),
        (
            "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
            secrets::execution(secrets, None).to_string(),
        ),
        ("SYSTEM_AGENT_PROFILE", "local".into()),
        ("SYSTEM_AGENT_NATIVE_BUDGETS", "1".into()),
        // The host bridge holds no model credential; Chief reasons in its workspace sandbox.
        (
            "SYSTEM_OBSERVATION_SPOOL",
            layout.path("observations").to_string_lossy().into_owned(),
        ),
        (
            "SYSTEM_AGENT_INTERNAL_SECRET",
            secrets.service_secret.clone(),
        ),
    ]);
    model_environment(&mut chief, model);
    Ok(chief)
}

/// The model settings Chief and the lifecycle owner share: the stack's installation model,
/// reached only through the local broker over the loopback TLS proxy, as hosted reaches its
/// broker. With none, they start as a Standalone install's agent does and use the provider
/// the person connects in Studio.
fn model_environment(command: &mut Command, model: Option<(&ModelPath, &PreparedBroker)>) {
    let (provider, model_id) = model_broker::agent_model(model.map(|(path, _)| path));
    command
        .env("SYSTEM_AGENT_MODEL_PROVIDER", provider)
        .env("SYSTEM_AGENT_MODEL_ID", model_id);
    let Some((_, broker)) = model else {
        return;
    };
    command
        .env(
            "SYSTEM_AGENT_MODEL_BROKER_URL",
            format!("https://127.0.0.1:{}/", ports().model_broker_tls),
        )
        .env(
            "SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE",
            &broker.ingress_token_file,
        )
        .env("SYSTEM_AGENT_MODEL_BROKER_CA_FILE", &broker.ca_file);
}

fn compile_chief(
    layout: &Layout,
    secrets: &Secrets,
    artifacts: &Artifacts,
    model: Option<(&ModelPath, &PreparedBroker)>,
) -> Result<()> {
    let source = layout.system.join("apps/agent");
    eprintln!("==> Compile Chief's definitions");
    let status = chief(layout, secrets, artifacts, model)?
        .arg("adam-compile")
        .arg(&source)
        .status()?;
    if !status.success() {
        bail!("compiling Chief's definitions failed");
    }
    let work = layout.path("chief");
    secrets::private_dir(&work)?;
    let compiled = work.join(".adam");
    secrets::private_dir(&compiled)?;
    // Refresh only compiler output. Sessions, OAuth state and SQLite journals
    // belong to the running installation and survive a development restart.
    let copied = Command::new("cp")
        .arg("-R")
        .arg(source.join(".adam/compile"))
        .arg(source.join(".adam/discovery"))
        .arg(&compiled)
        .status()?;
    if !copied.success() {
        bail!("copying Chief's compiled definitions failed");
    }
    Ok(())
}

/// Finite local budget. A Delivery thread spends one model call per tool step,
/// so a coding task needs far more than a chat turn: 20 calls an hour ran out
/// within about three minutes of real work. 100 is the most Studio accepts
/// (`studio-core` `model_access_config`). Long collaboration histories also need
/// room for repeated context: 4 MiB allowed only a few steps before an hour-long
/// hold. Keep finite 64 MiB input and 8 MiB output windows: the former 1 MiB
/// output window exhausted during a reviewed, multi-step delivery. Per-call token
/// and aggregate limits remain, and existing windows retain their recorded limits.
/// A call may ask for 16,384 output tokens, the agent's default request: a reasoning
/// model spends its allowance on reasoning first, and 4,096 ended calls before their
/// answer. Three such calls fit in the output window at once.
// ponytail: fixed dev numbers; read them from .env if someone needs to tune them.
fn local_model_policy() -> String {
    serde_json::json!({
        "max_calls": 100, "max_input_bytes": 67_108_864,
        "max_output_bytes": 8_388_608, "max_output_tokens": 16_384,
        "duration_seconds": 3600,
        "aggregate": { "max_calls": 1000, "max_input_bytes": 536_870_912,
            "max_output_bytes": 134_217_728, "window_seconds": 3600 }
    })
    .to_string()
}

fn studio(layout: &Layout, secrets: &Secrets, artifacts: &Artifacts) -> Result<Command> {
    let mut studio = command(&artifacts.studio);
    studio.env("STUDIO_DEV_WEBHOOKS", "loopback");
    // App secrets are encrypted in Studio's database with the stack's own key, made once
    // like an installed Studio's and kept with the stack's state.
    if env::var_os("STUDIO_SECRETS_KEYS").is_none() {
        studio.env(
            crate::install::apps::secrets_key::SETTING,
            crate::install::apps::secrets_key::ensure(&layout.state)?,
        );
    }
    // A Git host on this machine can receive a Source export.
    studio.env("STUDIO_DEV_SOURCE_EXPORT", "loopback");
    if let Some(path) = env::var_os("SYSTEM_TEAM_IMPORT_CODEX") {
        studio.env("SYSTEM_TEAM_IMPORT_CODEX", path);
    }
    // The installation model and its broker authority are the stack's own
    // (`model_broker::studio_environment`); only the budget policies may be overridden.
    studio.env(
        "STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON",
        env::var("STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON")
            .unwrap_or_else(|_| local_model_policy()),
    );
    for name in [
        "STUDIO_OPENAI_COMPATIBLE_ENDPOINTS",
        "STUDIO_BACKEND_CREDENTIALS_JSON",
        "STUDIO_PROJECT_SECRETS_GCLOUD",
        "STUDIO_PROJECT_SECRETS_PROJECT",
        "STUDIO_SLACK_API_URL",
        "STUDIO_CHAT_PUBLIC_ORIGIN",
        "STUDIO_SIGNALS_URL",
        // A local account site, for journeys that need a billed (hosted) instance: its
        // sandbox prices, the thread spend and Usage page priced from them.
        "STUDIO_FEDERATION_MODE",
        "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
        "STUDIO_FEDERATION_TENANT_ID",
        // A local Releases host, for journeys that need release evidence.
        "STUDIO_MANAGED_RELEASES_URL",
        "STUDIO_MANAGED_RELEASES_TOKEN",
        "STUDIO_MANAGED_RELEASES_ORGANIZATIONS",
        "STUDIO_SIGNALS_DIAGNOSIS_BINDINGS_JSON",
        "STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON",
        "STUDIO_SIGNALS_GITHUB_GRANTS_JSON",
        "STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID",
        "STUDIO_HOSTED_FEEDBACK_SENDERS_JSON",
        "STUDIO_VOCABULARY_SOURCES_JSON",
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
    for name in [
        "STUDIO_GITHUB_WEBHOOK_SECRET",
        "STUDIO_GITHUB_WEBHOOK_SECRET_FILE",
    ] {
        if let Some(value) = env::var_os(name) {
            studio.env(name, value);
        }
    }
    // With the App in sandbox access, Studio gets none of its settings and learns
    // it from access (`access.rs`); some of them would stop Studio's startup.
    if !access::github_access_mode() {
        for name in [
            "STUDIO_GITHUB_APP_ID",
            "STUDIO_GITHUB_APP_SLUG",
            "STUDIO_GITHUB_CLIENT_ID",
            "STUDIO_GITHUB_CLIENT_SECRET",
            "STUDIO_GITHUB_CLIENT_SECRET_FILE",
            "STUDIO_GITHUB_PRIVATE_KEY_FILE",
        ] {
            if let Some(value) = env::var_os(name) {
                studio.env(name, value);
            }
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
    let agent = format!("http://127.0.0.1:{}", ports().chief);
    studio.envs([
        (
            "SYSTEM_TEAM_FIXTURE_DIR",
            layout.path("fixture").to_string_lossy().into_owned(),
        ),
        ("ADAM_STUDIO_SERVICE_SECRET", secrets.service_secret.clone()),
        (
            "STUDIO_HARNESS_SERVICE_SECRET",
            secrets.service_secret.clone(),
        ),
        ("STUDIO_HARNESS_URL", agent.clone()),
        ("SYSTEM_TEAM_BIND", format!("127.0.0.1:{}", ports().studio)),
        (
            "STUDIO_OTLP_GRPC_ORIGIN",
            format!("http://127.0.0.1:{}", ports().studio),
        ),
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
        ("SYSTEM_TEAM_RENEW_GRANTS", "1".into()),
        ("SYSTEM_TEAM_BOOTSTRAP_INSTANCE_OWNER", "1".into()),
        // Studio holds no OpenShell configuration: only its sandbox access and tenant.
        ("STUDIO_SANDBOX_ACCESS_URL", access::origin()),
        ("STUDIO_SANDBOX_ACCESS_TENANT", slot().tenant()),
        ("SYSTEM_PROVIDER_EXECUTION_SCOPE", "process".into()),
    ]);
    // An external Our Git host, which replaces the stack's bundled one (`our_git.rs`).
    // With `STUDIO_GIT_AUTH_URL` Studio also serves `/git/` in front of that host, as an
    // install that runs its Git service itself does, members' Git connections included.
    for key in [
        "STUDIO_OUR_GIT_URL",
        "STUDIO_OUR_GIT_ALLOWED_IPS",
        "STUDIO_OUR_GIT_MERGE_TOKEN",
        "STUDIO_OUR_GIT_READ_TOKEN",
        "STUDIO_OUR_GIT_DELIVERY_TOKEN",
        "STUDIO_OUR_GIT_ENROLL_TOKEN",
        "STUDIO_OUR_GIT_MEMBER_TOKEN",
        "STUDIO_GIT_AUTH_URL",
        "STUDIO_GIT_SERVICE_PRINCIPALS_JSON",
        "STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON",
    ] {
        if let Some(value) = env::var_os(key) {
            studio.env(key, value);
        }
    }
    // Optional shorter idle window for exercising workspace sleep and wake.
    if let Some(idle) = env::var_os("STUDIO_WORKSPACE_IDLE_SECONDS") {
        studio.env("STUDIO_WORKSPACE_IDLE_SECONDS", idle);
    }
    // Optional preview runtime origin; Studio offers `team.preview` only when it is set.
    if let Some(url) = env::var_os("STUDIO_SANDBOX_PREVIEW_URL") {
        studio.env("STUDIO_SANDBOX_PREVIEW_URL", url);
    }
    Ok(studio)
}

/// The lifecycle owner (`system-agent minion-owner`): the only component that
/// places sandboxes. It reaches OpenShell through sandbox access with the
/// sandbox-owner principal and serves Studio through its private ingress.
fn owner(
    layout: &Layout,
    _secrets: &Secrets,
    artifacts: &Artifacts,
    model: Option<(&ModelPath, &PreparedBroker)>,
) -> Result<Command> {
    let mut owner = command(&artifacts.agent);
    if let Some(deployments) = env::var_os("ADAM_COMPATIBLE_DEPLOYMENTS_JSON") {
        owner.env("ADAM_COMPATIBLE_DEPLOYMENTS_JSON", deployments);
    }
    let ingress = format!("127.0.0.1:{}", ports().ingress);
    owner
        .env(
            "SYSTEM_SERVICE_IDENTITY_FILE",
            env::var("SYSTEM_OWNER_IDENTITY_FILE").unwrap_or_default(),
        )
        .arg("minion-owner")
        .arg("--runtime")
        .arg(&layout.state)
        .args([
            "--sandbox-access",
            &access::origin(),
            "--workspace",
            &slot().tenant(),
        ])
        .arg("--policy")
        .arg(layout.path("policies/thread-minion.yaml"))
        .arg("--workspace-policy")
        .arg(layout.path("policies/team-workspace.yaml"));
    model_environment(&mut owner, model);
    owner
        .arg("--sandbox-agent")
        .arg(&artifacts.sandbox_agent)
        .args(["--retain-replaced-workspaces", "true"])
        // Access declares the Small and Large thread sizes (`access.rs`).
        .args(["--step-up-runtimes", "docker"])
        .args(["--thread-sizes", "small,standard,large"])
        .args(["--ingress-listen", &ingress])
        .args(["--ingress-url", &format!("http://{ingress}/")])
        .args([
            "--system-url",
            &format!("http://127.0.0.1:{}", ports().studio),
            "--first-port",
            &ports().sandbox_forwards.to_string(),
            "--relay-first-port",
            &ports().relays.to_string(),
        ]);
    Ok(owner)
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
            &ports().web.to_string(),
            "--strictPort",
        ])
        .env(
            "STUDIO_DEV_BACKEND",
            format!("http://127.0.0.1:{}", ports().studio),
        );
    // Vite answers 403 to any Host it does not know, so a public origin must be allowed.
    if let Some(host) = url::Url::parse(&login::origin())
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .filter(|host| host != "localhost")
    {
        vite.env("__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS", host);
    }
    Ok(vite)
}

pub fn fixture(layout: &Layout) -> Result<Value> {
    let path = layout.path("fixture/clients.json");
    serde_json::from_slice(
        &fs::read(&path)
            .with_context(|| format!("{} is missing; run `cargo dev` first", path.display()))?,
    )
    .context("read fixture clients")
}

fn banner(layout: &Layout, secrets: &Secrets) -> Result<String> {
    let (founder, page) = login::sign_in(layout, secrets, login::FOUNDER);
    eprintln!(
        "{}",
        running_page(
            &login::origin(),
            &founder,
            &identity::issuer(),
            &layout.path("fixture/clients.json").display().to_string(),
            &layout.state.display().to_string(),
        )
    );
    Ok(page)
}

/// The ready page. It names the identity service by its issuer: the service answers
/// only for that exact host, so `localhost` gets 404 "unable to set instance"
/// (a delivery sandbox probed it that way on 3 Dec 2026, having no address to use).
fn running_page(origin: &str, founder: &str, issuer: &str, grants: &str, state: &str) -> String {
    format!(
        "\n\x1b[1mSystem is running\x1b[0m\n\
         \n  Studio            {origin}\
         \n  Sign in (founder) {founder}\
         \n  Teammate          run `cargo dev login --teammate`\
         \n  Identity (OIDC)   {issuer}  (discovery: {issuer}/.well-known/openid-configuration; \
         this host only, not localhost)\
         \n  System MCP        {origin}/mcp  (grants: {grants})\
         \n  Providers         Studio Settings > Providers\
         \n  Logs and state    {state}\
         \n\n  Ctrl-C stops everything; data and sandboxes persist.\n"
    )
}

/// With `sandboxes` false, only Studio, identity, Postgres, RustFS, Chief and the web
/// server start: no images, OpenShell gateway, sandbox access or lifecycle owner.
pub fn up(layout: &Layout, open_browser: bool, sandboxes: bool) -> Result<()> {
    services::require_docker()?;
    super::orphans::sweep(slot());
    leftovers::stop(layout);
    super::preparation::retire_legacy(layout)?;
    check_ports()?;
    layout.load_dotenv()?;
    // The developer's own model sign-in: stop before any build when it cannot work. With
    // none, the person chooses a provider in Studio's first-run setup.
    let model = model_broker::selected()?;
    if let Some(model) = &model {
        model_broker::preflight(model)?;
    }
    let integrations = super::integrations::environment(layout)?;
    let secrets = secrets::ensure(layout)?;
    super::orphans::record(layout)?;
    secrets::write_runtime_files(layout, &secrets)?;
    let started = Instant::now();
    let artifacts = build::all(layout, sandboxes)?;
    let built = started.elapsed();
    let preparation = if !sandboxes {
        None
    } else {
        match timed("dependency preparation", || {
            super::preparation::prepare(layout, &secrets, &artifacts.minion_image)
        }) {
            Ok(preparation) => preparation,
            Err(error) => {
                eprintln!(
                    "[dev] Dependency preparation unavailable ({error}); threads install normally"
                );
                None
            }
        }
    };
    let mut vite = timed("web dependencies", || web(layout))?;
    eprintln!("==> Start Postgres and RustFS");
    timed("Postgres and RustFS", || {
        services::ensure_all(layout, &secrets)
    })?;
    let our_git = super::our_git::ensure(layout, &secrets);
    let minion_image = &artifacts.minion_image;
    timed("identity service", || identity::ensure(layout))?;
    supervise::install_signal_handlers();
    let mut supervisor = Supervisor::new(&layout.path("logs"))?;
    if sandboxes {
        gateway::ensure_pki(layout)?;
        gateway::write_config(layout)?;
        let mut gateway_process = command(&layout.openshell_gateway);
        gateway_process
            .arg("--config")
            .arg(layout.path("gateway.toml"))
            .env(
                "RUST_LOG",
                env::var("RUST_LOG")
                    .unwrap_or_else(|_| "info,openshell_server::multiplex=warn".into()),
            );
        openshell_env(&mut gateway_process, layout);
        supervisor.spawn("gateway", &mut gateway_process)?;
        wait_for(&mut supervisor, "gateway", || {
            gateway::cli(layout, &["workspace", "list"]).is_ok()
        })?;
        access::write_config(layout, minion_image, &artifacts.workspace_image)?;
        let mut access_process = command(&artifacts.sandbox_access);
        access_process.env("SANDBOX_ACCESS_CONFIG", layout.path("access.json"));
        supervisor.spawn("access", &mut access_process)?;
        wait_for(&mut supervisor, "access", access::ready)?;
        eprintln!("==> Enroll the local workspace with sandbox access");
        timed("enrollment", || access::enroll(layout))?;
        gateway::ensure_profiles(layout)?;
    }
    {
        // Loopback TLS for the agent's broker transport and the broker's Studio callbacks,
        // which both require HTTPS as they do hosted.
        let (cert, key) = tls_proxy::ensure_cert(layout)?;
        let forwards = [
            (ports().model_broker_tls, ports().model_broker),
            (ports().studio_tls, ports().studio),
        ];
        let mut proxy = tls_proxy::command(&cert, &key, &forwards)?;
        supervisor.spawn("tls-proxy", &mut proxy)?;
        wait_for(&mut supervisor, "tls-proxy", || {
            listening(ports().model_broker_tls) && listening(ports().studio_tls)
        })?;
    }
    let prepared_broker = match &model {
        Some(model) => {
            let (mut broker, prepared) = model_broker::prepare(
                layout,
                &artifacts.model_broker,
                &secrets.organization,
                model,
            )?;
            supervisor.spawn("model-broker", &mut broker)?;
            wait_for(&mut supervisor, "model-broker", || {
                listening(ports().model_broker)
            })?;
            Some(prepared)
        }
        None => None,
    };
    let installation_model = model.as_ref().zip(prepared_broker.as_ref());
    timed("Chief's definitions", || {
        compile_chief(layout, &secrets, &artifacts, installation_model)
    })?;
    let mut studio = studio(layout, &secrets, &artifacts)?;
    studio.envs(integrations);
    if let Some((model, broker)) = installation_model {
        studio.envs(model_broker::studio_environment(
            &broker.authority,
            model,
            &env::var("STUDIO_MODEL_INTERACTIVE_POLICY_JSON")
                .unwrap_or_else(|_| local_model_policy()),
        ));
    }
    let mut preparation_ready = false;
    if let Some(preparation) = &preparation {
        preparation.studio(layout, &secrets, &artifacts.minion_image, &mut studio);
        let started = supervisor
            .spawn("preparation-api", &mut preparation.api(layout, &secrets))
            .and_then(|()| {
                wait_for(&mut supervisor, "preparation-api", || {
                    listening(ports().preparation)
                })
            });
        match started {
            Ok(()) => preparation_ready = true,
            Err(error) => eprintln!(
                "[dev] Dependency preparation unavailable ({error}); threads install normally"
            ),
        }
    }
    if let Some(our_git) = &our_git {
        studio.envs(our_git.studio_environment());
    }
    supervisor.spawn("studio", &mut studio)?;
    wait_for(&mut supervisor, "studio", || listening(ports().studio))
        .map_err(|error| explain_studio_exit(layout, error))?;
    if preparation_ready && let Some(preparation) = &preparation {
        supervisor.spawn(
            "preparation-worker",
            &mut preparation.controller(layout, &secrets),
        )?;
    }
    let mut chief_process = chief(layout, &secrets, &artifacts, installation_model)?;
    chief_process
        .env("ADAM_FROZEN_ARTIFACTS", "1")
        .arg("serve")
        .arg("--cwd")
        .arg(layout.path("chief"))
        .args(["--bind", &format!("127.0.0.1:{}", ports().chief)])
        .args([
            "--public-url",
            &format!("http://127.0.0.1:{}", ports().chief),
        ]);
    supervisor.spawn("chief", &mut chief_process)?;
    wait_for(&mut supervisor, "chief", || listening(ports().chief))?;
    if sandboxes {
        supervisor.spawn(
            "owner",
            &mut owner(layout, &secrets, &artifacts, installation_model)?,
        )?;
    }
    supervisor.spawn("web", &mut vite)?;
    wait_for(&mut supervisor, "web", || listening(ports().web))?;
    // Studio requests the fixture project's team workspace itself; the owner places it.
    let link = banner(layout, &secrets)?;
    if let Some(notice) = model_choice::remember(&layout.path(model_choice::FILE), model.as_ref()) {
        eprintln!("{notice}\n");
    }
    if model.is_none() {
        eprintln!(
            "No installation model: Studio asks you to connect a provider and choose Chief's \
             model on first sign-in. To run on Bedrock or OpenRouter instead, see \
             apps/cli/README.md.\n"
        );
        if model_broker::openrouter_key_present() {
            eprintln!(
                "{} is set but unused: add {}=openrouter to run on it.\n",
                model_broker::KEY,
                model_broker::DEV_MODEL_PROVIDER
            );
        }
    }
    eprintln!(
        "Ready in {:.0}s: builds {:.0}s, then startup {:.0}s.\n",
        started.elapsed().as_secs_f64(),
        built.as_secs_f64(),
        (started.elapsed() - built).as_secs_f64()
    );
    if !sandboxes {
        eprintln!(
            "Started with --no-sandboxes: no sandbox images, OpenShell gateway, sandbox access or \
             owner. Anything that needs a sandbox (threads, Discovery, Delivery, team workspaces, \
             provider sign-in) fails until you restart without it.\n"
        );
    }
    if open_browser && cfg!(target_os = "macos") {
        let _ = Command::new("open").arg(&link).status();
    }
    let outcome = supervisor.wait()?;
    supervisor.shutdown();
    stop_containers(slot());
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
    let slot = slot();
    eprintln!(
        "Slot:  {} (SUPABUILD_DEV_SLOT; gateway {})",
        slot.number(),
        slot.gateway()
    );
    eprintln!("State: {}", layout.state.display());
    for (what, port) in slot.ports().all() {
        eprintln!(
            "  {:<18} {:>5}  {}",
            what,
            port,
            if listening(port) { "up" } else { "down" }
        );
    }
    eprintln!(
        "  {:<18} {:>5}+ (owner forwards to sandboxes)",
        "sandbox forwards",
        slot.ports().sandbox_forwards
    );
    if listening(slot.ports().gateway) {
        eprintln!(
            "\nSandboxes:\n{}",
            gateway::cli(layout, &["sandbox", "list"])?
        );
    }
    Ok(())
}

/// Removes all local data: containers, volumes, sandboxes and private state.
pub fn reset(layout: &Layout) -> Result<()> {
    reset_slot(slot(), &layout.state)?;
    eprintln!("Local System data removed. `cargo dev` starts fresh.");
    Ok(())
}

/// Whether a slot's stack is up: its Studio or OpenShell gateway is listening.
/// Its containers stop with it, but a killed stack can leave them running.
pub(super) fn running(slot: Slot) -> bool {
    let ports = slot.ports();
    [ports.studio, ports.gateway].into_iter().any(listening)
}

/// Stops the slot's supporting containers (Postgres, RustFS, identity, Our Git) so an
/// idle slot holds no memory. Their data volumes stay; the next start restarts them.
pub(super) fn stop_containers(slot: Slot) {
    let filter = format!("label={}", slot.label());
    let mut names: Vec<String> = services::docker(&["ps", "-q", "--filter", &filter])
        .map(|ids| {
            ids.lines()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    // The identity container carries its own label, not the slot's.
    let identity = slot.container("identity");
    if services::running(&identity) {
        names.push(identity);
    }
    if names.is_empty() {
        return;
    }
    eprintln!(
        "[dev] stopping slot {}'s containers (their data is kept)",
        slot.number()
    );
    let mut args = vec!["stop"];
    args.extend(names.iter().map(String::as_str));
    if let Err(error) = services::docker(&args) {
        eprintln!(
            "[dev] warning: could not stop slot {}'s containers: {error:#}",
            slot.number()
        );
    }
}

/// Removes one slot's containers, volumes, sandboxes and private state (but `bin/`).
pub(super) fn reset_slot(slot: Slot, state: &Path) -> Result<()> {
    if running(slot) {
        bail!("stop `cargo dev` before resetting");
    }
    // Every filter names only this slot's resources, never another slot's.
    let containers = format!("label={}", slot.label());
    let label = format!("label={}", slot.gateway());
    // OpenShell labels its sandbox containers with the workspace, not a bare key.
    let sandboxes = format!("label=openshell.ai/sandbox-workspace={}", slot.tenant());
    for filter in [containers.as_str(), label.as_str(), sandboxes.as_str()] {
        let ids = services::docker(&["ps", "-aq", "--filter", filter])?;
        for id in ids.lines().filter(|id| !id.is_empty()) {
            services::docker(&["rm", "-f", id])?;
        }
    }
    // Its database lives in the PostgreSQL volume and its state under `state`.
    let identity = slot.container("identity");
    let _ = services::docker(&["rm", "-f", &identity]);
    for volume in [
        slot.container("postgres"),
        slot.container("rustfs"),
        slot.container("our-git"),
    ] {
        let _ = services::docker(&["volume", "rm", &volume]);
    }
    let _ = services::docker(&["network", "rm", &identity]);
    let _ = services::docker(&["network", "rm", &slot.container("our-git")]);
    remove_state(state)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_page_names_the_identity_issuer_and_its_discovery_address() {
        let issuer = identity::issuer();
        assert!(issuer.starts_with("http://127.0.0.1:"), "{issuer}");
        let page = running_page(
            "http://localhost:18765",
            "founder",
            &issuer,
            "grants",
            "state",
        );
        assert!(
            page.contains(&format!("Identity (OIDC)   {issuer}")),
            "{page}"
        );
        assert!(
            page.contains(&format!("{issuer}/.well-known/openid-configuration")),
            "{page}"
        );
        assert!(page.contains("System MCP        http://localhost:18765/mcp  (grants: grants)"));
    }

    #[test]
    fn local_model_policy_is_finite() {
        let policy: Value = serde_json::from_str(&local_model_policy()).unwrap();
        for key in [
            "max_calls",
            "max_input_bytes",
            "max_output_bytes",
            "max_output_tokens",
            "duration_seconds",
        ] {
            assert!(policy[key].as_i64().unwrap() > 0);
        }
        for key in [
            "max_calls",
            "max_input_bytes",
            "max_output_bytes",
            "window_seconds",
        ] {
            assert!(policy["aggregate"][key].as_i64().unwrap() > 0);
        }
    }
}
