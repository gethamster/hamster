//! Development stand-ins for the hosted project snapshot builder.
//!
//! A slot gets its own snapshot registry (`<gateway>-registry`, loopback only)
//! and its own Docker daemon (`<gateway>-docker`, privileged Docker-in-Docker,
//! loopback only). Local sandboxes are unprivileged containers without a Docker
//! daemon, so the build sandbox reaches this daemon instead of a Kata guest's own
//! `dockerd`; everything else (clone, build, offline check, save, download,
//! access push, record) is the hosted code path. Only the slot's
//! `snapshot-builder` policy admits the daemon, and only for the Docker CLI.
use super::{
    layout::{Layout, ports, slot},
    secrets::private_file,
    services::{docker, running, wait},
};
use anyhow::{Context, Result};
use std::process::{Command, Stdio};

const REGISTRY_IMAGE: &str =
    "registry@sha256:a3d8aaa63ed8681a604f1dea0aa03f100d5895b6a58ace528858a7b332415373";
const DOCKER_IMAGE: &str =
    "docker@sha256:2a232a42256f70d78e3cc5d2b5d6b3276710a0de0596c145f627ecfae90282ac";
/// The build cache the daemon keeps; the build sandbox prunes to it after each build.
const BUILD_CACHE: &str = "10GB";
/// How a sandbox container reaches a host port under Docker Desktop.
const HOST: &str = "host.docker.internal";
/// The address Docker Desktop gives `host.docker.internal` inside containers.
const HOST_ADDRESS: &str = "0.250.250.254";

pub fn registry() -> String {
    slot().container("registry")
}

pub fn daemon() -> String {
    slot().container("docker")
}

/// The slot's snapshot repository prefix, unless `SUPABUILD_SNAPSHOT_REGISTRY` names another.
pub fn prefix() -> String {
    std::env::var("SUPABUILD_SNAPSHOT_REGISTRY")
        .unwrap_or_else(|_| format!("localhost:{}/snapshots", ports().snapshot_registry))
}

/// `DOCKER_HOST` for the build sandbox.
pub fn docker_host() -> String {
    format!("tcp://{HOST}:{}", ports().builder_docker)
}

fn daemon_cli(args: &[&str]) -> Command {
    let mut command = Command::new("docker");
    command
        .env(
            "DOCKER_HOST",
            format!("tcp://127.0.0.1:{}", ports().builder_docker),
        )
        .args(args);
    command
}

fn start(name: &str, args: &[&str]) -> Result<()> {
    if running(name) {
        return Ok(());
    }
    if docker(&["container", "inspect", name]).is_ok() {
        docker(&["start", name])?;
        return Ok(());
    }
    let label = slot().label();
    let mut run = vec!["run", "-d", "--name", name, "--label", &label];
    run.extend(args);
    docker(&run).map(drop)
}

/// Set to serve the thread image from the slot's registry by digest, as a
/// hosted installation does. The build daemon then gets no copy: the owner
/// loads it from sandbox access before each build, as in a Kata guest.
const THREAD_IMAGE_REGISTRY: &str = "SUPABUILD_THREAD_IMAGE_REGISTRY";

/// Pushes the thread image to the slot's registry and returns its pinned
/// reference, `localhost:<port>/thread-minion@sha256:<manifest>`.
fn push_thread_image(minion_image: &str) -> Result<String> {
    let repository = format!("localhost:{}/thread-minion", ports().snapshot_registry);
    let id = minion_image.trim_start_matches("sha256:");
    let tag = format!("{repository}:{}", &id[..id.len().min(12)]);
    eprintln!("==> Push the thread image to the slot registry ({THREAD_IMAGE_REGISTRY})");
    docker(&["tag", minion_image, &tag])?;
    docker(&["push", "--quiet", &tag])?;
    let digests = docker(&[
        "image",
        "inspect",
        "--format",
        "{{range .RepoDigests}}{{println .}}{{end}}",
        &tag,
    ])?;
    digests
        .lines()
        .find(|line| line.starts_with(&format!("{repository}@sha256:")))
        .map(str::to_owned)
        .context("the pushed thread image has no registry digest")
}

