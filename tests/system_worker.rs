use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn helper_capability_can_be_checked_without_docker() {
    let output = Command::new(env!("CARGO_BIN_EXE_system-worker"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("publish")
    );
}

#[test]
fn invalid_worker_requests_do_not_echo_input() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_system-worker"))
        .arg("publish")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"secret":"do-not-echo"}"#)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        !String::from_utf8(output.stderr)
            .unwrap()
            .contains("do-not-echo")
    );
}
