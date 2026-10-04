#[cfg(unix)]
#[test]
fn scoped_exec_preserves_pid_argv_and_exit_status_without_ambient_secrets() {
    use std::{fs, process::Command};
    let fixture = tempfile::tempdir().unwrap();
    let environment = fixture.path().join("runtime.env");
    fs::write(
        &environment,
        "ADAM_DB=/private/owner.db\nLITERAL=  \"$opaque\"  \n",
    )
    .unwrap();
    let executable = env!("CARGO_BIN_EXE_system");
    let output = fixture.path().join("observed");
    let shell = "printf '%s\\n' \"$$\" \"$1\" \"$ADAM_DB\" \"$LITERAL\" \"${AMBIENT_SECRET-unset}\" > \"$2\"; exit 7";
    let mut child = Command::new(executable)
        .args([
            "runtime",
            "exec",
            &format!("raw:{}", environment.display()),
            "--",
            "sh",
            "-c",
            shell,
            "child",
            "arg with spaces",
            output.to_str().unwrap(),
        ])
        .env("AMBIENT_SECRET", "must-not-forward")
        .spawn()
        .unwrap();
    let pid = child.id();
    assert_eq!(child.wait().unwrap().code(), Some(7));
    let text = fs::read_to_string(output).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(
        lines,
        [
            pid.to_string(),
            "arg with spaces".into(),
            "/private/owner.db".into(),
            "  \"$opaque\"  ".into(),
            "unset".into()
        ]
    );
}

#[test]
fn child_help_flag_is_forwarded_without_system_help_interception() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_system"))
        .args([
            "runtime",
            "exec",
            "--",
            "/bin/sh",
            "-c",
            "printf '%s' \"$1\"",
            "child",
            "--help",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "--help");
}
