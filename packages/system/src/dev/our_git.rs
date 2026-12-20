//! An optional Our Git for the stack, in the same shape as an own instance and a
//! hosted tenant: Studio serves `/git/` and starts the Git service (WALGIT) as its
//! own child process. This module installs the pinned Git service program, gives
//! Studio its settings, and keeps its repositories in the stack's RustFS.
//! `SUPABUILD_DEV_OUR_GIT=1` enables it; setting `STUDIO_OUR_GIT_URL` uses another
//! host instead. It never blocks the rest of the stack: if it cannot be prepared,
//! Studio runs without Our Git.
//!
//! Thread sandboxes in Docker must reach `/git/`, Studio listens on loopback only,
//! and an Our Git credential may not go to a loopback or link-local address. A
//! small edge therefore publishes on a private address of this machine and passes
//! only `/git/` to Studio; without such an address Our Git is skipped. It prefers the
//! container runtime's own bridge network (OrbStack's `bridge100`), whose address
//! stays when the machine joins another network, over the LAN address: sandboxes keep
//! the address they started with, and a LAN address that went away left every one of
//! them without Git (1 Dec 2026).
use super::{
    layout::{Layout, ports, slot},
    s3,
    secrets::{Secrets, private_dir, private_file, token},
    services::{docker, running, wait},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// The edge, the same image distribution pins for its web server.
const EDGE_IMAGE: &str = "docker.io/nginxinc/nginx-unprivileged@sha256:7377697a821c131a924a7105fafbe7414db4e9fcc77a6f08f776f33f141ec3f8";
/// The Git service's bucket in the stack's RustFS, apart from the knowledge bucket.
const BUCKET: &str = "supabuild-dev-our-git";
/// The Git service needs this Git or newer.
const MINIMUM_GIT: (u32, u32) = (2, 47);

/// The container that ran WALGIT before Studio started it. Removed on start; the
/// name still labels its kept data volume and old network.
pub fn container() -> String {
    slot().container("our-git")
}

fn edge() -> String {
    slot().container("our-git-edge")
}

/// Passes `/git/` to Studio unchanged, streaming packs, and nothing else: no other
/// Studio route leaves this machine. Studio does every Git check itself.
fn edge_config(studio_port: u16) -> String {
    format!(
        r#"server {{
    listen 8080;
    client_max_body_size 0;
    location /git/ {{
        proxy_pass http://host.docker.internal:{studio_port};
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_request_buffering off;
        proxy_buffering off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }}
    location / {{
        return 404;
    }}
}}
"#
    )
}

/// Generated once per slot. Source administers repositories and merges; Delivery
/// only writes, as Studio requires distinct principals for the two.
#[derive(Serialize, Deserialize)]
struct Tokens {
    source: String,
    delivery: String,
    #[serde(default)]
    read: String,
}

/// What Studio needs to serve Our Git and start the Git service.
pub struct OurGit {
    address: Ipv4Addr,
    tokens: Tokens,
    program: PathBuf,
    cache: PathBuf,
    store_access: String,
    store_secret: String,
}

impl OurGit {
    pub fn url(&self) -> String {
        format!("http://{}:{}/git/", self.address, ports().our_git)
    }

