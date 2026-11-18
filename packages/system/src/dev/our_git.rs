//! An optional Our Git for the stack: the local WALGIT image (WALGIT on a bundled
//! RustFS store), so project source, repository creation and thread delivery to
//! Our Git work without an external host. `SUPABUILD_DEV_OUR_GIT=1` enables it;
//! setting `STUDIO_OUR_GIT_URL` uses another host instead. It never blocks the
//! rest of the stack: if it cannot start, Studio runs without Our Git.
//!
//! Studio on the host and thread sandboxes in Docker both reach it, and an Our
//! Git credential may not go to a loopback or link-local address. It therefore
//! publishes on this machine's private LAN address; without one it is skipped.
//!
//! WALGIT answers an unauthenticated request with only a `Bearer` challenge, and
//! git sends its credential helper's password only to a `Basic` one. As Studio's
//! Git edge does for hosted installs, a small edge in front of it adds that
//! challenge; WALGIT itself stays on a private Docker network.
use super::{
    layout::{Layout, ports, slot},
    secrets::{private_dir, private_file, token},
    services::{docker, running, wait},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    os::unix::fs::PermissionsExt,
    path::Path,
    time::Duration,
};

/// `system-local-walgit` from the same registry as the stack's Zitadel image.
const IMAGE: &str = "us-central1-docker.pkg.dev/oss-foundry/dashboard/system-local-walgit@sha256:7b726c5491ba7161c188f102202bc287f6ef4a97eec8c8408e9cb6add807bde1";
/// The edge, the same image distribution pins for its web server.
const EDGE_IMAGE: &str = "docker.io/nginxinc/nginx-unprivileged@sha256:7377697a821c131a924a7105fafbe7414db4e9fcc77a6f08f776f33f141ec3f8";

/// The WALGIT container; its RustFS data volume and private network share the name.
pub fn container() -> String {
    slot().container("our-git")
}

fn edge() -> String {
    slot().container("our-git-edge")
}

