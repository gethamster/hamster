use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn bridge_upgrade_preserves_extra_grants_and_migrates_known_legacy_aliases() {
    let state = tempfile::tempdir().unwrap();
    initialize("foundry", state.path()).unwrap();
    let path = state.path().join("config/bridge.json");
    let mut bridge = read_json(&path).unwrap();
    let canonical = bridge["projects"][0]["project_id"].clone();
    bridge["projects"][0]["project_id"] = json!("system");
    let extra =
        json!({"project_id":"79d83c80-4c88-56b3-a722-4d8246d18b8c","token_sha256":"a".repeat(64)});
    bridge["projects"]
        .as_array_mut()
        .unwrap()
        .push(extra.clone());
    write_json(&path, &bridge, 0o644).unwrap();
    initialize("foundry", state.path()).unwrap();
    let result = read_json(&path).unwrap();
    assert_eq!(result["projects"].as_array().unwrap().len(), 2);
    assert_eq!(result["projects"][0]["project_id"], canonical);
    assert!(result["projects"].as_array().unwrap().contains(&extra));
    let before = fs::read(&path).unwrap();
    initialize("foundry", state.path()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn ambiguous_or_conflicting_bridge_grants_fail_without_replacing_configuration() {
    for invalid in [
        "duplicate",
        "alias-duplicate",
        "canonical-token",
        "bad-hash",
        "raw-token",
        "duplicate-field",
    ] {
        let state = tempfile::tempdir().unwrap();
        initialize("foundry", state.path()).unwrap();
        let path = state.path().join("config/bridge.json");
        let mut bridge = read_json(&path).unwrap();
        match invalid {
            "duplicate" | "alias-duplicate" => {
                let mut row = bridge["projects"][0].clone();
                if invalid == "alias-duplicate" {
                    row["project_id"] = json!("system");
                }
                bridge["projects"].as_array_mut().unwrap().push(row);
            }
            "canonical-token" => bridge["projects"][0]["token_sha256"] = json!("f".repeat(64)),
            "bad-hash" => bridge["projects"][0]["token_sha256"] = json!("short"),
            "raw-token" => {
                bridge["projects"][0]["token"] = json!("do-not-retain-raw-credentials-here")
            }
            _ => {}
        }
        let source = if invalid == "duplicate-field" {
            format!("{{\"projects\":[],\"projects\":{}}}", bridge["projects"])
        } else {
            bridge.to_string()
        };
        atomic_write(&path, &source, 0o644).unwrap();
        let credentials = fs::read(state.path().join("credentials.json")).unwrap();
        assert!(initialize("foundry", state.path()).is_err(), "{invalid}");
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        assert_eq!(
            fs::read(state.path().join("credentials.json")).unwrap(),
            credentials
        );
    }
}

#[test]
fn delivery_observation_credential_is_private_scoped_and_stable() {
    for scope in ["local", "foundry"] {
        let state = tempfile::tempdir().unwrap();
        initialize(scope, state.path()).unwrap();
        let credentials = read_json(&state.path().join("credentials.json")).unwrap();
        let token = credentials["signals_delivery"]
            .as_str()
            .expect("dedicated producer credential");
        assert!(token.len() >= 32);
        assert_ne!(credentials["signals"], credentials["signals_delivery"]);
        let path = state.path().join("config/signals-deliver-token");
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), token);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let signals = read_text(&state.path().join("config/signals.env")).unwrap();
        let session_secret = credentials["clickstack_session"]
            .as_str()
            .expect("private ClickStack session credential");
        assert!(session_secret.len() >= 32);
        assert_ne!(credentials["signals"], credentials["clickstack_session"]);
        assert_eq!(
            env_value(&signals, "EXPRESS_SESSION_SECRET").unwrap(),
            session_secret
        );
        assert_eq!(
            fs::metadata(state.path().join("config/signals.env"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let grants: Value =
            serde_json::from_str(&env_value(&signals, "SERVICE_GRANTS_JSON").unwrap()).unwrap();
        assert_eq!(grants.as_array().unwrap().len(), 1);
        assert_eq!(grants[0]["tenant_id"], scope);
        assert_eq!(grants[0]["project_id"], "system-operations");
        assert_eq!(
            grants[0]["allowed_operations"],
            json!(["observations:create"])
        );
        let policy = read_json(&state.path().join("config/operational-observations.json")).unwrap();
        assert_eq!(policy["scope"], scope);
        for source in policy["projects"].as_array().unwrap() {
            assert_eq!(source["enabled"], false);
            assert_eq!(source["tenant_id"], scope);
            assert_eq!(source["token_file"], "/run/system/telemetry/token");
        }
        for name in [
            "discover.env",
            "discover-runs.env",
            "deliver.env",
            "release.env",
        ] {
            assert!(
                !read_text(&state.path().join("config").join(name))
                    .unwrap()
                    .contains(token)
            );
        }
        initialize(scope, state.path()).unwrap();
        assert_eq!(
            credentials,
            read_json(&state.path().join("credentials.json")).unwrap()
        );
        assert_eq!(token, fs::read_to_string(path).unwrap().trim());
    }
}

#[test]
fn telemetry_upgrade_preserves_existing_credentials_grants_and_operator_policy() {
    let state = tempfile::tempdir().unwrap();
    initialize("foundry", state.path()).unwrap();
    let credentials_path = state.path().join("credentials.json");
    let current = read_json(&credentials_path).unwrap();
    let original = Value::Object(
        current
            .as_object()
            .unwrap()
            .iter()
            .filter(|(key, _)| key.as_str() != "signals_delivery")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    write_json(&credentials_path, &original, 0o600).unwrap();
    fs::remove_file(state.path().join("config/signals-deliver-token")).unwrap();
    fs::remove_file(state.path().join("config/operational-observations.json")).unwrap();
    let env_path = state.path().join("config/signals.env");
    let old = read_text(&env_path)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("SERVICE_GRANTS_JSON="))
        .collect::<Vec<_>>()
        .join("\n");
    let other_grant = json!({"caller_id":"existing-producer","tenant_id":"foundry",
        "project_id":"other-system-project","token_sha256":"b".repeat(64),
        "allowed_operations":["observations:create"]});
    fs::write(&env_path, format!("{old}\nSERVICE_GRANTS_JSON='{}'\nPOLICY_JSON='{{\"allowed_actions\":{{}}}}'\nCUSTOM='preserved'\n",json!([other_grant]))).unwrap();
    initialize("foundry", state.path()).unwrap();
    let upgraded = read_json(&credentials_path).unwrap();
    for (key, value) in original.as_object().unwrap() {
        assert_eq!(&upgraded[key], value, "existing credential must not rotate");
    }
    let env = read_text(&env_path).unwrap();
    let grants: Vec<Value> =
        serde_json::from_str(&env_value(&env, "SERVICE_GRANTS_JSON").unwrap()).unwrap();
    assert_eq!(grants.len(), 2);
    assert_eq!(grants[0], other_grant);
    assert_eq!(
        env_value(&env, "POLICY_JSON").unwrap(),
        r#"{"allowed_actions":{}}"#
    );
    assert!(env.contains("CUSTOM='preserved'"));
    initialize("foundry", state.path()).unwrap();
    assert_eq!(upgraded, read_json(&credentials_path).unwrap());
    assert_eq!(env, read_text(&env_path).unwrap());
}

#[test]
fn browser_release_observation_credentials_stay_in_the_runs_service() {
    for scope in ["local", "foundry"] {
        let state = tempfile::tempdir().unwrap();
        initialize(scope, state.path()).unwrap();
        let path = state.path().join("config/discover-runs.env");
        let source = read_text(&path).unwrap();
        let old = source
            .lines()
            .filter(|line| !line.starts_with("ADAM_RUNS_OBSERVATIONS_"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&path, format!("{old}\nCUSTOM='preserved'\n")).unwrap();
        initialize(scope, state.path()).unwrap();
        let runs = read_text(&path).unwrap();
        assert_eq!(
            env_value(&runs, "ADAM_RUNS_OBSERVATIONS_URL").unwrap(),
            "http://signals:8080"
        );
        let tokens: Value = serde_json::from_str(
            &env_value(&runs, "ADAM_RUNS_OBSERVATIONS_TENANT_TOKENS_JSON").unwrap(),
        )
        .unwrap();
        let credentials = read_json(&state.path().join("credentials.json")).unwrap();
        assert_eq!(tokens, json!({(scope): credentials["signals"]}));
        assert!(runs.contains("CUSTOM='preserved'"));
        for name in ["discover.env", "deliver.env"] {
            let env = read_text(&state.path().join("config").join(name)).unwrap();
            assert!(!env.contains("ADAM_RUNS_OBSERVATIONS_"));
            assert!(!env.contains(credentials["signals"].as_str().unwrap()));
        }
    }
}

#[test]
fn admission_bootstrap_adds_a_scoped_token_and_preserves_it_on_repeat() {
    let state = tempfile::tempdir().unwrap();
    initialize("local", state.path()).unwrap();
    let path = state.path().join("config/registry-admission-token");
    let before = fs::read_to_string(&path).expect("admission credential generated");
    assert!(before.trim().len() >= 32);
    let config = read_json(&state.path().join("config/registry-admission.json")).unwrap();
    assert_eq!(config["scope"], "local");
    assert_eq!(config["registry_root"], "/registry");
    assert_eq!(config["max_registry_bytes"], 6 * 1024 * 1024 * 1024_u64);
    initialize("local", state.path()).unwrap();
    assert_eq!(before, fs::read_to_string(path).unwrap());
}

#[test]
fn new_installation_has_stable_identities_and_private_credentials() {
    for scope in ["foundry", "local"] {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        initialize(scope, &state).unwrap();
        let original = fs::read(state.join("credentials.json")).unwrap();
        let credentials: Value = serde_json::from_slice(&original).unwrap();
        assert_eq!(credentials["scope"], scope);
        assert_eq!(credentials["git"], credentials["git_operator"]);
        assert_eq!(
            fs::metadata(state.join("credentials.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(state.join("config"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let release_before = fs::read(state.join("config/release.json")).unwrap();
        let env_before = fs::read(state.join("config/release.env")).unwrap();
        initialize(scope, &state).unwrap();
        assert_eq!(
            release_before,
            fs::read(state.join("config/release.json")).unwrap()
        );
        assert_eq!(
            env_before,
            fs::read(state.join("config/release.env")).unwrap()
        );
        assert_eq!(original, fs::read(state.join("credentials.json")).unwrap());
        let projects: Value =
            serde_json::from_slice(&fs::read(state.join("project-map.json")).unwrap()).unwrap();
        assert_eq!(
            projects.as_object().unwrap().len(),
            if scope == "local" { 3 } else { 1 }
        );
        let release = fs::read_to_string(state.join("config/release.json")).unwrap();
        assert!(!release.contains("@{"));
    }
}

#[test]
fn existing_operator_settings_and_secrets_are_not_reset() {
    let state = tempfile::tempdir().unwrap();
    initialize("foundry", state.path()).unwrap();
    let file = state.path().join("config/deliver.env");
    fs::write(&file, "HORDE_CONCURRENCY='2'\nCUSTOM='preserved'\n").unwrap();
    let storage = state.path().join("config/storage-policy.json");
    fs::write(&storage, "{\"custom\":true}").unwrap();
    initialize("foundry", state.path()).unwrap();
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "HORDE_CONCURRENCY='2'\nCUSTOM='preserved'\n"
    );
    assert_eq!(fs::read_to_string(storage).unwrap(), "{\"custom\":true}");
}

#[test]
fn incomplete_or_wrong_scope_installation_is_not_reinitialized() {
    let state = tempfile::tempdir().unwrap();
    initialize("local", state.path()).unwrap();
    assert!(initialize("foundry", state.path()).is_err());
    let original = fs::read(state.path().join("credentials.json")).unwrap();
    fs::remove_file(state.path().join("config/release.env")).unwrap();
    assert!(initialize("local", state.path()).is_err());
    assert_eq!(
        original,
        fs::read(state.path().join("credentials.json")).unwrap()
    );
}

#[test]
fn symlinked_configuration_is_rejected_without_touching_target() {
    let parent = tempfile::tempdir().unwrap();
    let target = parent.path().join("target");
    fs::create_dir(&target).unwrap();
    let state = parent.path().join("state");
    fs::create_dir(&state).unwrap();
    symlink(&target, state.join("config")).unwrap();
    assert!(initialize("local", &state).is_err());
    assert_eq!(fs::read_dir(target).unwrap().count(), 0);
}
#[test]
fn bootstrap_contracts_keep_uuids_and_source_slugs_separate() {
    let state = tempfile::tempdir().unwrap();
    initialize("local", state.path()).unwrap();
    let map = read_json(&state.path().join("project-map.json")).unwrap();
    let runs = read_text(&state.path().join("config/discover-runs.env")).unwrap();
    let grants: Value =
        serde_json::from_str(&env_value(&runs, "ADAM_RUNS_GRANTS_JSON").unwrap()).unwrap();
    let repos: Value =
        serde_json::from_str(&env_value(&runs, "ADAM_RUNS_PROJECT_REPOSITORIES_JSON").unwrap())
            .unwrap();
    for (slug, id) in map.as_object().unwrap() {
        let expected = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!("https://horde.sh/installations/local/projects/{slug}").as_bytes(),
        );
        assert_eq!(id, &json!(expected.to_string()));
        assert!(
            grants
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["project_id"] == *id
                    && g["roles"] == json!(["operator", "approver", "release"]))
        );
        assert!(
            repos
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["project_id"] == *id && r["repo"] == format!("/workspace/{slug}"))
        );
    }
    let credentials = read_json(&state.path().join("credentials.json")).unwrap();
    let mut tokens =
        std::collections::HashSet::from([credentials["git_operator"].as_str().unwrap()]);
    for group in ["git_release", "git_upstream", "git_proxy"] {
        for value in credentials[group].as_object().unwrap().values() {
            assert!(tokens.insert(value.as_str().unwrap()));
        }
    }
    let walgit = read_text(&state.path().join("config/walgit.toml")).unwrap();
    assert_eq!(walgit.matches("admin = true").count(), 1);
    assert!(walgit.contains("auto_create_on_push = false"));
}

#[test]
fn browser_origins_and_foundry_preview_secrets_remain_separate() {
    for (scope, port) in [("local", 17400), ("foundry", 17300)] {
        let state = tempfile::tempdir().unwrap();
        initialize(scope, state.path()).unwrap();
        for name in ["discover.env", "discover-runs.env"] {
            let env = read_text(&state.path().join("config").join(name)).unwrap();
            assert_eq!(
                env_value(&env, "ADAM_BROWSER_PUBLIC_ORIGIN").unwrap(),
                format!("http://{scope}.localhost:{port}")
            );
            assert!(!env.contains("ANTHROPIC_API_KEY"));
        }
        let release = read_json(&state.path().join("config/release.json")).unwrap();
        assert!(
            release["projects"][0]["docker_compose"]["preview_url"]
                .as_str()
                .unwrap()
                .starts_with("http://127.0.0.1:")
        );
        if scope == "foundry" {
            let credentials = read_json(&state.path().join("credentials.json")).unwrap();
            assert!(
                !release
                    .to_string()
                    .contains(credentials["signals_preview"].as_str().unwrap())
            );
            assert_eq!(
                release["projects"][0]["docker_compose"]["runtime_env"]["DATABASE_PATH"],
                "SIGNALS_PREVIEW_DATABASE_PATH"
            );
            assert_eq!(
                release["projects"][0]["required_checks"],
                json!([["docker", "build", "--target", "checks", "."]])
            );
        }
    }
}

#[test]
fn grants_upgrade_and_cache_defaults_preserve_operator_state() {
    let state = tempfile::tempdir().unwrap();
    initialize("foundry", state.path()).unwrap();
    let credentials = fs::read(state.path().join("credentials.json")).unwrap();
    for name in ["discover.env", "discover-runs.env"] {
        let path = state.path().join("config").join(name);
        let original = read_text(&path).unwrap();
        let mut grants: Value =
            serde_json::from_str(&env_value(&original, "ADAM_RUNS_GRANTS_JSON").unwrap()).unwrap();
        grants[0]["roles"] = json!(["operator", "custom"]);
        let updated = merge_env(
            &original,
            &BTreeMap::from([("ADAM_RUNS_GRANTS_JSON".into(), grants.to_string())]),
            &[],
        )
        .unwrap();
        fs::write(path, updated).unwrap();
    }
    let provider = state.path().join("config/discover-provider.env");
    fs::write(&provider, "ANTHROPIC_API_KEY=operator-value\n").unwrap();
    let builder = read_json(&state.path().join("config/builder-daemon.json")).unwrap();
    assert_eq!(builder["builder"]["gc"]["defaultKeepStorage"], "16GB");
    initialize("foundry", state.path()).unwrap();
    assert_eq!(
        credentials,
        fs::read(state.path().join("credentials.json")).unwrap()
    );
    assert_eq!(
        read_text(&provider).unwrap(),
        "ANTHROPIC_API_KEY=operator-value\n"
    );
    let grants: Value = serde_json::from_str(
        &env_value(
            &read_text(&state.path().join("config/discover.env")).unwrap(),
            "ADAM_RUNS_GRANTS_JSON",
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        grants[0]["roles"],
        json!(["operator", "approver", "release", "custom"])
    );
    let storage = read_json(&state.path().join("config/storage-policy.json")).unwrap();
    assert_eq!(storage["min_free_bytes"], 4u64 * 1024 * 1024 * 1024);
    assert_eq!(storage["resume_free_bytes"], 8u64 * 1024 * 1024 * 1024);
}

#[test]
fn checkout_is_rejected_before_creating_files() {
    assert!(
        initialize(
            "local",
            &Path::new(env!("SYSTEM_REPOSITORY_ROOT")).join(".local-test")
        )
        .is_err()
    );
}

#[test]
fn removed_build_checkout_does_not_block_installed_binary() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("deleted-build-checkout");
    check_outside_checkout(&directory.path().join("state"), &missing).unwrap();
}

#[test]
fn nonexistent_parent_traversal_cannot_bypass_checkout_boundary() {
    let checkout = Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    let path = checkout
        .parent()
        .unwrap()
        .join("missing-init-parent")
        .join("..")
        .join(checkout.file_name().unwrap())
        .join(".local-test");
    assert!(initialize("local", &path).is_err());
    assert!(!checkout.join(".local-test").exists());
}
#[test]
fn existing_separately_rotated_operator_token_is_preserved() {
    let state = tempfile::tempdir().unwrap();
    initialize("local", state.path()).unwrap();
    let path = state.path().join("credentials.json");
    let mut credentials = read_json(&path).unwrap();
    credentials["git_operator"] = json!("separately-rotated-operator");
    write_json(&path, &credentials, 0o600).unwrap();
    initialize("local", state.path()).unwrap();
    let store = read_text(&state.path().join("config/store.env")).unwrap();
    assert_eq!(
        env_value(&store, "WALGIT_TOKEN_OPERATOR").unwrap(),
        "separately-rotated-operator"
    );
    assert_eq!(read_json(&path).unwrap(), credentials);
}

#[test]
fn semantic_json_environment_equality_preserves_existing_bytes() {
    let state = tempfile::tempdir().unwrap();
    initialize("local", state.path()).unwrap();
    let path = state.path().join("config/discover-runs.env");
    let original = read_text(&path).unwrap();
    let grants = env_value(&original, "ADAM_RUNS_GRANTS_JSON").unwrap();
    let spaced = grants.replace(':', ": ").replace(',', ", ");
    let edited = original.replace(&grants, &spaced);
    fs::write(&path, &edited).unwrap();
    initialize("local", state.path()).unwrap();
    assert_eq!(read_text(&path).unwrap(), edited);
}

#[test]
fn sibling_app_and_symlink_alias_are_rejected_before_state_creation() {
    let root = Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    let sibling = root.join("apps/studio/cohesion-private-state-must-not-exist");
    assert!(initialize("local", &sibling).is_err());
    assert!(!sibling.exists());
    let outside = tempfile::tempdir().unwrap();
    let alias = outside.path().join("checkout-alias");
    std::os::unix::fs::symlink(root.join("apps"), &alias).unwrap();
    assert!(
        initialize(
            "local",
            &alias.join("agent/cohesion-private-state-must-not-exist")
        )
        .is_err()
    );
    assert!(
        !root
            .join("apps/agent/cohesion-private-state-must-not-exist")
            .exists()
    );
}