    pub fn studio_environment(&self) -> Vec<(&'static str, String)> {
        let path = |path: &Path| path.to_string_lossy().into_owned();
        vec![
            ("STUDIO_OUR_GIT_URL", self.url()),
            ("SYSTEM_TEAM_MANAGED_OUR_GIT", "1".into()),
            (
                "STUDIO_OUR_GIT_ALLOWED_IPS",
                format!("[\"{}\"]", self.address),
            ),
            ("STUDIO_OUR_GIT_MERGE_TOKEN", self.tokens.source.clone()),
            ("STUDIO_OUR_GIT_READ_TOKEN", self.tokens.read.clone()),
            (
                "STUDIO_OUR_GIT_DELIVERY_TOKEN",
                self.tokens.delivery.clone(),
            ),
            // Enrollment stores the delivery credential for threads.
            ("STUDIO_OUR_GIT_ENROLL_TOKEN", self.tokens.delivery.clone()),
            // Studio serves `/git/` itself. It starts the Git service on this loopback
            // address and verifies each credential there; these principals are the
            // installation's own.
            ("STUDIO_OUR_GIT_PROGRAM", path(&self.program)),
            (
                "STUDIO_GIT_AUTH_URL",
                format!("http://{}/_auth/me", loopback()),
            ),
            (
                "STUDIO_GIT_SERVICE_PRINCIPALS_JSON",
                r#"["source","delivery","read"]"#.into(),
            ),
            (
                "STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON",
                r#"["source"]"#.into(),
            ),
            // The Git service's own settings, which Studio passes on unchanged. The
            // store keys have their own names so that no other S3 client reads them.
            ("WALGIT__STORE__BACKEND", "s3".into()),
            ("WALGIT__STORE__BUCKET", BUCKET.into()),
            ("WALGIT__STORE__S3__ENDPOINT", store_endpoint()),
            ("WALGIT__STORE__S3__REGION", "us-east-1".into()),
            ("WALGIT__STORE__S3__FORCE_PATH_STYLE", "true".into()),
            (
                "WALGIT__STORE__S3__ACCESS_KEY_ENV",
                "SUPABUILD_DEV_OUR_GIT_STORE_ACCESS_KEY".into(),
            ),
            (
                "WALGIT__STORE__S3__SECRET_KEY_ENV",
                "SUPABUILD_DEV_OUR_GIT_STORE_SECRET_KEY".into(),
            ),
            (
                "SUPABUILD_DEV_OUR_GIT_STORE_ACCESS_KEY",
                self.store_access.clone(),
            ),
            (
                "SUPABUILD_DEV_OUR_GIT_STORE_SECRET_KEY",
                self.store_secret.clone(),
            ),
            ("WALGIT__CACHE__DIR", path(&self.cache)),
            ("WALGIT__CACHE__MAX_BYTES", "1GiB".into()),
        ]
    }
}

/// Where Studio, and only this machine, reaches the Git service directly.
fn loopback() -> String {
    format!("127.0.0.1:{}", ports().our_git)
}

fn store_endpoint() -> String {
    format!("http://127.0.0.1:{}", ports().rustfs)
}

/// Prepare Our Git when enabled and no external host is configured. A failure is
/// reported and leaves the stack without Our Git.
pub fn ensure(layout: &Layout, secrets: &Secrets) -> Option<OurGit> {
    if env::var("SUPABUILD_DEV_OUR_GIT").map_or(true, |value| value != "1")
        || env::var_os("STUDIO_OUR_GIT_URL").is_some()
    {
        return None;
    }
    match start(layout, secrets) {
        Ok(our_git) => our_git,
        Err(error) => {
            eprintln!("[dev] Our Git is unavailable; Studio runs without it: {error:#}");
            None
        }
    }
}

fn start(layout: &Layout, secrets: &Secrets) -> Result<Option<OurGit>> {
    let candidates = candidate_addresses();
    if candidates.is_empty() {
        eprintln!(
            "[dev] Our Git skipped: this machine has no private LAN address that both Studio and \
             sandboxes can reach. Set STUDIO_OUR_GIT_URL to use another host."
        );
        return Ok(None);
    }
    require_git()?;
    let directory = layout.path("our-git");
    private_dir(&directory)?;
    let tokens = tokens(&directory.join("tokens.json"))?;
    let program = install(layout, &directory)?;
    retire_previous(&directory)?;
    let cache = directory.join("cache");
    private_dir(&cache)?;
    s3::ensure_bucket(&store_endpoint(), secrets, BUCKET)?;
    // The edge's unprivileged user must read its configuration.
    let edge_config_directory = directory.join("edge");
    fs::create_dir_all(&edge_config_directory)?;
    fs::set_permissions(&edge_config_directory, fs::Permissions::from_mode(0o755))?;
    let edge_file = edge_config_directory.join("default.conf");
    fs::write(&edge_file, edge_config(ports().studio))?;
    fs::set_permissions(&edge_file, fs::Permissions::from_mode(0o644))?;
    let address = publish_edge(&candidates, &edge_config_directory)?;
    eprintln!("==> Our Git for sandboxes on {address}:{}", ports().our_git);
    Ok(Some(OurGit {
        address,
        tokens,
        program,
        cache,
        store_access: secrets.s3_access_key.clone(),
        store_secret: secrets.s3_secret_key.clone(),
    }))
}

