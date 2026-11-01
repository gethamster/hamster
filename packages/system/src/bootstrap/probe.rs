//! Disposable sandbox validation using native Docker commands.
use anyhow::{Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path, time::Duration};

trait Runner {
    fn docker(&self, arguments: &[String]) -> Result<String>;
    fn transfer(&self, image: &str, host: &str) -> Result<()>;
}
struct Docker;
impl Runner for Docker {
    fn docker(&self, arguments: &[String]) -> Result<String> {
        super::runtime::process("docker", arguments, Duration::from_secs(120))
    }
    fn transfer(&self, image: &str, host: &str) -> Result<()> {
        super::runtime::transfer_image(image, host)
    }
}

pub fn probe(scope: &str, state: &Path) -> Result<Value> {
    run(scope, state, &Docker)
}
fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).into()).collect()
}
fn digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
fn container(runner: &impl Runner, scope: &str, service: &str) -> Result<String> {
    let result = runner.docker(&args(&[
        "ps",
        "--filter",
        &format!("label=com.docker.compose.project=hamster-{scope}"),
        "--filter",
        &format!("label=com.docker.compose.service={service}"),
        "--format",
        "{{.ID}}",
    ]))?;
    let id = result.trim();
    ensure!(
        (12..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "scoped sandbox service must be uniquely running"
    );
    Ok(id.into())
}
fn mounts_safe(value: &str) -> Result<()> {
    let mounts: Value =
        serde_json::from_str(value).map_err(|_| anyhow!("invalid sandbox mount inspection"))?;
    for mount in mounts
        .as_array()
        .ok_or_else(|| anyhow!("invalid sandbox mounts"))?
    {
        if [
            "/var/run",
            "/var/run/docker.sock",
            "/run",
            "/run/docker.sock",
        ]
        .contains(&mount["Destination"].as_str().unwrap_or(""))
        {
            ensure!(
                mount["Type"] == "volume",
                "sandbox must not mount a host Docker socket"
            );
        }
    }
    Ok(())
}
fn read_json(path: &Path) -> Result<Value> {
    let file = fs::File::open(path).map_err(|_| anyhow!("probe input is unavailable"))?;
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("cannot read probe input"))?;
    ensure!(bytes.len() <= 1024 * 1024, "probe input exceeds size limit");
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid probe input"))
}
fn run(scope: &str, state: &Path, runner: &impl Runner) -> Result<Value> {
    let port = match scope {
        "local" => 17451,
        "standalone" => 17351,
        _ => bail!("invalid installation scope"),
    };
    let credentials = read_json(&state.join("credentials.json"))?;
    ensure!(
        credentials["scope"] == scope,
        "state directory belongs to another scope"
    );
    let lock = read_json(&state.join("images.json"))?;
    ensure!(
        lock["schema_version"] == 1 && lock["platform"] == "linux/arm64",
        "unsupported image lock"
    );
    if super::render::host_profile(&lock)? {
        let paths = super::render::host_paths(&lock, state)?;
        return run_host(scope, &lock, &paths, runner);
    }
    let image = lock["images"]["sandbox-docker"]
        .as_str()
        .ok_or_else(|| anyhow!("missing sandbox image"))?;
    ensure!(
        image.split_once('@').is_some_and(|(name, hash)| name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./_:-".contains(&b))
            && digest(hash)),
        "sandbox image must be pinned by digest"
    );
    let worker = container(runner, scope, "deliver")?;
    let daemon = container(runner, scope, "sandbox-docker")?;
    for id in [&worker, &daemon] {
        mounts_safe(&runner.docker(&args(&["inspect", id, "--format", "{{json .Mounts}}"]))?)?;
    }
    ensure!(
        runner.docker(&args(&["exec", &worker, "id", "-u"]))?.trim() == "10001",
        "sandbox requires unprivileged worker UID"
    );
    runner.docker(&args(&["exec", &worker, "unshare", "-Ur", "true"]))?;
    let image_id = runner.docker(&args(&["image", "inspect", image, "--format", "{{.Id}}"]))?;
    let image_id = image_id.trim();
    ensure!(digest(image_id), "invalid sandbox probe image identity");
    let host = format!("tcp://127.0.0.1:{port}");
    runner.transfer(image_id, &host)?;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let directory = format!("/workspace/.bind-probe-{nonce}");
    let result = (|| {
        runner.docker(&args(&[
            "exec",
            &worker,
            "sh",
            "-c",
            "umask 077; mkdir \"$1\" && printf '%s' \"$2\" > \"$1/marker\"",
            "sh",
            &directory,
            &nonce,
        ]))?;
        let mount = format!("type=bind,source={directory}/marker,target=/probe,readonly");
        let actual = runner.docker(&args(&[
            "--host",
            &host,
            "run",
            "--rm",
            "--pull",
            "never",
            "--network",
            "none",
            "--entrypoint",
            "sh",
            "--mount",
            &mount,
            image_id,
            "-c",
            "cat /probe",
        ]))?;
        ensure!(
            actual.trim() == nonce,
            "Docker software bind mount did not read the sandbox workspace"
        );
        Ok::<_, anyhow::Error>(())
    })();
    let cleanup = runner.docker(&args(&[
        "exec",
        &worker,
        "sh",
        "-c",
        "rm -f \"$1/marker\"; if test -d \"$1\"; then rmdir \"$1\"; fi",
        "sh",
        &directory,
    ]));
    if cleanup.is_err() {
        bail!("sandbox probe cleanup failed; inspect disposable probe resources");
    }
    result?;
    Ok(
        json!({"scope":scope,"worker_uid":10001,"user_namespaces":true,"software_bind_mount":true,
        "host_socket_mounted":false,"probe_resources_removed":true,"builder_container":daemon}),
    )
}

