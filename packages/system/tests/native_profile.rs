//! The installed CLI stages an archive and replaces itself with a native process.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
#[test]
fn native_profile_cli_prepares_and_executes_from_unrelated_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let archive = root.join("fixture.tar.gz");
    let source =
        b"#!/bin/sh\nprintf '%s\\n' \"$ADAM_SANDBOX\" \"$HOME\" \"${DOCKER_HOST-unset}\" \"$1\"\n";
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(source.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, "bin/server", &source[..])
        .unwrap();
    let mut child = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(fs::File::create(&archive).unwrap())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&builder.into_inner().unwrap())
        .unwrap();
    assert!(child.wait().unwrap().success());
    let bytes = fs::read(&archive).unwrap();
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    let manifest = serde_json::json!({"schemaVersion":1,"name":"native-cli-test","artifacts":{"fixture":{
        "archive":"fixture.tar.gz","sha256":format!("{:x}",Sha256::digest(&bytes)),"bytes":bytes.len(),
        "platform":{"os":os,"architecture":std::env::consts::ARCH},"sourceCommit":"a".repeat(40)}},
        "services":{"agent":{"artifact":"fixture","role":"agent","executable":"bin/server",
            "arguments":["{port:http}"],"ports":{"http":18099},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}});
    let profile = root.join("profile.json");
    fs::write(&profile, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let state = root.join("state");
    let cli = env!("CARGO_BIN_EXE_system");
    let output = Command::new(cli)
        .args(["native", "prepare"])
        .arg(&profile)
        .arg("--state-dir")
        .arg(&state)
        .current_dir("/")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let prepared: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(prepared["completeSystem"], false);
    let output = Command::new(cli)
        .args(["native", "run"])
        .arg(&profile)
        .args(["agent", "--state-dir"])
        .arg(&state)
        .env("DOCKER_HOST", "tcp://forbidden:2375")
        .env("ADAM_SANDBOX", "docker")
        .current_dir("/")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "process\n{}\nunset\n18099\n",
            state.join("home/agent").display()
        )
    );
    let schema: serde_json::Value = serde_json::from_str(include_str!(
        "../../../distribution/native/profile.schema.json"
    ))
    .unwrap();
    assert!(
        jsonschema::validator_for(&schema)
            .unwrap()
            .is_valid(&manifest)
    );
}
