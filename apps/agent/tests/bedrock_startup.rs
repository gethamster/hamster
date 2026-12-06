//! A compiled Bedrock descriptor is not permission to serve without its broker.
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn bedrock_runtime_refuses_missing_broker_before_serving() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_system-agent"))
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env_clear()
        .env("SYSTEM_AGENT_PROFILE", "studio")
        .env("SYSTEM_AGENT_SANDBOX_BACKEND", "openshell")
        .env("SYSTEM_AGENT_MODEL_PROVIDER", "bedrock")
        .env("SYSTEM_AGENT_MODEL_ID", "us.anthropic.claude-sonnet-4-6")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let _ = child.wait();
            panic!("Bedrock startup did not refuse its missing broker");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Bedrock requires the hosted model broker"),
        "{error}"
    );
}
