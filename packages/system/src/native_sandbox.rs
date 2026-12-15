//! Local sandbox access for a Mac or Linux installation.
//!
//! Studio places sandboxes only through sandbox access, which fronts an OpenShell
//! gateway. The gateway runs sandboxes on the user's Docker. The native
//! catalog runs `system sandbox prepare` before the gateway starts and
//! `system sandbox enroll` before Studio starts; both are idempotent.
//!
//! The installation enrolls its own workspace with a generated local provisioner
//! credential, so no Google identity or developer sign-in is involved.
use anyhow::{Context, Result, bail, ensure};
pub(crate) mod crypto;
mod crypto_sessions;
pub(crate) mod runtime_images;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// The single tenant a local installation serves.
pub const TENANT: &str = "local";
const GATEWAY_NAME: &str = "system-local";

// The sandbox images qualified with the pinned OpenShell (see `dev/gateway.rs`).
const DEFAULT_IMAGE: &str = "nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378";
const RUNTIME_IMAGE: &str = "us-central1-docker.pkg.dev/oss-foundry/oss-releases/openshell-sandbox@sha256:86159446aadd2f49b189f75d51b366487829da39ffdae38595b9be1330e2f59f";
const SUPERVISOR_IMAGE: &str = "us-central1-docker.pkg.dev/oss-foundry/oss-releases/openshell-supervisor@sha256:1f272456384169f04546a785814d8e0331dcc42fa21531eb537bb6f4a0e124cf";

const THREAD_POLICY: &str =
    include_str!("../../../apps/studio/server/examples/thread-minion/policy.yaml");
const WORKSPACE_POLICY: &str =
    include_str!("../../../apps/studio/server/examples/team-workspace/policy.yaml");

/// Where Docker Engine, Docker Desktop, OrbStack and Homebrew place the Docker CLI.
const DOCKER_CANDIDATES: &[&str] = &[
    "/usr/bin/docker",
    "/usr/local/bin/docker",
    "/opt/homebrew/bin/docker",
    "/Applications/Docker.app/Contents/Resources/bin/docker",
    "/Applications/OrbStack.app/Contents/MacOS/xbin/docker",
];

struct Options {
    state: PathBuf,
    openshell: Option<PathBuf>,
    images: Option<PathBuf>,
    /// The sandbox access artifact; when it can load owner images itself, the thread
    /// image is left for its first sandbox to load.
    access: Option<PathBuf>,
    gateway_port: u16,
    access_port: u16,
    studio_port: u16,
}

fn options(args: &[String]) -> Result<Options> {
    let mut state = None;
    let mut openshell = None;
    let mut images = None;
    let mut access = None;
    let (mut gateway_port, mut access_port, mut studio_port) = (None, None, None);
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest
            .next()
            .with_context(|| format!("{flag} requires a value"))?;
        match flag.as_str() {
            "--state" => state = Some(PathBuf::from(value)),
            "--openshell" => openshell = Some(PathBuf::from(value)),
            "--images" => images = Some(PathBuf::from(value)),
            "--access" => access = Some(PathBuf::from(value)),
            "--gateway-port" => gateway_port = Some(value.parse()?),
            "--access-port" => access_port = Some(value.parse()?),
            "--studio-port" => studio_port = Some(value.parse()?),
            _ => bail!("unknown sandbox option {flag}"),
        }
    }
    let state = state.context("--state is required")?;
    ensure!(state.is_absolute(), "--state must be absolute");
    Ok(Options {
        state,
        openshell,
        images,
        access,
        gateway_port: gateway_port.context("--gateway-port is required")?,
        access_port: access_port.context("--access-port is required")?,
        studio_port: studio_port.context("--studio-port is required")?,
    })
}