fn require_git() -> Result<()> {
    let output = Command::new("git").arg("--version").output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !git_is_new_enough(&text) {
        bail!(
            "Our Git needs Git {}.{} or newer on PATH; found `{}`",
            MINIMUM_GIT.0,
            MINIMUM_GIT.1,
            text.trim()
        );
    }
    Ok(())
}

/// `git version 2.54.0 (Apple Git-157)` and the like.
fn git_is_new_enough(version: &str) -> bool {
    let mut numbers = version
        .split_whitespace()
        .nth(2)
        .unwrap_or("")
        .split('.')
        .map(|part| part.parse::<u32>().ok());
    matches!(
        (numbers.next().flatten(), numbers.next().flatten()),
        (Some(major), Some(minor)) if (major, minor) >= MINIMUM_GIT
    )
}

/// The package distribution pins for this machine: its release tag, file name and digest.
struct Package {
    tag: String,
    name: String,
    sha256: String,
}

fn package(tracks: &serde_json::Value) -> Result<Package> {
    let target = match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "local-darwin-arm64",
        // ponytail: the Linux package has a different layout that is not verified
        // here. Add it when a Linux developer needs the local Our Git.
        (os, arch) => bail!(
            "the local Our Git has no package for {os}/{arch}; set STUDIO_OUR_GIT_URL to use \
             another host"
        ),
    };
    let artifact =
        &tracks["tracks"]["developer-preview"]["components"]["walgit"]["artifacts"][target];
    let (Some(uri), Some(sha256)) = (artifact["uri"].as_str(), artifact["sha256"].as_str()) else {
        bail!("distribution/tracks.json names no Our Git package for {target}");
    };
    // https://github.com/<owner>/<repository>/releases/download/<tag>/<name>, or the same
    // release's file at https://dl.tryhamster.dev/releases/<tag>/<name>, where the tracks now
    // point. Both are one release of RELEASES: it is downloaded from there by tag and name.
    let mut parts = uri.rsplit('/');
    let (Some(name), Some(tag)) = (parts.next(), parts.next()) else {
        bail!("the Our Git package address is not a release download");
    };
    let plain = |text: &str| {
        !text.is_empty()
            && !text.starts_with('-')
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let release = [
        format!("https://github.com/{RELEASES}/releases/download/{tag}/{name}"),
        format!("https://{DOWNLOADS}/releases/{tag}/{name}"),
    ];
    if !release.iter().any(|address| address == uri)
        || !plain(tag)
        || !plain(name)
        || sha256.len() != 64
        || !sha256.chars().all(|c| c.is_ascii_hexdigit())
    {
        bail!("the Our Git package address is not a System release download");
    }
    Ok(Package {
        tag: tag.into(),
        name: name.into(),
        sha256: sha256.into(),
    })
}

/// The private repository whose releases hold the package.
const RELEASES: &str = "gethamster/system";
/// The public download host that serves the same releases' files.
const DOWNLOADS: &str = "dl.tryhamster.dev";