struct HostRunner<'a, R> {
    runner: &'a R,
    host: String,
}
impl<R: Runner> Runner for HostRunner<'_, R> {
    fn docker(&self, arguments: &[String]) -> Result<String> {
        let mut command = args(&["--host", &self.host]);
        command.extend_from_slice(arguments);
        self.runner.docker(&command)
    }
    fn transfer(&self, _image: &str, _host: &str) -> Result<()> {
        bail!("host-engine probe must not transfer images")
    }
}

fn run_host(
    scope: &str,
    lock: &Value,
    paths: &super::render::HostPaths,
    runner: &impl Runner,
) -> Result<Value> {
    let image = lock["images"]["deliver"]
        .as_str()
        .ok_or_else(|| anyhow!("missing host probe image"))?;
    ensure!(
        digest(image) || image.split_once('@').is_some_and(|(_, hash)| digest(hash)),
        "host probe image must be pinned by digest"
    );
    let host = HostRunner {
        runner,
        host: format!("unix://{}", paths.socket.display()),
    };
    let worker = container(&host, scope, "deliver")?;
    let mounts: Value = serde_json::from_str(&host.docker(&args(&[
        "inspect",
        &worker,
        "--format",
        "{{json .Mounts}}",
    ]))?)
    .map_err(|_| anyhow!("invalid host worker mount inspection"))?;
    let mounts = mounts
        .as_array()
        .ok_or_else(|| anyhow!("invalid host worker mounts"))?;
    ensure!(
        mounts
            .iter()
            .any(|m| m["Destination"] == "/var/run/docker.sock" && m["Type"] == "bind"),
        "host profile requires the explicit development daemon socket"
    );
    let workspace = paths
        .workspace
        .to_str()
        .ok_or_else(|| anyhow!("invalid workspace path"))?;
    ensure!(
        mounts.iter().any(|m| m["Type"] == "bind"
            && m["Source"] == workspace
            && m["Destination"] == workspace),
        "host worker must mount the exact private workspace at its host path"
    );
    ensure!(
        host.docker(&args(&["exec", &worker, "id", "-u"]))?.trim() == "10001",
        "host profile requires unprivileged worker UID"
    );
    host.docker(&args(&["exec", &worker, "unshare", "-Ur", "true"]))?;
    let daemon_id = host.docker(&args(&["info", "--format", "{{.ID}}"]))?;
    let worker_daemon_id = host.docker(&args(&[
        "exec",
        &worker,
        "docker",
        "--host",
        "unix:///var/run/docker.sock",
        "info",
        "--format",
        "{{.ID}}",
    ]))?;
    ensure!(
        !daemon_id.trim().is_empty() && daemon_id.trim() == worker_daemon_id.trim(),
        "worker socket must access the selected host Docker engine"
    );
    let image_id = host.docker(&args(&["image", "inspect", image, "--format", "{{.Id}}"]))?;
    let image_id = image_id.trim();
    ensure!(digest(image_id), "invalid host probe image identity");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let directory = paths.workspace.join(format!(".bind-probe-{nonce}"));
    let directory = directory
        .to_str()
        .ok_or_else(|| anyhow!("invalid probe workspace"))?;
    let result = (|| {
        host.docker(&args(&[
            "exec",
            &worker,
            "sh",
            "-c",
            "umask 077; mkdir \"$1\" && printf '%s' \"$2\" > \"$1/marker\"",
            "sh",
            directory,
            &nonce,
        ]))?;
        let mount = format!("type=bind,source={directory}/marker,target=/probe,readonly");
        let actual = host.docker(&args(&[
            "run",
            "--rm",
            "--pull",
            "never",
            "--network",
            "none",
            "--read-only",
            "--cap-drop=ALL",
            "--entrypoint",
            "sh",
            "--mount",
            &mount,
            image_id,
            "-c",
            "cat /probe",
        ]))?;
        ensure!(
            actual.trim() == nonce,
            "host Docker bind mount did not read the private worker workspace"
        );
        Ok::<_, anyhow::Error>(())
    })();
    let cleanup = host.docker(&args(&[
        "exec",
        &worker,
        "sh",
        "-c",
        "rm -f \"$1/marker\"; if test -d \"$1\"; then rmdir \"$1\"; fi",
        "sh",
        directory,
    ]));
    ensure!(
        cleanup.is_ok(),
        "host probe cleanup failed; inspect disposable probe resources"
    );
    result?;
    Ok(
        json!({"scope":scope, "composition_profile":"host-docker", "worker_uid":10001,
        "user_namespaces":true, "software_bind_mount":true, "host_socket_mounted":true,
        "probe_resources_removed":true, "builder":"host-engine"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Mock {
        calls: RefCell<Vec<Vec<String>>>,
        nonce: RefCell<String>,
        bad_mount: bool,
        mismatch: bool,
        host_mounts: Option<String>,
    }
    impl Runner for Mock {
        fn docker(&self, a: &[String]) -> Result<String> {
            self.calls.borrow_mut().push(a.to_vec());
            let a = if a.first().is_some_and(|v| v == "--host")
                && a.get(2).is_some_and(|v| v != "run")
            {
                &a[2..]
            } else {
                a
            };
            Ok(match a[0].as_str() {
                "ps" => "aaaaaaaaaaaa".into(),
                "inspect" => {
                    if let Some(mounts) = &self.host_mounts {
                        mounts.clone()
                    } else if self.bad_mount {
                        r#"[{"Destination":"/var/run/docker.sock","Type":"bind"}]"#.into()
                    } else {
                        "[]".into()
                    }
                }
                "image" => format!("sha256:{}", "a".repeat(64)),
                "--host" => {
                    if self.mismatch {
                        "wrong".into()
                    } else {
                        self.nonce.borrow().clone()
                    }
                }
                "info" => "engine-id".into(),
                "exec" if a[2] == "docker" => "engine-id".into(),
                "exec" if a[2] == "id" => "10001".into(),
                "exec" if a.len() == 8 => {
                    *self.nonce.borrow_mut() = a[7].clone();
                    String::new()
                }
                _ => String::new(),
            })
        }
        fn transfer(&self, image: &str, host: &str) -> Result<()> {
            self.calls
                .borrow_mut()
                .push(vec!["transfer".into(), image.into(), host.into()]);
            Ok(())
        }
    }
    fn setup() -> (tempfile::TempDir, Mock) {
        let state = tempfile::tempdir().unwrap();
        fs::write(
            state.path().join("credentials.json"),
            r#"{"scope":"local"}"#,
        )
        .unwrap();
        fs::write(state.path().join("images.json"),json!({"schema_version":1,"platform":"linux/arm64","images":{"sandbox-docker":format!("sandbox@sha256:{}","a".repeat(64))}}).to_string()).unwrap();
        (
            state,
            Mock {
                calls: RefCell::new(vec![]),
                nonce: RefCell::new(String::new()),
                bad_mount: false,
                mismatch: false,
                host_mounts: None,
            },
        )
    }
    #[test]
    fn rejects_host_socket_before_running_workload() {
        let (state, mut mock) = setup();
        mock.bad_mount = true;
        assert!(run("local", state.path(), &mock).is_err());
        assert!(!mock.calls.borrow().iter().any(|a| a[0] == "exec"));
    }
    #[test]
    fn cleans_disposable_fixture_on_failure() {
        let (state, mut mock) = setup();
        mock.mismatch = true;
        assert!(run("local", state.path(), &mock).is_err());
        assert!(mock.calls.borrow().last().unwrap()[4].starts_with("rm -f"));
    }
    #[test]
    fn verifies_cached_image_and_isolated_bind_mount() {
        let (state, mock) = setup();
        assert_eq!(
            run("local", state.path(), &mock).unwrap()["probe_resources_removed"],
            true
        );
        let calls = mock.calls.borrow();
        let transfer = calls.iter().find(|a| a[0] == "transfer").unwrap();
        assert_eq!(transfer[2], "tcp://127.0.0.1:17451");
        assert!(transfer[1].starts_with("sha256:"));
        let execution = calls.iter().find(|a| a[0] == "--host").unwrap();
        assert!(
            execution
                .windows(2)
                .any(|pair| pair == ["--network", "none"])
        );
        assert!(!calls.iter().flatten().any(|a| a.contains("python")));
    }
    #[test]
    fn host_probe_verifies_the_real_engine_workspace_without_image_transfer() {
        let (state, mut mock) = setup();
        fs::create_dir(state.path().join("workspaces")).unwrap();
        let workspace = state.path().join("workspaces");
        mock.host_mounts = Some(json!([
            {"Type":"bind", "Destination":"/var/run/docker.sock", "Source":"/var/run/docker.sock"},
            {"Type":"bind", "Destination":workspace, "Source":workspace}
        ]).to_string());
        let paths = super::super::render::HostPaths {
            socket: "/var/run/docker.sock".into(),
            workspace,
        };
        let lock = json!({"images":{"deliver":format!("worker@sha256:{}", "a".repeat(64))}});
        assert_eq!(
            run_host("local", &lock, &paths, &mock).unwrap()["host_socket_mounted"],
            true
        );
        let calls = mock.calls.borrow();
        assert!(
            calls
                .iter()
                .all(|a| a[0] == "--host" && a[1] == "unix:///var/run/docker.sock")
        );
        assert!(!calls.iter().any(|a| a.iter().any(|v| v == "transfer")));
        drop(calls);
        mock.mismatch = true;
        assert!(run_host("local", &lock, &paths, &mock).is_err());
        assert!(mock.calls.borrow().last().unwrap()[6].starts_with("rm -f"));
    }

    #[test]
    fn host_probe_rejects_workspace_aliases_before_creating_work() {
        let (state, mut mock) = setup();
        mock.host_mounts = Some(json!([
            {"Type":"bind", "Destination":"/var/run/docker.sock", "Source":"/var/run/docker.sock"},
            {"Type":"bind", "Destination":"/workspace", "Source":"/different"}
        ]).to_string());
        let paths = super::super::render::HostPaths {
            socket: "/var/run/docker.sock".into(),
            workspace: state.path().join("workspaces"),
        };
        let lock = json!({"images":{"deliver":format!("worker@sha256:{}", "a".repeat(64))}});
        assert!(run_host("local", &lock, &paths, &mock).is_err());
        assert!(
            !mock
                .calls
                .borrow()
                .iter()
                .any(|a| a.iter().any(|v| v == "exec"))
        );
    }
}