/// `system sandbox <prepare|enroll|migrate-keys> ...`
pub fn run(args: &[String]) -> Result<Value> {
    match args.first().map(String::as_str) {
        Some("prepare") => prepare(&options(&args[1..])?),
        Some("enroll") => enroll(&options(&args[1..])?),
        Some("migrate-keys") => crypto_sessions::migrate(&options(&args[1..])?),
        _ => bail!(
            "usage: system sandbox <prepare|enroll|migrate-keys> --state DIR --gateway-port N --access-port N --studio-port N"
        ),
    }
}

fn root(state: &Path) -> PathBuf {
    state.join("config/sandbox")
}

fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("private file has no parent")?;
    private_dir(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o600))?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// How sandbox supervisors reach the gateway, which listens only on loopback.
///
/// Docker Desktop and OrbStack run containers in a VM and forward
/// `host.docker.internal` to the Mac's loopback, so supervisors use a bridge
/// network. Docker Engine on Linux runs containers on this host: a bridge
/// network cannot reach loopback, so supervisors share the host network and
/// dial the gateway on 127.0.0.1. Workloads stay without networking either way.
struct Networking {
    supervisor_mode: &'static str,
    gateway_host: &'static str,
}

const NETWORKING: Networking = if cfg!(target_os = "linux") {
    Networking {
        supervisor_mode: "host",
        gateway_host: "127.0.0.1",
    }
} else {
    Networking {
        supervisor_mode: "bridge",
        gateway_host: "host.docker.internal",
    }
};

/// What to install, or to fix, when Docker is missing or cannot be used.
struct DockerHelp {
    missing: &'static str,
    stopped: &'static str,
}

const DOCKER_HELP: DockerHelp = if cfg!(target_os = "linux") {
    DockerHelp {
        missing: "Docker is not installed. Install Docker Engine (https://docs.docker.com/engine/install/), add your user to the docker group, sign in again and run the installer again",
        stopped: "Docker is installed, but this user cannot use it. Start Docker (sudo systemctl start docker), add your user to the docker group (sudo usermod -aG docker $USER), sign in again and run the installer again",
    }
} else {
    DockerHelp {
        missing: "Docker is not installed. Install Docker Desktop (https://www.docker.com/products/docker-desktop/) and run the installer again",
        stopped: "Docker is installed but not running. Start Docker Desktop and run the installer again",
    }
};

/// The Docker CLI the user has, from PATH or the usual install locations.
pub fn docker_cli() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path_hits = std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("docker"))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    path_hits
        .into_iter()
        .chain(DOCKER_CANDIDATES.iter().map(PathBuf::from))
        .chain(home.map(|home| home.join(".orbstack/bin/docker")))
        .find(|candidate| candidate.is_file())
}

fn docker(cli: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(cli)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run {}", cli.display()))?;
    ensure!(
        output.status.success(),
        "docker {} failed: {}",
        args.first().copied().unwrap_or_default(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The running Docker engine's local socket, or a plain-language error.
pub fn docker_socket() -> Result<(PathBuf, PathBuf)> {
    let cli = docker_cli().context(DOCKER_HELP.missing)?;
    docker(&cli, &["info", "--format", "{{.ServerVersion}}"]).context(DOCKER_HELP.stopped)?;
    let host = docker(
        &cli,
        &[
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
        ],
    )?;
    let socket = host
        .strip_prefix("unix://")
        .context("the active Docker context must use a local socket")?;
    Ok((cli, PathBuf::from(socket)))
}

/// The gateway version used to select its supported configuration.
fn gateway_version_text(gateway: &Path) -> String {
    let output = Command::new(gateway)
        .arg("--version")
        .stdin(Stdio::null())
        .output();
    output
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default()
}

/// Require the managed release that enforces P384 SSH and ES384 signing.
/// Unknown or older gateways must be upgraded before generating local identities.
fn gateway_host_key_setting(text: &str) -> Result<&'static str> {
    let supported = text
        .split_whitespace()
        .nth(1)
        .and_then(|version| version.split_once("-system."))
        .and_then(|(_, revision)| revision.parse::<u64>().ok())
        .zip(gateway_version(text))
        .is_some_and(|(revision, version)| (version, revision) >= ((0, 1, 11), 17));
    ensure!(
        supported,
        "local sandbox requires managed OpenShell 0.1.11-system.17 or newer"
    );
    Ok("ssh_host_key_algorithm = \"p384\"\n")
}

/// `openshell-gateway 0.1.6-system.6` -> (0, 1, 6).
fn gateway_version(text: &str) -> Option<(u64, u64, u64)> {
    let word = text.split_whitespace().nth(1)?;
    let mut parts = word
        .split(['-', '+'])
        .next()?
        .split('.')
        .map(|part| part.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

fn find_executable(root: &Path, name: &str) -> Result<PathBuf> {
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() && entry.file_name() == name {
                return Ok(entry.path());
            }
        }
    }
    bail!("{name} is missing from {}", root.display())
}

/// The identity service reports ready before its launcher has written every
/// installation principal, so wait briefly for the file.
fn identity(state: &Path, file: &str) -> Result<system_identity::ServiceClient> {
    let path = state.join("config/studio-identity").join(file);
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match system_identity::ServiceClient::load(&path) {
            Ok(identity) => return Ok(identity),
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(500)),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("installation identity {file} is unavailable"));
            }
        }
    }
}