/// Install the pinned package once per digest and return the program Studio starts.
fn install(layout: &Layout, directory: &Path) -> Result<PathBuf> {
    let tracks = fs::read(layout.system.join("distribution/tracks.json"))
        .context("read distribution/tracks.json")?;
    let package = package(&serde_json::from_slice(&tracks)?)?;
    let home = directory.join(format!("package-{}", &package.sha256[..16]));
    if !home.join("bin/walgit").exists() {
        eprintln!("==> Download {}", package.name);
        let download = directory.join("download");
        let _ = fs::remove_dir_all(&download);
        private_dir(&download)?;
        // The release is private: the GitHub CLI downloads it with the developer's sign-in.
        let status = Command::new("gh")
            .args(["release", "download", &package.tag, "-R", RELEASES, "-p"])
            .arg(&package.name)
            .arg("-D")
            .arg(&download)
            .status()
            .context("run `gh` (the GitHub CLI)")?;
        if !status.success() {
            bail!("the Our Git package did not download; run `gh auth login` and try again");
        }
        let archive = download.join(&package.name);
        let actual: String = Sha256::digest(fs::read(&archive)?)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if actual != package.sha256 {
            bail!("{} does not match the pinned digest", package.name);
        }
        let unpacked = download.join("unpacked");
        fs::create_dir(&unpacked)?;
        let status = Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&unpacked)
            .status()?;
        if !status.success() || !unpacked.join("bin/walgit").exists() {
            bail!("extracting {} failed", package.name);
        }
        let _ = fs::remove_dir_all(&home);
        fs::rename(&unpacked, &home)?;
        fs::remove_dir_all(&download)?;
    }
    let program = directory.join("walgit");
    let bin = home.join("bin");
    // A package can include GNU sort built for a newer macOS than WALGIT.
    // Only the Git child sees the substitute. Leave the verified package intact.
    let tools = if runs_gnu_sort(&bin.join("sort")) {
        String::new()
    } else {
        if !runs_gnu_sort(Path::new("gsort")) {
            bail!(
                "The bundled sort cannot run on this Mac. Install GNU coreutils with `brew install coreutils` and restart the stack."
            );
        }
        let tools = directory.join("gnu-sort");
        private_dir(&tools)?;
        let sort = tools.join("sort");
        private_file(&sort, b"#!/bin/sh\nexec gsort \"$@\"\n")?;
        fs::set_permissions(&sort, fs::Permissions::from_mode(0o700))?;
        format!("{}:", tools.display())
    };
    fs::write(
        &program,
        format!(
            "#!/bin/sh\nPATH='{tools}{0}':\"$PATH\" exec '{0}/walgit' \"$@\"\n",
            bin.display()
        ),
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    Ok(program)
}

fn runs_gnu_sort(program: &Path) -> bool {
    Command::new(program)
        .arg("--version")
        .env("LC_ALL", "C")
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"sort (GNU coreutils)"))
}

/// Studio uses a Git service that already answers on its address. Remove what could
/// answer there from before: the container that ran WALGIT (its data volume is
/// kept), and a Git service whose Studio was stopped by force.
fn retire_previous(directory: &Path) -> Result<()> {
    let name = container();
    if docker(&["container", "inspect", &name]).is_ok() {
        eprintln!("[dev] removing {name}: Studio now starts Our Git (its data volume is kept)");
        docker(&["rm", "-f", &name])?;
    }
    // Only this slot's programs run from this directory.
    let pattern = format!("{}/package-", directory.display());
    let _ = Command::new("pkill")
        .args(["-KILL", "-f", &pattern])
        .status();
    Ok(())
}

fn tokens(path: &std::path::Path) -> Result<Tokens> {
    let mut tokens: Tokens = if path.exists() {
        serde_json::from_slice(&fs::read(path)?).context("read our-git/tokens.json")?
    } else {
        Tokens {
            source: token()?,
            delivery: token()?,
            read: String::new(),
        }
    };
    if !tokens.read.is_empty() {
        return Ok(tokens);
    }
    tokens.read = token()?;
    private_file(path, &serde_json::to_vec_pretty(&tokens)?)?;
    Ok(tokens)
}

/// Keep a running edge that `current` accepts, else (re)create it, copy its
/// configuration in and start it.
fn ensure_container(
    name: &str,
    current: impl Fn() -> bool,
    create: &[&str],
    config: (&Path, &str),
) -> Result<()> {
    let copy = || {
        let source = format!("{}/.", config.0.display());
        docker(&["cp", &source, &format!("{name}:{}", config.1)]).map(drop)
    };
    if docker(&["container", "inspect", name]).is_ok() {
        if current() {
            // The configuration may have changed since the container was created.
            copy()?;
            if running(name) {
                docker(&["restart", name])?;
            } else {
                docker(&["start", name])?;
            }
            return Ok(());
        }
        eprintln!("[dev] recreating {name}");
        docker(&["rm", "-f", name])?;
    }
    let label = slot().label();
    let mut args = vec![
        "create",
        "--name",
        name,
        "--restart",
        "unless-stopped",
        "--label",
        &label,
    ];
    args.extend(create);
    docker(&args).with_context(|| format!("{name} could not be created"))?;
    copy()?;
    docker(&["start", name])?;
    Ok(())
}

