use super::super::{InstallOptions, ReleaseSource};
use super::*;
#[test]
fn missing_model_access_allows_setup_and_later_configuration() {
    for provider in ["chatgpt", "openai", "tuara", "openrouter"] {
        let temp = tempfile::tempdir().unwrap();
        let mut p = candidate(temp.path());
        p.manifest["applications"]["agent"]["local"]["execution"]["modelProvider"] =
            json!(provider);
        let path = p.options.config.as_ref().unwrap();
        let mut values: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        values.as_object_mut().unwrap().remove("OPENAI_API_KEY");
        values["SYSTEM_CONFIG_INPUT_ONLY"] = json!("1");
        private_json(path, &values).unwrap();
        configure(&p).unwrap();
        let runtime = read(&p).unwrap();
        assert!(!runtime.native_env.contains_key("SYSTEM_SETUP_ONLY"));
        assert!(
            configure_native(&p).unwrap()["agent"]
                .get("SYSTEM_SETUP_ONLY")
                .is_none()
        );
        let (key, _) =
            model_credential_kind(&p.manifest["applications"]["agent"]["local"]["execution"])
                .unwrap();
        assert!(!runtime.native_env.contains_key(key));
        configure(&p).unwrap();
        assert_eq!(read(&p).unwrap().organization_id, runtime.organization_id);
        if provider != "chatgpt" {
            values[key] = json!("synthetic-model-key");
            private_json(path, &values).unwrap();
            configure(&p).unwrap();
            let configured = read(&p).unwrap();
            assert!(!configured.native_env.contains_key("SYSTEM_SETUP_ONLY"));
            assert!(
                configure_native(&p).unwrap()["agent"]
                    .get("SYSTEM_SETUP_ONLY")
                    .is_none()
            );
            assert_eq!(configured.native_env[key], "synthetic-model-key");
            assert_eq!(configured.organization_id, runtime.organization_id);
        }
    }
}

