use super::*;
use std::collections::BTreeMap;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn reconciliation_restores_nonzero_installed_offset_without_changing_inputs() {
    let state = tempfile::tempdir().unwrap();
    private(
        &state.path().join("installation.json"),
        &json!({"schemaVersion":1,"scope":"local","ready":true,"portOffset":10000}),
    );
    let (_, mut options) = parse(&[
        "install".into(),
        "--state-dir".into(),
        state.path().display().to_string(),
        "--release-dir".into(),
        "/private/task-mirror".into(),
        "--config".into(),
        "/private/task-config.json".into(),
    ])
    .unwrap();
    for requested in [0, 1] {
        options.port_offset = requested;
        let restored = docker_reconcile_options(options.clone()).unwrap();
        assert_eq!(restored.port_offset, 10000);
        assert!(
            matches!(restored.source, ReleaseSource::Directory(ref path) if path == Path::new("/private/task-mirror"))
        );
        assert_eq!(restored.config, options.config);
    }
}

#[test]
fn reconciliation_rejects_invalid_offsets_and_interrupted_receipts() {
    let state = tempfile::tempdir().unwrap();
    let (_, options) = parse(&[
        "install".into(),
        "--state-dir".into(),
        state.path().display().to_string(),
    ])
    .unwrap();
    let path = state.path().join("installation.json");
    for offset in [
        Value::Null,
        json!(-1),
        json!(1.5),
        json!(47001),
        json!(65536),
    ] {
        private(
            &path,
            &json!({"schemaVersion":1,"scope":"local","ready":true,"portOffset":offset}),
        );
        let before = fs::read(&path).unwrap();
        assert!(
            docker_reconcile_options(options.clone()).is_err(),
            "{offset}"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    for invalid in [
        json!({"schemaVersion":1,"scope":"local","ready":false,"portOffset":10000}),
        json!({"schemaVersion":2,"scope":"local","ready":true,"portOffset":10000}),
        json!({"schemaVersion":1,"scope":"standalone","ready":true,"portOffset":10000}),
    ] {
        private(&path, &invalid);
        assert!(docker_reconcile_options(options.clone()).is_err());
    }
}

fn prepare_until_missing_release(state: &Path, source: &Path, offset: u16) {
    let result = release::prepare_selected(
        InstallOptions {
            track: None,
            scope: "standalone".into(),
            state: state.into(),
            source: ReleaseSource::Directory(source.into()),
            port_offset: offset,
            config: None,
        },
        None,
    );
    let error = result.err().expect("fixture has no release artifacts");
    assert!(
        error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound),
        "prepare must reach the absent release artifact: {error:#}"
    );
}

fn config(state: &Path, name: &str) -> String {
    fs::read_to_string(state.join("config").join(name)).unwrap()
}

fn check_offset(state: &Path, offset: u16) {
    for file in ["discover.env", "discover-runs.env"] {
        let env = config(state, file);
        assert!(
            env.contains(&format!(
                "ADAM_BROWSER_PUBLIC_ORIGIN='http://standalone.localhost:{}'",
                17300 + offset
            )),
            "{file} public origin"
        );
        for port in [17330, 17331, 17332] {
            assert!(
                env.contains(&format!("http://127.0.0.1:{}", port + offset)),
                "{file} preview origin {port}"
            );
        }
    }
    let release: Value = serde_json::from_str(&config(state, "release.json")).unwrap();
    let compose = &release["projects"][0]["docker_compose"];
    assert_eq!(compose["port"], 17320 + offset);
    assert_eq!(compose["preview_port"], 17330 + offset);
    assert_eq!(
        compose["preview_url"],
        format!("http://127.0.0.1:{}", 17330 + offset)
    );
    assert_eq!(compose["container_port"], 8080);
}

#[test]
fn preinitialized_offset_survives_interrupted_prepare_and_plain_init() {
    for offset in [1, 2000] {
        let state = tempfile::tempdir().unwrap();
        let missing = tempfile::tempdir().unwrap();
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        assert!(
            !state.path().join("bootstrap-offset.json").exists(),
            "plain init remains unbound"
        );
        let storage = state.path().join("config/storage-policy.json");
        let mut policy: Value =
            serde_json::from_str(&fs::read_to_string(&storage).unwrap()).unwrap();
        policy["automatic_cleanup"] = json!(false);
        policy["cleanup_command"] = json!([]);
        fs::write(&storage, serde_json::to_vec(&policy).unwrap()).unwrap();
        let credentials = fs::read(state.path().join("credentials.json")).unwrap();
        for _ in 0..3 {
            prepare_until_missing_release(state.path(), missing.path(), offset);
            check_offset(state.path(), offset);
            crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
            check_offset(state.path(), offset);
            let actual: Value =
                serde_json::from_str(&config(state.path(), "storage-policy.json")).unwrap();
            assert_eq!(actual, policy);
            assert_eq!(
                fs::read(state.path().join("credentials.json")).unwrap(),
                credentials
            );
        }
    }
}

#[test]
fn fresh_prepare_retry_does_not_reoffset_overlapping_ports() {
    for offset in [1, 2000] {
        let parent = tempfile::tempdir().unwrap();
        let state = parent.path().join("new-state");
        let missing = tempfile::tempdir().unwrap();
        for _ in 0..3 {
            prepare_until_missing_release(&state, missing.path(), offset);
            check_offset(&state, offset);
        }
    }
}

fn private(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn marker(state: &Path, offset: u16, phase: &str) {
    private(
        &state.join("bootstrap-offset.json"),
        &json!({"schemaVersion":1,"scope":"standalone","portOffset":offset,"state":phase}),
    );
}

fn snapshot(state: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(state.join("config"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .chain([
            state.join("credentials.json"),
            state.join("bootstrap-offset.json"),
        ])
        .filter(|path| path.is_file())
        .map(|path| (path.to_string_lossy().into_owned(), fs::read(path).unwrap()))
        .collect()
}

#[test]
fn pending_offset_recovers_mixed_pristine_and_selected_fields_without_drift() {
    for offset in [1, 2000] {
        let state = tempfile::tempdir().unwrap();
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        let path = state.path().join("config/release.json");
        let mut release: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        release["projects"][0]["docker_compose"]["port"] = json!(17320 + offset);
        private(&path, &release);
        marker(state.path(), offset, "pending");
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        check_offset(state.path(), offset);
        let bound: Value =
            serde_json::from_slice(&fs::read(state.path().join("bootstrap-offset.json")).unwrap())
                .unwrap();
        assert_eq!(bound["state"], "ready");
        let before = snapshot(state.path());
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        assert_eq!(snapshot(state.path()), before);
    }
}

#[test]
fn pending_publication_recovers_missing_files_only_with_retained_complete_credentials() {
    for phase in ["pending", "ready", "unbound", "incomplete-credentials"] {
        let state = tempfile::tempdir().unwrap();
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        if phase != "unbound" {
            marker(
                state.path(),
                1,
                if phase == "incomplete-credentials" {
                    "pending"
                } else {
                    phase
                },
            );
        }
        for file in ["discover.env", "release.json", "deliver.env"] {
            fs::remove_file(state.path().join("config").join(file)).unwrap();
        }
        if phase == "incomplete-credentials" {
            let path = state.path().join("credentials.json");
            let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            value.as_object_mut().unwrap().remove("human");
            private(&path, &value);
        }
        let before = snapshot(state.path());
        let credentials = fs::read(state.path().join("credentials.json")).unwrap();
        let result = crate::bootstrap::init::initialize("standalone", state.path());
        if phase == "pending" {
            result.unwrap();
            check_offset(state.path(), 1);
            assert_eq!(
                fs::read(state.path().join("credentials.json")).unwrap(),
                credentials
            );
        } else {
            assert!(result.is_err(), "{phase}");
            assert_eq!(snapshot(state.path()), before, "{phase}");
        }
    }
}

#[test]
fn custom_operator_origins_and_release_fields_survive_selection_and_later_init() {
    let state = tempfile::tempdir().unwrap();
    let missing = tempfile::tempdir().unwrap();
    crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
    for name in ["discover.env", "discover-runs.env"] {
        let path = state.path().join("config").join(name);
        let custom = config(state.path(), name)
            .replace("http://standalone.localhost:17300", "http://custom.localhost:17300/operator")
            .replace("[\"http://127.0.0.1:17330\",\"http://127.0.0.1:17331\",\"http://127.0.0.1:17332\"]", "[\"https://preview.example.test\"]");
        fs::write(path, custom).unwrap();
    }
    let path = state.path().join("config/release.json");
    let mut release: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    release["projects"][0]["docker_compose"]["port"] = json!(23123);
    release["projects"][0]["docker_compose"]["preview_url"] =
        json!("http://localhost:17330/operator");
    private(&path, &release);
    prepare_until_missing_release(state.path(), missing.path(), 1);
    for name in ["discover.env", "discover-runs.env"] {
        let env = config(state.path(), name);
        assert!(env.contains("http://custom.localhost:17300/operator"));
        assert!(env.contains("[\"https://preview.example.test\"]"));
    }
    let actual: Value = serde_json::from_str(&config(state.path(), "release.json")).unwrap();
    assert_eq!(actual["projects"][0]["docker_compose"]["port"], 23123);
    assert_eq!(
        actual["projects"][0]["docker_compose"]["preview_url"],
        "http://localhost:17330/operator"
    );
    assert_eq!(
        actual["projects"][0]["docker_compose"]["preview_port"],
        17331
    );
    // A ready binding must not reinterpret an operator's later intentional default.
    let env = config(state.path(), "discover.env").replace(
        "http://custom.localhost:17300/operator",
        "http://standalone.localhost:17300",
    );
    fs::write(state.path().join("config/discover.env"), env).unwrap();
    let before = snapshot(state.path());
    crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
    assert_eq!(snapshot(state.path()), before);
}

#[test]
fn local_project_port_migration_matches_identity_after_reordering() {
    let state = tempfile::tempdir().unwrap();
    crate::bootstrap::init::initialize("local", state.path()).unwrap();
    let path = state.path().join("config/release.json");
    let mut release: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    release["projects"].as_array_mut().unwrap().reverse();
    let original = release.clone();
    private(&path, &release);
    for _ in 0..2 {
        crate::bootstrap::init::initialize_for_install("local", state.path(), 1).unwrap();
        let actual: Value = serde_json::from_str(&config(state.path(), "release.json")).unwrap();
        for (old, new) in original["projects"]
            .as_array()
            .unwrap()
            .iter()
            .zip(actual["projects"].as_array().unwrap())
        {
            assert_eq!(old["project_id"], new["project_id"]);
            for key in ["port", "preview_port"] {
                assert_eq!(
                    new["docker_compose"][key].as_u64().unwrap(),
                    old["docker_compose"][key].as_u64().unwrap() + 1
                );
            }
        }
    }
}

#[test]
fn malformed_private_marker_or_conflicting_selection_cannot_change_configuration() {
    for invalid in [
        "schema",
        "scope",
        "range",
        "negative",
        "float",
        "unknown",
        "phase",
        "duplicate",
        "public",
        "oversized",
        "symlink",
        "request",
        "receipt",
    ] {
        let state = tempfile::tempdir().unwrap();
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        let path = state.path().join("bootstrap-offset.json");
        let mut value =
            json!({"schemaVersion":1,"scope":"standalone","portOffset":2000,"state":"pending"});
        match invalid {
            "schema" => value["schemaVersion"] = json!(2),
            "scope" => value["scope"] = json!("local"),
            "range" => value["portOffset"] = json!(47001),
            "negative" => value["portOffset"] = json!(-1),
            "float" => value["portOffset"] = json!(1.5),
            "unknown" => value["unexpected"] = json!(true),
            "phase" => value["state"] = json!("unknown"),
            _ => {}
        }
        private(&path, &value);
        match invalid {
            "public" => fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap(),
            "oversized" => fs::write(&path, " ".repeat(4097)).unwrap(),
            "duplicate" => fs::write(&path, "{\"schemaVersion\":1,\"scope\":\"studio\",\"portOffset\":2000,\"portOffset\":1,\"state\":\"pending\"}").unwrap(),
            "symlink" => {
                fs::remove_file(&path).unwrap();
                symlink(state.path().join("credentials.json"), &path).unwrap();
            }
            "receipt" => private(&state.path().join("installation.json"), &json!({"schemaVersion":1,"scope":"standalone","portOffset":1})),
            _ => {}
        }
        let before = snapshot(state.path());
        let offset = if invalid == "request" { 1 } else { 2000 };
        assert!(
            crate::bootstrap::init::initialize_for_install("standalone", state.path(), offset)
                .is_err(),
            "{invalid}"
        );
        assert_eq!(snapshot(state.path()), before, "{invalid}");
    }
}

#[test]
fn legacy_docker_receipt_is_imported_but_native_and_cloud_keep_their_owners() {
    for profile in [None, Some("docker"), Some("native"), Some("cloud")] {
        let state = tempfile::tempdir().unwrap();
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        let mut receipt = json!({"schemaVersion":1,"scope":"standalone","portOffset":2000});
        if let Some(profile) = profile {
            receipt["profile"] = json!(profile);
        }
        private(&state.path().join("installation.json"), &receipt);
        crate::bootstrap::init::initialize("standalone", state.path()).unwrap();
        if matches!(profile, Some("native" | "cloud")) {
            assert!(!state.path().join("bootstrap-offset.json").exists());
            check_offset(state.path(), 0);
        } else {
            check_offset(state.path(), 2000);
            let before = snapshot(state.path());
            assert!(
                crate::bootstrap::init::initialize_for_install("standalone", state.path(), 1)
                    .is_err()
            );
            assert_eq!(snapshot(state.path()), before);
        }
    }
}
