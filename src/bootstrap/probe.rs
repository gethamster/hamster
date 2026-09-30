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
        "foundry" => 17351,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Mock {
        calls: RefCell<Vec<Vec<String>>>,
        nonce: RefCell<String>,
        bad_mount: bool,
        mismatch: bool,
    }
    impl Runner for Mock {
        fn docker(&self, a: &[String]) -> Result<String> {
            self.calls.borrow_mut().push(a.to_vec());
            Ok(match a[0].as_str() {
                "ps" => "aaaaaaaaaaaa".into(),
                "inspect" => {
                    if self.bad_mount {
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
}