#[test]
fn provider_scope_comes_from_explicit_installation_configuration() {
    let empty = Environment::new();
    assert_eq!(provider_execution_scope(&empty, None).unwrap(), "process");
    let sandbox = Environment::from([("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), "sandbox".into())]);
    assert_eq!(
        provider_execution_scope(&empty, Some(&sandbox)).unwrap(),
        "sandbox"
    );
    let process = Environment::from([("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), "process".into())]);
    assert_eq!(
        provider_execution_scope(&process, Some(&sandbox)).unwrap(),
        "process"
    );
    let forged = Environment::from([("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), "auto".into())]);
    assert!(provider_execution_scope(&forged, None).is_err());
}
#[path = "apps_environment_migration_tests.rs"]
mod environment_migration;
#[path = "apps_owner_update_fixtures.rs"]
mod owner_update_fixtures;
fn candidate(root: &Path) -> PreparedInstall {
    let config = root.join("input.json");
    let key = root.join("fixture-identity-key.json");
    fs::write(&key, "synthetic-key-fixture").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    private_json(&config,&json!({"STUDIO_GOOGLE_CLIENT_ID":"fixture-client","STUDIO_GOOGLE_CLIENT_SECRET":"fixture-secret","STUDIO_BOOTSTRAP_SUBJECT":"fixture-owner","OPENAI_API_KEY":"fixture-model","STUDIO_ZITADEL_API_URL":"http://127.0.0.1:18881","STUDIO_OIDC_ISSUER":"http://localhost:18881","STUDIO_OIDC_CLIENT_ID":"fixture-client","STUDIO_ZITADEL_ORG_ID":"fixture-org","STUDIO_IDENTITY_MODE":"local","STUDIO_ZITADEL_SERVICE_KEY_FILE":key})).unwrap();
    private_json(&root.join("credentials.json"),&json!({"bridge":{"hello":"a","calculator":"b","notes":"c"},"release":"r","signals":"s","acceptance":"key"})).unwrap();
    PreparedInstall {
        options: InstallOptions {
            track: None,
            scope: "local".into(),
            state: root.into(),
            source: ReleaseSource::Directory(root.into()),
            port_offset: 1000,
            config: Some(config),
        },
        manifest: json!({"applications":{"agent":{"local":{"execution":{"modelProvider":"openai"},"sourceRevision":"source:fixture","nativeDeploymentId":"build:fixture"}}},"images":{"local/workspace/postgres":{"imageId":format!("sha256:{}","a".repeat(64))}}}),
        release_root: root.into(),
        studio_root: root.join("studio"),
        agent_root: root.join("agent"),
        resources_root: root.join("resources"),
    }
}
fn core_environment(root: &Path) {
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(
        root.join("config/release.env"),
        "RELEASES_ADAM_ACCEPTANCE_KEY=legacy-key\n",
    )
    .unwrap();
    fs::write(
        root.join("config/signals.env"),
        "DATABASE_PATH=/existing/signals.sqlite\n",
    )
    .unwrap();
}

#[test]
fn explicit_maintenance_authority_credential_stays_only_with_studio_and_survives_refresh() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    let path = p.options.config.as_ref().unwrap();
    let mut input: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    input["STUDIO_MAINTENANCE_AUTHORITY_TOKEN"] =
        json!("synthetic-owning-authority-token-1234567890");
    private_json(path, &input).unwrap();
    configure(&p).unwrap();
    let first = read(&p).unwrap();
    assert_eq!(
        first
            .studio_env
            .get("STUDIO_MAINTENANCE_AUTHORITY_TOKEN")
            .map(String::as_str),
        Some("synthetic-owning-authority-token-1234567890")
    );
    assert!(
        !first
            .native_env
            .contains_key("STUDIO_MAINTENANCE_AUTHORITY_TOKEN")
    );
    input
        .as_object_mut()
        .unwrap()
        .remove("STUDIO_MAINTENANCE_AUTHORITY_TOKEN");
    private_json(path, &input).unwrap();
    configure(&p).unwrap();
    assert_eq!(
        read(&p).unwrap().studio_env["STUDIO_MAINTENANCE_AUTHORITY_TOKEN"],
        first.studio_env["STUDIO_MAINTENANCE_AUTHORITY_TOKEN"]
    );
    input["STUDIO_MAINTENANCE_AUTHORITY_TOKEN"] =
        json!("explicit-replacement-authority-token-1234567890");
    private_json(path, &input).unwrap();
    configure(&p).unwrap();
    assert_eq!(
        read(&p).unwrap().studio_env["STUDIO_MAINTENANCE_AUTHORITY_TOKEN"],
        "explicit-replacement-authority-token-1234567890"
    );
    input["STUDIO_MAINTENANCE_AUTHORITY_TOKEN"] = json!("short-secret");
    private_json(path, &input).unwrap();
    let error = configure(&p).unwrap_err().to_string();
    assert!(!error.contains("short-secret"));
}

#[test]
fn refresh_retains_added_component_binding_and_its_scoped_credential() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    configure(&p).unwrap();
    let before = read(&p).unwrap();
    let component = "79d83c80-4c88-56b3-a722-4d8246d18b8c";
    let binding = json!({"organizationId":before.organization_id,"tenantId":"standalone","repo":"/private/installation/workspaces/discover","hordeToken":"synthetic-distinct-discover-token"});
    enroll_component(&temp.path().canonicalize().unwrap(), component, &binding).unwrap();
    configure(&p).unwrap();
    let refreshed = read(&p).unwrap();
    let bindings: Value =
        serde_json::from_str(&refreshed.studio_env["STUDIO_BACKEND_CREDENTIALS_JSON"]).unwrap();
    assert_eq!(bindings[component], binding);
    assert_eq!(refreshed.native_env, before.native_env);
    let release: Value = serde_json::from_str(
        &release_environment(&refreshed.studio_env).unwrap()["RELEASES_STUDIO_PROJECTS_JSON"],
    )
    .unwrap();
    assert!(
        release
            .as_array()
            .unwrap()
            .iter()
            .all(|scope| scope[1] != component)
    );
}

#[test]
fn tuara_configuration_passes_only_its_explicit_key_to_the_native_consumer() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    p.manifest["applications"]["agent"]["local"]["execution"]["modelProvider"] = json!("tuara");
    let path = p.options.config.as_ref().unwrap();
    let mut values: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    values["STUDIO_TUARA_API_KEY"] = json!("synthetic-tuara-owner-key");
    private_json(path, &values).unwrap();
    configure(&p).unwrap();
    let runtime = read(&p).unwrap();
    assert_eq!(
        runtime.native_env["TUARA_API_KEY"],
        "synthetic-tuara-owner-key"
    );
    assert!(!runtime.native_env.contains_key("OPENAI_API_KEY"));
    assert!(!runtime.native_env.contains_key("STUDIO_TUARA_API_KEY"));
    assert!(
        !runtime
            .native_env
            .contains_key("SYSTEM_AGENT_CHATGPT_ACCESS_FILE")
    );
    assert!(!runtime.studio_env.contains_key("STUDIO_TUARA_API_KEY"));
}

#[test]
fn tuara_configuration_does_not_substitute_an_openai_key() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    p.manifest["applications"]["agent"]["local"]["execution"]["modelProvider"] = json!("tuara");
    let path = p.options.config.as_ref().unwrap();
    let mut values: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    values["STUDIO_TUARA_API_KEY"] = json!("");
    private_json(path, &values).unwrap();
    let error = configure(&p).unwrap_err().to_string();
    assert!(error.contains("TUARA_API_KEY"));
    assert!(!runtime_path(&p).exists());
}

#[test]
fn refresh_selects_only_the_new_explicit_provider_credential() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    configure(&p).unwrap();
    p.manifest["applications"]["agent"]["local"]["execution"]["modelProvider"] = json!("tuara");
    let path = p.options.config.as_ref().unwrap();
    let mut values: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    values["STUDIO_TUARA_API_KEY"] = json!("synthetic-new-tuara-key");
    private_json(path, &values).unwrap();
    configure(&p).unwrap();
    let runtime = read(&p).unwrap();
    assert_eq!(
        runtime.native_env["TUARA_API_KEY"],
        "synthetic-new-tuara-key"
    );
    assert!(!runtime.native_env.contains_key("OPENAI_API_KEY"));
}
#[test]
fn fresh_configuration_has_exact_organization_routes_and_preserves_identity_on_rerun() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    configure(&p).unwrap();
    let first = fs::read(runtime_path(&p)).unwrap();
    let runtime = read(&p).unwrap();
    assert_eq!(runtime.studio_url, "http://127.0.0.1:18410");
    assert_eq!(runtime.native_url, "http://127.0.0.1:18416");
    let routes: Value =
        serde_json::from_str(&runtime.studio_env["STUDIO_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    assert_eq!(routes.as_object().unwrap().len(), 1);
    assert_eq!(
        routes[&runtime.organization_id]["revision"],
        "source:fixture"
    );
    assert_eq!(
        runtime.native_env["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"],
        routes.to_string()
    );
    assert!(runtime.studio_env["DATABASE_URL"].contains(":18413/"));
    assert_eq!(
        runtime.studio_env["STUDIO_BOOTSTRAP_ORGANIZATION_ID"],
        runtime.organization_id
    );
    assert_eq!(
        fs::metadata(runtime_path(&p)).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(directory(&p)).unwrap().permissions().mode() & 0o777,
        0o700
    );
    configure(&p).unwrap();
    assert_eq!(first, fs::read(runtime_path(&p)).unwrap());
    assert!(status(&p).unwrap()["ready"] == false);
    assert!(
        fs::read_dir(temp.path())
            .unwrap()
            .all(|entry| entry.unwrap().file_name() != "users")
    );
}
#[test]
fn rejects_public_credentials_before_writing_application_state() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    fs::set_permissions(
        p.options.config.as_ref().unwrap(),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(configure(&p).is_err());
    assert!(!runtime_path(&p).exists());
    assert!(port(65530, 16).is_err());
    assert!(project_credentials("standalone", "org", &json!({})).is_err());
}
#[test]
fn receipt_does_not_treat_an_unrelated_process_as_owned() {
    let pid = std::process::id();
    let (started, _) = process_signature(pid).unwrap();
    assert!(!alive(&Process {
        pid,
        started,
        executable: "/unrelated/system-agent".into()
    }));
    assert!(process_signature(u32::MAX).is_none());
}

#[test]
fn new_release_paths_preserve_workspace_and_require_real_native_compatibility() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    configure(&p).unwrap();
    let previous = read(&p).unwrap();
    p.studio_root = temp.path().join("new-release/studio");
    p.agent_root = temp.path().join("new-release/native");
    configure(&p).unwrap();
    let updated = read(&p).unwrap();
    assert_eq!(previous.organization_id, updated.organization_id);
    assert_eq!(previous.native_env, updated.native_env);
    assert_eq!(
        previous.studio_env["DATABASE_URL"],
        updated.studio_env["DATABASE_URL"]
    );
    assert_eq!(
        updated.studio_env["STUDIO_WEB_DIR"],
        p.studio_root.join("web").to_str().unwrap()
    );
    assert!(
        !updated
            .native_env
            .contains_key("SYSTEM_AGENT_NATIVE_BUDGETS")
    );
    assert_eq!(updated.postgres_image, format!("sha256:{}", "a".repeat(64)));
    p.manifest["applications"]["agent"]["local"]["nativeDeploymentId"] = json!("build:new-fixture");
    assert!(configure(&p).is_err());
    assert_eq!(read(&p).unwrap().native_deployment_id, "build:fixture");
    let mut config: Value =
        serde_json::from_slice(&fs::read(p.options.config.as_ref().unwrap()).unwrap()).unwrap();
    config["ADAM_COMPATIBLE_DEPLOYMENTS_JSON"] = json!("[\"build:fixture\"]");
    private_json(p.options.config.as_ref().unwrap(), &config).unwrap();
    configure(&p).unwrap();
    let compatible = read(&p).unwrap();
    assert_eq!(compatible.native_deployment_id, "build:new-fixture");
    assert_eq!(
        compatible.native_env["ADAM_COMPATIBLE_DEPLOYMENTS_JSON"],
        "[\"build:fixture\"]"
    );
}

#[test]
fn canonical_projects_supply_repository_bindings_for_studio() {
    let core = json!({"bridge":{"hello":"a","calculator":"b","notes":"c","system":"d"},"release":"r","signals":"s"});
    let local = project_credentials("local", "organization", &core).unwrap();
    for (id, slug) in [
        ("4799c098-902d-5c45-b4b2-c92b1e283c8d", "hello"),
        ("cab20146-a0c4-5e58-9287-f89a94366a5a", "calculator"),
        ("89f7f1f2-e3d8-5800-a328-92ec7cf68673", "notes"),
    ] {
        assert_eq!(local[id]["repo"], format!("/workspace/{slug}"));
        assert_eq!(local[id]["organizationId"], "organization");
        assert_eq!(local[id]["tenantId"], "local");
        assert!(local[id]["hordeToken"].is_string());
    }
    let studio = project_credentials("standalone", "organization", &core).unwrap();
    assert_eq!(
        studio["cf138992-6bec-59f7-bbe8-8218a9ed3312"]["repo"],
        "/workspace/system"
    );
}

#[test]
fn studio_and_native_readiness_use_their_supported_http_paths() {
    use std::io::{BufRead, BufReader};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for expected in ["/healthz", "/"] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&mut socket).read_line(&mut request).unwrap();
            assert_eq!(request, format!("GET {expected} HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        }
    });
    let origin = format!("http://{address}");
    ready(&origin, "/healthz").unwrap();
    ready(&origin, "/").unwrap();
    server.join().unwrap();
}

#[test]
fn host_profile_exports_private_child_configuration_without_changing_host_records() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    core_environment(temp.path());
    p.manifest["compositionProfile"] = json!("host-docker");
    p.manifest["images"]["local/core/postgres"] =
        p.manifest["images"]["local/workspace/postgres"].clone();
    configure(&p).unwrap();
    let recorded = read(&p).unwrap();
    let text = fs::read_to_string(temp.path().join("config/studio.env")).unwrap();
    assert!(text.contains("@postgres:5432/studio"));
    assert!(text.contains("STUDIO_WEB_DIR=/app/web\n"));
    assert!(text.contains("STUDIO_PUBLIC_ORIGIN=http://127.0.0.1:18410\n"));
    assert!(text.contains("http://127.0.0.1:18416/"));
    assert!(text.contains("STUDIO_RUNTIME_OWNER_ALIASES_JSON=[]\n"));
    assert!(!text.contains("discover.system.svc.cluster.local:17510/"));
    assert!(recorded.studio_env["DATABASE_URL"].contains("@127.0.0.1:18413/studio"));
    assert_eq!(recorded.native_deployment_id, "build:fixture");
    for name in ["studio", "native-agent", "postgres", "release", "signals"] {
        assert_eq!(
            fs::metadata(temp.path().join(format!("config/{name}.env")))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let release = fs::read_to_string(temp.path().join("config/release.env")).unwrap();
    assert!(release.contains("RELEASES_ADAM_ACCEPTANCE_KEY=legacy-key\n"));
    assert!(release.contains("RELEASES_STUDIO_ACCEPTANCE_KEY=key\n"));
    assert!(release.contains("RELEASES_STUDIO_PROJECTS_JSON="));
    let signals = fs::read_to_string(temp.path().join("config/signals.env")).unwrap();
    assert!(signals.contains("DATABASE_PATH=/existing/signals.sqlite\n"));
    assert!(signals.contains("RELEASES_RESOLUTION_PROJECTS_JSON="));
    let before = fs::read(temp.path().join("config/native-agent.env")).unwrap();
    configure(&p).unwrap();
    assert_eq!(
        before,
        fs::read(temp.path().join("config/native-agent.env")).unwrap()
    );
    assert_eq!(
        release,
        fs::read_to_string(temp.path().join("config/release.env")).unwrap()
    );
    assert_eq!(
        signals,
        fs::read_to_string(temp.path().join("config/signals.env")).unwrap()
    );
}

#[test]
fn host_profile_maps_only_explicit_owner_credential_and_preserves_its_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let owner = tempfile::tempdir().unwrap();
    let credential = owner.path().join("access.json");
    private_json(&credential, &json!({"access_token":"fixture-access"})).unwrap();
    let mut p = candidate(temp.path());
    core_environment(temp.path());
    p.manifest["compositionProfile"] = json!("host-docker");
    p.manifest["images"]["local/core/postgres"] =
        p.manifest["images"]["local/workspace/postgres"].clone();
    p.manifest["applications"]["agent"]["local"]["execution"]["modelProvider"] = json!("chatgpt");
    let mut values: Value =
        serde_json::from_slice(&fs::read(p.options.config.as_ref().unwrap()).unwrap()).unwrap();
    values["SYSTEM_AGENT_CHATGPT_ACCESS_FILE"] = json!(credential);
    private_json(p.options.config.as_ref().unwrap(), &values).unwrap();
    configure(&p).unwrap();
    let copied = temp.path().join("apps/chatgpt-access.json");
    assert_eq!(fs::read(&copied).unwrap(), fs::read(&credential).unwrap());
    assert_eq!(
        fs::metadata(&copied).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let native = fs::read_to_string(temp.path().join("config/native-agent.env")).unwrap();
    assert!(native.contains("SYSTEM_AGENT_CHATGPT_ACCESS_FILE=/config/chatgpt-access.json\n"));
    assert!(!native.contains(credential.to_str().unwrap()));
    assert!(
        read(&p).unwrap().native_env["SYSTEM_AGENT_CHATGPT_ACCESS_FILE"]
            == credential.to_str().unwrap()
    );
    assert!(native.contains(&format!(
        "SYSTEM_AGENT_STATE_DIR={}\n",
        temp.path().join("apps/native").display()
    )));
}

#[test]
fn native_configuration_retry_preserves_identity_without_docker_image_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    p.manifest.as_object_mut().unwrap().remove("images");
    let first = configure_native(&p).unwrap();
    let grants: Value = serde_json::from_str(
        first["studio"]["STUDIO_BACKEND_CREDENTIALS_JSON"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    for (slug, id) in canonical_projects("local") {
        assert_eq!(
            grants[*id]["repo"],
            p.options
                .state
                .join("workspaces")
                .join(slug)
                .to_string_lossy()
                .as_ref()
        );
    }
    let runtime_bytes = fs::read(runtime_path(&p)).unwrap();
    let postgres_bytes = fs::read(directory(&p).join("postgres-env.json")).unwrap();
    let second = configure_native(&p).unwrap();
    assert_eq!(first, second);
    assert_eq!(runtime_bytes, fs::read(runtime_path(&p)).unwrap());
    assert_eq!(
        postgres_bytes,
        fs::read(directory(&p).join("postgres-env.json")).unwrap()
    );
    assert!(read(&p).unwrap().postgres_image.is_empty());
    let mut runtime = read(&p).unwrap();
    let mut grants: Value =
        serde_json::from_str(&runtime.studio_env["STUDIO_BACKEND_CREDENTIALS_JSON"]).unwrap();
    let projects = canonical_projects("local");
    grants[projects[0].1]["repo"] = json!("/private/custom-repository");
    grants[projects[1].1]["repo"] = json!("/workspace/calculator");
    runtime
        .studio_env
        .insert("STUDIO_BACKEND_CREDENTIALS_JSON".into(), grants.to_string());
    write(&p, &runtime).unwrap();
    let refreshed = configure_native(&p).unwrap();
    let grants: Value = serde_json::from_str(
        refreshed["studio"]["STUDIO_BACKEND_CREDENTIALS_JSON"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(grants[projects[0].1]["repo"], "/private/custom-repository");
    assert_eq!(
        grants[projects[1].1]["repo"],
        p.options
            .state
            .join("workspaces/calculator")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(refreshed["organizationId"], first["organizationId"]);
}

#[test]
fn native_install_connects_studio_to_its_own_signals() {
    let grants = |configured: &Value| -> Value {
        serde_json::from_str(
            configured["studio"]["STUDIO_BACKEND_CREDENTIALS_JSON"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    };
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    let first = configure_native(&p).unwrap();
    let core: Value =
        serde_json::from_slice(&fs::read(p.options.state.join("credentials.json")).unwrap())
            .unwrap();
    let instance = &grants(&first)[INSTANCE_SIGNALS];
    assert_eq!(instance["organizationId"], first["organizationId"]);
    assert_eq!(instance["tenantId"], "local");
    assert_eq!(instance["signalsToken"], core["signals"]);
    assert!(instance.get("repo").is_none(), "never a delivery binding");
    assert!(
        !signals_environment(&read(&p).unwrap().studio_env).unwrap()
            ["RELEASES_RESOLUTION_PROJECTS_JSON"]
            .contains(INSTANCE_SIGNALS),
        "Releases never resolves the instance's Signals connection"
    );

    // An install from before the entry existed gets it on its next refresh.
    let mut runtime = read(&p).unwrap();
    let mut older = grants(&first);
    older.as_object_mut().unwrap().remove(INSTANCE_SIGNALS);
    runtime
        .studio_env
        .insert("STUDIO_BACKEND_CREDENTIALS_JSON".into(), older.to_string());
    write(&p, &runtime).unwrap();
    assert_eq!(
        grants(&configure_native(&p).unwrap())[INSTANCE_SIGNALS],
        *instance
    );

    // An entry an operator wrote is kept as it is.
    let mut runtime = read(&p).unwrap();
    let mut operated = grants(&first);
    operated[INSTANCE_SIGNALS]["signalsToken"] = json!("operator-written");
    runtime.studio_env.insert(
        "STUDIO_BACKEND_CREDENTIALS_JSON".into(),
        operated.to_string(),
    );
    write(&p, &runtime).unwrap();
    assert_eq!(
        grants(&configure_native(&p).unwrap())[INSTANCE_SIGNALS]["signalsToken"],
        "operator-written"
    );
}

#[test]
fn changed_authored_owner_retains_original_listener_state_and_selects_new_default() {
    let temp = tempfile::tempdir().unwrap();
    let (mut p, _socket) = owner_update_fixtures::candidate(temp.path());
    configure(&p).unwrap();
    fs::create_dir_all(&p.agent_root).unwrap();
    let mut old = read(&p).unwrap();
    old.native_package_root = p.agent_root.clone();
    for (canonical, legacy) in [
        ("ADAM_STUDIO_TOOLS_URL", "ADAM_FOUNDRY_TOOLS_URL"),
        (
            "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
            "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
        ),
    ] {
        let value = old.native_env.remove(canonical).unwrap();
        old.native_env.insert(legacy.into(), value);
    }
    write(&p, &old).unwrap();
    let old_env = old.native_env.clone();
    core_environment(temp.path());
    p.manifest["compositionProfile"] = json!("host-docker");
    p.manifest["images"]["local/core/postgres"] =
        p.manifest["images"]["local/workspace/postgres"].clone();
    p.agent_root = temp.path().join("new-agent");
    p.manifest["applications"]["agent"]["local"]["sourceRevision"] = json!("source:new");
    p.manifest["applications"]["agent"]["local"]["nativeDeploymentId"] = json!("build:new");
    configure(&p).unwrap();
    let r = read(&p).unwrap();
    assert_eq!(r.retained_native.len(), 1);
    assert_eq!(r.retained_native[0].environment, old_env);
    assert_eq!(r.retained_native[0].url, old.native_url);
    assert_eq!(r.native_url, "http://127.0.0.1:18417");
    assert_eq!(r.organization_id, old.organization_id);
    assert_eq!(r.studio_env["DATABASE_URL"], old.studio_env["DATABASE_URL"]);
    let current: Value =
        serde_json::from_str(&r.studio_env["STUDIO_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    let retained: Value =
        serde_json::from_str(&r.studio_env["STUDIO_RETAINED_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    assert_eq!(current[&r.organization_id]["revision"], "source:new");
    assert_eq!(
        retained[&r.organization_id]["applicationRevision"],
        "source:fixture"
    );
    let transport: Value =
        serde_json::from_str(&r.studio_env["STUDIO_RETAINED_RUNTIME_TRANSPORT_JSON"]).unwrap();
    assert_eq!(
        transport["http://127.0.0.1:18416/"],
        "http://host.docker.internal:18416/"
    );
    assert_ne!(
        r.native_env["SYSTEM_AGENT_STATE_DIR"],
        old.native_env["SYSTEM_AGENT_STATE_DIR"]
    );
    assert!(
        !r.native_env
            .contains_key("ADAM_COMPATIBLE_DEPLOYMENTS_JSON")
    );
    let first = fs::read(runtime_path(&p)).unwrap();
    configure(&p).unwrap();
    assert_eq!(first, fs::read(runtime_path(&p)).unwrap());
    let composition = composition(&p).unwrap();
    assert_eq!(composition["native_port"], 18417);
}

#[test]
fn native_authored_owner_change_replaces_the_owner_in_place_and_rolls_back() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    p.manifest["images"] = json!({});
    configure_native(&p).unwrap();
    let before = read(&p).unwrap();
    let mut old = read(&p).unwrap();
    old.native_env.insert(
        "ADAM_COMPATIBLE_DEPLOYMENTS_JSON".into(),
        json!(["build:reviewed"]).to_string(),
    );
    write(&p, &old).unwrap();
    let original = p.manifest.clone();
    p.manifest["applications"]["agent"]["local"]["sourceRevision"] = json!("source:next-native");
    p.manifest["applications"]["agent"]["local"]["nativeDeploymentId"] = json!("build:next-native");
    configure_native(&p).unwrap();
    let r = read(&p).unwrap();
    for key in [
        "STUDIO_ORGANIZATION_EXECUTION_JSON",
        "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
    ] {
        let environment = if key.starts_with("STUDIO") {
            &r.studio_env
        } else {
            &r.native_env
        };
        let route: Value = serde_json::from_str(&environment[key]).unwrap();
        assert_eq!(route[&r.organization_id]["revision"], "source:next-native");
        assert_eq!(
            route[&r.organization_id]["runtimeUrl"],
            format!("{}/", before.native_url)
        );
    }
    // One owner per native state: same listener, organization, database and Agent state.
    assert_eq!(r.native_url, before.native_url);
    assert_eq!(r.organization_id, before.organization_id);
    assert_eq!(
        r.studio_env["DATABASE_URL"],
        before.studio_env["DATABASE_URL"]
    );
    assert_eq!(
        r.native_env["SYSTEM_AGENT_STATE_DIR"],
        before.native_env["SYSTEM_AGENT_STATE_DIR"]
    );
    assert!(r.retained_native.is_empty());
    assert!(
        !r.studio_env
            .contains_key("STUDIO_RETAINED_ORGANIZATION_EXECUTION_JSON")
    );
    assert!(
        !r.native_env
            .contains_key("ADAM_COMPATIBLE_DEPLOYMENTS_JSON")
    );
    assert_eq!(r.native_deployment_id, "build:next-native");
    assert!(!directory(&p).join("native-owner-1").exists());
    // Re-rendering the same release changes nothing.
    let first = fs::read(runtime_path(&p)).unwrap();
    configure_native(&p).unwrap();
    assert_eq!(first, fs::read(runtime_path(&p)).unwrap());
    // A rollback renders the previous release, which migrates back the same way.
    p.manifest = original;
    configure_native(&p).unwrap();
    let back = read(&p).unwrap();
    assert_eq!(
        back.studio_env["STUDIO_ORGANIZATION_EXECUTION_JSON"],
        before.studio_env["STUDIO_ORGANIZATION_EXECUTION_JSON"]
    );
    assert_eq!(
        back.native_env["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"],
        before.native_env["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"]
    );
    assert_eq!(back.native_deployment_id, before.native_deployment_id);
}

#[test]
fn native_owner_change_refuses_routes_that_disagree() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    p.manifest["images"] = json!({});
    configure_native(&p).unwrap();
    let mut r = read(&p).unwrap();
    let mut route: Value =
        serde_json::from_str(&r.studio_env["STUDIO_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    route[&r.organization_id]["runtimeUrl"] = json!("http://127.0.0.1:1/");
    r.studio_env.insert(
        "STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
        route.to_string(),
    );
    write(&p, &r).unwrap();
    let previous = fs::read(runtime_path(&p)).unwrap();
    p.manifest["applications"]["agent"]["local"]["sourceRevision"] = json!("source:next-native");
    p.manifest["applications"]["agent"]["local"]["nativeDeploymentId"] = json!("build:next-native");
    let error = configure_native(&p).unwrap_err().to_string();
    assert!(error.contains("different native owners"), "{error}");
    assert_eq!(previous, fs::read(runtime_path(&p)).unwrap());
}

#[test]
fn prior_linux_render_records_exact_dns_owner_compatibility_before_retention() {
    let temp = tempfile::tempdir().unwrap();
    let (mut p, _socket) = owner_update_fixtures::candidate(temp.path());
    configure(&p).unwrap();
    fs::create_dir_all(&p.agent_root).unwrap();
    let mut old = read(&p).unwrap();
    old.native_package_root = p.agent_root.clone();
    write(&p, &old).unwrap();
    core_environment(temp.path());
    let mut rendered = old.native_env.clone();
    let mut route: Value =
        serde_json::from_str(&rendered["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    route[&old.organization_id]["runtimeUrl"] =
        json!("http://discover.system.svc.cluster.local:17510/");
    rendered.insert(
        "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
        route.to_string(),
    );
    super::super::archive::private_write(
        &temp.path().join("config/native-agent.env"),
        super::super::container::raw_environment(&rendered)
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    p.manifest["compositionProfile"] = json!("host-docker");
    p.manifest["images"]["local/core/postgres"] =
        p.manifest["images"]["local/workspace/postgres"].clone();
    p.agent_root = temp.path().join("new-agent");
    p.manifest["applications"]["agent"]["local"]["sourceRevision"] = json!("source:new");
    p.manifest["applications"]["agent"]["local"]["nativeDeploymentId"] = json!("build:new");
    configure(&p).unwrap();
    let r = read(&p).unwrap();
    let aliases: Value =
        serde_json::from_str(&r.studio_env["STUDIO_RUNTIME_OWNER_ALIASES_JSON"]).unwrap();
    assert_eq!(aliases.as_array().unwrap().len(), 1);
    assert_eq!(aliases[0]["organizationId"], old.organization_id);
    assert_eq!(
        aliases[0]["profile"]["runtimeUrl"],
        "http://discover.system.svc.cluster.local:17510/"
    );
    assert_eq!(
        aliases[0]["canonicalOwner"]["runtimeUrl"],
        format!("{}/", old.native_url)
    );
    assert_eq!(
        aliases[0]["profile"]["applicationRevision"],
        "source:fixture"
    );
    let configured = super::super::container::studio_environment(&r.studio_env).unwrap();
    let current: Value =
        serde_json::from_str(&configured["STUDIO_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    assert_eq!(
        current[&r.organization_id]["runtimeUrl"],
        format!("{}/", r.native_url)
    );
    assert_eq!(r.retained_native[0].environment, old.native_env);
    let aliases_before = r.studio_env["STUDIO_RUNTIME_OWNER_ALIASES_JSON"].clone();
    configure(&p).unwrap();
    assert_eq!(
        read(&p).unwrap().studio_env["STUDIO_RUNTIME_OWNER_ALIASES_JSON"],
        aliases_before,
        "repeated configuration preserves exact captured compatibility without duplicating it"
    );
    let rendered = fs::read_to_string(temp.path().join("config/native-agent.env")).unwrap();
    assert!(rendered.contains(&format!("ADAM_PUBLIC_URL={}\n", r.native_url)));
    assert!(
        !rendered.contains("discover.system.svc.cluster.local:17510"),
        "native identity must remain canonical after rendering"
    );
}

#[test]
fn historical_owner_capture_requires_private_exact_linux_provenance() {
    for invalid in [
        "foreign-revision",
        "foreign-deployment",
        "darwin",
        "public-file",
        "symlink",
        "ambiguous",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut p = candidate(temp.path());
        configure(&p).unwrap();
        core_environment(temp.path());
        fs::create_dir_all(&p.agent_root).unwrap();
        let mut package = json!({"application":{"revision":"source:fixture"},"artifacts":{"nativeDeploymentId":"build:fixture"},"platform":{"os":"Linux","architecture":"aarch64"}});
        if invalid == "foreign-deployment" {
            package["artifacts"]["nativeDeploymentId"] = json!("build:foreign");
        }
        if invalid == "darwin" {
            package["platform"]["os"] = json!("Darwin");
            package["platform"]["architecture"] = json!("arm64");
        }
        private_json(&p.agent_root.join("manifest.json"), &package).unwrap();
        let mut owner = read(&p).unwrap();
        owner.native_package_root = p.agent_root.clone();
        let mut rendered = owner.native_env.clone();
        let mut routes: Value =
            serde_json::from_str(&rendered["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"]).unwrap();
        routes[&owner.organization_id]["runtimeUrl"] =
            json!("http://discover.system.svc.cluster.local:17510/");
        if invalid == "foreign-revision" {
            routes[&owner.organization_id]["revision"] = json!("source:foreign");
        }
        rendered.insert(
            "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
            routes.to_string(),
        );
        let path = temp.path().join("config/native-agent.env");
        super::super::archive::private_write(
            &path,
            super::super::container::raw_environment(&rendered)
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        if invalid == "public-file" {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        if invalid == "symlink" {
            let real = path.with_extension("real");
            fs::rename(&path, &real).unwrap();
            std::os::unix::fs::symlink(real, &path).unwrap();
        }
        p.manifest["compositionProfile"] = json!("host-docker");
        if invalid == "ambiguous" {
            owner_compat::capture(&p, &mut owner).unwrap();
            let mut aliases: Value =
                serde_json::from_str(&owner.studio_env["STUDIO_RUNTIME_OWNER_ALIASES_JSON"])
                    .unwrap();
            let mut conflicting = aliases[0].clone();
            conflicting["canonicalOwner"]["runtimeUrl"] = json!("http://127.0.0.1:19999/");
            aliases.as_array_mut().unwrap().push(conflicting);
            owner.studio_env.insert(
                "STUDIO_RUNTIME_OWNER_ALIASES_JSON".into(),
                aliases.to_string(),
            );
        }
        let before = serde_json::to_value(&owner).unwrap();
        assert!(
            owner_compat::capture(&p, &mut owner).is_err(),
            "must reject {invalid}"
        );
        assert_eq!(
            serde_json::to_value(&owner).unwrap(),
            before,
            "failed capture must not alter the saved owner"
        );
    }
}
#[test]
fn absent_or_canonical_render_never_synthesizes_a_legacy_alias() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    configure(&p).unwrap();
    core_environment(temp.path());
    let mut owner = read(&p).unwrap();
    p.manifest["compositionProfile"] = json!("host-docker");
    owner_compat::capture(&p, &mut owner).unwrap();
    assert!(
        !owner
            .studio_env
            .contains_key("STUDIO_RUNTIME_OWNER_ALIASES_JSON")
    );
    super::super::archive::private_write(
        &temp.path().join("config/native-agent.env"),
        super::super::container::raw_environment(&owner.native_env)
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    owner_compat::capture(&p, &mut owner).unwrap();
    assert!(
        !owner
            .studio_env
            .contains_key("STUDIO_RUNTIME_OWNER_ALIASES_JSON")
    );
}

#[test]
fn historical_dns_capture_preserves_existing_optional_owner_field_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let (mut p, _socket) = owner_update_fixtures::candidate(temp.path());
    configure(&p).unwrap();
    core_environment(temp.path());
    fs::create_dir_all(p.agent_root.join("bin")).unwrap();
    let mut owner = read(&p).unwrap();
    let mut rendered = owner.native_env.clone();
    let mut routes: Value =
        serde_json::from_str(&rendered["ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    routes[&owner.organization_id]["runtimeUrl"] =
        json!("http://discover.system.svc.cluster.local:17510/");
    rendered.insert(
        "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
        routes.to_string(),
    );
    super::super::archive::private_write(
        &temp.path().join("config/native-agent.env"),
        super::super::container::raw_environment(&rendered)
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    owner.native_package_root = PathBuf::new();
    owner.native_deployment_id.clear();
    owner.processes.insert(
        "native".into(),
        Process {
            pid: 9999999,
            started: "not-a-live-fixture-process".into(),
            executable: p
                .agent_root
                .join("bin/native-agent")
                .to_string_lossy()
                .into_owned(),
        },
    );
    write(&p, &owner).unwrap();
    p.manifest["compositionProfile"] = json!("host-docker");
    p.manifest["images"]["local/core/postgres"] =
        p.manifest["images"]["local/workspace/postgres"].clone();
    p.agent_root = temp.path().join("new-agent");
    p.manifest["applications"]["agent"]["local"]["sourceRevision"] = json!("source:new");
    p.manifest["applications"]["agent"]["local"]["nativeDeploymentId"] = json!("build:new");
    configure(&p).unwrap();
    let current = read(&p).unwrap();
    assert_eq!(
        current.retained_native[0].deployment_id,
        format!("build:{}", "a".repeat(32))
    );
    assert_eq!(
        current.retained_native[0].package_root,
        temp.path()
            .join("releases/old/native/agent")
            .canonicalize()
            .unwrap()
    );
    let aliases: Value =
        serde_json::from_str(&current.studio_env["STUDIO_RUNTIME_OWNER_ALIASES_JSON"]).unwrap();
    assert_eq!(
        aliases[0]["profile"]["applicationRevision"],
        "source:fixture"
    );
}

#[test]
fn dedicated_identity_is_retained_without_generating_native_password_capability() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    configure(&p).unwrap();
    let before = read(&p).unwrap();
    let key = PathBuf::from(&before.studio_env["STUDIO_ZITADEL_SERVICE_KEY_FILE"]);
    let bytes = fs::read(&key).unwrap();
    assert!(!before.studio_env.contains_key("STUDIO_LOCAL_AUTH"));
    assert!(!temp.path().join("config/studio-local-setup-token").exists());
    configure(&p).unwrap();
    let after = read(&p).unwrap();
    assert_eq!(
        after.studio_env["STUDIO_OIDC_CLIENT_ID"],
        before.studio_env["STUDIO_OIDC_CLIENT_ID"]
    );
    assert_eq!(after.organization_id, before.organization_id);
    assert_eq!(fs::read(key).unwrap(), bytes);
}

#[test]
fn missing_dedicated_identity_fails_closed_without_requesting_google_credentials() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    private_json(p.options.config.as_ref().unwrap(), &json!({"SYSTEM_CONFIG_INPUT_ONLY":"1", "STUDIO_LOCAL_AUTH":"false", "OPENAI_API_KEY":"fixture-model"})).unwrap();
    assert!(
        configure(&p)
            .unwrap_err()
            .to_string()
            .contains("STUDIO_ZITADEL_API_URL")
    );
    assert!(!temp.path().join("config/studio-local-setup-token").exists());
}

#[test]
fn openrouter_configuration_has_its_own_native_credential() {
    let temp = tempfile::tempdir().unwrap();
    let mut p = candidate(temp.path());
    p.manifest["applications"]["agent"]["local"]["execution"]["modelProvider"] =
        json!("openrouter");
    let path = p.options.config.as_ref().unwrap();
    let mut values: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    values["OPENROUTER_API_KEY"] = json!("synthetic-openrouter-key");
    private_json(path, &values).unwrap();
    configure(&p).unwrap();
    let runtime = read(&p).unwrap();
    assert_eq!(
        runtime.native_env["OPENROUTER_API_KEY"],
        "synthetic-openrouter-key"
    );
    for key in ["OPENAI_API_KEY", "TUARA_API_KEY", "STUDIO_TUARA_API_KEY"] {
        assert!(!runtime.native_env.contains_key(key));
    }
}

#[test]
fn custom_domain_public_origin_keeps_agent_tools_url_on_loopback() {
    let temp = tempfile::tempdir().unwrap();
    let p = candidate(temp.path());
    let path = p.options.config.as_ref().unwrap();
    let mut values: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    values["STUDIO_PUBLIC_ORIGIN"] = json!("https://hamster.example.com");
    private_json(path, &values).unwrap();
    configure_native(&p).unwrap();
    let runtime = read(&p).unwrap();
    assert_eq!(runtime.studio_url, "https://hamster.example.com");
    assert_eq!(
        runtime.studio_env["STUDIO_PUBLIC_ORIGIN"],
        "https://hamster.example.com"
    );
    assert_eq!(
        runtime.native_env["ADAM_STUDIO_TOOLS_URL"],
        "http://127.0.0.1:18410"
    );
    // Refresh also reconciles an older persisted runtime whose ADAM_STUDIO_TOOLS_URL
    // pointed at the public custom domain.
    let mut stale = runtime;
    stale.native_env.insert(
        "ADAM_STUDIO_TOOLS_URL".into(),
        "https://hamster.example.com".into(),
    );
    write(&p, &stale).unwrap();
    configure_native(&p).unwrap();
    let refreshed = read(&p).unwrap();
    assert_eq!(
        refreshed.native_env["ADAM_STUDIO_TOOLS_URL"],
        "http://127.0.0.1:18410"
    );
}
