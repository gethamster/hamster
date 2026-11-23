//! Persistent supporting containers: PostgreSQL and RustFS (S3) on loopback.
use super::{
    layout::{Layout, ports, slot},
    s3,
    secrets::{Secrets, private_file},
};
use anyhow::{Context, Result, bail};
use std::{
    net::TcpStream,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const POSTGRES_IMAGE: &str =
    "postgres@sha256:b8faeff7712663c2773a190181e1246e37e364b887611c04658c28b44e2408fe";
const RUSTFS_IMAGE: &str =
    "rustfs/rustfs@sha256:ed9210d6411d77ffceb70d94b964a3cb7d225983368bc25bebe01e995293dcc2";

pub fn postgres() -> String {
    slot().container("postgres")
}

pub fn rustfs() -> String {
    slot().container("rustfs")
}

struct Container<'a> {
    name: &'a str,
    image: &'a str,
    port: (u16, u16),
    data: &'a str,
    env: Vec<(&'a str, String)>,
    args: &'a [&'a str],
}

pub fn docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker")
        .args(args)
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() {
        bail!(
            "docker {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub fn require_docker() -> Result<()> {
    docker(&["info", "--format", "{{.ServerVersion}}"])
        .map(drop)
        .context("Docker is not running; start OrbStack or Docker Desktop")
}

pub fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300)).is_ok()
}

// `container inspect`, not `inspect`: each container shares its name with its data volume.
pub fn running(name: &str) -> bool {
    docker(&[
        "container",
        "inspect",
        "--format",
        "{{.State.Running}}",
        name,
    ])
    .is_ok_and(|v| v == "true")
}

fn exists(name: &str) -> bool {
    docker(&["container", "inspect", name]).is_ok()
}

/// Whether the container publishes its port on loopback. After a Docker engine restart
/// a container can come back running without it.
fn published(container: &Container) -> bool {
    let (host, inner) = container.port;
    docker(&["port", container.name, &format!("{inner}/tcp")])
        .is_ok_and(|bindings| publishes(&bindings, host))
}

fn publishes(bindings: &str, host: u16) -> bool {
    let expected = format!("127.0.0.1:{host}");
    bindings.lines().any(|line| line.trim() == expected)
}

fn ensure(layout: &Layout, container: &Container) -> Result<()> {
    if exists(container.name) {
        let started = running(container.name) || docker(&["start", container.name]).is_ok();
        if started && published(container) {
            return Ok(());
        }
        eprintln!(
            "[dev] {} is not serving 127.0.0.1:{}; recreating it (its data volume is kept)",
            container.name, container.port.0
        );
        docker(&["rm", "-f", container.name])?;
    }
    // Credentials reach Docker through an owner-only env file, never argv.
    let env_file = layout.path(&format!("{}.env", container.name));
    let lines: String = container
        .env
        .iter()
        .map(|(k, v)| format!("{k}={v}\n"))
        .collect();
    private_file(&env_file, lines.as_bytes())?;
    let publish = format!("127.0.0.1:{}:{}", container.port.0, container.port.1);
    let volume = format!("{}:{}", container.name, container.data);
    let env_path = env_file.to_string_lossy();
    let label = slot().label();
    let mut args = vec![
        "run",
        "-d",
        "--name",
        container.name,
        "--restart",
        "unless-stopped",
        "--label",
        &label,
        "--env-file",
        &env_path,
        "-p",
        &publish,
        "-v",
        &volume,
        container.image,
    ];
    args.extend(container.args);
    docker(&args)?;
    Ok(())
}

pub fn ensure_all(layout: &Layout, secrets: &Secrets) -> Result<()> {
    let (postgres, rustfs) = (postgres(), rustfs());
    ensure(
        layout,
        &Container {
            name: &postgres,
            image: POSTGRES_IMAGE,
            port: (ports().postgres, 5432),
            data: "/var/lib/postgresql/data",
            env: vec![
                ("POSTGRES_USER", "supabuild".into()),
                ("POSTGRES_DB", "supabuild".into()),
                ("POSTGRES_PASSWORD", secrets.postgres_password.clone()),
            ],
            args: &[],
        },
    )?;
    ensure(
        layout,
        &Container {
            name: &rustfs,
            image: RUSTFS_IMAGE,
            port: (ports().rustfs, 9000),
            data: "/data",
            env: vec![
                ("RUSTFS_ACCESS_KEY", secrets.s3_access_key.clone()),
                ("RUSTFS_SECRET_KEY", secrets.s3_secret_key.clone()),
                ("RUSTFS_CONSOLE_ENABLE", "false".into()),
                ("RUSTFS_VOLUMES", "/data".into()),
                ("RUSTFS_OBS_LOGGER_LEVEL", "warn".into()),
            ],
            args: &["/data"],
        },
    )?;
    // Ready inside the container and reachable from the host, where Studio connects.
    wait("Postgres", || {
        docker(&[
            "exec",
            &postgres,
            "pg_isready",
            "-q",
            "-U",
            "supabuild",
            "-d",
            "supabuild",
        ])
        .is_ok()
            && listening(ports().postgres)
    })?;
    let endpoint = format!("http://127.0.0.1:{}", ports().rustfs);
    wait("RustFS", || {
        s3::ensure_versioned_bucket(&endpoint, secrets).is_ok()
    })?;
    s3::ensure_versioned_bucket(&endpoint, secrets)
}

pub fn wait(what: &str, mut ready: impl FnMut() -> bool) -> Result<()> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(90) {
        if ready() {
            eprintln!("    {what} ready: {:.1}s", started.elapsed().as_secs_f64());
            return Ok(());
        }
        thread::sleep(Duration::from_millis(500));
    }
    bail!("{what} did not become ready within 90 seconds")
}

#[cfg(test)]
mod tests {
    use super::publishes;

    #[test]
    fn only_the_loopback_binding_on_our_port_counts() {
        assert!(publishes("127.0.0.1:25432\n", 25432));
        assert!(!publishes("", 25432));
        assert!(!publishes("127.0.0.1:35432\n", 25432));
        assert!(!publishes("0.0.0.0:25432\n", 25432));
    }
}