/// Forwards requests to WALGIT unchanged, streaming packs. Like Studio's Git edge,
/// it answers a request without credentials with a 401 and the `Basic` challenge
/// git answers (WALGIT refuses an anonymous push with a 403, which git does not
/// retry), and replaces WALGIT's `Bearer` challenge the same way.
fn edge_config(upstream: &str) -> String {
    format!(
        r#"map $status $our_git_challenge {{
    401 'Basic realm="Git", charset="UTF-8"';
    default '';
}}
server {{
    listen 8080;
    client_max_body_size 0;
    resolver 127.0.0.11 valid=10s;
    set $our_git http://{upstream}:8080;
    add_header WWW-Authenticate $our_git_challenge always;
    location = /readyz {{
        proxy_pass $our_git;
    }}
    location / {{
        if ($http_authorization = "") {{
            return 401;
        }}
        proxy_pass $our_git;
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_request_buffering off;
        proxy_buffering off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_hide_header WWW-Authenticate;
        add_header WWW-Authenticate $our_git_challenge always;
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
    store_access: String,
    store_secret: String,
}

/// What Studio needs to use the running service.
pub struct OurGit {
    address: Ipv4Addr,
    tokens: Tokens,
}

impl OurGit {
    pub fn url(&self) -> String {
        format!("http://{}:{}/", self.address, ports().our_git)
    }

    pub fn studio_environment(&self) -> Vec<(&'static str, String)> {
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
            // Studio serves `/git/` itself: it verifies each credential with WALGIT on
            // loopback, and these principals are the installation's own.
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
        ]
    }
}

/// Where Studio, and only this machine, reaches WALGIT directly.
fn loopback() -> String {
    format!("127.0.0.1:{}", ports().our_git)
}

/// Start (or keep) the service when enabled and no external host is configured.
/// A failure is reported and leaves the stack without Our Git.
pub fn ensure(layout: &Layout) -> Option<OurGit> {
    if env::var("SUPABUILD_DEV_OUR_GIT").map_or(true, |value| value != "1")
        || env::var_os("STUDIO_OUR_GIT_URL").is_some()
    {
        return None;
    }
    match start(layout) {
        Ok(our_git) => our_git,
        Err(error) => {
            eprintln!("[dev] Our Git is unavailable; Studio runs without it: {error:#}");
            None
        }
    }
}

fn start(layout: &Layout) -> Result<Option<OurGit>> {
    let Some(address) = private_address() else {
        eprintln!(
            "[dev] Our Git skipped: this machine has no private LAN address that both Studio and \
             sandboxes can reach. Set STUDIO_OUR_GIT_URL to use another host."
        );
        return Ok(None);
    };
    eprintln!(
        "==> Start Our Git (WALGIT) on {address}:{}",
        ports().our_git
    );
    let directory = layout.path("our-git");
    private_dir(&directory)?;
    let tokens = tokens(&directory.join("tokens.json"))?;
    // The configuration names token variables, never values. It is copied into the
    // container, whose unprivileged user must read it, so it is world-readable.
    let config = directory.join("config");
    fs::create_dir_all(&config)?;
    fs::set_permissions(&config, fs::Permissions::from_mode(0o755))?;
    fs::write(config.join("walgit.toml"), CONFIG)?;
    fs::set_permissions(
        config.join("walgit.toml"),
        fs::Permissions::from_mode(0o644),
    )?;
    let edge_config = directory.join("edge");
    fs::create_dir_all(&edge_config)?;
    fs::set_permissions(&edge_config, fs::Permissions::from_mode(0o755))?;
    fs::write(edge_config.join("default.conf"), edge_config_text())?;
    fs::set_permissions(
        edge_config.join("default.conf"),
        fs::Permissions::from_mode(0o644),
    )?;
    network()?;
    run_walgit(layout, &tokens, &config)?;
    run_edge(address, &edge_config)?;
    wait("Our Git", || ready(address))?;
    Ok(Some(OurGit { address, tokens }))
}

const CONFIG: &str = r#"[server]
listen = "0.0.0.0:8080"
auto_create_on_push = false
[server.auth]
mode = "token"
anonymous_read = false
tokens = [{ principal = "source", token_env = "WALGIT_TOKEN_SOURCE", write = true, admin = true }, { principal = "delivery", token_env = "WALGIT_TOKEN_DELIVERY", write = true, admin = false }, { principal = "read", token_env = "WALGIT_TOKEN_READ", write = false, admin = false }]
[store]
backend = "s3"
bucket = "walgit"
[store.s3]
endpoint = "http://127.0.0.1:9000"
region = "us-east-1"
access_key_env = "AWS_ACCESS_KEY_ID"
secret_key_env = "AWS_SECRET_ACCESS_KEY"
force_path_style = true
[cache]
dir = "/data/cache"
max_bytes = "1GiB"
"#;

fn tokens(path: &std::path::Path) -> Result<Tokens> {
    let mut tokens: Tokens = if path.exists() {
        serde_json::from_slice(&fs::read(path)?).context("read our-git/tokens.json")?
    } else {
        Tokens {
            source: token()?,
            delivery: token()?,
            read: String::new(),
            store_access: format!("git{}", &token()?[..17]).to_lowercase(),
            store_secret: token()?,
        }
    };
    if !tokens.read.is_empty() {
        return Ok(tokens);
    }
    tokens.read = token()?;
    private_file(path, &serde_json::to_vec_pretty(&tokens)?)?;
    Ok(tokens)
}

fn edge_config_text() -> String {
    edge_config(&container())
}

/// The private network WALGIT and its edge share.
fn network() -> Result<()> {
    let name = container();
    if docker(&["network", "inspect", &name]).is_err() {
        docker(&["network", "create", "--label", &slot().label(), &name])?;
    }
    Ok(())
}

/// Keep a running container that `current` accepts, else (re)create it with
/// `create`, copy its configuration in and start it. Volumes are kept.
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
        // The configuration may have changed since the container was created.
        copy()?;
        if running(name) {
            docker(&["restart", name])?;
        } else {
            let _ = docker(&["start", name]);
        }
        if running(name) && current() {
            return Ok(());
        }
        eprintln!("[dev] recreating {name} (its data volume is kept)");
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
        "--network",
    ];
    let network = container();
    args.push(&network);
    args.extend(create);
    docker(&args).with_context(|| format!("{name} could not be created"))?;
    copy()?;
    docker(&["start", name])?;
    Ok(())
}

