use super::*;
use std::{cell::RefCell, collections::VecDeque, os::unix::fs::symlink};

struct Mock {
    calls: RefCell<Vec<Vec<String>>>,
    replies: RefCell<VecDeque<Result<String>>>,
}
impl Mock {
    fn new(replies: Vec<Result<String>>) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            replies: RefCell::new(replies.into()),
        }
    }
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.borrow().clone()
    }
}
impl Runner for Mock {
    fn run(&self, args: &[String]) -> Result<String> {
        self.calls.borrow_mut().push(args.to_vec());
        self.replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected runtime call")
    }
}
const GIB: u64 = 1024 * 1024 * 1024;
const ID: &str = "abcdef123456";
const DF: &str = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda 9000000 1000000 8000000 11% /var/lib/docker";
fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("config")).unwrap();
    fs::write(root.path().join("credentials.json"), r#"{"scope":"local"}"#).unwrap();
    for name in [
        "discover.env",
        "discover-runs.env",
        "deliver.env",
        "release.env",
        "release.json",
        "signals.env",
        "bridge.json",
        "walgit.toml",
        "store.env",
        "discover-provider.env",
        "git-proxy.json",
        "builder-daemon.json",
        "storage-policy.json",
        "delivery-admin-token",
        "registry-admission-token",
        "registry-admission.json",
        "signals-deliver-token",
        "operational-exporter.json",
    ] {
        fs::write(root.path().join("config").join(name), "private-content").unwrap();
    }
    let images: serde_json::Map<_, _> = [
        "discover",
        "discover-runs",
        "deliver",
        "deliver-bridge",
        "release",
        "signals",
        "walgit",
        "rustfs",
        "aws-cli",
        "registry",
        "sandbox-docker",
        "clickhouse",
    ]
    .into_iter()
    .map(|name| {
        (
            name.into(),
            json!(format!("example.com/{name}@sha256:{}", "a".repeat(64))),
        )
    })
    .collect();
    let lock = json!({"schema_version":1,"platform":"linux/arm64","images":images});
    fs::write(root.path().join("images.json"), lock.to_string()).unwrap();
    fs::write(root.path().join("foundation-images.json"), lock.to_string()).unwrap();
    fs::write(root.path().join("compose.json"), "previous-manifest").unwrap();
    root
}
fn admitted() -> Vec<Result<String>> {
    vec![Ok(ID.into()), Ok(DF.into()), Ok(ID.into()), Ok(DF.into())]
}
#[test]
fn disk_parser_accepts_df_and_rejects_ambiguous_or_overflow_responses() {
    assert_eq!(filesystem_free(DF).unwrap(), 8000000 * 1024);
    for text in [
        "",
        "header",
        "header\na b c",
        "header\n/dev/vda 1 2 nope 10% /",
        "header\n/dev/vda 1 2 18446744073709551615 10% /",
    ] {
        assert!(filesystem_free(text).is_err());
    }
}
#[test]
fn lease_serializes_installation_and_rejects_symlink() {
    let state = tempfile::tempdir().unwrap();
    let first = lease(state.path(), Duration::ZERO).unwrap();
    assert_eq!(
        fs::metadata(state.path().join(".stack.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(lease(state.path(), Duration::ZERO).is_err());
    drop(first);
    assert!(lease(state.path(), Duration::ZERO).is_ok());
    fs::remove_file(state.path().join(".stack.lock")).unwrap();
    fs::write(state.path().join("target"), "keep").unwrap();
    symlink(
        state.path().join("target"),
        state.path().join(".stack.lock"),
    )
    .unwrap();
    assert!(lease(state.path(), Duration::ZERO).is_err());
    assert_eq!(
        fs::read_to_string(state.path().join("target")).unwrap(),
        "keep"
    );
}
#[test]
fn state_scope_and_json_errors_are_redacted() {
    let state = fixture();
    assert!(state_dir("local", state.path()).is_ok());
    assert!(state_dir("foundry", state.path()).is_err());
    assert!(state_dir("unknown", state.path()).is_err());
    fs::write(
        state.path().join("credentials.json"),
        "private-secret invalid",
    )
    .unwrap();
    let error = state_dir("local", state.path()).unwrap_err().to_string();
    assert!(!error.contains("private-secret"));
    assert!(!error.contains(state.path().to_str().unwrap()));
    assert!(state_dir("local", Path::new(env!("SYSTEM_REPOSITORY_ROOT"))).is_err());
}
#[test]
fn input_and_command_outputs_are_bounded_and_redacted() {
    let state = tempfile::tempdir().unwrap();
    let input = state.path().join("input");
    fs::write(&input, vec![b' '; LIMIT as usize + 1]).unwrap();
    assert!(
        read_json(&input)
            .unwrap_err()
            .to_string()
            .contains("exceeds limit")
    );
    assert_eq!(
        process(
            "/bin/sh",
            &args(&["-c", "printf '  hello  '"]),
            Duration::from_secs(1)
        )
        .unwrap(),
        "hello"
    );
    let error = process(
        "/bin/sh",
        &args(&["-c", "echo secret-error >&2; exit 1"]),
        Duration::from_secs(1),
    )
    .unwrap_err()
    .to_string();
    assert!(!error.contains("secret-error"));
    assert!(
        process(
            "/bin/sh",
            &args(&["-c", "printf '\\377'"]),
            Duration::from_secs(1)
        )
        .is_err()
    );
    let error = process(
        "/bin/sh",
        &args(&["-c", "head -c 1048577 /dev/zero"]),
        Duration::from_secs(2),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("exceeds limit"));
}
#[test]
fn command_timeout_stops_promptly() {
    let start = Instant::now();
    let error = process("/bin/sleep", &args(&["5"]), Duration::from_millis(30))
        .unwrap_err()
        .to_string();
    assert!(error.contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(1));
}
#[test]
fn oversized_live_output_stops_before_command_timeout() {
    let start = Instant::now();
    let error = process(
        "/bin/sh",
        &args(&["-c", "head -c 1048577 /dev/zero; sleep 5"]),
        Duration::from_secs(2),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("exceeds limit"));
    assert!(start.elapsed() < Duration::from_secs(1));
}
#[test]
fn render_writes_private_manifest_without_docker_or_disk_admission() {
    let state = fixture();
    let runner = Mock::new(vec![]);
    let result = run_with("render", "local", state.path(), 4, 0, &runner).unwrap();
    assert_eq!(
        result["manifest"],
        state.path().join("compose.json").to_str().unwrap()
    );
    assert_eq!(
        fs::metadata(state.path().join("compose.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        read_json(&state.path().join("compose.json")).unwrap()["name"],
        "hamster-local"
    );
}
#[test]
fn up_admission_failures_preserve_previous_manifest_and_do_not_prune() {
    let state = fixture();
    let runner = Mock::new(vec![]);
    assert!(run_with("up", "local", state.path(), 4, GIB, &runner).is_err());
    assert!(runner.calls().is_empty());
    assert_eq!(
        fs::read_to_string(state.path().join("compose.json")).unwrap(),
        "previous-manifest"
    );
    let runner = Mock::new(vec![
        Ok(ID.into()),
        Ok("header\n/dev/vda 10 9 1 90% /".into()),
    ]);
    assert!(run_with("up", "local", state.path(), 4, 8 * GIB, &runner).is_err());
    assert_eq!(
        fs::read_to_string(state.path().join("compose.json")).unwrap(),
        "previous-manifest"
    );
    assert!(
        runner
            .calls()
            .iter()
            .all(|c| !c.iter().any(|v| v == "prune"))
    );
}
#[test]
fn image_probe_failure_preserves_previous_manifest() {
    let state = fixture();
    let mut replies = admitted();
    replies.push(Err(anyhow!("private runtime error")));
    let runner = Mock::new(replies);
    let error = run_with("up", "local", state.path(), 4, 8 * GIB, &runner)
        .unwrap_err()
        .to_string();
    assert!(!error.contains("private runtime error"));
    assert_eq!(
        fs::read_to_string(state.path().join("compose.json")).unwrap(),
        "previous-manifest"
    );
    let calls = runner.calls();
    assert_eq!(calls.last().unwrap()[0], "run");
    assert!(calls.last().unwrap().contains(&"--network=none".into()));
}
#[test]
fn admission_binary_probe_failure_preserves_previous_manifest() {
    let state = fixture();
    let mut replies = admitted();
    replies.push(Ok("native setup available".into()));
    replies.push(Err(anyhow!("missing system-admission")));
    let runner = Mock::new(replies);
    assert!(run_with("up", "local", state.path(), 4, 8 * GIB, &runner).is_err());
    assert_eq!(
        fs::read_to_string(state.path().join("compose.json")).unwrap(),
        "previous-manifest"
    );
    assert!(runner.calls().iter().all(|c| !c.iter().any(|v| v == "up")));
}
#[test]
fn admitted_up_uses_no_build_or_pull_and_reports_no_canary() {
    let state = fixture();
    let mut replies = admitted();
    replies.extend([
        Ok("help".into()),
        Ok("system-admission 0.1.0".into()),
        Ok(String::new()),
    ]);
    let runner = Mock::new(replies);
    let result = run_with("up", "local", state.path(), 4, 8 * GIB, &runner).unwrap();
    assert_eq!(result["started"], true);
    assert_eq!(result["end_to_end_verified"], false);
    assert!(runner.calls()[0].contains(&"label=com.docker.compose.project=hamster-local".into()));
    let calls = runner.calls();
    let command = calls.last().unwrap();
    assert!(command.ends_with(&args(&["up", "-d", "--no-build", "--pull", "never"])));
    assert_eq!(
        read_json(&state.path().join("compose.json")).unwrap()["name"],
        "hamster-local"
    );
}
#[test]
fn foundations_skip_running_service_probes_and_select_three_services() {
    let state = fixture();
    let runner = Mock::new(vec![Ok(String::new())]);
    assert!(run_with("foundations", "local", state.path(), 4, 8 * GIB, &runner).is_ok());
    assert_eq!(runner.calls().len(), 1);
    assert_eq!(
        read_json(&state.path().join("compose.json")).unwrap()["services"]
            .as_object()
            .unwrap()
            .len(),
        3
    );
}
#[test]
fn down_preserves_volumes_and_does_not_require_images_or_disk() {
    let state = fixture();
    fs::remove_file(state.path().join("images.json")).unwrap();
    let runner = Mock::new(vec![Ok(String::new())]);
    assert_eq!(
        run_with("down", "local", state.path(), 4, 0, &runner).unwrap()["stopped"],
        true
    );
    assert_eq!(runner.calls()[0].last().unwrap(), "down");
    assert!(!runner.calls()[0].contains(&"--volumes".into()));
    assert_eq!(
        fs::read_to_string(state.path().join("compose.json")).unwrap(),
        "previous-manifest"
    );
}
#[test]
fn invalid_limits_and_ambiguous_containers_never_mutate() {
    let state = fixture();
    let runner = Mock::new(vec![]);
    for min in [0, u64::MAX] {
        assert!(run_with("up", "local", state.path(), min, u64::MAX, &runner).is_err());
    }
    assert!(run_with("unknown", "local", state.path(), 4, 8 * GIB, &runner).is_err());
    for response in ["", "abcdef123456\nfedcba654321", "--option"] {
        assert!(container(&Mock::new(vec![Ok(response.into())]), "local", "deliver").is_err());
    }
}
#[test]
fn status_reports_endpoint_failures_without_claiming_end_to_end_success() {
    let state = fixture();
    let runner = Mock::new(vec![Ok("[]".into())]);
    let result = status_with("local", state.path(), &runner, |url| {
        assert!(url.starts_with("http://127.0.0.1:174"));
        if url.ends_with("/readyz") {
            None
        } else if url.ends_with("/ping") {
            Some(503)
        } else {
            Some(200)
        }
    })
    .unwrap();
    assert_eq!(result["all_endpoints_healthy"], false);
    assert_eq!(result["end_to_end_verified"], false);
    assert_eq!(result["endpoints"]["walgit"]["healthy"], false);
    assert_eq!(result["endpoints"]["clickhouse"]["status"], 503);
    assert!(runner.calls()[0].ends_with(&args(&["ps", "--all", "--format", "json"])));
    let all = status_with(
        "foundry",
        state.path(),
        &Mock::new(vec![Ok("[]".into())]),
        |_| Some(204),
    )
    .unwrap();
    assert_eq!(all["all_endpoints_healthy"], true);
    assert_eq!(all["end_to_end_verified"], false);
}

#[test]
fn component_promotion_only_replaces_pinned_service_under_existing_lease() {
    let state = fixture();
    let image = format!("example.com/signals@sha256:{}", "a".repeat(64));
    let mut replies = admitted();
    replies.push(Ok(String::new()));
    let mock = Mock::new(replies);
    with_state_lease("local", state.path(), |directory| {
        deploy_component_with(directory, "signals", &image, &mock)
    })
    .unwrap();
    let calls = mock.calls();
    assert_eq!(
        &calls.last().unwrap()[5..],
        &[
            "up",
            "-d",
            "--no-deps",
            "--no-build",
            "--pull",
            "never",
            "signals"
        ]
    );
    assert!(!calls.iter().flatten().any(|argument| argument == "build"));
    let manifest = read_json(&state.path().join("compose.json")).unwrap();
    assert_eq!(manifest["services"]["signals"]["image"], image);
}

#[test]
fn process_stdin_retains_output_bound_and_input() {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"test input").unwrap();
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).unwrap();
    assert_eq!(
        process_stdin(
            "/bin/cat",
            &[],
            Duration::from_secs(2),
            Stdio::from(file),
            64
        )
        .unwrap(),
        "test input"
    );
    assert!(
        process_stdin(
            "/bin/echo",
            &["too long".into()],
            Duration::from_secs(2),
            Stdio::null(),
            2
        )
        .is_err()
    );
}

#[test]
fn host_engine_disk_admission_uses_disposable_read_only_capacity_probe() {
    let runner = Mock::new(vec![Ok("/var/lib/docker".into()), Ok(DF.into())]);
    let lock = json!({"composition_profile":"host-docker", "docker":{"socket":"/var/run/docker.sock"},
        "images":{"deliver":format!("worker@sha256:{}", "a".repeat(64))}});
    docker_disk(&runner, "local", GIB, &lock).unwrap();
    let calls = runner.calls();
    assert!(
        calls
            .iter()
            .all(|a| !a.iter().any(|v| v == "exec" || v == "ps"))
    );
    assert_eq!(
        &calls[0][..3],
        &["--host", "unix:///var/run/docker.sock", "info"]
    );
    let probe = &calls[1];
    assert!(probe.iter().any(|v| v == "--rm"));
    assert!(
        probe
            .iter()
            .any(|v| v == "type=bind,source=/var/lib/docker,target=/probe,readonly")
    );
    assert!(probe.windows(2).any(|p| p == ["--network", "none"]));
}

#[test]
fn host_engine_low_space_holds_without_deleting_runtime_resources() {
    let runner = Mock::new(vec![Ok("/var/lib/docker".into()), Ok(DF.into())]);
    let lock = json!({"composition_profile":"host-docker", "docker":{"socket":"/var/run/docker.sock"},
        "images":{"deliver":format!("worker@sha256:{}", "a".repeat(64))}});
    assert!(docker_disk(&runner, "local", 20 * GIB, &lock).is_err());
    assert!(
        !runner
            .calls()
            .iter()
            .flatten()
            .any(|v| v == "prune" || v == "rm")
    );
}