/// The edge publishes on `address`; a new address recreates it, as does an edge
/// from before Studio served `/git/`.
fn run_edge(address: Ipv4Addr, config: &Path) -> Result<()> {
    let name = edge();
    let publish = format!("{address}:{}", ports().our_git);
    let port = format!("{publish}:8080");
    let current = || {
        docker(&["port", &name, "8080/tcp"])
            .is_ok_and(|bindings| bindings.lines().any(|line| line.trim() == publish))
            && docker(&[
                "inspect",
                "--format",
                "{{ index .Config.Labels \"supabuild.our-git-edge\" }}",
                &name,
            ])
            .is_ok_and(|label| label.trim() == "studio")
    };
    ensure_container(
        &name,
        current,
        &[
            "--label",
            "supabuild.our-git-edge=studio",
            // ponytail: on Linux this reaches the Docker bridge address, where a
            // loopback-only Studio does not listen. Bind Studio there when a Linux
            // developer needs the local Our Git (the package is macOS only today).
            "--add-host",
            "host.docker.internal:host-gateway",
            "-p",
            &port,
            EDGE_IMAGE,
        ],
        (config, "/etc/nginx/conf.d"),
    )
}

/// How long the edge may take to come up on an address that is not the last one. The
/// image is already pulled and the container created when this wait starts, so it only
/// covers nginx starting: well under a second normally, a few seconds on a Docker VM that
/// is cold or under load (the Mac had a load of 30 on 18 Dec). 5 s would cut that close;
/// 15 s keeps a slow start from skipping a good address, and four skipped bridges still
/// cost less than the single 90 s wait that used to end Our Git.
const CANDIDATE_WAIT: Duration = Duration::from_secs(15);

/// What publishing the edge on one candidate address found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    /// The edge never answered on the address (a bridge whose address cannot be bound).
    NotUp,
    /// The edge answered on the host, but no container reaches it there.
    NotReached,
    Reached,
}

/// Publishes the edge on the first candidate that a container reaches, and returns it.
fn publish_edge(candidates: &[Ipv4Addr], config: &Path) -> Result<Ipv4Addr> {
    choose(candidates, |address, last| {
        run_edge(address, config)?;
        // The Git service itself starts with Studio; only the edge is up now.
        let up = || {
            let target = SocketAddr::new(IpAddr::V4(address), ports().our_git);
            TcpStream::connect_timeout(&target, Duration::from_millis(500)).is_ok()
        };
        if last {
            wait("Our Git edge", up)?;
            return Ok(Probe::Reached);
        }
        if !comes_up(CANDIDATE_WAIT, up) {
            return Ok(Probe::NotUp);
        }
        Ok(if reached_from_a_container(address) {
            Probe::Reached
        } else {
            Probe::NotReached
        })
    })
}

/// Tries the candidates in order and takes the first one a container reaches. A candidate
/// the edge does not start or come up on, or that no container reaches (a bridge of another
/// VM tool), is skipped. The last one, the LAN address, is used as before when none answers,
/// and an error there still ends Our Git. Slot 3, 18 Dec 2026: the second of five bridges
/// never came up, and giving up there left every sandbox without Git although later
/// addresses were never tried. One edge container serves every try: `run_edge` recreates
/// it on the next address, so a skipped address leaves nothing behind.
fn choose(
    candidates: &[Ipv4Addr],
    mut probe: impl FnMut(Ipv4Addr, bool) -> Result<Probe>,
) -> Result<Ipv4Addr> {
    for (index, &address) in candidates.iter().enumerate() {
        let last = index + 1 == candidates.len();
        let started = Instant::now();
        let probed = probe(address, last);
        let took = started.elapsed().as_secs_f64();
        match probed {
            Ok(Probe::Reached) => {
                eprintln!("[dev] Our Git is published on {address} (after {took:.1}s there)");
                return Ok(address);
            }
            Ok(Probe::NotReached) if last => {
                eprintln!("[dev] Our Git is published on {address}, the last address");
                return Ok(address);
            }
            Err(error) if last => return Err(error),
            Ok(Probe::NotReached) => eprintln!(
                "[dev] Containers do not reach {address} ({took:.1}s); trying the next address for Our Git"
            ),
            Ok(Probe::NotUp) => eprintln!(
                "[dev] The Our Git edge did not come up on {address} within {took:.1}s; trying the next address"
            ),
            Err(error) => eprintln!(
                "[dev] The Our Git edge could not start on {address} ({took:.1}s): {error:#}; trying the next address"
            ),
        }
    }
    bail!("no address for Our Git")
}