/// Whether the installed sandbox access loads owner images on first use. An older build
/// does not know `--capabilities` and exits without listing it.
fn access_loads_images(access: &Path) -> bool {
    Command::new(access.join("bin/system-sandbox-access"))
        .arg("--capabilities")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|line| line == "local-images")
        })
}

/// Whether Docker keeps images in the containerd store, where a loaded image is known
/// by its manifest digest rather than its configuration ID.
fn containerd_store(cli: &Path) -> Result<bool> {
    Ok(docker(
        cli,
        &[
            "info",
            "--format",
            "{{range .DriverStatus}}{{index . 1}} {{end}}",
        ],
    )?
    .contains("io.containerd.snapshotter"))
}

/// The tag an owner image gets, so a dangling-image prune (`docker image prune`)
/// keeps it: Docker loads a saved image without a tag. Sandbox access tags an image
/// it loads the same way (`local_tag` in `system-sandbox-access`).
fn local_tag(image: &str) -> Option<String> {
    let hex = image.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("hamster-local/sandbox:{hex}"))
}

/// Tags an owner image in Docker. A failed tag is reported and does not stop the
/// start: the image runs, and sandbox access loads it again if it is removed.
fn tag_image(cli: &Path, image: &str) {
    if let Some(tag) = local_tag(image)
        && let Err(error) = docker(cli, &["image", "tag", image, &tag])
    {
        eprintln!("Could not tag the sandbox image {image}: {error:#}");
    }
}

