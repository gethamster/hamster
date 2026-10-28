use std::{io::Write, os::unix::fs::OpenOptionsExt, process::Command};

#[test]
fn published_entrypoint_validates_private_configuration_without_network_or_listeners() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let path = directory.path().join("config.json");
    let certificate = rcgen::generate_simple_self_signed(vec!["fixture".into()])
        .expect("fixture certificate")
        .cert
        .pem();
    let config = serde_json::json!({"schema_version":1,"domain":"tryhamster.dev","access_origin":"https://sandbox-access.internal.tryhamster.dev","access_ca_pem":certificate,"tenants":[]});
    let write = |value: &serde_json::Value| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .expect("private fixture");
        file.write_all(value.to_string().as_bytes())
            .expect("fixture write");
    };
    write(&config);
    let run = |argument: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_system-sandbox-preview"));
        command
            .env_clear()
            .env("SANDBOX_PREVIEW_CONFIG", &path)
            .arg(argument);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command.output().expect("entrypoint")
    };
    let output = run("check-config");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"Preview configuration is valid.\n");
    let output = run("unknown-command");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Usage:"));
    let mut invalid = config;
    invalid["schema_version"] = serde_json::json!(99);
    write(&invalid);
    let output = run("check-config");
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("BEGIN CERTIFICATE"));
}