fn run_walgit(layout: &Layout, tokens: &Tokens, config: &Path) -> Result<()> {
    let name = container();
    // Credentials reach Docker through an owner-only env file, never argv.
    let env_file = layout.path(&format!("{name}.env"));
    let lines = [
        ("RUSTFS_ACCESS_KEY", &tokens.store_access),
        ("RUSTFS_SECRET_KEY", &tokens.store_secret),
        ("AWS_ACCESS_KEY_ID", &tokens.store_access),
        ("AWS_SECRET_ACCESS_KEY", &tokens.store_secret),
        ("WALGIT_TOKEN_SOURCE", &tokens.source),
        ("WALGIT_TOKEN_DELIVERY", &tokens.delivery),
        ("WALGIT_TOKEN_READ", &tokens.read),
    ]
    .iter()
    .map(|(key, value)| format!("{key}={value}\n"))
    .collect::<String>();
    private_file(
        &env_file,
        format!("{lines}AWS_DEFAULT_REGION=us-east-1\n").as_bytes(),
    )?;
    let (env_path, volume) = (
        env_file.to_string_lossy().into_owned(),
        format!("{name}:/object-data"),
    );
    // Published on loopback for Studio; sandboxes reach only the edge.
    let publish = loopback();
    let port = format!("{publish}:8080");
    let current = || {
        docker(&["port", &name, "8080/tcp"])
            .is_ok_and(|bindings| bindings.lines().any(|line| line.trim() == publish))
            && docker(&[
                "inspect",
                "--format",
                "{{ index .Config.Labels \"supabuild.our-git-reader\" }}",
                &name,
            ])
            .is_ok_and(|label| label.trim() == "1")
    };
    ensure_container(
        &name,
        current,
        &[
            "--label",
            "supabuild.our-git-reader=1",
            "--env-file",
            &env_path,
            "-v",
            &volume,
            "-p",
            &port,
            IMAGE,
        ],
        (config, "/config"),
    )
    .context(
        "Our Git did not start; `gcloud auth configure-docker us-central1-docker.pkg.dev` \
         lets Docker pull it (see apps/cli/README.md)",
    )
}

/// The edge publishes on `address`; a new address recreates it.
fn run_edge(address: Ipv4Addr, config: &Path) -> Result<()> {
    let name = edge();
    let publish = format!("{address}:{}", ports().our_git);
    let port = format!("{publish}:8080");
    let published = || {
        docker(&["port", &name, "8080/tcp"])
            .is_ok_and(|bindings| bindings.lines().any(|line| line.trim() == publish))
    };
    ensure_container(
        &name,
        published,
        &["-p", &port, EDGE_IMAGE],
        (config, "/etc/nginx/conf.d"),
    )
}

fn ready(address: Ipv4Addr) -> bool {
    let target = SocketAddr::new(IpAddr::V4(address), ports().our_git);
    let Ok(mut stream) = TcpStream::connect_timeout(&target, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut status = [0u8; 12];
    stream
        .write_all(b"GET /readyz HTTP/1.0\r\nHost: our-git\r\n\r\n")
        .and_then(|()| stream.read_exact(&mut status))
        .is_ok_and(|()| status.ends_with(b"200"))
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
    fn the_edge_challenges_git_for_credentials_with_basic_only_on_401() {
        let config = edge_config("supabuild-dev-our-git");
        assert!(config.contains("set $our_git http://supabuild-dev-our-git:8080;"));
        assert!(config.contains("401 'Basic realm=\"Git\", charset=\"UTF-8\"';"));
        assert!(config.contains("default '';"));
        assert!(config.contains("if ($http_authorization = \"\") {\n            return 401;"));
        assert!(config.contains("location = /readyz {"));
        assert!(config.contains("proxy_hide_header WWW-Authenticate;"));
        assert!(config.contains("proxy_request_buffering off;"));
    }

    #[test]
    fn studio_gets_the_service_url_allowlist_and_distinct_principals() {
        let our_git = OurGit {
            address: Ipv4Addr::new(192, 168, 1, 4),
            tokens: Tokens {
                source: "s".into(),
                delivery: "d".into(),
                read: "r".into(),
                store_access: "a".into(),
                store_secret: "k".into(),
            },
        };
        let environment: std::collections::HashMap<_, _> =
            our_git.studio_environment().into_iter().collect();
        assert_eq!(
            environment["STUDIO_OUR_GIT_URL"],
            format!("http://192.168.1.4:{}/", ports().our_git)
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
    }
}
