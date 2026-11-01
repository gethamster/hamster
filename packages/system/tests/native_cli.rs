use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output},
};
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_system"))
        .args(args)
        .output()
        .unwrap()
}
#[test]
fn version_identifies_installed_cli() {
    let output = run(&["--version"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        concat!("system ", env!("CARGO_PKG_VERSION"))
    );
}
fn success(args: &[&str]) -> Value {
    let output = run(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
#[test]
fn installed_cli_initializes_and_renders_both_scopes_without_docker() {
    let temp = tempfile::tempdir().unwrap();
    for scope in ["local", "standalone"] {
        let state = temp.path().join(scope);
        let path = state.to_str().unwrap();
        assert_eq!(
            success(&["local", "init", scope, path])["initialized"],
            true
        );
        let credentials = fs::read(state.join("credentials.json")).unwrap();
        success(&["local", "init", scope, path]);
        assert_eq!(
            fs::read(state.join("credentials.json")).unwrap(),
            credentials
        );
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
                name.to_string(),
                json!(format!("example.test/{name}@sha256:{}", "a".repeat(64))),
            )
        })
        .collect();
        fs::write(
            state.join("images.json"),
            json!({"schema_version":1,"platform":"linux/arm64","images":images}).to_string(),
        )
        .unwrap();
        success(&["local", "render", scope, path]);
        let manifest: Value =
            serde_json::from_slice(&fs::read(state.join("compose.json")).unwrap()).unwrap();
        assert_eq!(manifest["name"], format!("hamster-{scope}"));
        assert_eq!(
            fs::metadata(state.join("compose.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(
            manifest["services"]["deliver-setup"]["ports"][0]
                .as_str()
                .unwrap()
                .starts_with("127.0.0.1:")
        );
        let other = if scope == "local" {
            "standalone"
        } else {
            "local"
        };
        assert!(!run(&["local", "render", other, path]).status.success());
        assert_eq!(
            fs::read(state.join("credentials.json")).unwrap(),
            credentials
        );
    }
}
#[test]
fn command_boundaries_fail_closed_without_echoing_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let bad = temp.path().join("bad.json");
    fs::write(&bad, r#"{"private-secret":"do-not-print"}"#).unwrap();
    let path = bad.to_str().unwrap();
    let cases = vec![
        vec!["local"],
        vec!["local", "init", "local", path, "extra"],
        vec!["local", "artifact-admission", "local", path, "extra"],
        vec!["local", "probe-sandbox", "local", path, "extra"],
        vec!["local", "probe-sandbox", "invalid", path],
        vec!["local", "artifact-admission", "invalid", path],
        vec!["local", "up", "local", path, "bad-number"],
        vec!["build"],
        vec!["build", path],
        vec!["build", "cloud", path],
        vec!["promote"],
        vec!["promote", path],
        vec!["cluster"],
        vec!["acceptance"],
        vec!["acceptance", "browser", "invalid", path],
        vec!["acceptance", "git", "invalid", path, path, path],
        vec!["acceptance", "examples", path],
        vec!["clickstack-canary"],
        vec!["clickstack-canary", "http://127.0.0.1:1234", path],
        vec!["storage-canary"],
        vec!["setup", "git", "invalid", path],
    ];
    for args in cases {
        let output = run(&args);
        assert!(!output.status.success(), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !error.contains("private-secret") && !error.contains("do-not-print"),
            "{args:?}"
        );
    }
}
#[test]
fn private_canary_bootstrap_flag_is_explicit() {
    let output = run(&[
        "clickstack-canary",
        "http://127.0.0.1:1234",
        "/missing",
        "--unexpected",
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("optional --bootstrap"));
}

#[test]
fn component_plan_is_packaged_explicit_and_scope_bound() {
    let state = tempfile::tempdir().unwrap();
    let path = state.path().to_str().unwrap();
    // A forged local catalog must not redefine the packaged selection.
    fs::write(
        state.path().join("component-catalog.json"),
        r#"{"entries":[{"slug":"forged"}]}"#,
    )
    .unwrap();
    let first = success(&[
        "setup",
        "component-plan",
        "standalone",
        path,
        "deliver",
        "system-source",
    ]);
    let second = success(&[
        "setup",
        "component-plan",
        "standalone",
        path,
        "system-source",
        "deliver",
    ]);
    assert_eq!(first, second);
    assert_eq!(first.as_array().unwrap().len(), 1);
    assert_eq!(first[0]["kind"], "project-registration");
    for selection in ["all", "system", "hello", "forged", "Deliver", "../deliver"] {
        assert!(
            !run(&["setup", "component-plan", "standalone", path, selection])
                .status
                .success()
        );
    }
    assert!(
        !run(&["setup", "component-plan", "local", path, "deliver"])
            .status
            .success()
    );
    assert!(
        !run(&["setup", "component-plan", "standalone", path])
            .status
            .success()
    );
    assert!(
        !run(&[
            "setup",
            "component-plan",
            "standalone",
            path,
            "deliver",
            "deliver"
        ])
        .status
        .success()
    );
    assert!(
        !run(&[
            "setup",
            "component-plan",
            "standalone",
            path,
            "deliver",
            "--catalog",
            path
        ])
        .status
        .success()
    );
}

#[test]
fn component_connection_commands_are_explicit_and_never_fall_back_to_generic_setup() {
    let state = tempfile::tempdir().unwrap();
    for command in ["component-connection-enroll", "component-connection-status"] {
        for args in [
            vec!["setup", command],
            vec![
                "setup",
                command,
                "standalone",
                state.path().to_str().unwrap(),
            ],
            vec![
                "setup",
                command,
                "local",
                state.path().to_str().unwrap(),
                "discover",
            ],
            vec![
                "setup",
                command,
                "standalone",
                state.path().to_str().unwrap(),
                "system",
            ],
        ] {
            assert!(!run(&args).status.success());
        }
    }
    let help = run(&["--help"]);
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("component-connection-enroll|component-connection-status")
    );
    assert!(fs::read_dir(state.path()).unwrap().next().is_none());
}
