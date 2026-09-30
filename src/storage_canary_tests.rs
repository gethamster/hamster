use super::*;
#[test]
fn pressure_requires_real_allocation_and_no_capacity() {
    let pressure = json!({"pressure":true,"state":"cleanup_requested","paused":false});
    let capacity = json!({"runtimes":[{"capacity":{"available":0}}]});
    pressure_proof(30 * GIB, &pressure, &capacity).unwrap();
    assert!(pressure_proof(29 * GIB, &pressure, &capacity).is_err());
    assert!(
        pressure_proof(
            30 * GIB,
            &pressure,
            &json!({"runtimes":[{"capacity":{"available":1}}]})
        )
        .is_err()
    );
}
#[test]
fn queued_work_must_not_start_under_pressure() {
    held_proof(
        &json!({"attempts":[],"project_runtime":{"queue":[{"reason":"disk space below reserve"}]}}),
    )
    .unwrap();
    assert!(
        held_proof(&json!({"attempts":[{}],"project_runtime":{"queue":[{"reason":"disk space"}]}}))
            .is_err()
    );
    assert!(held_proof(&json!({"attempts":[],"project_runtime":{"queue":[]}})).is_err());
}
#[test]
fn recovery_requires_cleanup_and_successful_task() {
    let recovered = json!({"pressure":false,"state":"normal","cleanup_hook":{"success":true}});
    let task = json!({"task":{"status":"succeeded"}});
    let held = json!({"attempts":[]});
    assert_eq!(
        recovery_proof(30 * GIB, "task", &held, &recovered, &task).unwrap()["task_status"],
        "succeeded"
    );
    assert!(
        recovery_proof(
            30 * GIB,
            "task",
            &held,
            &recovered,
            &json!({"task":{"status":"running"}})
        )
        .is_err()
    );
    assert!(
        recovery_proof(
            30 * GIB,
            "task",
            &held,
            &json!({"pressure":true,"cleanup_hook":{"success":false}}),
            &task
        )
        .is_err()
    );
}
#[test]
fn daemon_environment_and_git_are_isolated() {
    let source = vec![
        ("HORDE_TOKEN".into(), "secret".into()),
        ("CODEHORDE_HOME".into(), "bad".into()),
        ("GIT_DIR".into(), "outside".into()),
        ("PATH".into(), "/bin".into()),
    ];
    assert_eq!(
        filtered_env(source.into_iter()),
        vec![(OsString::from("PATH"), OsString::from("/bin"))]
    );
    let workspace = tempfile::tempdir().unwrap();
    let sandbox = Sandbox::new(workspace.path()).unwrap();
    let root = sandbox.root.path().to_path_buf();
    let command = sandbox.horde();
    let env = command.get_envs().collect::<Vec<_>>();
    assert!(
        env.iter()
            .any(|(key, value)| *key == "HOME" && value == &Some(root.join("home").as_os_str()))
    );
    assert!(
        !env.iter()
            .any(|(key, _)| key.to_string_lossy().starts_with("HORDE_"))
    );
    drop(sandbox);
    assert!(!root.exists());
}
#[test]
fn condition_wait_fails_closed_and_preserves_errors() {
    assert_eq!(wait(Duration::ZERO, || Ok(Some(42))).unwrap(), 42);
    assert!(wait::<()>(Duration::ZERO, || Ok(None)).is_err());
    assert!(wait::<()>(Duration::ZERO, || Err(anyhow!("fixed error"))).is_err());
}

#[test]
fn isolated_daemon_cli_cleanup_and_recovery_write_proof_without_large_allocation() {
    use std::os::unix::fs::PermissionsExt;
    let workspace = tempfile::tempdir().unwrap();
    let program = workspace.path().join("horde-fixture");
    fs::write(&program,r#"#!/bin/sh
data="$2"
shift 2
root="$(dirname "$data")"
case "$1" in
 daemon) mkdir -p "$data"; touch "$data/daemon.sock"; while :; do sleep 1; done ;;
 inspect) if test -e "$root/recovered"; then printf '{"task":{"status":"succeeded"}}'; else printf '{"attempts":[],"project_runtime":{"queue":[{"reason":"disk space below reserve"}]}}'; fi ;;
 call) case "$2" in
  runtime_storage_configure) case "$3" in *cleanup_command*) rm -f "$root/cache.bin"; touch "$root/recovered";; esac; printf '{}' ;;
  runtime_storage_status) if test -e "$root/recovered"; then printf '{"pressure":false,"state":"normal","cleanup_hook":{"success":true}}'; else printf '{"pressure":true,"state":"cleanup_requested","paused":false}'; fi ;;
  runtime_capabilities) printf '{"runtimes":[{"capacity":{"available":0}}]}' ;;
  project_create) printf '{"id":"project"}' ;;
  submit_task) printf '{"id":"task"}' ;;
  *) printf '{}' ;;
 esac ;;
esac
"#).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let mut sandbox = Sandbox::new(workspace.path()).unwrap();
    let root = sandbox.root.path().to_path_buf();
    sandbox.horde_program = program.into_os_string();
    let output = workspace.path().join("proof.json");
    let proof = run_sandbox(sandbox, &output, 100 * GIB, |cache| {
        let blocks = allocate(cache, 4096)?;
        assert!(blocks >= 4096);
        assert_eq!(fs::metadata(cache)?.len(), 4096);
        Ok(30 * GIB)
    })
    .unwrap();
    assert_eq!(proof["task_status"], "succeeded");
    assert_eq!(proof["held_attempts"], 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(output).unwrap()).unwrap(),
        proof
    );
    assert!(!root.exists());
    assert!(!workspace.path().join(".git").exists());
}
#[test]
fn insufficient_disk_rejects_before_start_or_allocation() {
    let workspace = tempfile::tempdir().unwrap();
    let sandbox = Sandbox::new(workspace.path()).unwrap();
    assert!(
        run_sandbox(
            sandbox,
            &workspace.path().join("proof"),
            64 * GIB,
            |_| panic!("must not allocate")
        )
        .is_err()
    );
}
