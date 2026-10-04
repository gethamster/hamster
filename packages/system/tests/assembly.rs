#[path = "../assembly.rs"]
mod assembly;
use serde_json::json;
use std::fs;
use tempfile::TempDir;

fn fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("chart")).unwrap();
    fs::write(root.path().join("chart/Chart.yaml"), "name: system\n").unwrap();
    fs::write(
        root.path().join("shared.json"),
        r#"{"networks":{"control":{}},"volumes":{"data":{}}}"#,
    )
    .unwrap();
    fs::write(
        root.path().join("services.json"),
        r#"{"services":{"app":{"networks":["control"],"volumes":["data:/data"]}}}"#,
    )
    .unwrap();
    manifest(
        &root,
        json!({"schemaVersion":1,"compose":{"shared":"shared.json","fragments":[{"owner":"discovery","path":"services.json"}]},"helm":{"chartRoot":"chart","files":[]}}),
    );
    root
}
fn manifest(root: &TempDir, value: serde_json::Value) {
    fs::write(
        root.path().join("assembly.json"),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
}
fn run(root: &TempDir) -> anyhow::Result<assembly::Bundle> {
    assembly::assemble(root.path(), "assembly.json")
}
#[test]
fn preserves_resources_and_is_deterministic() {
    let root = fixture();
    let a = run(&root).unwrap();
    let b = run(&root).unwrap();
    assert_eq!(a.compose, b.compose);
    assert_eq!(a.chart, b.chart);
    assert_eq!(a.inputs, b.inputs);
    assert!(a.inputs.iter().any(|p| p.ends_with("assembly.json")));
    assert_eq!(a.compose["services"]["app"]["volumes"][0], "data:/data");
    assert!(a.chart.contains_key("Chart.yaml"));
}
#[test]
fn rejects_duplicate_resource_ownership() {
    let root = fixture();
    fs::write(
        root.path().join("shared.json"),
        r#"{"services":{"app":{}}}"#,
    )
    .unwrap();
    assert!(run(&root).unwrap_err().to_string().contains("duplicate"));
}
#[test]
fn rejects_missing_input_and_unknown_service_network_and_volume() {
    for resource in [
        r#"{"depends_on":["missing"]}"#,
        r#"{"networks":["missing"]}"#,
        r#"{"volumes":["missing:/data"]}"#,
    ] {
        let root = fixture();
        fs::write(
            root.path().join("services.json"),
            format!("{{\"services\":{{\"app\":{resource}}}}}"),
        )
        .unwrap();
        assert!(run(&root).unwrap_err().to_string().contains("unresolved"));
    }
    let root = fixture();
    fs::remove_file(root.path().join("services.json")).unwrap();
    assert!(run(&root).is_err());
}
#[test]
fn accepts_bind_mounts_and_placeholders() {
    let root = fixture();
    fs::write(root.path().join("services.json"), r#"{"services":{"app":{"volumes":["$STATE/config:/config","./local:/local",{"type":"bind","source":"/tmp/socket","target":"/socket"}]}}}"#).unwrap();
    run(&root).unwrap();
}
#[test]
fn rejects_unsafe_paths_duplicate_targets_and_missing_helm_sources() {
    for files in [
        json!([{"owner":"delivery","source":"services.json","target":"../escape"}]),
        json!([{"owner":"delivery","source":"../escape","target":"templates/app.yaml"}]),
        json!([{"owner":"delivery","source":"missing.yaml","target":"templates/app.yaml"}]),
        json!([{"owner":"delivery","source":"services.json","target":"Chart.yaml"}]),
        json!([{"owner":"delivery","source":"services.json","target":"templates/app.yaml"},{"owner":"signals","source":"services.json","target":"templates/app.yaml"}]),
    ] {
        let root = fixture();
        manifest(
            &root,
            json!({"schemaVersion":1,"compose":{"shared":"shared.json","fragments":[{"owner":"discovery","path":"services.json"}]},"helm":{"chartRoot":"chart","files":files}}),
        );
        assert!(run(&root).is_err());
    }
}
#[cfg(unix)]
#[test]
fn rejects_symlink_escape() {
    let root = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("external.json"), "{}").unwrap();
    fs::remove_file(root.path().join("services.json")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("external.json"),
        root.path().join("services.json"),
    )
    .unwrap();
    assert!(run(&root).is_err());
}
#[test]
fn rejects_unlisted_chart_templates() {
    let root = fixture();
    fs::create_dir(root.path().join("chart/templates")).unwrap();
    fs::write(
        root.path().join("chart/templates/lost.yaml"),
        "kind: Service",
    )
    .unwrap();
    assert!(run(&root).unwrap_err().to_string().contains("unlisted"));
}

#[test]
fn rejects_invalid_manifest_shapes_and_owners() {
    for value in [
        json!({"schemaVersion":2}),
        json!({"schemaVersion":1}),
        json!({"schemaVersion":1,"compose":{"shared":"shared.json","fragments":[{"owner":"unknown","path":"services.json"}]}}),
    ] {
        let root = fixture();
        manifest(&root, value);
        assert!(run(&root).is_err());
    }
}
#[test]
fn rejects_duplicate_fragments_and_invalid_volume_shapes() {
    let root = fixture();
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join("assembly.json")).unwrap()).unwrap();
    value["compose"]["fragments"]
        .as_array_mut()
        .unwrap()
        .push(json!({"owner":"signals","path":"services.json"}));
    manifest(&root, value);
    assert!(run(&root).unwrap_err().to_string().contains("duplicate"));
    for service in [
        json!({"volumes":[{"source":"data","target":"/data"}]}),
        json!({"volumes":{}}),
        json!({"networks":"control"}),
        json!({"volumes":[false]}),
    ] {
        let root = fixture();
        fs::write(
            root.path().join("services.json"),
            serde_json::to_vec(&json!({"services":{"app":service}})).unwrap(),
        )
        .unwrap();
        assert!(run(&root).is_err());
    }
}