/// Starts the slot's registry and Docker daemon and gives the daemon the
/// current thread image (the base every snapshot is built on). Returns the
/// thread image reference the stack places: the image ID, or with
/// `SUPABUILD_THREAD_IMAGE_REGISTRY=1` the slot registry's pinned reference.
pub fn ensure(minion_image: &str) -> Result<String> {
    let (registry, daemon) = (registry(), daemon());
    let registry_port = format!("127.0.0.1:{}:5000", ports().snapshot_registry);
    let registry_volume = format!("{registry}:/var/lib/registry");
    start(
        &registry,
        &[
            "--restart",
            "unless-stopped",
            "-p",
            &registry_port,
            "-v",
            &registry_volume,
            REGISTRY_IMAGE,
        ],
    )?;
    let daemon_port = format!("127.0.0.1:{}:2375", ports().builder_docker);
    let daemon_volume = format!("{daemon}:/var/lib/docker");
    // A stopped daemon container keeps containerd's pid file from its last run. After
    // a hard stop (Docker itself restarted) a restarted dockerd then waits for that
    // containerd until it times out. Its images live in the volume, so recreate it.
    if !running(&daemon) {
        let _ = docker(&["rm", "-f", &daemon]);
    }
    // Plain TCP on loopback: no credential exists that a sandbox could hold.
    start(
        &daemon,
        &[
            "--privileged",
            "-p",
            &daemon_port,
            "-v",
            &daemon_volume,
            DOCKER_IMAGE,
            "dockerd",
            "--host=tcp://0.0.0.0:2375",
            "--tls=false",
        ],
    )?;
    wait("the snapshot build daemon", || {
        daemon_cli(&["version", "--format", "{{.Server.Version}}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })?;
    if std::env::var(THREAD_IMAGE_REGISTRY).is_ok_and(|value| value == "1") {
        return push_thread_image(minion_image);
    }
    let present = daemon_cli(&["image", "inspect", minion_image])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    if !present {
        eprintln!("==> Load the thread image into the snapshot build daemon");
        let mut save = Command::new("docker")
            .args(["save", minion_image])
            .stdout(Stdio::piped())
            .spawn()?;
        let archive = save.stdout.take().context("docker save output")?;
        let loaded = daemon_cli(&["load", "--quiet"])
            .stdin(archive)
            .stdout(Stdio::null())
            .status()?;
        anyhow::ensure!(
            save.wait()?.success() && loaded.success(),
            "loading the thread image into {daemon} failed"
        );
        // Earlier thread images are never a base again.
        let images = daemon_cli(&["image", "ls", "--quiet", "--no-trunc"]).output()?;
        for image in String::from_utf8_lossy(&images.stdout).lines() {
            if image != minion_image {
                let _ = daemon_cli(&["image", "rm", "--force", image])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let _ = daemon_cli(&["builder", "prune", "--force", "--keep-storage", BUILD_CACHE])
            .stdout(Stdio::null())
            .status();
    }
    Ok(minion_image.to_owned())
}

/// Stops the slot's Docker daemon with the stack (the registry keeps serving
/// recorded snapshots to the gateway).
pub fn stop() {
    let _ = docker(&["stop", &daemon()]);
}

/// The slot's `snapshot-builder` policy: the release policy plus the slot's
/// build daemon for the Docker CLI and its BuildKit client.
pub fn render_policy(layout: &Layout) -> Result<()> {
    let source = std::fs::read_to_string(
        layout
            .examples()
            .join("snapshot-builder")
            .join("policy.yaml"),
    )?;
    let port = ports().builder_docker;
    let policy = format!(
        "{source}  # Development only: the slot's build daemon stands in for the guest's dockerd.
  dev_docker:
    name: dev_docker
    binaries:
      - path: /usr/local/bin/docker
      - path: /usr/local/libexec/docker/cli-plugins/docker-buildx
    endpoints:
      - host: {HOST}
        port: {port}
        tls: skip
        allowed_ips: [{HOST_ADDRESS}]
"
    );
    private_file(
        &layout.path("policies/snapshot-builder.yaml"),
        policy.as_bytes(),
    )
}