/// Loaded owner images: `images.json` maps `thread-minion` and `team-workspace`
/// to a saved image tar, its image ID and, optionally, the manifest digest of
/// the saved image. Docker's classic image store names a loaded image by its
/// image ID; the containerd image store (the default for new Docker Engine
/// installs) names it by its manifest digest. Each image in Docker gets its
/// [`local_tag`]. Returns the names this Docker uses for the thread and workspace
/// images and, when sandbox access loads images itself (`access_loads`), the
/// archive of each image it loads when a sandbox needs it: the thread image, left
/// unloaded for its first sandbox, and the workspace image, loaded again if it
/// leaves Docker.
fn load_images(
    cli: &Path,
    images: &Path,
    access_loads: bool,
) -> Result<(String, String, BTreeMap<String, PathBuf>)> {
    let index: Value = serde_json::from_slice(&fs::read(images.join("images.json"))?)
        .context("invalid sandbox image index")?;
    let digest = |value: &Value| {
        value
            .as_str()
            .filter(|id| id.starts_with("sha256:") && id.len() == 71)
            .map(str::to_owned)
    };
    let mut ids = Vec::new();
    let mut archives = BTreeMap::new();
    for name in ["thread-minion", "team-workspace"] {
        let entry = &index[name];
        let accepted: Vec<String> = [digest(&entry["id"]), digest(&entry["manifest"])]
            .into_iter()
            .flatten()
            .collect();
        ensure!(digest(&entry["id"]).is_some(), "{name} image ID missing");
        let present = |cli: &Path| {
            accepted.iter().find(|id| {
                docker(cli, &["image", "inspect", "--format", "{{.Id}}", id])
                    .is_ok_and(|found| &found == *id)
            })
        };
        let tar = images.join(
            entry["file"]
                .as_str()
                .with_context(|| format!("{name} image file missing"))?,
        );
        let found = match present(cli) {
            Some(id) => {
                tag_image(cli, id);
                id.clone()
            }
            None if access_loads && name == "thread-minion" => {
                // Docker names the image by its manifest digest in the containerd
                // store, by its configuration ID otherwise.
                match containerd_store(cli)? {
                    true => digest(&entry["manifest"]),
                    false => digest(&entry["id"]),
                }
                .with_context(|| format!("{name} image reference missing"))?
            }
            None => {
                eprintln!("Loading the {name} sandbox image into Docker…");
                docker(cli, &["load", "--quiet", "--input", &tar.to_string_lossy()])?;
                let id = present(cli)
                    .with_context(|| format!("{name} image identity differs after load"))?
                    .clone();
                tag_image(cli, &id);
                id
            }
        };
        if access_loads {
            archives.insert(found.clone(), tar);
        }
        ids.push(found);
    }
    Ok((ids[0].clone(), ids[1].clone(), archives))
}