/// Whether `up` holds within `limit`, checked every half second.
fn comes_up(limit: Duration, mut up: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    loop {
        if up() {
            return true;
        }
        if started.elapsed() >= limit {
            return false;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// Whether a container reaches the edge at `address`: the edge asks itself through the
/// host, as a sandbox does. Any HTTP answer counts; `000` is no connection.
fn reached_from_a_container(address: Ipv4Addr) -> bool {
    let url = format!("http://{address}:{}/git/", ports().our_git);
    docker(&[
        "exec",
        &edge(),
        "curl",
        "-s",
        "-o",
        "/dev/null",
        "-m",
        "3",
        "-w",
        "%{http_code}",
        &url,
    ])
    .is_ok_and(|code| answered(&code))
}

fn answered(code: &str) -> bool {
    let code = code.trim();
    code.len() == 3 && code != "000" && code.bytes().all(|b| b.is_ascii_digit())
}

/// Where sandboxes may reach Our Git, most stable first: the container runtime's bridge
/// networks on this machine, then the LAN address this machine routes from.
fn candidate_addresses() -> Vec<Ipv4Addr> {
    let interfaces = Command::new("ifconfig")
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    let mut candidates = bridge_addresses(&interfaces);
    if let Some(address) = private_address() {
        candidates.retain(|candidate| *candidate != address);
        candidates.push(address);
    }
    candidates
}

/// The private IPv4 addresses of this machine's `bridgeN` interfaces in `ifconfig`
/// output: macOS container runtimes give their VM network one (OrbStack `bridge100`).
fn bridge_addresses(ifconfig: &str) -> Vec<Ipv4Addr> {
    let mut addresses = Vec::new();
    let mut bridge = false;
    for line in ifconfig.lines() {
        if !line.starts_with(char::is_whitespace) {
            let name = line.split(':').next().unwrap_or_default();
            bridge = name.strip_prefix("bridge").is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            });
            continue;
        }
        let mut words = line.split_whitespace();
        if bridge
            && words.next() == Some("inet")
            && let Some(Ok(address)) = words.next().map(str::parse::<Ipv4Addr>)
            && usable(address)
        {
            addresses.push(address);
        }
    }
    addresses
}

/// The private IPv4 address this machine routes from. Connecting a UDP socket
/// only selects the route; nothing is sent.
fn private_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if usable(ip) => Some(ip),
        _ => None,
    }
}