#[test]
fn migrated_compose_preserves_complete_baseline_input() {
    let root = std::path::Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    let bundle = assembly::assemble(root, "distribution/assembly.v1.json").unwrap();
    let baseline: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/migration/compose-baseline.json")).unwrap();
    // Every installation scope and optional profile is rendered from this same
    // template. Equality preserves all service definitions and shared inputs.
    assert_eq!(bundle.compose, baseline);
    let embedded: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/compose.template.json"
    )))
    .unwrap();
    assert_eq!(embedded, baseline);
}

#[test]
fn migrated_helm_preserves_baseline_files_and_bytes() {
    use sha2::{Digest, Sha256};
    let root = std::path::Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    let bundle = assembly::assemble(root, "distribution/assembly.v1.json").unwrap();
    let baseline: std::collections::BTreeMap<String, String> =
        serde_json::from_str(include_str!("fixtures/migration/helm-baseline.json")).unwrap();
    let hashes: std::collections::BTreeMap<_, _> = bundle
        .chart
        .iter()
        .map(|(name, bytes)| (name.clone(), format!("{:x}", Sha256::digest(bytes))))
        .collect();
    // New optional resources may be added; every pre-migration chart file stays byte-identical.
    for (name, hash) in &baseline {
        assert_eq!(hashes.get(name), Some(hash), "{name}");
    }
    let embedded: std::collections::BTreeMap<_, _> = system_setup::resources::CHART_FILES
        .iter()
        .map(|(name, bytes)| (name.to_string(), format!("{:x}", Sha256::digest(bytes))))
        .collect();
    assert_eq!(embedded, hashes);
}

#[test]
fn studio_candidate_profile_retains_original_workspace_resources() {
    let root = std::path::Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    let bundle =
        assembly::assemble(root, "distribution/assembly.studio-candidate.v1.json").unwrap();
    let baseline: serde_json::Value = serde_json::from_str(include_str!(
        "fixtures/migration/studio-candidate-baseline.json"
    ))
    .unwrap();
    assert_eq!(bundle.compose, baseline);
    let embedded: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/studio-candidate.compose.json"
    )))
    .unwrap();
    assert_eq!(embedded, baseline);
}

#[test]
fn host_docker_profile_has_eight_persistent_modules_and_only_optional_mongo() {
    let root = std::path::Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    let bundle = assembly::assemble(root, "distribution/assembly.host-docker.v1.json").unwrap();
    let services = bundle.compose["services"].as_object().unwrap();
    let required: std::collections::BTreeSet<_> = services
        .iter()
        .filter(|(_, service)| service.get("profiles").is_none())
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        required,
        [
            "studio",
            "discover",
            "deliver",
            "release",
            "signals",
            "walgit",
            "postgres",
            "clickhouse"
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(services.len(), 9);
    assert_eq!(services["mongo"]["profiles"], json!(["clickstack"]));
    for service in services.values() {
        assert_ne!(service.get("privileged"), Some(&json!(true)));
        assert_ne!(service.get("pid"), Some(&json!("host")));
        for volume in service["volumes"].as_array().into_iter().flatten() {
            assert_ne!(volume["source"], "build-docker-data");
            assert_ne!(volume["source"], "deploy-docker-data");
        }
    }
    let delivery = &services["deliver"];
    assert_eq!(
        delivery["environment"]["DOCKER_HOST"],
        "unix:///var/run/docker.sock"
    );
    assert_eq!(
        delivery["environment"]["SYSTEM_REGISTRY_PUBLISH_ENDPOINT"],
        "127.0.0.1:$PORT:50"
    );
    assert!(
        delivery["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mount| mount["source"] == "$HOST_WORKSPACE_ROOT"
                && mount["target"] == "$HOST_WORKSPACE_ROOT")
    );
    assert!(
        services["release"]["networks"]["execution"]["aliases"]
            .as_array()
            .unwrap()
            .contains(&json!("registry"))
    );
    let discovery_mounts = services["discover"]["volumes"].as_array().unwrap();
    for path in ["$STATE/apps/native", "$STATE/apps/observations"] {
        assert!(
            discovery_mounts
                .iter()
                .any(|mount| mount["source"] == path && mount["target"] == path),
            "native SDK host bind source must preserve its absolute path"
        );
    }
    assert!(
        discovery_mounts
            .iter()
            .any(|mount| mount["source"] == "$HOST_DOCKER_SOCKET"
                && mount["target"] == "/var/run/docker.sock")
    );
    assert!(
        services["discover"].get("env_file").is_none(),
        "child-specific Adam/native environments must not be merged"
    );
}