fn openssl(args: &[&str]) -> Result<()> {
    let output = Command::new("/usr/bin/openssl")
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    ensure!(
        output.status.success(),
        "local operator certificate generation failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// Gateway listener TLS, JWT keys and the operator client certificate only access holds.
fn pki(gateway: &Path, tls: &Path) -> Result<()> {
    if !tls.join("ca.crt").is_file() {
        private_dir(tls)?;
        let output = Command::new(gateway)
            .args(["generate-certs", "--output-dir"])
            .arg(tls)
            .args(["--server-san", NETWORKING.gateway_host])
            .stdin(Stdio::null())
            .output()?;
        ensure!(
            output.status.success(),
            "OpenShell certificate generation failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    crypto::refresh_signer(tls)?;
    let operator = tls.join("operator");
    if operator.join("tls.crt").is_file() {
        return Ok(());
    }
    private_dir(&operator)?;
    let key = operator.join("tls.key");
    let csr = operator.join("request.csr");
    let extensions = operator.join("extensions.cnf");
    private_file(
        &extensions,
        b"basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n",
    )?;
    let path = |p: &Path| p.to_string_lossy().into_owned();
    openssl(&[
        "ecparam",
        "-name",
        "secp384r1",
        "-genkey",
        "-noout",
        "-out",
        &path(&key),
    ])?;
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    openssl(&[
        "req",
        "-new",
        "-sha384",
        "-key",
        &path(&key),
        "-subj",
        "/CN=System local operator/OU=operator",
        "-out",
        &path(&csr),
    ])?;
    openssl(&[
        "x509",
        "-req",
        "-in",
        &path(&csr),
        "-CA",
        &path(&tls.join("ca.crt")),
        "-CAkey",
        &path(&tls.join("ca.key")),
        "-CAcreateserial",
        "-days",
        "3650",
        "-sha384",
        "-extfile",
        &path(&extensions),
        "-out",
        &path(&operator.join("tls.crt")),
    ])?;
    Ok(())
}

fn prepare(options: &Options) -> Result<Value> {
    let root = root(&options.state);
    private_dir(&root)?;
    eprintln!("Checking Docker…");
    let (cli, socket) = docker_socket()?;
    let openshell = options
        .openshell
        .as_deref()
        .context("--openshell is required")?;
    let gateway = find_executable(openshell, "openshell-gateway")?;
    // From OpenShell 0.1.11 the gateway starts the Docker compute driver as a separate
    // program from its own directory; earlier gateways (the Mac's 0.1.6) run it inside.
    let gateway_version_text = gateway_version_text(&gateway);
    let host_key_setting = gateway_host_key_setting(&gateway_version_text)?;
    ensure!(
        gateway_version(&gateway_version_text).is_some_and(|version| version < (0, 1, 11))
            || gateway.with_file_name("openshell-driver-docker").is_file(),
        "openshell-driver-docker must sit beside {}",
        gateway.display()
    );
    let (thread_image, workspace_image, archives) = load_images(
        &cli,
        options.images.as_deref().context("--images is required")?,
        options.access.as_deref().is_some_and(access_loads_images),
    )?;
    let (runtime_image, supervisor_image) = runtime_images::load(&cli, openshell)?;
    let tls = root.join("tls");
    pki(&gateway, &tls)?;

    let studio = identity(&options.state, "studio-identity.json")?;
    let policy_file = options
        .state
        .join("config/studio-identity/network-policy-identity.json");
    let policy = identity(&options.state, "network-policy-identity.json")?;
    let t = tls.display();
    // The sandbox label includes the gateway port, so separate installations never
    // adopt each other's sandboxes.
    let config = format!(
        r#"[openshell]
version = 2
[openshell.gateway]
name = "{GATEWAY_NAME}"
bind_address = "127.0.0.1:{port}"
compute_driver = "docker"
{host_key_setting}guest_tls_ca = "{t}/ca.crt"
[openshell.gateway.tls]
cert_path = "{t}/server/tls.crt"
key_path = "{t}/server/tls.key"
client_ca_path = "{t}/ca.crt"
[openshell.gateway.mtls_auth]
enabled = true
operator_enabled = true
[openshell.gateway.gateway_jwt]
signing_key_path = "{t}/jwt/signing.pem"
public_key_path = "{t}/jwt/public.pem"
kid_path = "{t}/jwt/kid"
gateway_id = "{GATEWAY_NAME}"
ttl_secs = 300
[openshell.gateway.oidc]
issuer = {issuer}
audience = {audience}
roles_claim = "aud"
user_role = "system-runtime"
admin_role = "system-operator"
scopes_claim = ""
federation_registry_url = "http://127.0.0.1:{access}/v1/federation/issuers"
dangerously_allow_insecure_http = true
[openshell.drivers.docker]
socket_path = {socket}
sandbox_label = "{GATEWAY_NAME}-{port}"
supervisor_network_mode = "{mode}"
grpc_endpoint = "https://{gateway_host}:{port}"
default_image = "{DEFAULT_IMAGE}"
sandbox_runtime_image = "{runtime_image}"
supervisor_image = "{supervisor_image}"
enable_bind_mounts = false
"#,
        port = options.gateway_port,
        host_key_setting = host_key_setting,
        mode = NETWORKING.supervisor_mode,
        gateway_host = NETWORKING.gateway_host,
        access = options.access_port,
        issuer = serde_json::to_string(studio.principal().issuer())?,
        audience = serde_json::to_string(studio.audience())?,
        socket = serde_json::to_string(&socket.to_string_lossy())?,
    );
    private_file(&root.join("gateway.toml"), config.as_bytes())?;
    private_dir(&root.join("gateway-state"))?;

    let policies = root.join("policies");
    private_file(
        &policies.join("thread-minion.yaml"),
        THREAD_POLICY.as_bytes(),
    )?;
    private_file(
        &policies.join("team-workspace.yaml"),
        WORKSPACE_POLICY.as_bytes(),
    )?;
    let token = root.join("provisioner-token");
    if !token.is_file() {
        let value = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        private_file(&token, value.as_bytes())?;
    }
    let access_state = root.join("access-state");
    private_dir(&access_state)?;
    let mut access = json!({
        "deployment_profile": "local",
        "provider_execution_scope": "process",
        "instance_id": TENANT,
        "listen": format!("127.0.0.1:{}", options.access_port),
        "issuer": policy.principal().issuer(),
        "audience": policy.audience(),
        "gateway_endpoint": format!("https://127.0.0.1:{}", options.gateway_port),
        "sandbox_image": DEFAULT_IMAGE,
        "owner_placements": [
            {"template": "thread-minion", "image": thread_image, "resources": "owner-4cpu-8gib",
             "policy_file": policies.join("thread-minion.yaml")},
            {"template": "team-workspace", "image": workspace_image, "resources": "owner-4cpu-8gib",
             "policy_file": policies.join("team-workspace.yaml")},
        ],
        "studio_endpoint_template": format!("http://127.0.0.1:{}/internal/sandbox/authorize", options.studio_port),
        "google_audience": "",
        "provisioner_emails": [],
        "local_provisioner_token_file": token,
        "state_dir": access_state,
        "service_identity_file": policy_file,
        "policy_identity_file": policy_file,
        "private_ca_file": tls.join("ca.crt"),
        "admin_client_cert_file": tls.join("operator/tls.crt"),
        "admin_client_key_file": tls.join("operator/tls.key"),
    });
    if !archives.is_empty() {
        // The thread image is about 7.5 GB in Docker that only deliveries need: the
        // first one loads it. A workspace image removed from Docker is loaded again.
        access["local_images"] = json!({"docker_cli": cli, "docker_socket": socket,
            "archives": archives});
    }
    private_file(
        &root.join("access.json"),
        &serde_json::to_vec_pretty(&access)?,
    )?;
    let receipt = json!({"schemaVersion": 1, "gateway": GATEWAY_NAME, "docker_socket": socket,
        "thread_image": thread_image, "workspace_image": workspace_image});
    private_file(
        &root.join("prepared.json"),
        &serde_json::to_vec_pretty(&receipt)?,
    )?;
    Ok(receipt)
}

fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(120))
        .build()?)
}

/// Enrolls the local tenant: its workspace, the runtime, sandbox-owner and Studio
/// principals, and their gateway memberships. Retrying is idempotent.
fn enroll(options: &Options) -> Result<Value> {
    let root = root(&options.state);
    let origin = format!("http://127.0.0.1:{}", options.access_port);
    let http = client()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if http
            .get(format!("{origin}/ready"))
            .send()
            .is_ok_and(|response| response.status().is_success())
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "sandbox access did not become ready; inspect sandbox-access.log"
        );
        thread::sleep(Duration::from_millis(500));
    }
    let runtime = identity(&options.state, "runtime-identity.json")?;
    let owner = identity(&options.state, "sandbox-owner-identity.json")?;
    let studio = identity(&options.state, "studio-identity.json")?;
    let token = fs::read_to_string(root.join("provisioner-token"))?;
    let body = json!({
        "identity": {
            "principal": runtime.principal(),
            "audience": runtime.audience(),
            "owner_subject": owner.principal().subject(),
            "studio_subject": studio.principal().subject(),
        },
        "studio_endpoint": format!("http://127.0.0.1:{}/internal/sandbox/authorize", options.studio_port),
    });
    let response = http
        .put(format!("{origin}/v1/tenants/{TENANT}/workspace"))
        .bearer_auth(token.trim())
        .json(&body)
        .send()?;
    let status = response.status();
    let text = response.text().unwrap_or_default();
    ensure!(
        status.is_success(),
        "enrolling the local sandbox workspace returned {status}: {}",
        text.chars().take(300).collect::<String>()
    );
    let receipt = json!({"schemaVersion": 1, "tenant": TENANT, "enrolled": true});
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(root.join("enrolled.json"))?;
    file.write_all(&serde_json::to_vec_pretty(&receipt)?)?;
    Ok(receipt)
}