/// Studio accepts a plain-HTTP Our Git host only on an RFC 1918 address.
fn usable(ip: Ipv4Addr) -> bool {
    ip.is_private() && !ip.is_loopback() && !ip.is_link_local()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_lan_addresses_carry_credentials() {
        for ip in ["192.168.1.4", "10.0.0.7", "172.20.1.2"] {
            assert!(usable(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "169.254.1.1",
            "0.250.250.254",
            "8.8.8.8",
            "100.64.0.1",
        ] {
            assert!(!usable(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn a_runtime_bridge_comes_before_the_lan_address() {
        let ifconfig = "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384
\tinet 127.0.0.1 netmask 0xff000000
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 192.168.1.14 netmask 0xffffff00 broadcast 192.168.1.255
bridge100: flags=8a63<UP,BROADCAST,SMART,RUNNING,ALLMULTI,SIMPLEX,MULTICAST> mtu 1500
\tinet6 fe80::1%bridge100 prefixlen 64 scopeid 0x13
\tinet 192.168.139.3 netmask 0xfffffe00 broadcast 192.168.139.255
bridge0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
utun3: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1380
\tinet 100.64.0.2 --> 100.64.0.2 netmask 0xffffffff
bridgeX: flags=8863<UP> mtu 1500
\tinet 10.9.9.9 netmask 0xffffff00
";
        assert_eq!(
            bridge_addresses(ifconfig),
            [Ipv4Addr::new(192, 168, 139, 3)]
        );
        assert!(bridge_addresses("").is_empty());
    }

    #[test]
    fn an_address_the_edge_does_not_come_up_on_is_skipped_like_an_unreached_one() {
        let ips: Vec<Ipv4Addr> = [
            "192.168.139.3",
            "192.168.215.0",
            "192.168.107.0",
            "192.168.1.14",
        ]
        .iter()
        .map(|ip| ip.parse().unwrap())
        .collect();
        let run = |results: &[Probe]| {
            let mut tried = Vec::new();
            let chosen = choose(&ips, |address, last| {
                tried.push((address, last));
                Ok(results[tried.len() - 1])
            });
            (chosen.ok(), tried)
        };
        // Slot 3, 18 Dec: the first bridge is not reached and the second never comes up;
        // the third is still tried and taken.
        let (chosen, tried) = run(&[Probe::NotReached, Probe::NotUp, Probe::Reached]);
        assert_eq!(chosen, Some(ips[2]));
        assert_eq!(tried, [(ips[0], false), (ips[1], false), (ips[2], false)]);
        // The first address a container reaches is taken at once.
        let (chosen, tried) = run(&[Probe::Reached]);
        assert_eq!((chosen, tried.len()), (Some(ips[0]), 1));
        // When no bridge serves, the LAN address is used as before, and only it is last.
        let (chosen, tried) = run(&[
            Probe::NotUp,
            Probe::NotUp,
            Probe::NotReached,
            Probe::NotReached,
        ]);
        assert_eq!(chosen, Some(ips[3]));
        assert_eq!(tried.iter().filter(|(_, last)| *last).count(), 1);
        assert_eq!(tried.last(), Some(&(ips[3], true)));
        // An edge that cannot even start on an address is skipped the same way.
        let mut tried = 0;
        let chosen = choose(&ips, |address, _| {
            tried += 1;
            if address == ips[0] {
                bail!("port already allocated")
            }
            Ok(Probe::Reached)
        });
        assert_eq!((chosen.ok(), tried), (Some(ips[1]), 2));
        // A failure on the last address still stops Our Git, as it did.
        let mut calls = 0;
        let failed = choose(&ips, |_, last| {
            calls += 1;
            if last {
                bail!("edge did not start")
            } else {
                Ok(Probe::NotUp)
            }
        });
        assert!(failed.is_err());
        assert_eq!(calls, 4);
        assert!(choose(&[], |_, _| Ok(Probe::Reached)).is_err());
    }

    #[test]
    fn a_candidate_that_never_comes_up_gives_up_within_its_limit() {
        let mut checks = 0;
        assert!(comes_up(Duration::from_secs(5), || {
            checks += 1;
            checks == 2
        }));
        assert!(!comes_up(Duration::ZERO, || false));
    }

    #[test]
    fn only_an_http_answer_means_a_container_reached_the_edge() {
        for code in ["404", "401", "200\n"] {
            assert!(answered(code), "{code}");
        }
        for code in ["000", "", "curl: (7)", "4044"] {
            assert!(!answered(code), "{code}");
        }
    }

    #[test]
    fn the_edge_passes_only_git_to_studio() {
        let config = edge_config(28800);
        assert!(
            config.contains(
                "location /git/ {\n        proxy_pass http://host.docker.internal:28800;\n"
            )
        );
        assert!(config.contains("location / {\n        return 404;"));
        assert!(config.contains("proxy_request_buffering off;"));
        assert_eq!(config.matches("proxy_pass").count(), 1);
    }

    #[test]
    fn git_older_than_the_service_needs_is_refused() {
        assert!(git_is_new_enough("git version 2.54.0 (Apple Git-157)\n"));
        assert!(git_is_new_enough("git version 2.47.3"));
        assert!(git_is_new_enough("git version 3.0.0"));
        assert!(!git_is_new_enough("git version 2.39.5 (Apple Git-154)"));
        assert!(!git_is_new_enough(""));
    }

    #[test]
    fn the_package_comes_only_from_a_pinned_system_release() {
        let tracks = |uri: &str| {
            serde_json::json!({"tracks": {"developer-preview": {"components": {"walgit": {
                "artifacts": {"local-darwin-arm64": {"uri": uri, "sha256": "ab".repeat(32)}}
            }}}}})
        };
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            let package = package(&tracks(
                "https://github.com/gethamster/system/releases/download/v1-tracks.1/walgit-1.tar.gz",
            ))
            .unwrap();
            assert_eq!(
                (package.tag.as_str(), package.name.as_str()),
                ("v1-tracks.1", "walgit-1.tar.gz")
            );
            // The tracks now name the release's file on the download host.
            let downloads = super::package(&tracks(
                "https://dl.tryhamster.dev/releases/v0.1.14-tracks.1/system-native-local-darwin-arm64-walgit-10643b2e762a9659.tar.gz",
            ))
            .unwrap();
            assert_eq!(
                (downloads.tag.as_str(), downloads.name.as_str()),
                (
                    "v0.1.14-tracks.1",
                    "system-native-local-darwin-arm64-walgit-10643b2e762a9659.tar.gz"
                )
            );
        }
        for uri in [
            "https://example.com/gethamster/system/releases/download/v1/walgit.tar.gz",
            "https://dl.tryhamster.dev.example.com/releases/v1/walgit.tar.gz",
            "https://dl.tryhamster.dev/other/v1/walgit.tar.gz",
            "https://dl.tryhamster.dev/releases/x/v1/walgit.tar.gz",
            "http://dl.tryhamster.dev/releases/v1/walgit.tar.gz",
            "https://github.com/gethamster/system/releases/download/--repo=x/walgit.tar.gz",
            "https://github.com/gethamster/system/releases/download/v1/",
        ] {
            assert!(package(&tracks(uri)).is_err(), "{uri}");
        }
    }

    #[test]
    fn studio_gets_the_git_address_program_store_and_distinct_principals() {
        let our_git = OurGit {
            address: Ipv4Addr::new(192, 168, 1, 4),
            tokens: Tokens {
                source: "s".into(),
                delivery: "d".into(),
                read: "r".into(),
            },
            program: "/state/our-git/walgit".into(),
            cache: "/state/our-git/cache".into(),
            store_access: "a".into(),
            store_secret: "k".into(),
        };
        let environment: std::collections::HashMap<_, _> =
            our_git.studio_environment().into_iter().collect();
        assert_eq!(
            environment["STUDIO_OUR_GIT_URL"],
            format!("http://192.168.1.4:{}/git/", ports().our_git)
        );
        assert_eq!(
            environment["STUDIO_OUR_GIT_ALLOWED_IPS"],
            "[\"192.168.1.4\"]"
        );
        assert_ne!(
            environment["STUDIO_OUR_GIT_READ_TOKEN"],
            environment["STUDIO_OUR_GIT_DELIVERY_TOKEN"]
        );
        assert_ne!(
            environment["STUDIO_OUR_GIT_MERGE_TOKEN"],
            environment["STUDIO_OUR_GIT_DELIVERY_TOKEN"]
        );
        assert_eq!(
            environment["STUDIO_GIT_AUTH_URL"],
            format!("http://127.0.0.1:{}/_auth/me", ports().our_git)
        );
        assert_eq!(
            environment["STUDIO_OUR_GIT_PROGRAM"],
            "/state/our-git/walgit"
        );
        // The store keys reach the Git service under names no other S3 client reads.
        assert_eq!(
            environment[environment["WALGIT__STORE__S3__SECRET_KEY_ENV"].as_str()],
            "k"
        );
        assert!(!environment.contains_key("AWS_SECRET_ACCESS_KEY"));
    }
}
