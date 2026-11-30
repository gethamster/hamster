use std::{io::Write, os::unix::fs::OpenOptionsExt, process::Command};

#[test]
fn published_entrypoint_validates_private_configuration_without_network_or_listeners() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let path = directory.path().join("config.json");
    let certificate = rcgen::generate_simple_self_signed(vec!["fixture".into()])
        .expect("fixture certificate")
        .cert
        .pem();
    let config = serde_json::json!({"schema_version":1,"domain":"tryhamster.dev","access_origin":format!("https://sandbox-access.internal.{}", "tryhamster.dev"),"access_ca_pem":certificate,"tenants":[]});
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

#[test]
fn tenant_env_source_validates_the_namespace_runtime_env_without_a_config_file() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let ca = directory.path().join("ca.crt");
    std::fs::write(
        &ca,
        rcgen::generate_simple_self_signed(vec!["fixture".into()])
            .expect("fixture certificate")
            .cert
            .pem(),
    )
    .expect("public CA");
    let identity = system_identity::test_util::configuration(
        directory.path(),
        "https://tenant-a.tryhamster.dev",
        "runtime",
    );
    let owners = serde_json::json!([{"sandbox_image":format!("registry.test/oss/dashboard/thread-minion@sha256:{}","b".repeat(64)),
        "workload_template":"thread-minion","workload_template_version":"2"}]);
    let run = |source: Option<&str>, owners: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_system-sandbox-preview"));
        command
            .env_clear()
            .env("SYSTEM_AGENT_OPENSHELL_WORKSPACE", "tenant-a")
            .env(
                "SYSTEM_AGENT_OPENSHELL_ENDPOINT",
                format!("https://sandbox-access.internal.{}", "tryhamster.dev"),
            )
            .env("SYSTEM_AGENT_OPENSHELL_CA_FILE", &ca)
            .env("SANDBOX_PREVIEW_STUDIO_CA_FILE", &ca)
            .env("SYSTEM_SERVICE_IDENTITY_FILE", &identity)
            .env(
                "SYSTEM_AGENT_OPENSHELL_IMAGE",
                format!("registry.test/system-agent@sha256:{}", "a".repeat(64)),
            )
            .env("SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE", "system-agent")
            .env("SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION", "1")
            .arg("check-config");
        if let Some(source) = source {
            command.env("SANDBOX_PREVIEW_SOURCE", source);
        }
        if let Some(owners) = owners {
            command.env("SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS", owners);
        }
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command.output().expect("entrypoint")
    };
    let output = run(Some("tenant-env"), Some(&owners.to_string()));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"Preview configuration is valid.\n");
    let output = run(Some("tenant-env"), None);
    assert!(
        output.status.success(),
        "a tenant without a thread owner still starts: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for source in [None, Some("tenant")] {
        let output = run(source, Some(&owners.to_string()));
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("SANDBOX_PREVIEW_CONFIG is required")
        );
    }
}