#[cfg(test)]
mod gateway_tests {
    use super::{gateway_host_key_setting, gateway_version, openssl, pki};

    #[test]
    fn gateway_requires_the_strong_managed_release() {
        for version in ["0.1.11-system.17", "0.1.12-system.1"] {
            let setting =
                gateway_host_key_setting(&format!("openshell-gateway {version}\n")).unwrap();
            let parsed: toml::Value = setting.parse().unwrap();
            assert_eq!(parsed["ssh_host_key_algorithm"].as_str(), Some("p384"));
        }
        for version in [
            "0.1.6-system.6",
            "0.1.11-system.15",
            "0.1.11-system.16",
            "0.1.11",
            "garbage",
        ] {
            assert!(gateway_host_key_setting(&format!("openshell-gateway {version}\n")).is_err());
        }
    }

    #[test]
    fn new_operator_certificate_uses_p384_and_preserves_installed_material() {
        use std::{fs, path::Path, process::Command};

        let directory = tempfile::tempdir().unwrap();
        let tls = directory.path();
        let ca_key = tls.join("ca.key");
        let ca_cert = tls.join("ca.crt");
        openssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            ca_key.to_str().unwrap(),
        ])
        .unwrap();
        openssl(&[
            "req",
            "-new",
            "-x509",
            "-key",
            ca_key.to_str().unwrap(),
            "-subj",
            "/CN=Retained installation CA",
            "-days",
            "1",
            "-out",
            ca_cert.to_str().unwrap(),
        ])
        .unwrap();
        let retained_ca = fs::read(&ca_cert).unwrap();
        let retained_ca_key = fs::read(&ca_key).unwrap();
        let unused_gateway = Path::new("/unused-existing-ca-gateway");
        pki(unused_gateway, tls).unwrap();

        let operator = tls.join("operator");
        let certificate = operator.join("tls.crt");
        let key = operator.join("tls.key");
        let inspect = |args: &[&str]| {
            let output = Command::new("/usr/bin/openssl")
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        assert!(
            inspect(&["pkey", "-in", key.to_str().unwrap(), "-text_pub", "-noout"])
                .contains("secp384r1")
        );
        let details = inspect(&[
            "x509",
            "-in",
            certificate.to_str().unwrap(),
            "-text",
            "-noout",
        ]);
        assert!(details.contains("ecdsa-with-SHA384"));
        assert!(details.contains("TLS Web Client Authentication"));
        inspect(&[
            "verify",
            "-purpose",
            "sslclient",
            "-CAfile",
            ca_cert.to_str().unwrap(),
            certificate.to_str().unwrap(),
        ]);

        let retained_certificate = fs::read(&certificate).unwrap();
        let retained_key = fs::read(&key).unwrap();
        pki(unused_gateway, tls).unwrap();
        assert_eq!(fs::read(ca_cert).unwrap(), retained_ca);
        assert_eq!(fs::read(ca_key).unwrap(), retained_ca_key);
        assert_eq!(fs::read(certificate).unwrap(), retained_certificate);
        assert_eq!(fs::read(key).unwrap(), retained_key);
    }

    #[test]
    fn reads_the_gateway_version_that_decides_on_a_separate_driver() {
        assert_eq!(
            gateway_version("openshell-gateway 0.1.6-system.6\n"),
            Some((0, 1, 6))
        );
        assert_eq!(
            gateway_version("openshell-gateway 0.1.11-system.2"),
            Some((0, 1, 11))
        );
        assert!(gateway_version("openshell-gateway 0.1.11-system.2").unwrap() >= (0, 1, 11));
        assert!(gateway_version("openshell-gateway 0.1.6").unwrap() < (0, 1, 11));
        assert_eq!(gateway_version("garbage"), None);
    }
}
